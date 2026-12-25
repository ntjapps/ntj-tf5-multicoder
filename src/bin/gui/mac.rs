//! What the window needs from macOS.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use objc2::ffi::class_addMethod;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{NSApplication, NSApplicationTerminateReply};
use objc2_core_foundation::{
    CFDictionary, CFString, CFUserNotification, kCFUserNotificationAlertHeaderKey, kCFUserNotificationAlertMessageKey,
    kCFUserNotificationAlternateButtonTitleKey, kCFUserNotificationAlternateResponse,
    kCFUserNotificationDefaultButtonTitleKey, kCFUserNotificationStopAlertLevel,
};

use crate::app::CLOSE;
use crate::unix;
pub use crate::unix::home;

/// Where to find the command line program, for a message.
pub const CLI: &str = "ntj-tf5-multicoder-cli, in the folder Contents/MacOS inside this app.";

/// The system shows it, so that it also works without a window.
pub fn message(title: &str, text: &str) {
    unix::log(&format!("{title}: {text}"));
    rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title(title).set_description(text).show();
}

/// True only when the user pressed OK. The dialog goes away as soon as `current` says that its text is no longer true:
/// macOS shows this one outside of the program, so it can be taken away, and needs no working window here.
pub fn ask(title: &str, text: &str, current: &(dyn Fn() -> bool + Sync)) -> bool {
    // SAFETY: constants of the system.
    let keys = unsafe {
        [
            kCFUserNotificationAlertHeaderKey,
            kCFUserNotificationAlertMessageKey,
            kCFUserNotificationDefaultButtonTitleKey,
            kCFUserNotificationAlternateButtonTitleKey,
        ]
    };
    let [Some(header), Some(message), Some(default), Some(alternate)] = keys else { return false };
    let values = [title, text, "Cancel", "OK"].map(CFString::from_str);
    let content = CFDictionary::from_slices(&[header, message, default, alternate], &values.each_ref().map(|v| &**v));
    let mut error = 0;
    // SAFETY: `error` is valid for the call, and the dictionary has the keys and values that are documented.
    let dialog = unsafe {
        CFUserNotification::new(None, 0.0, kCFUserNotificationStopAlertLevel, &mut error, Some(content.as_opaque()))
    };
    let Some(dialog) = dialog.filter(|_| error == 0) else { return false };
    while current() {
        let (since, mut answer) = (Instant::now(), 0);
        // SAFETY: `answer` is valid for the call.
        if unsafe { dialog.receive_response(0.2, &mut answer) } == 0 {
            // The lowest two bits say which button it was.
            return answer & 3 == kCFUserNotificationAlternateResponse;
        }
        // Never in a tight loop, should it not have waited.
        std::thread::sleep(Duration::from_millis(100).saturating_sub(since.elapsed()));
    }
    dialog.cancel();
    false
}

/// AppKit calls `exit` when the user quits.
pub fn finish_before_the_end(finish: fn(), _window_lost: fn()) {
    unix::finish_before_the_end(finish, finish);
}

/// macOS itself does that for an app that is opened twice. What is left is the command line program, or a second app.
pub fn show_other_window(_title: &str) -> bool {
    false
}

pub fn open_folder(folder: &Path) -> io::Result<()> {
    unix::open_folder_with("/usr/bin/open", folder)
}

pub fn music_folder() -> Option<PathBuf> {
    home().map(|home| home.join("Music"))
}

pub fn cloud_folders() -> Vec<PathBuf> {
    let Some(home) = home() else { return Vec::new() };
    let mut folders = unix::usual_cloud_folders(&home);
    let icloud = home.join("Library/Mobile Documents");
    // With "Desktop & Documents Folders" switched on, iCloud Drive has an entry for each.
    let moved = ["Desktop", "Documents"].into_iter();
    folders.extend(
        moved
            .filter(|name| icloud.join("com~apple~CloudDocs").join(name).symlink_metadata().is_ok())
            .map(|name| home.join(name)),
    );
    folders.push(icloud);
    // Dropbox, OneDrive, Google Drive and others on current versions of macOS.
    folders.push(home.join("Library/CloudStorage"));
    folders
}

struct Session {
    busy: fn() -> bool,
    finish: fn(),
}

static SESSION: OnceLock<Session> = OnceLock::new();

/// Quit (Cmd+Q, the Dock), log off and shut down: winit does not answer `applicationShouldTerminate:`, so the process would
/// end without a question. While `busy`, the answer is no, which also stops the logging off, and the window asks;
/// otherwise `finish` runs first. False when the app is not there yet.
pub fn watch_session_end(_title: &str, busy: fn() -> bool, finish: fn()) -> bool {
    let Some(main_thread) = MainThreadMarker::new() else { return false };
    let app = NSApplication::sharedApplication(main_thread);
    let Some(delegate) = app.delegate() else { return false };
    if SESSION.set(Session { busy, finish }).is_err() {
        return true;
    }
    let object: &AnyObject = (*delegate).as_ref();
    let class: *const AnyClass = object.class();
    let answer: extern "C-unwind" fn(&AnyObject, Sel, &AnyObject) -> NSApplicationTerminateReply = should_terminate;
    // SAFETY: `Imp` stands for a method of any signature. The class is alive and gets a method that it does not have (the
    // call changes nothing if it does), with the signature that AppKit documents: an unsigned integer, asked with the app.
    unsafe {
        let answer = std::mem::transmute::<
            extern "C-unwind" fn(&AnyObject, Sel, &AnyObject) -> NSApplicationTerminateReply,
            Imp,
        >(answer);
        class_addMethod(class.cast_mut(), sel!(applicationShouldTerminate:), answer, c"Q@:@".as_ptr());
    }
    // AppKit may have looked at what the delegate can do when it was set.
    app.setDelegate(None);
    app.setDelegate(Some(&delegate));
    true
}

extern "C-unwind" fn should_terminate(_: &AnyObject, _: Sel, _: &AnyObject) -> NSApplicationTerminateReply {
    let Some(session) = SESSION.get() else { return NSApplicationTerminateReply::TerminateNow };
    if (session.busy)() {
        CLOSE.store(true, Ordering::Relaxed);
        if let Some(main_thread) = MainThreadMarker::new() {
            NSApplication::sharedApplication(main_thread).unhide(None);
        }
        return NSApplicationTerminateReply::TerminateCancel;
    }
    (session.finish)();
    NSApplicationTerminateReply::TerminateNow
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dialog_goes_away_when_its_text_is_no_longer_true() {
        let since = Instant::now();
        assert!(!ask("TF5 Multicoder test", "text", &|| since.elapsed() < Duration::from_secs(1)));
        assert!(since.elapsed() < Duration::from_secs(20), "{:?}", since.elapsed());
    }
}
