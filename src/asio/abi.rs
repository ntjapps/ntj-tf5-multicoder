//! The binary interface of an ASIO driver on 64-bit Windows, written from the published facts; no Steinberg code.
//! The fake driver in `testdriver/` includes this file too.

// A description of the whole interface: the host and the fake driver each use a part of it.
#![allow(dead_code)]

use std::ffi::{c_char, c_void};
use std::mem::{align_of, offset_of, size_of};

use windows_sys::core::GUID;

/// `ASIOError`
pub const OK: i32 = 0;
pub const NOT_PRESENT: i32 = -1000;
pub const HW_MALFUNCTION: i32 = -999;
pub const INVALID_PARAMETER: i32 = -998;
pub const INVALID_MODE: i32 = -997;
pub const NO_CLOCK: i32 = -995;
/// `ASIOBool`
pub const TRUE: i32 = 1;
pub const FALSE: i32 = 0;

/// `ASIOSampleType`
pub mod sample_type {
    pub const INT16_MSB: i32 = 0;
    pub const INT24_MSB: i32 = 1;
    pub const INT32_MSB: i32 = 2;
    pub const FLOAT32_MSB: i32 = 3;
    pub const FLOAT64_MSB: i32 = 4;
    pub const INT32_MSB16: i32 = 8;
    pub const INT32_MSB24: i32 = 11;
    pub const INT16_LSB: i32 = 16;
    pub const INT24_LSB: i32 = 17;
    pub const INT32_LSB: i32 = 18;
    pub const FLOAT32_LSB: i32 = 19;
    pub const FLOAT64_LSB: i32 = 20;
    /// The `INT32_LSBnn` types hold nn bits, right-aligned in 32.
    pub const INT32_LSB16: i32 = 24;
    pub const INT32_LSB18: i32 = 25;
    pub const INT32_LSB20: i32 = 26;
    pub const INT32_LSB24: i32 = 27;
}

/// Selectors of `asioMessage`.
pub mod selector {
    pub const SELECTOR_SUPPORTED: i32 = 1;
    pub const ENGINE_VERSION: i32 = 2;
    pub const RESET_REQUEST: i32 = 3;
    pub const BUFFER_SIZE_CHANGE: i32 = 4;
    pub const RESYNC_REQUEST: i32 = 5;
    pub const LATENCIES_CHANGED: i32 = 6;
    pub const SUPPORTS_TIME_INFO: i32 = 7;
    pub const OVERLOAD: i32 = 15;
}

/// `AsioTimeInfo::flags`
pub mod time_flags {
    pub const SYSTEM_TIME_VALID: u32 = 1;
    pub const SAMPLE_POSITION_VALID: u32 = 2;
    pub const SAMPLE_RATE_VALID: u32 = 4;
    pub const SAMPLE_RATE_CHANGED: u32 = 16;
}

/// `ASIOSamples` and `ASIOTimeStamp`
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Split64 {
    pub hi: u32,
    pub lo: u32,
}

impl Split64 {
    pub fn get(self) -> u64 {
        u64::from(self.hi) << 32 | u64::from(self.lo)
    }

    pub fn new(value: u64) -> Self {
        Self { hi: (value >> 32) as u32, lo: value as u32 }
    }
}

// The structures are packed to 4 bytes: copy fields out, never take a reference to one.
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct BufferInfo {
    pub is_input: i32,
    pub channel: i32,
    pub buffers: [*mut c_void; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ChannelInfo {
    pub channel: i32,
    pub is_input: i32,
    pub is_active: i32,
    pub group: i32,
    pub sample_type: i32,
    pub name: [c_char; 32],
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct TimeInfo {
    pub speed: f64,
    pub system_time: Split64,
    pub sample_position: Split64,
    pub sample_rate: f64,
    pub flags: u32,
    pub reserved: [c_char; 12],
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct TimeCode {
    pub speed: f64,
    pub time_code_samples: Split64,
    pub flags: u32,
    pub future: [c_char; 64],
}

#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct Time {
    pub reserved: [i32; 4],
    pub time_info: TimeInfo,
    pub time_code: TimeCode,
}

/// The callbacks have no pointer for the host's data.
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
pub struct Callbacks {
    pub buffer_switch: unsafe extern "system" fn(index: i32, direct: i32),
    pub sample_rate_did_change: unsafe extern "system" fn(rate: f64),
    pub asio_message: unsafe extern "system" fn(selector: i32, value: i32, message: *mut c_void, opt: *mut f64) -> i32,
    pub buffer_switch_time_info: unsafe extern "system" fn(time: *mut Time, index: i32, direct: i32) -> *mut Time,
}

/// A loaded driver: a COM object whose interface id equals its class id.
#[repr(C)]
pub struct IAsio {
    pub vtbl: *const Vtbl,
}

#[repr(C)]
pub struct Vtbl {
    pub query_interface: unsafe extern "system" fn(*mut IAsio, *const GUID, *mut *mut c_void) -> i32,
    pub add_ref: unsafe extern "system" fn(*mut IAsio) -> u32,
    pub release: unsafe extern "system" fn(*mut IAsio) -> u32,
    pub init: unsafe extern "system" fn(*mut IAsio, window: *mut c_void) -> i32,
    pub get_driver_name: unsafe extern "system" fn(*mut IAsio, *mut c_char),
    pub get_driver_version: unsafe extern "system" fn(*mut IAsio) -> i32,
    pub get_error_message: unsafe extern "system" fn(*mut IAsio, *mut c_char),
    pub start: unsafe extern "system" fn(*mut IAsio) -> i32,
    pub stop: unsafe extern "system" fn(*mut IAsio) -> i32,
    pub get_channels: unsafe extern "system" fn(*mut IAsio, inputs: *mut i32, outputs: *mut i32) -> i32,
    pub get_latencies: unsafe extern "system" fn(*mut IAsio, input: *mut i32, output: *mut i32) -> i32,
    pub get_buffer_size:
        unsafe extern "system" fn(*mut IAsio, *mut i32, *mut i32, preferred: *mut i32, granularity: *mut i32) -> i32,
    pub can_sample_rate: unsafe extern "system" fn(*mut IAsio, f64) -> i32,
    pub get_sample_rate: unsafe extern "system" fn(*mut IAsio, *mut f64) -> i32,
    pub set_sample_rate: unsafe extern "system" fn(*mut IAsio, f64) -> i32,
    pub get_clock_sources: unsafe extern "system" fn(*mut IAsio, *mut c_void, *mut i32) -> i32,
    pub set_clock_source: unsafe extern "system" fn(*mut IAsio, i32) -> i32,
    pub get_sample_position: unsafe extern "system" fn(*mut IAsio, *mut Split64, *mut Split64) -> i32,
    pub get_channel_info: unsafe extern "system" fn(*mut IAsio, *mut ChannelInfo) -> i32,
    pub create_buffers:
        unsafe extern "system" fn(*mut IAsio, *mut BufferInfo, count: i32, frames: i32, *const Callbacks) -> i32,
    pub dispose_buffers: unsafe extern "system" fn(*mut IAsio) -> i32,
    pub control_panel: unsafe extern "system" fn(*mut IAsio) -> i32,
    pub future: unsafe extern "system" fn(*mut IAsio, selector: i32, *mut c_void) -> i32,
    pub output_ready: unsafe extern "system" fn(*mut IAsio) -> i32,
}

const _: () = {
    assert!(size_of::<BufferInfo>() == 24 && align_of::<BufferInfo>() == 4 && offset_of!(BufferInfo, buffers) == 8);
    assert!(size_of::<ChannelInfo>() == 52 && offset_of!(ChannelInfo, sample_type) == 16);
    assert!(offset_of!(ChannelInfo, name) == 20);
    assert!(size_of::<TimeInfo>() == 48 && offset_of!(TimeInfo, sample_position) == 16);
    assert!(offset_of!(TimeInfo, sample_rate) == 24 && offset_of!(TimeInfo, flags) == 32);
    assert!(size_of::<TimeCode>() == 84);
    assert!(size_of::<Time>() == 148 && align_of::<Time>() == 4);
    assert!(offset_of!(Time, time_info) == 16 && offset_of!(Time, time_code) == 64);
    assert!(size_of::<Callbacks>() == 32 && offset_of!(Callbacks, buffer_switch_time_info) == 24);
    assert!(size_of::<Vtbl>() == 24 * 8 && offset_of!(Vtbl, init) == 3 * 8);
    assert!(offset_of!(Vtbl, create_buffers) == 19 * 8 && offset_of!(Vtbl, output_ready) == 23 * 8);
};
