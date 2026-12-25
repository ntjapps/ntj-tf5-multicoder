//! A device that goes away, asks to be restarted or does not come back.

mod engine_support;

use std::fs;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use engine_support::{Rig, sample, timing};
use multicoder::engine::{Command, DeviceState, Health, Origin, Timing};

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
    rig.wait("device again", |s| s.waiting.is_some() && matches!(s.device, DeviceState::Running(_)));
    assert_eq!(rig.device.opens(), 5);
    assert_eq!(*rig.journal.lock().unwrap(), ["finished 01 CH 01.wav", "source stopped"]);
    assert_eq!(rig.disk.samples(&first, "01 CH 01.wav").len(), 480);
    assert!(fs::read_to_string(first.join("take.txt")).unwrap().contains("reason: the driver asked for a restart"));

    rig.device.push(480);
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
    rig.wait("device again", |s| matches!(s.device, DeviceState::Running(_)));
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
    rig.engine.send(Command::Close);
    let status = rig.wait("closed device", |s| s.device == DeviceState::Closed);
    assert!(status.take.is_none());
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
    assert!(!rig.engine.shutdown_within(Duration::from_millis(100)));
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
    assert!(!rig.engine.shutdown_within(Duration::from_millis(200)));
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
