//! Calls into the driver that may crash when its device is gone. See `guard.c`.

use std::ffi::c_void;

unsafe extern "C" {
    fn multicoder_guarded_call(
        call: *const c_void,
        driver: *mut c_void,
        arguments: *const usize,
        crashed: *mut i32,
    ) -> i32;
    fn multicoder_guarded_rate_call(call: *const c_void, driver: *mut c_void, rate: f64, crashed: *mut i32) -> i32;
}

/// Returns what the function returned, or `None` when it crashed.
///
/// # Safety
/// `call` is a function of `driver` that takes the driver and then up to four of these `arguments`, each a pointer or
/// a whole number. After a crash nothing may be called on the driver any more.
pub unsafe fn call(call: *const c_void, driver: *mut c_void, arguments: [usize; 4]) -> Option<i32> {
    let mut crashed = 0;
    // SAFETY: the caller's promise, and a place for the answer.
    let result = unsafe { multicoder_guarded_call(call, driver, arguments.as_ptr(), &mut crashed) };
    (crashed == 0).then_some(result)
}

/// # Safety
/// As for `call`, for a function that takes a sample rate and nothing else.
pub unsafe fn call_with_rate(call: *const c_void, driver: *mut c_void, rate: f64) -> Option<i32> {
    let mut crashed = 0;
    // SAFETY: the caller's promise, and a place for the answer.
    let result = unsafe { multicoder_guarded_rate_call(call, driver, rate, &mut crashed) };
    (crashed == 0).then_some(result)
}
