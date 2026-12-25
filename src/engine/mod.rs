//! Owns the device and the recording. The window, the command line and the OBS link only send commands and read `Status`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crate::sink::Format;
use crate::source::StreamInfo;

/// Who started a take, or asks for its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    User,
    Obs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    /// Index of the input, from 0.
    pub input: usize,
    /// Name for the file, as typed; the engine makes it safe.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeConfig {
    pub folder: PathBuf,
    pub tracks: Vec<Track>,
    pub format: Format,
    pub bitrate: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Opens this driver (closing the one that is open) and keeps it open: a lost device is opened again.
    Open {
        driver: String,
    },
    Close,
    Start {
        config: TakeConfig,
        origin: Origin,
    },
    Stop {
        origin: Origin,
    },
    OpenControlPanel,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DeviceState {
    #[default]
    Closed,
    Opening {
        driver: String,
    },
    Running(StreamInfo),
    /// Not usable now; the engine keeps trying.
    Lost {
        driver: String,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeStatus {
    pub folder: PathBuf,
    pub origin: Origin,
    pub elapsed: Duration,
    pub tracks: usize,
    /// Tracks that stopped with an error: file name and reason.
    pub failed: Vec<(String, String)>,
    /// Silence written in place of lost audio, in frames.
    pub lost_frames: u64,
    pub gaps: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeSummary {
    pub status: TakeStatus,
    /// Why it ended, in words for the user.
    pub reason: String,
    /// False when the end was not asked for (device lost, disk full, error).
    pub expected: bool,
}

/// A copy of the engine's state; cheap enough to take for every picture of the window.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    pub device: DeviceState,
    pub take: Option<TakeStatus>,
    pub last_take: Option<TakeSummary>,
    /// How full the ring is, 0.0 to 1.0; near 1.0 the disk or the processor is too slow.
    pub ring_fill: f32,
    /// Free bytes where the take is (or would be) written, when known.
    pub disk_free: Option<u64>,
    /// The last problem, in words for the user.
    pub warning: Option<String>,
}

/// Peak per input since the last look, written by the pump thread and read by the window.
pub struct Meters {
    peaks: Vec<AtomicU32>,
}

impl Meters {
    pub fn new(channels: usize) -> Arc<Self> {
        Arc::new(Self { peaks: (0..channels).map(|_| AtomicU32::new(0)).collect() })
    }

    /// Raises the peak of one input. `value` is linear, 1.0 is full scale.
    pub fn raise(&self, channel: usize, value: f32) {
        if let Some(p) = self.peaks.get(channel) {
            // For positive floats the order of the bits is the order of the values.
            p.fetch_max(value.max(0.0).to_bits(), Ordering::Relaxed);
        }
    }

    /// Returns the peak since the last call and starts again from silence.
    pub fn take(&self, channel: usize) -> f32 {
        self.peaks.get(channel).map_or(0.0, |p| f32::from_bits(p.swap(0, Ordering::Relaxed)))
    }

    pub fn channels(&self) -> usize {
        self.peaks.len()
    }
}
