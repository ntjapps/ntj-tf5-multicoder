//! The few calls of Windows that the window needs.

use std::cell::RefCell;
use std::ptr::{null, null_mut};
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, FindWindowExW, GWLP_WNDPROC, GetWindowLongPtrW, GetWindowThreadProcessId,
    IsIconic, MB_ICONERROR, MB_OK, MessageBoxW, SW_RESTORE, SetForegroundWindow, SetWindowLongPtrW, ShowWindow,
    WM_ENDSESSION, WM_QUERYENDSESSION, WNDPROC,
};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn message(title: &str, text: &str) {
    let (title, text) = (wide(title), wide(text));
    // SAFETY: both strings end with zero and live during the call; no owner window.
    unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR) };
}

/// The top-level window with this title, of this process or of another one.
fn find_window(title: &str, own: bool) -> Option<HWND> {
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
        unsafe { GetWindowThreadProcessId(window, &mut process) };
        if (process == std::process::id()) == own {
            return Some(window);
        }
    }
}

/// Brings the window of the program that already runs to the front.
pub fn show_other_window(title: &str) -> bool {
    let Some(window) = find_window(title, false) else { return false };
    // SAFETY: a window handle that is gone meanwhile only makes these calls fail.
    unsafe {
        if IsIconic(window) != 0 {
            ShowWindow(window, SW_RESTORE);
        }
        SetForegroundWindow(window);
    }
    true
}

#[derive(Clone)]
struct Session {
    previous: isize,
    busy: Rc<dyn Fn() -> bool>,
    finish: Rc<dyn Fn()>,
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

/// Shut down and log off: winit does not handle them. While `busy`, Windows is asked to wait and tells the user;
/// when the session ends anyway, `finish` runs before the process is ended. False when the window is not there yet.
pub fn watch_session_end(title: &str, busy: Rc<dyn Fn() -> bool>, finish: Rc<dyn Fn()>) -> bool {
    let Some(window) = find_window(title, true) else { return false };
    // SAFETY: our own window, and we are on its thread. The procedure that was there is called for everything else.
    unsafe {
        let previous = GetWindowLongPtrW(window, GWLP_WNDPROC);
        SESSION.set(Some(Session { previous, busy, finish }));
        SetWindowLongPtrW(window, GWLP_WNDPROC, session_proc as *const () as isize);
    }
    true
}

unsafe extern "system" fn session_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // A copy, because the calls below can send messages that come back here.
    let Some(session) = SESSION.with_borrow(Clone::clone) else {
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
