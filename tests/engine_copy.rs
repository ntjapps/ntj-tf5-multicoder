//! A take with a safety copy on a second disk: neither disk may hold up the other.

mod engine_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::slice::from_ref;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use engine_support::{Disk, Fault, Rig, sample, timing};
use multicoder::engine::{Command, DiskState, DiskStatus, Origin, START_FAILED, Status, Timing, Writing};

/// One chunk of the engine.
const CHUNK: u64 = 4800;
const FILE: &str = "01 CH 01.wav";

fn expected(frames: std::ops::Range<u64>) -> Vec<i32> {
    frames.map(|n| sample(0, n)).collect()
}

/// `queue` is far above what a disk that works lets wait here, because the tests wait for it after every chunk.
fn short() -> Timing {
    Timing {
        queue: 8,
        ring: Duration::from_secs(2),
        stuck: Duration::from_millis(200),
        leave: Duration::from_millis(300),
        ..timing()
    }
}

fn disk(status: &Status, n: usize) -> &DiskStatus {
    let take = status.take.as_ref().or(status.last_take.as_ref().map(|last| &last.status));
    &take.expect("a take").disks[n]
}

fn is_down(status: &Status, n: usize) -> bool {
    matches!(disk(status, n).state, DiskState::Down { .. })
}

fn folder(status: &Status, n: usize) -> PathBuf {
    disk(status, n).folder.clone().expect("a folder")
}

struct Pair {
    rig: Rig,
    main: PathBuf,
    copy: PathBuf,
}

impl Pair {
    /// A running take on both disks.
    fn new(timing: Timing) -> Self {
        let rig = Rig::new(Timing { together: Duration::from_secs(20), ..timing });
        rig.open();
        let main = rig.start(rig.config_with_copy(&[0, 1]), Origin::User);
        let status = rig.engine.status();
        assert_eq!(main, folder(&status, 0));
        let copy = folder(&status, 1);
        Self { rig, main, copy }
    }

    /// Delivers chunks, each when the disk that works has the one before.
    fn push(&self, chunks: u64, works: &Disk, folder: &Path) {
        for _ in 0..chunks {
            let before = works.samples(folder, FILE).len() as u64;
            assert!(self.rig.device.push(CHUNK));
            self.rig.wait("a chunk on the disk", |_| works.samples(folder, FILE).len() as u64 == before + CHUNK);
        }
    }

    fn made(&self) -> u64 {
        self.rig.device.control.lock().unwrap().frames
    }
}

/// The mixer goes on meanwhile, with blocks of no length: otherwise it would be the one that is silent.
fn stall(rig: &Rig) -> Status {
    rig.wait("stall", |s| {
        rig.device.push(0);
        s.writing == Writing::Stalled
    })
}

/// Both disks hang, and the mixer delivers this many chunks. All four encoders hold the first one before the next comes, so
/// that the queues are full at the same moment.
fn hang_both(rig: &Rig, chunks: u64) {
    set(&rig.disk.stuck, true);
    set(&rig.second.stuck, true);
    for n in 0..chunks {
        assert!(rig.device.push(CHUNK));
        if n == 0 {
            let hanging = |disk: &Disk| disk.hanging.load(Ordering::SeqCst);
            rig.wait("four encoders that hang", |_| hanging(&rig.disk) + hanging(&rig.second) == 4);
        }
    }
}

fn set(flag: &std::sync::atomic::AtomicBool, value: bool) {
    flag.store(value, Ordering::SeqCst);
}

fn text(folder: &Path) -> String {
    fs::read_to_string(folder.join("take.txt")).unwrap()
}

#[test]
fn both_folders_get_the_same_audio_and_a_description() {
    let Pair { rig, main, copy } = Pair::new(timing());
    assert_ne!(main.parent(), copy.parent());
    rig.device.push(480);
    rig.device.push_after_gap(480, 100);
    let last = rig.stop();
    assert!(last.expected && last.unfinished.is_empty());
    assert_eq!((last.status.lost_frames, last.status.gaps, last.status.folder), (100, 1, main.clone()));
    assert!(last.status.disks.iter().all(|d| d.whole && d.state == DiskState::Writing), "{:?}", last.status.disks);
    let audio: Vec<i32> = [expected(0..480), vec![0; 100], expected(580..1060)].concat();
    for (disk, folder) in [(&rig.disk, &main), (&rig.second, &copy)] {
        assert_eq!(disk.samples(folder, FILE), audio);
        assert_eq!(disk.samples(folder, "02 CH 02.wav").len(), 1060);
        assert!(disk.file(folder, FILE).lock().unwrap().finished);
        let text = text(folder);
        for part in ["lost 100 frames", "reason: stopped", "(1060 frames)", "gaps: 1, 100 frames of silence"] {
            assert!(text.contains(part), "{part:?} is missing in {text}");
        }
    }
}

#[test]
fn a_disk_that_hangs_is_given_up_and_the_other_has_every_sample() {
    for main_hangs in [true, false] {
        let pair = Pair::new(short());
        let Pair { rig, main, copy } = &pair;
        let (hangs, works) = if main_hangs { (&rig.disk, &rig.second) } else { (&rig.second, &rig.disk) };
        let (lost, kept) = if main_hangs { (main, copy) } else { (copy, main) };
        let n = usize::from(!main_hangs);
        pair.push(2, works, kept);
        rig.wait("both", |_| hangs.samples(lost, FILE).len() as u64 == 2 * CHUNK);
        set(&hangs.stuck, true);
        pair.push(5, works, kept);
        // It is told before it is given up.
        assert!(rig.wait("a slow disk", |s| disk(s, n).state == DiskState::Behind).take.is_some());
        pair.push(25, works, kept);
        let status = rig.wait("loss of the disk", |s| is_down(s, n));
        assert_eq!((status.writing, is_down(&status, 1 - n)), (Writing::Fine, false));
        assert_eq!(status.take.as_ref().unwrap().folder, *main, "the take is still the same one");
        rig.wait("name of the folder", |s| s.unfinished == [lost.clone()]);
        // Its threads hang: there is no second attempt on top of them.
        thread::sleep(Duration::from_millis(200));
        assert_eq!(fs::read_dir(lost.parent().unwrap()).unwrap().count(), 1);

        let last = rig.stop();
        assert!(last.expected && last.status.lost_frames == 0, "{last:?}");
        assert_eq!(last.unfinished, from_ref(lost));
        assert_eq!(works.samples(kept, FILE), expected(0..pair.made()));
        assert!(works.file(kept, FILE).lock().unwrap().finished && last.status.disks[1 - n].whole);
        assert!(!last.status.disks[n].whole);
        assert!(text(kept).contains("does not answer or is too slow"), "{}", text(kept));

        // It answers after all: what it still had is in good files.
        set(&hangs.stuck, false);
        rig.wait("finished files", |s| s.unfinished.is_empty());
        let samples = hangs.samples(lost, FILE);
        assert!(samples.len() as u64 >= 2 * CHUNK && samples == expected(0..samples.len() as u64));
        assert!(hangs.file(lost, FILE).lock().unwrap().finished);
        assert!(text(lost).contains("reason: the disk does not answer"), "{}", text(lost));
    }
}

#[test]
fn a_disk_that_answers_again_gets_a_new_folder_that_says_where_it_begins() {
    let pair = Pair::new(short());
    let Pair { rig, main, copy } = &pair;
    set(&rig.disk.stuck, true);
    pair.push(12, &rig.second, copy);
    rig.wait("loss of the disk", |s| is_down(s, 0));
    set(&rig.disk.stuck, false);
    let status = rig.wait("the disk again", |s| !is_down(s, 0));
    assert!(status.warning.unwrap().contains("main folder goes on in a new folder"));
    let again = folder(&rig.engine.status(), 0);
    assert_ne!(again, *main);
    pair.push(3, &rig.second, copy);
    let last = rig.stop();
    assert!(!last.status.disks[0].whole && last.status.disks[1].whole);
    assert_eq!(rig.second.samples(copy, FILE), expected(0..15 * CHUNK));
    assert_eq!(rig.disk.samples(&again, FILE), expected(12 * CHUNK..15 * CHUNK));
    assert!(text(&again).contains("begins 0:00:01.200 after the start of the recording"), "{}", text(&again));
    assert!(!text(copy).contains("begins"));
}

#[test]
fn a_disk_that_goes_away_is_tried_again_while_the_other_goes_on() {
    let pair = Pair::new(short());
    let Pair { rig, copy, .. } = &pair;
    set(&rig.disk.gone, true);
    pair.push(3, &rig.second, copy);
    let status = rig.wait("loss of the disk", |s| is_down(s, 0));
    let DiskState::Down { reason } = &disk(&status, 0).state else { panic!("{status:?}") };
    assert!(reason.starts_with("every file failed: ") && status.waiting.is_none(), "{reason}");
    rig.wait(
        "another attempt",
        |s| matches!(&disk(s, 0).state, DiskState::Down { reason } if reason.contains("no file could be created")),
    );
    set(&rig.disk.gone, false);
    rig.wait("the disk again", |s| !is_down(s, 0));
    pair.push(2, &rig.second, copy);
    let last = rig.stop();
    assert_eq!(rig.second.samples(copy, FILE), expected(0..5 * CHUNK));
    let again = last.status.disks[0].folder.clone().unwrap();
    assert_eq!(rig.disk.samples(&again, FILE), expected(3 * CHUNK..5 * CHUNK));
    // One for the start, one for the rest.
    assert_eq!(fs::read_dir(again.parent().unwrap()).unwrap().count(), 2);
}

#[test]
fn the_take_ends_when_no_disk_is_left_and_goes_on_with_the_first_that_works() {
    let pair = Pair::new(Timing { healthy: Duration::from_millis(200), ..short() });
    let Pair { rig, main, copy } = &pair;
    pair.push(3, &rig.disk, main);
    set(&rig.second.gone, true);
    pair.push(1, &rig.disk, main);
    rig.wait("loss of the copy", |s| is_down(s, 1));
    set(&rig.disk.gone, true);
    rig.device.push(CHUNK);
    let status = rig.wait("end of the take", |s| s.take.is_none() && s.waiting.is_some());
    let last = status.last_take.unwrap();
    assert_eq!((last.reason.as_str(), last.expected), ("every file failed", false));
    set(&rig.second.gone, false);
    let status = rig.wait("the next take", |s| s.take.is_some());
    assert!(is_down(&status, 0));
    assert_ne!(folder(&status, 1), *copy);
}

#[test]
fn one_disk_is_enough_to_start() {
    for missing in [0, 1] {
        let rig = Rig::new(Timing { together: Duration::from_millis(50), ..short() });
        rig.open();
        let (bad, good) = if missing == 0 { (&rig.disk, &rig.second) } else { (&rig.second, &rig.disk) };
        // It fails, it is too full, or it says nothing at all.
        for trouble in ["cannot create", "less than 1.0 GB", "not answered yet"] {
            match trouble {
                "cannot create" => set(&bad.gone, true),
                "less than 1.0 GB" => bad.free.store(999_999_999, Ordering::SeqCst),
                _ => set(&bad.deaf, true),
            }
            let began = rig.device.control.lock().unwrap().frames;
            rig.start(rig.config_with_copy(&[0]), Origin::User);
            let status = rig.engine.status();
            assert!(!is_down(&status, 1 - missing), "{status:?}");
            let DiskState::Down { reason } = &disk(&status, missing).state else { panic!("{status:?}") };
            assert!(reason.contains(trouble), "{reason}");
            assert_eq!(status.refused, 0);
            rig.device.push(CHUNK);
            let last = rig.stop();
            assert!(!last.status.disks[missing].whole && last.status.disks[1 - missing].whole);
            let audio = good.samples(last.status.disks[1 - missing].folder.as_ref().unwrap(), FILE);
            assert_eq!(audio, expected(began..began + CHUNK));
            bad.free.store(100_000_000_000, Ordering::SeqCst);
            set(&bad.gone, false);
            set(&bad.deaf, false);
        }
    }
}

#[test]
fn a_disk_that_wakes_up_late_joins_and_one_that_wakes_after_the_end_leaves_nothing() {
    let rig = Rig::new(Timing { together: Duration::from_millis(20), ..short() });
    rig.open();
    set(&rig.second.deaf, true);
    let main = rig.start(rig.config_with_copy(&[0]), Origin::User);
    rig.device.push(CHUNK);
    rig.wait("the first chunk", |_| rig.disk.samples(&main, FILE).len() as u64 == CHUNK);
    set(&rig.second.deaf, false);
    let status = rig.wait("the copy", |s| !is_down(s, 1));
    assert!(status.warning.unwrap().contains("safety copy has started"));
    rig.device.push(CHUNK);
    let last = rig.stop();
    let copy = last.status.disks[1].folder.clone().unwrap();
    assert_eq!(rig.second.samples(&copy, FILE), expected(CHUNK..2 * CHUNK));
    assert_eq!(rig.disk.samples(&main, FILE), expected(0..2 * CHUNK));

    set(&rig.second.deaf, true);
    rig.start(rig.config_with_copy(&[0]), Origin::User);
    rig.stop();
    set(&rig.second.deaf, false);
    let copies = copy.parent().unwrap();
    rig.wait("only the first folder", |_| {
        let files = rig.second.files.lock().unwrap().len();
        files == 2 && fs::read_dir(copies).unwrap().count() == 1
    });
}

#[test]
fn both_folders_begin_at_the_same_sample_when_one_disk_is_slow_to_begin() {
    let rig = Rig::new(Timing { together: Duration::from_secs(20), ..timing() });
    rig.open();
    set(&rig.second.deaf, true);
    let deaf = rig.second.deaf.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        set(&deaf, false);
    });
    rig.start(rig.config_with_copy(&[0]), Origin::User);
    let status = rig.engine.status();
    assert!(disk(&status, 0).whole && disk(&status, 1).whole, "{status:?}");
    rig.stop();
}

#[test]
fn a_start_without_any_disk_is_refused_with_both_reasons() {
    let rig = Rig::new(timing());
    rig.open();
    set(&rig.disk.gone, true);
    rig.second.free.store(999_999_999, Ordering::SeqCst);
    rig.engine.send(Command::Start { config: rig.config_with_copy(&[0]), origin: Origin::User });
    let status = rig.wait("refusal", |s| s.refused == 1);
    let warning = status.warning.unwrap();
    assert!(warning.starts_with(START_FAILED) && warning.contains("cannot create"), "{warning}");
    assert!(warning.contains("safety copy: less than 1.0 GB"), "{warning}");
    assert!(status.take.is_none() && status.waiting.is_none());
}

#[test]
fn a_full_disk_ends_only_its_own_folder() {
    let pair = Pair::new(short());
    let Pair { rig, main, copy } = &pair;
    rig.disk.free.store(80_000_000_000, Ordering::SeqCst);
    // The smaller one counts.
    rig.wait("the free space", |s| s.disk_free == Some(80_000_000_000));
    rig.second.free.store(499_999_999, Ordering::SeqCst);
    let status = rig.wait("end of the copy", |s| is_down(s, 1));
    assert!(status.take.is_some());
    assert!(rig.wait("the free space", |s| s.disk_free == Some(80_000_000_000)).take.is_some());
    pair.push(2, &rig.disk, main);
    rig.wait("finished files", |_| rig.second.file(copy, FILE).lock().unwrap().finished);
    assert!(text(main).contains("the safety copy stopped: the disk is nearly full"), "{}", text(main));
    rig.disk.free.store(499_999_999, Ordering::SeqCst);
    let status = rig.wait("end of the take", |s| s.take.is_none());
    assert_eq!(status.last_take.unwrap().reason, "the disk is nearly full");
    assert_eq!(rig.disk.samples(main, FILE), expected(0..2 * CHUNK));
}

#[test]
fn two_disks_that_hang_together_are_both_waited_for_and_nothing_is_lost() {
    let pair = Pair::new(short());
    let Pair { rig, main, copy } = &pair;
    // Memory for 8 chunks, and the ring.
    hang_both(rig, 20);
    let status = stall(rig);
    assert!(!is_down(&status, 0) && !is_down(&status, 1));
    set(&rig.second.stuck, false);
    rig.wait("loss of one disk", |s| is_down(s, 0) && s.writing == Writing::Fine);
    let last = rig.stop();
    assert_eq!(last.status.lost_frames, 0);
    assert_eq!(rig.second.samples(copy, FILE), expected(0..20 * CHUNK));
    set(&rig.disk.stuck, false);
    rig.wait("finished files", |_| rig.disk.file(main, FILE).lock().unwrap().finished);
    assert!(rig.disk.samples(main, FILE).len() as u64 >= CHUNK);
}

#[test]
fn a_disk_that_comes_back_takes_over_from_one_that_hangs() {
    let pair = Pair::new(short());
    let Pair { rig, main, copy } = &pair;
    set(&rig.disk.gone, true);
    pair.push(2, &rig.second, copy);
    rig.wait("loss of the disk", |s| is_down(s, 0));
    set(&rig.second.stuck, true);
    // More than the memory holds: the audio thread waits for the only disk.
    for _ in 0..12 {
        assert!(rig.device.push(CHUNK));
    }
    stall(rig);
    set(&rig.disk.gone, false);
    rig.wait("the other disk", |s| is_down(s, 1) && !is_down(s, 0) && s.writing == Writing::Fine);
    let again = folder(&rig.engine.status(), 0);
    assert_ne!(again, *main);
    rig.stop();
    set(&rig.second.stuck, false);
    rig.wait("finished files", |_| rig.second.file(copy, FILE).lock().unwrap().finished);
    // What the new folder has begins where the memory of the other disk was full.
    let samples = rig.disk.samples(&again, FILE);
    let first = 14 * CHUNK - samples.len() as u64;
    assert_eq!(samples, expected(first..14 * CHUNK));
    assert!((10 * CHUNK..=11 * CHUNK).contains(&first), "{first}");
    // The other one has everything before: nothing of what only its memory held was dropped.
    let before = rig.second.samples(copy, FILE);
    assert!(before.len() as u64 >= first && before == expected(0..before.len() as u64), "{} < {first}", before.len());
}

/// At Stop more waits than the memory holds, on both disks. The first that gets room has the end, the other one not.
#[test]
fn a_disk_that_is_given_up_after_stop_does_not_count_as_finished() {
    let pair = Pair::new(short());
    let Pair { rig, main, copy } = &pair;
    hang_both(rig, 12);
    stall(rig);
    rig.engine.send(Command::Stop { origin: Origin::User });
    rig.wait("the stop", |s| s.finishing);
    // One chunk gets through: the copy gets room, and the main folder is given up.
    rig.second.stuck_after.store(CHUNK, Ordering::SeqCst);
    set(&rig.second.stuck, false);
    rig.wait("the chunk", |_| rig.second.samples(copy, FILE).len() as u64 == CHUNK);
    // The audio thread looks for room every 2 ms.
    thread::sleep(Duration::from_millis(500));
    // The main folder is finished first, but without the end: the copy is waited for, however long it takes.
    set(&rig.disk.stuck, false);
    rig.wait("finished files", |_| rig.disk.file(main, FILE).lock().unwrap().finished);
    thread::sleep(short().leave * 2);
    let status = rig.engine.status();
    rig.second.stuck_after.store(u64::MAX, Ordering::SeqCst);
    assert!(status.finishing && is_down(&status, 0) && disk(&status, 1).state == DiskState::Behind);
    let last = rig.wait("end of the take", |s| s.take.is_none()).last_take.unwrap();
    assert_eq!(rig.second.samples(copy, FILE), expected(0..12 * CHUNK));
    let samples = rig.disk.samples(main, FILE);
    assert!((samples.len() as u64) < 12 * CHUNK && samples == expected(0..samples.len() as u64));
    assert!(!last.status.disks[0].whole && last.status.disks[1].whole, "{:?}", last.status.disks);
    assert!(is_down(&rig.engine.status(), 0));
    rig.wait("finished files", |s| s.unfinished.is_empty() && !text(main).ends_with("events:\n"));
    assert!(text(main).contains("this folder was given up"), "{}", text(main));
}

#[test]
fn a_disk_that_hangs_holds_up_neither_stop_nor_the_end_of_the_program() {
    for close in [false, true] {
        let pair = Pair::new(Timing { queue: 300, ..short() });
        let Pair { rig, main, copy } = &pair;
        set(&rig.second.stuck, true);
        pair.push(2, &rig.disk, main);
        let since = Instant::now();
        if close {
            let stuck = rig.second.stuck.clone();
            let (disk, second) = (rig.disk.clone(), rig.second.clone());
            let (main, copy) = (main.clone(), copy.clone());
            assert!(pair.rig.engine.shutdown_within(Duration::from_secs(20)).0, "the control thread ended by itself");
            assert!(disk.file(&main, FILE).lock().unwrap().finished);
            assert!(!second.file(&copy, FILE).lock().unwrap().finished);
            set(&stuck, false);
        } else {
            let last = rig.stop();
            assert_eq!(last.unfinished, from_ref(copy));
            assert!(last.expected && !last.status.disks[1].whole && last.status.disks[0].whole);
            assert!(rig.disk.file(main, FILE).lock().unwrap().finished);
            // The next take does not wait for that disk either.
            rig.start(rig.config_with_copy(&[0]), Origin::User);
            assert!(is_down(&rig.engine.status(), 1));
            set(&rig.second.stuck, false);
            rig.wait("the copy", |s| s.unfinished.is_empty() && !is_down(s, 1));
            assert_eq!(rig.second.samples(copy, FILE), expected(0..2 * CHUNK), "it had only waited");
        }
        assert!(since.elapsed() >= Duration::from_millis(300), "it had its time");
    }
}

#[test]
fn a_disk_that_was_just_given_up_is_named_as_soon_as_the_take_has_ended() {
    // It would only be called stuck after an hour.
    let pair = Pair::new(Timing { stuck: Duration::from_secs(3600), ..short() });
    let Pair { rig, main, copy } = &pair;
    set(&rig.second.stuck, true);
    pair.push(12, &rig.disk, main);
    assert!(rig.wait("loss of the copy", |s| is_down(s, 1)).unfinished.is_empty());
    rig.engine.send(Command::Stop { origin: Origin::User });
    let status = rig.wait("end of the take", |s| s.take.is_none());
    assert_eq!(status.unfinished, from_ref(copy));
    let copy = copy.clone();
    let (_, last) = pair.rig.engine.shutdown_within(Duration::from_secs(20));
    assert_eq!(last.unfinished, [copy]);
}

#[test]
fn a_disk_that_hangs_after_stop_is_not_called_written() {
    let pair = Pair::new(Timing { queue: 300, leave: Duration::from_secs(3600), ..short() });
    let Pair { rig, main, .. } = &pair;
    set(&rig.second.stuck, true);
    pair.push(1, &rig.disk, main);
    rig.engine.send(Command::Stop { origin: Origin::User });
    let status = rig.wait("a slow disk", |s| s.finishing && disk(s, 1).state == DiskState::Behind);
    assert_eq!(disk(&status, 0).state, DiskState::Writing);
    set(&rig.second.stuck, false);
    assert!(rig.wait("end of the take", |s| s.take.is_none()).last_take.unwrap().status.disks[1].whole);
}

#[test]
fn that_a_folder_goes_on_is_not_said_any_more_after_the_take() {
    let pair = Pair::new(short());
    let Pair { rig, copy, .. } = &pair;
    set(&rig.disk.gone, true);
    pair.push(2, &rig.second, copy);
    rig.wait("loss of the disk", |s| is_down(s, 0));
    set(&rig.disk.gone, false);
    rig.wait("the news", |s| s.warning.as_ref().is_some_and(|w| w.contains("goes on in a new folder")));
    rig.stop();
    assert_eq!(rig.engine.status().warning, None);
}

#[test]
fn folders_on_one_volume_are_known_as_such() {
    let rig = Rig::new(Timing { together: Duration::from_secs(20), ..timing() });
    rig.open();
    rig.start(rig.config_with_copy(&[0]), Origin::User);
    let take = rig.stop().status;
    assert!(take.disks[0].volume.is_some());
    assert_eq!(take.folders_on_one_disk(), 2);
}

#[test]
fn a_lost_device_is_opened_again_without_waiting_long_for_a_disk_that_hangs() {
    let pair = Pair::new(Timing { queue: 300, leave: Duration::from_secs(3600), ..short() });
    let Pair { rig, main, .. } = &pair;
    set(&rig.second.stuck, true);
    pair.push(1, &rig.disk, main);
    rig.device.control.lock().unwrap().reopen = true;
    rig.wait("the opened device", |s| {
        rig.device.push(48);
        s.take.as_ref().is_some_and(|t| t.folder != *main)
    });
    assert!(is_down(&rig.engine.status(), 1));
    set(&rig.second.stuck, false);
    rig.wait("both disks", |s| !is_down(s, 1));
}

#[test]
fn the_next_recording_of_obs_does_not_wait_long_for_a_disk_that_hangs() {
    let together = Duration::from_secs(20);
    let rig = Rig::new(Timing { queue: 300, leave: Duration::from_secs(3600), together, ..short() });
    rig.open();
    rig.start(rig.config_with_copy(&[0]), Origin::Obs);
    set(&rig.second.stuck, true);
    rig.device.push(CHUNK);
    rig.engine.send(Command::Stop { origin: Origin::Obs });
    let last = rig.wait("end of the take", |s| s.take.is_none()).last_take.unwrap();
    assert!(!last.status.disks[1].whole && last.status.disks[0].whole);
    set(&rig.second.stuck, false);
}

#[test]
fn a_file_that_fails_in_one_folder_is_named_with_its_folder() {
    let rig = Rig::new(Timing { together: Duration::from_secs(20), ..timing() });
    rig.second.fault("01", Fault::WriteAfter(0));
    rig.open();
    let main = rig.start(rig.config_with_copy(&[0, 1]), Origin::User);
    rig.device.push(CHUNK);
    let status = rig.wait("failed file", |s| s.take.as_ref().is_some_and(|t| !t.failed.is_empty()));
    assert_eq!(status.take.as_ref().unwrap().failed[0].0, format!("safety copy: {FILE}"));
    assert_eq!(status.take.as_ref().unwrap().nowhere, 0, "the main folder has it");
    assert!(!is_down(&status, 1), "the other file goes on");
    rig.stop();
    assert_eq!(rig.disk.samples(&main, FILE), expected(0..CHUNK));
}

#[test]
fn a_track_counts_as_written_nowhere_when_it_failed_in_both_folders() {
    let rig = Rig::new(Timing { together: Duration::from_secs(20), ..timing() });
    rig.disk.fault("01", Fault::WriteAfter(0));
    rig.second.fault("01", Fault::WriteAfter(0));
    rig.second.fault("02", Fault::WriteAfter(0));
    rig.open();
    rig.start(rig.config_with_copy(&[0, 1, 2]), Origin::User);
    rig.device.push(CHUNK);
    let status = rig.wait("failed files", |s| s.take.as_ref().is_some_and(|t| t.failed.len() == 3));
    assert_eq!(status.take.unwrap().nowhere, 1);
    rig.stop();
}

#[test]
fn the_same_folder_twice_is_no_safety_copy() {
    let rig = Rig::new(timing());
    rig.open();
    let mut config = rig.config(&[0]);
    config.copy = Some(config.folder.join("."));
    let main = rig.start(config, Origin::User);
    assert_eq!(rig.stop().status.disks.len(), 1);
    assert_eq!(fs::read_dir(main.parent().unwrap()).unwrap().count(), 1);
}
