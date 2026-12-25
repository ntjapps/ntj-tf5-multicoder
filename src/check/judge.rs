//! What the facts of a check mean. Pure, so that it is tested without a minute of waiting.

use std::cmp::Reverse;
use std::time::Duration;

use super::{Around, Grade, Point, Report, Seen};
use crate::disk::{Disk, same_folder};
use crate::engine::{CLIP, CheckFolder, CheckTake, MIN_FREE_TO_START, SILENCE};
use crate::obs::ObsState;
use crate::sink::TrackSpec;
use crate::source::TEST_SIGNAL;

/// The disks must have room for a service of this length.
pub const SERVICE: Duration = Duration::from_secs(3 * 3600);
/// A microphone that was used is louder than this, -50 dBFS; its preamp alone is not.
const USED: f32 = 0.003_162;
/// The rate of the device is measured with less care in a shorter time.
const RATE_NEEDS: Duration = Duration::from_secs(10);
const RATE_TOLERANCE: f64 = 0.025;
/// So much audio may wait for a disk, and so long may it take to finish the files.
const BEHIND: Duration = Duration::from_secs(2);
const FINISHING: Duration = Duration::from_secs(5);
/// From here on the disk is too slow for a recording. Half a minute is what the memory holds.
const FAR_BEHIND: Duration = Duration::from_secs(8);

type Verdict = (Grade, String);

pub fn judge(take: &CheckTake, seen: &Seen, around: &Around) -> Report {
    let mut points = Vec::new();
    let mut add = |title, (grade, text): Verdict| points.push(Point { grade, title, text });
    add("Mixer", mixer(take));
    add("Lost audio", lost(take));
    for copy in [false, true] {
        if copy && !has_copy(take) {
            continue;
        }
        let found = take.folders.iter().position(|folder| folder.copy == copy);
        let folder = found.map(|n| (&take.folders[n], seen.files.get(n).and_then(Option::as_ref)));
        let titles = match copy {
            false => ["Files", "Speed of the disk", "Space on the disk"],
            true => ["Files of the safety copy", "Speed of the second disk", "Space on the second disk"],
        };
        add(titles[0], files(take, folder));
        add(titles[1], speed(folder.map(|(folder, _)| folder)));
        add(titles[2], space(take, seen, usize::from(copy)));
    }
    add("Signal", signal(take));
    add("Level", level(take));
    add("Power", power(around));
    add("Sleep", sleep(take));
    add("Safety copy", copy(take, seen));
    if let Some(obs) = &around.obs {
        add("OBS", link(obs));
    }
    points.sort_by_key(|point| Reverse(point.grade));
    let kept = take.folders.iter().filter_map(|folder| folder.folder.clone()).collect();
    Report { points, kept, config: take.config.clone(), driver: take.driver.clone() }
}

fn has_copy(take: &CheckTake) -> bool {
    take.config.copy.as_ref().is_some_and(|copy| !same_folder(copy, &take.config.folder))
}

fn good(text: impl Into<String>) -> Verdict {
    (Grade::Good, text.into())
}

fn unknown(text: impl Into<String>) -> Verdict {
    (Grade::Unknown, text.into())
}

fn look(text: impl Into<String>) -> Verdict {
    (Grade::Look, text.into())
}

fn bad(text: impl Into<String>) -> Verdict {
    (Grade::Bad, text.into())
}

fn mixer(take: &CheckTake) -> Verdict {
    let driver = take.driver.as_deref().unwrap_or("no driver");
    let rate = take.sample_rate;
    if let Some(why) = &take.no_audio {
        return bad(format!("{driver}: {why}. Check that the mixer is on, and its USB cable."));
    }
    if driver == TEST_SIGNAL {
        return bad("This was the test signal, NOT the mixer. Choose the driver of the mixer.");
    }
    let measured = take.delivered as f64 / take.took.as_secs_f64().max(0.001);
    let off = (measured / f64::from(rate.max(1)) - 1.0).abs() > RATE_TOLERANCE;
    let real = take.real_rate.or((off && take.took >= RATE_NEEDS).then_some((measured / 100.0).round() as u32 * 100));
    match real {
        Some(real) => bad(format!(
            "{driver} runs at about {real} Hz but says {rate} Hz: check the sample rate of the mixer. Recordings would \
             have the wrong speed."
        )),
        None if take.delivered == 0 => unknown("Nothing was recorded."),
        None if take.took < RATE_NEEDS => {
            unknown(format!("{driver} delivers audio, but the check was too short to measure its sample rate."))
        }
        None => good(format!("{driver} delivers audio at {rate} Hz.")),
    }
}

fn lost(take: &CheckTake) -> Verdict {
    if take.lost > 0 {
        let seconds = take.lost as f64 / f64::from(take.sample_rate.max(1));
        bad(format!("{seconds:.2} s of audio were lost. Check the USB cable, use no hub, and close other programs."))
    } else if take.stumbled {
        look("The driver stumbled: a short piece of audio may be missing. Close other programs and check again.")
    } else if take.delivered == 0 {
        unknown("Nothing was recorded.")
    } else {
        good("None.")
    }
}

/// Up to three of them, for one line.
fn some<'a>(of: impl ExactSizeIterator<Item = &'a (String, String)>) -> String {
    let more = if of.len() > 3 { format!(" and {} more", of.len() - 3) } else { String::new() };
    let named: Vec<String> = of.take(3).map(|(file, why)| format!("{file} ({why})")).collect();
    named.join(", ") + &more
}

fn files(take: &CheckTake, folder: Option<(&CheckFolder, Option<&super::Lengths>)>) -> Verdict {
    let Some((folder, lengths)) = folder else {
        return match &take.not_written {
            Some(why) => bad(format!("Nothing could be written: {why}.")),
            None => unknown("Nothing was recorded."),
        };
    };
    if let Some(why) = folder.down.as_ref().or(take.not_written.as_ref()) {
        return bad(format!("Not everything was written: {why}. Use another disk or folder."));
    }
    if !folder.failed.is_empty() {
        return bad(format!("Not written: {}.", some(folder.failed.iter())));
    }
    let Some(lengths) = lengths else {
        return unknown("The files could not be read back: the disk does not answer.");
    };
    let broken: Vec<(String, String)> =
        lengths.iter().filter_map(|(file, length)| Some((file.clone(), length.clone().err()?))).collect();
    if !broken.is_empty() {
        return bad(format!("Cannot be read back: {}. Use another disk.", some(broken.iter())));
    }
    let tracks = take.config.tracks.len();
    if lengths.len() != tracks {
        return bad(format!("Only {} of {tracks} files are there.", lengths.len()));
    }
    if folder.frames == 0 {
        return unknown("Nothing was recorded.");
    }
    let wrong = lengths.iter().filter(|(_, length)| *length != Ok(folder.frames)).count();
    if wrong > 0 {
        return bad(format!("{wrong} of {tracks} files have the wrong length. Use another disk."));
    }
    let seconds = |frames: u64| frames as f64 / f64::from(take.sample_rate.max(1));
    if folder.frames != take.frames {
        let missing = seconds(take.frames.saturating_sub(folder.frames));
        return look(format!("The first {missing:.1} s are missing: the disk was asleep or is slow. Check again."));
    }
    if let Some(warning) = take.warnings.first() {
        return look(warning.clone());
    }
    good(format!("{tracks} files, all readable and {:.1} s long.", seconds(folder.frames)))
}

fn speed(folder: Option<&CheckFolder>) -> Verdict {
    let Some(folder) = folder.filter(|folder| folder.frames > 0) else {
        return unknown("Nothing was written.");
    };
    let behind = folder.behind.as_secs_f64();
    let Some(finishing) = folder.finishing.filter(|_| folder.down.is_none()) else {
        return bad("The disk did not keep up or stopped. Use another disk.");
    };
    if folder.behind >= FAR_BEHIND || finishing >= FAR_BEHIND {
        let most = behind.max(finishing.as_secs_f64());
        bad(format!("The disk is too slow: it was {most:.0} s behind. Use another disk."))
    } else if folder.behind >= BEHIND || finishing >= FINISHING {
        let most = behind.max(finishing.as_secs_f64());
        look(format!("The disk was {most:.0} s behind. Close other programs that use it, or use another disk."))
    } else {
        good(format!("It kept up: never more than {behind:.1} s behind."))
    }
}

fn space(take: &CheckTake, seen: &Seen, n: usize) -> Verdict {
    /// The engine ends a take below this.
    const RESERVE: u64 = 500 << 20;
    let Some(disk) = seen.disks[n] else { return unknown("The disk does not answer.") };
    if disk.unusable {
        return bad("Nothing can be written there. Is the disk plugged in?");
    }
    let Some(free) = disk.free else { return unknown("The system does not say how much is free.") };
    let config = &take.config;
    let rate = if take.sample_rate == 0 { 48_000 } else { take.sample_rate };
    let spec = TrackSpec { format: config.format, bitrate: config.bitrate, sample_rate: rate };
    let folders = if has_copy(take) && same_volume(&seen.disks) != Some(false) { 2 } else { 1 };
    let per_second = spec.bytes_per_second() * config.tracks.len() as u64 * folders;
    let left = free.saturating_sub(RESERVE).checked_div(per_second).unwrap_or_default();
    let room = format!("Room for {} h {:02} min", left / 3600, left / 60 % 60);
    if left < SERVICE.as_secs() || free < MIN_FREE_TO_START {
        bad(format!("{room}, too little for a service of 3 hours. Delete old recordings."))
    } else {
        good(format!("{room}."))
    }
}

fn same_volume(disks: &[Option<Disk>; 2]) -> Option<bool> {
    let [main, copy] = disks.map(|disk| disk.and_then(|disk| disk.volume));
    Some(main? == copy?)
}

/// The channels that this is true for, by number and name.
fn channels(take: &CheckTake, is: impl Fn(Option<f32>) -> bool) -> Vec<String> {
    let names = take.config.tracks.iter().zip(&take.peaks).filter(|(_, peak)| is(**peak)).map(|(track, _)| {
        let number = track.input + 1;
        match track.name.trim() {
            name if name.is_empty() || name == format!("CH {number:02}") => number.to_string(),
            name => format!("{number} {name}"),
        }
    });
    names.collect()
}

fn signal(take: &CheckTake) -> Verdict {
    if take.delivered == 0 {
        return unknown("Nothing was recorded.");
    }
    let missing = channels(take, |peak| peak.is_none());
    if !missing.is_empty() {
        return bad(format!("The mixer does not send these at all: {}. Untick them.", missing.join(", ")));
    }
    let silent = channels(take, |peak| peak.is_some_and(|peak| peak <= SILENCE));
    if silent.len() == take.peaks.len() {
        return bad("No channel has any signal. Check Direct Out and the input sources on the mixer.");
    }
    let mut found = Vec::new();
    if !silent.is_empty() {
        let what = "Check Direct Out and the input source on the mixer, or untick them.";
        found.push(format!("No signal at all: {}. {what}", silent.join(", ")));
    }
    let quiet = channels(take, |peak| peak.is_some_and(|peak| peak > SILENCE && peak < USED));
    if !quiet.is_empty() {
        let what = "Were they used? Check microphones, cables and gain.";
        found.push(format!("Hardly any signal: {}. {what}", quiet.join(", ")));
    }
    if found.is_empty() { good("Every ticked channel had a signal.") } else { look(found.join(" ")) }
}

fn level(take: &CheckTake) -> Verdict {
    if take.delivered == 0 || take.peaks.iter().all(Option::is_none) {
        return unknown("Nothing was recorded.");
    }
    let clipped = channels(take, |peak| peak.is_some_and(|peak| peak >= CLIP));
    match clipped.is_empty() {
        true => good("No channel was too loud."),
        false => look(format!("Too loud (clipped): {}. Turn down their gain on the mixer.", clipped.join(", "))),
    }
}

fn power(around: &Around) -> Verdict {
    match around.on_battery {
        Some(false) => good("The computer does not run on its battery."),
        Some(true) => look("The computer runs on its battery. Plug in the charger."),
        None => unknown("The system does not say whether the computer runs on its battery. Is the charger plugged in?"),
    }
}

fn sleep(take: &CheckTake) -> Verdict {
    match take.awake {
        Some(true) => good("The computer stays awake while it records."),
        Some(false) => look("The system does not let this program keep it awake. Turn off sleep in its settings."),
        None => unknown("Whether the computer stays awake is not known. Turn off sleep in its settings."),
    }
}

fn copy(take: &CheckTake, seen: &Seen) -> Verdict {
    if take.config.copy.is_none() {
        return good("Off, as set. Recordings are on one disk only.");
    }
    if !has_copy(take) {
        return look("Its folder is that of the recordings: NO copy is made. Choose another folder.");
    }
    match same_volume(&seen.disks) {
        Some(false) => good("On, to another disk."),
        Some(true) => look("Both folders are on the same disk. When it fails, both are lost. Choose another disk."),
        None => unknown("On, but whether it is on another disk is not known."),
    }
}

fn link(obs: &ObsState) -> Verdict {
    match obs {
        ObsState::Connected { recording: false } => good("Connected."),
        ObsState::Connected { recording: true } => look("OBS is recording already, and this program is not."),
        ObsState::Connecting => unknown("Not connected yet."),
        ObsState::Failed { reason } => look(format!("Not connected: {reason}. Start OBS, or press RECORD yourself.")),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::engine::{TakeConfig, Track};

    const RATE: u32 = 48_000;
    const FRAMES: u64 = 60 * RATE as u64;

    struct Facts {
        take: CheckTake,
        seen: Seen,
        around: Around,
    }

    /// A check with a safety copy in which nothing was wrong.
    fn facts() -> Facts {
        let tracks = [(0, "CH 01"), (4, "Pastor"), (6, " ")];
        let tracks = tracks.map(|(input, name)| Track { input, name: name.to_owned() }).to_vec();
        let folder = |copy: bool| CheckFolder {
            copy,
            folder: Some(PathBuf::from(if copy { "copy/check" } else { "main/check" })),
            files: ["1.mp3", "5.mp3", "7.mp3", "take.txt"].map(String::from).to_vec(),
            frames: FRAMES,
            whole: true,
            down: None,
            failed: Vec::new(),
            behind: Duration::from_millis(200),
            finishing: Some(Duration::from_millis(300)),
        };
        let config = TakeConfig {
            folder: PathBuf::from("main"),
            copy: Some(PathBuf::from("copy")),
            tracks,
            bitrate: 192,
            ..TakeConfig::default()
        };
        let take = CheckTake {
            config,
            length: Duration::from_secs(60),
            driver: Some("Yamaha TF".into()),
            no_audio: None,
            not_written: None,
            sample_rate: RATE,
            real_rate: None,
            delivered: FRAMES,
            took: Duration::from_millis(60_100),
            lost: 0,
            stumbled: false,
            peaks: vec![Some(0.5), Some(0.1), Some(0.01)],
            frames: FRAMES,
            folders: vec![folder(false), folder(true)],
            awake: Some(true),
            warnings: Vec::new(),
        };
        let lengths = || Some(["1.mp3", "5.mp3", "7.mp3"].map(|file| (file.to_owned(), Ok(FRAMES))).to_vec());
        let disk = |volume| Some(Disk { free: Some(50 << 30), volume: Some(volume), ..Disk::default() });
        let seen = Seen { disks: [disk(1), disk(2)], files: vec![lengths(), lengths()] };
        let around = Around { on_battery: Some(false), obs: Some(ObsState::Connected { recording: false }) };
        Facts { take, seen, around }
    }

    /// The points that are not good after `change`, as "grade title: text".
    fn after(change: impl FnOnce(&mut Facts)) -> Vec<String> {
        let mut facts = facts();
        change(&mut facts);
        let report = judge(&facts.take, &facts.seen, &facts.around);
        let points = report.points.iter().filter(|point| point.grade != Grade::Good);
        let found: Vec<String> =
            points.map(|point| format!("{} {}: {}", point.grade.word(), point.title, point.text)).collect();
        assert_eq!(report.overall() == Grade::Good, found.is_empty(), "all is only good when every point is");
        assert_eq!(report.headline() == "ALL GOOD", found.is_empty());
        found
    }

    /// Exactly one point is not good, and it says this.
    #[track_caller]
    fn one(expected: &str, part: &str, change: impl FnOnce(&mut Facts)) {
        let found = after(change);
        assert!(matches!(&found[..], [one] if one.starts_with(expected) && one.contains(part)), "{found:#?}");
    }

    #[test]
    fn a_check_without_any_fault_is_good_with_and_without_a_copy_and_obs() {
        assert_eq!(after(|_| {}), [""; 0]);
        let mut facts = facts();
        facts.around.obs = None;
        facts.take.config.copy = None;
        facts.take.folders.pop();
        facts.seen = Seen { disks: [facts.seen.disks[0], None], files: vec![facts.seen.files.remove(0)] };
        let report = judge(&facts.take, &facts.seen, &facts.around);
        assert_eq!(report.overall(), Grade::Good, "{report:#?}");
        assert!(!report.points.iter().any(|point| point.title == "OBS" || point.title.contains("second")));
        assert!(report.points.iter().any(|point| point.text.contains("one disk only")));
    }

    #[test]
    fn the_mixer_must_deliver_all_audio_at_the_right_rate() {
        one("bad Mixer:", "the cable is out", |f| f.take.no_audio = Some("the cable is out".into()));
        one("bad Mixer:", "test signal", |f| f.take.driver = Some(TEST_SIGNAL.into()));
        one("bad Mixer:", "about 44100 Hz but says 48000", |f| f.take.delivered = 44_100 * 601 / 10);
        one("bad Mixer:", "about 44100 Hz", |f| f.take.real_rate = Some(44_100));
        one("unknown Mixer:", "too short", |f| f.take.took = Duration::from_secs(5));
        one("bad Lost audio:", "0.50 s", |f| f.take.lost = 24_000);
        one("look at this Lost audio:", "stumbled", |f| f.take.stumbled = true);
    }

    #[test]
    fn every_file_must_be_there_whole_and_readable_in_both_folders() {
        for (n, title) in ["Files:", "Files of the safety copy:"].into_iter().enumerate() {
            let bad = format!("bad {title}");
            let file = |f: &mut Facts, length| f.seen.files[n].as_mut().unwrap()[1].1 = length;
            one(&bad, "5.mp3 (cut off)", |f| file(f, Err("cut off".into())));
            one(&bad, "1 of 3 files have the wrong length", |f| file(f, Ok(FRAMES - 1)));
            one(&bad, "5.mp3 (broke)", |f| f.take.folders[n].failed.push(("5.mp3".into(), "broke".into())));
            one(&bad, "Only 2 of 3", |f| drop(f.seen.files[n].as_mut().unwrap().pop()));
            one(&format!("unknown {title}"), "read back", |f| f.seen.files[n] = None);
            // Also when all files agree with each other.
            one(&format!("look at this {title}"), "The first 2.0 s are missing", |f| {
                f.take.folders[n].frames -= 96_000;
                f.seen.files[n].iter_mut().flatten().for_each(|(_, length)| *length = Ok(FRAMES - 96_000));
            });
        }
        let found = after(|f| f.take.not_written = Some("the disk is nearly full".into()));
        assert!(found.len() == 2 && found.iter().all(|point| point.contains("the disk is nearly full")), "{found:?}");
        let found = after(|f| f.take.warnings.push("take.txt could not be created".into()));
        assert!(found[0].starts_with("look at this Files: take.txt"), "{found:?}");
    }

    #[test]
    fn a_disk_must_keep_up_and_have_room_for_a_service() {
        for (n, disk) in ["disk:", "second disk:"].into_iter().enumerate() {
            let seconds = |s| Duration::from_secs(s);
            let speed = |grade: &str| format!("{grade} Speed of the {disk}");
            let space = |grade: &str| format!("{grade} Space on the {disk}");
            one(&speed("look at this"), "2 s behind", |f| f.take.folders[n].behind = seconds(2));
            one(&speed("bad"), "9 s behind", |f| f.take.folders[n].behind = seconds(9));
            one(&speed("look at this"), "6 s behind", |f| f.take.folders[n].finishing = Some(seconds(6)));
            one(&speed("bad"), "did not keep up", |f| f.take.folders[n].finishing = None);
            let found = after(|f| f.take.folders[n].down = Some("the plug is out".into()));
            assert!(found.len() == 2 && found.iter().all(|point| point.starts_with("bad")), "{found:?}");

            let free = |f: &mut Facts, free| f.seen.disks[n].as_mut().unwrap().free = free;
            // Three tracks with 24 000 bytes per second for 3 hours, and what the engine leaves free.
            let needed = 3 * 24_000 * 10_800 + (500 << 20);
            assert_eq!(after(|f| free(f, Some(needed))), [""; 0]);
            one(&space("bad"), "Room for 2 h 59 min", |f| free(f, Some(needed - 1)));
            one(&space("unknown"), "does not say", |f| free(f, None));
            one(&space("bad"), "plugged in", |f| f.seen.disks[n].as_mut().unwrap().unusable = true);
        }
        let found = after(|f| f.seen.disks[1] = None);
        assert!(found.len() == 2 && found.iter().all(|point| point.starts_with("unknown")), "{found:?}");
    }

    #[test]
    fn the_worst_comes_first() {
        let mut facts = facts();
        facts.take.awake = Some(false);
        facts.around.obs = Some(ObsState::Connecting);
        facts.seen.disks[1].as_mut().unwrap().unusable = true;
        let report = judge(&facts.take, &facts.seen, &facts.around);
        let titles: Vec<&str> = report.points.iter().take(4).map(|point| point.title).collect();
        assert_eq!(titles, ["Space on the second disk", "Sleep", "OBS", "Mixer"]);
    }

    #[test]
    fn two_folders_on_one_disk_need_twice_the_room() {
        let found = after(|f| {
            let free = Some(3 * 24_000 * 10_800 * 3 / 2 + (500 << 20));
            f.seen.disks = [Some(Disk { free, volume: Some(1), ..Disk::default() }); 2];
        });
        assert_eq!(found.iter().filter(|point| point.contains("Room for 2 h 15 min")).count(), 2, "{found:?}");
        assert!(found.last().unwrap().contains("on the same disk"), "{found:?}");
    }

    #[test]
    fn channels_are_named_when_they_were_silent_or_too_loud() {
        let silent = "look at this Signal:";
        one(silent, "No signal at all: 1, 5 Pastor. ", |f| f.take.peaks[..2].fill(Some(0.0)));
        one(silent, "Hardly any signal: 7. ", |f| f.take.peaks[2] = Some(0.001));
        one("bad Signal:", "No channel has any signal", |f| f.take.peaks.fill(Some(0.0)));
        one("bad Signal:", "does not send these at all: 7", |f| f.take.peaks[2] = None);
        one("look at this Level:", "Too loud (clipped): 5 Pastor.", |f| f.take.peaks[1] = Some(1.0));
    }

    #[test]
    fn the_computer_and_obs_are_looked_at_and_what_is_not_known_is_said() {
        one("look at this Power:", "charger", |f| f.around.on_battery = Some(true));
        one("unknown Power:", "does not say", |f| f.around.on_battery = None);
        one("look at this Sleep:", "Turn off sleep", |f| f.take.awake = Some(false));
        one("unknown Sleep:", "not known", |f| f.take.awake = None);
        one("unknown Safety copy:", "not known", |f| f.seen.disks[1].as_mut().unwrap().volume = None);
        one("look at this OBS:", "wrong password", |f| {
            f.around.obs = Some(ObsState::Failed { reason: "wrong password".into() });
        });
        one("unknown OBS:", "Not connected yet", |f| f.around.obs = Some(ObsState::Connecting));
        one("look at this OBS:", "recording already", |f| f.around.obs = Some(ObsState::Connected { recording: true }));
        // A copy into the same folder is none.
        let found = after(|f| {
            f.take.config.copy = Some(PathBuf::from("main/"));
            f.take.folders.pop();
        });
        assert!(found.len() == 1 && found[0].contains("NO copy is made"), "{found:?}");
    }

    #[test]
    fn without_any_audio_nothing_is_called_good_that_was_not_seen() {
        let found = after(|f| {
            f.take.no_audio = Some("the device delivers no audio".into());
            (f.take.delivered, f.take.frames, f.take.sample_rate) = (0, 0, 0);
            (f.take.folders, f.seen.files) = (Vec::new(), Vec::new());
            f.take.peaks.fill(None);
            f.take.awake = None;
        });
        for title in
            ["Mixer", "Lost audio", "Files", "Files of the safety copy", "Speed of the disk", "Signal", "Level"]
        {
            assert!(found.iter().any(|point| point.contains(&format!(" {title}: "))), "{title}: {found:#?}");
        }
    }
}
