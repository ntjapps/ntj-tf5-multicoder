//! The check before a service: recorded like a take, never taken for one, and never in the way of one.

mod engine_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use engine_support::{Rig, sample, timing};
use multicoder::check::{Around, Checker, Grade, Report};
use multicoder::disk::Disk;
use multicoder::engine::{CheckTake, Command, DeviceState, DiskState, Origin, Status, TakeConfig, Timing};
use multicoder::obs::ObsState;

/// One chunk of the engine, 0.1 s.
const CHUNK: u64 = 4800;
const FILE: &str = "01 CH 01.wav";
const LENGTH: Duration = Duration::from_secs(1);

fn expected(frames: std::ops::Range<u64>) -> Vec<i32> {
    frames.map(|n| sample(0, n)).collect()
}

/// A check that waits for its audio.
fn begin(rig: &Rig, config: TakeConfig) {
    rig.engine.send(Command::Check { config, length: LENGTH });
    // The folders are made and the pump has been told: only then the elapsed time can grow.
    rig.wait("check", |s| s.check.is_some_and(|check| check.length == LENGTH));
    let folders = || folders(rig, "recordings").len();
    rig.wait("its folder", |_| folders() == 1);
    // A block of no length changes nothing; one with audio is only seen once the check runs.
    rig.wait("its first audio", |s| {
        let runs = s.check.is_some_and(|check| check.elapsed > Duration::ZERO);
        if !runs {
            rig.device.push(48);
        }
        runs
    });
}

fn finish(rig: &Rig) -> Arc<CheckTake> {
    for _ in 0..10 {
        rig.device.push(CHUNK);
    }
    rig.wait("result", |s| s.last_check.is_some()).last_check.unwrap()
}

fn folders(rig: &Rig, place: &str) -> Vec<PathBuf> {
    let entries = fs::read_dir(rig.folder.path().join(place));
    let mut folders: Vec<PathBuf> = entries.into_iter().flatten().map(|entry| entry.unwrap().path()).collect();
    folders.sort();
    folders
}

fn is_check(folder: &Path) -> bool {
    folder.file_name().unwrap().to_string_lossy().starts_with("Check 20")
}

fn no_checks_left(rig: &Rig) {
    let left = || ["recordings", "copy"].iter().any(|place| folders(rig, place).iter().any(|f| is_check(f)));
    rig.wait("end of the files of the check", |_| !left());
}

fn no_take(status: &Status) {
    assert!(status.take.is_none() && status.last_take.is_none() && status.waiting.is_none(), "{status:?}");
}

#[test]
fn a_check_is_recorded_like_a_take_but_is_none() {
    let rig = Rig::new(timing());
    rig.open();
    let mut config = rig.config_with_copy(&[0, 2]);
    config.tracks[1].name = "Pastor".into();
    begin(&rig, config.clone());
    no_take(&rig.engine.status());
    rig.device.push_after_gap(480, 100);
    let found = finish(&rig);
    let status = rig.engine.status();
    no_take(&status);
    assert_eq!((status.check, status.refused), (None, 0));

    assert_eq!((found.config.clone(), found.length, found.sample_rate), (config, LENGTH, 48_000));
    assert_eq!((found.lost, &found.no_audio, &found.not_written), (100, &None, &None));
    assert!(found.frames >= 48_000 && found.delivered > 40_000 && !found.stumbled, "{found:?}");
    let peaks: Vec<bool> =
        found.peaks.iter().map(|peak| peak.is_some_and(|peak| peak > 0.007 && peak < 0.03)).collect();
    assert_eq!(peaks, [true, true], "{:?}", found.peaks);
    assert_eq!(found.folders.len(), 2);
    for (folder, disk) in found.folders.iter().zip([&rig.disk, &rig.second]) {
        let place = folder.folder.as_ref().unwrap();
        assert!(is_check(place), "{place:?}");
        assert_eq!(folder.files, [FILE, "03 Pastor.wav", "take.txt"]);
        assert!(folder.whole && folder.down.is_none() && folder.failed.is_empty() && folder.finishing.is_some());
        assert_eq!(folder.frames, found.frames);
        for file in &folder.files[..2] {
            assert_eq!(disk.samples(place, file).len() as u64, found.frames);
            assert!(disk.file(place, file).lock().unwrap().finished);
        }
        assert!(fs::read_to_string(place.join("take.txt")).unwrap().contains("not a recording"));
    }
    // The next take knows nothing of it.
    let folder = rig.start(rig.config(&[0]), Origin::User);
    assert!(!is_check(&folder));
    let last = rig.stop();
    assert!(last.expected && last.status.lost_frames == 0);
}

/// Both disks hang, and so does the pump: `queue` is short. All encoders hold a chunk before more comes, so that no folder
/// is full before the other and given up.
fn stuck(rig: &Rig, encoders: u64) {
    for disk in [&rig.disk, &rig.second] {
        disk.stuck.store(true, Ordering::SeqCst);
    }
    for n in 0..5 {
        assert!(rig.device.push(CHUNK));
        if n == 0 {
            let hanging = || rig.disk.hanging.load(Ordering::SeqCst) + rig.second.hanging.load(Ordering::SeqCst);
            rig.wait("encoders that hang", |_| hanging() == encoders);
        }
    }
    rig.wait("a full ring", |s| s.ring_fill > 0.0);
    // That is also so before the pump has got to the chunk that nobody takes.
    thread::sleep(Duration::from_millis(100));
}

fn release(rig: &Rig) {
    for disk in [&rig.disk, &rig.second] {
        disk.stuck.store(false, Ordering::SeqCst);
    }
}

/// The take gets exactly what is delivered after it is shown, whatever still waited for the check.
fn records_from_here(rig: &Rig) {
    rig.wait("an empty ring", |s| s.ring_fill == 0.0);
    let from = rig.device.control.lock().unwrap().frames;
    assert!(rig.device.push(CHUNK));
    let last = rig.stop();
    assert!(last.expected && last.status.failed.is_empty(), "{last:?}");
    assert_eq!(last.status.lost_frames, 0);
    // With so short a queue, one of two folders may be given up again: then it is said, and the other one has it all.
    let whole: Vec<_> = last.status.disks.iter().filter(|disk| disk.whole).collect();
    assert!(!whole.is_empty(), "{last:?}");
    for place in whole {
        let disk = if place.copy { &rig.second } else { &rig.disk };
        let samples = disk.samples(place.folder.as_ref().unwrap(), FILE);
        assert!(samples.ends_with(&expected(from..from + CHUNK)), "{} samples", samples.len());
    }
}

#[test]
fn a_start_does_not_wait_for_a_check_whose_disk_hangs() {
    // Once the disks are known to hang, and once they are not.
    for (origin, stuck_after) in [(Origin::User, Duration::from_secs(60)), (Origin::Obs, Duration::from_millis(1))] {
        for copy in [false, true] {
            let rig = Rig::new(Timing { queue: 2, stuck: stuck_after, together: Duration::from_secs(20), ..timing() });
            rig.open();
            let config = if copy { rig.config_with_copy(&[0, 1]) } else { rig.config(&[0, 1]) };
            begin(&rig, config.clone());
            stuck(&rig, if copy { 4 } else { 2 });
            let folder = rig.start(config, origin);
            assert!(rig.disk.stuck.load(Ordering::SeqCst), "it still hangs");
            let status = rig.engine.status();
            assert!(status.check.is_none() && status.last_check.is_none() && !is_check(&folder));
            assert_eq!(status.take.as_ref().unwrap().origin, origin);
            assert!(status.unfinished.is_empty());
            release(&rig);
            records_from_here(&rig);
            no_checks_left(&rig);
            assert_eq!(folders(&rig, "recordings"), [folder]);
        }
    }
}

/// The pump waited for the disk of the check. The take gets its audio all the same.
#[test]
fn a_take_on_another_disk_records_while_that_of_the_check_hangs() {
    let rig = Rig::new(Timing { queue: 2, ..timing() });
    rig.open();
    begin(&rig, rig.config(&[0]));
    stuck(&rig, 1);
    rig.second.stuck.store(false, Ordering::SeqCst);
    let config = TakeConfig { folder: rig.folder.path().join("copy"), ..rig.config(&[0]) };
    let folder = rig.start(config, Origin::Obs);
    rig.wait("an empty ring", |s| s.ring_fill == 0.0);
    let from = rig.device.control.lock().unwrap().frames;
    assert!(rig.device.push(CHUNK));
    let last = rig.stop();
    assert!(last.expected && last.status.lost_frames == 0, "{last:?}");
    assert!(rig.second.samples(&folder, FILE).ends_with(&expected(from..from + CHUNK)));
    assert!(rig.disk.stuck.load(Ordering::SeqCst), "the other one still hangs");
    release(&rig);
    no_checks_left(&rig);
}

/// One disk is still busy with the check, but nothing is wrong with it.
#[test]
fn a_take_after_a_check_begins_on_both_disks() {
    let rig = Rig::new(Timing { stuck: Duration::from_secs(60), together: Duration::from_secs(20), ..timing() });
    rig.open();
    begin(&rig, rig.config_with_copy(&[0]));
    rig.second.stuck.store(true, Ordering::SeqCst);
    rig.device.push(CHUNK);
    rig.wait("an encoder that is busy", |_| rig.second.hanging.load(Ordering::SeqCst) == 1);
    rig.engine.send(Command::Stop { origin: Origin::User });
    rig.wait("one disk that is done with it", |_| folders(&rig, "recordings").is_empty());
    rig.start(rig.config_with_copy(&[0]), Origin::User);
    let take = rig.engine.status().take.unwrap();
    assert!(take.disks.iter().all(|disk| disk.whole && disk.state == DiskState::Writing), "{:?}", take.disks);
    release(&rig);
    no_checks_left(&rig);
}

#[test]
fn a_start_does_not_wait_for_the_files_of_a_check() {
    let rig = Rig::new(Timing { stuck: Duration::from_secs(60), ..timing() });
    rig.open();
    begin(&rig, rig.config(&[0]));
    rig.disk.stuck.store(true, Ordering::SeqCst);
    for _ in 0..10 {
        rig.device.push(CHUNK);
    }
    let status = rig.wait("end of the audio", |s| s.check.is_some_and(|check| check.finishing));
    no_take(&status);
    rig.start(rig.config(&[0]), Origin::Obs);
    assert!(rig.engine.status().last_check.is_none());
    release(&rig);
    records_from_here(&rig);
    no_checks_left(&rig);
}

#[test]
fn a_start_does_not_wait_for_the_folder_of_a_check() {
    let rig = Rig::new(timing());
    rig.open();
    rig.second.deaf.store(true, Ordering::SeqCst);
    let config = TakeConfig { folder: rig.folder.path().join("copy"), ..rig.config(&[0]) };
    rig.engine.send(Command::Check { config, length: LENGTH });
    rig.wait("check", |s| s.check.is_some());
    rig.start(rig.config(&[0]), Origin::User);
    assert!(rig.second.deaf.load(Ordering::SeqCst));
    records_from_here(&rig);
    rig.second.deaf.store(false, Ordering::SeqCst);
    no_checks_left(&rig);
}

#[test]
fn only_the_user_ends_a_check_and_then_nothing_is_left_of_it() {
    let rig = Rig::new(timing());
    rig.open();
    begin(&rig, rig.config_with_copy(&[0, 1]));
    rig.engine.send(Command::Stop { origin: Origin::Obs });
    rig.settle();
    assert!(rig.engine.status().check.is_some());
    rig.engine.send(Command::Stop { origin: Origin::User });
    let status = rig.wait("end", |s| s.check.is_none());
    no_take(&status);
    assert!(status.last_check.is_none());
    no_checks_left(&rig);
}

#[test]
fn closing_the_program_during_a_check_leaves_nothing_behind() {
    let rig = Rig::new(timing());
    rig.open();
    begin(&rig, rig.config_with_copy(&[0, 1]));
    let Rig { engine, folder, .. } = rig;
    assert!(engine.shutdown_within(Duration::from_secs(20)).0);
    for place in ["recordings", "copy"] {
        assert_eq!(fs::read_dir(folder.path().join(place)).unwrap().count(), 0);
    }
}

#[test]
fn a_mixer_that_goes_away_ends_the_check_and_no_take_waits_for_it() {
    let rig = Rig::new(Timing { queue: 2, ..timing() });
    rig.engine.send(Command::Check { config: rig.config(&[0]), length: LENGTH });
    let status = rig.wait("result", |s| s.last_check.is_some());
    assert!(status.last_check.unwrap().no_audio.is_some());

    let rig2 = Rig::new(Timing { queue: 2, ..timing() });
    rig2.open();
    begin(&rig2, rig2.config(&[0]));
    // Closing the device must not wait for the disk either.
    stuck(&rig2, 1);
    rig2.device.control.lock().unwrap().reopen = true;
    rig2.wait("another try", |_| rig2.device.opens() > 1);
    assert!(rig2.disk.stuck.load(Ordering::SeqCst));
    release(&rig2);
    let status = rig2.wait("result", |s| s.last_check.is_some());
    no_take(&status);
    let found = status.last_check.unwrap();
    assert!(found.no_audio.as_ref().unwrap().contains("removed"), "{found:?}");
    let folder = &found.folders[0];
    assert_eq!(rig2.disk.samples(folder.folder.as_ref().unwrap(), FILE).len() as u64, folder.frames);
    rig2.revive();
    no_take(&rig2.engine.status());
}

#[test]
fn a_disk_that_fails_is_found_and_the_other_one_goes_on() {
    let rig = Rig::new(timing());
    rig.open();
    begin(&rig, rig.config_with_copy(&[0]));
    rig.second.gone.store(true, Ordering::SeqCst);
    rig.device.push(CHUNK);
    let log = folders(&rig, "copy")[0].join("take.txt");
    rig.wait("its last words", |_| fs::read_to_string(&log).unwrap().contains("reason: every file failed"));
    // It would be good again, but one folder is enough to know.
    rig.second.gone.store(false, Ordering::SeqCst);
    thread::sleep(Duration::from_millis(200));
    let found = finish(&rig);
    let [main, copy] = &found.folders[..] else { panic!("{found:?}") };
    assert!(main.whole && main.down.is_none() && main.frames == found.frames);
    assert!(copy.down.as_ref().unwrap().contains("the disk is gone"), "{copy:?}");
    assert_eq!(folders(&rig, "copy").len(), 1, "it is not tried again");

    rig.disk.free.store(1000, Ordering::SeqCst);
    rig.engine.send(Command::Check { config: rig.config(&[0]), length: LENGTH });
    let next = rig.wait("result", |s| s.last_check.as_ref().is_some_and(|last| !Arc::ptr_eq(last, &found)));
    let next = next.last_check.unwrap();
    assert!(next.not_written.as_ref().unwrap().contains("less than 1.0 GB") && next.folders.is_empty());
}

#[test]
fn a_check_leaves_room_for_the_start_of_a_take() {
    let rig = Rig::new(timing());
    rig.open();
    // Enough for a take, but not for what a minute of all channels adds to it, twice.
    rig.disk.free.store(1_080_000_000, Ordering::SeqCst);
    let config = rig.config_with_copy(&[0, 1, 2, 3]);
    let length = Duration::from_secs(60);
    rig.engine.send(Command::Check { config: config.clone(), length });
    rig.wait("its other folder", |_| folders(&rig, "copy").len() == 1);
    assert!(folders(&rig, "recordings").is_empty());
    let folder = rig.start(config, Origin::User);
    assert_eq!(folders(&rig, "recordings"), [folder]);
}

/// A disk that did well and only has to finish: the window must not call it stuck and refuse a start.
#[test]
fn the_disk_of_a_check_that_was_broken_off_is_only_busy() {
    let rig = Rig::new(Timing { stuck: Duration::from_millis(400), leave: Duration::from_secs(3), ..timing() });
    rig.open();
    begin(&rig, rig.config(&[0]));
    rig.disk.stuck.store(true, Ordering::SeqCst);
    rig.device.push(CHUNK);
    rig.wait("an encoder that is busy", |_| rig.disk.hanging.load(Ordering::SeqCst) == 1);
    let ended = Instant::now();
    rig.engine.send(Command::Stop { origin: Origin::User });
    rig.wait("a disk that hangs after all", |s| !s.unfinished_checks.is_empty());
    assert!(ended.elapsed() >= Duration::from_secs(3), "{:?}", ended.elapsed());
    release(&rig);
    no_checks_left(&rig);
}

#[test]
fn a_disk_that_never_finishes_is_named_but_is_no_unfinished_recording() {
    let rig = Rig::new(Timing { leave: Duration::from_millis(200), stuck: Duration::from_millis(100), ..timing() });
    rig.open();
    begin(&rig, rig.config_with_copy(&[0]));
    rig.second.stuck.store(true, Ordering::SeqCst);
    let found = finish(&rig);
    let [main, copy] = &found.folders[..] else { panic!("{found:?}") };
    assert!(main.finishing.is_some() && main.down.is_none());
    assert!(copy.finishing.is_none() && copy.down.is_some());
    let status = rig.wait("its folder", |s| !s.unfinished_checks.is_empty());
    assert!(status.unfinished_checks == [copy.folder.clone().unwrap()] && status.unfinished.is_empty());

    let folder = rig.start(rig.config_with_copy(&[0]), Origin::User);
    rig.device.push(CHUNK);
    let last = rig.stop();
    assert!(last.unfinished.is_empty(), "{last:?}");
    assert_eq!(rig.disk.samples(&folder, FILE).len() as u64, CHUNK);
}

#[test]
fn no_check_begins_during_a_take() {
    let rig = Rig::new(timing());
    rig.open();
    rig.start(rig.config(&[0]), Origin::User);
    rig.engine.send(Command::Check { config: rig.config(&[0]), length: LENGTH });
    rig.settle();
    let status = rig.engine.status();
    assert!(status.take.is_some() && status.check.is_none());
    rig.stop();
    assert_eq!(folders(&rig, "recordings").len(), 1);
}

/// A check with real files, and with the facts that a test cannot have in a second.
fn checked() -> (Rig, CheckTake) {
    let rig = Rig::new(timing());
    rig.disk.real.store(true, Ordering::SeqCst);
    rig.second.real.store(true, Ordering::SeqCst);
    rig.open();
    begin(&rig, rig.config_with_copy(&[0, 1]));
    let mut found = (*finish(&rig)).clone();
    (found.took, found.delivered, found.awake) = (Duration::from_secs(10), 480_000, Some(true));
    (rig, found)
}

fn checker(found: CheckTake) -> Checker {
    let around = Around { on_battery: Some(false), obs: Some(ObsState::Connected { recording: false }) };
    let look = |path: &Path| {
        let volume = Some(u64::from(path.ends_with("copy")));
        Disk { free: Some(100 << 30), volume, ..Disk::default() }
    };
    Checker::start(Arc::new(found), around, Arc::new(look))
}

fn report(checker: &Checker) -> Report {
    let limit = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(report) = checker.answer() {
            return report;
        }
        assert!(Instant::now() < limit, "no report");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn after_a_good_check_exactly_its_own_files_are_deleted() {
    let (rig, found) = checked();
    let foreign = found.folders[1].folder.as_ref().unwrap().join("mine.txt");
    fs::write(&foreign, "x").unwrap();
    let report = report(&checker(found.clone()));
    assert_eq!(report.overall(), Grade::Good, "{report:#?}");
    assert!(folders(&rig, "recordings").is_empty());
    assert_eq!(report.kept, [found.folders[1].folder.clone().unwrap()], "it is not empty");
    let rest: Vec<PathBuf> = fs::read_dir(&report.kept[0]).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(rest, [foreign]);
}

#[test]
fn after_a_check_with_a_fault_all_files_stay() {
    let (rig, found) = checked();
    let [main, copy] = [0, 1].map(|n| found.folders[n].folder.clone().unwrap());
    let file = main.join(FILE);
    let bytes = fs::read(&file).unwrap();
    fs::write(&file, &bytes[..bytes.len() - 3]).unwrap();
    let report = report(&checker(found));
    assert_eq!(report.overall(), Grade::Bad);
    assert_eq!(report.kept, [main.clone(), copy.clone()]);
    assert!([main, copy].iter().all(|folder| fs::read_dir(folder).unwrap().count() == 3));
    drop(rig);
}

#[test]
fn a_report_that_nobody_waits_for_deletes_the_files() {
    let (rig, found) = checked();
    fs::write(found.folders[0].folder.as_ref().unwrap().join(FILE), "damaged").unwrap();
    drop(checker(found));
    no_checks_left(&rig);

    // Also when the report was ready, and nobody had asked for it yet.
    let (rig, found) = checked();
    fs::write(found.folders[0].folder.as_ref().unwrap().join(FILE), "damaged").unwrap();
    let checker = checker(found);
    thread::sleep(Duration::from_millis(500));
    drop(checker);
    no_checks_left(&rig);
}

#[test]
fn a_check_on_a_device_that_was_closed_says_so() {
    let rig = Rig::new(timing());
    rig.open();
    begin(&rig, rig.config(&[0]));
    rig.engine.send(Command::Close);
    let status = rig.wait("closed", |s| s.device == DeviceState::Closed);
    assert!(status.check.is_none() && status.last_check.is_none());
    no_checks_left(&rig);
}
