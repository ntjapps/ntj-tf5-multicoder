//! The built-in test signal: 34 inputs without a mixer, each with its own tone and a slowly moving level.

use std::f64::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::capture::CaptureWriter;
use crate::source::{Source, SourceEvents, StreamInfo, TEST_SIGNAL};

const CHANNELS: usize = 34;
const BUFFER_FRAMES: u32 = 1024;

pub struct SimSource {
    info: StreamInfo,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SimSource {
    pub fn new(sample_rate: u32) -> Self {
        let inputs = (1..=CHANNELS).map(|n| format!("Test {n:02}")).collect();
        let sample_rate = if sample_rate == 44_100 { 44_100 } else { 48_000 };
        let info = StreamInfo { driver: TEST_SIGNAL.to_owned(), sample_rate, buffer_frames: BUFFER_FRAMES, inputs };
        Self { info, stop: Arc::new(AtomicBool::new(false)), thread: None }
    }
}

impl Source for SimSource {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn start(&mut self, writer: CaptureWriter) -> anyhow::Result<()> {
        anyhow::ensure!(self.thread.is_none(), "the test signal is running already");
        anyhow::ensure!(writer.channels() == CHANNELS, "the test signal has {CHANNELS} inputs");
        self.stop.store(false, Ordering::Relaxed);
        let stop = self.stop.clone();
        let rate = self.info.sample_rate;
        self.thread = Some(thread::Builder::new().name("test signal".into()).spawn(move || run(writer, rate, &stop))?);
        Ok(())
    }

    fn tick(&mut self) -> SourceEvents {
        SourceEvents::default()
    }

    fn open_control_panel(&mut self) -> anyhow::Result<()> {
        anyhow::bail!("the test signal has no settings")
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            // A panic there has ended the signal, which is all that is wanted here.
            let _ = thread.join();
        }
    }
}

impl Drop for SimSource {
    fn drop(&mut self) {
        Source::stop(self);
    }
}

/// Delivers blocks at the pace of a real device until asked to stop.
fn run(mut writer: CaptureWriter, rate: u32, stop: &AtomicBool) {
    let rate_f = f64::from(rate);
    let frames = BUFFER_FRAMES as usize;
    let mut block = vec![0i32; frames * CHANNELS];
    let mut phase = [0.0f64; CHANNELS];
    // A semitone apart, from 220 Hz.
    let step: [f64; CHANNELS] = std::array::from_fn(|c| TAU * 220.0 * (c as f64 / 12.0).exp2() / rate_f);
    let start = Instant::now();
    let mut sent = 0u64;
    while !stop.load(Ordering::Relaxed) {
        let due = start + Duration::from_secs_f64((sent + u64::from(BUFFER_FRAMES)) as f64 / rate_f);
        let now = Instant::now();
        let mut gap = 0;
        if now < due {
            thread::sleep(due - now);
        } else if now - due > Duration::from_secs(1) {
            // The computer was asleep or stalled: report it as lost audio, as a driver would.
            gap = ((now - due).as_secs_f64() * rate_f) as u64;
            sent += gap;
        }
        let seconds = sent as f64 / rate_f;
        for (c, (phase, step)) in phase.iter_mut().zip(step).enumerate() {
            let swing = (seconds * TAU / (3 + c % 5) as f64 + c as f64).sin();
            let level = (0.25 + 0.22 * swing) * f64::from(i32::MAX);
            for frame in block.as_chunks_mut::<CHANNELS>().0 {
                frame[c] = (phase.sin() * level) as i32;
                *phase += step;
            }
            *phase %= TAU;
        }
        writer.push(&block, gap);
        sent += u64::from(BUFFER_FRAMES);
    }
}
