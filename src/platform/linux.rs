//! What Linux needs for `platform`.

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Sender, channel};

/// Asks the system not to sleep, and to warn before it logs off or shuts down, until this is dropped. Each request is
/// held by a small program that ends when its input is closed, so the requests end with this process, however it ends.
pub struct Inhibitors {
    _until_dropped: Sender<()>,
}

impl Inhibitors {
    /// Returns at once; the recording neither waits for the requests nor needs them.
    pub fn new() -> Self {
        let (keep, dropped) = channel::<()>();
        let work = move || {
            let mut children = start_all();
            // Fails when the other end is dropped, which is what it waits for.
            let _ = dropped.recv();
            children.iter_mut().for_each(|child| drop(child.stdin.take()));
            for mut child in children {
                let _ = child.wait();
            }
        };
        let _ = std::thread::Builder::new().name("keep awake".into()).spawn(work);
        Self { _until_dropped: keep }
    }
}

fn start_all() -> Vec<Child> {
    const WHY: &str = "A recording is running. Stop it first.";
    // One by one: when a single one is not allowed, as over a remote connection, the others still hold.
    let systemd = ["idle", "sleep", "handle-lid-switch", "shutdown"].map(|what| {
        let mut command = Command::new("systemd-inhibit");
        command.arg(format!("--what={what}")).args(["--who=TF5 Multicoder", "--mode=block"]);
        command.arg(format!("--why={WHY}"));
        command
    });
    // GNOME darkens the screen and logs off without a look at the requests above.
    let mut gnome = Command::new("gnome-session-inhibit");
    gnome.args(["--inhibit", "logout:suspend:idle", "--app-id", "ntj-tf5-multicoder", "--reason", WHY]);
    systemd
        .into_iter()
        .chain([gnome])
        .filter_map(|mut command| {
            command.arg("cat").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
            // Not installed: nothing to do about it.
            command.spawn().ok()
        })
        .collect()
}

pub fn on_battery() -> bool {
    on_battery_in(Path::new("/sys/class/power_supply"))
}

/// A battery is being emptied and no charger is plugged in.
fn on_battery_in(supplies: &Path) -> bool {
    let Ok(entries) = fs::read_dir(supplies) else { return false };
    let mut discharging = false;
    for supply in entries.flatten() {
        let read = |name: &str| fs::read_to_string(supply.path().join(name)).unwrap_or_default().trim().to_owned();
        if read("type") != "Battery" {
            if read("online") == "1" {
                return false;
            }
        } else if read("scope") != "Device" {
            // "Device" is the battery of a mouse or a headset.
            discharging |= read("status") == "Discharging";
        }
    }
    discharging
}

#[cfg(test)]
mod tests {
    use super::*;

    fn supply(root: &Path, name: &str, files: &[(&str, &str)]) {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        for (file, text) in files {
            fs::write(dir.join(file), format!("{text}\n")).unwrap();
        }
    }

    #[test]
    fn only_a_battery_of_the_computer_without_a_charger_counts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(!on_battery_in(&root.join("not here")));
        assert!(!on_battery_in(root));
        supply(root, "mouse", &[("type", "Battery"), ("scope", "Device"), ("status", "Discharging")]);
        assert!(!on_battery_in(root));
        supply(root, "AC", &[("type", "Mains"), ("online", "0")]);
        supply(root, "BAT0", &[("type", "Battery"), ("status", "Discharging")]);
        assert!(on_battery_in(root));
        supply(root, "ucsi", &[("type", "USB"), ("online", "1")]);
        assert!(!on_battery_in(root));
    }
}
