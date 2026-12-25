//! The window, written against `egui` only, so that it is tested without a screen. `src/bin/gui` puts it in a real one.
//! `App::logic` does the work and runs also while the window is minimised; `App::ui` only draws and takes clicks.

mod alerts;
mod check;
mod meter;
mod panel;
mod strips;
mod text;
mod theme;
mod view;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use egui::ViewportCommand;

use crate::alert::Alerts;
use crate::disk::{self, Disk, same_folder};
use crate::engine::{
    Command, DeviceState, Engine, Health, MIN_FREE_TO_START, Meters, Origin, Status, TakeConfig, TakeSummary, Writing,
};
use crate::free_space::{self, FreeSpace};
use crate::obs::{Follow, FollowAction, ObsEvent, ObsLink, ObsState};
use crate::settings::{ChannelSetting, ObsSettings, Settings};
use crate::sink::{DEFAULT_MP3_BITRATE, MP3_BITRATES};
use crate::source::{MAX_CHANNELS, TEST_SIGNAL, is_preferred, preference};

use meter::Meter;
pub(crate) use text::seconds_left;

const FRAME: Duration = Duration::from_millis(40);
const FRAME_MINIMISED: Duration = Duration::from_millis(500);
/// Record and Stop are the same button, so the second click of a double click would undo the first.
const DOUBLE_CLICK_GUARD: Duration = Duration::from_millis(800);
/// A disk that was asleep needs a while for the first file.
const START_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// A recorder that does not answer is not waited for any longer when the program is to be closed.
const QUIT_TIMEOUT: Duration = Duration::from_secs(60);
const SILENCE_AFTER: Duration = Duration::from_secs(10);
/// A channel that had a signal is reported when it was all zeros for this long. Long, because a muted source may be.
const QUIET_AFTER: Duration = Duration::from_secs(30);
/// All of them at once are not muted by hand.
const ALL_QUIET_AFTER: Duration = Duration::from_secs(8);
/// Before a start that OBS asked for while nothing was ticked, the ticks must have been left alone for so long.
const TICKS_SETTLED: Duration = Duration::from_secs(5);
/// A hidden warning comes back after this when more audio is lost.
const HIDDEN_FOR: Duration = Duration::from_secs(60);
const SAVE_DELAY: Duration = Duration::from_millis(500);
/// The OBS link is started again this long after the last key in its settings.
const OBS_DELAY: Duration = Duration::from_secs(1);
/// Pause between two looks for a mixer that was switched on after the program.
const DRIVERS_EVERY: Duration = Duration::from_secs(3);
const DISK_EVERY: Duration = Duration::from_secs(5);
const POWER_EVERY: Duration = Duration::from_secs(5);

/// The engine, as the window needs it.
pub trait Recorder {
    fn send(&mut self, command: Command);
    fn status(&self) -> Status;
    fn meters(&self) -> Arc<Meters>;
}

impl Recorder for Engine {
    fn send(&mut self, command: Command) {
        Engine::send(self, command);
    }

    fn status(&self) -> Status {
        Engine::status(self)
    }

    fn meters(&self) -> Arc<Meters> {
        Engine::meters(self)
    }
}

/// For a program that keeps a second handle, to end the recording when the system shuts down.
impl<R: Recorder> Recorder for &Mutex<Option<R>> {
    fn send(&mut self, command: Command) {
        if let Some(recorder) = self.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            recorder.send(command);
        }
    }

    fn status(&self) -> Status {
        self.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(Recorder::status).unwrap_or_default()
    }

    fn meters(&self) -> Arc<Meters> {
        let meters = self.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(Recorder::meters);
        meters.unwrap_or_else(|| Meters::new(0))
    }
}

/// The OBS link, as the window needs it.
pub trait ObsHandle {
    fn poll(&mut self) -> Vec<ObsEvent>;
    fn state(&self) -> ObsState;
}

impl ObsHandle for ObsLink {
    fn poll(&mut self) -> Vec<ObsEvent> {
        ObsLink::poll(self)
    }

    fn state(&self) -> ObsState {
        ObsLink::state(self)
    }
}

type Save = dyn Fn(&Settings) -> io::Result<()>;

/// Everything outside the window that it calls, so that tests can stand in for it.
pub struct Env {
    /// Also called on another thread, because it may block.
    pub list_drivers: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
    pub disk: free_space::Ask<Disk>,
    pub on_battery: Box<dyn Fn() -> Option<bool>>,
    pub save: Box<Save>,
    pub start_obs: Box<dyn Fn(ObsSettings) -> Box<dyn ObsHandle>>,
    /// The program around the window starts them, since they go on when the window fails.
    pub alerts: Alerts,
    pub now: Box<dyn Fn() -> Instant>,
    /// Used while the user has not chosen a folder.
    pub default_folder: Option<PathBuf>,
    /// Folders that a program copies to the internet.
    pub cloud_folders: Vec<PathBuf>,
}

impl Env {
    pub fn system(default_folder: Option<PathBuf>, cloud_folders: Vec<PathBuf>, alerts: Alerts) -> Self {
        Self {
            list_drivers: Arc::new(crate::source::list_drivers),
            disk: Arc::new(disk::look),
            on_battery: Box::new(crate::platform::on_battery),
            save: Box::new(Settings::save),
            start_obs: Box::new(|settings| -> Box<dyn ObsHandle> { Box::new(ObsLink::start(settings)) }),
            alerts,
            now: Box::new(Instant::now),
            default_folder,
            cloud_folders,
        }
    }
}

/// What the window asks the program around it to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Show a folder picker that starts here; answer with `App::folder_chosen`.
    ChooseFolder(Option<PathBuf>),
    /// The same for the safety copy; answer with `App::copy_folder_chosen`.
    ChooseCopyFolder(Option<PathBuf>),
    OpenFolder(PathBuf),
}

/// What the big button and the state words are about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    /// Start was sent, the engine has not shown the take yet.
    Starting(Origin),
    Recording(Origin),
    Stopping,
    /// The engine waits for the mixer or the disk and starts, in a new folder, as soon as it can.
    Waiting(Origin),
}

impl Phase {
    fn running(self) -> Option<Origin> {
        match self {
            Self::Starting(origin) | Self::Recording(origin) | Self::Waiting(origin) => Some(origin),
            Self::Idle | Self::Stopping => None,
        }
    }

    fn shows_stop(self) -> bool {
        self != Self::Idle
    }
}

/// Looks at the disk of a folder while nothing is recorded.
struct DiskWatch {
    space: FreeSpace<Disk>,
    disk: Disk,
    checked: Option<(Instant, PathBuf)>,
}

impl DiskWatch {
    fn new(ask: free_space::Ask<Disk>) -> Self {
        Self { space: FreeSpace::new(ask), disk: Disk::default(), checked: None }
    }

    fn look(&mut self, folder: Option<PathBuf>, recording: bool, now: Instant) {
        let answer = self.space.answer();
        if recording {
            self.checked = None;
            return;
        }
        let Some(folder) = folder else {
            self.disk = Disk::default();
            return;
        };
        if let Some((_, disk)) = answer.filter(|(asked, _)| *asked == folder) {
            self.disk = disk;
        }
        let fresh = (self.checked.as_ref())
            .is_some_and(|(at, checked)| *checked == folder && now.saturating_duration_since(*at) < DISK_EVERY);
        if !fresh {
            if self.checked.as_ref().is_some_and(|(_, checked)| *checked != folder) {
                self.disk = Disk::default();
            }
            self.space.check(&folder);
            self.checked = Some((now, folder));
        }
    }
}

/// A warning of the engine that the user does not want to see any more.
struct Hidden {
    text: String,
    at: Instant,
    lost_frames: u64,
}

pub struct App {
    recorder: Box<dyn Recorder>,
    env: Env,
    settings: Settings,
    status: Status,
    drivers: Vec<String>,
    driver: Option<String>,
    /// The user chose the driver, now or earlier. One that the program chose may be replaced by a better one.
    driver_chosen: bool,
    listing: Option<Receiver<Vec<String>>>,
    drivers_listed: Instant,
    /// Number of strips. `meters` has this length, `settings.channels` at least this.
    inputs: usize,
    meters: Vec<Meter>,

    link: Option<Box<dyn ObsHandle>>,
    follow: Follow,
    /// OBS records and a take should run, but it could not be started yet.
    obs_wants: bool,
    obs_edited: Option<Instant>,
    /// OBS asked for a take while nothing was ticked: the user is choosing.
    obs_waits_for_ticks: bool,
    ticks_changed: Option<Instant>,

    pending: Option<(Origin, Instant)>,
    stopping: Option<Instant>,
    /// The elapsed time of the take when it last changed.
    progress: (Duration, Instant),
    take_folder: Option<PathBuf>,
    take_since: Instant,
    seen_last_take: Option<TakeSummary>,
    button_stops: bool,
    button_changed: Option<Instant>,

    check: check::Check,
    ended: Option<TakeSummary>,
    /// Why a take was not started, if the engine said it.
    start_failed: Option<Option<String>>,
    hidden_warning: Option<Hidden>,
    hidden_silent: Vec<usize>,
    hidden_quiet: Vec<usize>,
    /// The last take ended as asked, and nothing has changed since.
    finished: bool,
    load_warning: Option<String>,
    save_error: Option<String>,
    problem: Option<String>,

    unsaved: Option<Instant>,
    main_disk: DiskWatch,
    copy_disk: DiskWatch,
    on_battery: Option<bool>,
    power_checked: Option<Instant>,
    ask_close: bool,
    quitting: bool,
    /// The user has read which files may be unfinished, before the program closes.
    unfinished_seen: bool,
    /// Since when the recorder has not answered.
    silent_since: Option<Instant>,
    about: bool,
    actions: Vec<Action>,
    styled: bool,
}

impl App {
    pub fn new(recorder: Box<dyn Recorder>, mut settings: Settings, load_warning: Option<String>, env: Env) -> Self {
        if !MP3_BITRATES.contains(&settings.bitrate) {
            settings.bitrate = DEFAULT_MP3_BITRATE;
        }
        if settings.channels.is_empty() {
            settings.channels = Settings::default().channels;
        }
        let now = (env.now)();
        let status = recorder.status();
        let driver = settings.driver.clone().filter(|driver| driver != TEST_SIGNAL);
        let mut app = Self {
            recorder,
            drivers: (env.list_drivers)(),
            driver_chosen: driver.is_some(),
            driver,
            listing: None,
            drivers_listed: now,
            inputs: 0,
            meters: Vec::new(),
            link: None,
            follow: Follow::default(),
            obs_wants: false,
            obs_edited: None,
            obs_waits_for_ticks: false,
            ticks_changed: None,
            pending: None,
            stopping: None,
            progress: (Duration::ZERO, now),
            take_folder: None,
            take_since: now,
            seen_last_take: status.last_take.clone(),
            button_stops: false,
            button_changed: None,
            check: check::Check::new(&status),
            ended: None,
            start_failed: None,
            hidden_warning: None,
            hidden_silent: Vec::new(),
            hidden_quiet: Vec::new(),
            finished: false,
            load_warning,
            save_error: None,
            problem: None,
            unsaved: None,
            main_disk: DiskWatch::new(env.disk.clone()),
            copy_disk: DiskWatch::new(env.disk.clone()),
            on_battery: None,
            power_checked: None,
            ask_close: false,
            quitting: false,
            unfinished_seen: false,
            silent_since: None,
            about: false,
            actions: Vec::new(),
            styled: false,
            status,
            settings,
            env,
        };
        app.set_inputs(app.settings.channels.len());
        if let Some(driver) = app.driver.clone() {
            app.recorder.send(Command::Open { driver });
        } else {
            app.open_the_best();
        }
        app.restart_obs();
        app.env.alerts.set(app.settings.alerts.clone());
        app
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// The state of the engine, as the window shows it.
    pub fn status(&self) -> &Status {
        &self.status
    }

    /// A take runs, or is about to.
    pub fn busy(&self) -> bool {
        self.phase() != Phase::Idle
    }

    /// The settings must stay as they are.
    fn locked(&self) -> bool {
        self.busy() || self.checking()
    }

    pub fn take_actions(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.actions)
    }

    pub fn folder_chosen(&mut self, folder: PathBuf) {
        if self.locked() {
            self.report("The folder was not changed, because a recording or a check is running.".to_owned());
            return;
        }
        if self.settings.copy_folder.as_ref().is_some_and(|copy| same_folder(copy, &folder)) {
            self.report("The folder was not changed, because it is the folder of the safety copy.".to_owned());
            return;
        }
        self.settings.folder = Some(folder);
        self.changed();
    }

    pub fn copy_folder_chosen(&mut self, folder: PathBuf) {
        if self.locked() {
            self.report("The folder was not changed, because a recording or a check is running.".to_owned());
        } else if self.folder().is_some_and(|main| same_folder(&main, &folder)) {
            let why = "The safety copy needs another folder than the recordings, best on another disk.";
            self.report(why.to_owned());
        } else {
            self.settings.copy_folder = Some(folder);
            self.changed();
        }
    }

    /// Shows a problem of the program around the window.
    pub fn report(&mut self, problem: String) {
        self.problem = Some(problem);
    }

    /// Writes settings that are still waiting to be written.
    pub fn flush(&mut self) {
        if self.unsaved.take().is_some() {
            self.env.alerts.set(self.settings.alerts.clone());
            self.save_error = (self.env.save)(&self.settings).err().map(|e| format!("Settings were not saved: {e}"));
        }
    }

    pub fn logic(&mut self, ctx: &egui::Context) {
        if !self.styled {
            theme::apply(ctx);
            self.styled = true;
        }
        let now = (self.env.now)();
        let status = self.recorder.status();
        self.observe(status, now);
        self.observe_check(now);
        self.read_meters(now);
        self.look_for_the_mixer(now);
        self.follow_obs(now);
        if self.phase().shows_stop() != self.button_stops {
            self.button_stops = !self.button_stops;
            self.button_changed = Some(now);
        }
        let recording = self.status.take.is_some();
        self.main_disk.look(self.folder(), recording, now);
        self.copy_disk.look(self.copy_folder(), recording, now);
        if self.power_checked.is_none_or(|t| now.saturating_duration_since(t) >= POWER_EVERY) {
            self.on_battery = (self.env.on_battery)();
            self.power_checked = Some(now);
        }
        if self.unsaved.is_some_and(|t| now.saturating_duration_since(t) >= SAVE_DELAY) {
            self.flush();
        }
        self.handle_close(ctx);
        self.tell_the_alerts(ctx);

        let minimised = ctx.input(|i| i.viewport().minimized == Some(true));
        ctx.request_repaint_after(if minimised { FRAME_MINIMISED } else { FRAME });
    }

    fn phase(&self) -> Phase {
        if let Some(take) = &self.status.take {
            let ending = self.stopping.is_some() || self.status.finishing;
            if ending { Phase::Stopping } else { Phase::Recording(take.origin) }
        } else if let Some((origin, _)) = self.pending {
            Phase::Starting(origin)
        } else if let Some(origin) = self.status.waiting {
            if self.stopping.is_some() { Phase::Stopping } else { Phase::Waiting(origin) }
        } else {
            Phase::Idle
        }
    }

    /// Takes over a new state of the engine.
    fn observe(&mut self, status: Status, now: Instant) {
        if let DeviceState::Running(info) = &status.device {
            self.set_inputs(info.inputs.len());
        }

        let folder = status.take.as_ref().map(|take| &take.folder);
        if folder != self.take_folder.as_ref() {
            if folder.is_some() {
                self.meters.iter_mut().for_each(Meter::start_of_take);
                self.take_since = now;
                self.start_failed = None;
                self.hidden_warning = None;
                self.hidden_silent.clear();
                self.hidden_quiet.clear();
                self.finished = false;
            }
            self.take_folder = folder.cloned();
        }
        if status.take.is_some() || status.waiting.is_some() {
            self.pending = None;
        }
        let elapsed = status.take.as_ref().map(|take| take.elapsed).unwrap_or_default();
        if elapsed != self.progress.0 {
            self.progress = (elapsed, now);
        }
        // Finishing the files may take long, but a take that still grows then was not stopped.
        let goes_on = |stopped: Instant| {
            now.saturating_duration_since(stopped) > STOP_TIMEOUT
                && now.saturating_duration_since(self.progress.1) < Duration::from_secs(1)
        };
        if (status.take.is_none() && status.waiting.is_none()) || self.stopping.is_some_and(goes_on) {
            self.stopping = None;
        }

        if status.last_take != self.seen_last_take {
            self.seen_last_take.clone_from(&status.last_take);
            if let Some(last) = &status.last_take {
                self.pending = None;
                self.finished = last.expected;
                if !last.expected {
                    self.ended = Some(last.clone());
                }
            }
        }

        let lost_frames = status.take.as_ref().map_or(0, |take| take.lost_frames);
        if self.hidden_warning.as_ref().is_some_and(|hidden| {
            status.warning.as_ref() != Some(&hidden.text)
                || (lost_frames > hidden.lost_frames && now.saturating_duration_since(hidden.at) >= HIDDEN_FOR)
        }) {
            self.hidden_warning = None;
        }
        if self.pending.is_some() && (status.refused != self.status.refused || status.health == Health::Dead) {
            self.pending = None;
            self.start_failed = Some(status.warning.clone());
            // The banner of the failed start says it already.
            self.hidden_warning = status.warning.clone().map(|text| Hidden { text, at: now, lost_frames });
        }

        if status.health == Health::Silent {
            self.silent_since.get_or_insert(now);
        } else {
            self.silent_since = None;
        }

        self.status = status;
    }

    /// While the disk takes nothing the meters stand still, and say nothing about the mixer.
    fn hears_the_mixer(&self) -> bool {
        matches!(self.phase(), Phase::Recording(_)) && self.status.writing == Writing::Fine
    }

    fn set_inputs(&mut self, count: usize) {
        let count = count.min(MAX_CHANNELS);
        while self.settings.channels.len() < count {
            let name = format!("CH {:02}", self.settings.channels.len() + 1);
            self.settings.channels.push(ChannelSetting { ticked: false, name });
        }
        if count != self.inputs {
            self.inputs = count;
            self.meters.resize_with(count, Meter::default);
        }
    }

    fn read_meters(&mut self, now: Instant) {
        let peaks = self.recorder.meters();
        for (input, meter) in self.meters.iter_mut().enumerate() {
            meter.update(peaks.take(input), now);
        }
    }

    /// Numbers (from 1) of the recorded channels that have delivered nothing but silence.
    fn silent_channels(&self) -> Vec<usize> {
        let long_enough =
            self.hears_the_mixer() && (self.env.now)().saturating_duration_since(self.take_since) >= SILENCE_AFTER;
        if !long_enough {
            return Vec::new();
        }
        (0..self.inputs)
            .filter(|&i| self.settings.channels[i].ticked && self.meters[i].silent())
            .map(|i| i + 1)
            .collect()
    }

    /// Numbers of the recorded channels that had a signal in this take and have none at all any more, and whether that
    /// is every one that had.
    fn quiet_channels(&self) -> (Vec<usize>, bool) {
        if !self.hears_the_mixer() {
            return (Vec::new(), false);
        }
        let now = (self.env.now)();
        let heard: Vec<(usize, Duration)> = (0..self.inputs)
            .filter(|&i| self.settings.channels[i].ticked)
            .filter_map(|i| Some((i + 1, self.meters[i].quiet_for(now)?)))
            .collect();
        let all = !heard.is_empty() && heard.iter().all(|(_, quiet)| *quiet >= ALL_QUIET_AFTER);
        let numbers = heard.into_iter().filter(|(_, quiet)| all || *quiet >= QUIET_AFTER).map(|(n, _)| n);
        (numbers.collect(), all)
    }

    /// Start was sent long ago, and the engine has not answered.
    fn start_is_late(&self) -> bool {
        self.pending.is_some_and(|(_, since)| (self.env.now)().saturating_duration_since(since) > START_TIMEOUT)
    }

    fn uses_test_signal(&self) -> bool {
        matches!(&self.status.device, DeviceState::Running(info) if info.driver == TEST_SIGNAL)
    }

    fn folder_is_in_a_cloud(&self) -> bool {
        // Windows and macOS do not care about upper and lower case.
        let lower = |path: &Path| path.to_string_lossy().to_lowercase();
        self.folder().into_iter().chain(self.copy_folder()).any(|folder| {
            let folder = lower(&folder);
            self.env.cloud_folders.iter().any(|cloud| Path::new(&folder).starts_with(lower(cloud)))
        })
    }

    fn restart_obs(&mut self) {
        if self.link.take().is_some() {
            // The policy sees it as a lost connection; it keeps what the user has stopped.
            self.follow.on_event(&ObsEvent::Disconnected, self.phase().running());
        }
        self.obs_wants = false;
        self.obs_edited = None;
        if self.settings.obs.enabled {
            self.link = Some((self.env.start_obs)(self.settings.obs.clone()));
        }
    }

    fn follow_obs(&mut self, now: Instant) {
        if self.obs_edited.is_some_and(|t| now.saturating_duration_since(t) >= OBS_DELAY) {
            self.restart_obs();
        }
        let events = self.link.as_mut().map(|link| link.poll()).unwrap_or_default();
        for event in events {
            if matches!(
                event,
                ObsEvent::RecordingStopped | ObsEvent::Disconnected | ObsEvent::Connected { recording: false }
            ) {
                self.obs_wants = false;
            }
            // A take that ended by itself may go on once its files are finished: a stop is about that too.
            let goes_on = self.status.take.as_ref().filter(|_| self.status.finishing && self.stopping.is_none());
            let running = match (&event, goes_on) {
                (ObsEvent::RecordingStopped, Some(take)) => Some(take.origin),
                _ => self.phase().running(),
            };
            match self.follow.on_event(&event, running) {
                Some(FollowAction::Start) => self.obs_wants = true,
                Some(FollowAction::Stop) => {
                    self.obs_wants = false;
                    if self.busy() {
                        self.stop(Origin::Obs);
                    }
                }
                None => {}
            }
        }
        if !self.obs_wants {
            self.obs_waits_for_ticks = false;
        } else if !self.quitting && !self.busy() {
            // Also long after the event: OBS may be recording before the driver is open.
            self.obs_waits_for_ticks |= self.ticked() == 0;
            let choosing = self.obs_waits_for_ticks
                && self.ticks_changed.is_some_and(|t| now.saturating_duration_since(t) < TICKS_SETTLED);
            if self.disabled_reason().is_none() && !choosing {
                self.obs_wants = false;
                self.start(Origin::Obs);
            }
        }
    }

    /// OBS records at this moment, as far as the link knows.
    fn obs_records(&self) -> bool {
        self.link.as_ref().is_some_and(|link| link.state() == ObsState::Connected { recording: true })
    }

    fn folder(&self) -> Option<PathBuf> {
        let chosen = self.settings.folder.clone().filter(|folder| !folder.as_os_str().is_empty());
        chosen.or_else(|| self.env.default_folder.clone())
    }

    /// Where the safety copy goes. The folder of the recordings itself, from an edited settings file, is no copy.
    fn copy_folder(&self) -> Option<PathBuf> {
        let main = self.folder();
        self.settings.copy_folder.clone().filter(|copy| main.is_none_or(|main| !same_folder(&main, copy)))
    }

    /// Both folders are on one disk, as far as is known.
    fn copy_on_the_same_disk(&self) -> bool {
        let volume = self.copy_disk.disk.volume;
        self.copy_folder().is_some() && volume.is_some() && volume == self.main_disk.disk.volume
    }

    /// Free bytes for a recording: with a safety copy those of the fuller disk.
    fn free(&self) -> Option<u64> {
        let copy = self.copy_folder().is_some().then_some(&self.copy_disk);
        let usable = [Some(&self.main_disk), copy].into_iter().flatten().filter(|watch| !watch.disk.unusable);
        let known = usable.filter_map(|watch| watch.disk.free).min();
        if self.status.take.is_some() { self.status.disk_free.or(known) } else { known }
    }

    /// How many folders a recording fills on the same disk.
    fn folders_on_one_disk(&self) -> usize {
        let (main, copy) = (&self.main_disk.disk, &self.copy_disk.disk);
        if let Some(take) = &self.status.take {
            take.folders_on_one_disk()
        } else if self.copy_folder().is_none() || main.unusable || copy.unusable {
            1
        } else {
            // Not known counts as the same, as in the check.
            let apart = main.volume.is_some() && copy.volume.is_some() && main.volume != copy.volume;
            if apart { 1 } else { 2 }
        }
    }

    /// Why nothing can be recorded to a folder.
    fn disk_trouble(&self, folder: &Path, disk: &Disk) -> Option<String> {
        if self.status.unfinished.iter().chain(&self.status.unfinished_checks).any(|take| take.parent() == Some(folder))
        {
            Some("Its disk does not answer. Unplug it and plug it in again, or restart the computer.".to_owned())
        } else if disk.unusable {
            Some("Nothing can be written there. Is its disk plugged in?".to_owned())
        } else {
            let free = disk.free.filter(|free| *free < MIN_FREE_TO_START)?;
            Some(format!("The disk is full: only {} are free. Delete old recordings.", text::gigabytes(free)))
        }
    }

    /// What is wrong with the main folder and with the safety copy.
    fn disk_troubles(&self) -> (Option<String>, Option<String>) {
        let main = self.folder().and_then(|folder| self.disk_trouble(&folder, &self.main_disk.disk));
        (main, self.copy_folder().and_then(|folder| self.disk_trouble(&folder, &self.copy_disk.disk)))
    }

    /// A recording can start, but on one of the two disks only.
    fn one_disk_only(&self) -> Option<String> {
        self.copy_folder()?;
        match self.disk_troubles() {
            (Some(why), None) => Some(format!("Only the safety copy would be written. The main folder: {why}")),
            (None, Some(why)) => Some(format!("There would be no safety copy. Its folder: {why}")),
            _ => None,
        }
    }

    fn ticked(&self) -> usize {
        self.settings.channels.iter().take(self.inputs).filter(|c| c.ticked).count()
    }

    /// Why a take cannot be started now.
    fn disabled_reason(&self) -> Option<String> {
        if self.status.health == Health::Dead {
            return Some("The recorder stopped because of an error inside it. Restart the program.".to_owned());
        }
        match &self.status.device {
            DeviceState::Closed => {
                return Some(
                    "No driver is running. Switch the mixer on, or choose its driver under Settings.".to_owned(),
                );
            }
            DeviceState::Opening { driver } => return Some(format!("No driver is running yet: opening {driver}.")),
            _ if self.status.health == Health::Silent => {
                let why =
                    "The driver does not answer. Close its settings window if it is open, or restart the program.";
                return Some(why.to_owned());
            }
            DeviceState::Lost { reason, .. } => {
                return Some(format!("No driver is running: {reason}. The program keeps trying."));
            }
            DeviceState::Running(_) => {}
        }
        if self.ticked() == 0 {
            Some("No channel is ticked.".to_owned())
        } else if self.folder().is_none() {
            Some("No folder is set. Choose one under Settings.".to_owned())
        } else {
            let copy = self.copy_folder().is_some();
            match self.disk_troubles() {
                (Some(why), None) if !copy => {
                    Some(format!("The folder for the recordings: {why} Or choose another folder under Settings."))
                }
                (Some(why), Some(copy)) => {
                    Some(format!("The folder for the recordings: {why} The safety copy: {copy}"))
                }
                _ => None,
            }
        }
    }

    fn start(&mut self, origin: Origin) {
        let Some(config) = self.config() else { return };
        let config = TakeConfig { copy: self.copy_folder(), ..config };
        // What is recorded is also what is found again after a crash.
        self.flush();
        self.recorder.send(Command::Start { config, origin });
        self.pending = Some((origin, (self.env.now)()));
        self.stopping = None;
        self.start_failed = None;
    }

    fn stop(&mut self, origin: Origin) {
        self.recorder.send(Command::Stop { origin });
        self.pending = None;
        if self.status.take.is_some() || self.status.waiting.is_some() {
            self.stopping = Some((self.env.now)());
        }
    }

    /// The big button.
    fn press(&mut self) {
        let now = (self.env.now)();
        if self.button_changed.is_some_and(|t| now.saturating_duration_since(t) < DOUBLE_CLICK_GUARD) {
            return;
        }
        match self.phase() {
            Phase::Idle if self.disabled_reason().is_none() => {
                self.follow.user_started();
                self.obs_wants = false;
                self.start(Origin::User);
            }
            Phase::Starting(_) | Phase::Recording(_) | Phase::Waiting(_) => self.user_stop(),
            Phase::Idle | Phase::Stopping => {}
        }
    }

    fn user_stop(&mut self) {
        self.follow.user_stopped();
        self.obs_wants = false;
        self.stop(Origin::User);
    }

    /// On macOS and Linux a mixer that is off is not in the list, so it is looked for until the user has chosen.
    fn look_for_the_mixer(&mut self, now: Instant) {
        match self.listing.as_ref().map(Receiver::try_recv) {
            Some(Err(TryRecvError::Empty)) => return,
            Some(answer) => {
                self.listing = None;
                self.drivers_listed = now;
                if let Ok(drivers) = answer
                    && !self.driver_chosen
                    && !self.locked()
                {
                    self.drivers = drivers;
                    self.open_the_best();
                }
            }
            None => {}
        }
        if self.driver_chosen || self.locked() || now.saturating_duration_since(self.drivers_listed) < DRIVERS_EVERY {
            return;
        }
        let (send, receive) = channel();
        let list = self.env.list_drivers.clone();
        let thread = thread::Builder::new().name("list drivers".into()).spawn(move || {
            // Fails only when the window is gone.
            let _ = send.send(list());
        });
        self.drivers_listed = now;
        self.listing = thread.is_ok().then_some(receive);
    }

    /// Opens the first driver of the list if it is made for this and better than the one that is open. One that is only
    /// as good is left: a mixer that is away must not be given up for another device.
    fn open_the_best(&mut self) {
        let Some(best) = self.drivers.first().filter(|name| is_preferred(name)).cloned() else { return };
        if self.driver.as_ref().is_none_or(|open| preference(&best) < preference(open)) {
            self.open_driver(best);
        }
    }

    pub fn select_driver(&mut self, driver: String) {
        // A list that was open when a recording started can still be clicked.
        if self.locked() {
            return;
        }
        self.driver_chosen = true;
        // Never remembered: it would be recorded instead of the mixer the next time.
        if driver != TEST_SIGNAL {
            self.settings.driver = Some(driver.clone());
            self.changed();
        }
        self.open_driver(driver);
    }

    fn open_driver(&mut self, driver: String) {
        self.driver = Some(driver.clone());
        self.meters.iter_mut().for_each(|meter| *meter = Meter::default());
        self.recorder.send(Command::Open { driver });
    }

    fn changed(&mut self) {
        self.unsaved = Some((self.env.now)());
    }

    fn obs_changed(&mut self) {
        self.changed();
        self.obs_edited = Some((self.env.now)());
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        // "Stop and close" closes only when the take is over, so that the window shows the files being finished.
        let silent = self.silent_since.map(|t| (self.env.now)().saturating_duration_since(t));
        let given_up = silent.is_some_and(|silent| silent > QUIT_TIMEOUT);
        let told = self.status.unfinished.is_empty() || self.unfinished_seen;
        let done = self.quitting && ((self.status.take.is_none() && told) || given_up);
        if ctx.input(|i| i.viewport().close_requested()) && self.busy() && !done {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
            self.ask_close = !self.quitting;
        }
        if done {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }
}
