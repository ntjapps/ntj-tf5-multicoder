//! Records every input of an ASIO device (made for the Yamaha TF5) to one file per channel.
//! The design and its reasons are in `docs/design.md`.

pub mod alert;
#[cfg(target_os = "linux")]
pub mod alsa_input;
#[cfg(windows)]
pub mod asio;
pub mod capture;
pub mod check;
// The arithmetic in it is tested on every system.
#[cfg(any(target_os = "macos", test))]
pub mod coreaudio;
pub mod disk;
pub mod engine;
pub mod free_space;
pub mod mcp;
pub mod names;
pub mod obs;
pub mod platform;
pub mod positions;
pub mod settings;
pub mod sim;
pub mod sink;
pub mod source;
pub mod ui;
