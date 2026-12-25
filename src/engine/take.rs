//! One take with its folders: the main one and, if wanted, a safety copy on a second disk. Neither waits for the other:
//! one that fails or does not answer is left behind, and tried again later in a new folder.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::destination::{DestShared, End, Job, Opening, Progress, delete};
use super::pump::Feed;
use super::queue::{Lane, Outlets};
use super::{CheckFolder, DiskState, DiskStatus, Origin, Parts, TakeConfig, TakeStatus, Timing};
use crate::disk::same_folder;
use crate::source::StreamInfo;

/// A take ends below this, or goes on without the disk.
const MIN_FREE_TO_GO_ON: u64 = 500_000_000;
/// For a folder that goes on after a pause.
pub(super) const MIN_FREE_TO_RESUME: u64 = 600_000_000;
/// The most that chunks waiting for the encoders may take up, in bytes: 40 s of a TF5.
const QUEUE_MEMORY: usize = 256 << 20;
/// A chunk is this long.
const CHUNK: Duration = Duration::from_millis(100);

/// Frames of the stream that were lost so far: by the driver, in the ring.
pub(super) type Losses = (u64, u64);

/// A folder that is written to.
struct Destination {
    folder: PathBuf,
    shared: Arc<DestShared>,
    lanes: Vec<Arc<Lane>>,
    tracks: usize,
    /// Without it the thread ends without last words.
    end: Option<Sender<End>>,
    thread: JoinHandle<()>,
    losses_before: Losses,
}

impl Destination {
    /// The last words of its `take.txt`. The folder is finished when the pump lets go of it.
    fn end(&self, reason: &str, losses: Losses) {
        let Some(end) = &self.end else { return };
        // Fails only when the thread is gone.
        let _ = end.send(End {
            reason: reason.to_owned(),
            driver_lost: losses.0.saturating_sub(self.losses_before.0),
            ring_lost: losses.1.saturating_sub(self.losses_before.1),
        });
    }

    fn all_failed(&self) -> bool {
        self.shared.all_failed(self.tracks)
    }

    fn waiting(&self) -> Duration {
        CHUNK * self.lanes.iter().map(|lane| lane.waiting()).max().unwrap_or(0) as u32
    }
}

/// A folder that nothing more is written to and that is finished on its own threads, unless its disk never answers.
pub(super) struct Left {
    parent: PathBuf,
    /// `None` when it was still being made.
    folder: Option<PathBuf>,
    lanes: Vec<Arc<Lane>>,
    thread: JoinHandle<()>,
    pub since: Instant,
    /// It is of a check: no recording is in it.
    pub check: bool,
    /// Its disk did not keep up. False when a check was broken off while all was well.
    pub hung: bool,
}

impl Left {
    pub fn finished(&self) -> bool {
        self.thread.is_finished()
    }

    /// The folder whose files are not finished.
    pub fn unfinished(&self) -> Option<&PathBuf> {
        self.folder.as_ref().filter(|_| !self.finished())
    }
}

enum State {
    Opening(Opening),
    Writing(Destination),
    Down,
}

/// What stands in the way of a folder.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Fault {
    Failed,
    Died,
    Full,
    TooSlow,
}

impl Fault {
    pub fn text(self) -> &'static str {
        match self {
            Fault::Failed => "every file failed",
            Fault::Died => "internal error in an encoder",
            Fault::Full => "the disk is nearly full",
            Fault::TooSlow => "the disk does not answer or is too slow",
        }
    }
}

struct Slot {
    copy: bool,
    /// The folder in which the folder of the take is made.
    parent: PathBuf,
    state: State,
    /// The folder of the take on this disk, the last one, and the files in it.
    folder: Option<PathBuf>,
    names: Vec<String>,
    /// Why it is not written to.
    reason: String,
    /// It was written to from the start of the take, without a break.
    whole: bool,
    fault: Option<Fault>,
    free: Option<u64>,
    volume: Option<u64>,
    min_free: u64,
    retry_at: Instant,
    pause: Duration,
    check: bool,
    /// Only for a check: the most audio that waited for this disk, what its files got, and how long they took to finish.
    behind: Duration,
    shared: Option<Arc<DestShared>>,
    finishing: Option<Duration>,
}

impl Slot {
    fn name(&self) -> &'static str {
        if self.copy { "safety copy" } else { "main folder" }
    }

    fn writing(&self) -> Option<&Destination> {
        if let State::Writing(dest) = &self.state { Some(dest) } else { None }
    }

    fn open(&mut self, config: &TakeConfig, info: &StreamInfo, parts: &Parts) {
        let job = Job {
            parent: self.parent.clone(),
            config: config.clone(),
            info: info.clone(),
            create: parts.create.clone(),
            disk_free: parts.disk_free.clone(),
            min_free: self.min_free,
            timing: parts.timing.clone(),
            check: self.check,
        };
        match Opening::new(job) {
            Ok(opening) => self.state = State::Opening(opening),
            Err(e) => self.down(e, &parts.timing),
        }
    }

    fn down(&mut self, reason: String, timing: &Timing) {
        self.state = State::Down;
        self.reason = reason;
        self.whole = false;
        self.retry_at = Instant::now() + self.pause;
        self.pause = (self.pause * 2).min(timing.resume_max);
    }

    /// True when the folder is there now.
    fn settle(&mut self, outlets: &Outlets, losses: Losses, timing: &Timing) -> bool {
        let State::Opening(opening) = &self.state else { return false };
        match opening.answer() {
            None => false,
            Some(Err(e)) => {
                self.down(e, timing);
                false
            }
            Some(Ok(ready)) => {
                let State::Opening(opening) = std::mem::replace(&mut self.state, State::Down) else { return false };
                self.folder = Some(ready.folder.clone());
                self.names = ready.names;
                self.shared = Some(ready.outlet.shared.clone());
                self.free = ready.free;
                self.volume = ready.volume;
                self.min_free = MIN_FREE_TO_RESUME;
                self.fault = None;
                self.state = State::Writing(Destination {
                    folder: ready.folder,
                    shared: ready.outlet.shared.clone(),
                    lanes: ready.outlet.lanes.clone(),
                    tracks: ready.outlet.tracks,
                    end: Some(opening.end),
                    thread: opening.thread,
                    losses_before: losses,
                });
                outlets.add(ready.outlet);
                true
            }
        }
    }

    /// Takes the running folder away; its files are finished on their own threads.
    fn leave(&mut self) -> Option<Left> {
        let (folder, lanes, thread) = match std::mem::replace(&mut self.state, State::Down) {
            State::Writing(dest) => (Some(dest.folder), dest.lanes, dest.thread),
            State::Opening(opening) => (None, Vec::new(), opening.thread),
            State::Down => return None,
        };
        let (parent, since) = (self.parent.clone(), Instant::now());
        Some(Left { parent, folder, lanes, thread, since, check: self.check, hung: true })
    }

    fn find_fault(&self) -> Option<Fault> {
        let dest = self.writing()?;
        if dest.shared.given_up() {
            Some(Fault::TooSlow)
        } else if dest.all_failed() {
            Some(Fault::Failed)
        } else if dest.lanes.iter().any(|lane| lane.died()) {
            Some(Fault::Died)
        } else if self.free.is_some_and(|free| free < MIN_FREE_TO_GO_ON) {
            Some(Fault::Full)
        } else {
            None
        }
    }
}

pub(super) struct Take {
    pub config: TakeConfig,
    pub origin: Origin,
    /// It goes on for one that was cut off.
    pub resumed: bool,
    pub progress: Arc<Progress>,
    /// The first folder of the take.
    folder: PathBuf,
    tracks: usize,
    slots: Vec<Slot>,
    outlets: Arc<Outlets>,
    info: StreamInfo,
    losses_before: Losses,
    timing: Timing,
}

fn busy(left: &[Left], parent: &Path) -> bool {
    left.iter().any(|l| l.parent == parent && l.hung && !l.finished())
}

/// A take, or a check, whose folders are being made.
pub(super) struct Beginning {
    config: TakeConfig,
    origin: Origin,
    info: StreamInfo,
    outlets: Arc<Outlets>,
    slots: Vec<Slot>,
    since: Instant,
    timing: Timing,
}

impl Beginning {
    /// Returns at once.
    pub fn new(
        config: TakeConfig,
        origin: Origin,
        info: &StreamInfo,
        parts: &Parts,
        min_free: u64,
        left: &[Left],
        check: bool,
    ) -> Result<Self, String> {
        if config.tracks.is_empty() {
            return Err("no input is ticked".into());
        }
        let copy = config.copy.clone().filter(|copy| !same_folder(copy, &config.folder));
        let folders: Vec<PathBuf> = [Some(config.folder.clone()), copy].into_iter().flatten().collect();
        let two = folders.len() > 1;
        // A disk that is stuck for a while costs memory, not audio.
        let chunk = info.inputs.len() * info.sample_rate as usize / 10 * size_of::<i32>();
        let queue = parts.timing.queue.min((QUEUE_MEMORY / chunk.max(1)).max(20)).max(1);
        let held = left.iter().flat_map(|l| l.lanes.iter().cloned()).collect();
        let (outlets, since) = (Arc::new(Outlets::new(queue, held)), Instant::now());
        let mut slots: Vec<Slot> = (folders.into_iter().enumerate())
            .map(|(n, parent)| Slot {
                copy: n > 0,
                state: State::Down,
                folder: None,
                names: Vec::new(),
                reason: "the disk has not answered yet".into(),
                whole: true,
                fault: None,
                free: None,
                volume: None,
                min_free,
                retry_at: since,
                pause: parts.timing.resume_retry,
                parent,
                check,
                behind: Duration::ZERO,
                shared: None,
                finishing: None,
            })
            .collect();
        let wait = slots.iter().all(|slot| busy(left, &slot.parent));
        for slot in &mut slots {
            // Its disk still has to finish what it got before, and the other one is free.
            if two && !wait && busy(left, &slot.parent) {
                slot.whole = false;
            } else {
                slot.open(&config, info, parts);
            }
        }
        Ok(Self { config, origin, info: info.clone(), outlets, slots, since, timing: parts.timing.clone() })
    }

    /// One folder is enough to begin; the other gets a moment, so that both begin at the same sample.
    pub fn ready(&mut self) -> bool {
        for slot in &mut self.slots {
            slot.settle(&self.outlets, (0, 0), &self.timing);
        }
        let opening = self.slots.iter().any(|slot| matches!(slot.state, State::Opening(_)));
        let writing = self.slots.iter().any(|slot| slot.writing().is_some());
        !opening || (writing && self.since.elapsed() >= self.timing.together)
    }

    /// Call it when `ready`. The take ends when the pump lets go of the feed.
    pub fn finish(self) -> Result<(Take, Feed), String> {
        let Self { config, origin, info, outlets, mut slots, timing, .. } = self;
        let Some((folder, tracks)) =
            slots.iter().find_map(|slot| slot.writing().map(|dest| (dest.folder.clone(), dest.tracks)))
        else {
            let reasons =
                slots.into_iter().map(|s| if s.copy { format!("safety copy: {}", s.reason) } else { s.reason });
            return Err(reasons.collect::<Vec<_>>().join("; "));
        };
        for slot in &mut slots {
            slot.whole &= slot.writing().is_some();
        }
        let progress = Arc::new(Progress::new(info.sample_rate));
        let feed = Feed { outlets: outlets.clone(), take: progress.clone() };
        let take = Take {
            config,
            origin,
            resumed: false,
            progress,
            folder,
            tracks,
            slots,
            outlets,
            info,
            losses_before: (0, 0),
            timing,
        };
        Ok((take, feed))
    }

    /// The folders that get ready after all remove themselves, since nothing was written to them.
    pub fn abandon(mut self, left: &mut Vec<Left>) {
        let hung = self.since.elapsed() >= self.timing.together;
        left.extend(self.slots.iter_mut().filter_map(Slot::leave).map(|l| Left { hung, ..l }));
    }
}

impl Take {
    /// Creates the folders, the files and their threads.
    pub fn start(
        config: TakeConfig,
        origin: Origin,
        info: &StreamInfo,
        parts: &Parts,
        min_free: u64,
        left: &[Left],
    ) -> Result<(Take, Feed), String> {
        let mut beginning = Beginning::new(config, origin, info, parts, min_free, left, false)?;
        while !beginning.ready() {
            thread::sleep(Duration::from_millis(1));
        }
        beginning.finish()
    }

    /// Counts lost frames from here on.
    pub fn count_from(&mut self, losses: Losses) {
        self.losses_before = losses;
        for slot in &mut self.slots {
            if let State::Writing(dest) = &mut slot.state {
                dest.losses_before = losses;
            }
        }
    }

    /// Lost since the start of the take: by the driver, in the ring.
    pub fn lost(&self, losses: Losses) -> Losses {
        (losses.0.saturating_sub(self.losses_before.0), losses.1.saturating_sub(self.losses_before.1))
    }

    /// Adds an event to every `take.txt`.
    pub fn note(&self, event: &str) {
        for dest in self.slots.iter().filter_map(Slot::writing) {
            dest.shared.note(event);
        }
    }

    pub fn take_warning(&self) -> Option<String> {
        let mut last = None;
        for slot in &self.slots {
            if let Some(warning) = slot.writing().and_then(|dest| dest.shared.take_warning()) {
                last = Some(if self.slots.len() > 1 { format!("In the {}: {warning}", slot.name()) } else { warning });
            }
        }
        last
    }

    /// The folders that are written to, by their place in `set_free`.
    pub fn folders(&self) -> impl Iterator<Item = (usize, &Path)> {
        self.slots.iter().enumerate().filter(|(_, s)| s.writing().is_some()).map(|(n, s)| (n, s.parent.as_path()))
    }

    pub fn set_free(&mut self, slot: usize, folder: &Path, free: Option<u64>) {
        if let Some(slot) = self.slots.get_mut(slot).filter(|s| s.parent == folder && s.writing().is_some()) {
            slot.free = free;
        }
    }

    /// The least free space of the disks that are written to.
    pub fn free(&self) -> Option<u64> {
        self.slots.iter().filter(|slot| slot.writing().is_some()).filter_map(|slot| slot.free).min()
    }

    /// Every disk is full: it makes no sense to try again.
    pub fn all_full(&self) -> bool {
        self.slots.iter().all(|slot| slot.fault == Some(Fault::Full))
    }

    /// Leaves the folders behind that do not work while another one does, and tries them again. The fault is told when no
    /// folder is left: then the take is over.
    pub fn watch(
        &mut self,
        parts: &Parts,
        losses: Losses,
        left: &mut Vec<Left>,
        said: &mut Option<String>,
    ) -> Option<Fault> {
        let two = self.slots.len() > 1;
        for n in 0..self.slots.len() {
            let Some(fault) = self.slots[n].find_fault() else { continue };
            self.slots[n].fault = Some(fault);
            if fault != Fault::TooSlow {
                let alone = self.slots[n].writing().is_none_or(|dest| !self.outlets.remove(&dest.shared));
                if alone {
                    continue;
                }
            }
            self.drop_slot(n, fault, losses, left);
        }
        if let Some(fault) = self.slots.iter().find(|slot| slot.writing().is_some()).and_then(|slot| slot.fault) {
            return Some(fault);
        }
        for n in 0..self.slots.len() {
            let slot = &mut self.slots[n];
            let news = if slot.folder.is_some() { "goes on in a new folder" } else { "has started" };
            if slot.settle(&self.outlets, losses, &parts.timing) {
                let news = format!("The {} {news}.", slot.name());
                self.note(&news);
                *said = Some(news);
            } else if two
                // What a check says about a disk is about one folder.
                && !slot.check
                && matches!(slot.state, State::Down)
                && Instant::now() >= slot.retry_at
                // Its memory and its threads are still in use, and the disk is surely no better.
                && !busy(left, &slot.parent)
            {
                slot.open(&self.config, &self.info, parts);
            }
        }
        None
    }

    fn drop_slot(&mut self, n: usize, fault: Fault, losses: Losses, left: &mut Vec<Left>) {
        let slot = &mut self.slots[n];
        let Some(dest) = slot.writing() else { return };
        dest.end(&format!("{}; the recording goes on in the other folder", fault.text()), losses);
        // A FAT32 disk ends every file at 4 GB and is well otherwise.
        let at_once = fault == Fault::Failed && !slot.check && dest.shared.progress.elapsed() >= self.timing.healthy;
        let reason = match dest.shared.failed().into_iter().next() {
            Some((_, why)) if fault == Fault::Failed => format!("{}: {why}", fault.text()),
            _ => fault.text().to_owned(),
        };
        left.extend(slot.leave());
        if at_once {
            slot.pause = self.timing.resume_retry;
        }
        slot.down(reason, &self.timing);
        if at_once {
            slot.retry_at = Instant::now();
        }
        let event = format!("the {} stopped: {}", slot.name(), slot.reason);
        self.note(&event);
    }

    /// The last words for every folder, before the pump is told to stop.
    pub fn end(&self, reason: &str, losses: Losses) {
        for dest in self.slots.iter().filter_map(Slot::writing) {
            dest.end(reason, losses);
        }
    }

    pub fn finished(&self) -> bool {
        self.slots.iter().filter_map(Slot::writing).all(|dest| dest.thread.is_finished())
    }

    /// The end of the take is in finished files on one disk, whatever becomes of the other. One that the pump gave up
    /// after the stop does not have the end.
    fn safe(&self) -> bool {
        let has_the_end = |dest: &Destination| !dest.shared.given_up() && !dest.all_failed();
        self.slots.iter().filter_map(Slot::writing).any(|dest| dest.thread.is_finished() && has_the_end(dest))
    }

    /// The disks while the files are finished. `since` is the end of the audio.
    pub fn disks_at_the_end(&self, since: Instant) -> Vec<DiskStatus> {
        let mut disks = self.status().disks;
        for (slot, disk) in self.slots.iter().zip(&mut disks) {
            let Some(dest) = slot.writing() else { continue };
            if dest.shared.given_up() {
                disk.state = DiskState::Down { reason: Fault::TooSlow.text().into() };
            } else if !dest.thread.is_finished() && since.elapsed() >= self.timing.stuck {
                disk.state = DiskState::Behind;
            }
        }
        disks
    }

    /// Waits for the files; `limit` is for a disk that does not answer when the other has everything.
    pub fn wait(&self, limit: Duration, mut meanwhile: impl FnMut()) {
        let mut safe_since = None;
        while !self.finished() {
            if self.safe() && safe_since.get_or_insert_with(Instant::now).elapsed() >= limit {
                return;
            }
            thread::sleep(Duration::from_millis(5));
            meanwhile();
        }
    }

    /// The state after `wait`. What is not finished goes to `left`.
    pub fn close(mut self, since: Instant, left: &mut Vec<Left>) -> TakeStatus {
        let mut status = self.status();
        for (slot, disk) in self.slots.iter_mut().zip(&mut status.disks) {
            if let Some(dest) = slot.writing() {
                let given_up = dest.shared.given_up();
                disk.state = if given_up {
                    DiskState::Down { reason: Fault::TooSlow.text().into() }
                } else {
                    DiskState::Writing
                };
                disk.whole &= !given_up;
            }
            let Some(remains) = slot.leave().filter(|l| !l.finished()) else { continue };
            if remains.folder.is_some() {
                disk.state = DiskState::Down { reason: "the disk does not answer, the files may be unfinished".into() };
                disk.whole = false;
            }
            left.push(Left { since, ..remains });
        }
        status
    }

    /// For a check: looks how far the disks are behind.
    pub fn sample(&mut self) {
        for slot in &mut self.slots {
            slot.behind = slot.behind.max(slot.writing().map(Destination::waiting).unwrap_or_default());
        }
    }

    /// For a check: true when the files are finished. `since` is the end of the audio.
    pub fn look_at_the_end(&mut self, since: Instant) -> bool {
        for slot in &mut self.slots {
            if slot.finishing.is_none() && slot.writing().is_some_and(|dest| dest.thread.is_finished()) {
                slot.finishing = Some(since.elapsed());
            }
        }
        self.finished()
    }

    /// The pump waits for no disk of this take any more.
    pub fn let_go(&self) {
        self.outlets.close();
    }

    /// The end of a check. What is not finished goes to `left`.
    pub fn check_over(mut self, since: Instant, left: &mut Vec<Left>) -> Vec<CheckFolder> {
        let folders = self.slots.iter_mut().map(|slot| {
            let down = match &slot.state {
                State::Down => Some(slot.reason.clone()),
                State::Opening(_) => Some(Fault::TooSlow.text().to_owned()),
                State::Writing(dest) if dest.shared.given_up() || slot.finishing.is_none() => {
                    Some(Fault::TooSlow.text().to_owned())
                }
                State::Writing(_) => None,
            };
            let shared = slot.shared.as_ref();
            let folder = CheckFolder {
                copy: slot.copy,
                folder: slot.folder.clone(),
                files: slot.names.clone(),
                frames: shared.map_or(0, |shared| shared.progress.frames.load(Ordering::Relaxed)),
                whole: slot.whole,
                down,
                failed: shared.map(|shared| shared.failed()).unwrap_or_default(),
                behind: slot.behind,
                finishing: slot.finishing,
            };
            left.extend(slot.leave().filter(|l| !l.finished()).map(|l| Left { since, ..l }));
            folder
        });
        folders.collect()
    }

    /// Breaks off a check and waits for nothing. Its files are deleted when their threads are done with them. `slow` says
    /// that they should have been finished by now.
    pub fn throw_away(mut self, slow: bool, left: &mut Vec<Left>) {
        self.let_go();
        for slot in &mut self.slots {
            let slow = slow || slot.writing().is_some_and(|dest| dest.waiting() >= self.timing.stuck);
            let gone = left.iter().position(|l| l.check && l.folder.is_some() && l.folder == slot.folder);
            let gone = gone.map(|n| left.remove(n));
            let remains = gone.or_else(|| slot.leave().map(|l| Left { hung: slow, ..l }));
            let Some(folder) = slot.folder.clone() else {
                // Still being made: it removes itself.
                left.extend(remains);
                continue;
            };
            let (lanes, thread, hung) =
                remains.map_or((Vec::new(), None, false), |l| (l.lanes, Some(l.thread), l.hung));
            lanes.iter().for_each(|lane| lane.clear());
            let (names, made) = (std::mem::take(&mut slot.names), folder.clone());
            let thread = thread::Builder::new().name("check files".into()).spawn(move || {
                // After a panic there is nothing left to wait for.
                let _ = thread.map(JoinHandle::join);
                // What cannot be deleted stays, in a folder that is called a check.
                let _ = delete(&made, &names);
            });
            if let Ok(thread) = thread {
                let (parent, since) = (slot.parent.clone(), Instant::now());
                left.push(Left { parent, folder: Some(folder), lanes, thread, since, check: true, hung });
            }
        }
    }

    pub fn status(&self) -> TakeStatus {
        let two = self.slots.len() > 1;
        let mut failed = Vec::new();
        let mut disks = Vec::new();
        // The files of a track have the same name in both folders.
        let mut nowhere: Option<Vec<String>> = None;
        for slot in &self.slots {
            let state = match slot.writing() {
                None => DiskState::Down { reason: slot.reason.clone() },
                Some(dest) => {
                    let failed_here = dest.shared.failed();
                    let is_here = |file: &String| failed_here.iter().any(|(f, _)| f == file);
                    nowhere = Some(match nowhere {
                        None => failed_here.iter().map(|(file, _)| file.clone()).collect(),
                        Some(files) => files.into_iter().filter(is_here).collect(),
                    });
                    failed.extend(failed_here.into_iter().map(|(file, why)| match two {
                        true => (format!("{}: {file}", slot.name()), why),
                        false => (file, why),
                    }));
                    if two && dest.waiting() >= self.timing.stuck { DiskState::Behind } else { DiskState::Writing }
                }
            };
            let (copy, whole, volume) = (slot.copy, slot.whole, slot.volume);
            disks.push(DiskStatus { copy, folder: slot.folder.clone(), state, whole, volume });
        }
        TakeStatus {
            folder: self.folder.clone(),
            origin: self.origin,
            elapsed: self.progress.elapsed(),
            tracks: self.tracks,
            failed,
            nowhere: nowhere.map_or(0, |files| files.len()),
            lost_frames: self.progress.lost.load(Ordering::Relaxed) + self.progress.missing.load(Ordering::Relaxed),
            gaps: self.progress.gaps.load(Ordering::Relaxed),
            disks,
        }
    }
}

impl Drop for Take {
    /// Also reached while the control thread unwinds: the files are finished before the program goes on.
    fn drop(&mut self) {
        for slot in &mut self.slots {
            if let State::Writing(dest) = &mut slot.state {
                dest.end = None;
            }
        }
        if self.slots.iter().any(|slot| slot.check) {
            return;
        }
        self.wait(self.timing.leave, || {});
    }
}
