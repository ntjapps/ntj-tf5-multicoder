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
mod destination;
mod pump;
mod queue;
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

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TakeConfig {
    pub folder: PathBuf,
    /// A second folder, for a safety copy on another disk. The same one as `folder` is no copy and is ignored.
    pub copy: Option<PathBuf>,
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
    /// Records so much audio like a take, but only to see whether all works. `Status::check`, then `Status::last_check`
    /// tell of it. `Start` breaks it off at once and is not held up by it; `Stop` of the user and `Close` break it off too.
    /// Ignored while a take runs or waits.
    Check {
        config: TakeConfig,
        length: Duration,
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
    /// The folder in which the take began: the main one if its disk worked. It stays the same for the whole take.
    pub folder: PathBuf,
    pub origin: Origin,
    pub elapsed: Duration,
    pub tracks: usize,
    /// Tracks that stopped with an error: file name and reason. With a safety copy the name tells the folder too.
    pub failed: Vec<(String, String)>,
    /// How many tracks are written nowhere any more: they failed in every folder that is still written to.
    pub nowhere: usize,
    /// Lost audio, in frames. Silence was written in its place, except for what is missing at the end of the take.
    pub lost_frames: u64,
    pub gaps: u32,
    /// The main folder, then the safety copy if one is wanted. The take runs as long as one of them is written to.
    pub disks: Vec<DiskStatus>,
}

/// One of the folders that a take is written to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskStatus {
    /// The safety copy, not the main folder.
    pub copy: bool,
    /// The last folder of the take on this disk, if there was one.
    pub folder: Option<PathBuf>,
    pub state: DiskState,
    /// The whole take so far is in `folder`. False after a pause or a late start, also when it is written to again.
    pub whole: bool,
    /// Folders with the same number are on the same volume. `None` when that is not known.
    pub volume: Option<u64>,
}

impl TakeStatus {
    /// How many folders fill the same disk. Two are taken to be on one disk unless it is known that they are not.
    pub fn folders_on_one_disk(&self) -> usize {
        let written = |disk: &&DiskStatus| !matches!(disk.state, DiskState::Down { .. });
        let volumes: Vec<_> = self.disks.iter().filter(written).map(|disk| disk.volume).collect();
        match volumes[..] {
            [Some(main), Some(copy)] if main != copy => 1,
            _ => volumes.len().max(1),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskState {
    Writing,
    /// It has taken nothing or too little for some seconds. The audio waits in memory; soon the disk is given up.
    Behind,
    /// Nothing is written to it. During a take it is tried again.
    Down {
        reason: String,
    },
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
    /// Folders of a disk that did not answer any more: their files may be unfinished.
    pub unfinished: Vec<PathBuf>,
}

/// The check that runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckStatus {
    pub length: Duration,
    pub elapsed: Duration,
    /// All audio is there, and the files are being finished.
    pub finishing: bool,
}

/// What was measured while a check ran. `crate::check` says what it means.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckTake {
    pub config: TakeConfig,
    pub length: Duration,
    pub driver: Option<String>,
    /// Why there was no audio, or none any more.
    pub no_audio: Option<String>,
    /// Why nothing was written, or nothing any more.
    pub not_written: Option<String>,
    pub sample_rate: u32,
    /// As `Status::real_rate`.
    pub real_rate: Option<u32>,
    /// What the device delivered, in frames, with those that were lost, and in what time.
    pub delivered: u64,
    pub took: Duration,
    /// Frames that were lost by the driver or because the ring was full.
    pub lost: u64,
    /// The driver reported trouble, or its count of samples leapt.
    pub stumbled: bool,
    /// The highest peak per track, 1.0 is full scale. `None` when the device has no such input.
    pub peaks: Vec<Option<f32>>,
    /// Length of the check, in frames.
    pub frames: u64,
    /// The main folder, then the safety copy. Empty when nothing could be written.
    pub folders: Vec<CheckFolder>,
    /// Whether the system agreed not to sleep.
    pub awake: Option<bool>,
    pub warnings: Vec<String>,
}

/// One folder of a check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckFolder {
    pub copy: bool,
    pub folder: Option<PathBuf>,
    /// The names of all files that were made in it.
    pub files: Vec<String>,
    /// How long the tracks must be.
    pub frames: u64,
    /// Written to from the first sample on.
    pub whole: bool,
    /// Why it was given up.
    pub down: Option<String>,
    /// Tracks that failed: file name and reason.
    pub failed: Vec<(String, String)>,
    /// The most audio that waited for the disk.
    pub behind: Duration,
    /// How long the files took to be finished after the last sample; `None` when they were not.
    pub finishing: Option<Duration>,
}

impl CheckFolder {
    /// Deletes the files of the check and nothing else; the folder only when it is empty then.
    pub fn delete(&self) -> io::Result<()> {
        self.folder.as_ref().map_or(Ok(()), |folder| destination::delete(folder, &self.files))
    }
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
    /// Never at the same time as `take`: a check is no recording.
    pub check: Option<CheckStatus>,
    /// The last check that was not broken off.
    pub last_check: Option<Arc<CheckTake>>,
    /// The rate at which the device really runs, about, when it is clearly not the one that it reports.
    pub real_rate: Option<u32>,
    /// How full the ring is, 0.0 to 1.0; near 1.0 the disk or the processor is too slow.
    pub ring_fill: f32,
    /// Free bytes where the take is (or would be) written, when known; with a safety copy those of the fuller disk.
    pub disk_free: Option<u64>,
    /// Folders of takes, or of parts of them, whose disk does not answer: their files may be unfinished. Each goes from
    /// the list if its files are finished after all.
    pub unfinished: Vec<PathBuf>,
    /// The same for checks: no recording is in them, but their disk does not answer.
    pub unfinished_checks: Vec<PathBuf>,
    /// The last problem, in words for the user.
    pub warning: Option<String>,
}

/// The highest 24-bit sample is a little below 1.0.
pub const CLIP: f32 = 0.999;
/// -120 dBFS. A channel that the mixer does not send is all zeros; a connected input has noise above this.
pub const SILENCE: f32 = 1e-6;

/// Peak per input since the last look, written by the pump thread and read by the window.
pub struct Meters {
    peaks: Vec<AtomicU32>,
    /// Since the start of the check.
    highest: Vec<AtomicU32>,
}

impl Meters {
    pub fn new(channels: usize) -> Arc<Self> {
        let zeros = || (0..channels).map(|_| AtomicU32::new(0)).collect();
        Arc::new(Self { peaks: zeros(), highest: zeros() })
    }

    /// Raises the peak of one input. `value` is linear, 1.0 is full scale.
    pub fn raise(&self, channel: usize, value: f32) {
        for p in [&self.peaks, &self.highest].into_iter().filter_map(|peaks| peaks.get(channel)) {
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

    fn start_of_check(&self) {
        self.highest.iter().for_each(|p| p.store(0, Ordering::Relaxed));
    }

    fn highest(&self, channel: usize) -> Option<f32> {
        self.highest.get(channel).map(|p| f32::from_bits(p.load(Ordering::Relaxed)))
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
    /// With one folder ready, how long a take waits for the other, so that both begin at the same sample.
    pub together: Duration,
    /// Once the take is finished on one disk, how long the files on the other one are waited for.
    pub leave: Duration,
    /// The control thread is called silent after this.
    pub silent: Duration,
    /// Chunks of 100 ms that may wait for one encoder thread, if the memory allows it. A full queue fills the ring, or
    /// ends the folder when the other one has room.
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
            together: Duration::from_secs(1),
            leave: Duration::from_secs(30),
            silent: Duration::from_secs(10),
            queue: 300,
        }
    }
}

pub type SourceOpener = Box<dyn FnMut(&str, u32) -> anyhow::Result<Box<dyn Source>> + Send>;
/// Called on the threads of the folders.
pub type SinkFactory = Arc<dyn Fn(&Path, TrackSpec) -> io::Result<Box<dyn TrackSink>> + Send + Sync>;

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
            create: Arc::new(crate::sink::create),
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
            status.check = None;
            // The files were finished while the thread unwound.
            if let Some(take) = status.take.take() {
                let reason = "internal error in the recorder".to_owned();
                status.last_take = Some(TakeSummary {
                    status: take,
                    reason,
                    expected: false,
                    end_missing: false,
                    unfinished: Vec::new(),
                });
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
    /// not come back: end the process then, a normal exit could hang in the same driver. The state is the last one.
    #[must_use]
    pub fn shutdown_within(mut self, limit: Duration) -> (bool, Status) {
        /// Without a sign of the control thread for this long, a take that it still shows cannot be finished either.
        const GIVE_UP: Duration = Duration::from_secs(60);
        let _ = self.commands.send(control::Msg::Quit);
        let last = || lock(&self.shared.status).clone();
        let Some(control) = self.control.take() else { return (true, last()) };
        let mut idle = Instant::now();
        while !control.is_finished() {
            if lock(&self.shared.status).take.is_some() && lock(&self.shared.beat).elapsed() < GIVE_UP {
                idle = Instant::now();
            } else if idle.elapsed() >= limit {
                return (false, last());
            }
            thread::sleep(Duration::from_millis(10));
        }
        (true, last())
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
