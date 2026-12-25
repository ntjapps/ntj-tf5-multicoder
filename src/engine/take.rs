//! One take: its folder, `take.txt`, the encoder threads with their files and the thread that flushes them to the disk.

use std::any::Any;
use std::fs::{self, File};
use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use jiff::ZonedDateTime;

use super::{Origin, SinkFactory, TakeConfig, TakeStatus, Timing, lock};
use crate::names::safe_file_name;
use crate::sink::{Format, TrackSink, TrackSpec, create_file};
use crate::source::StreamInfo;

/// Events listed in `take.txt`; a driver that fails all the time must not make it grow for hours. Lost audio has as many
/// lines of its own, which other events cannot use up. Failed files are always listed: each fails once.
const MAX_EVENTS: u32 = 2000;
/// The most that chunks waiting for the encoders may take up, in bytes: 40 s of a TF5.
const QUEUE_MEMORY: usize = 256 << 20;

/// What the pump sends to every encoder.
#[derive(Clone)]
pub(super) enum Work {
    /// Interleaved samples of all inputs.
    Audio(Arc<Vec<i32>>),
    Silence(u64),
}

/// What the threads of a take write and the control thread reads.
pub(super) struct TakeShared {
    pub frames: AtomicU64,
    lost: AtomicU64,
    /// Lost after the last block, where no silence stands for it.
    missing: AtomicU64,
    gaps: AtomicU32,
    failed: Mutex<Vec<(String, String)>>,
    warning: Mutex<Option<String>>,
    log: Mutex<Log>,
    sample_rate: u32,
}

/// `take.txt`. It is written on a thread of its own: the pump and the control thread must not wait for a stuck disk.
struct Log {
    lines: Option<Sender<String>>,
    events: u32,
    losses: u32,
}

impl Log {
    fn line(&self, text: String) {
        if let Some(lines) = &self.lines {
            // Fails only when the thread is gone; the recording matters more than its description.
            let _ = lines.send(text);
        }
    }
}

fn write_log(mut file: File, lines: &Receiver<String>) {
    // An error here is not acted on either.
    for line in lines {
        let _ = writeln!(file, "{line}");
    }
    let _ = file.sync_all();
}

impl TakeShared {
    fn new(log: Option<Sender<String>>, sample_rate: u32) -> Self {
        Self {
            frames: AtomicU64::new(0),
            lost: AtomicU64::new(0),
            missing: AtomicU64::new(0),
            gaps: AtomicU32::new(0),
            failed: Mutex::new(Vec::new()),
            warning: Mutex::new(None),
            log: Mutex::new(Log { lines: log, events: 0, losses: 0 }),
            sample_rate,
        }
    }

    fn duration(&self, frames: u64) -> Duration {
        Duration::from_secs_f64(frames as f64 / f64::from(self.sample_rate))
    }

    /// Adds an event at the present position of the take to `take.txt`.
    pub fn note(&self, event: &str) {
        let mut log = lock(&self.log);
        log.events = log.events.saturating_add(1);
        self.list(&log, log.events, event, "further events are not listed");
    }

    fn list(&self, log: &Log, count: u32, event: &str, full: &str) {
        if count <= MAX_EVENTS {
            log.line(self.at_present(event));
        } else if count == MAX_EVENTS + 1 {
            log.line(full.to_owned());
        }
    }

    fn at_present(&self, event: &str) -> String {
        format!("[{}] {event}", clock(self.duration(self.frames.load(Ordering::Relaxed))))
    }

    pub fn warn(&self, warning: String) {
        *lock(&self.warning) = Some(warning);
    }

    pub fn take_warning(&self) -> Option<String> {
        lock(&self.warning).take()
    }

    /// Records that `written` frames of silence stand for `reported` lost frames.
    pub fn gap(&self, reported: u64, written: u64) {
        let ms = self.duration(reported).as_millis();
        {
            let mut log = lock(&self.log);
            log.losses = log.losses.saturating_add(1);
            let event = format!("lost {reported} frames ({ms} ms), {written} frames of silence written");
            self.list(&log, log.losses, &event, "further losses are not listed");
        }
        self.lost.fetch_add(written, Ordering::Relaxed);
        self.gaps.fetch_add(1, Ordering::Relaxed);
        self.frames.fetch_add(written, Ordering::Relaxed);
    }

    /// Records that the last `frames` before the end of the take were lost.
    pub fn cut_off(&self, frames: u64) {
        let ms = self.duration(frames).as_millis();
        lock(&self.log).line(format!("the end is missing: {frames} frames ({ms} ms) were lost"));
        self.missing.store(frames, Ordering::Relaxed);
        self.gaps.fetch_add(1, Ordering::Relaxed);
        if let Some(what) = self.missing_end() {
            self.warn(format!("The end of the recording is missing: {what}."));
        }
    }

    /// What was lost at the end of the take, in words.
    pub fn missing_end(&self) -> Option<String> {
        let missing = self.missing.load(Ordering::Relaxed);
        // One block is less than 0.1 s, and "0.0 s" would read as nothing.
        (missing > 0).then(|| format!("the last {:.1} s were lost", self.duration(missing).as_secs_f64().max(0.1)))
    }

    fn fail(&self, file: &str, reason: &str) {
        lock(&self.log).line(self.at_present(&format!("{file} failed: {reason}")));
        self.warn(format!("{file} is not recorded any more: {reason}"));
        lock(&self.failed).push((file.to_owned(), reason.to_owned()));
    }
}

pub(super) struct Take {
    pub config: TakeConfig,
    pub origin: Origin,
    /// It goes on for one that was cut off.
    pub resumed: bool,
    pub folder: PathBuf,
    pub shared: Arc<TakeShared>,
    tracks: usize,
    encoders: Vec<JoinHandle<()>>,
    syncer: Option<(Sender<()>, JoinHandle<()>)>,
    logger: Option<JoinHandle<()>>,
}

impl Take {
    /// Creates the folder, the files and their threads. The senders go to the pump; the take ends when they are dropped.
    pub fn create(
        config: TakeConfig,
        origin: Origin,
        info: &StreamInfo,
        create: &mut SinkFactory,
        timing: &Timing,
    ) -> Result<(Take, Vec<SyncSender<Work>>), String> {
        if config.tracks.is_empty() {
            return Err("no input is ticked".into());
        }
        let folder = new_folder(&config.folder).map_err(|e| format!("{}: {e}", config.folder.display()))?;
        let spec = TrackSpec { format: config.format, bitrate: config.bitrate, sample_rate: info.sample_rate };

        let mut outputs: Vec<Output> = Vec::new();
        let mut files = Vec::new();
        let mut failed = Vec::new();
        let mut listing = String::new();
        for track in &config.tracks {
            let number = track.input + 1;
            let name = match track.name.trim() {
                "" => format!("CH {number:02}"),
                name => safe_file_name(name),
            };
            let file = format!("{number:02} {name}.{}", spec.extension());
            if outputs.iter().any(|o| o.input == track.input) || failed.iter().any(|(f, _)| f == &file) {
                continue;
            }
            let device_name = info.inputs.get(track.input);
            listing.push_str(&format!("  {file}  (input {number}"));
            if let Some(device_name) = device_name {
                listing.push_str(&format!(", {device_name}"));
            }
            listing.push_str(")\n");
            if device_name.is_none() {
                failed.push((file, format!("the device has no input {number}")));
                continue;
            }
            match create(&folder.join(&file), spec) {
                Ok(sink) => {
                    match sink.sync_handle() {
                        Ok(handle) => files.push((file.clone(), handle)),
                        Err(e) => listing.push_str(&format!("    not flushed while recording: {e}\n")),
                    }
                    outputs.push(Output { input: track.input, file, sink: Some(sink) });
                }
                Err(e) => failed.push((file, e.to_string())),
            }
        }
        if outputs.is_empty() {
            let reason = failed.first().map_or_else(String::new, |(f, e)| format!(": {f}: {e}"));
            // Only succeeds while the folder is empty, so nothing that holds data is lost.
            let _ = fs::remove_dir(&folder);
            return Err(format!("no file could be created{reason}"));
        }

        let (lines, for_log) = mpsc::channel();
        let logger = create_file(&folder.join("take.txt"))
            .and_then(|file| thread::Builder::new().name("take.txt".into()).spawn(move || write_log(file, &for_log)));
        let (logger, log_error) = match logger {
            Ok(logger) => (Some(logger), None),
            Err(e) => (None, Some(e)),
        };
        let shared = Arc::new(TakeShared::new(logger.is_some().then_some(lines), info.sample_rate));
        if let Some(e) = log_error {
            shared.warn(format!("take.txt could not be created: {e}"));
        }
        {
            let format = match config.format {
                Format::Mp3 => format!("MP3, {} kbit/s", config.bitrate),
                Format::Wav => "WAV, 24 bit".to_owned(),
            };
            lock(&shared.log).line(format!(
                "ntj-tf5-multicoder {} ({})\nstarted: {}\ndriver: {}\nsample rate: {} Hz\nbuffer: {} frames\n\
                 format: {format}\ntracks:\n{listing}events:",
                env!("CARGO_PKG_VERSION"),
                env!("MULTICODER_COMMIT"),
                ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S %:z"),
                info.driver,
                info.sample_rate,
                info.buffer_frames,
            ));
        }
        let tracks = outputs.len() + failed.len();
        for (file, reason) in &failed {
            shared.fail(file, reason);
        }

        let threads = thread::available_parallelism().map_or(2, |n| n.get()).clamp(2, 4).min(outputs.len());
        let mut groups: Vec<Vec<Output>> = (0..threads).map(|_| Vec::new()).collect();
        for (i, output) in outputs.into_iter().enumerate() {
            groups[i % threads].push(output);
        }
        // A disk that is stuck for a while costs memory, not audio.
        let chunk = info.inputs.len() * info.sample_rate as usize / 10 * size_of::<i32>();
        let queue = timing.queue.min((QUEUE_MEMORY / chunk.max(1)).max(20)).max(1);
        let mut senders = Vec::with_capacity(threads);
        let mut encoders = Vec::with_capacity(threads);
        for group in groups {
            let (sender, receiver) = mpsc::sync_channel(queue);
            let (shared, channels, every) = (shared.clone(), info.inputs.len(), timing.checkpoint);
            let handle = thread::Builder::new()
                .name("encoder".into())
                .spawn(move || encode(group, channels, &receiver, &shared, every))
                .map_err(|e| format!("no thread for the encoder: {e}"))?;
            senders.push(sender);
            encoders.push(handle);
        }
        let syncer = if files.is_empty() {
            None
        } else {
            let (stop, stopped) = mpsc::channel();
            let (for_thread, every) = (shared.clone(), timing.sync);
            thread::Builder::new()
                .name("sync".into())
                .spawn(move || sync(&files, every, &stopped, &for_thread))
                .map_err(|e| shared.warn(format!("the files are not flushed while recording: {e}")))
                .ok()
                .map(|handle| (stop, handle))
        };
        Ok((Take { config, origin, resumed: false, folder, shared, tracks, encoders, syncer, logger }, senders))
    }

    pub fn status(&self) -> TakeStatus {
        TakeStatus {
            folder: self.folder.clone(),
            origin: self.origin,
            elapsed: self.shared.duration(self.shared.frames.load(Ordering::Relaxed)),
            tracks: self.tracks,
            failed: lock(&self.shared.failed).clone(),
            lost_frames: self.shared.lost.load(Ordering::Relaxed) + self.shared.missing.load(Ordering::Relaxed),
            gaps: self.shared.gaps.load(Ordering::Relaxed),
        }
    }

    pub fn all_failed(&self) -> bool {
        lock(&self.shared.failed).len() >= self.tracks
    }

    /// Every encoder has ended its files. Before the pump lets go of them this means that one of them died.
    pub fn finished(&self) -> bool {
        self.encoders.iter().all(JoinHandle::is_finished)
    }

    pub fn encoder_died(&self) -> bool {
        self.encoders.iter().any(JoinHandle::is_finished)
    }

    fn join(&mut self) {
        for encoder in self.encoders.drain(..) {
            if encoder.join().is_err() {
                self.shared.note("an encoder thread ended with an internal error");
            }
        }
        if let Some((stop, syncer)) = self.syncer.take() {
            drop(stop);
            if syncer.join().is_err() {
                self.shared.note("the flushing thread ended with an internal error");
            }
        }
    }

    fn end_log(&mut self) {
        // The thread ends with the last sender.
        lock(&self.shared.log).lines = None;
        if let Some(logger) = self.logger.take() {
            // A panic there costs the description only.
            let _ = logger.join();
        }
    }

    /// Waits for the files and completes `take.txt`. The pump must have let go of the encoders, or be about to.
    pub fn close(mut self, reason: &str, driver_lost: u64, ring_lost: u64) -> TakeStatus {
        self.join();
        let status = self.status();
        lock(&self.shared.log).line(format!(
            "ended: {}\nreason: {reason}\nlength: {} ({} frames)\n\
             gaps: {}, {} frames of silence (driver: {driver_lost} frames, full buffer: {ring_lost} frames)\n\
             failed tracks: {}",
            ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S %:z"),
            clock(status.elapsed),
            self.shared.frames.load(Ordering::Relaxed),
            status.gaps,
            self.shared.lost.load(Ordering::Relaxed),
            status.failed.len(),
        ));
        self.end_log();
        status
    }
}

impl Drop for Take {
    /// Also reached while the control thread unwinds: the files are finished before the program goes on.
    fn drop(&mut self) {
        self.join();
        self.end_log();
    }
}

fn clock(time: Duration) -> String {
    let s = time.as_secs();
    format!("{}:{:02}:{:02}.{:03}", s / 3600, s / 60 % 60, s % 60, time.subsec_millis())
}

/// A new folder named after the present time; an existing one is never used again.
fn new_folder(parent: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(parent)?;
    let stamp = ZonedDateTime::now().strftime("%Y-%m-%d %H-%M-%S").to_string();
    for n in 1..1000 {
        let folder = parent.join(if n == 1 { stamp.clone() } else { format!("{stamp} ({n})") });
        match fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::from(io::ErrorKind::AlreadyExists))
}

struct Output {
    input: usize,
    file: String,
    /// `None` after the track failed.
    sink: Option<Box<dyn TrackSink>>,
}

impl Output {
    /// An error or panic ends this track only.
    fn run(&mut self, shared: &TakeShared, operation: impl FnOnce(&mut dyn TrackSink) -> io::Result<()>) {
        let Some(sink) = &mut self.sink else { return };
        match catch_unwind(AssertUnwindSafe(|| operation(sink.as_mut()))) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                shared.fail(&self.file, &e.to_string());
                // What is in the file may still be saved; a second error says nothing new.
                if let Some(sink) = self.sink.take() {
                    let _ = catch_unwind(AssertUnwindSafe(|| sink.finish()));
                }
            }
            Err(panic) => {
                shared.fail(&self.file, &internal_error(panic.as_ref()));
                self.sink = None;
            }
        }
    }

    fn finish(mut self, shared: &TakeShared) {
        let Some(sink) = self.sink.take() else { return };
        match catch_unwind(AssertUnwindSafe(|| sink.finish())) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => shared.fail(&self.file, &format!("not finished: {e}")),
            Err(panic) => shared.fail(&self.file, &internal_error(panic.as_ref())),
        }
    }
}

fn internal_error(panic: &(dyn Any + Send)) -> String {
    let text = panic.downcast_ref::<&str>().copied().or_else(|| panic.downcast_ref::<String>().map(String::as_str));
    format!("internal error: {}", text.unwrap_or("unknown"))
}

fn encode(mut outputs: Vec<Output>, channels: usize, work: &Receiver<Work>, shared: &TakeShared, every: Duration) {
    /// Silence is written in pieces of this many frames.
    const PIECE: u64 = 4096;
    let mut mono = Vec::new();
    let mut due = Instant::now() + every;
    let checkpoint = |outputs: &mut Vec<Output>, due: &mut Instant| {
        if Instant::now() >= *due {
            for output in outputs {
                output.run(shared, |sink| sink.checkpoint());
            }
            *due = Instant::now() + every;
        }
    };
    loop {
        match work.recv_timeout(due.saturating_duration_since(Instant::now())) {
            Ok(Work::Audio(chunk)) => {
                for output in &mut outputs {
                    mono.clear();
                    mono.extend(chunk.chunks_exact(channels).map(|frame| frame[output.input]));
                    output.run(shared, |sink| sink.write(&mono));
                }
            }
            Ok(Work::Silence(mut frames)) => {
                mono.clear();
                mono.resize(PIECE as usize, 0);
                while frames > 0 {
                    let n = frames.min(PIECE);
                    for output in &mut outputs {
                        output.run(shared, |sink| sink.write(&mono[..n as usize]));
                    }
                    frames -= n;
                    checkpoint(&mut outputs, &mut due);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        checkpoint(&mut outputs, &mut due);
    }
    for output in outputs {
        output.finish(shared);
    }
}

/// Flushes one file after the other to the disk, so that the writes are spread over the interval.
fn sync(files: &[(String, File)], every: Duration, stop: &Receiver<()>, shared: &TakeShared) {
    let pause = every / u32::try_from(files.len()).unwrap_or(u32::MAX).max(1);
    let mut reported = vec![false; files.len()];
    for (i, (name, file)) in files.iter().enumerate().cycle() {
        if stop.recv_timeout(pause) != Err(RecvTimeoutError::Timeout) {
            return;
        }
        if let Err(e) = file.sync_data()
            && !reported[i]
        {
            reported[i] = true;
            shared.note(&format!("{name} could not be flushed to the disk: {e}"));
            shared.warn(format!("{name} could not be flushed to the disk: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_events_do_not_hide_lost_audio_or_failed_files() {
        let (lines, log) = mpsc::channel();
        let shared = TakeShared::new(Some(lines), 48_000);
        for _ in 0..MAX_EVENTS + 100 {
            shared.note("stumbled");
        }
        shared.gap(48_000, 48_000);
        shared.fail("01.mp3", "disk full");
        let lines: Vec<String> = log.try_iter().collect();
        assert_eq!(lines.len(), MAX_EVENTS as usize + 3);
        assert_eq!(lines[MAX_EVENTS as usize], "further events are not listed");
        assert_eq!(
            lines[MAX_EVENTS as usize + 1],
            "[0:00:00.000] lost 48000 frames (1000 ms), 48000 frames of silence written"
        );
        assert!(lines.last().unwrap().contains("01.mp3 failed"));
        for _ in 0..MAX_EVENTS + 100 {
            shared.gap(1, 1);
        }
        assert_eq!(log.try_iter().last().unwrap(), "further losses are not listed");
        shared.fail("02.mp3", "disk full");
        assert!(log.try_iter().last().unwrap().contains("02.mp3 failed"));
    }

    #[test]
    fn a_short_loss_at_the_end_is_not_called_nothing() {
        let shared = TakeShared::new(None, 48_000);
        assert_eq!(shared.missing_end(), None);
        shared.cut_off(1024);
        assert_eq!(shared.missing_end().unwrap(), "the last 0.1 s were lost");
        shared.cut_off(48_000);
        assert_eq!(shared.missing_end().unwrap(), "the last 1.0 s were lost");
    }
}
