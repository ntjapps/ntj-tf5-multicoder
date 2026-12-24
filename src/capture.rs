//! The path from the audio callback to the engine: one lock-free ring that carries whole blocks of all channels, and a
//! second one with a header per block. What is lost is therefore lost on every channel at the same place, and the
//! header of the next block says how much it was.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rtrb::{Consumer, Producer, RingBuffer};

/// One block of the driver.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlockHeader {
    /// Frames (samples per channel) in this block.
    pub frames: u32,
    /// Frames that were lost just before this block. The engine writes this much silence to every track.
    pub gap_before: u64,
}

/// Counters that every thread may read.
#[derive(Debug, Default)]
pub struct CaptureStats {
    /// Frames that reached the ring.
    pub frames: AtomicU64,
    /// Blocks that the callback delivered (also those that did not fit). The watchdog looks at this.
    pub blocks: AtomicU64,
    /// Frames lost because the ring was full.
    pub overflow_frames: AtomicU64,
    /// Frames lost before they reached us (a jump in the driver's sample position).
    pub driver_gap_frames: AtomicU64,
}

/// Callback side. Real-time safe: `push` does not allocate, lock or panic.
pub struct CaptureWriter {
    samples: Producer<i32>,
    headers: Producer<BlockHeader>,
    channels: usize,
    pending_gap: u64,
    stats: Arc<CaptureStats>,
}

/// Pump side.
pub struct CaptureReader {
    samples: Consumer<i32>,
    headers: Consumer<BlockHeader>,
    channels: usize,
    capacity_samples: usize,
    stats: Arc<CaptureStats>,
}

/// Creates both ends. `capacity_frames` is what the ring holds per channel, `min_block` the smallest block expected.
pub fn capture_ring(channels: usize, capacity_frames: usize, min_block: usize) -> (CaptureWriter, CaptureReader) {
    assert!(channels > 0 && capacity_frames > 0 && min_block > 0);
    let capacity_samples = channels * capacity_frames;
    let (mut sp, mut sc) = RingBuffer::new(capacity_samples);
    // Touch every page once, so that the callback never takes a page fault for it.
    if let Ok(chunk) = sp.write_chunk(capacity_samples) {
        chunk.commit_all();
    }
    if let Ok(chunk) = sc.read_chunk(capacity_samples) {
        chunk.commit_all();
    }
    let (hp, hc) = RingBuffer::new(capacity_frames.div_ceil(min_block) + 1);
    let stats = Arc::new(CaptureStats::default());
    (
        CaptureWriter { samples: sp, headers: hp, channels, pending_gap: 0, stats: stats.clone() },
        CaptureReader { samples: sc, headers: hc, channels, capacity_samples, stats },
    )
}

impl CaptureWriter {
    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn stats(&self) -> &Arc<CaptureStats> {
        &self.stats
    }

    /// Hands over one block: `interleaved` holds `frames * channels` samples, `driver_gap` the frames the driver lost
    /// before it. A block that does not fit is dropped as a whole and counted.
    pub fn push(&mut self, interleaved: &[i32], driver_gap: u64) {
        let frames = (interleaved.len() / self.channels) as u64;
        self.stats.blocks.fetch_add(1, Ordering::Relaxed);
        if driver_gap > 0 {
            self.stats.driver_gap_frames.fetch_add(driver_gap, Ordering::Relaxed);
            self.pending_gap += driver_gap;
        }
        if frames == 0 {
            return;
        }
        let samples = &interleaved[..frames as usize * self.channels];
        if self.headers.slots() == 0 || self.samples.push_entire_slice(samples).is_err() {
            self.stats.overflow_frames.fetch_add(frames, Ordering::Relaxed);
            self.pending_gap += frames;
            return;
        }
        // The samples are in the ring before their header, so the reader never sees a header without them.
        if self.headers.push(BlockHeader { frames: frames as u32, gap_before: self.pending_gap }).is_ok() {
            self.pending_gap = 0;
        }
        self.stats.frames.fetch_add(frames, Ordering::Relaxed);
    }
}

impl CaptureReader {
    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn stats(&self) -> &Arc<CaptureStats> {
        &self.stats
    }

    /// How full the ring is, 0.0 to 1.0.
    pub fn fill(&self) -> f32 {
        self.samples.slots() as f32 / self.capacity_samples as f32
    }

    /// The writer is gone and everything was read.
    pub fn is_finished(&self) -> bool {
        self.headers.is_abandoned() && self.headers.is_empty()
    }

    /// Appends the next block to `out` (interleaved) and returns its header, or `None` when there is none yet.
    pub fn pop_into(&mut self, out: &mut Vec<i32>) -> Option<BlockHeader> {
        let header = self.headers.pop().ok()?;
        let n = header.frames as usize * self.channels;
        // Cannot fail: the writer commits the samples before the header.
        if let Ok(chunk) = self.samples.read_chunk(n) {
            let (a, b) = chunk.as_slices();
            out.extend_from_slice(a);
            out.extend_from_slice(b);
            chunk.commit_all();
        }
        Some(header)
    }
}
