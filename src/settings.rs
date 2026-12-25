//! The settings file: ticks, names, folder, format, the OBS link and the alerts, kept between runs.
//!
//! Loading never fails: a missing file gives the defaults, a damaged one is kept aside (so that nothing is lost and the
//! next save does not overwrite it) and gives the defaults plus a warning for the window.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::sink::{DEFAULT_MP3_BITRATE, Format, MP3_BITRATES};
use crate::source::MAX_CHANNELS;

/// Inputs 1 to 32 of the TF5, then the two stereo return channels.
pub const DEFAULT_CHANNEL_COUNT: usize = 34;
pub const DEFAULT_OBS_HOST: &str = "127.0.0.1";
pub const DEFAULT_OBS_PORT: u16 = 4455;
const NAME_MAX_CHARS: usize = 64;
const DIR_NAME: &str = "ntj-tf5-multicoder";
const FILE_NAME: &str = "settings.toml";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelSetting {
    pub ticked: bool,
    pub name: String,
}

impl ChannelSetting {
    /// What input `index` (from 0) is called, and whether it is ticked, before the user changes anything.
    pub fn default_for(index: usize) -> Self {
        match index {
            32 => Self { ticked: false, name: "ST L".to_owned() },
            33 => Self { ticked: false, name: "ST R".to_owned() },
            _ => Self { ticked: index < 32, name: format!("CH {:02}", index + 1) },
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObsSettings {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub password: String,
}

impl Default for ObsSettings {
    fn default() -> Self {
        Self { enabled: false, host: DEFAULT_OBS_HOST.to_owned(), port: DEFAULT_OBS_PORT, password: String::new() }
    }
}

// Written by hand so that the password never reaches a log.
impl fmt::Debug for ObsSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObsSettings")
            .field("enabled", &self.enabled)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("password", &if self.password.is_empty() { "<none>" } else { "<hidden>" })
            .finish()
    }
}

/// The ways to tell that something is wrong.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertSettings {
    /// Message of the system, and the icon of the window.
    pub system: bool,
    /// Off at first: the tone may come out of the loudspeakers of the room.
    pub sound: bool,
    pub phone: bool,
    /// Where the messages for the phone are sent, in the format of ntfy.
    pub address: String,
}

impl Default for AlertSettings {
    fn default() -> Self {
        Self { system: true, sound: false, phone: false, address: String::new() }
    }
}

// Written by hand: whoever knows the address can read the alerts.
impl fmt::Debug for AlertSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlertSettings")
            .field("system", &self.system)
            .field("sound", &self.sound)
            .field("phone", &self.phone)
            .field("address", &if self.address.is_empty() { "<none>" } else { "<hidden>" })
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Name of the driver last used.
    pub driver: Option<String>,
    /// Where the take folders are made.
    pub folder: Option<PathBuf>,
    /// A second folder for a safety copy; none is made without it.
    pub copy_folder: Option<PathBuf>,
    pub format: Format,
    /// kbit/s, MP3 only.
    pub bitrate: u32,
    pub channels: Vec<ChannelSetting>,
    pub obs: ObsSettings,
    pub alerts: AlertSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            driver: None,
            folder: None,
            copy_folder: None,
            format: Format::Mp3,
            bitrate: DEFAULT_MP3_BITRATE,
            channels: (0..DEFAULT_CHANNEL_COUNT).map(ChannelSetting::default_for).collect(),
            obs: ObsSettings::default(),
            alerts: AlertSettings::default(),
        }
    }
}

impl Settings {
    /// `ntj-tf5-multicoder/settings.toml` in `%APPDATA%`, in `~/Library/Application Support` on macOS, and elsewhere in
    /// `XDG_CONFIG_HOME` or `~/.config`.
    pub fn path() -> Option<PathBuf> {
        let base = if cfg!(windows) {
            std::env::var_os("APPDATA").map(PathBuf::from)
        } else if cfg!(target_os = "macos") {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|dir| dir.is_absolute())
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        }?;
        if base.as_os_str().is_empty() {
            return None;
        }
        Some(base.join(DIR_NAME).join(FILE_NAME))
    }

    /// The saved settings, or the defaults and a sentence for the user when something was wrong.
    pub fn load() -> (Settings, Option<String>) {
        match Self::path() {
            Some(path) => Self::load_from(&path),
            None => (
                Settings::default(),
                Some("No place for the settings file was found; settings are not kept.".to_owned()),
            ),
        }
    }

    pub fn save(&self) -> io::Result<()> {
        let path = Self::path().ok_or_else(|| io::Error::other("no place for the settings file"))?;
        self.save_to(&path)
    }

    pub fn load_from(path: &Path) -> (Settings, Option<String>) {
        let bytes = match read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (Settings::default(), None),
            Err(e) => {
                set_unread(path);
                let warning = format!(
                    "The settings file could not be read ({e}); defaults are used. Start the program again to try once \
                     more. The old file is kept when you change something."
                );
                return (Settings::default(), Some(warning));
            }
        };
        // Only the line is named: the parser's own message quotes values, and one of them is the password.
        let parsed = std::str::from_utf8(&bytes).map_err(|_| "not a text file".to_owned()).and_then(|text| {
            toml::from_str::<Settings>(text).map_err(|e| {
                let at = e.span().map_or(0, |s| s.start).min(text.len());
                format!("line {}", 1 + text.as_bytes()[..at].iter().filter(|&&b| b == b'\n').count())
            })
        });
        match parsed {
            Ok(mut settings) => {
                let notes = settings.normalize();
                (settings, (!notes.is_empty()).then(|| notes.join(" ")))
            }
            Err(reason) => {
                let warning = match keep_aside(path, "damaged") {
                    Some(to) => format!(
                        "The settings file was damaged ({reason}). It was kept as {}; defaults are used.",
                        to.display()
                    ),
                    None => {
                        set_unread(path);
                        format!("The settings file was damaged ({reason}); defaults are used.")
                    }
                };
                (Settings::default(), Some(warning))
            }
        }
    }

    /// Writes next to the file and then replaces it, so a power cut leaves the old or the new file, never half of one.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut unread = UNREAD.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = unread.iter().position(|p| p == path) {
            // These are the defaults and not what the user has set up over months.
            if path.exists() && keep_aside(path, "old").is_none() {
                return Err(io::Error::other("the old settings file is in use"));
            }
            unread.remove(at);
        }
        drop(unread);
        let text = toml::to_string_pretty(self).map_err(io::Error::other)?;
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let result = write_synced(&tmp, text.as_bytes()).and_then(|()| replace(&tmp, path));
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    /// Brings values from a hand-edited or older file into range. Returns what was changed, in words.
    pub fn normalize(&mut self) -> Vec<String> {
        let mut notes = Vec::new();
        if !MP3_BITRATES.contains(&self.bitrate) {
            notes.push(format!("Bitrate {} kbps is not available; {DEFAULT_MP3_BITRATE} kbps is used.", self.bitrate));
            self.bitrate = DEFAULT_MP3_BITRATE;
        }
        self.channels.truncate(MAX_CHANNELS);
        for index in 0..self.channels.len().max(DEFAULT_CHANNEL_COUNT) {
            if index >= self.channels.len() {
                self.channels.push(ChannelSetting::default_for(index));
                continue;
            }
            let name: String = self.channels[index].name.trim().chars().take(NAME_MAX_CHARS).collect();
            self.channels[index].name = if name.is_empty() { ChannelSetting::default_for(index).name } else { name };
        }
        self.obs.host = self.obs.host.trim().to_owned();
        if self.obs.host.is_empty() {
            self.obs.host = DEFAULT_OBS_HOST.to_owned();
        }
        if self.obs.port == 0 {
            self.obs.port = DEFAULT_OBS_PORT;
        }
        for folder in [&mut self.folder, &mut self.copy_folder] {
            folder.take_if(|f| f.as_os_str().is_empty());
        }
        if self.driver.as_ref().is_some_and(|d| d.is_empty()) {
            self.driver = None;
        }
        notes
    }
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    // The OBS password is in the file.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file: File = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Settings files whose content is not known. The next save must not write over them.
static UNREAD: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn set_unread(path: &Path) {
    UNREAD.lock().unwrap_or_else(PoisonError::into_inner).push(path.to_owned());
}

/// Another program (a virus scanner, a backup) may hold the file for a moment on Windows.
fn retry<T>(mut action: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..3 {
        match action() {
            Err(e) if e.kind() != io::ErrorKind::NotFound => std::thread::sleep(Duration::from_millis(60)),
            result => return result,
        }
    }
    action()
}

fn read(path: &Path) -> io::Result<Vec<u8>> {
    retry(|| fs::read(path))
}

fn replace(from: &Path, to: &Path) -> io::Result<()> {
    retry(|| fs::rename(from, to))
}

/// Renames a file to `settings.damaged.toml` (or `-2`, `-3`, ...), never over an earlier one.
fn keep_aside(path: &Path, why: &str) -> Option<PathBuf> {
    let dir = path.parent()?;
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    for n in 1..100 {
        let name = if n == 1 { format!("{stem}.{why}.toml") } else { format!("{stem}.{why}-{n}.toml") };
        let target = dir.join(name);
        if !target.exists() && fs::rename(path, &target).is_ok() {
            return Some(target);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn defaults_have_32_ticked_inputs_and_unticked_stereo_pair() {
        let s = Settings::default();
        assert_eq!(s.channels.len(), 34);
        assert!(s.channels[..32].iter().all(|c| c.ticked));
        assert!(s.channels[32..].iter().all(|c| !c.ticked));
        assert_eq!(s.channels[0].name, "CH 01");
        assert_eq!(s.channels[31].name, "CH 32");
        assert_eq!(s.channels[32].name, "ST L");
        assert_eq!(s.channels[33].name, "ST R");
        assert_eq!((s.format, s.bitrate), (Format::Mp3, 192));
        assert!(!s.obs.enabled);
        assert_eq!((s.obs.host.as_str(), s.obs.port), ("127.0.0.1", 4455));
    }

    #[test]
    fn missing_file_gives_defaults_without_warning() {
        let d = dir();
        let (s, w) = Settings::load_from(&d.path().join("none.toml"));
        assert_eq!(s, Settings::default());
        assert!(w.is_none());
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_written_over() {
        let d = dir();
        let path = d.path().join("settings.toml");
        // A folder in its place cannot be read, on every system.
        fs::create_dir(&path).unwrap();
        let (s, warning) = Settings::load_from(&path);
        assert!(warning.unwrap().contains("could not be read"));
        s.save_to(&path).unwrap();
        assert!(d.path().join("settings.old.toml").is_dir());
        s.save_to(&path).unwrap();
        assert!(!d.path().join("settings.old-2.toml").exists(), "only once");
        assert_eq!(Settings::load_from(&path), (s, None));
    }

    #[test]
    fn save_and_load_round_trip() {
        let d = dir();
        let path = d.path().join("sub").join("settings.toml");
        let mut s = Settings {
            driver: Some("Yamaha Steinberg USB ASIO".into()),
            folder: Some(PathBuf::from(r"D:\Recordings\Sunday")),
            copy_folder: Some(PathBuf::from(r"E:\Safety copy")),
            format: Format::Wav,
            bitrate: 256,
            obs: ObsSettings { enabled: true, host: "10.0.0.5".into(), port: 4466, password: "p\"w\\".into() },
            ..Settings::default()
        };
        s.channels[3].ticked = false;
        s.channels[4].name = "Pastor \"mic\" / \u{fc}".into();
        s.save_to(&path).unwrap();
        let (back, w) = Settings::load_from(&path);
        assert!(w.is_none(), "{w:?}");
        assert_eq!(back, s);
        assert!(!path.with_file_name("settings.toml.tmp").exists());
    }

    #[test]
    fn save_replaces_an_existing_file() {
        let d = dir();
        let path = d.path().join("settings.toml");
        let mut s = Settings::default();
        s.save_to(&path).unwrap();
        s.bitrate = 320;
        s.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path).0.bitrate, 320);
    }

    #[test]
    fn partial_file_keeps_defaults_for_the_rest() {
        let d = dir();
        let path = d.path().join("settings.toml");
        fs::write(&path, "bitrate = 128\n[obs]\nenabled = true\n").unwrap();
        let (s, w) = Settings::load_from(&path);
        assert!(w.is_none());
        assert_eq!(s.bitrate, 128);
        assert!(s.obs.enabled);
        assert_eq!(s.obs.port, 4455);
        assert_eq!(s.channels.len(), 34);
        assert_eq!(s.copy_folder, None, "a file of the first version has no safety copy");
    }

    #[test]
    fn damaged_file_is_kept_aside_and_defaults_are_used() {
        let d = dir();
        let path = d.path().join("settings.toml");
        fs::write(&path, "bitrate = [[[ not toml").unwrap();
        let (s, w) = Settings::load_from(&path);
        assert_eq!(s, Settings::default());
        assert!(w.unwrap().contains("damaged"));
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(d.path().join("settings.damaged.toml")).unwrap(), "bitrate = [[[ not toml");

        // A second damaged file does not replace the first.
        fs::write(&path, "format = 7").unwrap();
        let _ = Settings::load_from(&path);
        assert!(d.path().join("settings.damaged.toml").exists());
        assert_eq!(fs::read_to_string(d.path().join("settings.damaged-2.toml")).unwrap(), "format = 7");
    }

    #[test]
    fn warning_names_the_line_and_never_quotes_the_file() {
        let d = dir();
        let path = d.path().join("settings.toml");
        fs::write(&path, "bitrate = 128\n[obs]\npassword = 8675309\n").unwrap();
        let warning = Settings::load_from(&path).1.unwrap();
        assert!(warning.contains("line 3"), "{warning}");
        assert!(!warning.contains("8675309"), "{warning}");
    }

    #[test]
    fn file_that_is_not_text_counts_as_damaged() {
        let d = dir();
        let path = d.path().join("settings.toml");
        fs::write(&path, [0xff, 0xfe, 0x00, 0x80]).unwrap();
        let (s, w) = Settings::load_from(&path);
        assert_eq!(s, Settings::default());
        assert!(w.is_some());
        assert!(d.path().join("settings.damaged.toml").exists());
    }

    #[test]
    fn out_of_range_values_are_corrected_with_a_note() {
        let d = dir();
        let path = d.path().join("settings.toml");
        let text = "bitrate = 999\n[obs]\nhost = \"  \"\nport = 0\n\
                    [[channels]]\nticked = true\nname = \"  \"\n\
                    [[channels]]\nticked = true\nname = \" Kick \"\n";
        fs::write(&path, text).unwrap();
        let (s, w) = Settings::load_from(&path);
        assert!(w.unwrap().contains("999"));
        assert_eq!(s.bitrate, 192);
        assert_eq!((s.obs.host.as_str(), s.obs.port), ("127.0.0.1", 4455));
        assert_eq!(s.channels.len(), 34);
        assert_eq!(s.channels[0].name, "CH 01");
        assert_eq!(s.channels[1].name, "Kick");
        // Entries missing from the file get their defaults.
        assert!(s.channels[2].ticked);
        assert!(!s.channels[33].ticked);
    }

    #[test]
    fn a_file_from_before_the_alerts_gets_their_defaults() {
        let d = dir();
        let path = d.path().join("settings.toml");
        fs::write(&path, "bitrate = 256\n[obs]\nenabled = true\n").unwrap();
        let (s, w) = Settings::load_from(&path);
        assert_eq!((s.bitrate, s.obs.enabled, w), (256, true, None));
        assert!(s.alerts.system && !s.alerts.sound && !s.alerts.phone && s.alerts.address.is_empty());
    }

    #[test]
    fn debug_output_hides_the_password_and_the_address_of_the_alerts() {
        let mut s = Settings::default();
        s.obs.password = "hunter2-secret".into();
        s.alerts.address = "https://ntfy.sh/hunter2-topic".into();
        let text = format!("{s:?} {:?}", s.obs);
        assert!(!text.contains("hunter2"));
        assert!(text.contains("<hidden>"));
    }
}
