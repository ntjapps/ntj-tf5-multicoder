//! The command line version.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use clap::{Args, Parser, Subcommand};
use multicoder::capture::capture_ring;
use multicoder::check::{self, Around, Checker, Grade};
use multicoder::disk;
use multicoder::engine::{
    Command, DeviceState, DiskState, DiskStatus, Engine, Health, Origin, START_FAILED, Status, TakeConfig, Track,
};
use multicoder::platform;
use multicoder::sink::{DEFAULT_MP3_BITRATE, Format, MP3_BITRATES};
use multicoder::source::{self, MAX_CHANNELS, Source};

/// `println!` panics when the output is gone, which happens when the console window closes.
macro_rules! say {
    ($($arg:tt)*) => {{ let _ = writeln!(std::io::stdout(), $($arg)*); }};
}

const VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("MULTICODER_COMMIT"),
    ")\nThis program uses LAME (https://lame.sourceforge.io), covered by the LGPL."
);

#[derive(Parser)]
#[command(name = "ntj-tf5-multicoder-cli", version = VERSION, about = "Records every input of a mixer, one file per channel")]
struct Cli {
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Lists the drivers
    Drivers,
    /// Prints everything a driver reports; send the output to the developer after the first try on a mixer
    Probe {
        #[arg(long)]
        driver: String,
        #[arg(long, default_value_t = 10)]
        seconds: u64,
    },
    /// Records until Ctrl+C, or for the given time
    Record {
        #[command(flatten)]
        what: What,
        #[arg(long)]
        seconds: Option<u64>,
    },
    /// Records for one minute, reads the files back and says whether all is ready for a recording. Ends with an error unless
    /// all is good
    Check {
        #[command(flatten)]
        what: What,
        /// Shorter, for a quick try: not everything can be checked then
        #[arg(long, hide = true, default_value_t = check::LENGTH.as_secs(), value_parser = clap::value_parser!(u64).range(1..=600))]
        seconds: u64,
    },
    /// A read-only MCP server over stdio, for debugging with an MCP client
    Mcp {
        /// A folder with takes, in place of the folders in the settings; may be given more than once
        #[arg(long)]
        takes: Vec<PathBuf>,
    },
}

/// What is recorded, and where.
#[derive(Args)]
struct What {
    #[arg(long)]
    driver: String,
    /// Inputs, for example 1-32 or 1,2,5-8
    #[arg(long, default_value = "1-32", value_parser = parse_channels)]
    channels: Channels,
    /// mp3 or wav
    #[arg(long, default_value = "mp3", value_parser = parse_format)]
    format: Format,
    /// kbit/s, MP3 only
    #[arg(long, default_value_t = DEFAULT_MP3_BITRATE, value_parser = parse_bitrate)]
    bitrate: u32,
    /// Folder in which the folder of the take is made
    #[arg(long)]
    out: PathBuf,
    /// A second folder, on another disk, for a safety copy of every file
    #[arg(long)]
    copy: Option<PathBuf>,
}

impl What {
    fn split(self) -> (String, TakeConfig) {
        let Self { driver, channels, format, bitrate, out, copy } = self;
        let tracks = channels.0.iter().map(|&input| Track { input, name: String::new() }).collect();
        (driver, TakeConfig { folder: out, copy, tracks, format, bitrate })
    }
}

/// Inputs counted from 0.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Channels(Vec<usize>);

fn parse_channels(text: &str) -> Result<Channels, String> {
    let number = |s: &str| match s.trim().parse::<usize>() {
        Ok(n) if (1..=MAX_CHANNELS).contains(&n) => Ok(n),
        _ => Err(format!("'{s}' is not an input from 1 to {MAX_CHANNELS}")),
    };
    let mut inputs = BTreeSet::new();
    for part in text.split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let (first, last) = (number(first)?, number(last)?);
        if first > last {
            return Err(format!("'{part}' runs backwards"));
        }
        inputs.extend(first - 1..last);
    }
    Ok(Channels(inputs.into_iter().collect()))
}

fn parse_format(text: &str) -> Result<Format, String> {
    match text.to_ascii_lowercase().as_str() {
        "mp3" => Ok(Format::Mp3),
        "wav" => Ok(Format::Wav),
        _ => Err("mp3 or wav".into()),
    }
}

fn parse_bitrate(text: &str) -> Result<u32, String> {
    text.parse().ok().filter(|b| MP3_BITRATES.contains(b)).ok_or_else(|| format!("one of {MP3_BITRATES:?}"))
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
/// The files are finished and the process may end.
static FINISHED: AtomicBool = AtomicBool::new(false);

fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Ctrl+C and closing the console ask for the end instead of ending the process. Windows does not tell this program about
/// logging off and shutting down, because it uses windows: stop the recording first.
#[cfg(windows)]
fn catch_interrupts() {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    use windows_sys::core::BOOL;

    unsafe extern "system" fn handler(_event: u32) -> BOOL {
        INTERRUPTED.store(true, Ordering::SeqCst);
        // For all but Ctrl+C the process is ended when this returns.
        while !FINISHED.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(20));
        }
        1
    }
    // SAFETY: the handler only touches atomics and sleeps, and stays valid as long as the process.
    if unsafe { SetConsoleCtrlHandler(Some(handler), 1) } == 0 {
        say!("warning: Ctrl+C would end the program without finishing the files");
    }
}

#[cfg(unix)]
fn catch_interrupts() {
    use std::ffi::c_int;

    extern "C" fn handler(_signal: c_int) {
        INTERRUPTED.store(true, Ordering::SeqCst);
    }
    for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
        // SAFETY: plain data, for which zeros are valid. The handler only stores to an atomic.
        unsafe {
            let mut present: libc::sigaction = std::mem::zeroed();
            // Ignored already: started with `nohup`, and meant to outlive its terminal.
            if signal == libc::SIGHUP
                && libc::sigaction(signal, std::ptr::null(), &mut present) == 0
                && present.sa_sigaction == libc::SIG_IGN
            {
                continue;
            }
            libc::signal(signal, handler as extern "C" fn(c_int) as libc::sighandler_t);
        }
    }
}

fn main() -> ExitCode {
    let result = match Cli::parse().action {
        Action::Drivers => {
            for name in source::list_drivers() {
                say!("{name}");
            }
            Ok(true)
        }
        Action::Probe { driver, seconds } => probe(&driver, seconds).map(|()| true),
        Action::Record { what, seconds } => {
            let (driver, config) = what.split();
            record(driver, config, seconds)
        }
        Action::Check { what, seconds } => {
            let (driver, config) = what.split();
            run_check(driver, config, Duration::from_secs(seconds))
        }
        // No driver, no claim and no raised priority: it may run while a take is recorded.
        Action::Mcp { takes } => multicoder::mcp::run(takes).context("the MCP server").map(|()| true),
    };
    let code = match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "error: {e:#}");
            ExitCode::FAILURE
        }
    };
    platform::release_driver();
    FINISHED.store(true, Ordering::SeqCst);
    code
}

fn dbfs(peak: u32) -> String {
    if peak == 0 { "silent".into() } else { format!("{:.1} dBFS", 20.0 * (f64::from(peak) / 2_147_483_648.0).log10()) }
}

/// The window program keeps its driver open all the time.
fn claim(driver: &str) -> anyhow::Result<()> {
    let free = driver == source::TEST_SIGNAL || platform::claim_driver();
    anyhow::ensure!(free, "TF5 Multicoder is open. Stop its recording and close it first.");
    Ok(())
}

fn probe(driver: &str, seconds: u64) -> anyhow::Result<()> {
    claim(driver)?;
    catch_interrupts();
    say!("ntj-tf5-multicoder {} ({})", env!("CARGO_PKG_VERSION"), env!("MULTICODER_COMMIT"));
    say!("drivers: {}", source::list_drivers().join(" | "));
    say!("opening: {driver}");
    let _com = platform::ComApartment::new();
    measure(source::open(driver, 48_000)?, Duration::from_secs(seconds))
}

/// Runs the device and prints what it did. Ends early when the device wants to be opened again, as the engine would do.
fn measure(mut device: Box<dyn Source>, limit: Duration) -> anyhow::Result<()> {
    let info = device.info().clone();
    say!("driver: {}", info.driver);
    say!("sample rate: {} Hz (asked for 48000)", info.sample_rate);
    say!("buffer: {} frames", info.buffer_frames);
    say!("inputs: {}", info.inputs.len());
    let channels = info.inputs.len();
    if !(1..=MAX_CHANNELS).contains(&channels) || info.sample_rate == 0 {
        bail!("nothing can be captured with this");
    }

    let (writer, mut reader) = capture_ring(channels, info.sample_rate as usize * 10, 1);
    let stats = reader.stats().clone();
    device.start(writer).context("the driver did not start")?;
    let started = Instant::now();
    let mut block = Vec::new();
    let mut peaks = vec![0u32; channels];
    let (mut gaps, mut overloads, mut resyncs) = (0u64, 0u64, 0u64);
    let (mut ignored, mut leaps) = (0u64, 0u64);
    let (mut smallest, mut largest) = (u32::MAX, 0);
    let mut running = true;
    while running {
        running = started.elapsed() < limit && !interrupted();
        let events = device.tick();
        if events.reopen {
            let after = started.elapsed().as_secs_f64();
            say!("after {after:.1} s the device went away or asked to be opened again; it was closed");
            running = false;
        }
        overloads += u64::from(events.overload);
        resyncs += u64::from(events.resync);
        ignored += u64::from(events.reset_ignored);
        leaps += u64::from(events.count_leapt);
        if !running {
            device.stop();
        }
        while let Some(header) = reader.pop_into(&mut block) {
            gaps += u64::from(header.gap_before > 0);
            smallest = smallest.min(header.frames);
            largest = largest.max(header.frames);
            for frame in block.chunks_exact(channels) {
                for (peak, sample) in peaks.iter_mut().zip(frame) {
                    *peak = (*peak).max(sample.unsigned_abs());
                }
            }
            block.clear();
        }
        thread::sleep(Duration::from_millis(20));
    }
    let elapsed = started.elapsed().as_secs_f64();
    let frames = stats.frames.load(Ordering::Relaxed);
    say!("ran for: {elapsed:.1} s");
    say!("callbacks: {}", stats.blocks.load(Ordering::Relaxed));
    say!("frames: {frames} ({:.0} per second)", frames as f64 / elapsed);
    if largest > 0 {
        say!("block size: {smallest} to {largest} frames");
    }
    say!("gaps: {gaps}, leaps of the sample count: {leaps}");
    say!("frames lost by the driver: {}", stats.driver_gap_frames.load(Ordering::Relaxed));
    say!("frames lost in our buffer: {}", stats.overflow_frames.load(Ordering::Relaxed));
    say!("reset requests without a reason: {ignored}, overloads: {overloads}, resynchronisations: {resyncs}");
    say!("peak per input:");
    for (i, (name, peak)) in info.inputs.iter().zip(peaks).enumerate() {
        say!("  {:3}  {name:<32}  {}", i + 1, dbfs(peak));
    }
    Ok(())
}

/// Looks at the status until `done` returns something.
fn wait<T>(engine: &Engine, mut done: impl FnMut(Status) -> Option<T>) -> T {
    loop {
        if let Some(value) = done(engine.status()) {
            return value;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn name(disk: &DiskStatus) -> &'static str {
    if disk.copy { "safety copy" } else { "main folder" }
}

fn check_copy(config: &TakeConfig) -> anyhow::Result<()> {
    if let Some(copy) = &config.copy {
        anyhow::ensure!(!disk::same_folder(copy, &config.folder), "the safety copy needs another folder than --out");
        // A disk that does not answer must not hold up the recording.
        let (send, answer) = channel();
        let folders = [copy.clone(), config.folder.clone()];
        let _ = thread::Builder::new().spawn(move || {
            // Fails only when nobody waits any more.
            let _ = send.send(folders.map(|folder| disk::look(&folder).volume));
        });
        match answer.recv_timeout(Duration::from_secs(2)) {
            Ok([copy, main]) if copy.is_some() && copy == main => {
                say!("warning: both folders are on the same disk; when it fails, both are lost");
            }
            Ok(_) => {}
            Err(_) => say!("warning: a disk does not answer"),
        }
    }
    Ok(())
}

/// Opens the driver, waits for its audio and leaves out the inputs that it does not have.
fn open(driver: String, config: &mut TakeConfig) -> anyhow::Result<Engine> {
    check_copy(config)?;
    claim(&driver)?;
    catch_interrupts();
    platform::raise_priority();
    let engine = Engine::spawn();
    engine.send(Command::Open { driver });
    let opening = Instant::now();
    let info = wait(&engine, |status| match status.device {
        DeviceState::Running(info) => Some(Ok(info)),
        DeviceState::Lost { driver, reason } => Some(Err(anyhow::anyhow!("{driver}: {reason}"))),
        _ if interrupted() => Some(Err(anyhow::anyhow!("interrupted"))),
        _ if opening.elapsed() > Duration::from_secs(60) => {
            Some(Err(anyhow::anyhow!(status.warning.unwrap_or_else(|| "the driver does not answer".into()))))
        }
        _ => None,
    });
    let info = match info {
        Ok(info) => info,
        Err(e) => {
            // A driver that hangs while loading would hang the end of the process too, and there is no file to finish.
            if !engine.shutdown_within(Duration::from_secs(2)).0 {
                say!("error: {e:#}");
                platform::end_process(1);
            }
            return Err(e);
        }
    };
    let inputs = info.inputs.len();
    let asked = config.tracks.len();
    config.tracks.retain(|t| t.input < inputs);
    if config.tracks.len() < asked {
        say!(
            "warning: the device has {inputs} inputs; {} of the chosen ones do not exist",
            asked - config.tracks.len()
        );
    }
    if config.tracks.is_empty() {
        bail!("none of the chosen inputs exists");
    }

    Ok(engine)
}

/// Returns false unless every point is good.
fn run_check(driver: String, mut config: TakeConfig, length: Duration) -> anyhow::Result<bool> {
    // The first answer may take a moment.
    let _ = platform::on_battery();
    let engine = open(driver, &mut config)?;
    say!("checking for {} s. {}", length.as_secs(), check::WHAT_TO_DO);
    engine.send(Command::Check { config, length });
    let found = wait(&engine, |status| match status.last_check {
        Some(found) => Some(Ok(found)),
        None if status.health == Health::Dead => Some(Err(anyhow::anyhow!("internal error in the recorder"))),
        None => interrupted().then(|| Err(anyhow::anyhow!("interrupted"))),
    });
    // Before it reads the files: the driver is not needed any more. Without a result this deletes what there is.
    let (closed, _) = engine.shutdown_within(Duration::from_secs(10));
    let checked = found.map(|found| {
        let around = Around { on_battery: platform::on_battery(), obs: None };
        let checker = Checker::start(found, around, Arc::new(disk::look));
        loop {
            if let Some(report) = checker.answer() {
                return report;
            }
            thread::sleep(Duration::from_millis(20));
        }
    });
    let good = checked.as_ref().is_ok_and(|report| report.overall() == Grade::Good);
    if let Ok(report) = &checked {
        for point in &report.points {
            say!("{:<15}{}: {}", format!("[{}]", point.grade.word()), point.title, point.text);
        }
        say!("{}", report.headline());
        for folder in &report.kept {
            say!("the files of the check are in {}", folder.display());
        }
    }
    if !closed {
        say!("warning: the driver does not answer");
        platform::end_process(u32::from(!good));
    }
    checked.map(|_| good)
}

/// Returns false when the recording did not end as asked, a track failed or a disk does not have all of it.
fn record(driver: String, mut config: TakeConfig, seconds: Option<u64>) -> anyhow::Result<bool> {
    let engine = open(driver, &mut config)?;
    engine.send(Command::Start { config, origin: Origin::User });
    let starting = Instant::now();
    wait(&engine, |status| {
        if status.health == Health::Dead {
            return Some(Err(anyhow::anyhow!("internal error in the recorder")));
        }
        if status.take.is_some() || status.last_take.is_some() || status.waiting.is_some() {
            return Some(Ok(()));
        }
        let late = starting.elapsed() > Duration::from_secs(60);
        status.warning.filter(|w| late || w.starts_with(START_FAILED)).map(|w| Err(anyhow::anyhow!(w)))
    })?;

    let started = Instant::now();
    let mut next_line = started;
    let mut warned = None;
    let mut real_rate = None;
    let mut disks: Vec<DiskStatus> = Vec::new();
    while !interrupted() && seconds.is_none_or(|s| started.elapsed() < Duration::from_secs(s)) {
        let status = engine.status();
        if status.warning != warned {
            if let Some(warning) = &status.warning {
                say!("warning: {warning}");
            }
            warned = status.warning.clone();
        }
        if status.real_rate != real_rate {
            if let Some(real) = status.real_rate {
                say!(
                    "warning: the device runs at about {real} Hz, which is not the rate it says; check its sample rate"
                );
            }
            real_rate = status.real_rate;
        }
        if status.take.is_none() && status.waiting.is_none() {
            break;
        }
        if let Some(take) = &status.take {
            for (n, disk) in take.disks.iter().enumerate() {
                let before = disks.get(n);
                match (&disk.state, &disk.folder) {
                    (DiskState::Down { reason }, _) if before.is_none_or(|b| b.state != disk.state) => {
                        say!("warning: nothing is written to the {}: {reason}. Trying again.", name(disk));
                    }
                    (DiskState::Writing | DiskState::Behind, Some(folder))
                        if before.is_none_or(|b| b.folder != disk.folder) =>
                    {
                        say!("recording {} tracks to {}", take.tracks, folder.display());
                    }
                    _ => {}
                }
            }
            disks.clone_from(&take.disks);
            if Instant::now() >= next_line {
                next_line += Duration::from_secs(10);
                let s = take.elapsed.as_secs();
                let free = status.disk_free.map_or_else(String::new, |f| format!(", {} GB free", f / 1_000_000_000));
                say!(
                    "{}:{:02}:{:02}, {} frames lost, {} tracks failed{free}",
                    s / 3600,
                    s / 60 % 60,
                    s % 60,
                    take.lost_frames,
                    take.failed.len()
                );
            }
        }
        thread::sleep(Duration::from_millis(100));
    }

    engine.send(Command::Stop { origin: Origin::User });
    let last = wait(&engine, |status| (status.take.is_none() && status.waiting.is_none()).then_some(status.last_take));
    let (closed, _) = engine.shutdown_within(Duration::from_secs(10));
    let Some(last) = last else { bail!("nothing was recorded") };
    say!("{}: {}", last.status.folder.display(), last.reason);
    for disk in last.status.disks.iter().filter(|disk| !disk.whole) {
        say!("warning: the {} does not have the whole recording in one folder", name(disk));
    }
    for folder in &last.unfinished {
        say!("warning: the files in {} may be unfinished: the disk does not answer", folder.display());
    }
    say!("length: {:.1} s, lost: {} frames", last.status.elapsed.as_secs_f64(), last.status.lost_frames);
    for (file, reason) in &last.status.failed {
        say!("failed: {file}: {reason}");
    }
    let whole = last.status.disks.iter().all(|disk| disk.whole);
    let good = last.expected && !last.end_missing && last.status.failed.is_empty() && whole;
    if !closed {
        say!("warning: the driver does not answer; the files are finished");
        platform::end_process(u32::from(!good));
    }
    Ok(good)
}

#[cfg(test)]
mod tests {
    use multicoder::capture::CaptureWriter;
    use multicoder::source::{SourceEvents, StreamInfo};

    use super::*;

    /// As a device that was unplugged: it never takes back that it wants to be opened again.
    struct Gone(StreamInfo);

    impl Source for Gone {
        fn info(&self) -> &StreamInfo {
            &self.0
        }
        fn start(&mut self, _writer: CaptureWriter) -> anyhow::Result<()> {
            Ok(())
        }
        fn tick(&mut self) -> SourceEvents {
            SourceEvents { reopen: true, ..SourceEvents::default() }
        }
        fn open_control_panel(&mut self) -> anyhow::Result<()> {
            Ok(())
        }
        fn stop(&mut self) {}
    }

    #[test]
    fn probe_ends_when_the_device_is_gone() {
        let info =
            StreamInfo { driver: "x".into(), sample_rate: 48_000, buffer_frames: 1024, inputs: vec!["1".into()] };
        let since = Instant::now();
        measure(Box::new(Gone(info)), Duration::from_secs(20)).unwrap();
        assert!(since.elapsed() < Duration::from_secs(10), "{:?}", since.elapsed());
    }

    #[test]
    fn channel_lists_and_ranges_count_from_one() {
        assert_eq!(parse_channels("1-4"), Ok(Channels(vec![0, 1, 2, 3])));
        assert_eq!(parse_channels("7, 2-3,3"), Ok(Channels(vec![1, 2, 6])));
        assert_eq!(parse_channels("128"), Ok(Channels(vec![127])));
        for bad in ["", "0", "129", "4-2", "1,", "a", "1-2-3"] {
            assert!(parse_channels(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_the_listed_bitrates_are_taken() {
        assert_eq!(parse_bitrate("320"), Ok(320));
        assert!(parse_bitrate("200").is_err());
    }

    #[test]
    fn the_command_line_is_well_formed() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
