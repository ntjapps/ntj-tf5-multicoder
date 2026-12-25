//! Takes: what ends up in the files, gaps, failing tracks, the disk.

mod engine_support;

use std::fs;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use engine_support::{CHANNELS, Fault, Rig, sample, timing};
use multicoder::engine::{Command, DeviceState, Origin, START_FAILED, Timing};

fn expected(channel: usize, frames: std::ops::Range<u64>) -> Vec<i32> {
    frames.map(|n| sample(channel, n)).collect()
}

#[test]
fn every_ticked_input_gets_its_own_file_with_every_sample() {
    let rig = Rig::new(timing());
    rig.open();
    let mut config = rig.config(&[2, 0]);
    config.tracks[0].name = "  Lead/Vocal ".into();
    let folder = rig.start(config, Origin::User);
    // More than one chunk of 100 ms, and a rest.
    for _ in 0..23 {
        assert!(rig.device.push(480));
    }
    let last = rig.stop();

    assert_eq!(rig.disk.samples(&folder, "03 Lead_Vocal.wav"), expected(2, 0..23 * 480));
    assert_eq!(rig.disk.samples(&folder, "01 CH 01.wav"), expected(0, 0..23 * 480));
    assert!(rig.disk.file(&folder, "01 CH 01.wav").lock().unwrap().finished);
    assert_eq!(rig.disk.files.lock().unwrap().len(), 2);
    assert!(last.expected);
    assert_eq!(last.reason, "stopped");
    assert_eq!((last.status.tracks, last.status.gaps, last.status.lost_frames), (2, 0, 0));
    assert_eq!(last.status.elapsed, Duration::from_millis(230));

    let text = fs::read_to_string(folder.join("take.txt")).unwrap();
    for part in ["driver: fake", "sample rate: 48000 Hz", "03 Lead_Vocal.wav  (input 3, In 3)", "reason: stopped"] {
        assert!(text.contains(part), "{part:?} is missing in {text}");
    }
}

#[test]
fn lost_audio_becomes_silence_of_the_same_length_on_every_track() {
    let rig = Rig::new(timing());
    rig.open();
    let folder = rig.start(rig.config(&[0, 1]), Origin::User);
    // Lost before the take: not part of it.
    rig.device.push_after_gap(480, 999);
    rig.device.push_after_gap(480, 100);
    let last = rig.stop();

    for (channel, name) in [(0, "01 CH 01.wav"), (1, "02 CH 02.wav")] {
        let samples = rig.disk.samples(&folder, name);
        assert_eq!(samples.len(), 1060);
        assert_eq!(samples[..480], expected(channel, 999..1479));
        assert_eq!(samples[480..580], [0; 100]);
        assert_eq!(samples[580..], expected(channel, 1579..2059));
    }
    assert_eq!((last.status.gaps, last.status.lost_frames), (1, 100));
    assert!(fs::read_to_string(folder.join("take.txt")).unwrap().contains("lost 100 frames"));
}

#[test]
fn a_disk_that_hangs_costs_the_same_audio_on_every_track_and_nothing_shifts() {
    let rig = Rig::new(Timing { ring: Duration::from_millis(200), queue: 1, ..timing() });
    rig.open();
    let folder = rig.start(rig.config(&[0, 1, 2, 3]), Origin::User);
    rig.disk.stuck.store(true, Ordering::SeqCst);
    let mut dropped = 0;
    for _ in 0..200 {
        dropped += u32::from(!rig.device.push(480));
    }
    assert!(dropped > 0);
    rig.wait("warning", |s| s.warning.as_ref().is_some_and(|w| w.contains("too slow")));
    rig.disk.stuck.store(false, Ordering::SeqCst);
    // The block that fits again carries the size of the hole.
    while !rig.device.push(480) {
        thread::sleep(Duration::from_millis(1));
    }
    let last = rig.stop();

    let total = rig.device.control.lock().unwrap().frames;
    for channel in 0..CHANNELS {
        let samples = rig.disk.samples(&folder, &format!("{0:02} CH {0:02}.wav", channel + 1));
        assert_eq!(samples.len() as u64, total);
        let silent = samples.iter().filter(|&&s| s == 0).count() as u64;
        assert_eq!(silent, last.status.lost_frames);
        assert!(samples.iter().enumerate().all(|(n, &s)| s == 0 || s == sample(channel, n as u64)));
    }
    assert!(last.status.lost_frames > 0);
}

#[test]
fn a_failing_track_does_not_stop_the_others() {
    let rig = Rig::new(timing());
    rig.disk.fault("01", Fault::WriteAfter(4800));
    rig.disk.fault("02", Fault::PanicAfter(4800));
    rig.disk.fault("03", Fault::Create);
    rig.open();
    // Input 10 does not exist on this device.
    let folder = rig.start(rig.config(&[0, 1, 2, 3, 9]), Origin::User);
    for _ in 0..30 {
        rig.device.push(480);
    }
    rig.wait("failed tracks", |s| s.take.as_ref().is_some_and(|t| t.failed.len() == 4));
    let last = rig.stop();

    assert_eq!(rig.disk.samples(&folder, "04 CH 04.wav"), expected(3, 0..30 * 480));
    assert_eq!(rig.disk.samples(&folder, "01 CH 01.wav").len(), 4800);
    // What a failed file holds is still closed properly.
    assert!(rig.disk.file(&folder, "01 CH 01.wav").lock().unwrap().finished);
    let mut failed: Vec<&str> = last.status.failed.iter().map(|(file, _)| &file[..2]).collect();
    failed.sort_unstable();
    assert_eq!(failed, ["01", "02", "03", "10"]);
    assert_eq!(last.status.tracks, 5);
    assert!(last.expected);
}

#[test]
fn a_take_without_a_working_file_ends() {
    let rig = Rig::new(timing());
    rig.disk.fault("0", Fault::WriteAfter(0));
    rig.open();
    rig.start(rig.config(&[0, 1]), Origin::User);
    for _ in 0..12 {
        rig.device.push(480);
    }
    let status = rig.wait("end of the take", |s| s.take.is_none());
    let last = status.last_take.unwrap();
    assert_eq!((last.reason.as_str(), last.expected), ("every file failed", false));
    assert_eq!(status.waiting, None);
}

#[test]
fn the_disk_guard_refuses_to_start_and_ends_a_take_cleanly() {
    let rig = Rig::new(timing());
    rig.open();
    rig.disk.free.store(999_999_999, Ordering::SeqCst);
    rig.engine.send(Command::Start { config: rig.config(&[0]), origin: Origin::User });
    let status = rig.wait("refusal", |s| s.warning.as_ref().is_some_and(|w| w.starts_with(START_FAILED)));
    assert!(status.take.is_none() && status.waiting.is_none());
    assert!(!rig.folder.path().join("recordings").exists());

    rig.disk.free.store(1_000_000_000, Ordering::SeqCst);
    let folder = rig.start(rig.config(&[0]), Origin::User);
    rig.device.push(480);
    rig.disk.free.store(499_999_999, Ordering::SeqCst);
    let last = rig.wait("end of the take", |s| s.take.is_none()).last_take.unwrap();
    assert_eq!((last.reason.as_str(), last.expected), ("the disk is nearly full", false));
    assert_eq!(rig.disk.samples(&folder, "01 CH 01.wav").len(), 480);
    assert!(rig.disk.file(&folder, "01 CH 01.wav").lock().unwrap().finished);
}

#[test]
fn a_folder_is_never_used_twice_and_files_are_checkpointed() {
    let rig = Rig::new(timing());
    rig.open();
    let first = rig.start(rig.config(&[0]), Origin::User);
    let file = rig.disk.file(&first, "01 CH 01.wav");
    rig.wait("checkpoints without audio", |_| file.lock().unwrap().checkpoints >= 2);
    rig.stop();
    let second = rig.start(rig.config(&[0]), Origin::User);
    rig.stop();
    assert_ne!(first, second);
    assert!(first.join("take.txt").exists() && second.join("take.txt").exists());
}

#[test]
fn shutting_down_or_dropping_the_engine_finishes_the_files() {
    for drop_only in [false, true] {
        let rig = Rig::new(timing());
        rig.open();
        let folder = rig.start(rig.config(&[1]), Origin::User);
        rig.device.push(480);
        if drop_only {
            drop(rig.engine);
        } else {
            rig.engine.shutdown();
        }
        assert_eq!(rig.disk.samples(&folder, "02 CH 02.wav"), expected(1, 0..480));
        assert!(fs::read_to_string(folder.join("take.txt")).unwrap().contains("reason: the program was closed"));
        // The files are safe before the driver is touched.
        assert_eq!(*rig.journal.lock().unwrap(), ["finished 02 CH 02.wav", "source stopped"]);
    }
}

#[test]
fn obs_stops_only_its_own_take_and_the_user_stops_any() {
    let rig = Rig::new(timing());
    rig.open();
    let folder = rig.start(rig.config(&[0]), Origin::User);
    rig.engine.send(Command::Stop { origin: Origin::Obs });
    rig.engine.send(Command::Start { config: rig.config(&[1]), origin: Origin::Obs });
    rig.engine.send(Command::Open { driver: "another".into() });
    rig.settle();
    let status = rig.engine.status();
    let take = status.take.unwrap();
    assert_eq!((take.folder, take.origin), (folder, Origin::User));
    assert!(matches!(status.device, DeviceState::Running(info) if info.driver == "fake"));
    assert_eq!(rig.device.opens(), 1);
    rig.stop();

    rig.start(rig.config(&[0]), Origin::Obs);
    rig.engine.send(Command::Stop { origin: Origin::Obs });
    rig.wait("end of the take", |s| s.take.is_none());
    rig.start(rig.config(&[0]), Origin::Obs);
    assert!(rig.stop().expected);
}

#[test]
fn a_device_at_another_rate_is_refused() {
    let rig = Rig::new(timing());
    rig.device.control.lock().unwrap().rate = 96_000;
    rig.engine.send(Command::Open { driver: "fake".into() });
    let status = rig.wait("refusal", |s| matches!(s.device, DeviceState::Lost { .. }));
    assert!(matches!(status.device, DeviceState::Lost { reason, .. } if reason.contains("96000 Hz")));
    rig.device.control.lock().unwrap().rate = 44_100;
    let status = rig.revive();
    assert!(matches!(status.device, DeviceState::Running(info) if info.sample_rate == 44_100));
}
