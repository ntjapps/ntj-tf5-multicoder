//! The built-in test signal: 34 inputs without a mixer.

use crate::capture::CaptureWriter;
use crate::source::{Source, SourceEvents, StreamInfo, TEST_SIGNAL};

pub struct SimSource {
    info: StreamInfo,
}

impl SimSource {
    pub fn new(sample_rate: u32) -> Self {
        let inputs = (1..=34).map(|n| format!("Test {n:02}")).collect();
        Self { info: StreamInfo { driver: TEST_SIGNAL.to_owned(), sample_rate, buffer_frames: 1024, inputs } }
    }
}

impl Source for SimSource {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn start(&mut self, _writer: CaptureWriter) -> anyhow::Result<()> {
        anyhow::bail!("not written yet")
    }

    fn tick(&mut self) -> SourceEvents {
        SourceEvents::default()
    }

    fn open_control_panel(&mut self) -> anyhow::Result<()> {
        anyhow::bail!("the test signal has no settings")
    }

    fn stop(&mut self) {}
}
