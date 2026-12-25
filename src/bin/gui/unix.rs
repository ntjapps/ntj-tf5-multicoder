//! What macOS and Linux have in common.

use std::ffi::c_int;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use multicoder::platform;

use crate::app::CLOSE;

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).filter(|home| home.is_absolute())
}

/// `eprintln!` panics when nobody reads the output any more.
pub fn log(text: &str) {
    let _ = writeln!(io::stderr(), "{text}");
}

/// Starts a program that shows the folder. Whether it could is not known: some of them run as long as their window.
pub fn open_folder_with(program: &str, folder: &Path) -> io::Result<()> {
    let mut child = Command::new(program).arg(folder).stdin(Stdio::null()).stdout(Stdio::null()).spawn()?;
    // Only so that it does not stay in the list of processes when it has ended.
    let _ = std::thread::Builder::new().name("open folder".into()).spawn(move || child.wait());
    Ok(())
}

static AT_EXIT: OnceLock<fn()> = OnceLock::new();
static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

/// Makes sure that the files are finished however the process is asked to end: by a signal (`kill`, Ctrl+C, a closed
/// terminal, logging off, shutting down), or by a library that calls `exit`. `at_exit` is for that.
pub fn finish_before_the_end(finish: fn(), at_exit: fn()) {
    let _ = AT_EXIT.set(at_exit);
    extern "C" fn at_exit_of_c() {
        if let Some(at_exit) = AT_EXIT.get() {
            at_exit();
        }
    }
    // SAFETY: the function stays valid as long as the process.
    unsafe { libc::atexit(at_exit_of_c) };

    let mut pipe = [0; 2];
    // SAFETY: `pipe` has room for the two numbers.
    if unsafe { libc::pipe(pipe.as_mut_ptr()) } != 0 {
        return log("warning: ending this program from outside would not finish the files");
    }
    for end in pipe {
        // SAFETY: a file of our own; the programs that we start must not get it.
        unsafe { libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    let [read, write] = pipe;
    let wait = move || {
        let mut signal = 0u8;
        // SAFETY: reads one byte into `signal`; the pipe is never closed.
        while unsafe { libc::read(read, (&raw mut signal).cast(), 1) } != 1 {}
        finish();
        // The files are safe. Let the window close as usual, which saves the settings, unless it hangs.
        CLOSE.store(true, Ordering::Relaxed);
        std::thread::sleep(Duration::from_secs(2));
        platform::end_process(128 + u32::from(signal));
    };
    if let Err(error) = std::thread::Builder::new().name("signals".into()).spawn(wait) {
        return log(&format!("warning: ending this program from outside would not finish the files: {error}"));
    }
    SIGNAL_PIPE.store(write, Ordering::SeqCst);
    for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
        // SAFETY: plain data, for which zeros are valid. The handler does only what is allowed in one.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            // Ignored already: started with `nohup`, and meant to outlive its terminal.
            if libc::sigaction(signal, std::ptr::null(), &mut action) == 0 && action.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            action = std::mem::zeroed();
            action.sa_sigaction = on_signal as extern "C" fn(c_int) as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

extern "C" fn on_signal(signal: c_int) {
    let byte = signal as u8;
    // SAFETY: `write` is allowed in a signal handler, and reads one byte that lives during the call.
    unsafe { libc::write(SIGNAL_PIPE.load(Ordering::SeqCst), (&raw const byte).cast(), 1) };
}

/// Folders of programs that copy everything in them to the internet, where they usually are.
pub fn usual_cloud_folders(home: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> =
        ["Dropbox", "OneDrive", "Nextcloud", "ownCloud", "Google Drive", "MEGA", "pCloudDrive"]
            .map(|name| home.join(name))
            .into();
    folders.extend(
        std::fs::read_to_string(home.join(".dropbox/info.json")).map(|text| dropbox_folders(&text)).unwrap_or_default(),
    );
    folders
}

/// Dropbox writes down where its folders are, one for each account.
fn dropbox_folders(info: &str) -> Vec<PathBuf> {
    let info: serde_json::Value = serde_json::from_str(info).unwrap_or_default();
    let accounts = info.as_object().into_iter().flat_map(|accounts| accounts.values());
    let paths = accounts.filter_map(|account| account.get("path")?.as_str().map(PathBuf::from));
    // Every folder counts as inside an empty path.
    paths.filter(|path| path.is_absolute()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropbox_says_where_it_is() {
        let text = r#"{"business": {"path": "/data/Work"}, "personal": {"path": "/data/Dropbox", "host": 1},
                       "old": {"path": ""}}"#;
        assert_eq!(dropbox_folders(text), [PathBuf::from("/data/Work"), PathBuf::from("/data/Dropbox")]);
        assert!(dropbox_folders("not json").is_empty());
    }
}
