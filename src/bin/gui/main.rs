//! The window. Windows only; elsewhere this is an empty program so that the package still builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() {}
