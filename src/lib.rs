//! Records every input of an ASIO device (made for the Yamaha TF5) to one file per channel.
//! The design and its reasons are in `docs/design.md`.

#[cfg(windows)]
pub mod asio;
pub mod capture;
pub mod engine;
pub mod free_space;
pub mod names;
pub mod obs;
pub mod platform;
pub mod settings;
pub mod sim;
pub mod sink;
pub mod source;
pub mod ui;
