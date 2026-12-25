//! Writes one track to one file.

use std::fs::File;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub mod mp3;
pub mod wav;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Mp3,
    Wav,
}

pub const MP3_BITRATES: [u32; 5] = [128, 160, 192, 256, 320];
pub const DEFAULT_MP3_BITRATE: u32 = 192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackSpec {
    pub format: Format,
    /// kbit/s, MP3 only. One of `MP3_BITRATES`.
    pub bitrate: u32,
    pub sample_rate: u32,
}

impl TrackSpec {
    pub fn extension(&self) -> &'static str {
        match self.format {
            Format::Mp3 => "mp3",
            Format::Wav => "wav",
        }
    }

    /// Bytes per second of one track.
    pub fn bytes_per_second(&self) -> u64 {
        match self.format {
            Format::Mp3 => u64::from(self.bitrate) * 1000 / 8,
            Format::Wav => u64::from(self.sample_rate) * 3,
        }
    }
}

/// One mono file. Used by one encoder thread.
pub trait TrackSink: Send {
    /// Appends mono samples, full scale `i32`.
    fn write(&mut self, samples: &[i32]) -> std::io::Result<()>;
    /// Makes what was written so far playable if the program died now (hands buffers to the OS, corrects a header).
    /// Called about every 2 seconds. Does not wait for the disk.
    fn checkpoint(&mut self) -> std::io::Result<()>;
    /// A second handle of the file, for the thread that flushes to the disk.
    fn sync_handle(&self) -> std::io::Result<File>;
    /// Ends the file: last samples, header, flush to the disk.
    fn finish(self: Box<Self>) -> std::io::Result<()>;
}

/// Creates a file that other programs can read, but not delete, rename or change, as long as it is open.
pub fn create_file(path: &Path) -> std::io::Result<File> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ);
    }
    options.open(path)
}

/// Creates the file. An existing file is an error, never overwritten.
pub fn create(path: &Path, spec: TrackSpec) -> std::io::Result<Box<dyn TrackSink>> {
    match spec.format {
        Format::Mp3 => Ok(Box::new(mp3::Mp3Sink::create(path, spec)?)),
        Format::Wav => Ok(Box::new(wav::WavSink::create(path, spec)?)),
    }
}
