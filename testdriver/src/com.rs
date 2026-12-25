//! The DLL's entry points: registration, and the class factory that COM asks for a driver.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::SeqCst;

use windows_registry::LOCAL_MACHINE;
use windows_sys::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_NOINTERFACE, HMODULE, S_FALSE, S_OK,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
    GetModuleHandleExW,
};
use windows_sys::core::{GUID, HRESULT};

use crate::Driver;
use crate::abi::IAsio;

pub const NAME: &str = "Multicoder Test Driver";
const CLASS: u128 = 0x5f0c8a52_3d1e_4b7a_9c36_1a2f4e8d7b90;
/// The same driver, registered without a threading model as some old drivers are.
const OLD_NAME: &str = "Multicoder Test Driver (old)";
const OLD_CLASS: u128 = 0x5f0c8a52_3d1e_4b7a_9c36_1a2f4e8d7b91;
const IID_UNKNOWN: u128 = 0x00000000_0000_0000_c000_000000000046;
const IID_CLASS_FACTORY: u128 = 0x00000001_0000_0000_c000_000000000046;

/// Drivers that exist, for `DllCanUnloadNow`.
pub static OBJECTS: AtomicUsize = AtomicUsize::new(0);

fn same(id: &GUID, value: u128) -> bool {
    let other = GUID::from_u128(value);
    (id.data1, id.data2, id.data3, id.data4) == (other.data1, other.data2, other.data3, other.data4)
}

#[repr(C)]
struct FactoryVtbl {
    query_interface: unsafe extern "system" fn(*mut Factory, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut Factory) -> u32,
    release: unsafe extern "system" fn(*mut Factory) -> u32,
    create_instance: unsafe extern "system" fn(*mut Factory, *mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    lock_server: unsafe extern "system" fn(*mut Factory, i32) -> HRESULT,
}

/// One for all; it is never freed.
#[repr(C)]
struct Factory {
    vtbl: &'static FactoryVtbl,
}

static FACTORY: Factory =
    Factory { vtbl: &FactoryVtbl { query_interface, add_ref, release, create_instance, lock_server } };

unsafe extern "system" fn query_interface(this: *mut Factory, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    // SAFETY: COM's pointers.
    unsafe {
        let iid = &*iid;
        if same(iid, IID_UNKNOWN) || same(iid, IID_CLASS_FACTORY) {
            out.write(this.cast());
            return S_OK;
        }
        out.write(null_mut());
    }
    E_NOINTERFACE
}

unsafe extern "system" fn add_ref(_: *mut Factory) -> u32 {
    1
}

unsafe extern "system" fn release(_: *mut Factory) -> u32 {
    1
}

unsafe extern "system" fn create_instance(
    _: *mut Factory,
    outer: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: COM's pointers; the new driver is released again if it has no interface `iid`.
    unsafe {
        out.write(null_mut());
        if !outer.is_null() {
            return CLASS_E_NOAGGREGATION;
        }
        OBJECTS.fetch_add(1, SeqCst);
        let driver = Driver::create().cast::<IAsio>();
        let result = query_driver(driver, iid, out);
        ((*(*driver).vtbl).release)(driver);
        result
    }
}

/// An ASIO driver's interface id is its class id. COM itself asks for `IUnknown` first.
///
/// # Safety
/// `driver` is a live driver, and the other two are COM's pointers.
pub unsafe fn query_driver(driver: *mut IAsio, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    // SAFETY: the caller's promise.
    unsafe {
        if ![IID_UNKNOWN, CLASS, OLD_CLASS].into_iter().any(|known| same(&*iid, known)) {
            out.write(null_mut());
            return E_NOINTERFACE;
        }
        ((*(*driver).vtbl).add_ref)(driver);
        out.write(driver.cast());
    }
    S_OK
}

unsafe extern "system" fn lock_server(_: *mut Factory, _: i32) -> HRESULT {
    S_OK
}

/// # Safety
/// Called by COM with valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    class: *const GUID,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: COM's pointers.
    unsafe {
        out.write(null_mut());
        if !same(&*class, CLASS) && !same(&*class, OLD_CLASS) {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        query_interface((&raw const FACTORY).cast_mut(), iid, out)
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if OBJECTS.load(SeqCst) == 0 { S_OK } else { S_FALSE }
}

fn dll_path() -> Option<String> {
    let mut module: HMODULE = null_mut();
    let mut path = [0u16; 1024];
    let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    // SAFETY: an address inside this DLL, and a buffer of the stated length.
    let length = unsafe {
        if GetModuleHandleExW(flags, (&raw const FACTORY).cast(), &mut module) == 0 {
            return None;
        }
        GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) as usize
    };
    (length > 0 && length < path.len()).then(|| String::from_utf16_lossy(&path[..length]))
}

fn class_key(class: u128) -> String {
    format!(
        r"SOFTWARE\Classes\CLSID\{{{:08X}-{:04X}-{:04X}-{:04X}-{:012X}}}",
        class >> 96,
        (class >> 80) & 0xffff,
        (class >> 64) & 0xffff,
        (class >> 48) & 0xffff,
        class & 0xffff_ffff_ffff
    )
}

fn asio_key(name: &str) -> String {
    format!(r"SOFTWARE\ASIO\{name}")
}

fn register(path: &str, name: &str, class: u128, threading_model: Option<&str>) -> windows_registry::Result<()> {
    let class = class_key(class);
    LOCAL_MACHINE.create(&class)?.set_string("", name)?;
    let server = LOCAL_MACHINE.create(format!(r"{class}\InprocServer32"))?;
    server.set_string("", path)?;
    if let Some(model) = threading_model {
        server.set_string("ThreadingModel", model)?;
    }
    let id = class.rsplit('\\').next().unwrap_or_default();
    let entry = LOCAL_MACHINE.create(asio_key(name))?;
    entry.set_string("CLSID", id)?;
    entry.set_string("Description", name)
}

#[unsafe(no_mangle)]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    let done = dll_path().is_some_and(|path| {
        register(&path, NAME, CLASS, Some("Apartment")).is_ok() && register(&path, OLD_NAME, OLD_CLASS, None).is_ok()
    });
    if done { S_OK } else { E_FAIL }
}

#[unsafe(no_mangle)]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    let mut done = true;
    for (name, class) in [(NAME, CLASS), (OLD_NAME, OLD_CLASS)] {
        done &= LOCAL_MACHINE.remove_tree(asio_key(name)).is_ok();
        done &= LOCAL_MACHINE.remove_tree(class_key(class)).is_ok();
    }
    if done { S_OK } else { E_FAIL }
}
