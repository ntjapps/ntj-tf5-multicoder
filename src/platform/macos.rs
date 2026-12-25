//! What macOS needs for `platform`.

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

/// Work that the system must not slow down (App Nap) or sleep through, until this is dropped. Ends with the process too.
pub struct Activity(Retained<ProtocolObject<dyn NSObjectProtocol>>);

impl Activity {
    /// The screen stays on too, as on the other systems.
    pub fn recording() -> Self {
        Self::new(NSActivityOptions::UserInteractive | NSActivityOptions::IdleDisplaySleepDisabled, "Recording")
    }

    fn new(options: NSActivityOptions, reason: &str) -> Self {
        // Called on threads without a pool of their own.
        autoreleasepool(|_| {
            Self(NSProcessInfo::processInfo().beginActivityWithOptions_reason(options, &NSString::from_str(reason)))
        })
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `beginActivityWithOptions_reason` and is ended once.
        autoreleasepool(|_| unsafe { NSProcessInfo::processInfo().endActivity(&self.0) });
    }
}

/// For the whole life of the process, so that a hidden window still follows OBS in time. The computer may sleep.
pub fn no_app_nap() {
    let options = NSActivityOptions::UserInitiatedAllowingIdleSystemSleep | NSActivityOptions::LatencyCritical;
    std::mem::forget(Activity::new(options, "Listening to the mixer"));
}

pub fn on_battery() -> Option<bool> {
    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        safe fn IOPSGetTimeRemainingEstimate() -> f64;
    }
    /// `kIOPSTimeRemainingUnlimited`: runs on mains power, or has no battery.
    const UNLIMITED: f64 = -2.0;
    Some(IOPSGetTimeRemainingEstimate() != UNLIMITED)
}
