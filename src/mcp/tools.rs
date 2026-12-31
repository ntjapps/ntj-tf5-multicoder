//! The three tools. They only read, and only small pieces: a take may be recorded while they run.

use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use super::protocol::{Args, Redact, Server, Tool};
use super::redact::redact;
use super::take_txt::{self, TakeTxt};
use crate::platform;
use crate::settings::{ChannelSetting, Settings};
use crate::sink::wav;

const MAX_SETTINGS: u64 = 1 << 20;
const MAX_TAKE_TXT: u64 = 2 << 20;
/// What is read from each end of `take.txt` for the list.
const EDGE: u64 = 8 << 10;
/// Characters of one text in a result.
const MAX_TEXT: usize = 1000;
const MAX_TRACKS: usize = 256;
const DISK_WAIT: Duration = Duration::from_secs(5);
const NO_DISK: &str = "a disk does not answer, or reading it failed";
const NO_TAKE: &str = "no such take: use a take_id that list_takes gave";
const NO_FOLDER: &str = "no folder is set in the settings (the window then records into 'TF5 recordings' in the Music \
                         folder): start the server with --takes <folder>";

pub struct Tools {
    pub settings: Option<PathBuf>,
    /// Given on the command line; they take the place of the folders in the settings.
    pub takes: Vec<PathBuf>,
}

/// The settings file as it is: nothing is renamed or written, which `Settings::load` would do with a damaged one.
struct Loaded {
    /// `ok`, `missing`, `not readable` or `damaged (...)`.
    state: String,
    /// The defaults when the file is missing, as the program uses them.
    settings: Option<Settings>,
}

fn load(path: Option<&Path>) -> Loaded {
    let without = |state: &str| Loaded { state: state.to_owned(), settings: None };
    let missing = || Loaded { state: "missing".to_owned(), settings: Some(Settings::default()) };
    let Some(path) = path else { return without("missing") };
    let bytes = match read_capped(path, MAX_SETTINGS) {
        Ok(Some(bytes)) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return missing(),
        Ok(None) | Err(_) => return without("not readable"),
    };
    let Ok(text) = std::str::from_utf8(&bytes) else { return without("damaged (not a text file)") };
    match toml::from_str::<Settings>(text) {
        Ok(mut settings) => {
            settings.normalize();
            Loaded { state: "ok".to_owned(), settings: Some(settings) }
        }
        // Only the line: the parser's own message quotes values, and one of them is the password.
        Err(e) => {
            let at = e.span().map_or(0, |span| span.start).min(text.len());
            let line = 1 + text.as_bytes()[..at].iter().filter(|&&b| b == b'\n').count();
            without(&format!("damaged (line {line})"))
        }
    }
}

/// None when the file is larger than `limit`.
fn read_capped(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

/// A disk that hangs must not hang the server: the work is left behind on its thread.
fn bounded<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let (send, answer) = mpsc::channel();
    thread::Builder::new()
        .spawn(move || {
            // Fails only when nobody waits any more.
            let _ = send.send(work());
        })
        .map_err(|e| format!("no thread: {e}"))?;
    answer.recv_timeout(DISK_WAIT).map_err(|_| NO_DISK.to_owned())
}

#[derive(Clone)]
struct Root {
    path: PathBuf,
    copy: bool,
}

impl Server for Tools {
    const NAME: &'static str = "tf5-multicoder-debug";

    fn tools(&self) -> Vec<Tool> {
        vec![
            Tool {
                name: "settings_summary",
                description: "What is set up: driver, format, ticked inputs, folders and free space, OBS link and \
                              alerts. No password, address or path.",
                properties: json!({}),
                required: &[],
            },
            Tool {
                name: "list_takes",
                description: "Recordings and checks, newest first, from the take folders. Each has a take_id.",
                properties: json!({
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20},
                    "cursor": {"type": "string", "description": "next_cursor of the page before"},
                }),
                required: &[],
            },
            Tool {
                name: "take_report",
                description: "What take.txt of one take says: lost audio, failures, tracks and events, with a \
                              conclusion, and what can be seen to be wrong with the files.",
                properties: json!({
                    "take_id": {"type": "string"},
                    "after_event": {"type": "integer", "minimum": 0, "default": 0,
                                    "description": "next_after_event of the page before"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200, "default": 100,
                              "description": "events in one page"},
                }),
                required: &["take_id"],
            },
        ]
    }

    fn call(&self, tool: &str, args: &Args) -> (Result<Value, String>, Redact) {
        let loaded = load(self.settings.as_deref());
        let hidden = self.hidden(&loaded);
        let outcome = match tool {
            "settings_summary" => Ok(settings_summary(&loaded)),
            "list_takes" => self.list_takes(&loaded, args),
            _ => self.take_report(&loaded, args),
        };
        (outcome, Box::new(move |text| cut(redact(text, &hidden))))
    }
}

/// Cuts after the redaction, so that a secret is never cut in two before it is looked for.
fn cut(mut text: String) -> String {
    if let Some((end, _)) = text.char_indices().nth(MAX_TEXT) {
        text.truncate(end);
        text.push_str(" [cut]");
    }
    text
}

fn is_this_pc(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

impl Tools {
    /// The values that are hidden wherever they appear.
    fn hidden(&self, loaded: &Loaded) -> Vec<String> {
        let mut hidden = Vec::new();
        let mut folders: Vec<&PathBuf> = self.takes.iter().collect();
        if let Some(settings) = &loaded.settings {
            hidden.push(settings.obs.password.clone());
            if !is_this_pc(&settings.obs.host) {
                hidden.push(settings.obs.host.clone());
            }
            let address = settings.alerts.address.trim();
            hidden.push(address.to_owned());
            // The topic at its end is what keeps others out.
            hidden.extend(address.trim_end_matches('/').rsplit_once('/').map(|(_, topic)| topic.to_owned()));
            folders.extend(settings.folder.iter().chain(&settings.copy_folder));
        }
        for folder in folders {
            let full = std::path::absolute(folder).unwrap_or_else(|_| folder.clone());
            hidden.push(full.to_string_lossy().trim_end_matches(['/', '\\']).to_owned());
        }
        hidden
    }

    /// The take folders, and a note when one of them is not known.
    fn roots(&self, loaded: &Loaded) -> Result<(Vec<Root>, Option<&'static str>), String> {
        let settings = loaded.settings.as_ref();
        // A settings file that is there but not read holds values that nothing could hide, also with --takes.
        if settings.is_none() && loaded.state != "missing" {
            return Err(format!(
                "the settings file is {}: what to hide is not known, so no take is shown; mend or remove the file",
                loaded.state
            ));
        }
        let copy = settings.and_then(|settings| settings.copy_folder.as_ref());
        let mut roots: Vec<Root> = Vec::new();
        let mut add = |path: &PathBuf, copy: bool| {
            if !roots.iter().any(|root| root.path == *path) {
                roots.push(Root { path: path.clone(), copy });
            }
        };
        if !self.takes.is_empty() {
            for path in &self.takes {
                add(path, Some(path) == copy);
            }
            return Ok((roots, None));
        }
        let Some(settings) = settings else {
            return Err(format!("the settings file is {}: start the server with --takes <folder>", loaded.state));
        };
        if let Some(main) = &settings.folder {
            add(main, false);
        }
        if let Some(copy) = copy {
            add(copy, true);
        }
        if roots.is_empty() {
            return Err(NO_FOLDER.to_owned());
        }
        Ok((roots, settings.folder.is_none().then_some(NO_FOLDER)))
    }

    fn list_takes(&self, loaded: &Loaded, args: &Args) -> Result<Value, String> {
        let limit = args.number("limit", 20, 1, 100)? as usize;
        let after = match args.text("cursor")? {
            Some(cursor) => Some(parse_id(cursor).ok_or("cursor is not one that list_takes gave")?),
            None => None,
        };
        let (roots, note) = self.roots(loaded)?;
        let mut list = bounded(move || list(&roots, limit, after))?;
        if let Some(note) = note {
            list["note"] = json!(note);
        }
        Ok(list)
    }

    fn take_report(&self, loaded: &Loaded, args: &Args) -> Result<Value, String> {
        let (root, name) = args.text("take_id")?.and_then(parse_id).ok_or(NO_TAKE)?;
        let after = usize::try_from(args.number("after_event", 0, 0, u64::MAX)?).unwrap_or(usize::MAX);
        let limit = args.number("limit", 100, 1, 200)? as usize;
        let (roots, _) = self.roots(loaded)?;
        bounded(move || report(&roots, root, &name, after, limit))?
    }
}

/// `<number of the take folder>:<name of the take>`
fn parse_id(id: &str) -> Option<(usize, String)> {
    let (root, name) = id.split_once(':')?;
    Some((root.parse().ok()?, name.to_owned()))
}

/// A name of one file or folder, with nothing that leads elsewhere.
fn is_plain(name: &str) -> bool {
    Path::new(name).file_name() == Some(OsStr::new(name))
}

// Links are not followed: they could lead out of the take folders.
fn is_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|data| data.is_dir())
}

fn is_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|data| data.is_file())
}

/// Newest first: by the time in the name, then the name, then the folder it is in.
fn order(a: (usize, &str), b: (usize, &str)) -> Ordering {
    fn time(name: &str) -> &str {
        name.strip_prefix("Check ").unwrap_or(name)
    }
    time(b.1).cmp(time(a.1)).then_with(|| b.1.cmp(a.1)).then(a.0.cmp(&b.0))
}

fn list(roots: &[Root], limit: usize, after: Option<(usize, String)>) -> Value {
    let mut found: Vec<(usize, String)> = Vec::new();
    let mut missing = 0;
    for (n, root) in roots.iter().enumerate() {
        let Ok(entries) = fs::read_dir(&root.path) else {
            missing += 1;
            continue;
        };
        for entry in entries.flatten() {
            if is_dir(&entry.path())
                && is_file(&entry.path().join("take.txt"))
                && let Ok(name) = entry.file_name().into_string()
            {
                found.push((n, name));
            }
        }
    }
    if let Some((n, name)) = &after {
        found.retain(|(root, take)| order((*root, take), (*n, name)) == Ordering::Greater);
    }
    found.sort_by(|a, b| order((a.0, &a.1), (b.0, &b.1)));
    let more = found.len() > limit;
    found.truncate(limit);
    let next = found.last().filter(|_| more).map(|(n, name)| format!("{n}:{name}"));
    let takes: Vec<Value> = found
        .iter()
        .map(|(n, name)| {
            let (head, tail) = edges(&roots[*n].path.join(name).join("take.txt")).unwrap_or_default();
            let (head, tail) = (take_txt::parse(&head), take_txt::parse(&tail));
            json!({
                "take_id": format!("{n}:{name}"),
                "folder": name,
                "is_check": head.is_check,
                "copy": roots[*n].copy,
                "finished": tail.ended.is_some(),
                "failed_tracks": tail.failed_tracks,
                "lost_frames": tail.silence_frames,
            })
        })
        .collect();
    let mut list = json!({"takes": takes, "next_cursor": next});
    if missing > 0 {
        list["folders_not_found"] = json!(missing);
    }
    list
}

/// The start and the end of a file.
fn edges(path: &Path) -> io::Result<(String, String)> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    let mut piece = |from: u64| -> io::Result<String> {
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(from))?;
        (&mut file).take(EDGE).read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    Ok((piece(0)?, piece(length.saturating_sub(EDGE))?))
}

fn report(roots: &[Root], root: usize, name: &str, after: usize, limit: usize) -> Result<Value, String> {
    let root = roots.get(root).filter(|_| is_plain(name)).ok_or(NO_TAKE)?;
    let folder = root.path.join(name);
    let log = folder.join("take.txt");
    if !is_dir(&folder) || !is_file(&log) {
        return Err(NO_TAKE.to_owned());
    }
    let bytes = read_capped(&log, MAX_TAKE_TXT).map_err(|e| format!("take.txt cannot be read: {e}"))?;
    let bytes = bytes.ok_or("take.txt is larger than 2 MiB")?;
    let take = take_txt::parse(&String::from_utf8_lossy(&bytes));

    let total = take.events.len();
    let events: Vec<Value> = take
        .events
        .iter()
        .enumerate()
        .skip(after)
        .take(limit)
        .map(|(i, event)| json!({"n": i + 1, "at": event.at, "kind": event.kind, "text": event.text}))
        .collect();
    let shown = after.saturating_add(events.len());
    Ok(json!({
        "version": take.version,
        "is_check": take.is_check,
        "driver": take.driver,
        "started": take.started,
        "ended": take.ended,
        "reason": take.reason,
        "length": take.length,
        "sample_rate": take.sample_rate,
        "format": take.format,
        "buffer": take.buffer,
        "gaps": take.gaps,
        "silence_frames": take.silence_frames,
        "driver_lost": take.driver_lost,
        "buffer_lost": take.buffer_lost,
        "failed_tracks": take.failed_tracks,
        "tracks": tracks(&folder, &take),
        "events_total": total,
        "events": events,
        "next_after_event": (shown < total).then_some(shown),
        "conclusion": take.conclusion(),
    }))
}

fn tracks(folder: &Path, take: &TakeTxt) -> Vec<Value> {
    let listed = &take.tracks[..take.tracks.len().min(MAX_TRACKS)];
    let finished = take.ended.is_some();
    let looked: Vec<_> = listed.iter().map(|track| look_at(folder, &track.file, finished, take.sample_rate)).collect();
    let largest = looked.iter().filter_map(|(bytes, _)| *bytes).max().unwrap_or(0);
    listed
        .iter()
        .zip(looked)
        .map(|(track, (bytes, mut problem))| {
            // All tracks of a take have the same length.
            if problem.is_none() && largest > 64 << 10 && bytes.is_some_and(|bytes| bytes < largest / 2) {
                problem = Some("much smaller than the other files");
            }
            let mut value = json!({"input": track.input, "file": track.file, "bytes": bytes});
            if let Some(problem) = problem {
                value["problem"] = json!(problem);
            }
            value
        })
        .collect()
}

/// The size of a track and what can be seen to be wrong with it without reading the audio.
fn look_at(folder: &Path, file: &str, finished: bool, rate: Option<u32>) -> (Option<u64>, Option<&'static str>) {
    let lower = file.to_ascii_lowercase();
    let is_wav = lower.ends_with(".wav");
    if !is_plain(file) || !(is_wav || lower.ends_with(".mp3")) {
        return (None, Some("not the name of a track file"));
    }
    let path = folder.join(file);
    let Ok(data) = fs::symlink_metadata(&path) else { return (None, Some("missing")) };
    if !data.is_file() {
        return (None, Some("not a file"));
    }
    let bytes = data.len();
    let problem = match bytes {
        0 => Some("empty"),
        _ if is_wav => wav_problem(&path, bytes, finished, rate),
        _ => None,
    };
    (Some(bytes), problem)
}

fn wav_problem(path: &Path, bytes: u64, finished: bool, rate: Option<u32>) -> Option<&'static str> {
    let mut head = [0; wav::HEADER_LEN];
    if File::open(path).and_then(|mut file| file.read_exact(&mut head)).is_err() {
        return Some("too short for a WAV header, or not readable");
    }
    let number = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    // RF64 keeps the large size elsewhere.
    let data = match number(76) {
        u32::MAX => u64::from(number(28)) | u64::from(number(32)) << 32,
        size => u64::from(size),
    };
    if head != wav::header(rate.unwrap_or_else(|| number(60)), data) {
        return Some("the WAV header is damaged");
    }
    let samples_end = (wav::HEADER_LEN as u64).saturating_add(data);
    // While it is recorded, more audio follows what the header counts so far.
    let fits = if finished { bytes == samples_end.saturating_add(data & 1) } else { bytes >= samples_end };
    (!fits).then_some("the WAV header does not fit the size of the file")
}

fn settings_summary(loaded: &Loaded) -> Value {
    let Some(settings) = &loaded.settings else { return json!({"file": loaded.state}) };
    let ticked: Vec<usize> =
        settings.channels.iter().enumerate().filter(|(_, c)| c.ticked).map(|(i, _)| i + 1).collect();
    let renamed = settings
        .channels
        .iter()
        .enumerate()
        .filter(|(i, channel)| channel.name != ChannelSetting::default_for(*i).name)
        .count();
    let (folder_exists, folder_free) = folder_facts(settings.folder.clone());
    let (copy_exists, copy_free) = folder_facts(settings.copy_folder.clone());
    json!({
        "file": loaded.state,
        "driver": settings.driver,
        "format": settings.format,
        "bitrate": settings.bitrate,
        "ticked_inputs": ticked,
        "names_changed": renamed,
        "folder_set": settings.folder.is_some(),
        "folder_exists": folder_exists,
        "folder_free_gb": folder_free,
        "copy_folder_set": settings.copy_folder.is_some(),
        "copy_folder_exists": copy_exists,
        "copy_free_gb": copy_free,
        "obs": {
            "enabled": settings.obs.enabled,
            "host_is_local": is_this_pc(&settings.obs.host),
            "port": settings.obs.port,
            "password_set": !settings.obs.password.is_empty(),
        },
        "alerts": {
            "system": settings.alerts.system,
            "sound": settings.alerts.sound,
            "phone": settings.alerts.phone,
            "address_set": !settings.alerts.address.trim().is_empty(),
        },
    })
}

/// Whether the folder is there, and the free GB of its disk. Each folder has its own time limit.
fn folder_facts(folder: Option<PathBuf>) -> (Value, Value) {
    let Some(folder) = folder else { return (Value::Null, Value::Null) };
    match bounded(move || (folder.is_dir(), platform::disk_free(&folder))) {
        Ok((exists, free)) => (json!(exists), json!(free.map(|free| (free / 100_000_000) as f64 / 10.0))),
        Err(why) => (json!(why), Value::Null),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::protocol;

    const PASSWORD: &str = "invented-obs-password";
    const HOST: &str = "obs.invented.example";
    const TOPIC: &str = "invented-alert-topic";

    fn call(tools: &Tools, name: &str, args: Value) -> (Value, bool) {
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                             "params": {"name": name, "arguments": args}});
        let mut out = Vec::new();
        protocol::serve(tools, format!("{message}\n").as_bytes(), &mut out).unwrap();
        let reply: Value = serde_json::from_slice(&out).unwrap();
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        (serde_json::from_str(text).unwrap(), reply["result"]["isError"] == json!(true))
    }

    fn settings(main: &Path, copy: Option<&Path>) -> String {
        let copy = copy.map_or_else(String::new, |copy| format!("copy_folder = '{}'\n", copy.display()));
        format!(
            "driver = 'Invented Driver'\nfolder = '{}'\n{copy}format = 'wav'\n\
             [[channels]]\nticked = true\nname = 'Kick'\n\
             [obs]\nenabled = true\nhost = '{HOST}'\nport = 4455\npassword = '{PASSWORD}'\n\
             [alerts]\nphone = true\naddress = 'https://ntfy.invented.example/{TOPIC}'\n",
            main.display()
        )
    }

    /// A take folder with the given lines after `events:`.
    fn take(root: &Path, name: &str, tracks: &[&str], events: &str) -> PathBuf {
        let folder = root.join(name);
        fs::create_dir_all(&folder).unwrap();
        let what =
            if name.starts_with("Check ") { "this is a check before a recording, not a recording\n" } else { "" };
        let listing: String =
            tracks.iter().enumerate().map(|(i, file)| format!("  {file}  (input {})\n", i + 1)).collect();
        let text = format!(
            "ntj-tf5-multicoder 0.1.0 (abc1234)\n{what}started: 2026-01-02 10:00:00 +00:00\ndriver: Invented Driver\n\
             sample rate: 48000 Hz\nbuffer: 1024 frames\nformat: WAV, 24 bit\ntracks:\n{listing}events:\n{events}"
        );
        fs::write(folder.join("take.txt"), text).unwrap();
        folder
    }

    const END: &str = "ended: 2026-01-02 10:01:00 +00:00\nreason: stopped\nlength: 0:01:00.000 (2880000 frames)\n\
                       gaps: 1, 7 frames of silence (driver: 7 frames, full buffer: 0 frames)\nfailed tracks: 0\n";

    fn given(takes: &Path) -> Tools {
        Tools { settings: None, takes: vec![takes.to_owned()] }
    }

    #[test]
    fn settings_summary_says_what_is_set_and_no_secret() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, settings(dir.path(), None)).unwrap();
        let tools = Tools { settings: Some(path), takes: Vec::new() };
        let (summary, failed) = call(&tools, "settings_summary", json!({}));
        assert!(!failed);
        assert_eq!(summary["file"], "ok");
        assert_eq!(summary["format"], "wav");
        assert_eq!(summary["ticked_inputs"][0], 1);
        assert_eq!(summary["names_changed"], 1);
        assert_eq!((&summary["folder_set"], &summary["folder_exists"]), (&json!(true), &json!(true)));
        assert!(summary["folder_free_gb"].is_number());
        assert_eq!((&summary["copy_folder_set"], &summary["copy_folder_exists"]), (&json!(false), &Value::Null));
        assert_eq!(
            summary["obs"],
            json!({"enabled": true, "host_is_local": false, "port": 4455, "password_set": true})
        );
        assert_eq!(summary["alerts"]["address_set"], true);
        let shown = summary.to_string();
        for secret in [PASSWORD, HOST, TOPIC, "ntfy", &dir.path().display().to_string()] {
            assert!(!shown.contains(secret), "{secret} is in {shown}");
        }
    }

    #[test]
    fn a_damaged_settings_file_shows_its_line_and_stays_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let text = format!("driver = 'x'\n[obs]\npassword = \"{PASSWORD}\n");
        fs::write(&path, &text).unwrap();
        let tools = Tools { settings: Some(path.clone()), takes: Vec::new() };
        let (summary, failed) = call(&tools, "settings_summary", json!({}));
        assert!(!failed);
        assert_eq!(summary, json!({"file": "damaged (line 3)"}));
        let (error, failed) = call(&tools, "list_takes", json!({}));
        assert!(failed && error["error"].as_str().unwrap().contains("damaged (line 3)"), "{error}");
        assert!(!error.to_string().contains(PASSWORD));
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn with_a_damaged_settings_file_no_take_is_shown_even_from_a_given_folder() {
        let dir = tempfile::tempdir().unwrap();
        let takes = dir.path().join("takes");
        take(&takes, "t", &[], &format!("[0:00:01.000] {PASSWORD} at {HOST}\n{END}"));
        let path = dir.path().join("settings.toml");
        fs::write(&path, format!("[obs]\nhost = '{HOST}'\npassword = \"{PASSWORD}\n")).unwrap();
        let tools = Tools { settings: Some(path.clone()), takes: vec![takes.clone()] };
        for (tool, args) in [("list_takes", json!({})), ("take_report", json!({"take_id": "0:t"}))] {
            let (error, failed) = call(&tools, tool, args);
            assert!(failed && error["error"].as_str().unwrap().contains("damaged (line 3)"), "{tool}: {error}");
            for secret in [PASSWORD, HOST] {
                assert!(!error.to_string().contains(secret), "{error}");
            }
        }
        // A file that is too large is not read either.
        fs::write(&path, "#\n".repeat(1 << 20)).unwrap();
        let (error, failed) = call(&tools, "take_report", json!({"take_id": "0:t"}));
        assert!(failed && error["error"].as_str().unwrap().contains("not readable"), "{error}");
        // Without the file there is nothing to hide, and the given folder is read.
        fs::remove_file(&path).unwrap();
        let (list, failed) = call(&tools, "list_takes", json!({}));
        assert!(!failed, "{list}");
    }

    #[test]
    fn without_a_settings_file_the_defaults_are_shown_and_a_folder_is_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let tools = Tools { settings: Some(dir.path().join("none").join("settings.toml")), takes: Vec::new() };
        let (summary, _) = call(&tools, "settings_summary", json!({}));
        assert_eq!((&summary["file"], &summary["folder_set"]), (&json!("missing"), &json!(false)));
        let (error, failed) = call(&tools, "list_takes", json!({}));
        assert!(failed && error["error"].as_str().unwrap().contains("--takes"), "{error}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn takes_of_both_folders_come_newest_first_page_by_page() {
        let dir = tempfile::tempdir().unwrap();
        let [main, copy] = ["main", "copy"].map(|name| dir.path().join(name));
        take(&main, "2026-01-01 09-00-00", &[], END);
        take(&main, "2026-01-02 10-00-00", &[], END);
        take(&copy, "2026-01-02 10-00-00", &[], "");
        take(&main, "Check 2026-01-01 12-00-00", &[], END);
        fs::create_dir(main.join("2026-01-03 00-00-00")).unwrap();
        let path = dir.path().join("settings.toml");
        fs::write(&path, settings(&main, Some(&copy))).unwrap();
        let tools = Tools { settings: Some(path), takes: Vec::new() };

        let (first, failed) = call(&tools, "list_takes", json!({"limit": 2}));
        assert!(!failed, "{first}");
        assert_eq!(first["takes"][0]["take_id"], "0:2026-01-02 10-00-00");
        assert_eq!(first["takes"][1]["take_id"], "1:2026-01-02 10-00-00");
        assert_eq!((&first["takes"][0]["copy"], &first["takes"][1]["copy"]), (&json!(false), &json!(true)));
        assert_eq!((&first["takes"][0]["finished"], &first["takes"][1]["finished"]), (&json!(true), &json!(false)));
        assert_eq!(first["takes"][0]["lost_frames"], 7);
        assert_eq!(first["takes"][1]["lost_frames"], Value::Null);

        let (second, _) = call(&tools, "list_takes", json!({"limit": 2, "cursor": first["next_cursor"]}));
        let folders: Vec<_> = second["takes"].as_array().unwrap().iter().map(|t| t["folder"].clone()).collect();
        assert_eq!(folders, [json!("Check 2026-01-01 12-00-00"), json!("2026-01-01 09-00-00")]);
        assert_eq!(second["takes"][0]["is_check"], true);
        assert_eq!(second["next_cursor"], Value::Null);
    }

    #[test]
    fn a_page_of_takes_holds_at_most_100() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..101 {
            take(dir.path(), &format!("2026-01-01 09-00-00 ({})", n + 100), &[], "");
        }
        let (first, _) = call(&given(dir.path()), "list_takes", json!({"limit": 1000}));
        assert_eq!(first["takes"].as_array().unwrap().len(), 100);
        let (second, _) = call(&given(dir.path()), "list_takes", json!({"cursor": first["next_cursor"]}));
        assert_eq!(second["takes"].as_array().unwrap().len(), 1);
        assert_eq!(second["takes"][0]["folder"], "2026-01-01 09-00-00 (100)");
    }

    #[test]
    fn events_come_in_pages_and_a_page_is_capped() {
        let dir = tempfile::tempdir().unwrap();
        let events: String = (1..=4000).map(|n| format!("[0:00:00.000] event {n}\n")).collect();
        take(dir.path(), "t", &[], &(events + END));
        let page = |args| call(&given(dir.path()), "take_report", args).0;
        let first = page(json!({"take_id": "0:t"}));
        assert_eq!(first["events"].as_array().unwrap().len(), 100);
        assert_eq!((&first["events_total"], &first["next_after_event"]), (&json!(4000), &json!(100)));
        let second = page(json!({"take_id": "0:t", "after_event": first["next_after_event"]}));
        assert_eq!((&second["events"][0]["n"], &second["events"][0]["text"]), (&json!(101), &json!("event 101")));
        let capped = page(json!({"take_id": "0:t", "limit": 100_000}));
        assert_eq!(capped["events"].as_array().unwrap().len(), 200);
        let last = page(json!({"take_id": "0:t", "after_event": 3999}));
        assert_eq!(last["events"].as_array().unwrap().len(), 1);
        assert_eq!(last["next_after_event"], Value::Null);
    }

    #[test]
    fn secrets_and_paths_do_not_leave_with_a_take() {
        let dir = tempfile::tempdir().unwrap();
        let events = format!(
            "[0:00:01.000] {PASSWORD} at {HOST} and {TOPIC}\n\
             [0:00:02.000] sent to https://ntfy.invented.example/{TOPIC} by someone@invented.example\n\
             [0:00:03.000] 01 a.wav failed: C:\\Users\\Invented Person\\x and {}/t/01 a.wav\n\
             [0:00:04.000] {}\n",
            dir.path().display(),
            "long ".repeat(400),
        );
        take(dir.path(), "t", &[], &events);
        let path = dir.path().join("settings.toml");
        fs::write(&path, settings(dir.path(), None)).unwrap();
        let tools = Tools { settings: Some(path), takes: Vec::new() };
        let (report, failed) = call(&tools, "take_report", json!({"take_id": "0:t"}));
        assert!(!failed, "{report}");
        let shown = report.to_string();
        let folder = dir.path().display().to_string();
        for secret in [PASSWORD, HOST, TOPIC, "someone@", "Invented Person", &folder] {
            assert!(!shown.contains(secret), "{secret} is in {shown}");
        }
        assert!(report["events"][3]["text"].as_str().unwrap().ends_with(" [cut]"));
    }

    #[test]
    fn nothing_outside_the_take_folders_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let takes = dir.path().join("takes");
        take(dir.path(), "outside", &[], END);
        take(&takes, "inside", &["../../outside/take.txt", "..\\x.wav", "notes.txt"], END);
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("outside"), takes.join("link")).unwrap();
        let tools = given(&takes);
        let outside = dir.path().join("outside").display().to_string();
        for id in ["0:../outside", "0:..", "0:.", "0:", &format!("0:{outside}"), "1:inside", "0:link", "inside"] {
            let (error, failed) = call(&tools, "take_report", json!({"take_id": id}));
            assert!(failed && error["error"] == NO_TAKE, "{id}: {error}");
        }
        let (list, _) = call(&tools, "list_takes", json!({}));
        assert_eq!(list["takes"].as_array().unwrap().len(), 1, "{list}");
        let (report, _) = call(&tools, "take_report", json!({"take_id": "0:inside"}));
        for track in report["tracks"].as_array().unwrap() {
            assert_eq!(track["bytes"], Value::Null, "{track}");
        }
        assert_eq!(report["tracks"][0]["problem"], "not the name of a track file");
        assert_eq!(report["tracks"][2]["problem"], "not the name of a track file");
    }

    #[test]
    fn what_is_wrong_with_the_files_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let names = ["1.wav", "2.wav", "3.wav", "4.wav", "5.mp3", "6.mp3", "7.mp3"];
        let folder = take(dir.path(), "t", &names, END);
        let good = [&wav::header(48_000, 300_000)[..], &[0; 300_000]].concat();
        fs::write(folder.join("1.wav"), &good).unwrap();
        fs::write(folder.join("2.wav"), &good[..200_000]).unwrap();
        fs::write(folder.join("3.wav"), vec![0; 300_080]).unwrap();
        fs::write(folder.join("4.wav"), [0; 8]).unwrap();
        fs::write(folder.join("5.mp3"), []).unwrap();
        fs::write(folder.join("6.mp3"), [0; 1000]).unwrap();
        let (report, _) = call(&given(dir.path()), "take_report", json!({"take_id": "0:t"}));
        let problems: Vec<_> = report["tracks"].as_array().unwrap().iter().map(|t| t["problem"].clone()).collect();
        assert_eq!(
            problems,
            [
                Value::Null,
                json!("the WAV header does not fit the size of the file"),
                json!("the WAV header is damaged"),
                json!("too short for a WAV header, or not readable"),
                json!("empty"),
                json!("much smaller than the other files"),
                json!("missing"),
            ]
        );
        assert_eq!(report["tracks"][0]["bytes"], 300_080);
    }

    #[test]
    fn a_take_txt_that_is_too_large_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        take(dir.path(), "t", &[], &"x\n".repeat(1 << 21));
        let (error, failed) = call(&given(dir.path()), "take_report", json!({"take_id": "0:t"}));
        assert!(failed && error["error"] == "take.txt is larger than 2 MiB", "{error}");
    }
}
