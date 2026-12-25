//! Small things that differ between systems.

use std::marker::PhantomData;
use std::path::Path;

/// Free bytes for the current user on the disk of `path`, or of its nearest existing parent.
pub fn disk_free(path: &Path) -> Option<u64> {
    let absolute = std::path::absolute(path).ok()?;
    free_bytes(absolute.ancestors().find(|p| p.is_dir())?)
}

#[cfg(windows)]
fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
    // A network share is only accepted with the trailing backslash.
    if wide.last() != Some(&u16::from(b'\\')) {
        wide.push(u16::from(b'\\'));
    }
    wide.push(0);
    let mut free = 0u64;
    // SAFETY: the path ends with a zero, `free` is writable and the other outputs may be null.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (ok != 0).then_some(free)
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn free_bytes(dir: &Path) -> Option<u64> {
    use std::ffi::{CString, c_char, c_int};
    use std::os::unix::ffi::OsStrExt;

    /// `struct statvfs` of 64 bit Linux; `rest` is longer than what follows the fields that are read.
    #[repr(C)]
    struct StatVfs {
        bsize: u64,
        frsize: u64,
        blocks: u64,
        bfree: u64,
        bavail: u64,
        rest: [u64; 16],
    }
    unsafe extern "C" {
        fn statvfs(path: *const c_char, buf: *mut StatVfs) -> c_int;
    }

    let path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat = StatVfs { bsize: 0, frsize: 0, blocks: 0, bfree: 0, bavail: 0, rest: [0; 16] };
    // SAFETY: the path ends with a zero and `stat` is at least as large as the C structure.
    let result = unsafe { statvfs(path.as_ptr(), &mut stat) };
    (result == 0).then(|| stat.bavail.saturating_mul(stat.frsize))
}

#[cfg(not(any(windows, all(target_os = "linux", target_pointer_width = "64"))))]
fn free_bytes(_dir: &Path) -> Option<u64> {
    None
}

/// Keeps the computer and its screen from going to sleep on their own while it lives. Windows ties this to the thread, so the guard
/// cannot move to another one.
pub struct KeepAwake {
    _thread_bound: PhantomData<*const ()>,
}

impl KeepAwake {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Power::{
                ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
            };
            // The screen too: with a dark screen many laptops go to sleep all the same.
            // SAFETY: takes flags only.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED) };
        }
        Self { _thread_bound: PhantomData }
    }
}

impl Default for KeepAwake {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Power::{ES_CONTINUOUS, SetThreadExecutionState};
            // SAFETY: takes flags only.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        }
    }
}

/// Puts the process a little above normal, so that other programs do not starve the encoders, and keeps Windows from
/// slowing it down to save power while its window is hidden.
pub fn raise_priority() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetPriorityClass, SetProcessInformation,
        };
        // In the mask but not in the state: off, and not left to Windows.
        let throttling = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0,
        };
        let size = size_of_val(&throttling) as u32;
        // SAFETY: the pseudo handle of this process is always valid, and the structure lives during the call. An older
        // Windows refuses the second call, which changes nothing.
        unsafe {
            SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS);
            SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, (&raw const throttling).cast(), size);
        }
    }
}

/// False when another of our programs has a driver open for this user: two would fight for it. The claim lasts as long
/// as the process.
pub fn claim_driver() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        use windows_sys::w;
        // The handle is never closed: Windows removes the mutex with the process.
        // SAFETY: a terminated name and default security; the error is that of this call.
        unsafe {
            let mutex = CreateMutexW(std::ptr::null(), 0, w!("Local\\ntj-tf5-multicoder"));
            mutex.is_null() || GetLastError() != ERROR_ALREADY_EXISTS
        }
    }
    #[cfg(not(windows))]
    true
}

/// Ends the process at once, without a last word to the DLLs in it: a driver that hangs could hang there again.
pub fn end_process(code: u32) -> ! {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        // SAFETY: the pseudo handle of this process is always valid.
        unsafe { TerminateProcess(GetCurrentProcess(), code) };
    }
    std::process::exit(code as i32)
}

/// True when the computer surely runs on its battery.
pub fn on_battery() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
        // SAFETY: plain data, filled by the call.
        unsafe {
            let mut power: SYSTEM_POWER_STATUS = std::mem::zeroed();
            GetSystemPowerStatus(&mut power) != 0 && power.ACLineStatus == 0
        }
    }
    #[cfg(not(windows))]
    false
}

/// A single-threaded COM apartment for the current thread, which ASIO drivers expect. Does nothing elsewhere.
pub struct ComApartment {
    #[cfg(windows)]
    initialised: bool,
    _thread_bound: PhantomData<*const ()>,
}

impl ComApartment {
    pub fn new() -> Self {
        #[cfg(windows)]
        let initialised = {
            use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
            // SAFETY: the reserved argument is null; every success is paired with CoUninitialize in `drop`.
            unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) >= 0 }
        };
        Self {
            #[cfg(windows)]
            initialised,
            _thread_bound: PhantomData,
        }
    }
}

impl Default for ComApartment {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.initialised {
            // SAFETY: this thread initialised COM in `new`.
            unsafe { windows_sys::Win32::System::Com::CoUninitialize() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_of_a_folder_that_does_not_exist_yet_is_that_of_its_parent() {
        let base = std::env::temp_dir();
        assert!(disk_free(&base).is_some_and(|free| free > 0));
        assert!(disk_free(&base.join("not here").join("nor here")).is_some());
        assert!(disk_free(Path::new("a relative folder")).is_some());
        assert!(disk_free(Path::new("")).is_none());
    }
}
