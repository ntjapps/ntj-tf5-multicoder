//! The message of the system and the tone. Every system has the same functions.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::{clear, play, show};
#[cfg(target_os = "macos")]
pub use macos::{clear, play, show};
#[cfg(windows)]
pub use windows::{clear, play, show};
