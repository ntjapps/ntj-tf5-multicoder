//! Our own ASIO host: finds, loads and runs a driver through its COM interface, without Steinberg's SDK.

use crate::source::Source;

/// Names under `HKLM\SOFTWARE\ASIO`; loads nothing.
pub fn driver_names() -> Vec<String> {
    Vec::new()
}

pub fn open(name: &str, _sample_rate: u32) -> anyhow::Result<Box<dyn Source>> {
    anyhow::bail!("{name}: not written yet")
}
