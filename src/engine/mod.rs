//! Owns the device and the recording. The window, the command line and the OBS link only send commands and read `Status`.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::free_space;
use crate::sink::{Format, TrackSink, TrackSpec};
use crate::source::{Source, StreamInfo};

mod control;
mod pump;
mod take;

/// `Status::warning` begins with this when a take that was asked for could not be started.
pub const START_FAILED: &str = "The recording could not be started";

/// No take is started with less free space than this.
pub const MIN_FREE_TO_START: u64 = 1_000_000_000;

/// Who started a take, or asks for its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    User,
    Obs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    /// Index of the input, from 0.
    pub input: usize,
    /// Name for the file, as typed; the engine makes it safe.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeConfig {
    pub folder: PathBuf,
    pub tracks: Vec<Track>,
    pub format: Format,
    pub bitrate: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Opens this driver (closing the one that is open) and keeps it open: a lost device is opened again.
    Open {
        driver: String,
    },
    Close,
    Start {
        config: TakeConfig,
        origin: Origin,
    },
    Stop {
        origin: Origin,
    },
    OpenControlPanel,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DeviceState {
    #[default]
    Closed,
    /// Being opened, or open without having delivered any audio yet.
    Opening { driver: String },
    /// Delivers audio.
    Running(StreamInfo),
    /// Not usable now; the engine keeps trying.
    Lost { driver: String, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeStatus {
    pub folder: PathBuf,
    pub origin: Origin,
    pub elapsed: Duration,
    pub tracks: usize,
    /// Tracks that stopped with an error: file name and reason.
    pub failed: Vec<(String, String)>,
    /// Lost audio, in frames. Silence was written in its place, except for what is missing at the end of the take.
    pub lost_frames: u64,
    pub gaps: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeSummary {
    pub status: TakeStatus,
    /// Why it ended, in words for the user.
    pub reason: String,
    /// False when the end was not asked for (device lost, disk full, error).
    pub expected: bool,
    /// Audio was lost at the very end, where no silence shows it.
    pub end_missing: bool,
}

/// Whether the control thread is at work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Health {
    #[default]
    Working,
    /// Nothing was heard of it for a while: a driver or a disk does not answer. A running take may still be written.
    Silent,
    /// It has ended because of an error. Only a restart of the program helps.
    Dead,
}

/// How the audio of the running take gets to the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Writing {
    #[default]
    Fine,
    /// The disk takes nothing. The audio still waits in memory, for less than a minute.
    Stalled,
    /// The memory is full as well: what comes from the mixer now is thrown away.
    Losing,
}

/// A copy of the engine's state; cheap enough to take for every picture of the window.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    pub health: Health,
    pub device: DeviceState,
    pub take: Option<TakeStatus>,
    /// `take` has ended, for whatever reason, and its files are being finished. Nothing new is recorded.
    pub finishing: bool,
    pub writing: Writing,
    /// A recording is wanted and waits for the device or the disk: it starts, in a new folder, as soon as it can.
    /// `Command::Stop` cancels it.
    pub waiting: Option<Origin>,
    /// Counts the takes that were asked for and could not be started; `warning` says why. One that OBS asked for is
    /// `waiting` instead.
    pub refused: u32,
    pub last_take: Option<TakeSummary>,
    /// The rate at which the device really runs, about, when it is clearly not the one that it reports.
    pub real_rate: Option<u32>,
    /// How full the ring is, 0.0 to 1.0; near 1.0 the disk or the processor is too slow.
    pub ring_fill: f32,
    /// Free bytes where the take is (or would be) written, when known.
    pub disk_free: Option<u64>,
    /// The last problem, in words for the user.
    pub warning: Option<String>,
}

/// Peak per input since the last look, written by the pump thread and read by the window.
pub struct Meters {
    peaks: Vec<AtomicU32>,
}

impl Meters {
    pub fn new(channels: usize) -> Arc<Self> {
        Arc::new(Self { peaks: (0..channels).map(|_| AtomicU32::new(0)).collect() })
    }

    /// Raises the peak of one input. `value` is linear, 1.0 is full scale.
    pub fn raise(&self, channel: usize, value: f32) {
        if let Some(p) = self.peaks.get(channel) {
            // For positive floats the order of the bits is the order of the values.
            p.fetch_max(value.max(0.0).to_bits(), Ordering::Relaxed);
        }
    }

    /// Returns the peak since the last call and starts again from silence.
    pub fn take(&self, channel: usize) -> f32 {
        self.peaks.get(channel).map_or(0.0, |p| f32::from_bits(p.swap(0, Ordering::Relaxed)))
    }

    pub fn channels(&self) -> usize {
        self.peaks.len()
    }
}

/// How long the engine waits for things. The defaults are those of `docs/design.md`; tests shorten them.
#[derive(Debug, Clone)]
pub struct Timing {
    /// What the ring between the driver and the pump holds.
    pub ring: Duration,
    /// A running device without a block for this long is lost.
    pub stall: Duration,
    /// A take that does not grow for this long, although the device delivers, is `Writing::Stalled`.
    pub stuck: Duration,
    pub checkpoint: Duration,
    /// Every file is flushed to the disk once in this time.
    pub sync: Duration,
    /// Pause before the first attempt to open a lost device again; it doubles up to `reconnect_max`.
    pub reconnect_first: Duration,
    pub reconnect_max: Duration,
    /// A device that ran this long starts again with the short pause.
    pub healthy: Duration,
    pub disk_check: Duration,
    /// The rate of the device is measured over this long.
    pub rate_window: Duration,
    /// Pause before a waiting take that could not be started is tried again; it doubles up to `resume_max`.
    pub resume_retry: Duration,
    pub resume_max: Duration,
    /// The control thread is called silent after this.
    pub silent: Duration,
    /// Chunks of 100 ms that may wait for one encoder thread, if the memory allows it; a full queue fills the ring.
    pub queue: usize,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            ring: Duration::from_secs(10),
            stall: Duration::from_secs(2),
            stuck: Duration::from_secs(2),
            checkpoint: Duration::from_secs(2),
            sync: Duration::from_secs(10),
            reconnect_first: Duration::from_millis(500),
            reconnect_max: Duration::from_secs(5),
            healthy: Duration::from_secs(10),
            disk_check: Duration::from_secs(1),
            rate_window: Duration::from_secs(10),
            resume_retry: Duration::from_secs(5),
            resume_max: Duration::from_secs(60),
            silent: Duration::from_secs(10),
            queue: 300,
        }
    }
}

pub type SourceOpener = Box<dyn FnMut(&str, u32) -> anyhow::Result<Box<dyn Source>> + Send>;
pub type SinkFactory = Box<dyn FnMut(&Path, TrackSpec) -> io::Result<Box<dyn TrackSink>> + Send>;

/// What the engine gets from outside, so that tests can stand in for the device and the disk.
pub struct Parts {
    pub open: SourceOpener,
    pub create: SinkFactory,
    pub disk_free: free_space::Ask<Option<u64>>,
    pub timing: Timing,
}

impl Default for Parts {
    fn default() -> Self {
        Self {
            open: Box::new(crate::source::open),
            create: Box::new(crate::sink::create),
            disk_free: Arc::new(crate::platform::disk_free),
            timing: Timing::default(),
        }
    }
}

/// What the engine's threads and its owner share.
struct Shared {
    status: Mutex<Status>,
    meters: Mutex<Arc<Meters>>,
    /// When the control thread last showed that it runs.
    beat: Mutex<Instant>,
}

impl Shared {
    fn beat(&self) {
        *lock(&self.beat) = Instant::now();
    }
}

/// A panic elsewhere must not take the status, the log or the list of failed tracks away.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The recorder. Dropping it finishes the files.
pub struct Engine {
    commands: Sender<control::Msg>,
    shared: Arc<Shared>,
    control: Option<JoinHandle<()>>,
    silent: Duration,
}

impl Engine {
    pub fn spawn() -> Engine {
        Self::spawn_with(Parts::default())
    }

    pub fn spawn_with(parts: Parts) -> Engine {
        let (commands, receiver) = mpsc::channel();
        let shared = Arc::new(Shared {
            status: Mutex::new(Status::default()),
            meters: Mutex::new(Meters::new(0)),
            beat: Mutex::new(Instant::now()),
        });
        let silent = parts.timing.silent;
        let for_thread = shared.clone();
        let control = thread::Builder::new()
            .name("control".into())
            .spawn(move || control::run(parts, for_thread, &receiver))
            .map_err(|e| lock(&shared.status).warning = Some(format!("The recorder could not be started: {e}")))
            .ok();
        Engine { commands, shared, control, silent }
    }

    /// Returns at once; `status` shows what came of it.
    pub fn send(&self, command: Command) {
        // Fails only when the control thread has died, which `status` reports.
        let _ = self.commands.send(control::Msg::Command(command));
    }

    pub fn status(&self) -> Status {
        let mut status = lock(&self.shared.status).clone();
        if self.control.as_ref().is_none_or(JoinHandle::is_finished) {
            status.health = Health::Dead;
            status.waiting = None;
            // The files were finished while the thread unwound.
            if let Some(take) = status.take.take() {
                let reason = "internal error in the recorder".to_owned();
                status.last_take = Some(TakeSummary { status: take, reason, expected: false, end_missing: false });
            }
        } else if lock(&self.shared.beat).elapsed() > self.silent {
            status.health = Health::Silent;
        }
        status
    }

    /// The meters of the open device; ask again after a device change.
    pub fn meters(&self) -> Arc<Meters> {
        lock(&self.shared.meters).clone()
    }

    /// Ends the take and closes the device. Returns when the files are finished.
    pub fn shutdown(self) {
        drop(self);
    }

    /// As `shutdown`, but once the files are finished it waits only so long for the driver. False when the driver did
    /// not come back: end the process then, a normal exit could hang in the same driver.
    #[must_use]
    pub fn shutdown_within(mut self, limit: Duration) -> bool {
        /// Without a sign of the control thread for this long, a take that it still shows cannot be finished either.
        const GIVE_UP: Duration = Duration::from_secs(60);
        let _ = self.commands.send(control::Msg::Quit);
        let Some(control) = self.control.take() else { return true };
        let mut idle = Instant::now();
        while !control.is_finished() {
            if lock(&self.shared.status).take.is_some() && lock(&self.shared.beat).elapsed() < GIVE_UP {
                idle = Instant::now();
            } else if idle.elapsed() >= limit {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
        true
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.commands.send(control::Msg::Quit);
        if let Some(control) = self.control.take() {
            // After a panic there is nothing left to wait for.
            let _ = control.join();
        }
    }
}
