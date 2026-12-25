//! Puts `multicoder::ui` into a window and does what only a real program can.

use std::cell::Cell;
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use eframe::egui;
use multicoder::alert::{Alerts, Parts};
use multicoder::engine::{Engine, Health, Status, Writing};
use multicoder::platform;
use multicoder::settings::Settings;
use multicoder::ui::{Action, App, Env};

use crate::system;

const TITLE: &str = "TF5 Multicoder";

/// Not in the window, so that the recording can be ended from outside it.
static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);
/// Held while the files are being finished.
static ENDING: Mutex<()> = Mutex::new(());
/// Not in the window either: they matter most when it has failed.
static ALERTS: LazyLock<Alerts> = LazyLock::new(Alerts::default);
/// How the recording ended, for the alerts: the engine is gone then.
static LAST: Mutex<Option<Status>> = Mutex::new(None);
/// Set to close the window as if its close button was pressed.
pub static CLOSE: AtomicBool = AtomicBool::new(false);

struct Window {
    app: App,
    /// The answer, and whether it is for the safety copy.
    folder_picker: Option<(Receiver<Option<PathBuf>>, bool)>,
    /// Tells that a folder could not be opened.
    not_opened: (Sender<io::Error>, Receiver<io::Error>),
    watching_session: bool,
}

impl eframe::App for Window {
    // Runs also while the window is minimised.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.watching_session {
            self.watching_session = system::watch_session_end(TITLE, recording, finish);
        }
        if CLOSE.swap(false, Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if let Ok(error) = self.not_opened.1.try_recv() {
            self.app.report(format!("The folder could not be opened: {error}"));
        }
        if let Some((picker, copy)) = &self.folder_picker {
            let copy = *copy;
            match picker.try_recv() {
                Ok(folder) => {
                    self.folder_picker = None;
                    match folder {
                        Some(folder) if copy => self.app.copy_folder_chosen(folder),
                        Some(folder) => self.app.folder_chosen(folder),
                        None => {}
                    }
                }
                Err(TryRecvError::Disconnected) => self.folder_picker = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        self.app.logic(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.app.ui(ui);
        for action in self.app.take_actions() {
            match action {
                Action::ChooseFolder(start) => self.choose_folder(ui.ctx(), frame, start, false),
                Action::ChooseCopyFolder(start) => self.choose_folder(ui.ctx(), frame, start, true),
                Action::OpenFolder(folder) => {
                    let failed = self.not_opened.0.clone();
                    // On its own thread: a disk that does not answer must not hold up the window.
                    let thread = std::thread::Builder::new().name("open folder".to_owned()).spawn(move || {
                        let opened = std::fs::create_dir_all(&folder).and_then(|()| system::open_folder(&folder));
                        if let Err(error) = opened {
                            // Fails only when the program is closing.
                            let _ = failed.send(error);
                        }
                    });
                    if let Err(error) = thread {
                        self.app.report(format!("The folder could not be opened: {error}"));
                    }
                }
            }
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.app.flush();
    }
}

impl Window {
    /// The dialog has its own thread, so that the meters and the OBS link go on while it is open.
    fn choose_folder(&mut self, ctx: &egui::Context, frame: &eframe::Frame, start: Option<PathBuf>, copy: bool) {
        if self.folder_picker.is_some() {
            return;
        }
        let title = if copy { "Folder for the safety copy" } else { "Folder for the recordings" };
        let dialog = rfd::FileDialog::new().set_title(title).set_parent(frame);
        let (send, receive) = channel();
        let ctx = ctx.clone();
        let thread = std::thread::Builder::new().name("folder picker".to_owned()).spawn(move || {
            // Asked here, because its disk may not answer.
            let dialog = match start.filter(|folder| folder.is_dir()) {
                Some(start) => dialog.set_directory(start),
                None => dialog,
            };
            // Fails only when the program is closing.
            let _ = send.send(dialog.pick_folder());
            ctx.request_repaint();
        });
        match thread {
            Ok(_) => self.folder_picker = Some((receive, copy)),
            Err(error) => self.app.report(format!("The folder dialog could not be opened: {error}")),
        }
    }
}

/// Ends the recording and returns when the files are finished, also when another thread is at it. It may be called at any
/// time, from any thread and more than once.
fn finish() {
    finish_and_tell(|_| {});
}

/// As `finish`; `tell` gets the last state, unless another thread has ended the recording.
fn finish_and_tell(tell: impl FnOnce(&Status)) {
    let ending = ENDING.lock().unwrap_or_else(PoisonError::into_inner);
    let engine = ENGINE.lock().unwrap_or_else(PoisonError::into_inner).take();
    let Some(engine) = engine else { return };
    let (closed, last) = engine.shutdown_within(Duration::from_secs(10));
    if closed {
        // A disk that hangs may keep this process long after its end, but not the next start of the program.
        platform::release_driver();
    }
    // Nobody else has to wait until the user has read it.
    drop(ending);
    tell(&last);
    if !closed {
        // A driver that hangs would keep an invisible process, and with it the next start of the program.
        platform::end_process(0);
    }
}

/// A take runs, or waits for the mixer or the disk.
fn recording() -> bool {
    engine_status().is_some_and(|status| status.take.is_some() || status.waiting.is_some())
}

/// What to say about the recording when there is no window for it. `None` when it is over.
fn without_window(status: &Status) -> Option<&'static str> {
    if status.take.is_none() {
        status.waiting.map(|_| {
            "NOTHING IS RECORDED at the moment. The recording goes on by itself when the mixer and the disk are ready."
        })
    } else if status.finishing {
        Some("The recording has ended. Its files are being finished.")
    } else if status.health == Health::Silent || status.writing != Writing::Fine {
        Some("The recorder or the disk DOES NOT ANSWER. Audio may be lost. Start another recorder if you can.")
    } else {
        Some("The RECORDING GOES ON.")
    }
}

fn engine_status() -> Option<Status> {
    ENGINE.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(Engine::status)
}

/// For the alerts.
fn last_status() -> Option<Status> {
    engine_status().or_else(|| LAST.lock().unwrap_or_else(PoisonError::into_inner).clone())
}

/// Stands in for a window that is gone for good. The recording goes on until it ends by itself, a signal ends it, or the
/// user says so in a dialog. A dialog that fails, or that is closed in another way, ends nothing: it is shown again.
fn outlive_window() {
    let message = |text: &str| {
        system::message(TITLE, text);
        // It ended by itself, and where no message can be shown the program would end before the alerts are out.
        if LAST.lock().unwrap_or_else(PoisonError::into_inner).is_some() {
            ALERTS.deliver(Duration::from_secs(20));
        }
    };
    outlive(|text, current| system::ask(TITLE, text, current), message);
}

fn outlive(ask: impl Fn(&str, &(dyn Fn() -> bool + Sync)) -> bool, message: impl Fn(&str)) {
    /// Between two dialogs.
    const PAUSE: Duration = Duration::from_secs(5);
    let state = || engine_status().as_ref().and_then(without_window);
    let mut going = state();
    if going.is_none() {
        return finish();
    }
    let mut said = None;
    while let Some(now) = going {
        let text = format!(
            "The window failed. {now}\n\nPress OK only when you want to stop the recording.\nThe program then finishes \
             the files and closes.\nAfter Cancel this message comes back."
        );
        if said != going {
            // For somebody who looks for it where no dialog can be shown.
            let _ = writeln!(io::stderr(), "{TITLE}: The window failed. {now}");
            said = going;
        }
        let unchanged = || state() == going;
        if ask(&text, &unchanged) && state().is_some() {
            return finish_and_tell(|last| {
                if let Some(words) = unfinished(last) {
                    message(&words);
                }
            });
        }
        let since = Instant::now();
        while unchanged() && since.elapsed() < PAUSE {
            std::thread::sleep(Duration::from_millis(100));
        }
        going = state();
    }
    // Without an engine a signal has ended the recording, and the program ends at once.
    let last = engine_status();
    LAST.lock().unwrap_or_else(PoisonError::into_inner).clone_from(&last);
    // Said also when the driver hangs, which ends the process.
    finish_and_tell(|_| {
        if let Some(last) = last {
            message(&why_over(&last));
        }
    });
}

/// What the user must know after a stop without a window: they were told that the files will be finished.
fn unfinished(status: &Status) -> Option<String> {
    if let Some(take) = &status.take {
        return Some(format!(
            "The recorder does not answer. The files in {} may be unfinished.",
            take.folder.display()
        ));
    }
    let folders: Vec<String> = status.unfinished.iter().map(|folder| folder.display().to_string()).collect();
    (!folders.is_empty()).then(|| {
        format!(
            "One disk does not answer. The recording is finished on the other disk.\n\nThese files may be unfinished:\n{}",
            folders.join("\n")
        )
    })
}

fn why_over(status: &Status) -> String {
    let last = status.last_take.as_ref();
    let reason = match last {
        // The last take may have ended long before, with another reason: a take that waits for the mixer is none yet.
        _ if status.health == Health::Dead => "internal error in the recorder",
        Some(last) => &last.reason,
        None => "it did not start",
    };
    let failed = last.is_some_and(|last| !last.status.failed.is_empty());
    let failed = if failed { " Some files have errors: see take.txt." } else { "" };
    let files = match last.and_then(|last| last.unfinished.first()) {
        Some(folder) => format!("The files in {} may be unfinished, the others are finished.", folder.display()),
        None => "The files are finished.".to_owned(),
    };
    format!("THE RECORDING HAS ENDED: {reason}.{failed}\n\n{files} To record again, press OK and start the program.")
}

/// In the Music folder, unless that is copied to the internet.
fn default_folder(cloud: &[PathBuf]) -> Option<PathBuf> {
    let lower = |path: &PathBuf| PathBuf::from(path.to_string_lossy().to_lowercase());
    let on_this_pc =
        system::music_folder().filter(|music| !cloud.iter().any(|cloud| lower(music).starts_with(lower(cloud))));
    Some(on_this_pc.or_else(system::home)?.join("TF5 recordings"))
}

/// Shows the window until it is closed. `opened` is set when it was there.
fn show(opened: &Rc<Cell<bool>>) -> eframe::Result {
    let (settings, warning) = Settings::load();
    // On macOS the icon of the app bundle is the better one.
    #[cfg(target_os = "macos")]
    let icon = egui::IconData::default();
    #[cfg(not(target_os = "macos"))]
    let icon = egui::IconData { rgba: include_bytes!("../../../assets/icon-64.rgba").to_vec(), width: 64, height: 64 };
    let viewport = egui::ViewportBuilder::default()
        .with_title(TITLE)
        // The name of the .desktop file, by which Linux finds the icon.
        .with_app_id("ntj-tf5-multicoder")
        .with_inner_size([1280.0, 720.0])
        .with_min_inner_size([1000.0, 600.0])
        .with_maximized(true)
        .with_icon(icon)
        .with_drag_and_drop(false);
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    let opened = opened.clone();
    eframe::run_native(
        TITLE,
        options,
        Box::new(move |_| {
            opened.set(true);
            let cloud = system::cloud_folders();
            let env = Env::system(default_folder(&cloud), cloud, ALERTS.clone());
            let app = App::new(Box::new(&ENGINE), settings, warning, env);
            Ok(Box::new(Window { app, folder_picker: None, not_opened: channel(), watching_session: false }))
        }),
    )
}

pub fn run() {
    if !platform::claim_driver() {
        if !system::show_other_window(TITLE) {
            system::message(TITLE, "The recorder is open already.");
        }
        return;
    }
    platform::raise_priority();

    // Before the threads of the engine start.
    system::finish_before_the_end(finish, outlive_window);
    *ENGINE.lock().unwrap_or_else(PoisonError::into_inner) = Some(Engine::spawn());
    ALERTS.start(last_status, Parts::default());
    let opened = Rc::new(Cell::new(false));
    let mut result = catch_unwind(AssertUnwindSafe(|| show(&opened)));
    // The recording does not need the window. One that failed, for example because the graphics driver was restarted, is
    // opened again beside it. After a panic that is not possible.
    for _ in 0..3 {
        if !(matches!(result, Ok(Err(_))) && opened.get() && recording()) {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
        result = catch_unwind(AssertUnwindSafe(|| show(&opened)));
    }
    let failed = !matches!(result, Ok(Ok(())));
    if failed && recording() {
        return outlive_window();
    }
    // However the window ended, the files are finished before the program is.
    finish();
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) if !opened.get() => system::message(
            TITLE,
            &format!(
                "The window could not be opened.\n\n{error}\n\n\
                 You can record without it: {}",
                system::CLI
            ),
        ),
        Ok(Err(error)) => {
            system::message(TITLE, &format!("The window was closed by an error. Start the program again.\n\n{error}"))
        }
        Err(_) => system::message(
            TITLE,
            "The program stopped because of an error inside it. Please check the files of the last recording.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use multicoder::engine::{Command, DeviceState, Origin, TakeConfig, TakeStatus, TakeSummary, Track};
    use multicoder::sink::Format;
    use multicoder::source::TEST_SIGNAL;

    use super::*;

    fn take() -> TakeStatus {
        TakeStatus {
            folder: PathBuf::new(),
            origin: Origin::User,
            elapsed: Duration::ZERO,
            tracks: 1,
            failed: Vec::new(),
            nowhere: 0,
            lost_frames: 0,
            gaps: 0,
            disks: Vec::new(),
        }
    }

    #[test]
    fn without_a_window_only_a_running_take_is_called_a_recording() {
        let says = |status: Status| without_window(&status).unwrap_or_default().contains("RECORDING GOES ON");
        let taking = Status { take: Some(take()), ..Status::default() };
        assert!(says(taking.clone()));
        for status in [
            Status { finishing: true, ..taking.clone() },
            Status { health: Health::Silent, ..taking.clone() },
            Status { writing: Writing::Losing, ..taking },
            Status { waiting: Some(Origin::Obs), ..Status::default() },
        ] {
            assert!(without_window(&status).is_some() && !says(status));
        }
        assert_eq!(without_window(&Status::default()), None);
    }

    #[test]
    fn a_recorder_that_died_while_a_take_was_waited_for_is_told() {
        let dead = Status { health: Health::Dead, ..Status::default() };
        assert_eq!(without_window(&dead), None);
        assert!(why_over(&dead).starts_with("THE RECORDING HAS ENDED: internal error"));
        let last = TakeSummary {
            status: take(),
            reason: "the device was removed".into(),
            expected: false,
            end_missing: false,
            unfinished: Vec::new(),
        };
        assert!(why_over(&Status { last_take: Some(last.clone()), ..dead }).contains(": internal error"));
        assert!(why_over(&Status { last_take: Some(last), ..Status::default() }).contains(": the device was removed."));
    }

    #[test]
    fn files_that_may_be_unfinished_are_named_after_a_stop_without_a_window() {
        assert_eq!(unfinished(&Status::default()), None);
        let status = Status { unfinished: vec![PathBuf::from("copy/one")], ..Status::default() };
        assert!(unfinished(&status).unwrap().ends_with("copy/one"));
        // The recorder hangs with its take.
        let status = Status { take: Some(take()), ..Status::default() };
        assert!(unfinished(&status).unwrap().contains("may be unfinished"));
    }

    fn send(command: Command) {
        ENGINE.lock().unwrap().as_ref().unwrap().send(command);
    }

    fn wait_for(what: &str, done: impl Fn(&Status) -> bool) {
        let since = Instant::now();
        while !engine_status().is_some_and(|status| done(&status)) {
            assert!(since.elapsed() < Duration::from_secs(20), "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn record(folder: &std::path::Path) {
        *ENGINE.lock().unwrap() = Some(Engine::spawn());
        send(Command::Open { driver: TEST_SIGNAL.to_owned() });
        wait_for("the test signal", |status| matches!(status.device, DeviceState::Running(_)));
        let tracks = vec![Track { input: 0, name: String::new() }];
        let config = TakeConfig { folder: folder.to_owned(), copy: None, tracks, format: Format::Wav, bitrate: 192 };
        send(Command::Start { config, origin: Origin::User });
        wait_for("a take", |status| status.take.is_some());
    }

    #[test]
    fn a_take_without_a_window_ends_by_itself_or_when_the_user_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let said = Mutex::new(Vec::new());
        let message = |text: &str| said.lock().unwrap().push(text.to_owned());

        // Something else ends the take while the dialog is up. The first dialogs fail at once.
        record(dir.path());
        let asked = Cell::new(0);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_secs(7));
                assert!(recording(), "a dialog that failed ended it");
                send(Command::Stop { origin: Origin::User });
            });
            let ask = |text: &str, current: &(dyn Fn() -> bool + Sync)| {
                asked.set(asked.get() + 1);
                assert!(!text.contains("GOES ON") || recording());
                let since = Instant::now();
                while asked.get() > 1 && current() {
                    assert!(since.elapsed() < Duration::from_secs(20), "the dialog stays although the take is over");
                    std::thread::sleep(Duration::from_millis(10));
                }
                false
            };
            outlive(ask, message);
        });
        assert!(asked.get() > 1 && ENGINE.lock().unwrap().is_none());
        assert!(said.lock().unwrap()[0].starts_with("THE RECORDING HAS ENDED: "));

        record(dir.path());
        outlive(|_, _| true, message);
        assert!(ENGINE.lock().unwrap().is_none());
        assert_eq!(said.lock().unwrap().len(), 1, "the user knows");
    }
}
