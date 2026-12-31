//! What `take.txt` says, as `engine::destination` writes it. Everything in it is optional: the file of a take that is
//! still running, or of a program that stopped, ends early. A last line without its end is not read.

#[derive(Debug, Default, PartialEq, Eq)]
pub struct TakeTxt {
    pub version: Option<String>,
    pub is_check: bool,
    pub started: Option<String>,
    pub driver: Option<String>,
    pub sample_rate: Option<u32>,
    pub buffer: Option<u32>,
    pub format: Option<String>,
    pub tracks: Vec<Track>,
    pub events: Vec<Event>,
    pub given_up: bool,
    pub ended: Option<String>,
    pub reason: Option<String>,
    pub length: Option<String>,
    pub gaps: Option<u64>,
    pub silence_frames: Option<u64>,
    pub driver_lost: Option<u64>,
    pub buffer_lost: Option<u64>,
    pub failed_tracks: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Track {
    pub input: u32,
    pub file: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Event {
    /// Position in the take, `h:mm:ss.mmm`; a few lines have none.
    pub at: Option<String>,
    /// `lost`, `failed`, `end_missing` or `note`.
    pub kind: &'static str,
    pub text: String,
}

#[derive(PartialEq)]
enum Part {
    Header,
    Tracks,
    Events,
    End,
}

/// Also reads a piece from the start or from the end of the file.
pub fn parse(text: &str) -> TakeTxt {
    let mut take = TakeTxt::default();
    let mut part = Part::Header;
    for line in text.split_inclusive('\n').filter_map(|line| line.strip_suffix('\n')) {
        let line = line.trim_end_matches('\r');
        // Events begin with their time, so that this can only be the end.
        if let Some(ended) = line.strip_prefix("ended: ") {
            take.ended = Some(ended.to_owned());
            part = Part::End;
            continue;
        }
        match part {
            Part::Header if line == "tracks:" => part = Part::Tracks,
            Part::Header => header(&mut take, line),
            Part::Tracks if line == "events:" => part = Part::Events,
            Part::Tracks => take.tracks.extend(track(line)),
            Part::Events if !line.is_empty() => {
                take.given_up |= line.starts_with("this folder was given up");
                take.events.push(event(line));
            }
            Part::Events => {}
            Part::End => end(&mut take, line),
        }
    }
    take
}

fn header(take: &mut TakeTxt, line: &str) {
    let text = |prefix| line.strip_prefix(prefix).map(str::to_owned);
    let number = |prefix, unit| line.strip_prefix(prefix)?.strip_suffix(unit)?.parse().ok();
    if line == "this is a check before a recording, not a recording" {
        take.is_check = true;
    }
    take.version = text("ntj-tf5-multicoder ").or(take.version.take());
    take.started = text("started: ").or(take.started.take());
    take.driver = text("driver: ").or(take.driver.take());
    take.format = text("format: ").or(take.format.take());
    take.sample_rate = number("sample rate: ", " Hz").or(take.sample_rate);
    take.buffer = number("buffer: ", " frames").or(take.buffer);
}

/// `  01 Kick.mp3  (input 1, name of the device)`
fn track(line: &str) -> Option<Track> {
    let line = line.strip_prefix("  ").filter(|line| !line.starts_with(' '))?;
    let (file, input) = line.rsplit_once("  (input ")?;
    let digits = input.find(|c: char| !c.is_ascii_digit()).unwrap_or(input.len());
    Some(Track { input: input[..digits].parse().ok()?, file: file.to_owned() })
}

fn event(line: &str) -> Event {
    let timed = line.strip_prefix('[').and_then(|line| line.split_once("] "));
    let (at, text) = timed.map_or((None, line), |(at, text)| (Some(at.to_owned()), text));
    let kind = if text.starts_with("the end is missing") {
        "end_missing"
    } else if text.starts_with("lost ") {
        "lost"
    } else if text.contains(" failed: ") {
        "failed"
    } else {
        "note"
    };
    Event { at, kind, text: text.to_owned() }
}

fn end(take: &mut TakeTxt, line: &str) {
    if let Some(reason) = line.strip_prefix("reason: ") {
        take.reason = Some(reason.to_owned());
    } else if let Some(length) = line.strip_prefix("length: ") {
        take.length = Some(length.to_owned());
    } else if let Some(gaps) = line.strip_prefix("gaps: ") {
        let mut numbers = gaps.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok());
        take.gaps = numbers.next();
        take.silence_frames = numbers.next();
        take.driver_lost = numbers.next();
        take.buffer_lost = numbers.next();
    } else if let Some(failed) = line.strip_prefix("failed tracks: ") {
        take.failed_tracks = failed.parse().ok();
    }
}

impl TakeTxt {
    /// What the file says went wrong, in words.
    pub fn conclusion(&self) -> String {
        let has = |kind| self.events.iter().any(|event| event.kind == kind);
        let mut found = Vec::new();
        if self.ended.is_none() {
            found.push("no 'ended:' line: the take is still recording, or the program or the PC stopped".to_owned());
            if has("lost") {
                found.push("audio was lost: see the events".to_owned());
            }
            if has("failed") {
                found.push("something failed: see the events".to_owned());
            }
        }
        if self.buffer_lost.is_some_and(|frames| frames > 0) {
            found.push("audio was lost in the buffer of the program: this PC was too slow".to_owned());
        }
        if self.driver_lost.is_some_and(|frames| frames > 0) {
            found.push("the driver lost audio: look at USB and the driver".to_owned());
        }
        if self.given_up {
            found.push("this folder was given up: the disk did not answer or was too slow".to_owned());
        }
        if has("end_missing") {
            found.push("the end of the take is missing".to_owned());
        }
        if let Some(failed) = self.failed_tracks.filter(|&failed| failed > 0) {
            found.push(format!("{failed} tracks failed: see the events"));
        }
        if found.is_empty() {
            found.push("no loss and no failed track is recorded".to_owned());
        }
        found.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING: &str = "ntj-tf5-multicoder 0.1.0 (abc1234)\n\
        started: 2026-01-02 10:00:00 +00:00\n\
        driver: Invented Driver\n\
        sample rate: 48000 Hz\n\
        buffer: 1024 frames\n\
        format: MP3, 192 kbit/s\n\
        tracks:\n\
        \x20 01 Kick (in).mp3  (input 1, Test 1)\n\
        \x20   not flushed while recording: unsupported\n\
        \x20 05 CH 05.mp3  (input 5)\n\
        events:\n";

    #[test]
    fn a_whole_file_is_read() {
        let text = format!(
            "{RUNNING}[0:00:01.500] lost 480 frames (10 ms), 480 frames of silence written\n\
             [0:00:02.000] 05 CH 05.mp3 failed: disk full\n\
             the end is missing: 96 frames (2 ms) were lost\n\
             [0:00:03.000] started as soon as it was possible\n\
             ended: 2026-01-02 10:00:03 +00:00\n\
             reason: stopped\n\
             length: 0:00:03.000 (144000 frames)\n\
             gaps: 1, 480 frames of silence (driver: 480 frames, full buffer: 0 frames)\n\
             failed tracks: 1\n"
        );
        let take = parse(&text);
        assert_eq!(take.version.as_deref(), Some("0.1.0 (abc1234)"));
        assert_eq!(take.driver.as_deref(), Some("Invented Driver"));
        assert_eq!((take.sample_rate, take.buffer, take.is_check), (Some(48_000), Some(1024), false));
        let tracks: Vec<_> = take.tracks.iter().map(|t| (t.input, t.file.as_str())).collect();
        assert_eq!(tracks, [(1, "01 Kick (in).mp3"), (5, "05 CH 05.mp3")]);
        let kinds: Vec<_> = take.events.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, ["lost", "failed", "end_missing", "note"]);
        assert_eq!(take.events[0].at.as_deref(), Some("0:00:01.500"));
        assert_eq!(take.events[2].at, None);
        assert_eq!(take.length.as_deref(), Some("0:00:03.000 (144000 frames)"));
        assert_eq!((take.gaps, take.silence_frames), (Some(1), Some(480)));
        assert_eq!((take.driver_lost, take.buffer_lost, take.failed_tracks), (Some(480), Some(0), Some(1)));
        assert_eq!(
            take.conclusion(),
            "the driver lost audio: look at USB and the driver; the end of the take is missing; 1 tracks failed: see \
             the events"
        );
    }

    #[test]
    fn a_take_without_an_end_and_a_cut_line() {
        let text = format!("{RUNNING}[0:00:01.000] stumbled\n[0:00:02.000] lost 4");
        let take = parse(&text);
        assert_eq!(take.events.len(), 1);
        assert_eq!(take.ended, None);
        assert!(take.conclusion().starts_with("no 'ended:' line"), "{}", take.conclusion());
    }

    #[test]
    fn a_check_and_the_causes_in_the_conclusion() {
        let check = RUNNING.replace("started:", "this is a check before a recording, not a recording\nstarted:");
        let end = "ended: x\nreason: y\ngaps: 2, 9 frames of silence (driver: 0 frames, full buffer: 9 frames)\n";
        let take = parse(&format!(
            "{check}this folder was given up: the disk did not answer or was too slow. The files may end early\n{end}"
        ));
        assert!(take.is_check && take.given_up);
        assert!(take.conclusion().contains("this PC was too slow; this folder was given up"), "{}", take.conclusion());
        assert_eq!(parse(&format!("{RUNNING}ended: x\n")).conclusion(), "no loss and no failed track is recorded");
    }

    #[test]
    fn the_end_alone_is_read_from_the_tail_of_a_file() {
        let take = parse("cut line\n[0:00:01.000] stumbled\nended: x\nreason: y\nfailed tracks: 3\n");
        assert_eq!((take.ended.as_deref(), take.failed_tracks), (Some("x"), Some(3)));
    }
}
