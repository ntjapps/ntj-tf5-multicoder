//! The whole recorder on the fake driver of `testdriver/`, with real files, while the driver misbehaves in the middle of
//! a take. See `tests/asio_driver.rs` for the registration.
#![cfg(windows)]

mod asio_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use asio_support::{DRIVER, fake};
use multicoder::engine::{Command, DeviceState, Engine, Origin, Status, TakeConfig, Track};
use multicoder::sink::Format;

const CHANNELS: usize = 34;

struct Recorder {
    engine: Engine,
    folder: tempfile::TempDir,
}

impl Recorder {
    /// Opens the driver with the faults set before, and records all of its channels.
    fn start(format: Format) -> Self {
        let recorder = Self { engine: Engine::spawn(), folder: tempfile::tempdir().unwrap() };
        recorder.engine.send(Command::Open { driver: DRIVER.into() });
        recorder.wait("device", |s| matches!(s.device, DeviceState::Running(_)));
        let tracks = (0..CHANNELS).map(|input| Track { input, name: String::new() }).collect();
        let config = TakeConfig { folder: recorder.folder.path().to_owned(), copy: None, tracks, format, bitrate: 192 };
        recorder.engine.send(Command::Start { config, origin: Origin::User });
        recorder.wait("take", |s| s.take.is_some());
        recorder
    }

    fn wait(&self, what: &str, condition: impl Fn(&Status) -> bool) -> Status {
        let limit = Instant::now() + Duration::from_secs(30);
        loop {
            let status = self.engine.status();
            if condition(&status) {
                return status;
            }
            assert!(Instant::now() < limit, "no {what}: {status:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn stop(&self) -> Status {
        self.engine.send(Command::Stop { origin: Origin::User });
        self.wait("end of the take", |s| s.take.is_none())
    }
}

/// The samples of a 24-bit WAV file, as the fake driver made them.
fn wav(path: &Path) -> Vec<i32> {
    let bytes = fs::read(path).unwrap();
    let data = bytes.windows(4).position(|w| w == b"data").expect("a data chunk") + 4;
    let length = u32::from_le_bytes(bytes[data..data + 4].try_into().unwrap()) as usize;
    let samples = &bytes[data + 4..data + 4 + length];
    samples.as_chunks::<3>().0.iter().map(|&[a, b, c]| i32::from_le_bytes([0, a, b, c]) >> 16).collect()
}

/// Checks every file of a take against the signal of the fake driver, and that no two differ in length. Returns the
/// lengths of the sound and of the silence between, in frames.
fn check(folder: &Path) -> Vec<(bool, usize)> {
    let mut files: Vec<PathBuf> = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path()).collect();
    files.retain(|path| path.extension().is_some_and(|e| e == "wav"));
    files.sort();
    assert_eq!(files.len(), CHANNELS);
    let mut parts: Option<Vec<(bool, usize)>> = None;
    let mut first = None;
    for (channel, file) in files.iter().enumerate() {
        let samples = wav(file);
        let start = *first.get_or_insert(samples[0] - 1);
        let mut found: Vec<(bool, usize)> = Vec::new();
        for (n, &sample) in samples.iter().enumerate() {
            if sample != 0 {
                let position = (start + n as i32) % 509;
                let value = channel as i32 * 512 + position + 1;
                assert_eq!(sample, if channel % 2 == 1 { -value } else { value }, "{file:?}, sample {n}");
            }
            match found.last_mut() {
                Some((sound, length)) if *sound == (sample != 0) => *length += 1,
                _ => found.push((sample != 0, 1)),
            }
        }
        assert_eq!(*parts.get_or_insert(found.clone()), found, "{file:?}");
    }
    parts.unwrap()
}

#[test]
fn lost_audio_becomes_silence_of_the_same_length_in_every_file() {
    let Some(_one) = fake(&[("GAP", "150:4800")]) else { return };
    let recorder = Recorder::start(Format::Wav);
    recorder.wait("gap", |s| s.take.as_ref().is_some_and(|t| t.gaps == 1 && t.elapsed > Duration::from_secs(2)));
    let last = recorder.stop().last_take.unwrap();
    assert_eq!((last.status.gaps, last.status.lost_frames), (1, 4800));
    let parts = check(&last.status.folder);
    assert!(matches!(parts[..], [(true, _), (false, 4800), (true, _)]), "{parts:?}");
}

#[test]
fn a_loss_that_cannot_be_measured_is_said_in_the_window_and_in_the_take() {
    let Some(_one) = fake(&[("PAUSE", "150:1000")]) else { return };
    let recorder = Recorder::start(Format::Wav);
    let status = recorder.wait("warning", |s| s.warning.is_some());
    assert!(status.warning.unwrap().contains("may be missing"));
    let last = recorder.stop().last_take.unwrap();
    assert_eq!((last.status.gaps, last.status.lost_frames), (0, 0));
    let notes = fs::read_to_string(last.status.folder.join("take.txt")).unwrap();
    assert_eq!(notes.matches("may be missing here").count(), 1, "{notes}");
}

#[test]
fn a_driver_that_stops_or_wants_a_restart_costs_no_more_than_the_pause() {
    for (fault, value, reason) in
        [("STOP", "150", "stopped delivering"), ("BUFFER", "150:1024", "has to be opened again")]
    {
        // The device is gone for good: the driver crashes when it is closed.
        let Some(_one) = fake(&[(fault, value), ("CRASH", "release")]) else { return };
        let recorder = Recorder::start(Format::Wav);
        // The driver that is opened after the fault works.
        asio_support::set(&[]);
        let first = recorder.wait("loss", |s| s.last_take.is_some()).last_take.unwrap();
        assert!(!first.expected && first.reason.contains(reason), "{first:?}");
        let status =
            recorder.wait("second take", |s| s.take.as_ref().is_some_and(|t| t.elapsed > Duration::from_millis(500)));
        assert_eq!(status.waiting, None);
        let second = recorder.stop().last_take.unwrap();
        assert!(second.expected);
        assert_ne!(first.status.folder, second.status.folder);
        for take in [&first, &second] {
            assert!(take.status.failed.is_empty());
            let parts = check(&take.status.folder);
            assert!(matches!(parts[..], [(true, _)]), "{fault}: {parts:?}");
        }
    }
}

#[test]
fn mp3_files_of_a_take_with_a_gap_have_the_same_length() {
    let Some(_one) = fake(&[("GAP", "150:4800")]) else { return };
    let recorder = Recorder::start(Format::Mp3);
    recorder.wait("gap", |s| s.take.as_ref().is_some_and(|t| t.gaps == 1 && t.elapsed > Duration::from_secs(2)));
    let last = recorder.stop().last_take.unwrap();
    assert!(last.status.failed.is_empty());
    let sizes: Vec<u64> = fs::read_dir(&last.status.folder)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "mp3"))
        .map(|entry| entry.metadata().unwrap().len())
        .collect();
    assert_eq!(sizes.len(), CHANNELS);
    assert!(sizes[0] > 48_000 && sizes.iter().all(|&size| size == sizes[0]), "{sizes:?}");
}
