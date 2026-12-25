//! Records from Core Audio, on macOS, straight from its hardware layer (the HAL).
//!
//! `names`, `positions` and `samples` hold the arithmetic and call nothing of the system.

#[cfg(target_os = "macos")]
mod hal;
#[cfg(target_os = "macos")]
mod host;
mod names;
#[cfg(target_os = "macos")]
mod permission;
mod positions;
mod samples;

#[cfg(target_os = "macos")]
pub use permission::{Permission, permission};

#[cfg(target_os = "macos")]
use crate::source::Source;

/// Names of the devices that have inputs. Opens none of them.
#[cfg(target_os = "macos")]
pub fn driver_names() -> Vec<String> {
    names::visible(&host::devices().unwrap_or_default())
}

/// Name of the device that plays the sounds of the system. When it is made of several devices, their names too.
#[cfg(target_os = "macos")]
pub fn default_output() -> Option<String> {
    use objc2_core_audio as ca;

    let device = hal::get::<u32>(hal::SYSTEM, hal::global(ca::kAudioHardwarePropertyDefaultOutputDevice)).ok()?;
    // Fails for a device that is only one.
    let parts = hal::global(ca::kAudioAggregateDevicePropertyActiveSubDeviceList);
    let parts = hal::objects(device, parts).unwrap_or_default();
    let name = |device: u32| hal::text(device, hal::global(ca::kAudioObjectPropertyName));
    let names: Option<Vec<String>> = [device].into_iter().chain(parts).map(name).collect();
    Some(names?.join(", "))
}

/// Opens the device on this thread, which must stay the only one to use the source.
#[cfg(target_os = "macos")]
pub fn open(name: &str, sample_rate: u32) -> anyhow::Result<Box<dyn Source>> {
    Ok(Box::new(host::Host::open(name, sample_rate)?))
}
