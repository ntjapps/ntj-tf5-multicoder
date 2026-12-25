//! What the window needs from Linux and its desktops.

use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::unix;
pub use crate::unix::home;

/// Where to find the command line program, for a message.
pub const CLI: &str = "ntj-tf5-multicoder-cli, next to this program.";

/// Xlib calls `exit` when the display is gone. The recording does not need one: it goes on from there, in `window_lost`.
pub fn finish_before_the_end(finish: fn(), window_lost: fn()) {
    unix::finish_before_the_end(finish, window_lost);
}

/// Shows the text and waits until the user has seen it.
pub fn message(title: &str, text: &str) {
    unix::log(&format!("{title}: {text}"));
    let mut zenity = Command::new("zenity");
    zenity.args(["--error", "--no-markup", "--width=450", "--title", title, "--text", text]);
    let mut kdialog = Command::new("kdialog");
    kdialog.args(["--title", title, "--error", text]);
    let mut xmessage = Command::new("xmessage");
    xmessage.args(["-center", "-title", title, text]);
    if has_display() {
        // The first of them that the desktop has.
        let _ = [zenity, kdialog, xmessage].into_iter().find_map(|dialog| run(dialog, &|| true));
    }
}

/// True only when the user pressed OK. The dialog goes away as soon as `current` says that its text is no longer true.
pub fn ask(title: &str, text: &str, current: &(dyn Fn() -> bool + Sync)) -> bool {
    if !has_display() {
        return false;
    }
    let mut zenity = Command::new("zenity");
    zenity.args(["--question", "--default-cancel", "--ok-label=OK", "--cancel-label=Cancel"]);
    zenity.args(["--no-markup", "--width=450", "--title", title, "--text", text]);
    if let Some(code) = run(zenity, current) {
        return code == 0;
    }
    let mut kdialog = Command::new("kdialog");
    kdialog.args(["--title", title, "--yes-label", "Cancel", "--no-label", "OK", "--warningyesno", text]);
    let mut sure = Command::new("kdialog");
    sure.args(["--title", title, "--continue-label", "Stop", "--warningcontinuecancel", "Stop the recording?"]);
    if let Some(ok) = ask_twice(kdialog, sure, current) {
        return ok;
    }
    let mut xmessage = Command::new("xmessage");
    xmessage.args(["-center", "-buttons", "OK:0,Cancel:1", "-default", "Cancel", "-title", title, text]);
    run(xmessage, current) == Some(0)
}

/// The Enter key presses the first button of a dialog of KDE, which must not end a recording. So the first one is Cancel,
/// and OK is the second, with exit code 1. A lost display gives 1 too: only the next dialog, `sure`, shows that a user is
/// there. `None` when the first dialog was not shown.
fn ask_twice(dialog: Command, sure: Command, current: &dyn Fn() -> bool) -> Option<bool> {
    let code = run(dialog, current)?;
    Some(code == 1 && run(sure, current) == Some(0))
}

fn has_display() -> bool {
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Runs the dialog and returns its exit code. `None` when it could not be shown, or was taken away because `current` said
/// no.
fn run(mut dialog: Command, current: &dyn Fn() -> bool) -> Option<i32> {
    if !current() {
        return None;
    }
    // SAFETY: the closure only calls `prctl` with numbers, which is allowed between `fork` and `exec`. The dialog goes
    // away with this process, so that it does not stay and say that a recording goes on.
    unsafe {
        dialog.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        })
    };
    let mut child = dialog.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()?;
    while current() {
        match child.try_wait() {
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            // OK, or the ways to close a dialog; 1 also means that there is no display. With anything else the user has
            // probably seen nothing.
            Ok(Some(status)) => return status.code().filter(|code| matches!(code, 0..=2)),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

/// Wayland does not let one program raise the window of another; the user gets a message instead.
pub fn show_other_window(_title: &str) -> bool {
    false
}

pub fn open_folder(folder: &Path) -> io::Result<()> {
    unix::open_folder_with("xdg-open", folder)
}

/// The end of the session arrives as a signal, a request to close the window, or a lost display; `platform::KeepAwake`
/// asks the desktop to wait.
pub fn watch_session_end(_title: &str, _busy: fn() -> bool, _finish: fn()) -> bool {
    true
}

fn config_folder(home: &Path) -> PathBuf {
    let set = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|dir| dir.is_absolute());
    set.unwrap_or_else(|| home.join(".config"))
}

pub fn music_folder() -> Option<PathBuf> {
    let home = home()?;
    let dirs = fs::read_to_string(config_folder(&home).join("user-dirs.dirs")).unwrap_or_default();
    Some(music_in(&dirs, &home).unwrap_or_else(|| home.join("Music")))
}

/// The Music folder in `user-dirs.dirs`, which has its name in the language of the user.
fn music_in(dirs: &str, home: &Path) -> Option<PathBuf> {
    let value = dirs.lines().find_map(|line| line.trim().strip_prefix("XDG_MUSIC_DIR="))?.trim().trim_matches('"');
    let folder = match value.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_matches('/')),
        None => PathBuf::from(value),
    };
    // A desktop without a Music folder names the home folder there.
    (folder.is_absolute() && folder.components().ne(home.components())).then_some(folder)
}

pub fn cloud_folders() -> Vec<PathBuf> {
    let Some(home) = home() else { return Vec::new() };
    let mut folders = unix::usual_cloud_folders(&home);
    let nextcloud = fs::read_to_string(config_folder(&home).join("Nextcloud/nextcloud.cfg")).unwrap_or_default();
    folders.extend(nextcloud_folders(&nextcloud));
    folders
}

/// Lines such as `0\Folders\1\localPath=/home/user/Nextcloud/`.
fn nextcloud_folders(config: &str) -> impl Iterator<Item = PathBuf> {
    let paths = config.lines().filter_map(|line| line.trim().split_once("localPath="));
    // Every folder counts as inside an empty path.
    paths.map(|(_, path)| PathBuf::from(path)).filter(|path| path.is_absolute())
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn script(text: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", text]);
        command
    }

    #[test]
    fn a_dialog_that_shows_nothing_is_no_answer() {
        assert_eq!(run(script("exit 0"), &|| true), Some(0));
        assert_eq!(run(script("exit 1"), &|| true), Some(1));
        assert_eq!(run(script("exit 255"), &|| true), None);
        assert_eq!(run(script("kill -9 $$"), &|| true), None);
        assert_eq!(run(Command::new("/not/there"), &|| true), None);
    }

    #[test]
    fn a_lost_display_or_the_enter_key_is_no_ok_in_a_dialog_of_kde() {
        let ask = |dialog, sure| ask_twice(script(dialog), script(sure), &|| true);
        assert_eq!(ask("exit 1", "exit 0"), Some(true));
        assert_eq!(ask("exit 1", "exit 1"), Some(false), "no display");
        assert_eq!(ask("exit 1", "exit 2"), Some(false), "not sure");
        assert_eq!(ask("exit 0", "exit 0"), Some(false), "Cancel or Enter");
        assert_eq!(ask("exit 2", "exit 0"), Some(false), "Escape");
        assert_eq!(ask("exit 134", "exit 0"), None);
    }

    #[test]
    fn a_dialog_goes_away_when_its_text_is_no_longer_true() {
        let since = Instant::now();
        assert_eq!(run(script("exec sleep 60"), &|| since.elapsed() < Duration::from_millis(300)), None);
        assert!(since.elapsed() < Duration::from_secs(20), "{:?}", since.elapsed());
    }

    #[test]
    fn the_music_folder_comes_from_the_settings_of_the_desktop() {
        let home = Path::new("/home/user");
        let music = |line: &str| music_in(&format!("# made by xdg-user-dirs\nXDG_DESKTOP_DIR=\"x\"\n{line}\n"), home);
        assert_eq!(music("XDG_MUSIC_DIR=\"$HOME/Musik\""), Some(home.join("Musik")));
        assert_eq!(music("XDG_MUSIC_DIR=\"/data/Music\""), Some(PathBuf::from("/data/Music")));
        assert_eq!(music("XDG_MUSIC_DIR=\"$HOME/\""), None);
        assert_eq!(music("XDG_MUSIC_DIR=\"\""), None);
        assert_eq!(music(""), None);
    }

    #[test]
    fn nextcloud_says_where_it_is() {
        let config = "[Accounts]\n0\\Folders\\1\\localPath=/data/Next/\n0\\Folders\\1\\paused=false\n1\\localPath=\n";
        assert_eq!(nextcloud_folders(config).collect::<Vec<_>>(), [PathBuf::from("/data/Next")]);
    }
}
