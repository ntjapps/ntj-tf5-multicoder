//! What is worth an alert, and how often: the pure part, with a clock that the test moves.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use multicoder::alert::{Facts, Level, Message, Watch};
use multicoder::engine::{
    CheckStatus, DeviceState, DiskState, DiskStatus, Health, Origin, Status, TakeStatus, TakeSummary, Writing,
};
use multicoder::source::StreamInfo;

struct World {
    watch: Watch,
    now: Instant,
    status: Status,
    facts: Facts,
    on_battery: bool,
}

fn running() -> DeviceState {
    let inputs = (0..34).map(|n| n.to_string()).collect();
    DeviceState::Running(StreamInfo { driver: "TF".into(), sample_rate: 48_000, buffer_frames: 1024, inputs })
}

fn take(folder: &str) -> TakeStatus {
    TakeStatus {
        folder: PathBuf::from(folder),
        origin: Origin::User,
        elapsed: Duration::ZERO,
        tracks: 32,
        failed: Vec::new(),
        nowhere: 0,
        lost_frames: 0,
        gaps: 0,
        disks: Vec::new(),
    }
}

impl World {
    fn idle() -> Self {
        Self {
            watch: Watch::default(),
            now: Instant::now(),
            status: Status { device: running(), disk_free: Some(1 << 40), ..Status::default() },
            facts: Facts { bitrate: 192, ..Facts::default() },
            on_battery: false,
        }
    }

    fn recording() -> Self {
        let mut world = Self::idle();
        world.status.take = Some(take("one"));
        assert_eq!(world.pass(60), []);
        world
    }

    /// Lets time pass and returns what was told, with the second in which it was.
    fn pass(&mut self, seconds: u64) -> Vec<(u64, Message)> {
        let mut told = Vec::new();
        for step in 0..seconds * 4 {
            let messages = self.watch.look(&self.status, &self.facts, self.on_battery, self.now);
            told.extend(messages.into_iter().map(|message| (step / 4, message)));
            self.now += Duration::from_millis(250);
        }
        told
    }

    /// The one alert that comes in this time, and when.
    fn one(&mut self, seconds: u64) -> (u64, Level, &'static str) {
        let told = self.pass(seconds);
        let [(at, message)] = told[..] else { panic!("one was expected: {told:?}") };
        (at, message.level, message.text)
    }

    fn rings(&self) -> bool {
        self.watch.ringing(true, self.now)
    }

    fn end_take(&mut self, reason: &str, expected: bool) {
        let status = self.status.take.take().unwrap();
        self.status.last_take =
            Some(TakeSummary { status, reason: reason.into(), expected, end_missing: false, unfinished: Vec::new() });
    }

    fn disks(&mut self, main: DiskState, copy: DiskState) {
        let disk = |copy, state| DiskStatus { copy, folder: None, state, whole: true, volume: Some(u64::from(copy)) };
        self.status.take.as_mut().unwrap().disks = vec![disk(false, main), disk(true, copy)];
    }

    fn volumes(&mut self, main: Option<u64>, copy: Option<u64>) {
        let disks = &mut self.status.take.as_mut().unwrap().disks;
        (disks[0].volume, disks[1].volume) = (main, copy);
    }

    fn mixer_gone(&mut self) {
        self.status.device = DeviceState::Lost { driver: "TF".into(), reason: "gone".into() };
        self.status.waiting = Some(Origin::User);
        if self.status.take.is_some() {
            self.end_take("gone", false);
        }
    }

    fn mixer_back(&mut self, folder: &str) {
        self.status.device = running();
        self.status.waiting = None;
        self.status.take = Some(take(folder));
    }
}

const MINUTES: u64 = 60;

fn gone() -> DiskState {
    DiskState::Down { reason: "it is full".into() }
}

#[test]
fn nothing_is_told_while_idle_or_about_what_the_user_did() {
    let mut world = World::idle();
    world.on_battery = true;
    world.status.device = DeviceState::Lost { driver: "TF".into(), reason: "off".into() };
    world.status.disk_free = Some(0);
    world.status.warning = Some("something".into());
    assert_eq!(world.pass(20 * MINUTES), []);

    let mut world = World::recording();
    world.status.finishing = true;
    assert_eq!(world.pass(14), []);
    world.status.finishing = false;
    world.end_take("stopped", true);
    assert_eq!(world.pass(20 * MINUTES), []);
    assert!(!world.rings());

    // Stop while the mixer is away: no "well", and no "ended by itself".
    let mut world = World::recording();
    world.mixer_gone();
    assert_eq!(world.one(10).1, Level::Alarm);
    world.status.waiting = None;
    assert_eq!(world.pass(20 * MINUTES), []);
    assert!(!world.rings());

    // A recorder that dies while nothing is recorded shows it in the window.
    let mut world = World::idle();
    world.status.health = Health::Dead;
    assert_eq!(world.pass(MINUTES), []);
}

#[test]
fn a_mixer_that_stays_away_is_told_once_then_again_after_growing_pauses() {
    let mut world = World::recording();
    world.mixer_gone();
    let told = world.pass(40 * MINUTES);
    let at: Vec<u64> = told.iter().map(|(at, _)| *at).collect();
    assert_eq!(at, [2, 2 + 5 * 60, 2 + 15 * 60, 2 + 35 * 60]);
    assert!(told.iter().all(|(_, message)| *message == told[0].1));
    assert_eq!(told[0].1.level, Level::Alarm);
    assert!(told[0].1.text.contains("the mixer does not answer"));
    assert!(world.rings());

    world.mixer_back("two");
    assert_eq!(world.one(20 * MINUTES), (30, Level::Well, "All is well again. The recording goes on."));
    assert!(!world.rings());
}

#[test]
fn a_mixer_that_is_back_at_once_is_one_alert_because_audio_is_missing() {
    let mut world = World::recording();
    world.mixer_gone();
    assert_eq!(world.pass(1), []);
    world.mixer_back("two");
    let told = world.pass(5 * MINUTES);
    assert_eq!(told.len(), 2, "{told:?}");
    assert!(told[0].0 == 0 && told[0].1.text.contains("interrupted"));
    assert_eq!(told[1].1.level, Level::Well);
}

#[test]
fn a_disk_that_hangs_for_a_second_is_no_alert_but_lost_audio_is() {
    let mut world = World::recording();
    for _ in 0..10 {
        world.status.writing = Writing::Stalled;
        assert_eq!(world.pass(1), []);
        world.status.writing = Writing::Fine;
        assert_eq!(world.pass(20), []);
    }
    world.status.writing = Writing::Stalled;
    let (at, level, text) = world.one(30);
    assert!(at == 2 && level == Level::Alarm && text.contains("disk does not answer"));
    world.status.writing = Writing::Losing;
    let (at, level, text) = world.one(30);
    assert_eq!((at, level, text), (0, Level::Alarm, "Audio is being lost."));

    // A short gap with silence in its place, which the engine only counts.
    let mut world = World::recording();
    world.status.take.as_mut().unwrap().lost_frames = 100;
    assert_eq!(world.one(20), (0, Level::Alarm, "Audio is being lost."));
    // The count of the next take begins at 0.
    world.end_take("stopped", true);
    assert_eq!(world.pass(10), []);
    world.status.take = Some(take("two"));
    assert_eq!(world.pass(5 * MINUTES), []);
    world.status.take.as_mut().unwrap().lost_frames = 50;
    assert_eq!(world.pass(20).len(), 1);
}

#[test]
fn a_loose_plug_does_not_flood_the_phone() {
    let mut world = World::recording();
    let mut told = 0;
    for minute in 0..60 {
        world.mixer_gone();
        told += world.pass(20).len();
        world.mixer_back(&minute.to_string());
        told += world.pass(40).len();
    }
    assert!((2..=8).contains(&told), "{told} messages in an hour");
}

#[test]
fn a_take_that_ends_by_itself_is_told_until_it_is_seen_or_another_one_runs() {
    let mut world = World::recording();
    world.end_take("the disk is nearly full; 2 s are missing", false);
    assert_eq!(world.one(MINUTES), (0, Level::Alarm, "The recording has ended: the disk is full."));
    assert!(world.rings());
    assert_eq!(world.pass(5 * MINUTES).len(), 1, "again");
    world.watch.seen();
    assert_eq!(world.pass(20 * MINUTES), []);
    assert!(!world.rings());

    let mut world = World::recording();
    world.end_take("every file failed", false);
    assert!(world.one(MINUTES).2.contains("ended by itself"));
    world.status.take = Some(take("two"));
    assert_eq!(world.one(10 * MINUTES).1, Level::Well);
}

#[test]
fn every_other_trouble_has_its_alert() {
    type Change = fn(&mut World);
    let cases: [(Change, u64, Level, &str); 14] = [
        (|w| w.status.health = Health::Silent, 2, Level::Alarm, "recorder does not answer"),
        (
            |w| {
                w.end_take("internal error", false);
                w.status.health = Health::Dead;
            },
            0,
            Level::Alarm,
            "error inside it",
        ),
        (
            |w| {
                w.end_take("every file failed", false);
                w.status.waiting = Some(Origin::Obs);
            },
            2,
            Level::Alarm,
            "cannot be started",
        ),
        (|w| w.status.take.as_mut().unwrap().nowhere = 1, 0, Level::Alarm, "Some channels are not recorded"),
        (|w| w.status.take.as_mut().unwrap().nowhere = 32, 0, Level::Alarm, "no file can be written"),
        (|w| w.disks(DiskState::Writing, gone()), 10, Level::Notice, "one of the two disks"),
        (|w| w.disks(gone(), DiskState::Writing), 10, Level::Notice, "one of the two disks"),
        (
            |w| {
                w.disks(DiskState::Writing, DiskState::Writing);
                w.status.take.as_mut().unwrap().failed = vec![("safety copy: a".into(), "b".into()); 32];
            },
            10,
            Level::Notice,
            "one of the two disks",
        ),
        // Whoever ended it: a disk that hangs then is not what the user did.
        (|w| w.status.finishing = true, 15, Level::Notice, "still being finished"),
        (|w| w.facts.no_signal = true, 2, Level::Alarm, "No channel has a signal"),
        (
            |w| {
                w.end_take("stopped", true);
                w.facts.obs_alone = true;
            },
            10,
            Level::Alarm,
            "OBS is recording",
        ),
        // 32 files of 24 000 bytes per second, for 29 minutes after what the engine keeps free.
        (|w| w.status.disk_free = Some((500 << 20) + 29 * 60 * 768_000), 2, Level::Notice, "less than 30 minutes"),
        (|w| w.on_battery = true, 5, Level::Notice, "battery"),
        (|w| w.facts.quiet = true, 60, Level::Notice, "no signal for a while"),
    ];
    for (change, after, level, text) in cases {
        let mut world = World::recording();
        change(&mut world);
        let (at, told, words) = world.one(2 * MINUTES);
        assert!(at == after && told == level && words.contains(text), "{text}: {at} {told:?} {words}");
        assert_eq!(world.rings(), level == Level::Alarm, "{text}");
    }
    let mut world = World::recording();
    world.status.disk_free = Some((500 << 20) + 31 * 60 * 768_000);
    assert_eq!(world.pass(5 * MINUTES), []);
}

#[test]
fn a_disk_with_both_folders_is_full_in_half_the_time() {
    let low = |main, copy, state| {
        let mut world = World::recording();
        world.disks(DiskState::Writing, state);
        world.volumes(main, copy);
        // For 40 minutes of one folder.
        world.status.disk_free = Some((500 << 20) + 40 * 60 * 768_000);
        world.pass(5).iter().any(|(_, message)| message.text.contains("less than 30 minutes"))
    };
    assert!(low(Some(1), Some(1), DiskState::Writing) && low(Some(1), None, DiskState::Behind));
    assert!(!low(Some(1), Some(2), DiskState::Writing) && !low(Some(1), Some(1), gone()));
}

#[test]
fn a_track_that_failed_in_both_folders_is_no_matter_of_one_disk() {
    let mut world = World::recording();
    world.disks(DiskState::Writing, DiskState::Writing);
    let take = world.status.take.as_mut().unwrap();
    (take.failed, take.nowhere) = (vec![("a".into(), "b".into()); 2], 1);
    assert!(world.one(MINUTES).2.contains("Some channels are not recorded"));
}

#[test]
fn files_that_stay_unfinished_are_told_whoever_ended_the_take() {
    let mut world = World::recording();
    world.disks(DiskState::Writing, gone());
    world.status.unfinished = vec![PathBuf::from("copy/one")];
    assert!(world.one(MINUTES).2.contains("one of the two disks"), "one alert for one disk");
    world.end_take("stopped with the recording of OBS", true);
    let (at, level, text) = world.one(MINUTES);
    assert!(at == 15 && level == Level::Notice && text.contains("are not finished"), "{at} {text}");
    // It does not hold back what the next take has to tell, although the last one told the same.
    world.status.take = Some(take("two"));
    world.mixer_gone();
    assert!(world.one(5).2.contains("the mixer does not answer"));
    world.status.waiting = None;
    assert_eq!(world.pass(10), []);
    world.mixer_back("three");
    world.mixer_gone();
    assert!(world.one(5).2.contains("the mixer does not answer"));
    world.status.waiting = None;
    world.status.unfinished.clear();
    assert_eq!(world.pass(20 * MINUTES), []);
}

#[test]
fn a_recorder_that_dies_while_a_take_waits_is_told() {
    let mut world = World::idle();
    world.status.waiting = Some(Origin::Obs);
    assert_eq!(world.pass(1), []);
    world.status.waiting = None;
    world.status.health = Health::Dead;
    assert!(world.one(MINUTES).2.contains("error inside it"));
}

#[test]
fn the_silence_button_holds_until_something_new_or_the_next_reminder() {
    let mut world = World::recording();
    world.mixer_gone();
    world.pass(10);
    assert!(world.rings());
    world.watch.silence();
    assert!(!world.rings());
    world.pass(4 * MINUTES);
    assert!(!world.rings());
    world.pass(MINUTES);
    assert!(world.rings(), "told again");
    world.watch.silence();
    world.status.health = Health::Silent;
    world.pass(5);
    assert!(world.rings(), "something new");
}

#[test]
fn without_a_window_the_tone_stops_by_itself() {
    let mut world = World::recording();
    world.mixer_gone();
    world.pass(10);
    assert!(world.watch.ringing(false, world.now));
    world.pass(MINUTES);
    assert!(!world.watch.ringing(false, world.now) && world.rings());
}

#[test]
fn a_disk_that_joins_late_or_is_only_behind_is_not_told() {
    let mut world = World::recording();
    world.disks(DiskState::Writing, gone());
    assert_eq!(world.pass(9), []);
    world.disks(DiskState::Writing, DiskState::Behind);
    assert_eq!(world.pass(20 * MINUTES), []);
}

#[test]
fn the_last_disk_that_stops_too_is_an_alarm() {
    let mut world = World::recording();
    world.disks(gone(), DiskState::Writing);
    assert_eq!(world.one(MINUTES).1, Level::Notice);
    world.disks(gone(), DiskState::Behind);
    world.status.writing = Writing::Stalled;
    let (_, level, text) = world.one(MINUTES);
    assert!(level == Level::Alarm && text.contains("does not answer"), "{text}");
    world.disks(DiskState::Writing, DiskState::Writing);
    world.status.writing = Writing::Fine;
    assert_eq!(world.one(MINUTES).1, Level::Well);
}

#[test]
fn a_check_gives_no_alerts() {
    let mut world = World::idle();
    let length = Duration::from_secs(60);
    world.status.check = Some(CheckStatus { length, elapsed: Duration::ZERO, finishing: true });
    world.status.disk_free = Some(0);
    world.status.device = DeviceState::Lost { driver: "TF".into(), reason: "gone".into() };
    world.on_battery = true;
    assert_eq!(world.pass(20 * MINUTES), []);
}
