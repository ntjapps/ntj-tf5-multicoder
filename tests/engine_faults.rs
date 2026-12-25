//! A device that goes away, asks to be restarted or does not come back.

mod engine_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use engine_support::{Rig, sample, timing};
use multicoder::engine::{Command, DeviceState, Health, Origin, START_FAILED, Timing, Writing};

#[test]
fn a_silent_device_ends_the_take_and_it_goes_on_in_a_new_one_when_audio_returns() {
    let rig = Rig::new(Timing { stall: Duration::from_millis(500), ..timing() });
    rig.open();
    let first = rig.start(rig.config(&[0]), Origin::Obs);
    rig.device.push(480);
    // Nothing more arrives: the watchdog ends the take and keeps trying.
    let status = rig.wait("loss", |s| s.take.is_none() && s.waiting.is_some());
    let last = status.last_take.unwrap();
    assert!(!last.expected && last.reason.contains("stopped delivering"));
    assert_eq!(status.waiting, Some(Origin::Obs));
    assert_eq!(rig.disk.samples(&first, "01 CH 01.wav"), (0..480).map(|n| sample(0, n)).collect::<Vec<_>>());

    // A device that opens but delivers nothing leaves no empty folders behind.
    rig.wait("more attempts", |_| rig.device.opens() >= 3);
    assert_eq!(fs::read_dir(first.parent().unwrap()).unwrap().count(), 1);

    let status = rig.wait("the next take", |s| {
        rig.device.push(48);
        s.take.is_some()
    });
    let take = status.take.unwrap();
    assert_ne!(take.folder, first);
    assert_eq!(take.origin, Origin::Obs);
    assert_eq!(status.waiting, None);
}

#[test]
fn a_reset_request_saves_the_files_first_and_survives_failed_attempts() {
    let rig = Rig::new(timing());
    rig.open();
    let first = rig.start(rig.config(&[0]), Origin::User);
    rig.device.push(480);
    {
        let mut control = rig.device.control.lock().unwrap();
        control.fail_opens = 3;
        control.reopen = true;
    }
    rig.wait("device again", |s| s.waiting.is_some() && rig.device.opens() == 5);
    assert_eq!(*rig.journal.lock().unwrap(), ["finished 01 CH 01.wav", "source stopped"]);
    assert_eq!(rig.disk.samples(&first, "01 CH 01.wav").len(), 480);
    assert!(
        fs::read_to_string(first.join("take.txt"))
            .unwrap()
            .contains("reason: the device was removed or has to be opened again")
    );

    rig.wait("the opened device", |_| rig.device.push(480));
    let second = rig.wait("the next take", |s| s.take.is_some()).take.unwrap().folder;
    rig.device.push(480);
    rig.stop();
    // The block that showed the device to be alive may or may not be part of the new take.
    let samples = rig.disk.samples(&second, "01 CH 01.wav");
    assert!(samples.len() <= 960 && samples.ends_with(&(960..1440).map(|n| sample(0, n)).collect::<Vec<_>>()));
}

#[test]
fn stopping_while_the_device_is_away_cancels_the_waiting_take() {
    let rig = Rig::new(timing());
    rig.open();
    rig.start(rig.config(&[0]), Origin::User);
    {
        let mut control = rig.device.control.lock().unwrap();
        control.fail_opens = u32::MAX;
        control.reopen = true;
    }
    rig.wait("loss", |s| s.waiting == Some(Origin::User));
    rig.engine.send(Command::Stop { origin: Origin::Obs });
    // Stopping another origin's take changes nothing; OBS cannot take over what the user wants either.
    rig.engine.send(Command::Start { config: rig.config(&[0]), origin: Origin::Obs });
    thread::sleep(Duration::from_millis(100));
    assert_eq!(rig.engine.status().waiting, Some(Origin::User));
    rig.engine.send(Command::Stop { origin: Origin::User });
    rig.wait("no waiting take", |s| s.waiting.is_none());

    rig.device.control.lock().unwrap().fail_opens = 0;
    rig.revive();
    rig.device.push(480);
    thread::sleep(Duration::from_millis(100));
    assert!(rig.engine.status().take.is_none());
}

#[test]
fn a_record_command_before_the_device_is_there_starts_once_it_is() {
    let rig = Rig::new(timing());
    rig.device.control.lock().unwrap().fail_opens = 4;
    rig.engine.send(Command::Open { driver: "fake".into() });
    rig.engine.send(Command::Start { config: rig.config(&[0]), origin: Origin::User });
    rig.wait("waiting take", |s| s.waiting == Some(Origin::User));
    let status = rig.wait("take", |s| {
        rig.device.push(48);
        s.take.is_some()
    });
    assert_eq!(status.waiting, None);
    assert_eq!(status.warning.as_deref(), Some("The recording has started."));
    rig.engine.send(Command::Close);
    let status = rig.wait("closed device", |s| s.device == DeviceState::Closed);
    assert!(status.take.is_none() && status.warning.is_none());
    assert_eq!(status.last_take.unwrap().reason, "the device was closed");
}

#[test]
fn a_driver_that_hangs_while_it_is_closed_is_not_shown_as_recording() {
    let rig = Rig::new(Timing { silent: Duration::from_millis(300), ..timing() });
    rig.open();
    let folder = rig.start(rig.config(&[0]), Origin::User);
    rig.device.push(480);
    {
        let mut control = rig.device.control.lock().unwrap();
        control.hangs = true;
        control.reopen = true;
    }
    let status = rig.wait("silence of the engine", |s| s.health == Health::Silent);
    assert!(status.take.is_none() && matches!(status.device, DeviceState::Lost { .. }), "{status:?}");
    assert_eq!(status.waiting, Some(Origin::User));
    assert!(!status.last_take.unwrap().expected);
    assert!(rig.disk.file(&folder, "01 CH 01.wav").lock().unwrap().finished);
    // The program can still be closed.
    assert!(!rig.engine.shutdown_within(Duration::from_millis(100)).0);
    rig.device.control.lock().unwrap().hangs = false;
}

#[test]
fn closing_the_program_waits_for_the_files_but_not_for_the_driver() {
    let rig = Rig::new(timing());
    rig.open();
    let folder = rig.start(rig.config(&[0]), Origin::User);
    rig.device.push(480);
    rig.disk.stuck.store(true, Ordering::SeqCst);
    rig.device.control.lock().unwrap().hangs = true;
    let stuck = rig.disk.stuck.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(600));
        stuck.store(false, Ordering::SeqCst);
    });
    assert!(!rig.engine.shutdown_within(Duration::from_millis(200)).0);
    assert!(rig.disk.file(&folder, "01 CH 01.wav").lock().unwrap().finished);
    rig.device.control.lock().unwrap().hangs = false;
}

#[test]
fn a_disk_that_goes_away_is_waited_for() {
    let rig = Rig::new(Timing { healthy: Duration::from_millis(100), ..timing() });
    rig.open();
    let first = rig.start(rig.config(&[0, 1]), Origin::Obs);
    for _ in 0..30 {
        rig.device.push(480);
    }
    rig.wait("some audio", |s| s.take.as_ref().is_some_and(|t| t.elapsed >= Duration::from_millis(300)));
    rig.disk.gone.store(true, Ordering::SeqCst);
    let status = rig.wait("loss of the disk", |s| {
        rig.device.push(480);
        s.waiting.is_some()
    });
    assert_eq!(status.waiting, Some(Origin::Obs));
    assert_eq!(status.last_take.unwrap().reason, "every file failed");
    thread::sleep(Duration::from_millis(100));
    rig.disk.gone.store(false, Ordering::SeqCst);
    let second = rig.wait("the next take", |s| s.take.is_some()).take.unwrap();
    assert_ne!(second.folder, first);
    assert_eq!(second.origin, Origin::Obs);
    assert!(rig.stop().expected);
}

#[test]
fn what_was_said_about_a_waiting_take_is_taken_back_with_it() {
    let rig = Rig::new(timing());
    rig.open();
    rig.start(rig.config(&[0]), Origin::User);
    {
        let mut control = rig.device.control.lock().unwrap();
        control.fail_opens = u32::MAX;
        control.reopen = true;
    }
    rig.wait("promise", |s| s.warning.as_ref().is_some_and(|w| w.contains("goes on in a new folder")));
    rig.engine.send(Command::Stop { origin: Origin::User });
    rig.wait("silence about it", |s| s.waiting.is_none() && s.warning.is_none());
}

#[test]
fn a_device_without_audio_is_never_running_and_a_take_waits_for_it() {
    let rig = Rig::new(Timing { stall: Duration::from_millis(100), ..timing() });
    rig.engine.send(Command::Open { driver: "fake".into() });
    let mut lost = false;
    rig.wait("some attempts", |s| {
        assert!(!matches!(s.device, DeviceState::Running(_)), "{s:?}");
        lost |= matches!(&s.device, DeviceState::Lost { reason, .. } if reason.contains("delivers no audio"));
        lost && rig.device.opens() >= 3
    });
    rig.engine.send(Command::Start { config: rig.config(&[0]), origin: Origin::User });
    let opens = rig.device.opens();
    rig.wait("more attempts", |s| {
        assert!(s.take.is_none(), "{s:?}");
        s.waiting == Some(Origin::User) && rig.device.opens() >= opens + 2
    });
    assert!(!rig.config(&[0]).folder.exists());
    rig.wait("take", |s| {
        rig.device.push(48);
        s.take.is_some() && matches!(s.device, DeviceState::Running(_))
    });
}

#[test]
fn a_stuck_disk_is_told_from_a_recording_first_as_stalled_then_as_losing() {
    let rig =
        Rig::new(Timing { ring: Duration::from_millis(300), stuck: Duration::from_millis(200), queue: 1, ..timing() });
    rig.open();
    let folder = rig.start(rig.config(&[0, 1]), Origin::User);
    let push = || {
        let fitted = rig.device.push(480);
        thread::sleep(Duration::from_millis(2));
        fitted
    };
    rig.wait("recording", |s| {
        push() && s.writing == Writing::Fine && s.take.as_ref().unwrap().elapsed.as_millis() > 50
    });
    rig.disk.stuck.store(true, Ordering::SeqCst);
    while push() {}
    let status = rig.wait("loss", |s| {
        push();
        s.writing == Writing::Losing && s.take.as_ref().unwrap().lost_frames > 4800
    });
    assert!(status.ring_fill > 0.9 && status.health == Health::Working, "{status:?}");
    // Blocks that carry nothing do not overflow the ring: the disk is stuck, but nothing more is lost.
    rig.wait("stall", |s| {
        rig.device.push(0);
        s.writing == Writing::Stalled
    });
    rig.disk.stuck.store(false, Ordering::SeqCst);
    let status = rig.wait("recording again", |s| {
        push();
        s.writing == Writing::Fine && s.take.as_ref().unwrap().gaps > 0
    });
    assert!(status.take.unwrap().lost_frames > 4800);
    rig.stop();
    assert_eq!(rig.disk.samples(&folder, "01 CH 01.wav").len(), rig.disk.samples(&folder, "02 CH 02.wav").len());
}

#[test]
fn a_lost_take_is_shown_as_finishing_while_the_disk_is_slow() {
    let rig = Rig::new(timing());
    rig.open();
    rig.start(rig.config(&[0]), Origin::User);
    rig.disk.stuck.store(true, Ordering::SeqCst);
    rig.device.push(9600);
    rig.device.control.lock().unwrap().reopen = true;
    let status = rig.wait("finishing", |s| s.finishing);
    assert!(status.take.is_some() && matches!(status.device, DeviceState::Lost { .. }), "{status:?}");
    rig.disk.stuck.store(false, Ordering::SeqCst);
    assert!(!rig.wait("waiting", |s| s.take.is_none()).finishing);
}

/// A take whose disk hangs until all memory is full, and longer.
fn losing_take() -> (Rig, PathBuf) {
    let rig =
        Rig::new(Timing { ring: Duration::from_millis(300), stuck: Duration::from_millis(200), queue: 1, ..timing() });
    rig.open();
    let folder = rig.start(rig.config(&[0]), Origin::User);
    rig.device.push(480);
    rig.disk.stuck.store(true, Ordering::SeqCst);
    let status = rig.wait("loss", |s| {
        rig.device.push(4800);
        s.writing == Writing::Losing && s.take.as_ref().unwrap().lost_frames > 48_000
    });
    assert!(status.warning.unwrap().contains("Audio is being lost"));
    (rig, folder)
}

/// Frames made by the device that are in neither the file nor the count of lost ones.
fn unaccounted(rig: &Rig, folder: &Path, made: u64, lost: u64) -> u64 {
    made - lost - rig.disk.samples(folder, "01 CH 01.wav").iter().filter(|&&s| s != 0).count() as u64
}

#[test]
fn audio_lost_at_the_end_of_a_take_is_not_forgotten() {
    // Files that take longer than 5 s have a warning of their own, which must not replace this one.
    for hold in [100, 5600] {
        let (rig, folder) = losing_take();
        let made = rig.device.control.lock().unwrap().frames;
        rig.engine.send(Command::Stop { origin: Origin::User });
        rig.wait("finishing", |s| s.finishing);
        // Lost after Stop: not part of the take.
        assert!(!rig.device.push(96_000));
        thread::sleep(Duration::from_millis(hold));
        rig.disk.stuck.store(false, Ordering::SeqCst);
        let status = rig.wait("end", |s| s.take.is_none());
        let last = status.last_take.unwrap();
        assert!(last.expected && last.status.gaps > 0, "{last:?}");
        assert_eq!(unaccounted(&rig, &folder, made, last.status.lost_frames), 0);
        assert!(last.reason.starts_with("stopped; the last ") && last.reason.ends_with(" s were lost"), "{last:?}");
        assert!(last.end_missing);
        assert!(status.warning.unwrap().starts_with("The end of the recording is missing: the last "));
        let text = fs::read_to_string(folder.join("take.txt")).unwrap();
        // On a busy computer the ring may overflow once before the disk holds everything up. That loss is silence in
        // the file, and only the rest is the end.
        let silent = rig.disk.samples(&folder, "01 CH 01.wav").iter().filter(|&&s| s == 0).count() as u64;
        let missing = last.status.lost_frames - silent;
        assert!(missing > 0 && text.contains(&format!("the end is missing: {missing} frames")), "{text}");
        assert!(text.contains(&format!("gaps: {}, {silent} frames of silence", last.status.gaps)), "{text}");
    }
}

#[test]
fn what_was_said_before_a_slow_end_is_said_again_after_it() {
    let rig = Rig::new(timing());
    rig.open();
    rig.start(rig.config(&[0]), Origin::User);
    rig.device.push(480);
    rig.device.push_after_gap(480, 100);
    rig.wait("warning", |s| s.warning.as_ref().is_some_and(|w| w.contains("The driver lost audio")));
    rig.disk.stuck.store(true, Ordering::SeqCst);
    rig.engine.send(Command::Stop { origin: Origin::User });
    rig.wait("slow end", |s| s.warning.as_ref().is_some_and(|w| w.contains("Still writing the files")));
    rig.disk.stuck.store(false, Ordering::SeqCst);
    let status = rig.wait("end", |s| s.take.is_none());
    assert!(status.warning.unwrap().contains("The driver lost audio"));
}

#[test]
fn a_lost_device_tells_of_the_lost_end_too() {
    let (rig, _) = losing_take();
    rig.device.control.lock().unwrap().reopen = true;
    rig.wait("finishing", |s| s.finishing);
    rig.disk.stuck.store(false, Ordering::SeqCst);
    let last = rig.wait("loss of the device", |s| s.waiting.is_some()).last_take.unwrap();
    assert!(!last.expected && last.status.lost_frames > 48_000, "{last:?}");
    assert!(last.reason.contains("opened again; the last ") && last.reason.ends_with(" s were lost"), "{last:?}");
}

#[test]
fn a_stop_while_a_lost_take_is_finished_keeps_it_from_going_on() {
    for origin in [Origin::User, Origin::Obs] {
        let rig = Rig::new(timing());
        rig.open();
        rig.start(rig.config(&[0]), Origin::Obs);
        rig.disk.stuck.store(true, Ordering::SeqCst);
        rig.device.push(4800);
        rig.device.control.lock().unwrap().reopen = true;
        rig.wait("finishing", |s| s.finishing);
        rig.engine.send(Command::Stop { origin });
        rig.disk.stuck.store(false, Ordering::SeqCst);
        rig.wait("end", |s| s.take.is_none() && s.waiting.is_none());
        rig.revive();
        rig.device.push(4800);
        thread::sleep(Duration::from_millis(200));
        let status = rig.engine.status();
        assert!(status.take.is_none() && status.waiting.is_none(), "{status:?}");
    }
}

#[test]
fn what_is_lost_after_stop_is_not_missing_in_the_take() {
    let rig = Rig::new(Timing { ring: Duration::from_millis(300), queue: 1, ..timing() });
    rig.open();
    let folder = rig.start(rig.config(&[0]), Origin::User);
    // Before the first block: not part of the take either.
    rig.device.push_after_gap(480, 999);
    rig.disk.stuck.store(true, Ordering::SeqCst);
    rig.device.push(480);
    rig.engine.send(Command::Stop { origin: Origin::User });
    rig.wait("finishing", |s| s.finishing);
    while rig.device.push(4800) {}
    rig.disk.stuck.store(false, Ordering::SeqCst);
    let status = rig.wait("end", |s| s.take.is_none());
    let last = status.last_take.unwrap();
    assert_eq!((last.reason.as_str(), last.status.lost_frames, last.status.gaps), ("stopped", 0, 0));
    assert_eq!((status.warning, rig.disk.samples(&folder, "01 CH 01.wav").len()), (None, 960));
    assert!(fs::read_to_string(folder.join("take.txt")).unwrap().contains("full buffer: 0 frames"));
}

#[test]
fn a_start_from_obs_that_fails_is_tried_again_until_it_works_or_is_stopped() {
    let rig = Rig::new(timing());
    rig.open();
    for origin in [Origin::User, Origin::Obs] {
        rig.disk.gone.store(true, Ordering::SeqCst);
        rig.engine.send(Command::Start { config: rig.config(&[0]), origin: Origin::Obs });
        let status = rig.wait("another attempt", |s| s.waiting == Some(Origin::Obs));
        let warning = status.warning.unwrap();
        assert!(warning.starts_with(START_FAILED) && warning.ends_with("Trying again."), "{warning}");
        assert_eq!(status.refused, 0);
        thread::sleep(Duration::from_millis(200));
        let folders = fs::read_dir(rig.config(&[0]).folder).unwrap().count();
        // A stop wins, whoever it comes from.
        rig.engine.send(Command::Stop { origin });
        rig.wait("end of the attempts", |s| s.waiting.is_none() && s.warning.is_none());
        rig.disk.gone.store(false, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(300));
        assert!(rig.engine.status().take.is_none());
        assert_eq!(folders, 0, "attempts leave no folders");
    }
    rig.disk.free.store(999_999_999, Ordering::SeqCst);
    rig.engine.send(Command::Start { config: rig.config(&[0]), origin: Origin::Obs });
    rig.wait("another attempt", |s| s.waiting.is_some());
    rig.disk.free.store(1_000_000_000, Ordering::SeqCst);
    let take = rig.wait("take", |s| s.take.is_some()).take.unwrap();
    assert_eq!(take.origin, Origin::Obs);
}

#[test]
fn a_device_at_another_rate_than_it_says_is_reported() {
    let rig = Rig::new(Timing { rate_window: Duration::from_millis(200), ..timing() });
    rig.open();
    // Delivers so many frames per second of the clock.
    let run = |rate: u64, what: &str, until: &dyn Fn(Option<u32>) -> bool| {
        let (since, mut sent) = (Instant::now(), 0);
        rig.wait(what, |s| {
            let due = since.elapsed().as_micros() as u64 * rate / 1_000_000;
            rig.device.push(due - sent);
            sent = due;
            until(s.real_rate) && since.elapsed() > Duration::from_millis(900)
        })
    };
    run(48_000, "nothing at the right rate", &|real| real.is_none());
    for (rate, near) in [(44_100, 43_000..45_000), (52_000, 51_000..53_000)] {
        let status = run(rate, "report", &|real| real.is_some_and(|real| near.contains(&real)));
        // It is not told as another problem, and nothing is refused for it.
        assert!(status.warning.is_none() && matches!(status.device, DeviceState::Running(_)), "{status:?}");
        run(48_000, "end of the report", &|real| real.is_none());
    }
    run(44_100, "report", &|real| real.is_some());
    let folder = rig.start(rig.config(&[0]), Origin::User);
    rig.stop();
    let text = fs::read_to_string(folder.join("take.txt")).unwrap();
    assert!(text.contains("but says 48000 Hz"), "{text}");
}

#[test]
fn leaps_without_end_are_noted_once_in_a_while() {
    let rig = Rig::new(timing());
    rig.open();
    for _ in 0..2 {
        let folder = rig.start(rig.config(&[0]), Origin::User);
        rig.device.control.lock().unwrap().leaps = true;
        rig.wait("warning", |s| s.warning.as_ref().is_some_and(|w| w.contains("The driver stumbled")));
        thread::sleep(Duration::from_millis(300));
        rig.device.control.lock().unwrap().leaps = false;
        rig.stop();
        let text = fs::read_to_string(folder.join("take.txt")).unwrap();
        assert_eq!(text.matches("count of samples leapt").count(), 1, "{text}");
    }
}
