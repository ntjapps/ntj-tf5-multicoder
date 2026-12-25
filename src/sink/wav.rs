//! One track as a mono 24 bit WAV.
//!
//! The header has 80 bytes from the start: a `JUNK` chunk keeps the room that RF64 needs for its 64 bit sizes, so a
//! file that grows past 4 GB only has its header rewritten.

use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;

use super::{TrackSink, TrackSpec, create_file};

/// Bytes before the first sample.
pub const HEADER_LEN: usize = 80;
/// Samples converted and written at a time.
const BLOCK: usize = 16 * 1024;

/// The header of a file that holds `data_bytes` of samples (without the pad byte that follows an odd count).
pub fn header(sample_rate: u32, data_bytes: u64) -> [u8; HEADER_LEN] {
    // Everything after the size field itself.
    let riff_size = (HEADER_LEN as u64 - 8).saturating_add(data_bytes).saturating_add(data_bytes & 1);
    let large = riff_size > u64::from(u32::MAX);
    let size32 = |size: u64| if large { u32::MAX } else { size as u32 };

    let mut h = [0u8; HEADER_LEN];
    let mut put = |at: usize, bytes: &[u8]| h[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, if large { b"RF64" } else { b"RIFF" });
    put(4, &size32(riff_size).to_le_bytes());
    put(8, b"WAVE");
    put(12, if large { b"ds64" } else { b"JUNK" });
    put(16, &28u32.to_le_bytes());
    if large {
        put(20, &riff_size.to_le_bytes());
        put(28, &data_bytes.to_le_bytes());
        put(36, &(data_bytes / 3).to_le_bytes());
    }
    put(48, b"fmt ");
    put(52, &16u32.to_le_bytes());
    put(56, &1u16.to_le_bytes()); // PCM
    put(58, &1u16.to_le_bytes()); // channels
    put(60, &sample_rate.to_le_bytes());
    put(64, &sample_rate.saturating_mul(3).to_le_bytes());
    put(68, &3u16.to_le_bytes()); // bytes per frame
    put(70, &24u16.to_le_bytes());
    put(72, b"data");
    put(76, &size32(data_bytes).to_le_bytes());
    h
}

pub struct WavSink {
    file: File,
    sample_rate: u32,
    /// Bytes of whole blocks in the file.
    data: u64,
    buffer: Vec<u8>,
}

impl WavSink {
    pub fn create(path: &Path, spec: TrackSpec) -> io::Result<Self> {
        let mut file = create_file(path)?;
        if let Err(e) = file.write_all(&header(spec.sample_rate, 0)) {
            drop(file);
            let _ = fs::remove_file(path);
            return Err(e);
        }
        Ok(Self { file, sample_rate: spec.sample_rate, data: 0, buffer: Vec::new() })
    }

    /// Where the next sample goes.
    fn end(&self) -> u64 {
        HEADER_LEN as u64 + self.data
    }

    /// Makes the file on disk complete: pad byte and header. The position is at the end of the samples afterwards.
    fn patch(&mut self) -> io::Result<()> {
        let end = self.end();
        // The next samples overwrite the pad byte.
        let padded = if self.data % 2 == 1 {
            self.file.seek(SeekFrom::Start(end)).and_then(|_| self.file.write_all(&[0]))
        } else {
            Ok(())
        };
        let written =
            self.file.seek(SeekFrom::Start(0)).and_then(|_| self.file.write_all(&header(self.sample_rate, self.data)));
        let back = self.file.seek(SeekFrom::Start(end)).map(drop);
        padded.and(written).and(back)
    }
}

impl TrackSink for WavSink {
    fn write(&mut self, samples: &[i32]) -> io::Result<()> {
        for block in samples.chunks(BLOCK) {
            self.buffer.clear();
            // The upper 24 bits of each sample.
            self.buffer.extend(block.iter().flat_map(|s| {
                let [_, a, b, c] = s.to_le_bytes();
                [a, b, c]
            }));
            if let Err(e) = self.file.write_all(&self.buffer) {
                // Part of the block may be there: the next one has to start on a sample again.
                let _ = self.file.seek(SeekFrom::Start(self.end()));
                return Err(e);
            }
            self.data += self.buffer.len() as u64;
        }
        Ok(())
    }

    fn checkpoint(&mut self) -> io::Result<()> {
        self.patch()
    }

    fn sync_handle(&self) -> io::Result<File> {
        self.file.try_clone()
    }

    fn finish(mut self: Box<Self>) -> io::Result<()> {
        let patched = self.patch();
        // Cuts off what a failed write may have left behind.
        let cut = self.file.set_len(self.end() + (self.data & 1));
        let synced = self.file.sync_all();
        patched.and(cut).and(synced)
    }
}
