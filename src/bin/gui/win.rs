//! The few calls of Windows that the window needs.

use std::cell::Cell;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, FindWindowExW, GWLP_WNDPROC, GetWindowLongPtrW, GetWindowThreadProcessId, IDOK,
    IsIconic, MB_DEFBUTTON2, MB_ICONERROR, MB_OK, MB_OKCANCEL, MessageBoxW, PostMessageW, SW_RESTORE,
    SetForegroundWindow, SetWindowLongPtrW, ShowWindow, WM_CLOSE, WM_ENDSESSION, WM_QUERYENDSESSION, WNDPROC,
};

/// Where to find the command line program, for a message.
pub const CLI: &str = "ntj-tf5-multicoder-cli.exe, next to this program.";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn message(title: &str, text: &str) {
    let (title, text) = (wide(title), wide(text));
    // SAFETY: both strings end with zero and live during the call; no owner window.
    unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
}

/// True only when the user pressed OK. The dialog goes away as soon as `current` says that its text is no longer true.
pub fn ask(title: &str, text: &str, current: &(dyn Fn() -> bool + Sync)) -> bool {
    let (wide_title, text) = (wide(title), wide(text));
    // SAFETY: a call without arguments that cannot fail.
    let this_thread = unsafe { GetCurrentThreadId() };
    let answered = AtomicBool::new(false);
    let watch = || {
        while !answered.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
            // Again and again, since it may not have been there yet. To a dialog with a Cancel button this is Cancel.
            if !current()
                && let Some(dialog) = find_window(title, |thread, _process| thread == this_thread)
            {
                // SAFETY: only puts a message into a queue; a window that is gone meanwhile makes it fail.
                unsafe { PostMessageW(dialog, WM_CLOSE, 0, 0) };
            }
        }
    };
    std::thread::scope(|scope| {
        if std::thread::Builder::new().name("dialog".into()).spawn_scoped(scope, watch).is_err() {
            return false;
        }
        let style = MB_OKCANCEL | MB_DEFBUTTON2 | MB_ICONERROR;
        // SAFETY: both strings end with zero and live during the call; no owner window.
        let answer = unsafe { MessageBoxW(null_mut(), text.as_ptr(), wide_title.as_ptr(), style) };
        answered.store(true, Ordering::Relaxed);
        answer == IDOK
    })
}

/// The top-level window with this title of a thread and process that `wanted` accepts.
fn find_window(title: &str, wanted: impl Fn(u32, u32) -> bool) -> Option<HWND> {
    let title = wide(title);
    let mut window = null_mut();
    loop {
        // SAFETY: walks the top-level windows; the title ends with zero.
        window = unsafe { FindWindowExW(null_mut(), window, null(), title.as_ptr()) };
        if window.is_null() {
            return None;
        }
        let mut process = 0;
        // SAFETY: `process` is valid for the call.
        let thread = unsafe { GetWindowThreadProcessId(window, &mut process) };
        if wanted(thread, process) {
            return Some(window);
        }
    }
}

/// Brings the window of the program that already runs to the front.
pub fn show_other_window(title: &str) -> bool {
    let Some(window) = find_window(title, |_, process| process != std::process::id()) else { return false };
    // SAFETY: a window handle that is gone meanwhile only makes these calls fail.
    unsafe {
        if IsIconic(window) != 0 {
            ShowWindow(window, SW_RESTORE);
        }
        SetForegroundWindow(window);
    }
    true
}

pub fn open_folder(folder: &Path) -> io::Result<()> {
    Command::new("explorer").arg(folder).spawn().map(drop)
}

pub fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}

/// It may have been moved to another disk, or into OneDrive.
pub fn music_folder() -> Option<PathBuf> {
    windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Shell Folders")
        .and_then(|key| key.get_string("My Music"))
        .ok()
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
        .or_else(|| home().map(|home| home.join("Music")))
}

/// The folders of OneDrive, which copies everything in them to the internet.
pub fn cloud_folders() -> Vec<PathBuf> {
    ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
        .into_iter()
        .filter_map(std::env::var_os)
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Windows tells the window, see `watch_session_end`.
pub fn finish_before_the_end(_finish: fn(), _at_exit: fn()) {}

#[derive(Clone, Copy)]
struct Session {
    previous: isize,
    busy: fn() -> bool,
    finish: fn(),
}

thread_local! {
    static SESSION: Cell<Option<Session>> = const { Cell::new(None) };
}

/// Shut down and log off: winit does not handle them. While `busy`, Windows is asked to wait and tells the user;
/// when the session ends anyway, `finish` runs before the process is ended. False when the window is not there yet.
pub fn watch_session_end(title: &str, busy: fn() -> bool, finish: fn()) -> bool {
    let Some(window) = find_window(title, |_, process| process == std::process::id()) else { return false };
    // SAFETY: our own window, and we are on its thread. The procedure that was there is called for everything else.
    unsafe {
        let previous = GetWindowLongPtrW(window, GWLP_WNDPROC);
        SESSION.set(Some(Session { previous, busy, finish }));
        SetWindowLongPtrW(window, GWLP_WNDPROC, session_proc as *const () as isize);
    }
    true
}

unsafe extern "system" fn session_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(session) = SESSION.get() else {
        // SAFETY: passes on what Windows gave us.
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    };
    match message {
        WM_QUERYENDSESSION if (session.busy)() => {
            let reason = wide("A recording is running. Stop it before you shut down.");
            // SAFETY: called on the thread of the window; the text ends with zero and is copied.
            unsafe { ShutdownBlockReasonCreate(window, reason.as_ptr()) };
            0
        }
        WM_ENDSESSION => {
            if wparam != 0 {
                (session.finish)();
            }
            // SAFETY: called on the thread of the window.
            unsafe { ShutdownBlockReasonDestroy(window) };
            0
        }
        // SAFETY: `previous` is the window procedure that `watch_session_end` replaced.
        _ => unsafe {
            let previous = std::mem::transmute::<isize, WNDPROC>(session.previous);
            CallWindowProcW(previous, window, message, wparam, lparam)
        },
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_dialog_goes_away_when_its_text_is_no_longer_true() {
        let since = Instant::now();
        assert!(!ask("TF5 Multicoder test", "text", &|| since.elapsed() < Duration::from_secs(1)));
        assert!((Duration::from_secs(1)..Duration::from_secs(20)).contains(&since.elapsed()), "{:?}", since.elapsed());
        assert!(find_window("TF5 Multicoder test", |_, process| process == std::process::id()).is_none());
    }
}
