//! Records from ALSA, on Linux. The hardware device itself is opened, not a "default" one: nothing resamples, mixes
//! or leaves out channels on the way.

mod cards;
mod pcm;
mod sample;
mod stream;
mod timeline;

use std::fs::File;
use std::io::ErrorKind;
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, anyhow, bail, ensure};

use crate::capture::CaptureWriter;
use crate::source::{Source, SourceEvents, StreamInfo};
use pcm::Pcm;
use stream::{Plan, Stream};

/// The name that was asked for, and the full name of the device that was opened for it last.
static LAST: Mutex<Option<(String, String)>> = Mutex::new(None);

/// Names of the devices that have inputs. Reads two lists of the kernel and opens nothing.
pub fn driver_names() -> Vec<String> {
    cards::list().into_iter().map(|device| device.name).collect()
}

/// Opens the device on this thread, which must stay the only one to use the source.
pub fn open(name: &str, sample_rate: u32) -> anyhow::Result<Box<dyn Source>> {
    let devices = cards::list();
    let last = LAST.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let last = last.as_ref().filter(|(asked, _)| asked == name).map(|(_, full)| full.as_str());
    let device = cards::find(&devices, name, last).map_err(|error| anyhow!("{name}: {error}"))?;
    ensure!(!forbidden(&device.control), "{name}: {}", pcm::NOT_ALLOWED);
    let source = open_pcm(name, &device.address, sample_rate)?;
    *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some((name.to_owned(), device.full.clone()));
    Ok(source)
}

/// ALSA itself says "no such device" when it may not look up the id of a card.
fn forbidden(control: &str) -> bool {
    let opened = File::options().read(true).write(true).open(control);
    opened.is_err_and(|error| error.kind() == ErrorKind::PermissionDenied)
}

/// Opens a PCM by its name in ALSA. Public for the tests, which have no sound card and use the plugins of ALSA.
pub fn open_pcm(name: &str, address: &str, sample_rate: u32) -> anyhow::Result<Box<dyn Source>> {
    // One message with the whole chain: the window shows it as it is.
    let (pcm, plan) = Pcm::open(address, sample_rate).map_err(|error| anyhow!("{name}: {error:#}"))?;
    let info = StreamInfo {
        driver: name.to_owned(),
        sample_rate: plan.rate,
        buffer_frames: plan.period as u32,
        inputs: (1..=plan.channels).map(|n| format!("Input {n}")).collect(),
    };
    Ok(Box::new(AlsaSource { info, plan, pcm: Some(pcm), stream: None }))
}

struct AlsaSource {
    info: StreamInfo,
    plan: Plan,
    /// Until the start, which hands it to the capture thread.
    pcm: Option<Pcm>,
    stream: Option<Stream>,
}

impl Source for AlsaSource {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn start(&mut self, writer: CaptureWriter) -> anyhow::Result<()> {
        ensure!(
            writer.channels() == self.plan.channels,
            "the ring has {} channels, the device has {}",
            writer.channels(),
            self.plan.channels
        );
        let pcm = self.pcm.take().context("the device must be opened again before a start")?;
        pcm.start().context("the device did not start")?;
        self.stream = Some(Stream::spawn(pcm, self.plan, writer)?);
        Ok(())
    }

    fn tick(&mut self) -> SourceEvents {
        self.stream.as_ref().map(Stream::events).unwrap_or_default()
    }

    fn open_control_panel(&mut self) -> anyhow::Result<()> {
        bail!("this device has no settings window; change its settings on the mixer")
    }

    fn stop(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.stop();
        }
    }
}

impl Drop for AlsaSource {
    fn drop(&mut self) {
        Source::stop(self);
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{Permissions, set_permissions};
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_missing_permission_is_told_from_a_missing_device() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_str().unwrap();
        assert!(!forbidden(path) && !forbidden("/dev/snd/not_there"));
        set_permissions(path, Permissions::from_mode(0o000)).unwrap();
        // SAFETY: a call without arguments that cannot fail.
        let root = unsafe { libc::geteuid() } == 0;
        assert_eq!(forbidden(path), !root, "root may open everything");
    }
}
