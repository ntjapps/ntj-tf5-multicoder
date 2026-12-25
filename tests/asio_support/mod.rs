//! Sets the faults of the fake driver of `testdriver/`.

#![allow(dead_code)]

use std::io::Write;
use std::sync::{Mutex, MutexGuard, PoisonError};

use multicoder::source::list_drivers;

pub const DRIVER: &str = "Multicoder Test Driver";
const VARIABLES: [&str; 22] = [
    "SAMPLE_TYPE",
    "RATE",
    "CLOCK",
    "GRANULARITY",
    "INPUT_ONLY",
    "MUTE",
    "TIMEINFO",
    "POSITION",
    "GAP",
    "LEAP",
    "PAUSE",
    "LATE",
    "HANG",
    "RESET",
    "RESYNC",
    "OVERLOAD",
    "RATE_CHANGE",
    "STOP",
    "BUFFER",
    "RESET_IN",
    "SLOW",
    "CRASH",
];

/// One driver at a time, and its faults are in the environment of the whole process.
static ONE_TEST: Mutex<()> = Mutex::new(());

/// Sets the faults of the next driver. `None`: the driver is not installed, skip the test.
pub fn fake(faults: &[(&str, &str)]) -> Option<MutexGuard<'static, ()>> {
    let guard = ONE_TEST.lock().unwrap_or_else(PoisonError::into_inner);
    if !list_drivers().iter().any(|name| name == DRIVER) {
        assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "the workflow must register the test driver");
        // Written directly, so that the test harness does not swallow it.
        let _ = writeln!(std::io::stderr(), "SKIPPED: \"{DRIVER}\" is not registered, see tests/asio_driver.rs");
        return None;
    }
    set(faults);
    Some(guard)
}

/// Changes the faults of the next driver in the middle of a test, which holds the guard of `fake`.
pub fn set(faults: &[(&str, &str)]) {
    for name in VARIABLES {
        let value = faults.iter().find(|(fault, _)| *fault == name);
        let variable = format!("MULTICODER_FAKE_{name}");
        // SAFETY: on Windows the environment may be changed while other threads read it.
        unsafe {
            match value {
                Some((_, value)) => std::env::set_var(variable, value),
                None => std::env::remove_var(variable),
            }
        }
    }
}
