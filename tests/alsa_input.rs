//! The Linux input through the real ALSA library, without a sound card: the devices are plugins of ALSA, described in a
//! configuration of our own. They deliver as fast as they are read.
#![cfg(target_os = "linux")]

use std::fmt::Write;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use multicoder::alsa_input::{self, open_pcm};
use multicoder::capture::{CaptureReader, capture_ring};
use multicoder::source::Source;

const CHANNELS: usize = 34;
const FILE_FRAMES: usize = 100_000;

fn sample(channel: usize, frame: usize) -> i32 {
    (((channel + 1) << 24) + frame) as i32
}

/// Every test calls this first.
fn set_up() {
    static FOLDER: OnceLock<tempfile::TempDir> = OnceLock::new();
    FOLDER.get_or_init(|| {
        let folder = tempfile::tempdir().unwrap();
        let input = folder.path().join("input.raw");
        let bytes: Vec<u8> =
            (0..FILE_FRAMES).flat_map(|f| (0..CHANNELS).flat_map(move |c| sample(c, f).to_le_bytes())).collect();
        std::fs::write(&input, bytes).unwrap();

        // A "null" device takes any number of channels; "multi" makes it a fixed one.
        let mut config = "pcm.any { type null }\n".to_owned();
        for (name, channels) in [("mixer", CHANNELS), ("large", 129)] {
            write!(config, "pcm.{name} {{ type multi slaves.a {{ pcm {{ type null }} channels {channels} }}").unwrap();
            for channel in 0..channels {
                write!(config, " bindings.{channel} {{ slave a channel {channel} }}").unwrap();
            }
            config.push_str(" }\n");
        }
        let input = input.display();
        writeln!(config, "pcm.played {{ type file slave.pcm mixer file /dev/null infile \"{input}\" format raw }}")
            .unwrap();
        let path = folder.path().join("alsa.conf");
        std::fs::write(&path, config).unwrap();
        // SAFETY: the other tests of this program wait here, and nothing else in it reads the environment through C.
        unsafe { std::env::set_var("ALSA_CONFIG_PATH", path) };
        folder
    });
}

fn refusal(address: &str) -> String {
    match open_pcm("The mixer", address, 48_000) {
        Ok(_) => panic!("{address} was opened"),
        Err(error) => error.to_string(),
    }
}

fn start(source: &mut dyn Source) -> CaptureReader {
    let info = source.info().clone();
    let (writer, reader) = capture_ring(info.inputs.len(), 480_000, 32);
    source.start(writer).unwrap();
    reader
}

#[test]
fn all_channels_of_a_device_are_recorded_sample_by_sample() {
    set_up();
    let mut source = open_pcm("The mixer", "played", 48_000).unwrap();
    let info = source.info().clone();
    assert_eq!((info.driver.as_str(), info.sample_rate, info.inputs.len()), ("The mixer", 48_000, CHANNELS));
    assert_eq!(info.inputs[33], "Input 34");
    assert!((1..=4096).contains(&info.buffer_frames), "{}", info.buffer_frames);

    let mut reader = start(source.as_mut());
    let (mut samples, mut blocks) = (Vec::new(), 0);
    let deadline = Instant::now() + Duration::from_secs(20);
    // Not to the very end: what a "file" device gives there is its own matter.
    while samples.len() < (FILE_FRAMES - 10_000) * CHANNELS {
        assert!(Instant::now() < deadline, "only {} samples came", samples.len());
        match reader.pop_into(&mut samples) {
            Some(header) => {
                assert_eq!(header.gap_before, 0);
                blocks += 1;
            }
            None => thread::sleep(Duration::from_millis(1)),
        }
    }
    source.stop();
    assert!(blocks > 1);
    for (index, frame) in samples.chunks(CHANNELS).take(FILE_FRAMES - 10_000).enumerate() {
        for (channel, &got) in frame.iter().enumerate() {
            assert_eq!(got, sample(channel, index), "channel {channel}, frame {index}");
        }
    }
}

#[test]
fn a_device_can_be_stopped_and_opened_again() {
    set_up();
    for rate in [48_000, 44_100, 48_000] {
        let mut source = open_pcm("The mixer", "mixer", rate).unwrap();
        assert_eq!(source.info().sample_rate, rate);
        assert!(source.open_control_panel().is_err());
        let mut reader = start(source.as_mut());
        let mut samples = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while reader.pop_into(&mut samples).is_none() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        assert!(!source.tick().reopen);
        let since = Instant::now();
        source.stop();
        assert!(since.elapsed() < Duration::from_secs(5));
        while reader.pop_into(&mut samples).is_some() {}
        assert!(reader.is_finished(), "the writer must be gone");
        let (writer, _reader) = capture_ring(CHANNELS, 1000, 32);
        assert!(source.start(writer).is_err(), "it must be opened again first");
    }
}

#[test]
fn an_odd_rate_is_not_asked_for() {
    set_up();
    assert_eq!(open_pcm("The mixer", "mixer", 96_000).unwrap().info().sample_rate, 48_000);
}

#[test]
fn what_cannot_be_recorded_is_refused_in_plain_words() {
    set_up();
    let large = refusal("large");
    assert!(large.starts_with("The mixer: ") && large.contains("129 inputs") && large.contains("128"), "{large}");
    assert!(refusal("any").contains("inputs"), "{}", refusal("any"));
    assert!(refusal("not_there").contains("connected"), "{}", refusal("not_there"));
    let Err(gone) = alsa_input::open("No such mixer", 48_000) else { panic!("it was opened") };
    assert!(gone.to_string().contains("not found"), "{gone}");
}
