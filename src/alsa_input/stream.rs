//! The capture thread. It takes what the device has, measures what was lost, and hands both to the engine. While it
//! runs it does not allocate, wait for a lock, log, touch files or panic.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::pcm;
use super::sample::Format;
use super::timeline::{Pace, Timeline};
use crate::capture::CaptureWriter;
use crate::source::SourceEvents;

/// How often the thread looks whether it shall stop, when nothing comes.
const LOOK: Duration = Duration::from_millis(100);
/// A longer loss is not filled with silence: the engine goes on in a new take.
const MAX_GAP_SECONDS: u64 = 60;
/// Starts in a row that brought no audio before the device is opened anew.
const MAX_RESTARTS: u32 = 5;
/// How long `stop` waits for the device to be closed.
const CLOSING: Duration = Duration::from_secs(2);

pub type Errno = i32;

/// What the thread needs from a PCM, so that the tests can have one that fails.
pub trait Device {
    /// Returns when a period is there, or after `limit`.
    fn wait(&mut self, limit: Duration) -> Result<(), Errno>;
    /// Frames not yet read. More than the buffer holds when the oldest were overwritten.
    fn available(&mut self) -> Result<u64, Errno>;
    /// Reads whole frames without waiting and returns their number.
    fn read(&mut self, bytes: &mut [u8]) -> Result<usize, Errno>;
    fn restart(&mut self) -> Result<(), Errno>;
    /// A steady clock that also counts the time the computer slept.
    fn now(&mut self) -> Duration;
}

/// What was agreed with the device.
#[derive(Debug, Clone, Copy)]
pub struct Plan {
    pub rate: u32,
    pub channels: usize,
    /// In frames, as is `buffer`.
    pub period: usize,
    pub buffer: u64,
    pub format: Format,
    /// The device goes on when its buffer is full, and its count tells what was overwritten.
    pub free_running: bool,
}

struct Shared {
    /// Taken away by `stop`, which must not depend on a device that hangs. The thread only tries this lock, and finds
    /// it taken only when it is to stop.
    writer: Mutex<Option<CaptureWriter>>,
    stop: AtomicBool,
    ended: AtomicBool,
    overload: AtomicBool,
    leapt: AtomicBool,
}

pub struct Stream {
    shared: Arc<Shared>,
    thread: JoinHandle<()>,
}

impl Stream {
    pub fn spawn<D: Device + Send + 'static>(device: D, plan: Plan, writer: CaptureWriter) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            writer: Mutex::new(Some(writer)),
            stop: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            overload: AtomicBool::new(false),
            leapt: AtomicBool::new(false),
        });
        let mut capture = Capture::new(device, plan, shared.clone());
        let thread = thread::Builder::new().name("capture".into()).spawn(move || {
            let _ended = Ended(capture.shared.clone());
            pcm::raise_thread_priority();
            capture.run();
        })?;
        Ok(Self { shared, thread })
    }

    pub fn events(&self) -> SourceEvents {
        SourceEvents {
            reopen: self.shared.ended.load(Ordering::Relaxed),
            overload: self.shared.overload.swap(false, Ordering::Relaxed),
            count_leapt: self.shared.leapt.swap(false, Ordering::Relaxed),
            ..SourceEvents::default()
        }
    }

    pub fn stop(self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // From here on nothing can reach the engine, whatever the thread does. It holds this for one block at most.
        drop(self.shared.writer.lock().unwrap_or_else(PoisonError::into_inner).take());
        let since = Instant::now();
        while !self.thread.is_finished() {
            if since.elapsed() > CLOSING {
                // It hangs in a call to a device that is gone. It keeps the device, and ends when the call returns.
                return;
            }
            thread::sleep(Duration::from_millis(2));
        }
        // A panic there was reported as `reopen`.
        let _ = self.thread.join();
    }
}

/// Tells the engine that the thread is over, in whatever way.
struct Ended(Arc<Shared>);

impl Drop for Ended {
    fn drop(&mut self) {
        self.0.ended.store(true, Ordering::Relaxed);
    }
}

struct Capture<D> {
    device: D,
    plan: Plan,
    shared: Arc<Shared>,
    timeline: Timeline,
    bytes: Vec<u8>,
    block: Vec<i32>,
    /// Frames read or lost since the start.
    count: u64,
    /// Lost frames that the engine was not told of yet.
    gap: u64,
    /// Started again, and what was lost is not measured yet.
    restarted: bool,
    /// Starts since the last audio.
    restarts: u32,
}

impl<D: Device> Capture<D> {
    fn new(device: D, plan: Plan, shared: Arc<Shared>) -> Self {
        let samples = plan.period * plan.channels;
        Self {
            device,
            plan,
            shared,
            timeline: Timeline::new(plan.rate),
            bytes: vec![0; samples * plan.format.bytes()],
            block: vec![0; samples],
            count: 0,
            gap: 0,
            restarted: false,
            restarts: 0,
        }
    }

    /// Returns when asked to, or when the device must be opened again.
    fn run(&mut self) {
        while !self.shared.stop.load(Ordering::Relaxed) {
            match self.step() {
                Ok(()) => {}
                // Never in a tight loop: the thread may go before all others.
                Err(libc::EAGAIN | libc::EINTR) => thread::sleep(Duration::from_millis(1)),
                Err(libc::EPIPE | libc::ESTRPIPE) if self.restarts < MAX_RESTARTS => {
                    self.restarts += 1;
                    self.restarted = true;
                    self.shared.overload.store(true, Ordering::Relaxed);
                    if self.device.restart().is_err() {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    }

    fn step(&mut self) -> Result<(), Errno> {
        let period = self.plan.period as u64;
        let mut available = self.device.available()?;
        if available < period {
            self.device.wait(LOOK)?;
            available = self.device.available()?;
            if available == 0 {
                return Err(libc::EAGAIN);
            }
        }
        self.look(available)?;
        if self.plan.free_running && available > self.plan.buffer {
            // A period more than was overwritten, to stay ahead of the device.
            return self.skip(available - self.plan.buffer + period);
        }
        let frames = self.read(available.min(period))?;
        if self.plan.free_running && self.device.available().is_ok_and(|after| after + frames as u64 > self.plan.buffer)
        {
            // The device went round and wrote into the block while it was read.
            self.shared.overload.store(true, Ordering::Relaxed);
            self.lose(frames as u64);
            return Ok(());
        }
        self.count += frames as u64;
        self.restarts = 0;
        let samples = frames * self.plan.channels;
        self.plan.format.convert(&self.bytes[..samples * self.plan.format.bytes()], &mut self.block[..samples]);
        if let Ok(mut writer) = self.shared.writer.try_lock()
            && let Some(writer) = writer.as_mut()
        {
            writer.push(&self.block[..samples], self.gap);
            self.gap = 0;
        }
        Ok(())
    }

    /// Compares the device with the clock.
    fn look(&mut self, available: u64) -> Result<(), Errno> {
        let clock = (self.device.now().as_nanos() * u128::from(self.plan.rate) / 1_000_000_000) as i64;
        let count = (self.count + available) as i64;
        if self.restarted {
            self.restarted = false;
            let lost = self.timeline.restarted(clock, count);
            self.check_gap(lost)?;
            self.lose(lost);
        }
        match self.timeline.look(clock, (self.count + available) as i64) {
            Pace::Steady => Ok(()),
            Pace::Leapt => {
                self.shared.leapt.store(true, Ordering::Relaxed);
                Ok(())
            }
            Pace::OtherRate => Err(libc::ESTALE),
        }
    }

    /// Reads past what was overwritten.
    fn skip(&mut self, mut frames: u64) -> Result<(), Errno> {
        self.check_gap(frames)?;
        self.shared.overload.store(true, Ordering::Relaxed);
        while frames > 0 {
            let read = self.read(frames.min(self.plan.period as u64))? as u64;
            self.lose(read);
            frames -= read;
        }
        Ok(())
    }

    fn read(&mut self, frames: u64) -> Result<usize, Errno> {
        let frame = self.plan.channels * self.plan.format.bytes();
        match self.device.read(&mut self.bytes[..frames as usize * frame])? {
            0 => Err(libc::EAGAIN),
            read => Ok(read.min(frames as usize)),
        }
    }

    fn lose(&mut self, frames: u64) {
        self.count += frames;
        self.gap += frames;
    }

    fn check_gap(&self, frames: u64) -> Result<(), Errno> {
        if frames > MAX_GAP_SECONDS * u64::from(self.plan.rate) { Err(libc::ETIME) } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::capture::{CaptureReader, capture_ring};

    const PLAN: Plan =
        Plan { rate: 48_000, channels: 2, period: 1024, buffer: 8192, format: Format::Int32, free_running: true };
    const SECOND: u64 = 48_000;

    #[derive(Clone, Copy)]
    enum Fault {
        /// The thread does not run for so many frames; the device does.
        Stall(u64),
        Overrun,
        /// The computer sleeps.
        Suspend(u64),
        Unplug,
        /// So many frames never reach the device's count.
        Vanish(u64),
        /// Nothing comes any more, and no error either.
        Freeze,
    }

    /// A device in a time of its own, counted in frames. Its sample at time `t` is `t`, so that every sample tells
    /// where it belongs.
    struct Fake {
        time: u64,
        end: u64,
        faults: Vec<(u64, Fault)>,
        /// Time of the first frame of this run, and frames read of it.
        start: u64,
        read: u64,
        error: Option<Errno>,
        frozen: Option<u64>,
        short: usize,
        /// Or it only says so.
        restarts_work: bool,
        plan: Plan,
        shared: Arc<Shared>,
    }

    impl Fake {
        fn pass(&mut self, frames: u64) -> Result<(), Errno> {
            self.time += frames;
            while let Some(&(at, fault)) = self.faults.first()
                && at <= self.time
            {
                self.faults.remove(0);
                match fault {
                    Fault::Stall(frames) => self.time += frames,
                    Fault::Overrun => self.error = Some(libc::EPIPE),
                    Fault::Suspend(frames) => {
                        self.time += frames;
                        self.error = Some(libc::ESTRPIPE);
                    }
                    Fault::Unplug => self.error = Some(libc::ENODEV),
                    Fault::Vanish(frames) => self.start += frames,
                    Fault::Freeze => self.frozen = Some(self.time),
                }
            }
            if self.time >= self.end {
                self.shared.stop.store(true, Ordering::Relaxed);
            }
            self.error.map_or(Ok(()), Err)
        }

        fn delivered(&self) -> u64 {
            self.frozen.unwrap_or(self.time).saturating_sub(self.start)
        }

        fn unread(&self) -> u64 {
            let unread = self.delivered() - self.read;
            if self.plan.free_running { unread } else { unread.min(self.plan.buffer) }
        }
    }

    impl Device for Fake {
        fn wait(&mut self, limit: Duration) -> Result<(), Errno> {
            let limit = limit.as_millis() as u64 * 48;
            let missing = (self.plan.period as u64).saturating_sub(self.unread());
            self.pass(if self.frozen.is_some() { limit } else { missing.min(limit) + self.time % 50 })
        }

        fn available(&mut self) -> Result<u64, Errno> {
            self.pass(1)?;
            Ok(self.unread())
        }

        fn read(&mut self, bytes: &mut [u8]) -> Result<usize, Errno> {
            // Time passes before the samples are taken, as when the thread is interrupted in the middle.
            self.pass(2)?;
            let frame = self.plan.channels * self.plan.format.bytes();
            let frames = (bytes.len() / frame).min(self.short).min(self.unread() as usize);
            for (index, frame) in bytes.chunks_mut(frame).take(frames).enumerate() {
                let mut index = self.read + index as u64;
                while self.delivered() - index > self.plan.buffer {
                    index += self.plan.buffer;
                }
                let sample = (self.start + index) as i32;
                frame[..4].copy_from_slice(&sample.to_le_bytes());
                frame[4..].copy_from_slice(&(-sample).to_le_bytes());
            }
            self.read += frames as u64;
            if frames == 0 { Err(libc::EAGAIN) } else { Ok(frames) }
        }

        fn restart(&mut self) -> Result<(), Errno> {
            if !self.restarts_work {
                return Ok(());
            }
            self.error = None;
            self.pass(200)?;
            (self.start, self.read) = (self.time, 0);
            Ok(())
        }

        fn now(&mut self) -> Duration {
            Duration::from_secs_f64(self.time as f64 / 48_000.0)
        }
    }

    struct Outcome {
        /// First sample of every block, with the place in the track where the engine puts it.
        blocks: Vec<(u64, i32)>,
        gap: u64,
        ended_at: u64,
        stopped: bool,
        events: (bool, bool),
    }

    impl Outcome {
        /// How far the audio is from its place at the start of the track, for every block.
        fn shifts(&self) -> Vec<i64> {
            let shift = |&(place, sample): &(u64, i32)| i64::from(sample) - place as i64;
            self.blocks.iter().map(|block| shift(block) - shift(&self.blocks[0])).collect()
        }
    }

    fn run_with(faults: &[(u64, Fault)], seconds: u64, change: impl FnOnce(&mut Fake)) -> Outcome {
        let (writer, mut reader) = capture_ring(2, (seconds + 5) as usize * 48_000, 32);
        let shared = Arc::new(Shared {
            writer: Mutex::new(Some(writer)),
            stop: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            overload: AtomicBool::new(false),
            leapt: AtomicBool::new(false),
        });
        let mut fake = Fake {
            time: 1000,
            end: seconds * SECOND,
            faults: faults.to_vec(),
            start: 1000,
            read: 0,
            error: None,
            frozen: None,
            short: usize::MAX,
            restarts_work: true,
            plan: PLAN,
            shared: shared.clone(),
        };
        change(&mut fake);
        let plan = fake.plan;
        let mut capture = Capture::new(fake, plan, shared.clone());
        capture.run();
        let (blocks, gap) = read(&mut reader);
        Outcome {
            blocks,
            gap,
            ended_at: capture.device.time,
            stopped: shared.stop.load(Ordering::Relaxed),
            events: (shared.overload.load(Ordering::Relaxed), shared.leapt.load(Ordering::Relaxed)),
        }
    }

    fn run(faults: &[(u64, Fault)], seconds: u64) -> Outcome {
        run_with(faults, seconds, |_| {})
    }

    /// Every block must be whole: its samples follow each other on both channels.
    fn read(reader: &mut CaptureReader) -> (Vec<(u64, i32)>, u64) {
        let (mut blocks, mut place, mut gap, mut samples) = (Vec::new(), 0, 0, Vec::new());
        while let Some(header) = reader.pop_into(&mut samples) {
            place += header.gap_before;
            gap += header.gap_before;
            blocks.push((place, samples[0]));
            place += u64::from(header.frames);
            for (index, frame) in samples.chunks(2).enumerate() {
                assert_eq!(frame, [samples[0] + index as i32, -samples[0] - index as i32], "a damaged block");
            }
            samples.clear();
        }
        (blocks, gap)
    }

    #[test]
    fn a_good_device_loses_nothing() {
        let got = run(&[], 60);
        assert!(got.stopped && got.gap == 0 && got.events == (false, false));
        assert!(got.shifts().iter().all(|&shift| shift == 0));
        assert!(got.blocks.last().unwrap().0 > 59 * SECOND);
    }

    #[test]
    fn short_reads_and_stalls_within_the_buffer_lose_nothing() {
        let got = run_with(&[(5 * SECOND, Fault::Stall(7000)), (6 * SECOND + 500, Fault::Stall(7000))], 10, |fake| {
            fake.short = 300;
        });
        assert!(got.stopped && got.gap == 0 && got.events == (false, false));
        assert!(got.shifts().iter().all(|&shift| shift == 0));
    }

    /// Wherever in the loop the thread is held up, the block that is read then included.
    #[test]
    fn a_stall_longer_than_the_buffer_is_measured_to_the_frame() {
        for offset in 0..130 {
            let got = run_with(&[(SECOND + offset, Fault::Stall(1500))], 2, |fake| {
                (fake.plan.period, fake.plan.buffer) = (64, 512);
            });
            assert!(got.stopped && got.events == (true, false));
            assert!(got.shifts().iter().all(|&shift| shift == 0), "offset {offset}");
            // What was still in the buffer is kept.
            assert!((1500 - 512..1500 - 512 + 200).contains(&got.gap), "{}", got.gap);
        }
    }

    #[test]
    fn an_overrun_and_a_suspend_are_measured_by_the_clock() {
        for (fault, least) in [(Fault::Overrun, 200), (Fault::Suspend(20 * SECOND), 20 * SECOND)] {
            let got = run(&[(5 * SECOND, fault), (40 * SECOND, fault)], 80);
            assert!(got.stopped && got.events == (true, false));
            assert!(got.gap >= 2 * least && got.gap < 2 * least + 5000, "{}", got.gap);
            // Within 2 ms of its place.
            assert!(got.shifts().iter().all(|&shift| shift.abs() < 100), "{:?}", got.shifts().iter().max());
        }
    }

    #[test]
    fn a_device_that_stops_on_a_full_buffer_is_started_again() {
        let faults = [(5 * SECOND, Fault::Stall(20_000)), (5 * SECOND, Fault::Overrun)];
        let got = run_with(&faults, 10, |fake| fake.plan.free_running = false);
        assert!(got.stopped && got.gap >= 20_000 && got.gap < 23_000, "{}", got.gap);
        assert!(got.shifts().iter().all(|&shift| shift.abs() < 100));
    }

    #[test]
    fn audio_that_vanishes_is_shown_and_no_silence_is_made_up() {
        let got = run(&[(10 * SECOND, Fault::Vanish(500))], 20);
        assert!(got.stopped && got.gap == 0 && got.events == (false, true));
    }

    #[test]
    fn an_unplugged_device_ends_the_thread_at_once() {
        let got = run(&[(5 * SECOND, Fault::Unplug)], 60);
        assert!(!got.stopped && got.gap == 0);
        assert!(got.ended_at < 5 * SECOND + 2000);
        assert!(got.blocks.last().unwrap().0 > 5 * SECOND - 4000);
    }

    #[test]
    fn a_long_sleep_and_a_device_that_cannot_be_started_ask_to_be_opened_again() {
        for fault in [Fault::Suspend(61 * SECOND), Fault::Stall(62 * SECOND)] {
            let got = run(&[(5 * SECOND, fault)], 200);
            assert!(!got.stopped && got.gap == 0);
        }
        let got = run_with(&[(5 * SECOND, Fault::Overrun)], 60, |fake| fake.restarts_work = false);
        assert!(!got.stopped && got.ended_at < 6 * SECOND);
    }

    /// The engine sees that no block comes. What had arrived is handed over.
    #[test]
    fn a_device_that_falls_silent_is_waited_for_without_making_anything_up() {
        let got = run(&[(5 * SECOND, Fault::Freeze)], 20);
        assert!(got.stopped && got.gap == 0 && got.events == (false, false));
        let last = got.blocks.last().unwrap();
        assert!(last.0 > 5 * SECOND - 2100, "{last:?}");
    }

    #[test]
    fn stop_does_not_wait_for_a_device_that_hangs() {
        struct Hangs(mpsc::Receiver<()>);
        impl Device for Hangs {
            fn wait(&mut self, _limit: Duration) -> Result<(), Errno> {
                // Until the test lets go of the other end.
                let _ = self.0.recv();
                Err(libc::ENODEV)
            }
            fn available(&mut self) -> Result<u64, Errno> {
                Ok(0)
            }
            fn read(&mut self, _bytes: &mut [u8]) -> Result<usize, Errno> {
                Ok(0)
            }
            fn restart(&mut self) -> Result<(), Errno> {
                Ok(())
            }
            fn now(&mut self) -> Duration {
                Duration::ZERO
            }
        }
        let (hold, held) = mpsc::channel();
        let (writer, reader) = capture_ring(2, 100, 10);
        let stream = Stream::spawn(Hangs(held), PLAN, writer).unwrap();
        assert!(!stream.events().reopen);
        let since = Instant::now();
        stream.stop();
        assert!(since.elapsed() < CLOSING + Duration::from_secs(5));
        assert!(reader.is_finished(), "the engine waits for the end of the writer");
        drop(hold);
    }
}
