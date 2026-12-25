//! Decides what is worth an alert, how bad it is, and in which words. Pure: it gets the state and the time.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::engine::{DeviceState, DiskState, Health, Status, TakeSummary, Writing};
use crate::sink::{Format, TrackSpec};
use crate::ui::seconds_left;

/// The first pause before a trouble that lasts is told again; it doubles every time.
const AGAIN: Duration = Duration::from_secs(5 * 60);
/// All must have been well for so long before that is said. It doubles every time, so that a loose plug does not send a
/// message a minute.
const CALM: Duration = Duration::from_secs(30);
const CALM_MAX: Duration = Duration::from_secs(10 * 60);
/// What happens in one moment counts as a trouble for so long.
const MOMENT: Duration = Duration::from_secs(10);
/// Without a recording for so long, everything before is forgotten.
const FORGET: Duration = Duration::from_secs(2);
const DISK_LOW: u64 = 30 * 60;
/// Without a window nobody can silence the tone, so it stops by itself.
const RING_WITHOUT_WINDOW: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Audio is lost, or will be in moments.
    Alarm,
    /// Something to look after soon.
    Notice,
    /// It is over.
    Well,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Message {
    pub level: Level,
    /// Only what happened: it may go through a server that others can read.
    pub text: &'static str,
}

impl Message {
    pub fn title(&self) -> &'static str {
        match self.level {
            Level::Alarm => "RECORDING PROBLEM",
            Level::Notice => "Recording: please look",
            Level::Well => "Recording",
        }
    }
}

/// What only the window knows. It is out of date when the window has failed; the format stays true.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// A start was asked for, and the engine has not shown it yet.
    pub starting: bool,
    /// OBS records and this program does not, which is not the user's doing.
    pub obs_alone: bool,
    /// No recorded channel has a signal, or none had one since the start.
    pub no_signal: bool,
    /// Some recorded channel has lost its signal.
    pub quiet: bool,
    pub format: Format,
    pub bitrate: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trouble {
    Died,
    Hangs,
    MixerGone,
    /// A take is wanted, the mixer is there, and it cannot be started.
    NotStarted,
    Ended,
    EndedDiskFull,
    /// It broke off and has gone on already.
    Interrupted,
    /// The take is over, but its files are not: nothing new is recorded, whoever ended it.
    Finishing,
    /// The other disk has the take, but nobody waits for this one any more.
    Unfinished,
    AudioLost,
    DiskStuck,
    NoFile,
    SomeFiles,
    /// All is recorded, but not all of it twice.
    OneDisk,
    NoSignal,
    ObsAlone,
    DiskLow,
    OnBattery,
    Quiet,
}

impl Trouble {
    fn message(self) -> Message {
        let (level, text) = match self {
            Self::Died => (
                Level::Alarm,
                "Nothing is recorded: the recorder stopped because of an error inside it. Restart the program.",
            ),
            Self::Hangs => (Level::Alarm, "The recorder does not answer. Audio may be lost."),
            Self::MixerGone => (Level::Alarm, "Nothing is recorded now: the mixer does not answer."),
            Self::NotStarted => (
                Level::Alarm,
                "Nothing is recorded now: the recording cannot be started. The program keeps trying. Check the disk.",
            ),
            Self::Ended => (Level::Alarm, "The recording has ended by itself. Nothing is recorded now."),
            Self::EndedDiskFull => (Level::Alarm, "The recording has ended: the disk is full."),
            Self::Interrupted => {
                (Level::Alarm, "The recording was interrupted for a moment. It goes on in a new folder.")
            }
            Self::Finishing => (
                Level::Notice,
                "Nothing is recorded now: the files are still being finished, because the disk is slow.",
            ),
            Self::Unfinished => (
                Level::Notice,
                "The files on one disk are not finished, because it does not answer. Use those in the other folder.",
            ),
            Self::AudioLost => (Level::Alarm, "Audio is being lost."),
            Self::DiskStuck => (Level::Alarm, "The disk does not answer. Audio will be lost in a few seconds."),
            Self::NoFile => (Level::Alarm, "Nothing is recorded now: no file can be written. Check the disk."),
            Self::SomeFiles => (Level::Alarm, "Some channels are not recorded any more. The others go on."),
            Self::OneDisk => {
                (Level::Notice, "Only one of the two disks still records everything. The recording goes on.")
            }
            Self::NoSignal => (Level::Alarm, "No channel has a signal. Check the mixer and its USB cable."),
            Self::ObsAlone => (Level::Alarm, "OBS is recording, but the recorder of the mixer is not."),
            Self::DiskLow => (Level::Notice, "The disk will be full in less than 30 minutes."),
            Self::OnBattery => (Level::Notice, "The computer runs on its battery. Plug in the charger."),
            Self::Quiet => (Level::Notice, "A channel has had no signal for a while. Is that right?"),
        };
        Message { level, text }
    }

    /// How long it must last before it is told.
    fn grace(self) -> Duration {
        Duration::from_secs(match self {
            Self::Hangs | Self::MixerGone | Self::NotStarted | Self::DiskStuck | Self::NoSignal | Self::DiskLow => 2,
            Self::OnBattery => 5,
            // A disk that sleeps may join a little later.
            Self::OneDisk => 10,
            // The window waits up to 5 s for the user, who may still be ticking channels.
            Self::ObsAlone => 10,
            Self::Finishing | Self::Unfinished => 15,
            // It was quiet for 30 s when the window said so.
            Self::Quiet => 60,
            // Audio is lost already.
            _ => 0,
        })
    }
}

/// A trouble that is there, or was not long ago.
struct Entry {
    trouble: Trouble,
    present: bool,
    /// When `present` last changed.
    since: Instant,
    told: Option<Instant>,
    /// From `told` to the next time.
    pause: Duration,
    silenced: bool,
}

impl Entry {
    fn confirmed(&self, now: Instant) -> bool {
        self.present && now.saturating_duration_since(self.since) >= self.trouble.grace()
    }
}

/// Follows the state of the recorder and says each thing once, and again after a while.
pub struct Watch {
    entries: Vec<Entry>,
    calm: Duration,
    /// Something was recorded or was to be, at the last look.
    wanted: bool,
    wanted_at: Option<Instant>,
    died: bool,
    last_take: Option<TakeSummary>,
    /// The take ended by itself, and nothing followed.
    ended: Option<Trouble>,
    /// The take ended by itself, and another one is to follow.
    broken: bool,
    interrupted: Option<Instant>,
    /// Folder and lost frames of the take, and when they last grew.
    lost: (PathBuf, u64),
    lost_at: Option<Instant>,
}

impl Default for Watch {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            calm: CALM,
            wanted: false,
            wanted_at: None,
            died: false,
            last_take: None,
            ended: None,
            broken: false,
            interrupted: None,
            lost: (PathBuf::new(), 0),
            lost_at: None,
        }
    }
}

impl Watch {
    /// To be called several times a second. Returns what is to be told now.
    pub fn look(&mut self, status: &Status, facts: &Facts, on_battery: bool, now: Instant) -> Vec<Message> {
        let found = self.find(status, facts, on_battery, now);
        for entry in &mut self.entries {
            let present = found.contains(&entry.trouble);
            if present != entry.present {
                (entry.present, entry.since) = (present, now);
            }
        }
        for trouble in found {
            if !self.entries.iter().any(|entry| entry.trouble == trouble) {
                self.entries.push(Entry {
                    trouble,
                    present: true,
                    since: now,
                    told: None,
                    pause: AGAIN,
                    silenced: false,
                });
            }
        }
        // Over before it was worth a word.
        self.entries.retain(|entry| entry.present || entry.told.is_some());

        let mut messages = Vec::new();
        for entry in self.entries.iter_mut().filter(|entry| entry.confirmed(now)) {
            match entry.told {
                Some(told) if now.saturating_duration_since(told) < entry.pause => continue,
                Some(_) => entry.pause *= 2,
                None => {}
            }
            entry.told = Some(now);
            entry.silenced = false;
            messages.push(entry.trouble.message());
        }

        let over = |entry: &Entry, calm| !entry.present && now.saturating_duration_since(entry.since) >= calm;
        if !self.entries.is_empty() && self.entries.iter().all(|entry| over(entry, self.calm)) && records(status) {
            self.entries.clear();
            self.calm = (self.calm * 2).min(CALM_MAX);
            messages.push(Message { level: Level::Well, text: "All is well again. The recording goes on." });
        }
        // The user has stopped it, and knows.
        if self.wanted_at.is_none_or(|at| now.saturating_duration_since(at) >= FORGET) {
            self.entries.retain(|entry| entry.present);
            if self.entries.is_empty() {
                self.calm = CALM;
            }
        }
        messages
    }

    /// The tone is wanted: an alarm lasts, and was not silenced since it was last told.
    pub fn ringing(&self, with_window: bool, now: Instant) -> bool {
        self.entries.iter().any(|entry| {
            let recent = entry.told.is_some_and(|told| now.saturating_duration_since(told) < RING_WITHOUT_WINDOW);
            entry.told.is_some()
                && entry.confirmed(now)
                && entry.trouble.message().level == Level::Alarm
                && !entry.silenced
                && (with_window || recent)
        })
    }

    /// Nothing is wrong, and nothing was until just now.
    pub fn calm(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn silence(&mut self) {
        self.entries.iter_mut().filter(|entry| entry.present).for_each(|entry| entry.silenced = true);
    }

    /// The user has read that a recording ended by itself.
    pub fn seen(&mut self) {
        self.ended = None;
    }

    fn find(&mut self, status: &Status, facts: &Facts, on_battery: bool, now: Instant) -> Vec<Trouble> {
        let going = status.take.is_some() || status.waiting.is_some();
        let wanted = going || facts.starting;
        let dead = status.health == Health::Dead;
        self.died = dead && (self.died || self.wanted);
        self.wanted = wanted;
        if wanted {
            self.wanted_at = Some(now);
        }
        self.follow_takes(status, now);

        let mut found = Vec::new();
        if self.died {
            found.push(Trouble::Died);
        } else if !wanted {
            // The end that nobody asked for says more than OBS, which may still be recording.
            found.extend(self.ended.or(facts.obs_alone.then_some(Trouble::ObsAlone)));
        } else if status.health == Health::Silent {
            found.push(Trouble::Hangs);
        } else if going && !matches!(status.device, DeviceState::Running(_)) {
            found.push(Trouble::MixerGone);
        } else if status.waiting.is_some() {
            found.push(Trouble::NotStarted);
        } else if status.finishing {
            found.push(Trouble::Finishing);
        } else if records(status) {
            found.extend(self.find_in_take(status, facts, now));
        }
        // While a take runs, that disk is not written to either, which says enough.
        if !status.unfinished.is_empty() && !found.contains(&Trouble::OneDisk) {
            found.push(Trouble::Unfinished);
        }
        if wanted && on_battery {
            found.push(Trouble::OnBattery);
        }
        found
    }

    /// Notices how takes end and go on.
    fn follow_takes(&mut self, status: &Status, now: Instant) {
        if status.last_take != self.last_take {
            self.last_take.clone_from(&status.last_take);
            (self.ended, self.broken) = (None, false);
            if let Some(last) = self.last_take.as_ref().filter(|last| !last.expected) {
                if status.take.is_some() || status.waiting.is_some() {
                    self.broken = true;
                } else {
                    let full = last.reason.starts_with("the disk is nearly full");
                    self.ended = Some(if full { Trouble::EndedDiskFull } else { Trouble::Ended });
                }
            }
        }
        if records(status) {
            self.ended = None;
            // A longer interruption was told while it lasted.
            let told = |entry: &Entry| matches!(entry.trouble, Trouble::MixerGone | Trouble::NotStarted);
            if std::mem::take(&mut self.broken) && !self.entries.iter().any(|e| told(e) && e.told.is_some()) {
                self.interrupted = Some(now);
            }
        } else if status.take.is_none() && status.waiting.is_none() {
            // The user did not want to wait.
            self.broken = false;
        }
        if let Some(take) = &status.take {
            if take.folder != self.lost.0 {
                self.lost = (take.folder.clone(), 0);
            }
            if take.lost_frames > self.lost.1 {
                self.lost.1 = take.lost_frames;
                self.lost_at = Some(now);
            }
        }
    }

    /// What can be wrong while a take runs.
    fn find_in_take(&self, status: &Status, facts: &Facts, now: Instant) -> Vec<Trouble> {
        let Some(take) = &status.take else { return Vec::new() };
        let just = |at: Option<Instant>| at.is_some_and(|at| now.saturating_duration_since(at) < MOMENT);
        let rate = match &status.device {
            DeviceState::Running(info) => info.sample_rate,
            _ => 48_000,
        };
        let spec = TrackSpec { format: facts.format, bitrate: facts.bitrate, sample_rate: rate };
        let left = status.disk_free.and_then(|free| seconds_left(free, take.tracks * take.folders_on_one_disk(), spec));
        let down = take.disks.iter().filter(|disk| matches!(disk.state, DiskState::Down { .. })).count();
        // A track that failed in both folders is listed twice, and no matter of one disk.
        let one_disk = take.disks.len() > 1 && (down == 1 || (down == 0 && take.failed.len() > 2 * take.nowhere));
        [
            (just(self.interrupted), Trouble::Interrupted),
            (just(self.lost_at) || status.writing == Writing::Losing, Trouble::AudioLost),
            (status.writing == Writing::Stalled, Trouble::DiskStuck),
            (take.nowhere > 0 && take.nowhere >= take.tracks, Trouble::NoFile),
            (take.nowhere > 0 && take.nowhere < take.tracks, Trouble::SomeFiles),
            (one_disk, Trouble::OneDisk),
            (facts.no_signal, Trouble::NoSignal),
            (left.is_some_and(|left| left < DISK_LOW), Trouble::DiskLow),
            (facts.quiet && !facts.no_signal, Trouble::Quiet),
        ]
        .into_iter()
        .filter_map(|(there, trouble)| there.then_some(trouble))
        .collect()
    }
}

/// A take runs, and its files are not being finished yet.
fn records(status: &Status) -> bool {
    status.take.is_some() && !status.finishing && status.health == Health::Working
}
