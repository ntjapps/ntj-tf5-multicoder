//! One track as a mono, constant bitrate MP3, encoded with LAME.
//!
//! The first frame of the file is an Info tag that says how much of the start is encoder delay. LAME writes an empty
//! frame there and fills it in at the end; a file left like that plays 47 ms late. So the tag is filled in early and
//! kept up to date, and a file cut off by a crash still lines up with its neighbours.

use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use mp3lame_encoder::{Bitrate, Builder, Encoder, FlushGap, Mode, MonoPcm, Quality, max_required_buffer_size};

use super::{TrackSink, TrackSpec, create_file};

/// Samples per call into LAME, so that the output buffer stays small.
const BLOCK: usize = 8 * 1152;

pub struct Mp3Sink {
    file: File,
    encoder: Encoder,
    buffer: Vec<u8>,
    /// Bytes of audio frames in the file.
    written: u64,
    samples: u64,
    sample_rate: u32,
    tagged: bool,
}

impl Mp3Sink {
    pub fn create(path: &Path, spec: TrackSpec) -> io::Result<Self> {
        // The encoder first: settings that LAME refuses must not leave an empty file behind.
        let encoder = encoder(spec)?;
        let file = create_file(path)?;
        Ok(Self {
            file,
            encoder,
            buffer: Vec::new(),
            written: 0,
            samples: 0,
            sample_rate: spec.sample_rate,
            tagged: false,
        })
    }

    /// Makes room for `size` bytes. LAME checks the size of its output only when there is spare room to check against.
    fn reserve(&mut self, size: usize) {
        self.buffer.clear();
        self.buffer.reserve(size);
    }

    fn put(&mut self) -> io::Result<()> {
        self.file.write_all(&self.buffer)?;
        self.written += self.buffer.len() as u64;
        Ok(())
    }

    /// Rewrites the first frame with what is known now. Does nothing while LAME has not produced enough for it.
    fn write_tag(&mut self) -> io::Result<()> {
        let size = self.encoder.lame_tag_size();
        if size == 0 || self.written < size as u64 {
            return Ok(());
        }
        self.reserve(size);
        if self.encoder.lame_tag_encode_to_vec(&mut self.buffer).is_none() {
            return Ok(());
        }
        self.file.seek(SeekFrom::Start(0))?;
        let result = self.file.write_all(&self.buffer);
        // Back to the end also after a failure, or the next block would overwrite audio.
        self.file.seek(SeekFrom::End(0))?;
        result?;
        self.tagged = true;
        Ok(())
    }
}

fn encoder(spec: TrackSpec) -> io::Result<Encoder> {
    let bitrate = match spec.bitrate {
        128 => Bitrate::Kbps128,
        160 => Bitrate::Kbps160,
        192 => Bitrate::Kbps192,
        256 => Bitrate::Kbps256,
        320 => Bitrate::Kbps320,
        other => return Err(invalid(format!("MP3 at {other} kbps is not offered"))),
    };
    // Other rates LAME would silently resample.
    let rate = match NonZeroU32::new(spec.sample_rate) {
        Some(rate) if matches!(spec.sample_rate, 32_000 | 44_100 | 48_000) => rate,
        _ => return Err(invalid(format!("MP3 cannot hold {} Hz", spec.sample_rate))),
    };
    // LAME fills some tables shared by all encoders while one is set up.
    static SETUP: Mutex<()> = Mutex::new(());
    let _guard = SETUP.lock().unwrap_or_else(PoisonError::into_inner);
    let mut builder = Builder::new().ok_or_else(|| io::Error::other("LAME could not start"))?;
    builder
        .set_num_channels(1)
        .and_then(|()| builder.set_sample_rate(rate.get()))
        .and_then(|()| builder.set_output_sample_rate(Some(rate)))
        .and_then(|()| builder.set_mode(Mode::Mono))
        .and_then(|()| builder.set_brate(bitrate))
        .and_then(|()| builder.set_quality(Quality::Good))
        .and_then(|()| builder.set_to_write_vbr_tag(true))
        .map_err(lame_error)?;
    builder.build().map_err(lame_error)
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn lame_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("MP3 encoder: {error}"))
}

impl TrackSink for Mp3Sink {
    fn write(&mut self, samples: &[i32]) -> io::Result<()> {
        for block in samples.chunks(BLOCK) {
            self.reserve(max_required_buffer_size(block.len()));
            self.encoder.encode_to_vec(MonoPcm(block), &mut self.buffer).map_err(lame_error)?;
            self.put()?;
            self.samples += block.len() as u64;
        }
        // Do not wait for the first checkpoint: after one second the tag can be there.
        if !self.tagged && self.samples >= u64::from(self.sample_rate) {
            self.write_tag()?;
        }
        Ok(())
    }

    fn checkpoint(&mut self) -> io::Result<()> {
        self.write_tag()
    }

    fn sync_handle(&self) -> io::Result<File> {
        self.file.try_clone()
    }

    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.reserve(max_required_buffer_size(0));
        // `FlushGap` keeps the last samples; `FlushNoGap` would drop them.
        let flushed =
            self.encoder.flush_to_vec::<FlushGap>(&mut self.buffer).map_err(lame_error).and_then(|_| self.put());
        // Whatever failed, tag and flush what is there.
        let tagged = self.write_tag();
        let synced = self.file.sync_all();
        flushed.and(tagged).and(synced)
    }
}
