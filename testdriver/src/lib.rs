//! A fake 34-channel ASIO driver with faults on request. For tests only, never shipped.
//!
//! Register it with `regsvr32`. Every input carries its own signal, made from the channel and the sample position, so a
//! test can tell the channels apart and see exactly which samples are missing: see `signal`.
//!
//! Faults, read from the environment when the driver is loaded (`block` counts callbacks from 0):
//!
//! | Variable `MULTICODER_FAKE_…` | Effect |
//! |---|---|
//! | `SAMPLE_TYPE=n` | `ASIOSampleType` of every channel (18) |
//! | `RATE=hz` | sample rate after loading (48000) |
//! | `CLOCK=external` | the rate cannot be set |
//! | `GRANULARITY=-1` | buffer sizes in powers of two, 64 to 4096 |
//! | `INPUT_ONLY=refuse` | buffers without outputs are refused |
//! | `MUTE=inputs` or `outputs` | nothing is delivered when there are only inputs, or when there are outputs too |
//! | `TIMEINFO=0` | only `bufferSwitch` is called |
//! | `POSITION=none` | the driver never says a sample position |
//! | `GAP=block:frames` | audio is lost before this block: time passes, and the sample position jumps |
//! | `LEAP=block:frames` | the reported position jumps although nothing is lost |
//! | `PAUSE=block:ms` | audio is lost before this block, but the reported position goes on as if it were not |
//! | `LATE=block:ms` | this block comes late, and the ones that were held up follow at once; nothing is lost |
//! | `HANG=block:ms` | `outputReady`, called from inside this callback, does not return for this long |
//! | `RESET=block`, `RESYNC=block`, `OVERLOAD=block` | the message is sent before this block |
//! | `RATE_CHANGE=block:hz` | `sampleRateDidChange` is called |
//! | `STOP=block` | no callback from this block on |
//! | `BUFFER=block:frames` | the preferred buffer size changes, with a reset request |
//! | `RESET_IN=create` or `start` | a reset request from inside this call, each time |
//! | `SLOW=inputs` or `outputs` | `start` fails after 2 s when there are only inputs, or when there are outputs too |
//! | `CRASH=init`, `query`, `create`, `start`, `stop` or `release` | this call raises an exception, as for a device that is gone |
//! | `CRASH=running` | as `stop`, but the driver goes on calling back |

#![cfg(windows)]

#[path = "../../src/asio/abi.rs"]
mod abi;
mod com;

use std::ffi::{c_char, c_void};
use std::ptr::null_mut;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use abi::{BufferInfo, Callbacks, ChannelInfo, IAsio, Split64, Time, Vtbl, sample_type, selector, time_flags};
use windows_sys::Win32::System::Diagnostics::Debug::RaiseException;
use windows_sys::core::GUID;

const CHANNELS: usize = 34;
const PREFERRED: i32 = 512;
/// The position of the first sample: a driver need not start at 0.
const FIRST_POSITION: u64 = 1000;

/// The 16-bit value of `channel` at `position`: the channel in the upper part and the position modulo 509 in the lower,
/// never silent, negative on the odd channels. Every sample type carries it left-aligned.
fn signal(channel: usize, position: u64) -> i32 {
    let value = (channel as i32) * 512 + (position % 509) as i32 + 1;
    if channel % 2 == 1 { -value } else { value }
}

fn encode(sample_type: i32, value: i32, out: &mut [u8]) {
    let float = f64::from(value) / 32768.0;
    match sample_type {
        sample_type::INT16_LSB => out.copy_from_slice(&(value as i16).to_le_bytes()),
        sample_type::INT24_LSB => out.copy_from_slice(&(value << 8).to_le_bytes()[..3]),
        sample_type::INT32_LSB => out.copy_from_slice(&(value << 16).to_le_bytes()),
        sample_type::INT32_LSB16 => out.copy_from_slice(&value.to_le_bytes()),
        sample_type::INT32_LSB18 => out.copy_from_slice(&(value << 2).to_le_bytes()),
        sample_type::INT32_LSB20 => out.copy_from_slice(&(value << 4).to_le_bytes()),
        sample_type::INT32_LSB24 => out.copy_from_slice(&(value << 8).to_le_bytes()),
        sample_type::FLOAT32_LSB => out.copy_from_slice(&(float as f32).to_le_bytes()),
        sample_type::FLOAT64_LSB => out.copy_from_slice(&float.to_le_bytes()),
        // Types that a host must refuse; no sound is ever made for them.
        _ => out.fill(0),
    }
}

fn bytes_of(sample_type: i32) -> usize {
    match sample_type {
        sample_type::INT16_MSB | sample_type::INT16_LSB => 2,
        sample_type::INT24_MSB | sample_type::INT24_LSB => 3,
        sample_type::FLOAT64_MSB | sample_type::FLOAT64_LSB => 8,
        _ => 4,
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Faults {
    gap: Option<(u64, u64)>,
    leap: Option<(u64, u64)>,
    pause: Option<(u64, u64)>,
    late: Option<(u64, u64)>,
    hang: Option<(u64, u64)>,
    no_position: bool,
    reset: Option<u64>,
    resync: Option<u64>,
    overload: Option<u64>,
    rate_change: Option<(u64, u64)>,
    stop: Option<u64>,
    buffer: Option<(u64, u64)>,
}

struct Settings {
    sample_type: i32,
    external_clock: bool,
    granularity: i32,
    refuse_input_only: bool,
    mute: Option<String>,
    reset_in: Option<String>,
    slow: Option<String>,
    crash: Option<String>,
    time_info: bool,
    faults: Faults,
}

fn variable(name: &str) -> Option<String> {
    std::env::var(format!("MULTICODER_FAKE_{name}")).ok()
}

fn number<T: std::str::FromStr>(name: &str) -> Option<T> {
    variable(name)?.parse().ok()
}

fn pair(name: &str) -> Option<(u64, u64)> {
    let text = variable(name)?;
    let (a, b) = text.split_once(':')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

impl Settings {
    fn read() -> Self {
        Self {
            sample_type: number("SAMPLE_TYPE").unwrap_or(sample_type::INT32_LSB),
            external_clock: variable("CLOCK").as_deref() == Some("external"),
            granularity: number("GRANULARITY").unwrap_or(0),
            refuse_input_only: variable("INPUT_ONLY").as_deref() == Some("refuse"),
            mute: variable("MUTE"),
            reset_in: variable("RESET_IN"),
            slow: variable("SLOW"),
            crash: variable("CRASH"),
            time_info: variable("TIMEINFO").as_deref() != Some("0"),
            faults: Faults {
                gap: pair("GAP"),
                leap: pair("LEAP"),
                pause: pair("PAUSE"),
                late: pair("LATE"),
                hang: pair("HANG"),
                no_position: variable("POSITION").as_deref() == Some("none"),
                reset: number("RESET"),
                resync: number("RESYNC"),
                overload: number("OVERLOAD"),
                rate_change: pair("RATE_CHANGE"),
                stop: number("STOP"),
                buffer: pair("BUFFER"),
            },
        }
    }
}

/// Ends the call as Windows does when a handle of a device that is gone is used.
fn crash() {
    // SAFETY: no arguments. Nothing in the callers needs to be dropped at that point.
    unsafe { RaiseException(0xC000_0008, 0, 0, std::ptr::null()) };
}

/// The two halves of one channel, in `u64` for the alignment.
struct Buffer {
    is_input: bool,
    channel: usize,
    halves: [Box<[u64]>; 2],
}

struct State {
    rate: f64,
    buffers: Vec<Buffer>,
    frames: usize,
    callbacks: Option<Callbacks>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

#[repr(C)]
struct Driver {
    // Must be first: the host sees the object as `IAsio`.
    interface: IAsio,
    references: AtomicU32,
    settings: Settings,
    /// The next `outputReady` hangs for so many milliseconds, or hangs now. 0: it does not.
    hang: Arc<AtomicU64>,
    /// Of the next callback's first sample; read without the lock, from inside the callback.
    position: Arc<AtomicU64>,
    preferred: Arc<AtomicI32>,
    state: Mutex<State>,
}

/// What the driver's thread needs.
struct Stream {
    callbacks: Callbacks,
    faults: Faults,
    time_info: bool,
    sample_type: i32,
    rate: f64,
    frames: usize,
    /// Channel and address of both halves, per input.
    inputs: Vec<(usize, [usize; 2])>,
    hang: Arc<AtomicU64>,
    position: Arc<AtomicU64>,
    preferred: Arc<AtomicI32>,
    stop: Arc<AtomicBool>,
}

impl Stream {
    fn run(self) {
        let callbacks = self.callbacks;
        let message = |which| {
            // SAFETY: the host's callback, with no data.
            unsafe { (callbacks.asio_message)(which, 0, null_mut(), null_mut()) };
        };
        let size = bytes_of(self.sample_type);
        let mut started = Instant::now();
        let mut position = FIRST_POSITION;
        // What the driver says beyond the true position.
        let mut leapt = 0;
        let mut block = 0;
        while !self.stop.load(SeqCst) {
            let now = |fault: Option<(u64, u64)>| fault.filter(|(at, _)| *at == block).map(|(_, value)| value);
            if let Some(frames) = now(self.faults.gap) {
                started += Duration::from_secs_f64(frames as f64 / self.rate);
                position += frames;
            }
            if let Some(ms) = now(self.faults.pause) {
                started += Duration::from_millis(ms);
            }
            leapt += now(self.faults.leap).unwrap_or(0);
            let due = started + Duration::from_secs_f64((block + 1) as f64 * self.frames as f64 / self.rate);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            std::thread::sleep(Duration::from_millis(now(self.faults.late).unwrap_or(0)));
            self.hang.store(now(self.faults.hang).unwrap_or(0), SeqCst);
            if self.faults.stop.is_some_and(|at| block >= at) {
                // A stalled driver: time passes, nothing is delivered.
                block += 1;
                continue;
            }
            for (fault, which) in [
                (self.faults.reset, selector::RESET_REQUEST),
                (self.faults.resync, selector::RESYNC_REQUEST),
                (self.faults.overload, selector::OVERLOAD),
            ] {
                if fault == Some(block) {
                    message(which);
                }
            }
            if let Some((at, frames)) = self.faults.buffer
                && at == block
            {
                self.preferred.store(frames as i32, SeqCst);
                message(selector::RESET_REQUEST);
            }
            if let Some((at, rate)) = self.faults.rate_change
                && at == block
            {
                // SAFETY: the host's callback.
                unsafe { (callbacks.sample_rate_did_change)(rate as f64) };
            }

            let half = (block % 2) as usize;
            for &(channel, halves) in &self.inputs {
                // SAFETY: a buffer of `frames` samples that lives until `disposeBuffers`, which joins this thread.
                let samples = unsafe { std::slice::from_raw_parts_mut(halves[half] as *mut u8, self.frames * size) };
                for (frame, out) in samples.chunks_exact_mut(size).enumerate() {
                    encode(self.sample_type, signal(channel, position + frame as u64), out);
                }
            }
            self.position.store(position + leapt, SeqCst);
            if self.time_info {
                // SAFETY: all of these structures are plain numbers.
                let mut time: Time = unsafe { std::mem::zeroed() };
                time.time_info.sample_position = Split64::new(position + leapt);
                time.time_info.sample_rate = self.rate;
                time.time_info.flags = time_flags::SAMPLE_RATE_VALID;
                if !self.faults.no_position {
                    time.time_info.flags |= time_flags::SAMPLE_POSITION_VALID;
                }
                // SAFETY: the host's callback, with a structure that outlives the call.
                unsafe { (callbacks.buffer_switch_time_info)(&mut time, half as i32, abi::TRUE) };
            } else {
                // SAFETY: the host's callback.
                unsafe { (callbacks.buffer_switch)(half as i32, abi::TRUE) };
            }
            position += self.frames as u64;
            block += 1;
        }
    }
}

impl Driver {
    fn create() -> *mut Self {
        let state = State {
            rate: number("RATE").unwrap_or(48_000.0),
            buffers: Vec::new(),
            frames: 0,
            callbacks: None,
            stop: Arc::default(),
            thread: None,
        };
        Box::into_raw(Box::new(Self {
            interface: IAsio { vtbl: &VTBL },
            references: AtomicU32::new(1),
            settings: Settings::read(),
            hang: Arc::default(),
            position: Arc::default(),
            preferred: Arc::new(AtomicI32::new(PREFERRED)),
            state: Mutex::new(state),
        }))
    }

    /// # Safety
    /// `this` is the pointer that `create` returned and that was not released.
    unsafe fn of<'a>(this: *mut IAsio) -> &'a Self {
        // SAFETY: the interface is the first field.
        unsafe { &*this.cast::<Self>() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn crash_in(&self, call: &str) {
        if self.settings.crash.as_deref() == Some(call) {
            crash();
        }
    }

    fn halt(&self) {
        let thread = {
            let mut state = self.state();
            state.stop.store(true, SeqCst);
            state.thread.take()
        };
        // A thread that hangs is not waited for. It ends when it comes back.
        if self.hang.load(SeqCst) != 0 {
            return;
        }
        // Joined without the lock: the thread may be inside a callback that asks the driver something.
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

/// # Safety
/// `out` has room for `text` and its end.
unsafe fn put_text(out: *mut c_char, text: &str) {
    // SAFETY: the caller's promise.
    unsafe {
        out.cast::<u8>().copy_from_nonoverlapping(text.as_ptr(), text.len());
        out.add(text.len()).write(0);
    }
}

static VTBL: Vtbl = Vtbl {
    query_interface,
    add_ref,
    release,
    init,
    get_driver_name,
    get_driver_version,
    get_error_message,
    start,
    stop,
    get_channels,
    get_latencies,
    get_buffer_size,
    can_sample_rate,
    get_sample_rate,
    set_sample_rate,
    get_clock_sources,
    set_clock_source,
    get_sample_position,
    get_channel_info,
    create_buffers,
    dispose_buffers,
    control_panel,
    future,
    output_ready,
};

unsafe extern "system" fn query_interface(this: *mut IAsio, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    // SAFETY: a live driver and the caller's pointers.
    unsafe { com::query_driver(this, iid, out) }
}

unsafe extern "system" fn add_ref(this: *mut IAsio) -> u32 {
    // SAFETY: a live driver.
    unsafe { Driver::of(this) }.references.fetch_add(1, SeqCst) + 1
}

unsafe extern "system" fn release(this: *mut IAsio) -> u32 {
    // SAFETY: a live driver.
    let driver = unsafe { Driver::of(this) };
    let left = driver.references.fetch_sub(1, SeqCst) - 1;
    if left == 0 {
        driver.crash_in("release");
        driver.halt();
        // SAFETY: the last reference; made by `Box::into_raw`.
        drop(unsafe { Box::from_raw(this.cast::<Driver>()) });
        com::OBJECTS.fetch_sub(1, SeqCst);
    }
    left
}

unsafe extern "system" fn init(this: *mut IAsio, _window: *mut c_void) -> i32 {
    // SAFETY: a live driver.
    unsafe { Driver::of(this) }.crash_in("init");
    abi::TRUE
}

unsafe extern "system" fn get_driver_name(_: *mut IAsio, out: *mut c_char) {
    // SAFETY: the host gives at least 32 bytes.
    unsafe { put_text(out, com::NAME) };
}

unsafe extern "system" fn get_driver_version(_: *mut IAsio) -> i32 {
    1
}

unsafe extern "system" fn get_error_message(_: *mut IAsio, out: *mut c_char) {
    // SAFETY: the host gives at least 124 bytes.
    unsafe { put_text(out, "the fake driver refused") };
}

unsafe extern "system" fn start(this: *mut IAsio) -> i32 {
    // SAFETY: a live driver.
    let driver = unsafe { Driver::of(this) };
    driver.crash_in("start");
    let mut state = driver.state();
    let kind = if state.buffers.iter().all(|b| b.is_input) { "inputs" } else { "outputs" };
    if driver.settings.slow.as_deref() == Some(kind) {
        std::thread::sleep(Duration::from_secs(2));
        return abi::HW_MALFUNCTION;
    }
    let Some(callbacks) = state.callbacks else { return abi::INVALID_MODE };
    if state.thread.is_some() {
        return abi::INVALID_MODE;
    }
    // A host must have silenced the outputs it asked for.
    let noisy = state.buffers.iter().filter(|b| !b.is_input).any(|b| {
        let used = state.frames * bytes_of(driver.settings.sample_type);
        b.halves.iter().any(|half| half.iter().flat_map(|w| w.to_le_bytes()).take(used).any(|byte| byte != 0))
    });
    if noisy {
        return abi::HW_MALFUNCTION;
    }
    let inputs = state
        .buffers
        .iter()
        .filter(|b| b.is_input)
        .map(|b| (b.channel, [b.halves[0].as_ptr() as usize, b.halves[1].as_ptr() as usize]))
        .collect();
    state.stop = Arc::default();
    let settings = &driver.settings;
    // SAFETY: the host answers these before and during streaming.
    let time_info = settings.time_info
        && unsafe {
            (callbacks.asio_message)(selector::SELECTOR_SUPPORTED, selector::SUPPORTS_TIME_INFO, null_mut(), null_mut())
                == 1
                && (callbacks.asio_message)(selector::SUPPORTS_TIME_INFO, 0, null_mut(), null_mut()) == 1
        };
    let mut faults = settings.faults;
    if settings.mute.as_deref() == Some(kind) {
        faults.stop = Some(0);
    }
    let stream = Stream {
        callbacks,
        faults,
        time_info,
        sample_type: settings.sample_type,
        rate: state.rate,
        frames: state.frames,
        inputs,
        hang: driver.hang.clone(),
        position: driver.position.clone(),
        preferred: driver.preferred.clone(),
        stop: state.stop.clone(),
    };
    state.thread = Some(std::thread::spawn(move || stream.run()));
    if settings.reset_in.as_deref() == Some("start") {
        // SAFETY: the host's callback, with no data.
        unsafe { (callbacks.asio_message)(selector::RESET_REQUEST, 0, null_mut(), null_mut()) };
    }
    abi::OK
}

unsafe extern "system" fn stop(this: *mut IAsio) -> i32 {
    // SAFETY: a live driver.
    let driver = unsafe { Driver::of(this) };
    driver.crash_in("running");
    driver.halt();
    driver.crash_in("stop");
    abi::OK
}

unsafe extern "system" fn get_channels(this: *mut IAsio, inputs: *mut i32, outputs: *mut i32) -> i32 {
    // SAFETY: a live driver and the caller's places for the result.
    unsafe {
        Driver::of(this).crash_in("query");
        inputs.write(CHANNELS as i32);
        outputs.write(CHANNELS as i32);
    }
    abi::OK
}

unsafe extern "system" fn get_latencies(_: *mut IAsio, input: *mut i32, output: *mut i32) -> i32 {
    // SAFETY: the caller's places for the result.
    unsafe {
        input.write(PREFERRED);
        output.write(PREFERRED);
    }
    abi::OK
}

unsafe extern "system" fn get_buffer_size(
    this: *mut IAsio,
    min: *mut i32,
    max: *mut i32,
    preferred: *mut i32,
    granularity: *mut i32,
) -> i32 {
    // SAFETY: a live driver and the caller's places for the result.
    unsafe {
        let steps = Driver::of(this).settings.granularity;
        let now = Driver::of(this).preferred.load(SeqCst);
        let (low, high) = if steps == -1 { (64, 4096) } else { (now, now) };
        min.write(low);
        max.write(high);
        preferred.write(now);
        granularity.write(steps);
    }
    abi::OK
}

fn known_rate(rate: f64) -> bool {
    rate == 44_100.0 || rate == 48_000.0
}

unsafe extern "system" fn can_sample_rate(_: *mut IAsio, rate: f64) -> i32 {
    if known_rate(rate) { abi::OK } else { abi::NO_CLOCK }
}

unsafe extern "system" fn get_sample_rate(this: *mut IAsio, rate: *mut f64) -> i32 {
    // SAFETY: a live driver and the caller's place for the result.
    unsafe { rate.write(Driver::of(this).state().rate) };
    abi::OK
}

unsafe extern "system" fn set_sample_rate(this: *mut IAsio, rate: f64) -> i32 {
    // SAFETY: a live driver.
    let driver = unsafe { Driver::of(this) };
    if driver.settings.external_clock {
        return abi::INVALID_MODE;
    }
    if !known_rate(rate) {
        return abi::NO_CLOCK;
    }
    driver.state().rate = rate;
    abi::OK
}

unsafe extern "system" fn get_clock_sources(_: *mut IAsio, _: *mut c_void, count: *mut i32) -> i32 {
    // SAFETY: the caller's place for the result.
    unsafe { count.write(0) };
    abi::OK
}

unsafe extern "system" fn set_clock_source(_: *mut IAsio, _: i32) -> i32 {
    abi::INVALID_PARAMETER
}

unsafe extern "system" fn get_sample_position(this: *mut IAsio, position: *mut Split64, time: *mut Split64) -> i32 {
    // SAFETY: a live driver and the caller's places for the result.
    unsafe {
        if Driver::of(this).settings.faults.no_position {
            return abi::NOT_PRESENT;
        }
        position.write(Split64::new(Driver::of(this).position.load(SeqCst)));
        time.write(Split64::default());
    }
    abi::OK
}

unsafe extern "system" fn get_channel_info(this: *mut IAsio, info: *mut ChannelInfo) -> i32 {
    // SAFETY: a live driver and the host's structure with the question filled in.
    unsafe {
        let info = &mut *info;
        if !(0..CHANNELS as i32).contains(&info.channel) {
            return abi::INVALID_PARAMETER;
        }
        info.is_active = abi::FALSE;
        info.group = 0;
        info.sample_type = Driver::of(this).settings.sample_type;
        let side = if info.is_input == abi::TRUE { "Fake" } else { "Fake out" };
        let name = format!("{side} {:02}", info.channel + 1);
        put_text(info.name.as_mut_ptr(), &name);
    }
    abi::OK
}

unsafe extern "system" fn create_buffers(
    this: *mut IAsio,
    infos: *mut BufferInfo,
    count: i32,
    frames: i32,
    callbacks: *const Callbacks,
) -> i32 {
    // SAFETY: a live driver; `count` entries and the callbacks, as the host promises.
    unsafe {
        let driver = Driver::of(this);
        driver.crash_in("create");
        let infos = std::slice::from_raw_parts_mut(infos, count.max(0) as usize);
        let mut state = driver.state();
        if state.callbacks.is_some() || frames != driver.preferred.load(SeqCst) {
            return abi::INVALID_MODE;
        }
        let has_output = infos.iter().any(|i| i.is_input != abi::TRUE);
        if driver.settings.refuse_input_only && !has_output {
            return abi::INVALID_MODE;
        }
        let words = (frames as usize * bytes_of(driver.settings.sample_type)).div_ceil(8);
        for info in infos {
            let is_input = info.is_input == abi::TRUE;
            let channel = info.channel as usize;
            if channel >= CHANNELS {
                return abi::INVALID_PARAMETER;
            }
            // Rubbish, which the host has to replace with silence in an output.
            let halves = [(); 2].map(|()| vec![0x5555_5555_5555_5555_u64; words].into_boxed_slice());
            let mut buffer = Buffer { is_input, channel, halves };
            info.buffers = [buffer.halves[0].as_mut_ptr().cast(), buffer.halves[1].as_mut_ptr().cast()];
            state.buffers.push(buffer);
        }
        state.frames = frames as usize;
        state.callbacks = Some(*callbacks);
        drop(state);
        if driver.settings.reset_in.as_deref() == Some("create") {
            ((*callbacks).asio_message)(selector::RESET_REQUEST, 0, null_mut(), null_mut());
        }
    }
    abi::OK
}

unsafe extern "system" fn dispose_buffers(this: *mut IAsio) -> i32 {
    // SAFETY: a live driver.
    let driver = unsafe { Driver::of(this) };
    driver.halt();
    let mut state = driver.state();
    state.callbacks = None;
    state.buffers.clear();
    abi::OK
}

unsafe extern "system" fn control_panel(_: *mut IAsio) -> i32 {
    abi::NOT_PRESENT
}

unsafe extern "system" fn future(_: *mut IAsio, _: i32, _: *mut c_void) -> i32 {
    abi::NOT_PRESENT
}

unsafe extern "system" fn output_ready(this: *mut IAsio) -> i32 {
    // Kept alive by itself: nothing else is touched after the pause.
    // SAFETY: a live driver.
    let hang = unsafe { Driver::of(this) }.hang.clone();
    std::thread::sleep(Duration::from_millis(hang.load(SeqCst)));
    hang.store(0, SeqCst);
    abi::OK
}
