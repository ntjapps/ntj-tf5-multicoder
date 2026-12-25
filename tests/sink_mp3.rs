//! The MP3 files of `multicoder::sink`, read back with an independent decoder.

use std::f64::consts::TAU;
use std::fs;
use std::fs::File;
use std::path::Path;

use multicoder::sink::{Format, MP3_BITRATES, TrackSink, TrackSpec, create};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

const RATE: u32 = 48_000;
const SPEC: TrackSpec = TrackSpec { format: Format::Mp3, bitrate: 192, sample_rate: RATE };

/// Sample rate and mono samples of a file, with the encoder delay taken off as its Info tag says.
fn decode(path: &Path) -> (u32, Vec<f32>) {
    let stream = MediaSourceStream::new(Box::new(File::open(path).unwrap()), Default::default());
    let mut hint = Hint::new();
    hint.with_extension("mp3");
    let mut format = symphonia::default::get_probe()
        .probe(&hint, stream, FormatOptions::default(), MetadataOptions::default())
        .unwrap();
    let params = format.default_track(TrackType::Audio).unwrap().codec_params.as_ref().unwrap().audio().unwrap();
    let rate = params.sample_rate.unwrap();
    assert_eq!(params.channels.as_ref().unwrap().count(), 1);
    let mut decoder =
        symphonia::default::get_codecs().make_audio_decoder(params, &AudioDecoderOptions::default()).unwrap();

    let (mut samples, mut block) = (Vec::new(), Vec::<f32>::new());
    // A file that was cut off may end with an error instead of a plain end.
    while let Ok(Some(packet)) = format.next_packet() {
        match decoder.decode(&packet) {
            Ok(audio) => {
                audio.copy_to_vec_interleaved(&mut block);
                samples.extend_from_slice(&block);
            }
            Err(Error::DecodeError(_)) => {}
            Err(e) => panic!("decoding failed: {e}"),
        }
    }
    (rate, samples)
}

/// Half of full scale.
fn sine(hz: f64, rate: u32, samples: usize) -> Vec<i32> {
    (0..samples).map(|n| ((TAU * hz * n as f64 / f64::from(rate)).sin() * f64::from(i32::MAX / 2)) as i32).collect()
}

/// Amplitude of the part of `samples` at `hz`.
fn amplitude(samples: &[f32], rate: u32, hz: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (n, &s) in samples.iter().enumerate() {
        let phase = TAU * hz * n as f64 / f64::from(rate);
        re += f64::from(s) * phase.cos();
        im += f64::from(s) * phase.sin();
    }
    2.0 * re.hypot(im) / samples.len() as f64
}

/// The middle of the file is the tone and nothing else. LAME turns CBR input down by up to 5 % to leave headroom.
fn assert_is_tone(samples: &[f32], rate: u32, hz: f64) {
    let middle = &samples[samples.len() / 4..samples.len() * 3 / 4];
    let at = amplitude(middle, rate, hz);
    assert!((0.46..0.51).contains(&at), "amplitude {at} at {hz} Hz");
    let rms = (middle.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / middle.len() as f64).sqrt();
    assert!((rms - at / 2f64.sqrt()).abs() < 0.01, "something else than the tone: rms {rms}, amplitude {at}");
}

/// Writes in pieces of changing size, as the engine does.
fn write_in_pieces(sink: &mut dyn TrackSink, samples: &[i32], sizes: &[usize]) {
    let mut rest = samples;
    for &size in sizes.iter().cycle() {
        let (piece, after) = rest.split_at(size.min(rest.len()));
        sink.write(piece).unwrap();
        rest = after;
        if rest.is_empty() {
            break;
        }
    }
}

/// Whether the first frame is a filled in Info tag.
fn has_tag(path: &Path) -> bool {
    let bytes = fs::read(path).unwrap();
    bytes[..bytes.len().min(64)].windows(4).any(|w| w == b"Info")
}

#[test]
fn a_finished_file_has_the_tone_and_exactly_the_length() {
    let dir = tempfile::tempdir().unwrap();
    for (rate, bitrate) in MP3_BITRATES.iter().map(|&b| (RATE, b)).chain([(44_100, 192)]) {
        let path = dir.path().join(format!("{rate}-{bitrate}.mp3"));
        let mut sink = create(&path, TrackSpec { bitrate, sample_rate: rate, ..SPEC }).unwrap();
        let tone = sine(1000.0, rate, 3 * rate as usize + 17);
        write_in_pieces(sink.as_mut(), &tone, &[1, 1024, 20_000, 333]);
        sink.finish().unwrap();

        let (decoded_rate, samples) = decode(&path);
        assert_eq!(decoded_rate, rate);
        assert_eq!(samples.len(), tone.len(), "{rate} Hz, {bitrate} kbps");
        assert_is_tone(&samples, rate, 1000.0);
        // Constant bitrate: the size follows from the length.
        let expected = u64::from(bitrate) * 1000 / 8 * 3;
        let size = fs::metadata(&path).unwrap().len();
        assert!(size.abs_diff(expected) < expected / 20, "{size} bytes at {bitrate} kbps");
    }
}

#[test]
fn two_tracks_stay_aligned_to_the_sample() {
    let dir = tempfile::tempdir().unwrap();
    // The same click in an otherwise different pair of tracks.
    let click = 70_000;
    let hum: Vec<i32> = sine(200.0, RATE, 3 * RATE as usize).iter().map(|s| s / 100).collect();
    let positions: Vec<usize> = [(vec![0; hum.len()], vec![512]), (hum, vec![4096, 7])]
        .into_iter()
        .enumerate()
        .map(|(n, (mut signal, sizes))| {
            signal[click..click + 4].fill(i32::MAX / 2);
            let path = dir.path().join(format!("{n}.mp3"));
            let mut sink = create(&path, SPEC).unwrap();
            write_in_pieces(sink.as_mut(), &signal, &sizes);
            sink.finish().unwrap();
            let samples = decode(&path).1;
            assert_eq!(samples.len(), signal.len());
            (0..samples.len()).max_by(|&a, &b| samples[a].total_cmp(&samples[b])).unwrap()
        })
        .collect();
    assert!(positions[0].abs_diff(positions[1]) <= 1, "{positions:?}");
    assert!(positions[0].abs_diff(click + 2) <= 4, "{positions:?}");
}

#[test]
fn the_tag_is_there_after_one_second_without_a_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.mp3");
    let mut sink = create(&path, SPEC).unwrap();
    sink.write(&sine(500.0, RATE, RATE as usize / 2)).unwrap();
    assert!(!has_tag(&path));
    sink.write(&sine(500.0, RATE, RATE as usize / 2 + 4800)).unwrap();
    assert!(has_tag(&path));
}

#[test]
fn a_file_left_by_a_crash_decodes_up_to_the_last_checkpoint_and_stays_aligned() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.mp3");
    let mut sink = create(&path, SPEC).unwrap();
    let click = 30_000;
    let mut tone = sine(1000.0, RATE, 5 * RATE as usize);
    tone[click..click + 4].fill(i32::MAX);
    for piece in tone.chunks(RATE as usize / 2) {
        sink.write(piece).unwrap();
        sink.checkpoint().unwrap();
    }
    // Neither flushed nor closed properly.
    drop(sink);

    let samples = decode(&path).1;
    // Only what was still inside the encoder is missing.
    assert!(tone.len().checked_sub(samples.len()).is_some_and(|lost| lost < 6000), "{}", samples.len());
    let found = (20_000..40_000).max_by(|&a, &b| samples[a].total_cmp(&samples[b])).unwrap();
    assert!(found.abs_diff(click + 2) <= 4, "click at {found}");
    assert_is_tone(&samples[RATE as usize..], RATE, 1000.0);
}

#[test]
fn a_file_cut_off_in_the_middle_still_decodes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.mp3");
    let mut sink = create(&path, SPEC).unwrap();
    sink.write(&sine(1000.0, RATE, 4 * RATE as usize)).unwrap();
    sink.finish().unwrap();
    // Half of the file, in the middle of a frame.
    let length = fs::metadata(&path).unwrap().len();
    File::options().write(true).open(&path).unwrap().set_len(length / 2 + 101).unwrap();

    let samples = decode(&path).1;
    assert!(samples.len().abs_diff(2 * RATE as usize) < 5000, "{}", samples.len());
    assert_is_tone(&samples, RATE, 1000.0);
}

#[test]
fn settings_lame_cannot_keep_are_refused_without_leaving_a_file() {
    let dir = tempfile::tempdir().unwrap();
    for spec in [TrackSpec { bitrate: 200, ..SPEC }, TrackSpec { sample_rate: 96_000, ..SPEC }] {
        let path = dir.path().join("a.mp3");
        let error = create(&path, spec).err().unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert!(!path.exists());
    }
}
