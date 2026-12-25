//! Reads the files of a check back: every byte, and what an audio program needs to find in them.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use crate::sink::wav::{HEADER_LEN, header};

/// Read at a time; between two pieces it is seen whether anybody still wants to know.
const PIECE: usize = 1 << 20;

/// The length in samples of one of our files, or what is wrong with it. `go_on` may end it early, with an error.
pub(super) fn length(path: &Path, sample_rate: u32, go_on: &dyn Fn() -> bool) -> Result<u64, String> {
    let bytes = read(path, go_on).map_err(|e| e.to_string())?;
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("wav") => wav_length(&bytes, sample_rate),
        _ => mp3_length(&bytes, sample_rate),
    }
}

fn read(path: &Path, go_on: &dyn Fn() -> bool) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut bytes = Vec::with_capacity(usize::try_from(file.metadata()?.len()).unwrap_or_default());
    while go_on() {
        if file.by_ref().take(PIECE as u64).read_to_end(&mut bytes)? == 0 {
            return Ok(bytes);
        }
    }
    Err(io::Error::from(io::ErrorKind::Interrupted))
}

fn wav_length(bytes: &[u8], sample_rate: u32) -> Result<u64, String> {
    let head = bytes.get(..HEADER_LEN).ok_or("the header is missing")?;
    let size = u64::from(u32::from_le_bytes([head[76], head[77], head[78], head[79]]));
    if head != header(sample_rate, size) {
        return Err("the header is damaged".into());
    }
    if size % 3 != 0 || bytes.len() as u64 != HEADER_LEN as u64 + size + size % 2 {
        return Err("the file has another size than its header says".into());
    }
    Ok(size / 3)
}

/// Follows the frames from the first to the last. The first is the Info tag, which knows their number and what to cut off.
fn mp3_length(bytes: &[u8], sample_rate: u32) -> Result<u64, String> {
    /// Of an MPEG 1 frame.
    const SAMPLES: u64 = 1152;
    /// In a mono frame the tag follows 4 bytes of header and 17 of side information.
    const TAG: usize = 21;
    let first = frame_size(bytes, sample_rate).ok_or("it does not begin with an MP3 frame")?;
    let tag = bytes.get(TAG..first).filter(|tag| tag.starts_with(b"Info")).ok_or("the Info tag is missing")?;
    // Flags for the number of frames, of bytes, the table and the quality; the part of LAME comes after them.
    let field = |at: usize| tag.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    let (Some(15), Some(frames), Some(delays)) = (field(4), field(8), field(140)) else {
        return Err("the Info tag is damaged".into());
    };
    let (delay, padding) = (u64::from(delays >> 12 & 0xFFF), u64::from(delays & 0xFFF));
    let (mut at, mut found) = (first, 0);
    while at < bytes.len() {
        let size = frame_size(&bytes[at..], sample_rate).ok_or_else(|| format!("damaged after {found} frames"))?;
        at += size;
        found += 1;
    }
    if at != bytes.len() || found != u64::from(frames) {
        return Err("the file is cut off".into());
    }
    (found * SAMPLES).checked_sub(delay + padding).ok_or_else(|| "the Info tag is damaged".into())
}

/// The size of the MPEG 1 Layer III mono frame that begins here.
fn frame_size(bytes: &[u8], sample_rate: u32) -> Option<usize> {
    const BITRATES: [usize; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const RATES: [u32; 3] = [44_100, 48_000, 32_000];
    let &[0xFF, second, third, fourth, ..] = bytes else { return None };
    let bitrate = *BITRATES.get(usize::from(third >> 4)).filter(|rate| **rate > 0)?;
    let rate = *RATES.get(usize::from(third >> 2 & 3))?;
    // Without looking at the bit that says whether the frame has a checksum.
    let known = second & 0xFE == 0xFA && fourth >> 6 == 3 && rate == sample_rate;
    known.then(|| 144_000 * bitrate / rate as usize + usize::from(third >> 1 & 1))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::sink::{Format, MP3_BITRATES, TrackSpec, create};

    fn file(dir: &Path, spec: TrackSpec, samples: usize) -> std::path::PathBuf {
        let path = dir.join(format!("{}-{}-{samples}.{}", spec.sample_rate, spec.bitrate, spec.extension()));
        let mut sink = create(&path, spec).unwrap();
        let tone: Vec<i32> = (0..samples).map(|n| (n as i32 % 100 - 50) << 22).collect();
        tone.chunks(4801).for_each(|piece| sink.write(piece).unwrap());
        sink.finish().unwrap();
        path
    }

    fn length(path: &Path, rate: u32) -> Result<u64, String> {
        super::length(path, rate, &|| true)
    }

    #[test]
    fn our_own_files_have_exactly_the_length_that_was_written() {
        let dir = tempfile::tempdir().unwrap();
        for rate in [44_100, 48_000] {
            let wav = TrackSpec { format: Format::Wav, bitrate: 0, sample_rate: rate };
            let mp3 = MP3_BITRATES.map(|bitrate| TrackSpec { format: Format::Mp3, bitrate, sample_rate: rate });
            for spec in mp3.into_iter().chain([wav]) {
                for samples in [rate as usize + 17, 2 * rate as usize] {
                    assert_eq!(length(&file(dir.path(), spec, samples), rate), Ok(samples as u64), "{spec:?}");
                }
            }
        }
    }

    #[test]
    fn damage_anywhere_is_found() {
        let dir = tempfile::tempdir().unwrap();
        for format in [Format::Mp3, Format::Wav] {
            let path = file(dir.path(), TrackSpec { format, bitrate: 192, sample_rate: 48_000 }, 96_000);
            let good = fs::read(&path).unwrap();
            assert!(length(&path, 44_100).is_err(), "another rate");
            let mut zeros = good.clone();
            // A frame of 576 bytes, or the header of a WAV.
            zeros[..if format == Format::Mp3 { 576 } else { HEADER_LEN }].fill(0);
            for bad in [&good[..good.len() - 100], &good[..good.len() - 576], &good[..30], &[], &zeros] {
                fs::write(&path, bad).unwrap();
                assert!(length(&path, 48_000).is_err(), "{format:?} with {} bytes", bad.len());
            }
            if format == Format::Mp3 {
                let mut hole = good.clone();
                hole[576 * 20..576 * 22].fill(0);
                fs::write(&path, hole).unwrap();
                assert_eq!(length(&path, 48_000), Err("damaged after 19 frames".into()));
            }
            fs::remove_file(&path).unwrap();
            assert!(length(&path, 48_000).is_err(), "not there");
        }
    }

    #[test]
    fn reading_ends_when_nobody_wants_to_know() {
        let dir = tempfile::tempdir().unwrap();
        let path = file(dir.path(), TrackSpec { format: Format::Wav, bitrate: 0, sample_rate: 48_000 }, 4800);
        assert!(super::length(&path, 48_000, &|| false).is_err());
    }
}
