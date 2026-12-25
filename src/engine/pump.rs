//! The pump thread: empties the ring all the time, measures the peaks and hands the audio of a take to the encoders.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use super::Meters;
use super::take::{TakeShared, Work};
use crate::capture::{BlockHeader, CaptureReader};

/// No real gap is longer than this; a driver that reports one must not fill the disk with silence.
const MAX_GAP_SECONDS: u64 = 3600;

pub(super) enum PumpCmd {
    Start(Feed),
    /// End the take after the frame with this number, counted from the start of the stream.
    Stop {
        until: u64,
        /// Frames lost by then, as `CaptureStats` counts them.
        lost: u64,
    },
}

/// The pump's end of a take. Dropping it tells the encoders to finish their files.
pub(super) struct Feed {
    pub encoders: Vec<SyncSender<Work>>,
    pub take: Arc<TakeShared>,
}

pub(super) fn run(
    mut reader: CaptureReader,
    commands: &Receiver<PumpCmd>,
    meters: &Meters,
    emptied: &AtomicU64,
    sample_rate: u32,
) {
    let channels = reader.channels();
    let mut block = Vec::new();
    let mut peaks = vec![0u32; channels];
    let mut popped = 0u64;
    // Lost frames of the whole stream: those that a block has told of, and all when the take was stopped.
    let (mut told, mut lost_at_stop) = (0u64, 0u64);
    let mut writer: Option<Writer> = None;
    let mut stop_at = None;
    let mut closing = false;
    loop {
        let stopping_before = stop_at.is_some();
        block.clear();
        // Popped before the commands are read: a take that was asked for before this block arrived gets it.
        let header = reader.pop_into(&mut block);
        loop {
            match commands.try_recv() {
                Ok(PumpCmd::Start(feed)) => writer = Some(Writer::new(feed, channels, sample_rate, told)),
                Ok(PumpCmd::Stop { until, lost }) => (stop_at, lost_at_stop) = (Some(until), lost),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !closing {
                        closing = true;
                        stop_at = stop_at.or(Some(reader.stats().frames.load(Ordering::Relaxed)));
                    }
                    break;
                }
            }
        }
        if let Some(header) = header {
            measure(&block, &mut peaks, meters);
            told += header.gap_before;
            if let Some(writer) = &mut writer
                && stop_at.is_none_or(|until| popped < until)
            {
                writer.add(header, &block);
                writer.told = told;
            }
            popped += u64::from(header.frames);
            emptied.store(popped, Ordering::Relaxed);
        }
        if stop_at.is_some_and(|until| popped >= until) || (stopping_before && header.is_none()) {
            if let Some(mut writer) = writer.take() {
                writer.flush();
                let missing = lost_at_stop.saturating_sub(writer.told);
                if missing > 0 {
                    writer.feed.take.cut_off(missing);
                }
            }
            stop_at = None;
            if closing {
                return;
            }
        }
        if header.is_none() {
            if closing && writer.is_none() {
                return;
            }
            if let Some(writer) = &mut writer
                && writer.waiting_since.elapsed() > Duration::from_millis(200)
            {
                writer.flush();
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn measure(block: &[i32], peaks: &mut [u32], meters: &Meters) {
    peaks.fill(0);
    for frame in block.chunks_exact(peaks.len()) {
        for (peak, sample) in peaks.iter_mut().zip(frame) {
            *peak = (*peak).max(sample.unsigned_abs());
        }
    }
    for (channel, peak) in peaks.iter().enumerate() {
        meters.raise(channel, *peak as f32 / 2_147_483_648.0);
    }
}

/// Collects the blocks of a take into chunks and sends every encoder the same ones, so that all tracks get exactly the
/// same number of samples.
struct Writer {
    feed: Feed,
    sample_rate: u32,
    chunk: Vec<i32>,
    /// Samples in 100 ms.
    full: usize,
    waiting_since: Instant,
    first: bool,
    /// Lost frames of the stream up to the last block of the take.
    told: u64,
}

impl Writer {
    fn new(feed: Feed, channels: usize, sample_rate: u32, told: u64) -> Self {
        let full = sample_rate as usize / 10 * channels;
        Self { feed, sample_rate, chunk: Vec::new(), full, waiting_since: Instant::now(), first: true, told }
    }

    fn add(&mut self, header: BlockHeader, samples: &[i32]) {
        // What was lost before the first block was lost before the take.
        if header.gap_before > 0 && !self.first {
            self.flush();
            let frames = header.gap_before.min(u64::from(self.sample_rate) * MAX_GAP_SECONDS);
            self.feed.take.gap(header.gap_before, frames);
            self.send(&Work::Silence(frames));
        }
        self.first = false;
        if self.chunk.is_empty() {
            self.waiting_since = Instant::now();
            // Exactly what a chunk needs: many of them may wait in the queues.
            self.chunk.reserve_exact(self.full + samples.len());
        }
        self.chunk.extend_from_slice(samples);
        self.feed.take.frames.fetch_add(u64::from(header.frames), Ordering::Relaxed);
        if self.chunk.len() >= self.full {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.chunk.is_empty() {
            return;
        }
        let chunk = std::mem::take(&mut self.chunk);
        self.send(&Work::Audio(Arc::new(chunk)));
    }

    /// Waits while an encoder's queue is full: a slow disk fills the ring.
    fn send(&self, work: &Work) {
        for encoder in &self.feed.encoders {
            // An encoder that is gone is noticed by the control thread.
            let _ = encoder.send(work.clone());
        }
    }
}
