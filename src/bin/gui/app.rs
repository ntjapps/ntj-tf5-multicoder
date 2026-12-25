//! Puts `multicoder::ui` into a window and does what only Windows can.

use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use eframe::egui;
use multicoder::engine::Engine;
use multicoder::platform;
use multicoder::settings::Settings;
use multicoder::ui::{Action, App, Env};

use crate::win;

const TITLE: &str = "TF5 Multicoder";

/// Shared so that the recording can be ended from outside the window.
type SharedEngine = Rc<RefCell<Option<Engine>>>;

struct Window {
    app: App,
    engine: SharedEngine,
    folder_picker: Option<Receiver<Option<PathBuf>>>,
    watching_session: bool,
}

impl eframe::App for Window {
    // Runs also while the window is minimised.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.watching_session {
            let (busy, done) = (self.engine.clone(), self.engine.clone());
            self.watching_session =
                win::watch_session_end(TITLE, Rc::new(move || recording(&busy)), Rc::new(move || finish(&done)));
        }
        if let Some(picker) = &self.folder_picker {
            match picker.try_recv() {
                Ok(folder) => {
                    self.folder_picker = None;
                    if let Some(folder) = folder {
                        self.app.folder_chosen(folder);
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
                Action::ChooseFolder(start) => self.choose_folder(ui.ctx(), frame, start),
                Action::OpenFolder(folder) => {
                    let opened =
                        std::fs::create_dir_all(&folder).and_then(|()| Command::new("explorer").arg(&folder).spawn());
                    if let Err(error) = opened {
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
    fn choose_folder(&mut self, ctx: &egui::Context, frame: &eframe::Frame, start: Option<PathBuf>) {
        if self.folder_picker.is_some() {
            return;
        }
        let mut dialog = rfd::FileDialog::new().set_title("Folder for the recordings").set_parent(frame);
        if let Some(start) = start.filter(|folder| folder.is_dir()) {
            dialog = dialog.set_directory(start);
        }
        let (send, receive) = channel();
        let ctx = ctx.clone();
        let thread = std::thread::Builder::new().name("folder picker".to_owned()).spawn(move || {
            // Fails only when the program is closing.
            let _ = send.send(dialog.pick_folder());
            ctx.request_repaint();
        });
        match thread {
            Ok(_) => self.folder_picker = Some(receive),
            Err(error) => self.app.report(format!("The folder dialog could not be opened: {error}")),
        }
    }
}

/// Ends the recording and waits until the files are finished. Does nothing the second time.
fn finish(engine: &SharedEngine) {
    // `try_borrow_mut`: this also runs inside the window procedure.
    let engine = engine.try_borrow_mut().ok().and_then(|mut slot| slot.take());
    if let Some(engine) = engine
        && !engine.shutdown_within(Duration::from_secs(10))
    {
        // A driver that hangs would keep an invisible process, and with it the next start of the program.
        platform::end_process(0);
    }
}

/// A take runs, or waits for the mixer or the disk.
fn recording(engine: &SharedEngine) -> bool {
    engine.try_borrow().is_ok_and(|slot| {
        slot.as_ref().map(Engine::status).is_some_and(|status| status.take.is_some() || status.waiting.is_some())
    })
}

/// The folders of OneDrive, which copies everything in them to the internet.
fn cloud_folders() -> Vec<PathBuf> {
    ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
        .into_iter()
        .filter_map(std::env::var_os)
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn default_folder(cloud: &[PathBuf]) -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
    // The Music folder may have been moved to another disk, or into OneDrive.
    let music = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Shell Folders")
        .and_then(|key| key.get_string("My Music"))
        .ok()
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|home| home.join("Music")));
    let lower = |path: &PathBuf| PathBuf::from(path.to_string_lossy().to_lowercase());
    let on_this_pc = music.filter(|music| !cloud.iter().any(|cloud| lower(music).starts_with(lower(cloud))));
    Some(on_this_pc.or(home)?.join("TF5 recordings"))
}

/// Shows the window until it is closed. `opened` is set when it was there.
fn show(engine: &SharedEngine, opened: &Rc<Cell<bool>>) -> eframe::Result {
    let (settings, warning) = Settings::load();
    let icon = egui::IconData { rgba: include_bytes!("../../../assets/icon-64.rgba").to_vec(), width: 64, height: 64 };
    let viewport = egui::ViewportBuilder::default()
        .with_title(TITLE)
        .with_inner_size([1280.0, 720.0])
        .with_min_inner_size([1000.0, 600.0])
        .with_maximized(true)
        .with_icon(icon)
        .with_drag_and_drop(false);
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    let (engine, opened) = (engine.clone(), opened.clone());
    eframe::run_native(
        TITLE,
        options,
        Box::new(move |_| {
            opened.set(true);
            let cloud = cloud_folders();
            let env = Env::system(default_folder(&cloud), cloud);
            let app = App::new(Box::new(engine.clone()), settings, warning, env);
            Ok(Box::new(Window { app, engine, folder_picker: None, watching_session: false }))
        }),
    )
}

pub fn run() {
    if !platform::claim_driver() {
        if !win::show_other_window(TITLE) {
            win::message(TITLE, "The recorder is open already.");
        }
        return;
    }
    platform::raise_priority();

    let engine: SharedEngine = Rc::new(RefCell::new(Some(Engine::spawn())));
    let opened = Rc::new(Cell::new(false));
    let mut result = catch_unwind(AssertUnwindSafe(|| show(&engine, &opened)));
    // The recording does not need the window. One that failed, for example because the graphics driver was restarted, is
    // opened again beside it. After a panic that is not possible.
    for _ in 0..3 {
        if !(matches!(result, Ok(Err(_))) && opened.get() && recording(&engine)) {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
        result = catch_unwind(AssertUnwindSafe(|| show(&engine, &opened)));
    }
    let failed = !matches!(result, Ok(Ok(())));
    if failed && recording(&engine) {
        win::message(
            TITLE,
            "The window failed, but the RECORDING GOES ON.\n\nPress OK only when you want to stop it. \
             The program then finishes the files and closes.",
        );
        finish(&engine);
        return;
    }
    // However the window ended, the files are finished before the program is.
    finish(&engine);
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) if !opened.get() => win::message(
            TITLE,
            &format!(
                "The window could not be opened.\n\n{error}\n\n\
                 You can record without it: ntj-tf5-multicoder-cli.exe, next to this program."
            ),
        ),
        Ok(Err(error)) => {
            win::message(TITLE, &format!("The window was closed by an error. Start the program again.\n\n{error}"))
        }
        Err(_) => win::message(
            TITLE,
            "The program stopped because of an error inside it. Please check the files of the last recording.",
        ),
    }
}
