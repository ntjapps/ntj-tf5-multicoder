//! Our own ASIO host: finds, loads and runs a driver through its COM interface, without Steinberg's SDK.

// On 32-bit x86 the drivers use another calling convention.
#[cfg(target_arch = "x86")]
compile_error!("the ASIO host is for 64-bit Windows only");

mod abi;
mod direct;
mod guard;
mod host;
mod registry;
mod sample;

use crate::source::Source;

/// Names under `HKLM\SOFTWARE\ASIO`; loads nothing.
pub fn driver_names() -> Vec<String> {
    registry::names()
}

/// Loads the driver on this thread, which must stay the only one to use the source. One driver at a time.
pub fn open(name: &str, sample_rate: u32) -> anyhow::Result<Box<dyn Source>> {
    // One message with the whole chain: the window shows it as it is.
    let host = host::Host::open(name, sample_rate).map_err(|error| anyhow::anyhow!("{name}: {error:#}"))?;
    Ok(Box::new(host))
}
