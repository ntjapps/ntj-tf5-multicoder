//! The window with a fake engine, a fake OBS link and a clock that the test moves.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::accesskit::Toggled;
use egui::{ViewportCommand, ViewportEvent, ViewportId, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use multicoder::disk::Disk;
use multicoder::engine::{
    Command, DeviceState, Health, Meters, Origin, START_FAILED, Status, TakeStatus, TakeSummary, Writing,
};
use multicoder::obs::{ObsEvent, ObsState};
use multicoder::settings::Settings;
use multicoder::sink::Format;
use multicoder::source::{StreamInfo, TEST_SIGNAL};
use multicoder::ui::{Action, App, Env, ObsHandle, Recorder};

const YAMAHA: &str = "Yamaha Steinberg USB ASIO";
const DANTE: &str = "Dante Virtual Soundcard (x64)";

struct World {
    now: Instant,
    status: Status,
    meters: Arc<Meters>,
    sent: Vec<Command>,
    saved: Vec<Settings>,
    drivers: Arc<Mutex<Vec<String>>>,
    on_battery: bool,
    disk: Arc<Mutex<Disk>>,
    obs_events: Vec<ObsEvent>,
    /// Host of every link that was started.
    obs_starts: Vec<String>,
}

type Shared = Rc<RefCell<World>>;

struct FakeRecorder(Shared);

impl Recorder for FakeRecorder {
    fn send(&mut self, command: Command) {
        self.0.borrow_mut().sent.push(command);
    }

    fn status(&self) -> Status {
        self.0.borrow().status.clone()
    }

    fn meters(&self) -> Arc<Meters> {
        self.0.borrow().meters.clone()
    }
}

struct FakeObs(Shared);

impl ObsHandle for FakeObs {
    fn poll(&mut self) -> Vec<ObsEvent> {
        std::mem::take(&mut self.0.borrow_mut().obs_events)
    }

    fn state(&self) -> ObsState {
        ObsState::Connecting
    }
}

fn running(inputs: usize) -> DeviceState {
    DeviceState::Running(StreamInfo {
        driver: YAMAHA.to_owned(),
        sample_rate: 48_000,
        buffer_frames: 1024,
        inputs: (1..=inputs).map(|n| format!("Input {n}")).collect(),
    })
}

fn world(inputs: usize) -> Shared {
    Rc::new(RefCell::new(World {
        now: Instant::now(),
        status: Status { device: running(inputs), ..Status::default() },
        meters: Meters::new(inputs),
        sent: Vec::new(),
        saved: Vec::new(),
        drivers: Arc::new(Mutex::new(vec![YAMAHA.to_owned(), DANTE.to_owned()])),
        on_battery: false,
        disk: Arc::new(Mutex::new(Disk { free: Some(100 << 30), ..Disk::default() })),
        obs_events: Vec::new(),
        obs_starts: Vec::new(),
    }))
}

fn app(world: &Shared, settings: Settings, default_folder: Option<PathBuf>) -> App {
    let disk = world.borrow().disk.clone();
    let drivers = world.borrow().drivers.clone();
    let [power, saved, obs, clock] = std::array::from_fn(|_| world.clone());
    let env = Env {
        list_drivers: Arc::new(move || drivers.lock().unwrap().clone()),
        disk: Arc::new(move |_: &std::path::Path| *disk.lock().unwrap()),
        on_battery: Box::new(move || power.borrow().on_battery),
        save: Box::new(move |settings: &Settings| {
            saved.borrow_mut().saved.push(settings.clone());
            Ok(())
        }),
        start_obs: Box::new(move |settings| -> Box<dyn ObsHandle> {
            obs.borrow_mut().obs_starts.push(settings.host);
            Box::new(FakeObs(obs.clone()))
        }),
        now: Box::new(move || clock.borrow().now),
        default_folder,
        cloud_folders: vec![PathBuf::from("/Home/OneDrive")],
    };
    App::new(Box::new(FakeRecorder(world.clone())), settings, None, env)
}

struct Window {
    harness: Harness<'static, App>,
    world: Shared,
}

impl Window {
    fn new(inputs: usize) -> Self {
        Self::with(world(inputs), Settings::default())
    }

    fn with(world: Shared, settings: Settings) -> Self {
        Self::build(world.clone(), app(&world, settings, Some(PathBuf::from("recordings"))), 1280.0, 720.0)
    }

    fn build(world: Shared, app: App, width: f32, height: f32) -> Self {
        let harness = Harness::builder().with_size(vec2(width, height)).with_max_steps(12).build_ui_state(
            |ui, app: &mut App| {
                app.logic(&ui.ctx().clone());
                app.ui(ui);
            },
            app,
        );
        let mut window = Self { harness, world };
        window.run();
        window
    }

    fn run(&mut self) {
        self.harness.run();
        self.harness.step();
    }

    fn pass(&mut self, seconds: f32) {
        self.world.borrow_mut().now += Duration::from_secs_f32(seconds);
        self.run();
    }

    fn click(&mut self, label: &str) {
        self.harness.get_by_label(label).click();
        self.run();
    }

    fn has(&self, part: &str) -> bool {
        self.harness.query_all_by_label_contains(part).next().is_some()
    }

    fn disabled(&self, label: &str) -> bool {
        self.harness.get_by_label(label).accesskit_node().is_disabled()
    }

    fn sent(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.world.borrow_mut().sent)
    }

    fn stops(&mut self) -> Vec<Origin> {
        let stop = |c: Command| if let Command::Stop { origin } = c { Some(origin) } else { None };
        self.sent().into_iter().filter_map(stop).collect()
    }

    fn starts(&mut self) -> Vec<Origin> {
        let start = |c: Command| if let Command::Start { origin, .. } = c { Some(origin) } else { None };
        self.sent().into_iter().filter_map(start).collect()
    }

    fn take_begins(&mut self, origin: Origin) {
        self.world.borrow_mut().status.take = Some(take_status(origin));
        self.run();
    }

    fn take_ends(&mut self, expected: bool, reason: &str) {
        {
            let mut world = self.world.borrow_mut();
            let status = world.status.take.take().expect("a take");
            world.status.last_take =
                Some(TakeSummary { status, reason: reason.to_owned(), expected, end_missing: false });
        }
        self.run();
    }

    /// The mixer goes away during a take, and the engine waits for it.
    fn mixer_away(&mut self, origin: Origin, reason: &str) {
        {
            let status = &mut self.world.borrow_mut().status;
            status.device = DeviceState::Lost { driver: YAMAHA.to_owned(), reason: reason.to_owned() };
            status.waiting = Some(origin);
        }
        self.take_ends(false, reason);
    }

    fn obs(&mut self, event: ObsEvent) {
        self.world.borrow_mut().obs_events.push(event);
        self.run();
    }

    /// Clicks the close button of the window and returns what the program answered.
    fn close(&mut self) -> Vec<ViewportCommand> {
        let viewport = self.harness.input_mut().viewports.get_mut(&ViewportId::ROOT).expect("root");
        viewport.events.push(ViewportEvent::Close);
        self.commands()
    }

    fn commands(&mut self) -> Vec<ViewportCommand> {
        self.harness.step();
        self.harness.output().viewport_output[&ViewportId::ROOT].commands.clone()
    }
}

fn take_status(origin: Origin) -> TakeStatus {
    TakeStatus {
        folder: PathBuf::from("recordings/2026-12-25 09-00-12"),
        origin,
        elapsed: Duration::from_secs(3723),
        tracks: 32,
        failed: Vec::new(),
        lost_frames: 0,
        gaps: 0,
    }
}

fn with_obs() -> Settings {
    let mut settings = Settings::default();
    settings.obs.enabled = true;
    settings
}

#[test]
fn a_mixer_driver_is_opened_at_the_start_but_no_other_one() {
    let mut window = Window::new(34);
    assert_eq!(window.sent(), [Command::Open { driver: YAMAHA.to_owned() }]);

    let other = world(2);
    set_drivers(&other, &["Some sound card"]);
    let mut window = Window::with(other, Settings::default());
    assert!(window.sent().is_empty());
}

fn set_drivers(world: &Shared, names: &[&str]) {
    *world.borrow().drivers.lock().unwrap() = names.iter().map(|name| (*name).to_owned()).collect();
}

/// Connects other devices, and lets the window look for them on its thread.
fn plug(window: &mut Window, names: &[&str]) -> Vec<Command> {
    set_drivers(&window.world, names);
    for _ in 0..3 {
        window.pass(4.0);
        std::thread::sleep(Duration::from_millis(50));
    }
    window.sent()
}

const TF: &str = "Yamaha TF";

#[test]
fn a_mixer_that_is_switched_on_later_is_opened_and_obs_recorded() {
    let world = world(34);
    set_drivers(&world, &[TEST_SIGNAL]);
    world.borrow_mut().status.device = DeviceState::Closed;
    let mut window = Window::with(world, with_obs());
    window.obs(ObsEvent::RecordingStarted);
    assert!(plug(&mut window, &["Some sound card", TEST_SIGNAL]).is_empty());
    assert!(window.has("Switch the mixer on"));
    assert_eq!(plug(&mut window, &[TF, TEST_SIGNAL]), [Command::Open { driver: TF.to_owned() }], "once");
    window.world.borrow_mut().status.device = running(34);
    window.run();
    assert_eq!(window.starts(), [Origin::Obs]);
}

#[test]
fn a_better_device_replaces_only_one_that_the_program_chose_and_never_while_recording() {
    let open = |name: &str| Command::Open { driver: name.to_owned() };
    let start = |names: &[&str], settings: Settings| {
        let world = world(34);
        set_drivers(&world, names);
        Window::with(world, settings)
    };
    let mut window = start(&[DANTE], Settings::default());
    assert_eq!(window.sent(), [open(DANTE)]);
    window.take_begins(Origin::User);
    assert!(plug(&mut window, &[TF, DANTE]).is_empty(), "a take runs");
    window.mixer_away(Origin::User, "the cable is out");
    assert!(plug(&mut window, &[TF, DANTE]).is_empty(), "a take waits");
    window.world.borrow_mut().status.waiting = None;
    assert_eq!(plug(&mut window, &[TF, DANTE]), [open(TF)]);
    // The mixer goes away, or gets another name because of a twin.
    assert!(plug(&mut window, &[DANTE]).is_empty());
    assert!(plug(&mut window, &[]).is_empty());
    assert!(plug(&mut window, &["Yamaha TF (usb-1)", "Yamaha TF (usb-2)"]).is_empty());

    let mut window = start(&[DANTE, TEST_SIGNAL], Settings::default());
    window.click("Driver of the mixer");
    window.click(TEST_SIGNAL);
    window.sent();
    assert!(plug(&mut window, &[TF, DANTE, TEST_SIGNAL]).is_empty(), "chosen now");

    let mut window = start(&[DANTE], Settings { driver: Some(DANTE.to_owned()), ..Settings::default() });
    window.sent();
    assert!(plug(&mut window, &[TF, DANTE]).is_empty(), "chosen earlier");
}

#[test]
fn a_mixer_at_another_rate_than_it_says_is_pointed_out_but_does_not_stop_a_recording() {
    let mut window = Window::new(34);
    window.world.borrow_mut().status.real_rate = Some(44_100);
    window.run();
    assert!(window.has("The mixer runs at about 44100 Hz but says 48000 Hz: check its sample rate."));
    assert!(window.harness.query_by_label("READY").is_some() && !window.disabled("RECORD"));
    window.take_begins(Origin::User);
    assert!(window.has("The mixer runs at about 44100 Hz") && window.has("RECORDING"));
}

#[test]
fn choosing_a_driver_opens_and_remembers_it() {
    let mut window = Window::new(34);
    window.sent();
    window.click("Driver of the mixer");
    window.click(DANTE);
    assert_eq!(window.sent(), [Command::Open { driver: DANTE.to_owned() }]);
    window.pass(1.0);
    assert_eq!(window.world.borrow().saved.last().and_then(|s| s.driver.clone()).as_deref(), Some(DANTE));
}

#[test]
fn tick_all_and_untick_all_change_the_count() {
    let mut window = Window::new(34);
    assert!(window.has("32 of 34 channels will be recorded"));
    window.click("Tick all");
    assert!(window.has("34 of 34 channels will be recorded"));
    window.click("Untick all");
    assert!(window.has("0 of 34 channels will be recorded"));
    window.click("33");
    assert!(window.has("1 of 34 channels will be recorded"));
}

#[test]
fn settings_are_saved_once_after_a_change() {
    let mut window = Window::new(34);
    window.pass(1.0);
    assert!(window.world.borrow().saved.is_empty(), "nothing changed yet");
    window.click("33");
    window.pass(1.0);
    window.pass(1.0);
    let world = window.world.borrow();
    assert_eq!(world.saved.len(), 1);
    assert!(world.saved[0].channels[32].ticked);
}

#[test]
fn record_says_why_it_is_disabled() {
    let mut window = Window::new(34);
    assert!(!window.disabled("RECORD"));
    assert!(window.harness.query_by_label("READY").is_some());

    window.click("Untick all");
    assert!(window.disabled("RECORD"));
    assert!(window.has("No channel is ticked."));
    window.click("Tick all");

    window.world.borrow_mut().status.device = DeviceState::Closed;
    window.run();
    assert!(window.disabled("RECORD"));
    assert!(window.has("No driver is running."));

    let lost = DeviceState::Lost { driver: YAMAHA.to_owned(), reason: "the cable is out".to_owned() };
    window.world.borrow_mut().status.device = lost;
    window.run();
    assert!(window.disabled("RECORD"));
    assert!(window.has("the cable is out"));

    let ready = world(34);
    let without_folder = app(&ready, Settings::default(), None);
    let window = Window::build(ready, without_folder, 1280.0, 720.0);
    assert!(window.disabled("RECORD"));
    assert!(window.has("No folder is set."));
}

#[test]
fn record_sends_the_ticked_inputs_with_their_names() {
    let mut settings = Settings::default();
    settings.channels[1].name = "Pastor".to_owned();
    settings.channels[2].ticked = false;
    let mut window = Window::with(world(34), settings);
    window.sent();
    window.click("RECORD");
    let sent = window.sent();
    let [Command::Start { config, origin: Origin::User }] = &sent[..] else { panic!("{sent:?}") };
    assert_eq!(config.folder, PathBuf::from("recordings"));
    assert_eq!(config.tracks.len(), 31);
    assert_eq!((config.tracks[1].input, config.tracks[1].name.as_str()), (1, "Pastor"));
    assert_eq!(config.tracks[2].input, 3);
    assert_eq!(config.bitrate, 192);
}

#[test]
fn a_double_click_does_not_stop_what_it_started() {
    let mut window = Window::new(34);
    window.sent();
    window.click("RECORD");
    window.click("STOP");
    window.click("STOP");
    let sent = window.sent();
    assert!(matches!(sent[..], [Command::Start { .. }]), "{sent:?}");
    window.take_begins(Origin::User);
    window.pass(1.0);
    window.click("STOP");
    assert_eq!(window.stops(), [Origin::User]);
    assert!(window.disabled("STOP"), "the files are being finished");
    window.take_ends(true, "stopped by you");
    assert!(window.harness.query_by_label("READY").is_some());
    assert!(window.has("Last take: 01:02:03, stopped by you"));
}

#[test]
fn ticks_names_and_settings_are_locked_while_recording() {
    let mut window = Window::new(34);
    window.take_begins(Origin::User);
    assert!(window.has("RECORDING"));
    assert!(window.has("01:02:03"));
    for label in ["Tick all", "Untick all", "01", "34", "Refresh", "Driver settings", "Choose folder", "MP3", "WAV"] {
        assert!(window.disabled(label), "{label}");
    }
    assert!(window.disabled("Follow OBS recording"));
    // The text field comes first, its text run has the same value.
    let name = window.harness.get_all_by_value("CH 01").next().expect("the name of channel 1");
    assert!(name.accesskit_node().is_disabled());
    assert!(!window.disabled("Open folder"));

    window.click("Untick all");
    assert_eq!(window.harness.get_by_label("01").accesskit_node().toggled(), Some(Toggled::True));

    window.harness.state_mut().folder_chosen(PathBuf::from("elsewhere"));
    assert_eq!(window.harness.state().settings().folder, None);
}

#[test]
fn the_folder_is_picked_by_the_program_around_the_window() {
    let mut window = Window::new(34);
    window.click("Choose folder");
    let actions = window.harness.state_mut().take_actions();
    assert_eq!(actions, [Action::ChooseFolder(Some(PathBuf::from("recordings")))]);
    window.harness.state_mut().folder_chosen(PathBuf::from("elsewhere"));
    window.pass(1.0);
    window.click("Open folder");
    assert_eq!(window.harness.state_mut().take_actions(), [Action::OpenFolder(PathBuf::from("elsewhere"))]);
}

#[test]
fn closing_while_recording_asks_first() {
    let mut window = Window::new(34);
    window.take_begins(Origin::User);
    window.sent();

    assert!(window.close().contains(&ViewportCommand::CancelClose));
    window.run();
    window.click("Keep recording");
    assert!(window.stops().is_empty());
    assert!(!window.has("Stop the recording and close"));

    assert!(window.close().contains(&ViewportCommand::CancelClose));
    window.run();
    window.click("Stop and close");
    assert_eq!(window.stops(), [Origin::User]);
    assert!(window.has("Finishing the files..."));
    assert!(window.close().contains(&ViewportCommand::CancelClose), "not before the files are finished");

    window.world.borrow_mut().status.take = None;
    assert!(window.commands().contains(&ViewportCommand::Close));
}

#[test]
fn closing_without_a_recording_just_closes() {
    let mut window = Window::new(34);
    assert!(!window.close().contains(&ViewportCommand::CancelClose));
}

#[test]
fn a_take_that_never_appears_is_reported() {
    let mut window = Window::new(34);
    window.click("RECORD");
    assert!(window.has("STARTING..."));
    window.pass(11.0);
    assert!(window.has("NOT RECORDING YET: the recorder does not answer."));
    window.sent();
    window.click("STOP");
    assert_eq!(window.stops(), [Origin::User], "it can be taken back");
    window.pass(1.0);
    window.click("RECORD");
    window.pass(11.0);
    window.take_begins(Origin::User);
    assert!(!window.has("NOT RECORDING YET"), "it only took long");
}

#[test]
fn a_refused_start_is_shown_at_once_and_every_time() {
    let mut window = Window::new(34);
    for _ in 0..2 {
        window.click("RECORD");
        {
            let status = &mut window.world.borrow_mut().status;
            status.refused += 1;
            status.warning = Some(format!("{START_FAILED}: less than 1 GB is free on the disk"));
        }
        window.run();
        assert!(window.has("THE RECORDING DID NOT START: less than 1 GB is free"));
        assert!(!window.has(START_FAILED), "said once is enough");
        window.click("Close this");
        window.pass(1.0);
    }
}

#[test]
fn a_pc_on_battery_is_pointed_out() {
    let mut window = Window::new(34);
    assert!(!window.has("runs on its battery"));
    window.world.borrow_mut().on_battery = true;
    window.pass(6.0);
    assert!(window.has("runs on its battery"));
}

#[test]
fn an_unexpected_end_stays_until_it_is_acknowledged() {
    let mut window = Window::new(34);
    window.take_begins(Origin::User);
    window.take_ends(false, "the disk is full");
    window.pass(60.0);
    assert!(window.has("A RECORDING ENDED UNEXPECTEDLY after 01:02:03: the disk is full."));
    window.click("OK, I have seen it");
    assert!(!window.has("ENDED UNEXPECTEDLY"));

    window.take_begins(Origin::User);
    window.take_ends(true, "stopped by you");
    assert!(!window.has("ENDED UNEXPECTEDLY"));
}

#[test]
fn stop_works_while_the_mixer_is_away() {
    let mut window = Window::new(34);
    window.take_begins(Origin::User);
    window.sent();
    window.mixer_away(Origin::User, "the mixer did not answer");
    assert!(window.has("WAITING FOR THE MIXER"));
    window.pass(1.0);
    window.click("STOP");
    assert_eq!(window.stops(), [Origin::User]);
    window.world.borrow_mut().status.waiting = None;
    window.run();
    assert!(window.has("NOT READY"));
}

#[test]
fn a_reconnect_is_not_shown_as_ready_before_the_new_take() {
    let mut window = Window::new(34);
    window.take_begins(Origin::User);
    window.mixer_away(Origin::User, "the driver asked for a restart");
    assert!(window.has("WAITING FOR THE MIXER"));
    window.world.borrow_mut().status.device = running(34);
    window.pass(30.0);
    assert!(window.has("NOT RECORDING, TRYING AGAIN"));
    assert!(window.disabled("Tick all"));

    window.world.borrow_mut().status.waiting = None;
    window.take_begins(Origin::User);
    assert!(window.has("RECORDING"));
    assert!(window.has("ENDED UNEXPECTEDLY"));
}

#[test]
fn a_start_at_the_moment_the_mixer_goes_away_is_shown_as_waiting() {
    let mut window = Window::new(34);
    window.click("RECORD");
    window.world.borrow_mut().status.waiting = Some(Origin::User);
    window.run();
    assert!(window.has("NOT RECORDING, TRYING AGAIN"));
    window.pass(30.0);
    assert!(!window.has("DID NOT START"));
}

#[test]
fn obs_starts_and_stops_a_take() {
    let mut window = Window::with(world(34), with_obs());
    window.sent();
    window.obs(ObsEvent::Connected { recording: false });
    assert!(window.sent().is_empty());
    window.obs(ObsEvent::RecordingStarted);
    assert_eq!(window.starts(), [Origin::Obs]);
    window.take_begins(Origin::Obs);
    assert!(window.has("Started by OBS."));
    window.obs(ObsEvent::RecordingStopped);
    assert_eq!(window.stops(), [Origin::Obs]);
}

#[test]
fn obs_is_followed_while_the_window_is_not_drawn() {
    let mut window = Window::with(world(34), with_obs());
    window.sent();
    window.world.borrow_mut().obs_events.push(ObsEvent::RecordingStarted);
    window.harness.state_mut().logic(&egui::Context::default());
    assert_eq!(window.starts(), [Origin::Obs]);
}

#[test]
fn what_the_user_stopped_is_not_started_again_by_obs() {
    let mut window = Window::with(world(34), with_obs());
    window.obs(ObsEvent::RecordingStarted);
    window.take_begins(Origin::Obs);
    window.sent();
    window.pass(1.0);
    window.click("STOP");
    assert_eq!(window.stops(), [Origin::User]);
    window.take_ends(true, "stopped by you");
    window.obs(ObsEvent::Disconnected);
    window.obs(ObsEvent::Connected { recording: true });
    window.pass(10.0);
    assert!(window.starts().is_empty());
}

#[test]
fn obs_recording_before_the_driver_is_open_starts_a_take_later() {
    let world = world(34);
    world.borrow_mut().status.device = DeviceState::Opening { driver: YAMAHA.to_owned() };
    let mut window = Window::with(world, with_obs());
    window.sent();
    window.obs(ObsEvent::Connected { recording: true });
    assert!(window.sent().is_empty());
    assert!(window.has("OBS is recording, but this program is NOT."));

    window.world.borrow_mut().status.device = running(34);
    window.run();
    assert_eq!(window.starts(), [Origin::Obs]);
}

#[test]
fn the_obs_link_starts_when_ticked_and_again_when_typing_has_ended() {
    let mut window = Window::new(34);
    assert!(window.world.borrow().obs_starts.is_empty(), "off by default");
    window.click("Follow OBS recording");
    assert_eq!(window.world.borrow().obs_starts, ["127.0.0.1"]);
    assert!(window.has("Connecting to OBS..."));

    window.harness.get_by_label("Host").focus();
    window.run();
    window.harness.get_by_label("Host").type_text("9");
    window.run();
    assert_eq!(window.world.borrow().obs_starts.len(), 1);
    window.pass(1.5);
    let host = window.harness.state().settings().obs.host.clone();
    assert_ne!(host, "127.0.0.1");
    assert_eq!(window.world.borrow().obs_starts, ["127.0.0.1", host.as_str()]);
}

#[test]
fn channels_without_any_signal_are_named_after_a_while() {
    let mut window = Window::new(34);
    window.world.borrow_mut().status.take = Some(take_status(Origin::User));
    for input in (0..34).filter(|i| ![2, 6].contains(i)) {
        window.world.borrow().meters.raise(input, 0.01);
    }
    window.run();
    assert!(!window.has("Silent since the start"));
    for input in (0..34).filter(|i| ![2, 6].contains(i)) {
        window.world.borrow().meters.raise(input, 0.01);
    }
    window.pass(11.0);
    assert!(window.has("Silent since the start: channel 3, 7."));
    assert_eq!(window.harness.query_all_by_label("SILENT").count(), 2);
    window.click("Hide");
    assert!(!window.has("Silent since the start"));
}

#[test]
fn channels_that_lose_their_signal_in_the_middle_are_named() {
    let mut window = Window::new(34);
    window.world.borrow_mut().status.take = Some(take_status(Origin::User));
    let signal = |window: &Window, inputs: std::ops::Range<usize>| {
        inputs.for_each(|input| window.world.borrow().meters.raise(input, 0.01));
    };
    signal(&window, 0..34);
    window.run();
    signal(&window, 0..30);
    window.pass(31.0);
    // 33 and 34 are not ticked.
    assert!(window.has("No signal any more: channel 31, 32."));
    signal(&window, 0..32);
    window.pass(1.0);
    assert!(!window.has("No signal any more"));

    window.pass(9.0);
    assert!(window.has("NO SIGNAL ANY MORE on any channel."));
    signal(&window, 0..1);
    window.pass(1.0);
    assert!(!window.has("NO SIGNAL ANY MORE"));
}

#[test]
fn the_test_signal_is_marked_and_never_remembered() {
    let world = world(34);
    set_drivers(&world, &[YAMAHA, DANTE, TEST_SIGNAL]);
    let settings = Settings { driver: Some(TEST_SIGNAL.to_owned()), ..Settings::default() };
    let mut window = Window::with(world, settings);
    assert_eq!(window.sent(), [Command::Open { driver: YAMAHA.to_owned() }], "an old settings file is not followed");
    window.click("Driver of the mixer");
    window.click(TEST_SIGNAL);
    assert_eq!(window.sent(), [Command::Open { driver: TEST_SIGNAL.to_owned() }]);
    window.pass(1.0);
    assert!(window.world.borrow().saved.is_empty(), "nothing to remember");

    assert!(!window.has("TEST SIGNAL: the mixer is NOT recorded"));
    if let DeviceState::Running(info) = &mut window.world.borrow_mut().status.device {
        info.driver = TEST_SIGNAL.to_owned();
    }
    window.run();
    assert!(window.has("TEST SIGNAL: the mixer is NOT recorded"));
}

#[test]
fn a_hidden_warning_comes_back_in_the_next_take_and_after_more_losses() {
    let warn = |window: &mut Window, lost_frames: u64| {
        let status = &mut window.world.borrow_mut().status;
        status.warning = Some("Audio is being lost".to_owned());
        if let Some(take) = &mut status.take {
            take.lost_frames = lost_frames;
        }
    };
    // Without a signal there would be a second warning.
    let signal = |window: &Window| (0..34).for_each(|input| window.world.borrow().meters.raise(input, 0.01));
    let mut window = Window::new(34);
    window.take_begins(Origin::User);
    warn(&mut window, 100);
    window.run();
    window.click("Hide");
    warn(&mut window, 200);
    signal(&window);
    window.pass(2.0);
    assert!(!window.has("Audio is being lost"), "hidden for a minute");
    signal(&window);
    window.pass(60.0);
    assert!(window.has("Audio is being lost"));
    window.click("Hide");
    window.take_ends(true, "stopped");
    let mut next = take_status(Origin::User);
    next.folder = PathBuf::from("recordings/next");
    window.world.borrow_mut().status.take = Some(next);
    window.run();
    assert!(window.has("Audio is being lost"));
}

#[test]
fn an_obs_start_waits_until_the_ticks_are_chosen() {
    let mut window = Window::with(world(34), with_obs());
    window.click("Untick all");
    window.sent();
    window.obs(ObsEvent::RecordingStarted);
    assert!(window.has("OBS is recording, but this program is NOT. No channel is ticked."));
    for label in ["01", "02"] {
        window.click(label);
        window.pass(3.0);
    }
    assert!(window.starts().is_empty(), "still choosing");
    window.pass(3.0);
    let sent = window.sent();
    let [Command::Start { config, origin: Origin::Obs }] = &sent[..] else { panic!("{sent:?}") };
    assert_eq!(config.tracks.len(), 2);
}

#[test]
fn a_dead_or_silent_recorder_is_never_shown_as_ready_or_recording() {
    let mut window = Window::new(34);
    window.take_begins(Origin::User);
    window.world.borrow_mut().status.health = Health::Silent;
    window.run();
    assert!(window.has("THE RECORDER DOES NOT ANSWER"));
    window.world.borrow_mut().status.take = None;
    window.run();
    assert!(window.disabled("RECORD"));

    window.world.borrow_mut().status.health = Health::Dead;
    window.run();
    assert!(window.disabled("RECORD"));
    assert!(window.has("THE RECORDER STOPPED because of an error"));
}

/// Changes the disk and lets the window ask for it on its thread.
fn set_disk(window: &mut Window, disk: Disk) {
    *window.world.borrow().disk.lock().unwrap() = disk;
    for _ in 0..3 {
        window.pass(6.0);
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_full_or_missing_disk_is_never_ready_and_obs_starts_when_it_is_solved() {
    let mut window = Window::with(world(34), with_obs());
    let fine = Disk { free: Some(100 << 30), ..Disk::default() };
    let full = Disk { free: Some(800_000_000), ..Disk::default() };
    let missing = Disk { unusable: true, ..Disk::default() };
    for (disk, why) in [(full, "The disk is full"), (missing, "Is its disk plugged in?")] {
        set_disk(&mut window, disk);
        assert!(window.disabled("RECORD") && window.has("NOT READY") && window.has(why), "{disk:?}");
        window.sent();
        window.obs(ObsEvent::RecordingStarted);
        assert!(window.starts().is_empty() && window.has("OBS is recording, but this program is NOT"));
        set_disk(&mut window, fine);
        assert_eq!(window.starts(), [Origin::Obs]);
        window.take_begins(Origin::Obs);
        window.take_ends(true, "stopped");
        window.obs(ObsEvent::RecordingStopped);
    }
    // Not known is no reason to refuse.
    set_disk(&mut window, Disk::default());
    assert!(!window.disabled("RECORD"));
}

#[test]
fn a_disk_that_cannot_hold_long_wav_files_is_pointed_out() {
    let settings = Settings { format: Format::Wav, ..Settings::default() };
    let mut window = Window::with(world(34), settings);
    assert!(!window.has("FAT32"));
    set_disk(&mut window, Disk { free: Some(100 << 30), small_files: true, ..Disk::default() });
    assert!(window.has("FAT32") && !window.disabled("RECORD"));
}

#[test]
fn a_stuck_disk_is_not_called_recording_and_the_mixer_is_not_blamed() {
    let mut window = Window::new(34);
    window.take_begins(Origin::User);
    (0..34).for_each(|input| window.world.borrow().meters.raise(input, 0.1));
    window.run();
    for (writing, words) in [(Writing::Stalled, "THE DISK DOES NOT ANSWER"), (Writing::Losing, "AUDIO IS BEING LOST")] {
        window.world.borrow_mut().status.writing = writing;
        window.pass(20.0);
        assert!(window.has(words) && window.harness.query_by_label("RECORDING").is_none(), "{writing:?}");
        assert!(!window.has("NO SIGNAL ANY MORE") && !window.has("Check the mixer"));
        assert!(!window.disabled("STOP"));
    }
    (0..34).for_each(|input| window.world.borrow().meters.raise(input, 0.1));
    window.world.borrow_mut().status.writing = Writing::Fine;
    window.run();
    assert!(window.harness.query_by_label("RECORDING").is_some());
}

#[test]
fn a_take_that_ended_by_itself_is_not_called_recording_while_its_files_are_finished() {
    let mut window = Window::new(34);
    window.take_begins(Origin::User);
    {
        let status = &mut window.world.borrow_mut().status;
        status.finishing = true;
        status.device = DeviceState::Lost { driver: YAMAHA.to_owned(), reason: "the cable is out".to_owned() };
    }
    window.run();
    assert!(window.harness.query_by_label("RECORDING").is_none());
    assert!(window.has("NOT RECORDING") && window.has("the cable is out. Finishing the files."));
}

#[test]
fn obs_ends_a_take_that_waits_for_the_mixer_while_its_files_are_finished() {
    let mut window = Window::with(world(34), with_obs());
    window.obs(ObsEvent::RecordingStarted);
    window.take_begins(Origin::Obs);
    window.world.borrow_mut().status.finishing = true;
    window.run();
    window.sent();
    window.obs(ObsEvent::RecordingStopped);
    assert_eq!(window.stops(), [Origin::Obs]);
    // A new recording of OBS is started when the files are finished.
    window.obs(ObsEvent::RecordingStarted);
    window.world.borrow_mut().status.finishing = false;
    window.take_ends(false, "the cable is out");
    assert_eq!(window.starts(), [Origin::Obs]);
}

#[test]
fn a_start_from_obs_is_not_lost_while_the_take_of_the_user_is_finished() {
    let mut window = Window::with(world(34), with_obs());
    window.take_begins(Origin::User);
    window.world.borrow_mut().status.finishing = true;
    window.run();
    window.sent();
    window.obs(ObsEvent::RecordingStarted);
    window.obs(ObsEvent::RecordingStopped);
    assert!(window.sent().is_empty(), "the user started it");
    window.obs(ObsEvent::RecordingStarted);
    window.world.borrow_mut().status.finishing = false;
    window.take_ends(false, "the disk is nearly full");
    assert_eq!(window.starts(), [Origin::Obs]);
}

#[test]
fn a_recorder_that_hangs_does_not_keep_the_program_open() {
    let mut window = Window::new(34);
    window.take_begins(Origin::User);
    window.world.borrow_mut().status.health = Health::Silent;
    window.run();
    window.close();
    window.run();
    window.click("Stop and close");
    assert!(window.has("The recorder does not answer"));
    assert!(!window.commands().contains(&ViewportCommand::Close));
    window.world.borrow_mut().now += Duration::from_secs(61);
    assert!(window.commands().contains(&ViewportCommand::Close));
}

#[test]
fn stopping_goes_on_for_as_long_as_the_files_take() {
    let mut window = Window::new(34);
    window.take_begins(Origin::User);
    window.pass(1.0);
    window.click("STOP");
    window.pass(60.0);
    assert!(window.has("STOPPING..."));
    assert!(window.has("the disk is slow"));
    window.take_ends(true, "stopped");
    assert!(window.has("The files are finished."));
}

#[test]
fn a_folder_that_goes_to_the_internet_is_pointed_out() {
    let settings = Settings { folder: Some(PathBuf::from("/home/onedrive/Music")), ..Settings::default() };
    assert!(Window::with(world(34), settings).has("is copied to the internet"));
    assert!(!Window::new(34).has("is copied to the internet"));
}

#[test]
fn a_clip_stays_until_it_is_clicked() {
    let mut window = Window::new(34);
    window.world.borrow().meters.raise(4, 1.0);
    window.run();
    window.pass(30.0);
    window.click("CLIP");
    assert!(window.harness.query_by_label("CLIP").is_none());
}

#[test]
fn all_34_strips_of_a_tf5_fit_without_scrolling() {
    let mut window = Window::new(34);
    window.take_begins(Origin::User);
    for number in ["01", "17", "18", "34"] {
        let rect = window.harness.get_by_label(number).rect();
        assert!(rect.bottom() < 690.0 && rect.right() < 930.0, "{number}: {rect:?}");
    }
}

#[test]
fn up_to_128_inputs_get_a_strip() {
    for (width, height) in [(1280.0, 720.0), (1000.0, 600.0)] {
        let world = world(128);
        let app = app(&world, Settings::default(), Some(PathBuf::from("recordings")));
        let mut window = Window::build(world, app, width, height);
        assert!(window.has("32 of 128 channels will be recorded"));
        assert!(window.harness.query_by_label("128").is_some());
        window.click("Tick all");
        assert!(window.has("128 of 128 channels will be recorded"));
        assert_eq!(window.harness.state().settings().channels[127].name, "CH 128");
    }
}
