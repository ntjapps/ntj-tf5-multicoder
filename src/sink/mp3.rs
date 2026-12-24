//! Mp3 file of one track.

use std::fs::File;
use std::io;
use std::path::Path;

use super::{TrackSink, TrackSpec};

pub struct Mp3Sink {
    file: File,
}

impl Mp3Sink {
    pub fn create(path: &Path, _spec: TrackSpec) -> io::Result<Self> {
        Ok(Self { file: File::create_new(path)? })
    }
}

impl TrackSink for Mp3Sink {
    fn write(&mut self, _samples: &[i32]) -> io::Result<()> {
        Err(io::Error::other("not written yet"))
    }

    fn checkpoint(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn sync_handle(&self) -> io::Result<File> {
        self.file.try_clone()
    }

    fn finish(self: Box<Self>) -> io::Result<()> {
        self.file.sync_all()
    }
}
