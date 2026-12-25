//! Loads a driver without COM's help.
//!
//! A driver that is registered without a threading model is created by COM on the first apartment thread of the process,
//! which is the window's and not ours. Its interface cannot be passed between threads, so COM answers "no such
//! interface". The class factory of its DLL makes the object on our thread.

use std::ffi::c_void;
use std::ptr::{NonNull, null_mut};

use anyhow::{Context, ensure};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
use windows_sys::core::{GUID, HRESULT, s};

const IID_CLASS_FACTORY: GUID = GUID::from_u128(0x00000001_0000_0000_c000_000000000046);

#[repr(C)]
struct Factory {
    vtbl: *const FactoryVtbl,
}

#[repr(C)]
struct FactoryVtbl {
    query_interface: unsafe extern "system" fn(*mut Factory, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut Factory) -> u32,
    release: unsafe extern "system" fn(*mut Factory) -> u32,
    create_instance: unsafe extern "system" fn(*mut Factory, *mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    lock_server: unsafe extern "system" fn(*mut Factory, i32) -> HRESULT,
}

type GetClassObject = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

/// Makes the object of `class` with the DLL at `path`, which stays loaded until the program ends.
pub fn create(path: &str, class: &GUID) -> anyhow::Result<NonNull<c_void>> {
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    // SAFETY: a terminated path; the DLL is the one that COM itself would load for this class.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    ensure!(!module.is_null(), "its file {path} could not be loaded: {}", std::io::Error::last_os_error());
    // SAFETY: a loaded module and a terminated name.
    let entry = unsafe { GetProcAddress(module, s!("DllGetClassObject")) };
    let entry = entry.with_context(|| format!("its file {path} is not a COM server"))?;
    // SAFETY: COM defines the signature of this export.
    let get_class_object =
        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, GetClassObject>(entry) };

    let mut factory: *mut c_void = null_mut();
    // SAFETY: valid ids and a place for the result.
    let result = unsafe { get_class_object(class, &IID_CLASS_FACTORY, &mut factory) };
    ensure!(result >= 0 && !factory.is_null(), "it has no class factory (0x{result:08x})");
    let factory = factory.cast::<Factory>();
    let mut object = null_mut();
    // SAFETY: a live factory, released once after its only use; ASIO drivers use their class id as interface id.
    let result = unsafe {
        let result = ((*(*factory).vtbl).create_instance)(factory, null_mut(), class, &mut object);
        ((*(*factory).vtbl).release)(factory);
        result
    };
    NonNull::new(object).filter(|_| result >= 0).with_context(|| format!("it could not be created (0x{result:08x})"))
}
