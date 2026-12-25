//! What a check before the service has found. The engine records it (`Command::Check`), a thread here reads the files
//! back, and `judge` says what all of it means.

mod files;
mod judge;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

pub use judge::{SERVICE, judge};

use crate::disk::Disk;
use crate::engine::{CheckFolder, CheckTake, TakeConfig};
use crate::free_space::Ask;
use crate::obs::ObsState;

/// The length of a check: long enough to use every microphone once.
pub const LENGTH: Duration = Duration::from_secs(60);
/// Said at the start of a check.
pub const WHAT_TO_DO: &str = "Have every microphone used once now.";
/// A disk that does not answer is not waited for any longer.
const READING: Duration = Duration::from_secs(60);

/// From good to bad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Grade {
    Good,
    /// It could not be checked.
    Unknown,
    Look,
    Bad,
}

impl Grade {
    pub fn word(self) -> &'static str {
        match self {
            Grade::Good => "good",
            Grade::Unknown => "unknown",
            Grade::Look => "look at this",
            Grade::Bad => "bad",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Point {
    pub grade: Grade,
    pub title: &'static str,
    /// What was found, and what to do about it.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The worst first.
    pub points: Vec<Point>,
    /// The folders of the check that were not deleted.
    pub kept: Vec<PathBuf>,
    /// What was checked.
    pub config: TakeConfig,
    pub driver: Option<String>,
}

impl Report {
    /// The worst grade counts. Without any point nothing is known.
    pub fn overall(&self) -> Grade {
        self.points.iter().map(|point| point.grade).max().unwrap_or(Grade::Unknown)
    }

    pub fn headline(&self) -> &'static str {
        match self.overall() {
            Grade::Good => "ALL GOOD",
            Grade::Unknown => "NOT EVERYTHING COULD BE CHECKED",
            Grade::Look => "LOOK AT THIS",
            Grade::Bad => "NOT GOOD",
        }
    }
}

/// What the owner of the recorder knows when the check is over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Around {
    pub on_battery: Option<bool>,
    /// `None` when the link is off.
    pub obs: Option<ObsState>,
}

/// File name, and its length in samples or what is wrong with it.
type Lengths = Vec<(String, Result<u64, String>)>;

/// What was found on the disks after the check.
#[derive(Debug, Clone, Default)]
pub struct Seen {
    /// The disk of the main folder and that of the safety copy. `None` when it did not answer.
    pub disks: [Option<Disk>; 2],
    /// The files of each folder of the check. `None` when they were not read.
    pub files: Vec<Option<Lengths>>,
}

/// Reads the files on a thread of its own. Dropping it breaks that off and deletes them: a take does not wait for it.
pub struct Checker {
    report: Receiver<Report>,
    unwanted: Arc<AtomicBool>,
}

impl Checker {
    pub fn start(take: Arc<CheckTake>, around: Around, look: Ask<Disk>) -> Self {
        // Without room in between: `send` waits until the report is taken, and fails when it never will be.
        let (send, report) = sync_channel(0);
        let unwanted = Arc::new(AtomicBool::new(false));
        let flag = unwanted.clone();
        // When it cannot start, `answer` finds nobody at the other end.
        let _ = thread::Builder::new().name("check".into()).spawn(move || {
            let seen = see(&take, &look, &flag);
            let mut report = judge(&take, &seen, &around);
            let good = report.overall() == Grade::Good;
            if good {
                report.kept = delete(&take.folders);
            }
            // Nobody waits for it any more.
            if send.send(report).is_err() && !good {
                delete(&take.folders);
            }
        });
        Self { report, unwanted }
    }

    /// The report, once.
    pub fn answer(&self) -> Option<Report> {
        match self.report.try_recv() {
            Ok(report) => Some(report),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Report {
                points: vec![Point {
                    grade: Grade::Bad,
                    title: "Check",
                    text: "The check failed because of an error inside the program. Do it again.".to_owned(),
                }],
                kept: Vec::new(),
                config: TakeConfig::default(),
                driver: None,
            }),
        }
    }
}

impl Drop for Checker {
    fn drop(&mut self) {
        self.unwanted.store(true, Ordering::Relaxed);
    }
}

/// Deletes the files that the check made and that are finished. Returns the folders that are still there.
fn delete(folders: &[CheckFolder]) -> Vec<PathBuf> {
    let stays = |folder: &&CheckFolder| folder.finishing.is_none() || folder.delete().is_err();
    folders.iter().filter(stays).filter_map(|folder| folder.folder.clone()).collect()
}

fn see(take: &Arc<CheckTake>, look: &Ask<Disk>, unwanted: &Arc<AtomicBool>) -> Seen {
    let until = Instant::now() + READING;
    // Every disk is asked on a thread of its own: one may hang.
    let disks = [Some(&take.config.folder), take.config.copy.as_ref()].map(|folder| {
        let (look, folder) = (look.clone(), folder?.clone());
        Some(ask(move || look(&folder)))
    });
    let files: Vec<_> = (0..take.folders.len())
        .map(|n| {
            let (take, unwanted) = (take.clone(), unwanted.clone());
            // Files that are not finished may hang.
            take.folders[n].finishing?;
            Some(ask(move || read(&take.folders[n], take.sample_rate, &unwanted)))
        })
        .collect();
    Seen {
        disks: disks.map(|disk| wait(disk?, until)),
        files: files.into_iter().map(|files| wait(files?, until)).collect(),
    }
}

fn read(folder: &CheckFolder, sample_rate: u32, unwanted: &AtomicBool) -> Lengths {
    let Some(place) = &folder.folder else { return Vec::new() };
    let wanted = || !unwanted.load(Ordering::Relaxed);
    let length = |name: &String| {
        let path = place.join(name);
        if name == "take.txt" {
            // Only told of when it is not there.
            return std::fs::read(path).err().map(|e| (name.clone(), Err(e.to_string())));
        }
        Some((name.clone(), files::length(&path, sample_rate, &wanted)))
    };
    folder.files.iter().filter_map(length).collect()
}

fn ask<T: Send + 'static>(question: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (send, answer) = channel();
    // Fails only when nobody waits any more; without a thread the answer is that nothing is known.
    let _ = thread::Builder::new().name("check disk".into()).spawn(move || drop(send.send(question())));
    answer
}

fn wait<T>(answer: Receiver<T>, until: Instant) -> Option<T> {
    answer.recv_timeout(until.saturating_duration_since(Instant::now())).ok()
}
