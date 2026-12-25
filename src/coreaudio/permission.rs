//! Whether macOS lets this program hear anything. When it does not, Core Audio reports no error and delivers zeros:
//! a recording of silence that looks like a good one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::bail;
use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2::runtime::{AnyObject, Bool};
use objc2::{class, msg_send};

/// How long an opening waits for the user's answer. The engine counts as hanging after 10 seconds.
const PATIENCE: Duration = Duration::from_secs(5);

/// macOS has one permission for all audio inputs, and calls it "Microphone". It belongs to the program that the user
/// started: this one, or the Terminal in which this one was started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    /// The user was not asked yet, or has not answered.
    Undecided,
    /// Blocked by a rule of the computer; the user cannot allow it.
    Restricted,
    Denied,
    Allowed,
}

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVMediaTypeAudio: &'static AnyObject;
}

pub fn permission() -> Permission {
    let status: isize = autoreleasepool(|_| {
        // SAFETY: a class method that takes an NSString and returns an NSInteger, callable on every thread.
        unsafe { msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: AVMediaTypeAudio] }
    });
    match status {
        0 => Permission::Undecided,
        1 => Permission::Restricted,
        3 => Permission::Allowed,
        // Also for a value that is not known: better no recording than a silent one.
        _ => Permission::Denied,
    }
}

/// Fails unless audio may be recorded. Has macOS ask the user when nobody was asked yet, and waits a little for the
/// answer. The engine opens the device again until it is there.
pub(super) fn ensure() -> anyhow::Result<()> {
    static ASKED: AtomicBool = AtomicBool::new(false);

    let mut now = permission();
    if now == Permission::Undecided && !ASKED.swap(true, Ordering::SeqCst) {
        ask();
        let asked = Instant::now();
        while now == Permission::Undecided && asked.elapsed() < PATIENCE {
            thread::sleep(Duration::from_millis(50));
            now = permission();
        }
    }
    match now {
        Permission::Allowed => Ok(()),
        Permission::Undecided => bail!(
            "macOS asks whether this program may use the microphone, by which it means every audio input. Click Allow"
        ),
        Permission::Denied => bail!(
            "macOS does not let this program use audio inputs. Open System Settings, Privacy & Security, Microphone, \
             switch on TF5 Multicoder (or Terminal, if you started it there), and start the program again"
        ),
        Permission::Restricted => bail!(
            "audio inputs are blocked on this Mac by its management or by Screen Time. Ask the person who looks after \
             the Mac"
        ),
    }
}

fn ask() {
    // The status is read afterwards, so the answer itself is not needed.
    let answered = RcBlock::new(|_allowed: Bool| {});
    autoreleasepool(|_| {
        // SAFETY: a class method that takes an NSString and a block with one BOOL. It keeps the block itself, returns
        // at once, and may call the block on any thread: the block holds nothing.
        unsafe {
            let () = msg_send![
                class!(AVCaptureDevice),
                requestAccessForMediaType: AVMediaTypeAudio,
                completionHandler: &*answered,
            ];
        }
    });
}
