//! The window.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
#[cfg(unix)]
mod unix;

// What differs between the systems. Every file has the same functions.
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod system;
#[cfg(target_os = "macos")]
#[path = "mac.rs"]
mod system;
#[cfg(windows)]
#[path = "win.rs"]
mod system;

fn main() {
    app::run();
}
