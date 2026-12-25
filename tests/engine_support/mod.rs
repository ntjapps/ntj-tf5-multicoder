//! A device and files that do what a test asks of them.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use multicoder::capture::CaptureWriter;
use multicoder::engine::{Command, DeviceState, Engine, Origin, Parts, Status, TakeConfig, Timing, Track};
use multicoder::sink::{Format, TrackSink, TrackSpec};
use multicoder::source::{Source, SourceEvents, StreamInfo};

/// Order of the things that must happen in order.
pub type Journal = Arc<Mutex<Vec<String>>>;

pub const CHANNELS: usize = 4;

/// What sample `n` of input `channel` is.
pub fn sample(channel: usize, n: u64) -> i32 {
    ((channel as i32 + 1) << 24) + n as i32 + 1
}

pub struct DeviceControl {
    writer: Option<CaptureWriter>,
    /// Frames made so far, lost or not.
    pub frames: u64,
    pub opens: u32,
    pub fail_opens: u32,
    pub reopen: bool,
    /// While set, every tick reports that the count of samples leapt.
    pub leaps: bool,
    /// While set, closing the device does not return.
    pub hangs: bool,
    pub rate: u32,
}

#[derive(Clone)]
pub struct Device {
    pub control: Arc<Mutex<DeviceControl>>,
    journal: Journal,
}

impl Device {
    pub fn new(journal: &Journal) -> Self {
        let control = DeviceControl {
            writer: None,
            frames: 0,
            opens: 0,
            fail_opens: 0,
            reopen: false,
            leaps: false,
            hangs: false,
            rate: 48_000,
        };
        Self { control: Arc::new(Mutex::new(control)), journal: journal.clone() }
    }

    /// Delivers one block after `gap` frames that the driver lost. False if nothing is open or the block did not fit.
    pub fn push_after_gap(&self, frames: u64, gap: u64) -> bool {
        let mut control = self.control.lock().unwrap();
        let first = control.frames + gap;
        let block: Vec<i32> = (first..first + frames).flat_map(|n| (0..CHANNELS).map(move |c| sample(c, n))).collect();
        let Some(writer) = &mut control.writer else { return false };
        let dropped = writer.stats().overflow_frames.load(Ordering::Relaxed);
        writer.push(&block, gap);
        let fitted = writer.stats().overflow_frames.load(Ordering::Relaxed) == dropped;
        control.frames = first + frames;
        fitted
    }

    pub fn push(&self, frames: u64) -> bool {
        self.push_after_gap(frames, 0)
    }

    pub fn opens(&self) -> u32 {
        self.control.lock().unwrap().opens
    }
}

struct FakeSource {
    info: StreamInfo,
    device: Device,
}

impl Source for FakeSource {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn start(&mut self, writer: CaptureWriter) -> anyhow::Result<()> {
        self.device.control.lock().unwrap().writer = Some(writer);
        Ok(())
    }

    fn tick(&mut self) -> SourceEvents {
        let mut control = self.device.control.lock().unwrap();
        let reopen = std::mem::take(&mut control.reopen);
        SourceEvents { reopen, count_leapt: control.leaps, ..SourceEvents::default() }
    }

    fn open_control_panel(&mut self) -> anyhow::Result<()> {
        anyhow::bail!("no panel")
    }

    fn stop(&mut self) {
        while self.device.control.lock().unwrap().hangs {
            thread::sleep(Duration::from_millis(1));
        }
        self.device.control.lock().unwrap().writer = None;
        self.device.journal.lock().unwrap().push("source stopped".into());
    }
}

#[derive(Default)]
pub struct Recorded {
    pub samples: Vec<i32>,
    pub checkpoints: u32,
    pub finished: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Fault {
    Create,
    /// Writing fails once this many samples are in the file.
    WriteAfter(usize),
    PanicAfter(usize),
}

#[derive(Clone)]
pub struct Disk {
    pub files: Arc<Mutex<BTreeMap<PathBuf, Arc<Mutex<Recorded>>>>>,
    /// By the start of the file name.
    pub faults: Arc<Mutex<Vec<(String, Fault)>>>,
    /// While set, writing does not return.
    pub stuck: Arc<AtomicBool>,
    /// While set, writing and creating fail.
    pub gone: Arc<AtomicBool>,
    pub free: Arc<AtomicU64>,
    journal: Journal,
}

impl Disk {
    pub fn new(journal: &Journal) -> Self {
        Self {
            files: Arc::default(),
            faults: Arc::default(),
            stuck: Arc::default(),
            gone: Arc::default(),
            free: Arc::new(AtomicU64::new(100_000_000_000)),
            journal: journal.clone(),
        }
    }

    pub fn fault(&self, prefix: &str, fault: Fault) {
        self.faults.lock().unwrap().push((prefix.into(), fault));
    }

    pub fn file(&self, folder: &Path, name: &str) -> Arc<Mutex<Recorded>> {
        let files = self.files.lock().unwrap();
        let path = folder.join(name);
        files.get(&path).unwrap_or_else(|| panic!("no {path:?} in {:?}", files.keys())).clone()
    }

    pub fn samples(&self, folder: &Path, name: &str) -> Vec<i32> {
        self.file(folder, name).lock().unwrap().samples.clone()
    }

    pub fn create(&self, path: &Path, spec: TrackSpec) -> io::Result<Box<dyn TrackSink>> {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with(spec.extension()));
        let fault = self.faults.lock().unwrap().iter().find(|(p, _)| name.starts_with(p)).map(|(_, f)| *f);
        if fault == Some(Fault::Create) || self.gone.load(Ordering::SeqCst) {
            return Err(io::Error::other("cannot create"));
        }
        let file = File::create_new(path)?;
        let recorded = Arc::new(Mutex::new(Recorded::default()));
        self.files.lock().unwrap().insert(path.to_owned(), recorded.clone());
        Ok(Box::new(FakeSink { name, file, recorded, fault, disk: self.clone() }))
    }
}

struct FakeSink {
    name: String,
    file: File,
    recorded: Arc<Mutex<Recorded>>,
    fault: Option<Fault>,
    disk: Disk,
}

impl TrackSink for FakeSink {
    fn write(&mut self, samples: &[i32]) -> io::Result<()> {
        while self.disk.stuck.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(1));
        }
        if self.disk.gone.load(Ordering::SeqCst) {
            return Err(io::Error::other("the disk is gone"));
        }
        let length = self.recorded.lock().unwrap().samples.len();
        match self.fault {
            Some(Fault::WriteAfter(n)) if length >= n => return Err(io::Error::other("disk broke")),
            Some(Fault::PanicAfter(n)) if length >= n => panic!("sink broke"),
            _ => {}
        }
        self.recorded.lock().unwrap().samples.extend_from_slice(samples);
        Ok(())
    }

    fn checkpoint(&mut self) -> io::Result<()> {
        self.recorded.lock().unwrap().checkpoints += 1;
        Ok(())
    }

    fn sync_handle(&self) -> io::Result<File> {
        self.file.try_clone()
    }

    fn finish(self: Box<Self>) -> io::Result<()> {
        self.recorded.lock().unwrap().finished = true;
        self.disk.journal.lock().unwrap().push(format!("finished {}", self.name));
        Ok(())
    }
}

/// Nothing times out unless a test shortens it.
pub fn timing() -> Timing {
    Timing {
        stall: Duration::from_secs(60),
        checkpoint: Duration::from_millis(30),
        sync: Duration::from_millis(30),
        reconnect_first: Duration::from_millis(10),
        reconnect_max: Duration::from_millis(50),
        disk_check: Duration::from_millis(10),
        resume_retry: Duration::from_millis(30),
        ..Timing::default()
    }
}

pub struct Rig {
    pub engine: Engine,
    pub device: Device,
    pub disk: Disk,
    pub journal: Journal,
    pub folder: tempfile::TempDir,
}

impl Rig {
    pub fn new(timing: Timing) -> Self {
        let journal = Journal::default();
        let device = Device::new(&journal);
        let disk = Disk::new(&journal);
        let (for_open, for_create, free) = (device.clone(), disk.clone(), disk.free.clone());
        let engine = Engine::spawn_with(Parts {
            open: Box::new(move |name: &str, rate| -> anyhow::Result<Box<dyn Source>> {
                let mut control = for_open.control.lock().unwrap();
                control.opens += 1;
                assert_eq!(rate, 48_000);
                if control.fail_opens > 0 {
                    control.fail_opens -= 1;
                    anyhow::bail!("not there");
                }
                let info = StreamInfo {
                    driver: name.to_owned(),
                    sample_rate: control.rate,
                    buffer_frames: 480,
                    inputs: (1..=CHANNELS).map(|n| format!("In {n}")).collect(),
                };
                drop(control);
                Ok(Box::new(FakeSource { info, device: for_open.clone() }))
            }),
            create: Box::new(move |path: &Path, spec| for_create.create(path, spec)),
            disk_free: Arc::new(move |_: &Path| Some(free.load(Ordering::SeqCst))),
            timing,
        });
        Rig { engine, device, disk, journal, folder: tempfile::tempdir().unwrap() }
    }

    pub fn config(&self, inputs: &[usize]) -> TakeConfig {
        TakeConfig {
            folder: self.folder.path().join("recordings"),
            tracks: inputs.iter().map(|&input| Track { input, name: String::new() }).collect(),
            format: Format::Wav,
            bitrate: 192,
        }
    }

    pub fn wait(&self, what: &str, mut condition: impl FnMut(&Status) -> bool) -> Status {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let status = self.engine.status();
            if condition(&status) {
                return status;
            }
            assert!(Instant::now() < deadline, "no {what}: {status:?}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn open(&self) {
        self.engine.send(Command::Open { driver: "fake".into() });
        self.revive();
    }

    /// Waits until the device runs. It shows that it is alive with blocks of no length, which leave the audio as it is.
    pub fn revive(&self) -> Status {
        self.wait("running device", |s| {
            self.device.push(0);
            matches!(s.device, DeviceState::Running(_))
        })
    }

    /// Returns the folder of the take.
    pub fn start(&self, config: TakeConfig, origin: Origin) -> PathBuf {
        self.engine.send(Command::Start { config, origin });
        self.wait("take", |s| s.take.is_some()).take.unwrap().folder
    }

    pub fn stop(&self) -> multicoder::engine::TakeSummary {
        self.engine.send(Command::Stop { origin: Origin::User });
        self.wait("end of the take", |s| s.take.is_none() && s.last_take.is_some()).last_take.unwrap()
    }

    /// Waits until every command sent before has been carried out.
    pub fn settle(&self) {
        self.engine.send(Command::OpenControlPanel);
        self.wait("answer", |s| s.warning.as_ref().is_some_and(|w| w.contains("no panel")));
    }
}
