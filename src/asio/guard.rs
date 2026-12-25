//! Calls into the driver that may crash after the cable was pulled. See `guard.c`.

use std::ffi::c_void;

/// A function of the driver that takes nothing but the driver.
pub type Call = unsafe extern "system" fn(*mut c_void) -> i32;

unsafe extern "C" {
    fn multicoder_guarded_call(call: Call, driver: *mut c_void, exception: *mut u32) -> i32;
}

/// Returns what the call returned, or the code of the exception that ended it.
///
/// # Safety
/// `driver` is what `call` expects. After an error nothing may be called on it any more.
pub unsafe fn call(call: Call, driver: *mut c_void) -> Result<i32, u32> {
    let mut exception = 0;
    // SAFETY: the caller's promise, and a place for the code.
    let result = unsafe { multicoder_guarded_call(call, driver, &mut exception) };
    if exception == 0 { Ok(result) } else { Err(exception) }
}
