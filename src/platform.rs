//! Small things that differ between systems.

use std::marker::PhantomData;
use std::path::Path;
#[cfg(windows)]
use std::sync::atomic::{AtomicPtr, Ordering};
#[cfg(not(windows))]
use std::sync::{Mutex, PoisonError};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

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

#[cfg(unix)]
fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    // The `statvfs` of macOS counts blocks in 32 bits, too few for a large disk.
    #[cfg(target_os = "macos")]
    use libc::statfs as ask;
    #[cfg(not(target_os = "macos"))]
    use libc::statvfs as ask;

    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: the path ends with a zero and `stat` has the type that the function fills.
    let result = unsafe { ask(path.as_ptr(), stat.as_mut_ptr()) };
    if result != 0 {
        return None;
    }
    // SAFETY: the call succeeded, so the structure is filled.
    let stat = unsafe { stat.assume_init() };
    #[cfg(target_os = "macos")]
    let block = stat.f_bsize;
    #[cfg(not(target_os = "macos"))]
    let block = stat.f_frsize;
    // The width of the fields differs between systems.
    #[allow(clippy::unnecessary_cast)]
    Some((stat.f_bavail as u64).saturating_mul(block as u64))
}

/// Keeps the computer and its screen from going to sleep on their own while it lives. Windows ties this to the thread, so the guard
/// cannot move to another one.
pub struct KeepAwake {
    #[cfg(windows)]
    accepted: bool,
    #[cfg(target_os = "linux")]
    inhibitors: linux::Inhibitors,
    #[cfg(target_os = "macos")]
    _activity: macos::Activity,
    _thread_bound: PhantomData<*const ()>,
}

impl KeepAwake {
    pub fn new() -> Self {
        #[cfg(windows)]
        let accepted = {
            use windows_sys::Win32::System::Power::{
                ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
            };
            // The screen too: with a dark screen many laptops go to sleep all the same.
            // SAFETY: takes flags only.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED) != 0 }
        };
        Self {
            #[cfg(windows)]
            accepted,
            #[cfg(target_os = "linux")]
            inhibitors: linux::Inhibitors::new(),
            #[cfg(target_os = "macos")]
            _activity: macos::Activity::recording(),
            _thread_bound: PhantomData,
        }
    }

    /// Whether the system agreed. `None` when it cannot be asked, or has not answered yet.
    pub fn works(&self) -> Option<bool> {
        #[cfg(windows)]
        return Some(self.accepted);
        #[cfg(target_os = "linux")]
        return self.inhibitors.work();
        // It has no way to refuse.
        #[cfg(target_os = "macos")]
        return Some(true);
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        None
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

/// Puts the process a little above normal, so that other programs do not starve the encoders, and keeps the system from
/// slowing it down to save power while its window is hidden. Call it before threads are started: Linux gives them the
/// priority of the thread that starts them.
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
    #[cfg(target_os = "linux")]
    // SAFETY: takes numbers only. Most users may not do this, and then nothing changes.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, -5);
    }
    #[cfg(target_os = "macos")]
    macos::no_app_nap();
}

/// What `claim_driver` holds.
#[cfg(windows)]
static CLAIM: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
#[cfg(not(windows))]
static CLAIM: Mutex<Option<std::fs::File>> = Mutex::new(None);

/// False when another of our programs has a driver open for this user: two would fight for it. The claim lasts until
/// `release_driver`, or as long as the process.
pub fn claim_driver() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        use windows_sys::w;
        // SAFETY: a terminated name and default security; the error is that of this call.
        unsafe {
            let mutex = CreateMutexW(std::ptr::null(), 0, w!("Local\\ntj-tf5-multicoder"));
            let error = GetLastError();
            CLAIM.store(mutex, Ordering::Relaxed);
            // Access is denied when the other program was started as administrator.
            if mutex.is_null() { error != ERROR_ACCESS_DENIED } else { error != ERROR_ALREADY_EXISTS }
        }
    }
    #[cfg(not(windows))]
    match crate::settings::Settings::path().and_then(|path| path.parent().map(|dir| dir.join("in-use.lock"))) {
        Some(path) => claim_file(&path),
        None => true,
    }
}

/// To be called when the driver is closed and the program ends. A process with a thread that hangs in a disk stays, with
/// all that it holds, until the disk answers: the next start must not wait for that.
pub fn release_driver() {
    #[cfg(windows)]
    {
        let mutex = CLAIM.swap(std::ptr::null_mut(), Ordering::Relaxed);
        if !mutex.is_null() {
            // SAFETY: the handle came from `CreateMutexW` and is closed once.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(mutex) };
        }
    }
    #[cfg(not(windows))]
    if let Some(file) = CLAIM.lock().unwrap_or_else(PoisonError::into_inner).take() {
        // Holds also when a program that is just being started from here still has a copy of the file.
        let _ = file.unlock();
    }
}

/// The lock belongs to the open file, not to its presence on the disk: it ends with the process, however that ends.
#[cfg(not(windows))]
fn claim_file(path: &Path) -> bool {
    if let Some(dir) = path.parent() {
        // When this fails the next call does too.
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(path) else { return true };
    let free = !matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock));
    if free {
        *CLAIM.lock().unwrap_or_else(PoisonError::into_inner) = Some(file);
    }
    free
}

/// Ends the process at once, without a last word to the DLLs in it: a driver that hangs could hang there again.
pub fn end_process(code: u32) -> ! {
    release_driver();
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        // SAFETY: the pseudo handle of this process is always valid.
        unsafe { TerminateProcess(GetCurrentProcess(), code) };
    }
    #[cfg(unix)]
    // SAFETY: takes a number only and does not return.
    unsafe {
        libc::_exit(code as i32)
    }
    #[cfg(not(unix))]
    std::process::exit(code as i32)
}

/// Whether the computer runs on its battery, when that is known.
pub fn on_battery() -> Option<bool> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
        /// In `BatteryFlag`: the computer has none.
        const NO_BATTERY: u8 = 128;
        // SAFETY: plain data, filled by the call.
        let (known, power) = unsafe {
            let mut power: SYSTEM_POWER_STATUS = std::mem::zeroed();
            (GetSystemPowerStatus(&mut power) != 0, power)
        };
        match power.ACLineStatus {
            _ if !known => None,
            0 => Some(true),
            1 => Some(false),
            _ => (power.BatteryFlag == NO_BATTERY).then_some(false),
        }
    }
    #[cfg(target_os = "linux")]
    return answer_of_a_thread(linux::on_battery);
    #[cfg(target_os = "macos")]
    return answer_of_a_thread(macos::on_battery);
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    None
}

/// The last answer, and asks again on a thread: the firmware of some computers takes its time, and the window must not
/// wait for it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn answer_of_a_thread(ask: fn() -> Option<bool>) -> Option<bool> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    static ANSWER: Mutex<Option<bool>> = Mutex::new(None);
    static ASKING: AtomicBool = AtomicBool::new(false);
    if !ASKING.swap(true, Ordering::Relaxed) {
        let thread = std::thread::Builder::new().name("power".into()).spawn(move || {
            let answer = ask();
            *ANSWER.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = answer;
            ASKING.store(false, Ordering::Relaxed);
        });
        if thread.is_err() {
            ASKING.store(false, Ordering::Relaxed);
        }
    }
    *ANSWER.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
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

    #[cfg(unix)]
    #[test]
    fn free_space_agrees_with_df() {
        let base = std::env::temp_dir();
        let output = std::process::Command::new("df").args(["-k", "-P"]).arg(&base).output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let kilobytes: u64 = text.lines().last().unwrap().split_whitespace().nth(3).unwrap().parse().unwrap();
        let (df, ours) = (kilobytes as f64 * 1024.0, disk_free(&base).unwrap() as f64);
        // Other programs write meanwhile.
        assert!((df - ours).abs() < 1e9 + df * 0.05, "df: {df}, ours: {ours}");
    }

    #[cfg(unix)]
    #[test]
    fn a_second_claim_is_refused_and_a_file_left_behind_does_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new folder").join("in-use.lock");
        assert!(claim_file(&path));
        // `flock` belongs to the open file, so that this process stands in for another one.
        assert!(!claim_file(&path));
        release_driver();
        assert!(claim_file(&path), "it was given back");
        let left_behind = dir.path().join("left.lock");
        std::fs::write(&left_behind, "").unwrap();
        assert!(claim_file(&left_behind));
    }
}
