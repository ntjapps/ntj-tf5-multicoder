//! One PCM of ALSA: opening, settings, and the calls that the capture thread makes.

use std::time::Duration;

use alsa::pcm::{Access, Format as AlsaFormat, HwParams, PCM, Type};
use alsa::{Direction, ValueOr};
use anyhow::{Context, anyhow, bail, ensure};

use super::sample::Format;
use super::stream::{Device, Errno, Plan};
use crate::source::MAX_CHANNELS;

/// Short enough for the meters, long enough for a loaded computer.
const PERIOD: i64 = 1024;

/// Best first.
const FORMATS: [(AlsaFormat, Format); 4] = [
    (AlsaFormat::S32LE, Format::Int32),
    (AlsaFormat::S24LE, Format::Int24),
    (AlsaFormat::S243LE, Format::Int24Packed),
    (AlsaFormat::S16LE, Format::Int16),
];

pub const NOT_ALLOWED: &str =
    "you are not allowed to use audio devices. Run \"sudo usermod -aG audio $USER\", then log out and in again";

pub struct Pcm(PCM);

impl Pcm {
    pub fn open(address: &str, sample_rate: u32) -> anyhow::Result<(Self, Plan)> {
        // Without waiting, also not for another program to let go of the device.
        let pcm = PCM::new(address, Direction::Capture, true).map_err(refused)?;
        let hw = HwParams::any(&pcm).map_err(refused)?;
        let mut rates = vec![sample_rate, 48_000, 44_100];
        rates.retain(|&rate| matches!(rate, 44_100 | 48_000) && hw.test_rate(rate).is_ok());
        rates.dedup();
        if rates.is_empty() {
            let (least, most) = (hw.get_rate_min().map_err(refused)?, hw.get_rate_max().map_err(refused)?);
            let runs = if least == most { format!("{least}") } else { format!("{least} to {most}") };
            bail!(
                "the device runs at {runs} Hz, but only 44100 and 48000 Hz can be recorded; change the rate on the mixer"
            );
        }
        drop(hw);
        // A device may offer a rate and refuse it all the same, because its clock is set to the other one.
        let mut reason = None;
        for rate in rates {
            match set_up(&pcm, rate) {
                Ok(plan) => return Ok((Self(pcm), plan)),
                Err(error) => reason = reason.or(Some(error)),
            }
        }
        Err(reason.unwrap_or_else(|| anyhow!("the device could not be set up")))
    }

    pub fn start(&self) -> anyhow::Result<()> {
        self.0.start().map_err(refused)
    }
}

fn set_up(pcm: &PCM, rate: u32) -> anyhow::Result<Plan> {
    let hw = HwParams::any(pcm).map_err(refused)?;
    // If the address is a plugin after all: the rate of the device itself, or none.
    hw.set_rate_resample(false).map_err(refused)?;
    hw.set_access(Access::RWInterleaved).context("the device cannot deliver its channels in one stream")?;
    hw.set_rate(rate, ValueOr::Nearest).map_err(refused)?;
    let channels = hw.get_channels_max().map_err(refused)?;
    ensure!(channels > 0, "the device has no inputs");
    ensure!(
        channels as usize <= MAX_CHANNELS,
        "the device has {channels} inputs, but at most {MAX_CHANNELS} can be recorded"
    );
    hw.set_channels(channels).map_err(refused)?;
    let (alsa_format, format) = FORMATS
        .into_iter()
        .find(|(format, _)| hw.test_format(*format).is_ok())
        .context("the device has a sample format which this program cannot read")?;
    hw.set_format(alsa_format).map_err(refused)?;
    // With a single period the device writes into the block that is being read.
    hw.set_periods_min(2, ValueOr::Nearest).map_err(refused)?;
    hw.set_period_size_near(PERIOD, ValueOr::Nearest).map_err(refused)?;
    // About a second. The kernel gives less for many channels: 34 on USB get about 160 ms.
    hw.set_buffer_size_near(i64::from(rate)).map_err(refused)?;
    pcm.hw_params(&hw).map_err(refused)?;
    drop(hw);

    // What the device really does now.
    let hw = pcm.hw_params_current().map_err(refused)?;
    let rate = hw.get_rate().map_err(refused)?;
    ensure!(matches!(rate, 44_100 | 48_000), "the device runs at {rate} Hz; set it to 48000 Hz");
    ensure!(hw.get_channels().map_err(refused)? == channels, "the device changed its number of inputs");
    let (period, buffer) = (hw.get_period_size().map_err(refused)?, hw.get_buffer_size().map_err(refused)?);
    ensure!(period > 0 && buffer >= period, "the device reports a buffer of {buffer} samples");

    let sw = pcm.sw_params_current().map_err(refused)?;
    sw.set_avail_min(period).map_err(refused)?;
    // The hardware goes on when its buffer is full, and only the oldest audio is overwritten: its count then says
    // exactly how much. Stopping would lose the whole buffer. The plugins of ALSA have no such count.
    let free_running = pcm.get_type().is_ok_and(|kind| kind == Type::Hw);
    if free_running {
        sw.set_stop_threshold(sw.get_boundary().map_err(refused)?).map_err(refused)?;
    }
    pcm.sw_params(&sw).map_err(refused)?;
    pcm.prepare().map_err(refused)?;
    Ok(Plan { rate, channels: channels as usize, period: period as usize, buffer: buffer as u64, format, free_running })
}

/// What the user can do about it.
fn refused(error: alsa::Error) -> anyhow::Error {
    match error.errno() {
        libc::EBUSY => anyhow!(
            "another program is using the device. Close all programs that play or record sound. If that does not help, \
             the desktop itself holds it: switch this device off in the sound settings (in pavucontrol: \
             Configuration, profile Off)"
        ),
        libc::EACCES | libc::EPERM => anyhow!(NOT_ALLOWED),
        libc::ENOENT | libc::ENODEV => anyhow!("the device was not found. Is it on and connected?"),
        code => anyhow!("the device refused: {}", std::io::Error::from_raw_os_error(code)),
    }
}

impl Device for Pcm {
    fn wait(&mut self, limit: Duration) -> Result<(), Errno> {
        self.0.wait(Some(limit.as_millis() as u32)).map(drop).map_err(|e| e.errno())
    }

    fn available(&mut self) -> Result<u64, Errno> {
        self.0.avail().map(|frames| frames.max(0) as u64).map_err(|e| e.errno())
    }

    fn read(&mut self, bytes: &mut [u8]) -> Result<usize, Errno> {
        self.0.io_bytes().readi(bytes).map_err(|e| e.errno())
    }

    fn restart(&mut self) -> Result<(), Errno> {
        // Also right after a suspend. The kernel's "resume" would save little, and USB devices do not have it.
        self.0.prepare().and_then(|()| self.0.start()).map_err(|e| e.errno())
    }

    fn now(&mut self) -> Duration {
        // The raw clock is not pushed about by the time service; the other two differ by the time asleep.
        // In this order an interruption in between makes the time late, which the timeline allows for, never early.
        let awake = clock(libc::CLOCK_MONOTONIC);
        let asleep = clock(libc::CLOCK_BOOTTIME).saturating_sub(awake);
        clock(libc::CLOCK_MONOTONIC_RAW) + asleep
    }
}

fn clock(which: libc::clockid_t) -> Duration {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a place for the result. These clocks are always there, and a failure would leave the zeros.
    unsafe { libc::clock_gettime(which, &mut time) };
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

/// Lets the current thread go before all normal ones. Most systems allow it to members of the group `audio` only;
/// without it the buffer of the device has to be enough.
pub fn raise_thread_priority() {
    // SAFETY: a plain structure of numbers, for which zero is a value.
    let mut param: libc::sched_param = unsafe { std::mem::zeroed() };
    // Below the sound servers and the interrupt threads.
    param.sched_priority = 10;
    // SAFETY: 0 is the current thread, and the structure lives during the call.
    unsafe { libc::sched_setscheduler(0, libc::SCHED_FIFO, &param) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_says_what_to_do() {
        let said = |code| refused(alsa::Error::new("snd_pcm_open", code)).to_string();
        assert!(said(libc::EBUSY).contains("another program"));
        assert!(said(libc::EACCES).contains("not allowed"));
        assert!(said(libc::ENODEV).contains("connected"));
        assert!(said(libc::EIO).contains("refused"));
    }

    #[test]
    fn the_clock_goes_on() {
        let first = clock(libc::CLOCK_MONOTONIC_RAW);
        std::thread::sleep(Duration::from_millis(5));
        assert!(clock(libc::CLOCK_MONOTONIC_RAW) - first >= Duration::from_millis(4));
        assert!(clock(libc::CLOCK_BOOTTIME) > Duration::ZERO);
    }
}
