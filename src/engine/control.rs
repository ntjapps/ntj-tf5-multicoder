//! The control thread: owns the device, runs the commands, watches the device and the disk.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::pump::{self, PumpCmd};
use super::take::{Fault, Left, Losses, MIN_FREE_TO_RESUME, Take};
use super::{
    CheckTake, Command, DeviceState, Health, MIN_FREE_TO_START, Meters, Origin, Parts, START_FAILED, Shared, Status,
    TakeConfig, TakeStatus, TakeSummary, Writing, lock,
};
use crate::capture::{CaptureStats, capture_ring};
use crate::free_space::FreeSpace;
use crate::platform::{ComApartment, KeepAwake};
use crate::source::{MAX_CHANNELS, Source, SourceEvents, StreamInfo};

mod check;

/// Asked of every driver.
const SAMPLE_RATE: u32 = 48_000;
/// One note about leaps in this time: some devices leap every second for hours.
const LEAPS_NOTED_EVERY: Duration = Duration::from_secs(10);
/// A device whose rate is wrong by more than this, in so many windows of `Timing::rate_window` in a row, is reported.
const RATE_TOLERANCE: f64 = 0.02;
const RATE_WINDOWS: i32 = 3;

pub(super) enum Msg {
    Command(Command),
    Quit,
}

/// An open and running device with its pump thread.
struct Session {
    source: Box<dyn Source>,
    info: StreamInfo,
    pump: Sender<PumpCmd>,
    pump_thread: JoinHandle<()>,
    stats: Arc<CaptureStats>,
    /// Frames that the pump has taken out of the ring.
    popped: Arc<AtomicU64>,
    ring_frames: u64,
    opened: Instant,
    blocks: u64,
    last_block: Instant,
    overflow_frames: u64,
    driver_gap_frames: u64,
    /// The driver asked to be opened again while the engine was busy.
    reopen: bool,
    noted: Instant,
    pace: Pace,
}

/// Compares what the device delivers with the clock: one at another rate than it says makes files of the wrong speed.
struct Pace {
    /// The first block, then the end of the last window.
    since: Instant,
    /// Frames of the stream at `since`, lost ones too.
    frames: u64,
    /// Windows in a row that were too fast (above 0) or too slow (below 0).
    off: i32,
    /// The real rate, to 100 Hz, while it is not the one that the device reports.
    real_rate: Option<u32>,
}

impl Pace {
    fn watch(&mut self, frames: u64, rate: u32, window: Duration, now: Instant) {
        let elapsed = now.duration_since(self.since);
        if elapsed < window {
            return;
        }
        let real = frames.saturating_sub(self.frames) as f64 / elapsed.as_secs_f64();
        (self.since, self.frames) = (now, frames);
        let error = real / f64::from(rate) - 1.0;
        self.off = if error.abs() <= RATE_TOLERANCE {
            0
        } else if error > 0.0 {
            self.off.max(0).saturating_add(1)
        } else {
            self.off.min(0).saturating_sub(1)
        };
        if self.off == 0 {
            self.real_rate = None;
        } else if self.off.abs() >= RATE_WINDOWS {
            self.real_rate = Some((real / 100.0).round() as u32 * 100);
        }
    }
}

impl Session {
    fn tick(&mut self) -> SourceEvents {
        let events = self.source.tick();
        self.reopen |= events.reopen;
        events
    }

    fn losses(&self) -> Losses {
        let stats = &self.stats;
        (stats.driver_gap_frames.load(Ordering::Relaxed), stats.overflow_frames.load(Ordering::Relaxed))
    }

    /// Counted here and not by the pump, which stands still when the disk does.
    fn ring_fill(&self) -> f32 {
        let popped = self.popped.load(Ordering::Relaxed);
        let waiting = self.stats.frames.load(Ordering::Relaxed).saturating_sub(popped);
        (waiting as f32 / self.ring_frames as f32).min(1.0)
    }
}

/// A take that is wanted and cannot run now.
#[derive(Clone)]
struct Waiting {
    config: TakeConfig,
    origin: Origin,
    /// It ran before, and goes on in a new folder.
    resumed: bool,
}

struct Control {
    parts: Parts,
    shared: Arc<Shared>,
    // Dropped in this order when the thread unwinds: the session first, so that the pump lets go of the encoders that
    // dropping the take waits for.
    session: Option<Session>,
    take: Option<Take>,
    /// Never at the same time as `take` or `waiting`.
    check: Option<check::Check>,
    last_check: Option<Arc<CheckTake>>,
    /// Folders that were left to finish by themselves.
    left: Vec<Left>,
    /// Length of the take, and when it last grew.
    grown: (u64, Instant),
    /// When the ring last overflowed during the take.
    overflowed: Option<Instant>,
    writing: Writing,
    /// From when on `take.txt` gets the next note about a leap.
    leap_noted: Instant,
    waiting: Option<Waiting>,
    /// The warning that belongs to `waiting`.
    wait_warning: Option<String>,
    /// That a take or one of its folders goes on: no longer true when the take ends.
    news: Option<String>,
    /// The device to keep open.
    driver: Option<String>,
    device: DeviceState,
    retry_at: Instant,
    pause: Duration,
    resume_at: Instant,
    resume_pause: Duration,
    last_take: Option<TakeSummary>,
    warning: Option<String>,
    refused: u32,
    disk_free: Option<u64>,
    disk_at: Instant,
    /// For the main folder and the safety copy.
    disks: [FreeSpace<Option<u64>>; 2],
    awake: Option<KeepAwake>,
}

pub(super) fn run(parts: Parts, shared: Arc<Shared>, commands: &Receiver<Msg>) {
    let _com = ComApartment::new();
    let now = Instant::now();
    let (pause, resume_pause) = (parts.timing.reconnect_first, parts.timing.resume_retry);
    let disks = [(); 2].map(|()| FreeSpace::new(parts.disk_free.clone()));
    let mut control = Control {
        parts,
        shared,
        session: None,
        take: None,
        check: None,
        last_check: None,
        left: Vec::new(),
        grown: (0, now),
        overflowed: None,
        writing: Writing::Fine,
        leap_noted: now,
        waiting: None,
        wait_warning: None,
        news: None,
        driver: None,
        device: DeviceState::Closed,
        retry_at: now,
        pause,
        resume_at: now,
        resume_pause,
        last_take: None,
        warning: None,
        refused: 0,
        disk_free: None,
        disk_at: now,
        disks,
        awake: None,
    };
    loop {
        match commands.recv_timeout(Duration::from_millis(20)) {
            Ok(Msg::Command(command)) => control.command(command),
            Ok(Msg::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        control.poll();
    }
    control.waiting = None;
    control.break_off_check();
    control.publish();
    control.end_take("the program was closed", true, false);
    control.wait_for_left();
    control.device = DeviceState::Closed;
    control.publish();
    control.close_session();
}

impl Control {
    fn command(&mut self, command: Command) {
        match command {
            Command::Open { driver } => self.open(driver),
            Command::Close => {
                self.stop_waiting();
                self.break_off_check();
                self.end_take("the device was closed", true, false);
                self.driver = None;
                self.device = DeviceState::Closed;
                self.publish();
                self.close_session();
            }
            Command::Start { config, origin } => self.start(config, origin),
            Command::Check { config, length } => self.start_check(config, length),
            Command::Stop { origin } => {
                if origin == Origin::User {
                    self.break_off_check();
                }
                if self.waiting.as_ref().is_some_and(|w| origin == Origin::User || w.origin == Origin::Obs) {
                    self.stop_waiting();
                }
                if self.take.as_ref().is_some_and(|t| origin == Origin::User || t.origin == Origin::Obs) {
                    let reason = match origin {
                        Origin::User => "stopped",
                        Origin::Obs => "stopped with the recording of OBS",
                    };
                    // The next recording of OBS may begin at any moment.
                    self.end_take(reason, true, origin == Origin::Obs);
                }
            }
            Command::OpenControlPanel => {
                if self.session.is_none() {
                    return;
                }
                // Some drivers come back only when their window is closed.
                let before = self
                    .warning
                    .replace("The settings window of the driver is open. Close it before you record.".into());
                self.publish();
                self.warning = before;
                if let Some(session) = &mut self.session
                    && let Err(e) = session.source.open_control_panel()
                {
                    self.warning = Some(format!("The settings of the driver could not be opened: {e:#}"));
                }
            }
        }
    }

    fn wait(&mut self, waiting: Waiting, warning: String) {
        self.waiting = Some(waiting);
        self.wait_warning = Some(warning.clone());
        self.warning = Some(warning);
    }

    fn stop_waiting(&mut self) {
        self.waiting = None;
        self.forget_wait_warning();
    }

    /// Takes back what was said about the waiting take, unless something else was said since.
    fn forget_wait_warning(&mut self) {
        if self.wait_warning.take_if(|w| Some(&*w) == self.warning.as_ref()).is_some() {
            self.warning = None;
        }
    }

    fn open(&mut self, driver: String) {
        if self.driver.as_ref() == Some(&driver) {
            // Already open, or being tried: try now.
            self.retry_at = Instant::now();
            return;
        }
        if self.take.is_some() || self.waiting.is_some() {
            self.warning = Some("Stop the recording before choosing another device.".into());
            return;
        }
        self.break_off_check();
        self.close_session();
        self.driver = Some(driver);
        self.device = DeviceState::Closed;
        self.pause = self.parts.timing.reconnect_first;
        self.warning = None;
        self.open_device();
    }

    fn start(&mut self, config: TakeConfig, origin: Origin) {
        // A running take goes on; while waiting, only the user may change what is waited for.
        if self.take.is_some() || (self.waiting.is_some() && origin == Origin::Obs) {
            return;
        }
        self.break_off_check();
        if self.session.as_ref().is_some_and(|s| s.blocks > 0) {
            match self.start_take(config.clone(), origin, MIN_FREE_TO_START) {
                Ok(()) => {
                    self.waiting = None;
                    self.warning = None;
                    self.resume_pause = self.parts.timing.resume_retry;
                }
                // Nobody may be there to press Record again.
                Err(e) if origin == Origin::Obs => {
                    self.resume_pause = self.parts.timing.resume_retry;
                    self.hold_off();
                    let warning = format!("{START_FAILED}: {e}. Trying again.");
                    self.wait(Waiting { config, origin, resumed: false }, warning);
                }
                Err(e) => self.refuse(&e),
            }
        } else if self.driver.is_some() {
            let warning = "The device is not ready. The recording starts when it is.".to_owned();
            self.resume_at = Instant::now();
            self.wait(Waiting { config, origin, resumed: false }, warning);
        } else {
            self.refuse("no device is open");
        }
    }

    fn refuse(&mut self, reason: &str) {
        self.refused = self.refused.wrapping_add(1);
        self.warning = Some(format!("{START_FAILED}: {reason}"));
    }

    fn start_take(&mut self, config: TakeConfig, origin: Origin, min_free: u64) -> Result<(), String> {
        let Some(session) = &self.session else { return Err("no device is open".into()) };
        let (mut take, feed) = Take::start(config, origin, &session.info, &self.parts, min_free, &self.left)?;
        take.count_from(session.losses());
        if session.pump.send(PumpCmd::Start(feed)).is_err() {
            return Err("internal error: the audio thread is gone".into());
        }
        self.disk_free = take.free();
        self.grown = (0, Instant::now());
        self.overflowed = None;
        self.writing = Writing::Fine;
        self.leap_noted = Instant::now();
        if let Some(real) = session.pace.real_rate {
            take.note(&off_rate(real, session.info.sample_rate));
        }
        self.take = Some(take);
        Ok(())
    }

    /// Ends the take and returns when its files are on the disk. With a safety copy one disk is enough: the other is not
    /// waited for beyond a limit, a short one if the next take is `urgent`.
    fn end_take(&mut self, reason: &str, expected: bool, urgent: bool) {
        let Some(take) = self.take.take() else { return };
        // Counted now: what is lost while the files are finished is not part of the take.
        if let Some(session) = &self.session {
            let until = session.stats.frames.load(Ordering::Relaxed);
            let losses = session.losses();
            take.end(reason, losses);
            // A pump that is gone has dropped its end of the take already.
            let _ = session.pump.send(PumpCmd::Stop { until, lost: losses.0 + losses.1 });
        } else {
            take.end(reason, (0, 0));
        }
        self.writing = Writing::Fine;
        if self.news.take_if(|news| Some(&*news) == self.warning.as_ref()).is_some() {
            self.warning = None;
        }
        {
            // Said at once: a slow disk may need long for what still waits in memory.
            let mut status = lock(&self.shared.status);
            status.finishing = true;
            status.writing = Writing::Fine;
            status.device.clone_from(&self.device);
            status.warning.clone_from(&self.warning);
        }
        let since = Instant::now();
        let mut slow = false;
        let before = self.warning.clone();
        let timing = &self.parts.timing;
        let limit = if urgent { timing.stuck.min(timing.leave) } else { timing.leave };
        take.wait(limit, || {
            self.shared.beat();
            if let Some(session) = &mut self.session {
                session.tick();
            }
            let disks = take.disks_at_the_end(since);
            if let Some(shown) = &mut lock(&self.shared.status).take {
                shown.disks = disks;
            }
            if !slow && since.elapsed() > Duration::from_secs(5) {
                slow = true;
                self.warning = Some("Still writing the files, the disk is slow. Do not close the program.".into());
                lock(&self.shared.status).warning.clone_from(&self.warning);
            }
        });
        if slow {
            self.warning = before;
        }
        if let Some(warning) = take.take_warning() {
            self.warning = Some(warning);
        }
        // The warning may be replaced soon; this stays.
        let missing = take.progress.missing_end();
        let end_missing = missing.is_some();
        if let Some(what) = &missing {
            self.warning = Some(format!("The end of the recording is missing: {what}."));
        }
        let ended = missing.map_or_else(|| reason.to_owned(), |end| format!("{reason}; {end}"));
        let status = take.close(since, &mut self.left);
        let unfinished = self.left.iter().filter(|l| !l.check).filter_map(Left::unfinished).cloned().collect();
        if !expected {
            self.warning = Some(format!("The recording stopped: {reason}"));
        }
        self.last_take = Some(TakeSummary { status, reason: ended, expected, end_missing, unfinished });
    }

    /// Before the program ends: a last moment for the folders that were left behind.
    fn wait_for_left(&mut self) {
        let until = Instant::now() + self.parts.timing.leave.min(Duration::from_secs(5));
        while Instant::now() < until && self.left.iter().any(|left| left.unfinished().is_some()) {
            thread::sleep(Duration::from_millis(5));
            self.shared.beat();
        }
    }

    fn open_device(&mut self) {
        let Some(driver) = self.driver.clone() else { return };
        // Between attempts the state stays "lost", with its reason.
        if !matches!(self.device, DeviceState::Lost { .. }) {
            self.device = DeviceState::Opening { driver: driver.clone() };
            self.publish();
        }
        match self.try_open(&driver) {
            // It is called running when it delivers audio: some drivers start without complaint and stay dead.
            Ok(session) => self.session = Some(session),
            Err(e) => {
                self.device = DeviceState::Lost { driver, reason: format!("{e:#}") };
                self.back_off();
            }
        }
    }

    fn try_open(&mut self, driver: &str) -> anyhow::Result<Session> {
        let mut source = (self.parts.open)(driver, SAMPLE_RATE)?;
        let info = source.info().clone();
        anyhow::ensure!(
            matches!(info.sample_rate, 44_100 | 48_000),
            "the device runs at {} Hz; set it to 48000 Hz",
            info.sample_rate
        );
        let channels = info.inputs.len();
        anyhow::ensure!((1..=MAX_CHANNELS).contains(&channels), "the driver reports {channels} inputs");

        let capacity = (self.parts.timing.ring.as_secs_f64() * f64::from(info.sample_rate)) as usize;
        // Drivers may deliver smaller blocks than they announce; room for headers is cheap.
        let (writer, reader) = capture_ring(channels, capacity.max(1), info.buffer_frames.clamp(1, 32) as usize);
        let meters = {
            let mut meters = lock(&self.shared.meters);
            if meters.channels() != channels {
                *meters = Meters::new(channels);
            }
            meters.clone()
        };
        let stats = reader.stats().clone();
        let popped = Arc::new(AtomicU64::new(0));
        let (pump, commands) = mpsc::channel();
        let (for_pump, rate) = (popped.clone(), info.sample_rate);
        let pump_thread = thread::Builder::new()
            .name("pump".into())
            .spawn(move || pump::run(reader, &commands, &meters, &for_pump, rate))?;
        source.start(writer)?;
        let now = Instant::now();
        Ok(Session {
            source,
            info,
            pump,
            pump_thread,
            stats,
            popped,
            ring_frames: capacity.max(1) as u64,
            opened: now,
            blocks: 0,
            last_block: now,
            overflow_frames: 0,
            driver_gap_frames: 0,
            reopen: false,
            noted: now,
            pace: Pace { since: now, frames: 0, off: 0, real_rate: None },
        })
    }

    /// The take must have ended: its files are safe before the driver is released, which may crash.
    fn close_session(&mut self) {
        let Some(mut session) = self.session.take() else { return };
        session.source.stop();
        drop(session.source);
        drop(session.pump);
        if session.pump_thread.join().is_err() {
            self.warning = Some("Internal error in the audio thread.".into());
        }
    }

    fn back_off(&mut self) {
        self.retry_at = Instant::now() + self.pause;
        self.pause = (self.pause * 2).min(self.parts.timing.reconnect_max);
    }

    /// Finishes the files, closes the device and tries again; a running take goes on in a new one afterwards.
    fn lose(&mut self, reason: &str) {
        let driver = self.driver.clone().unwrap_or_default();
        if let Some(take) = &self.take {
            self.waiting = Some(Waiting { config: take.config.clone(), origin: take.origin, resumed: true });
            self.resume_at = Instant::now();
            take.note(reason);
        }
        self.check_loses_the_device(reason);
        self.device = DeviceState::Lost { driver: driver.clone(), reason: reason.to_owned() };
        self.end_take(reason, false, self.waiting.is_some());
        let next = if self.waiting.is_some() { " The recording goes on in a new folder when it is back." } else { "" };
        let warning = format!("{driver}: {reason}.{next}");
        self.wait_warning = Some(warning.clone());
        self.warning = Some(warning);
        // Said before the driver is closed, which may take for ever when its device is gone.
        self.publish();
        self.close_session();
        self.back_off();
    }

    fn poll(&mut self) {
        let now = Instant::now();
        if self.session.is_some() {
            self.watch_device(now);
        } else if self.driver.is_some() && now >= self.retry_at {
            self.open_device();
        }
        self.left.retain(|left| !left.finished());
        self.resume(now);
        self.watch_disk(now);
        self.watch_take(now);
        self.watch_check();
        if self.take.is_some() || self.waiting.is_some() || self.check.is_some() {
            self.awake.get_or_insert_with(KeepAwake::new);
        } else {
            self.awake = None;
        }
        self.publish();
    }

    fn watch_device(&mut self, now: Instant) {
        let Some(session) = &mut self.session else { return };
        let events = session.tick();
        if events.count_leapt
            && let Some(take) = &self.take
        {
            self.warning = Some("The driver stumbled. A short piece of audio may be missing.".into());
            if now >= self.leap_noted {
                self.leap_noted = now + LEAPS_NOTED_EVERY;
                take.note(
                    "the driver's count of samples leapt or fell behind the clock: audio may be missing here or a little before",
                );
            }
        }
        if let Some(check) = &mut self.check {
            check.found.stumbled |= events.count_leapt || events.overload || events.resync;
        }
        let said = [
            (events.reset_ignored, "the driver asked for a restart although nothing had changed; it was left running"),
            (events.overload, "the driver reported an overload"),
            (events.resync, "the driver reported a resynchronisation"),
        ];
        if let Some((_, event)) = said.into_iter().find(|(happened, _)| *happened)
            && now >= session.noted
        {
            session.noted = now + Duration::from_secs(1);
            if let Some(take) = &self.take {
                take.note(event);
            }
        }
        let blocks = session.stats.blocks.load(Ordering::Relaxed);
        if blocks != session.blocks {
            if session.blocks == 0 {
                session.pace.since = now;
            }
            session.blocks = blocks;
            session.last_block = now;
            if !matches!(self.device, DeviceState::Running(_)) {
                self.device = DeviceState::Running(session.info.clone());
                if self.waiting.is_none() {
                    // As `forget_wait_warning`, while the session is borrowed.
                    if self.wait_warning.take_if(|w| Some(&*w) == self.warning.as_ref()).is_some() {
                        self.warning = None;
                    }
                }
            }
            if now.duration_since(session.opened) >= self.parts.timing.healthy {
                self.pause = self.parts.timing.reconnect_first;
            }
        }
        let overflow = session.stats.overflow_frames.load(Ordering::Relaxed);
        if overflow != session.overflow_frames && self.take.is_some() {
            self.warning = Some("Audio is being lost: the disk or the processor is too slow.".into());
            self.overflowed = Some(now);
        }
        let driver_gap = session.stats.driver_gap_frames.load(Ordering::Relaxed);
        if driver_gap != session.driver_gap_frames && self.take.is_some() {
            self.warning = Some("The driver lost audio. Silence was written in its place.".into());
        }
        session.overflow_frames = overflow;
        session.driver_gap_frames = driver_gap;
        let (rate, before) = (session.info.sample_rate, session.pace.real_rate);
        let frames = session.stats.frames.load(Ordering::Relaxed) + driver_gap + overflow;
        session.pace.watch(frames, rate, self.parts.timing.rate_window, now);
        if before.is_none()
            && let (Some(real), Some(take)) = (session.pace.real_rate, &self.take)
        {
            take.note(&off_rate(real, rate));
        }
        // A driver that is slow to begin gets more time with every attempt.
        let stall = self.parts.timing.stall;
        let patience = if session.blocks == 0 { stall.max(self.pause * 2) } else { stall };
        let lost = if session.reopen {
            Some("the device was removed or has to be opened again")
        } else if session.pump_thread.is_finished() {
            Some("internal error in the audio thread")
        } else if now.duration_since(session.last_block) >= patience {
            Some(match session.blocks {
                0 => "the device delivers no audio",
                _ => "the device stopped delivering audio",
            })
        } else {
            None
        };
        if let Some(reason) = lost {
            self.lose(reason);
        }
    }

    /// Starts a waiting take once the device delivers audio, not merely opens: a dead device would otherwise leave an
    /// empty folder for every attempt.
    fn resume(&mut self, now: Instant) {
        if self.take.is_some() || now < self.resume_at || self.session.as_ref().is_none_or(|s| s.blocks == 0) {
            return;
        }
        let Some(Waiting { config, origin, resumed }) = self.waiting.clone() else { return };
        let min_free = if resumed { MIN_FREE_TO_RESUME } else { MIN_FREE_TO_START };
        match self.start_take(config, origin, min_free) {
            Ok(()) => {
                self.stop_waiting();
                if let Some(take) = &mut self.take {
                    take.resumed = resumed;
                    take.note("started as soon as it was possible");
                }
                let place = if resumed { "goes on in a new folder" } else { "has started" };
                self.news = Some(format!("The recording {place}."));
                self.warning.clone_from(&self.news);
            }
            Err(e) => {
                let warning = format!("{START_FAILED}: {e}. Trying again.");
                self.wait_warning = Some(warning.clone());
                self.warning = Some(warning);
                self.hold_off();
            }
        }
    }

    fn hold_off(&mut self) {
        self.resume_at = Instant::now() + self.resume_pause;
        self.resume_pause = (self.resume_pause * 2).min(self.parts.timing.resume_max);
    }

    fn watch_take(&mut self, now: Instant) {
        let Some(take) = &mut self.take else { return };
        let frames = take.progress.frames.load(Ordering::Relaxed);
        if frames != self.grown.0 {
            self.grown = (frames, now);
        }
        let stuck = self.parts.timing.stuck;
        self.writing = if self.overflowed.is_some_and(|at| now.duration_since(at) < stuck) {
            Writing::Losing
        } else if now.duration_since(self.grown.1) >= stuck
            // Without audio the device is to blame, not the disk.
            && self.session.as_ref().is_some_and(|s| s.last_block > self.grown.1 + stuck / 2)
        {
            Writing::Stalled
        } else {
            Writing::Fine
        };
        if let Some(warning) = take.take_warning() {
            self.warning = Some(warning);
        }
        let losses = self.session.as_ref().map(Session::losses).unwrap_or_default();
        let mut news = None;
        let fault = take.watch(&self.parts, losses, &mut self.left, &mut news);
        if news.is_some() {
            self.news.clone_from(&news);
            self.warning = news;
        }
        let Some(fault) = fault else { return };
        let reason = fault.text();
        // The disk may come back, as a USB disk with a loose plug does. One that never worked is the user's to solve.
        let worked = take.status().elapsed >= self.parts.timing.healthy;
        let again = ((worked || take.resumed) && !take.all_full()).then(|| Waiting {
            config: take.config.clone(),
            origin: take.origin,
            resumed: true,
        });
        self.end_take(reason, false, false);
        if let Some(waiting) = again {
            if worked && fault != Fault::Full {
                // At once: a FAT32 disk ends every file at 4 GB and is well otherwise.
                self.resume_pause = self.parts.timing.resume_retry;
                self.resume_at = Instant::now();
            } else {
                self.hold_off();
            }
            let warning = format!("The recording stopped: {reason}. It goes on in a new folder when the disk works.");
            self.wait(waiting, warning);
        }
    }

    fn watch_disk(&mut self, now: Instant) {
        for (n, disk) in self.disks.iter_mut().enumerate() {
            if let Some((folder, free)) = disk.answer()
                && let Some(take) = self.take.as_mut().or(self.check.as_mut().and_then(check::Check::take))
            {
                take.set_free(n, &folder, free);
            }
        }
        if let Some(take) = &self.take {
            self.disk_free = take.free();
        }
        let Some(take) = self.take.as_mut().or(self.check.as_mut().and_then(check::Check::take)) else { return };
        if now >= self.disk_at {
            self.disk_at = now + self.parts.timing.disk_check;
            for (n, folder) in take.folders() {
                self.disks[n].check(folder);
            }
        }
    }

    /// The take as the window shows it. While the disk is stuck the take itself does not know yet what is lost.
    fn take_status(&self) -> Option<TakeStatus> {
        let take = self.take.as_ref()?;
        let mut status = take.status();
        if self.writing != Writing::Fine
            && let Some(session) = &self.session
        {
            let (driver, ring) = take.lost(session.losses());
            if driver + ring > status.lost_frames {
                status.lost_frames = driver + ring;
                status.gaps += 1;
            }
        }
        Some(status)
    }

    fn publish(&self) {
        self.shared.beat();
        // A disk that is only slow is given a moment.
        let unfinished = |check: bool| {
            let timing = &self.parts.timing;
            // One that kept up until its check was broken off is only busy: that is no reason to refuse a start.
            let patience = |left: &Left| if left.hung { timing.stuck } else { timing.leave };
            // The take is over without them: nobody waits any longer, and the window may close now.
            let named = |left: &Left| {
                self.last_take.as_ref().is_some_and(|last| last.unfinished.iter().any(|f| Some(f) == left.unfinished()))
            };
            let stuck = |left: &&Left| left.check == check && (left.since.elapsed() >= patience(left) || named(left));
            self.left.iter().filter(stuck).filter_map(Left::unfinished).cloned().collect()
        };
        let status = Status {
            health: Health::Working,
            device: self.device.clone(),
            take: self.take_status(),
            finishing: false,
            writing: self.writing,
            waiting: self.waiting.as_ref().map(|w| w.origin),
            refused: self.refused,
            last_take: self.last_take.clone(),
            check: self.check.as_ref().map(check::Check::status),
            last_check: self.last_check.clone(),
            real_rate: self.session.as_ref().and_then(|s| s.pace.real_rate),
            ring_fill: self.session.as_ref().map_or(0.0, Session::ring_fill),
            disk_free: self.disk_free,
            unfinished: unfinished(false),
            unfinished_checks: unfinished(true),
            warning: self.warning.clone(),
        };
        *lock(&self.shared.status) = status;
    }
}

fn off_rate(real: u32, reported: u32) -> String {
    format!("the device runs at about {real} Hz but says {reported} Hz: the files may have the wrong speed")
}
