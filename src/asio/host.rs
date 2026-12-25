//! One loaded driver and its stream.
//!
//! The driver's callbacks carry no pointer of ours and do not say which driver calls. So every loaded driver gets
//! functions of its own, which lead to its `Line` in a static; the line of a driver that had to be left behind is never
//! used again. Only one driver can be open at a time.
//!
//! A callback counts itself in `inside` of its line before it looks at `active`; `stop` clears `active` and then waits
//! for the count to reach zero before anything is freed. Both use `SeqCst`, so one of the two sees the other.

use std::cell::{Cell, UnsafeCell};
use std::ffi::{c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{NonNull, null, null_mut};
use std::sync::atomic::Ordering::{Acquire, Release, SeqCst};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize};
use std::time::{Duration, Instant};

use anyhow::{Context, bail, ensure};
use windows_sys::Win32::Foundation::{E_NOINTERFACE, HWND};
use windows_sys::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};
use windows_sys::w;

use super::abi::{self, BufferInfo, Callbacks, ChannelInfo, IAsio, Split64, Time, selector, time_flags};
use super::sample::Format;
use super::{direct, guard, registry};
use crate::capture::CaptureWriter;
use crate::positions::{Before, Positions};
use crate::source::{MAX_CHANNELS, Source, SourceEvents, StreamInfo};

/// Longest buffer that is taken seriously, in frames.
const MAX_FRAMES: usize = 1 << 16;
/// Some drivers ask for a restart each time they are started. A request in this time counts only if something changed.
const SETTLING: Duration = Duration::from_secs(5);
/// A stream without any callback for this long was not merely stopped early.
const DUMB: Duration = Duration::from_millis(1500);
const NO_RATE: u64 = u64::MAX;

static OPEN: AtomicBool = AtomicBool::new(false);
/// Whether two silent outputs are created besides the inputs. Changes when a start without callbacks shows that the
/// other way may be the right one for this driver.
static WITH_OUTPUTS: AtomicBool = AtomicBool::new(false);

/// Where the callbacks of one driver lead.
struct Line {
    taken: AtomicBool,
    /// The running stream, or null.
    active: AtomicPtr<Stream>,
    /// Callbacks that may be using it.
    inside: AtomicUsize,
    reopen: AtomicBool,
    /// A callback panicked: nothing arrives any more until the driver is opened again.
    broken: AtomicBool,
    leapt: AtomicBool,
    resync: AtomicBool,
    overload: AtomicBool,
    /// Bits of the last sample rate the driver reported, or `NO_RATE`.
    rate: AtomicU64,
}

/// Each driver that is left behind costs one. Far more than a service can use up, unless something is badly broken.
const LINE_COUNT: usize = 64;
static LINES: [Line; LINE_COUNT] = [const { Line::new() }; LINE_COUNT];

macro_rules! callback_tables {
    ($($number:literal)*) => { [$(callbacks::<$number>()),*] };
}
#[rustfmt::skip]
static CALLBACKS: [Callbacks; LINE_COUNT] = callback_tables!(
     0  1  2  3  4  5  6  7  8  9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31
    32 33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63
);

const fn callbacks<const LINE: usize>() -> Callbacks {
    Callbacks {
        buffer_switch: buffer_switch::<LINE>,
        sample_rate_did_change: sample_rate_did_change::<LINE>,
        asio_message: asio_message::<LINE>,
        buffer_switch_time_info: buffer_switch_time_info::<LINE>,
    }
}

impl Line {
    const fn new() -> Self {
        Self {
            taken: AtomicBool::new(false),
            active: AtomicPtr::new(null_mut()),
            inside: AtomicUsize::new(0),
            reopen: AtomicBool::new(false),
            broken: AtomicBool::new(false),
            leapt: AtomicBool::new(false),
            resync: AtomicBool::new(false),
            overload: AtomicBool::new(false),
            rate: AtomicU64::new(NO_RATE),
        }
    }

    /// Forgets what was reported about an earlier stream.
    fn clear(&self) {
        for flag in [&self.reopen, &self.broken, &self.leapt, &self.resync, &self.overload] {
            flag.store(false, SeqCst);
        }
        self.rate.store(NO_RATE, SeqCst);
    }
}

/// The right to use the line with this number, given back on drop.
struct Claim {
    number: usize,
    /// A driver that was left behind may still call: nobody else gets its line.
    keep: bool,
}

impl Claim {
    fn take() -> anyhow::Result<Self> {
        let number = LINES
            .iter()
            .position(|line| !line.taken.swap(true, SeqCst))
            .context("the driver has crashed too many times; close this program and start it again")?;
        Ok(Self { number, keep: false })
    }

    fn line(&self) -> &'static Line {
        &LINES[self.number]
    }

    fn callbacks(&self) -> &'static Callbacks {
        &CALLBACKS[self.number]
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if !self.keep {
            self.line().taken.store(false, SeqCst);
        }
    }
}

/// What the callback works on.
struct Stream {
    driver: NonNull<IAsio>,
    output_ready: bool,
    frames: usize,
    inputs: Vec<Input>,
    rate: f64,
    created: Instant,
    /// The driver has called at least once.
    called: AtomicBool,
    /// Held by the callback that uses `state`.
    busy: AtomicBool,
    state: UnsafeCell<State>,
}

struct Input {
    format: Format,
    buffers: [*const u8; 2],
}

struct State {
    writer: CaptureWriter,
    /// One interleaved block, made before the start: the callback allocates nothing.
    block: Vec<i32>,
    positions: Positions,
}

impl Stream {
    /// # Safety
    /// Only from a callback of the driver, with `time` null or the pointer it was given.
    unsafe fn block(&self, line: &Line, index: i32, time: *const Time) {
        // A driver that calls again before the last call returned: that block is dropped, and its sample position
        // shows the loss.
        if self.busy.swap(true, Acquire) {
            return;
        }
        // SAFETY: `busy` makes this the only reference.
        let state = unsafe { &mut *self.state.get() };
        // SAFETY: the driver's structure, valid for the length of the callback.
        let info = (!time.is_null()).then(|| unsafe { (*time).time_info });
        let position = match info {
            Some(info) if info.flags & time_flags::SAMPLE_POSITION_VALID != 0 => Some(info.sample_position.get()),
            _ => self.ask_position(),
        };
        let changed = time_flags::SAMPLE_RATE_CHANGED | time_flags::SAMPLE_RATE_VALID;
        if let Some(info) = info
            && info.flags & changed == changed
        {
            line.rate.store(info.sample_rate.to_bits(), SeqCst);
        }
        self.called.store(true, SeqCst);
        let clock = (self.created.elapsed().as_secs_f64() * self.rate) as u64;
        let gap = match state.positions.before(position, self.frames as u64, clock) {
            Before::Nothing => 0,
            Before::Lost(frames) => frames,
            Before::Unknown => {
                line.leapt.store(true, SeqCst);
                0
            }
        };
        let half = usize::from(index != 0);
        let channels = self.inputs.len();
        for (channel, input) in self.inputs.iter().enumerate() {
            // SAFETY: the driver's buffer of `frames` samples of this format, filled and ours until we return.
            unsafe { input.format.read(input.buffers[half], self.frames, &mut state.block[channel..], channels) };
        }
        state.writer.push(&state.block, gap);
        self.busy.store(false, Release);
        if self.output_ready {
            // SAFETY: the driver is alive until the stream is gone.
            unsafe { ((*(*self.driver.as_ptr()).vtbl).output_ready)(self.driver.as_ptr()) };
        }
    }

    fn ask_position(&self) -> Option<u64> {
        let (mut position, mut time) = (Split64::default(), Split64::default());
        let this = self.driver.as_ptr();
        // SAFETY: the driver is alive until the stream is gone; this call is allowed in the callback.
        let result = unsafe { ((*(*this).vtbl).get_sample_position)(this, &mut position, &mut time) };
        (result == abi::OK).then(|| position.get())
    }
}

/// # Safety
/// As for `Stream::block`.
unsafe fn deliver(line: &Line, index: i32, time: *const Time) {
    line.inside.fetch_add(1, SeqCst);
    // SAFETY: a stream that `active` still holds is not freed while `inside` counts us.
    if let Some(stream) = unsafe { line.active.load(SeqCst).as_ref() } {
        // A panic must not reach the driver. The stream stays `busy`, and the engine opens the driver again.
        // SAFETY: passed on from the caller.
        if catch_unwind(AssertUnwindSafe(|| unsafe { stream.block(line, index, time) })).is_err() {
            line.broken.store(true, SeqCst);
        }
    }
    line.inside.fetch_sub(1, SeqCst);
}

unsafe extern "system" fn buffer_switch<const LINE: usize>(index: i32, _direct: i32) {
    // SAFETY: called by the driver.
    unsafe { deliver(&LINES[LINE], index, null()) }
}

unsafe extern "system" fn buffer_switch_time_info<const LINE: usize>(
    time: *mut Time,
    index: i32,
    _direct: i32,
) -> *mut Time {
    // SAFETY: called by the driver.
    unsafe { deliver(&LINES[LINE], index, time) }
    null_mut()
}

unsafe extern "system" fn sample_rate_did_change<const LINE: usize>(rate: f64) {
    LINES[LINE].rate.store(rate.to_bits(), SeqCst);
}

/// The driver may call this from any thread, also while it is being set up: only flags are set here.
unsafe extern "system" fn asio_message<const LINE: usize>(
    which: i32,
    value: i32,
    _message: *mut c_void,
    _opt: *mut f64,
) -> i32 {
    let line = &LINES[LINE];
    match which {
        selector::SELECTOR_SUPPORTED => i32::from(matches!(
            value,
            selector::SELECTOR_SUPPORTED
                | selector::ENGINE_VERSION
                | selector::RESET_REQUEST
                | selector::RESYNC_REQUEST
                | selector::LATENCIES_CHANGED
                | selector::SUPPORTS_TIME_INFO
                | selector::OVERLOAD
        )),
        selector::ENGINE_VERSION => 2,
        selector::RESET_REQUEST => {
            line.reopen.store(true, SeqCst);
            1
        }
        // Answering "no" makes the driver send a reset request; not every driver does.
        selector::BUFFER_SIZE_CHANGE => {
            line.reopen.store(true, SeqCst);
            0
        }
        selector::RESYNC_REQUEST => {
            line.resync.store(true, SeqCst);
            1
        }
        selector::OVERLOAD => {
            line.overload.store(true, SeqCst);
            1
        }
        selector::LATENCIES_CHANGED | selector::SUPPORTS_TIME_INFO => 1,
        _ => 0,
    }
}

/// The right to have a driver open.
struct Slot;

impl Slot {
    fn take() -> anyhow::Result<Self> {
        ensure!(!OPEN.swap(true, SeqCst), "another driver is still open");
        Ok(Self)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        OPEN.store(false, SeqCst);
    }
}

/// Drivers are apartment-threaded COM objects.
struct Com;

impl Com {
    fn new() -> anyhow::Result<Self> {
        // SAFETY: paired with the CoUninitialize in `drop`, on the same thread since `Com` is not `Send`.
        let result = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        ensure!(result >= 0, "COM cannot be used on this thread (0x{result:08x})");
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: see `new`.
        unsafe { CoUninitialize() };
    }
}

/// A window that is never shown, for drivers that want one as the owner of their dialogs. Null if it cannot be made.
struct Window(HWND);

impl Window {
    fn new() -> Self {
        let (class, title) = (w!("STATIC"), w!("ntj-tf5-multicoder driver"));
        // SAFETY: a system window class and terminated strings; every other argument may be zero.
        Self(unsafe { CreateWindowExW(0, class, title, 0, 0, 0, 0, 0, null_mut(), null_mut(), null_mut(), null()) })
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: made by this thread in `new`.
            unsafe { DestroyWindow(self.0) };
        }
    }
}

fn pump_messages() {
    // SAFETY: MSG is plain data, filled by PeekMessageW before it is read.
    unsafe {
        let mut message: MSG = std::mem::zeroed();
        // Bounded, so that a flood of messages cannot hold up the engine.
        for _ in 0..256 {
            if PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) == 0 {
                break;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn text(chars: &[c_char]) -> String {
    let bytes: Vec<u8> = chars.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

/// What a call returns when the driver crashed in it, or in an earlier one. No driver uses this number.
const CRASHED: i32 = i32::MIN;

/// The COM object, released on drop.
struct Driver {
    object: NonNull<IAsio>,
    claim: Claim,
    /// It was given our callbacks.
    connected: bool,
    /// Set when a callback hangs inside it, or when it crashed: nothing may be called on it any more.
    abandoned: Cell<bool>,
    /// Any function in its DLL, read while the object is known to be good.
    code: *const c_void,
}

impl Driver {
    fn load(name: &str, window: HWND) -> anyhow::Result<Self> {
        let claim = Claim::take()?;
        let class = registry::find(name)?;
        let mut object: *mut c_void = null_mut();
        // SAFETY: valid pointers; ASIO drivers use their class id as interface id.
        let result = unsafe { CoCreateInstance(&class, null_mut(), CLSCTX_INPROC_SERVER, &class, &mut object) };
        let object = match NonNull::new(object) {
            Some(object) if result >= 0 => object,
            _ if result == E_NOINTERFACE => registry::file(name)
                .and_then(|path| direct::create(&path, &class))
                .context("the driver could not be loaded")?,
            _ => bail!("the driver could not be loaded (0x{result:08x})"),
        };
        let mut driver =
            Self { object: object.cast(), claim, connected: false, abandoned: Cell::new(false), code: null() };
        driver.code = driver.vtbl().release as _;
        // SAFETY: the function takes the window.
        let result = unsafe { driver.call(driver.vtbl().init as _, [window as usize, 0, 0, 0]) };
        if result == abi::FALSE || result == CRASHED {
            bail!(
                "the driver did not start: {}. Is the mixer on and connected, and is no other program using it?",
                driver.last_error()
            );
        }
        Ok(driver)
    }

    fn this(&self) -> *mut IAsio {
        self.object.as_ptr()
    }

    fn vtbl(&self) -> &abi::Vtbl {
        // SAFETY: a COM object starts with the pointer to its function table, which lives as long as the object.
        unsafe { &*(*self.this()).vtbl }
    }

    /// Every call from our own thread goes through here: a driver whose device is gone may crash in any of them.
    ///
    /// # Safety
    /// `function` is from `vtbl` and takes the driver and then up to four of these arguments, all valid for it.
    unsafe fn call(&self, function: *const c_void, arguments: [usize; 4]) -> i32 {
        if self.abandoned.get() {
            return CRASHED;
        }
        // SAFETY: a live driver, and the caller's promise.
        self.survived(unsafe { guard::call(function, self.this().cast(), arguments) })
    }

    /// # Safety
    /// As for `call`, for a function that takes a sample rate.
    unsafe fn call_with_rate(&self, function: *const c_void, rate: f64) -> i32 {
        if self.abandoned.get() {
            return CRASHED;
        }
        // SAFETY: a live driver, and the caller's promise.
        self.survived(unsafe { guard::call_with_rate(function, self.this().cast(), rate) })
    }

    fn survived(&self, result: Option<i32>) -> i32 {
        result.unwrap_or_else(|| {
            self.abandon();
            CRASHED
        })
    }

    fn last_error(&self) -> String {
        let mut message = [0; 512];
        // SAFETY: the specification asks for 124 bytes.
        unsafe { self.call(self.vtbl().get_error_message as _, [message.as_mut_ptr() as usize, 0, 0, 0]) };
        if self.abandoned.get() {
            return "it crashed".to_owned();
        }
        let message = text(&message);
        if message.is_empty() { "no reason given".to_owned() } else { message }
    }

    fn check(&self, result: i32, what: &str) -> anyhow::Result<()> {
        ensure!(result != CRASHED, "the driver crashed and could not {what}");
        ensure!(result == abi::OK, "the driver could not {what}: {} (error {result})", self.last_error());
        Ok(())
    }

    /// Number of inputs and outputs.
    fn channels(&self) -> anyhow::Result<(usize, usize)> {
        let (mut inputs, mut outputs) = (0_i32, 0_i32);
        let places = [&raw mut inputs as usize, &raw mut outputs as usize, 0, 0];
        // SAFETY: two places for the result.
        let result = unsafe { self.call(self.vtbl().get_channels as _, places) };
        self.check(result, "say how many channels it has")?;
        Ok((inputs.max(0) as usize, outputs.max(0) as usize))
    }

    /// The buffer size set in the driver's panel.
    fn buffer_frames(&self) -> anyhow::Result<usize> {
        // Smallest, largest, preferred, and the steps between.
        let mut sizes = [0_i32; 4];
        let places = sizes.each_mut().map(|size| std::ptr::from_mut(size) as usize);
        // SAFETY: four places for the result.
        let result = unsafe { self.call(self.vtbl().get_buffer_size as _, places) };
        self.check(result, "say its buffer size")?;
        let preferred = sizes[2];
        usize::try_from(preferred)
            .ok()
            .filter(|frames| (1..=MAX_FRAMES).contains(frames))
            .with_context(|| format!("the driver reports a buffer of {preferred} samples"))
    }

    fn sample_rate(&self) -> anyhow::Result<f64> {
        let mut rate = 0.0_f64;
        // SAFETY: a place for the result.
        let result = unsafe { self.call(self.vtbl().get_sample_rate as _, [&raw mut rate as usize, 0, 0, 0]) };
        self.check(result, "say its sample rate (is its clock there?)")?;
        Ok(rate)
    }

    /// True when the driver took the rate.
    fn set_sample_rate(&self, rate: f64) -> bool {
        // SAFETY: both functions take a rate.
        unsafe {
            self.call_with_rate(self.vtbl().can_sample_rate as _, rate) == abi::OK
                && self.call_with_rate(self.vtbl().set_sample_rate as _, rate) == abi::OK
        }
    }

    fn channel_info(&self, channel: i32, is_input: bool) -> anyhow::Result<ChannelInfo> {
        let is_input = if is_input { abi::TRUE } else { abi::FALSE };
        let mut info = ChannelInfo { channel, is_input, is_active: 0, group: 0, sample_type: -1, name: [0; 32] };
        // SAFETY: a structure with the question filled in.
        let result = unsafe { self.call(self.vtbl().get_channel_info as _, [&raw mut info as usize, 0, 0, 0]) };
        self.check(result, "describe a channel")?;
        Ok(info)
    }

    fn create_buffers(&mut self, buffers: &mut [BufferInfo], frames: usize) -> i32 {
        self.connected = true;
        let callbacks = std::ptr::from_ref(self.claim.callbacks()) as usize;
        let arguments = [buffers.as_mut_ptr() as usize, buffers.len(), frames, callbacks];
        // SAFETY: the entries and their count, and callbacks that live for ever.
        unsafe { self.call(self.vtbl().create_buffers as _, arguments) }
    }

    fn dispose_buffers(&self) {
        // SAFETY: no arguments.
        unsafe { self.call(self.vtbl().dispose_buffers as _, [0; 4]) };
    }

    fn output_ready(&self) -> bool {
        // SAFETY: no arguments.
        unsafe { self.call(self.vtbl().output_ready as _, [0; 4]) == abi::OK }
    }

    fn abandon(&self) {
        if !self.abandoned.replace(true) {
            // One initialisation that is never undone: COM must not unload the driver's DLL under it.
            std::mem::forget(Com::new());
        }
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        // The one reference that `load` got.
        // SAFETY: no arguments; the count that is returned is not used.
        unsafe { self.call(self.vtbl().release as _, [0; 4]) };
        if self.abandoned.get() {
            // Its threads may still run, and COM unloads its DLL together with the last apartment.
            keep_loaded(self.code);
        }
        self.claim.keep = self.connected && self.abandoned.get();
    }
}

/// Keeps the DLL that holds `code` in memory until the program ends.
fn keep_loaded(code: *const c_void) {
    let mut module = null_mut();
    let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN;
    // Nothing better can be done if it fails.
    // SAFETY: with this flag the address is only looked up, and `module` is a place for the answer.
    unsafe { GetModuleHandleExW(flags, code.cast(), &mut module) };
}

pub struct Host {
    info: StreamInfo,
    formats: Vec<Format>,
    outputs: usize,
    stream: Option<NonNull<Stream>>,
    // Dropped in this order.
    driver: Driver,
    _window: Window,
    _com: Com,
    _slot: Slot,
}

impl Host {
    pub fn open(name: &str, sample_rate: u32) -> anyhow::Result<Self> {
        let slot = Slot::take()?;
        let com = Com::new()?;
        let window = Window::new();
        let mut driver = Driver::load(name, window.0)?;

        let wanted = f64::from(sample_rate);
        if driver.sample_rate().ok() != Some(wanted) && driver.set_sample_rate(wanted) {
            // Some drivers need a fresh instance after a change of rate.
            drop(driver);
            driver = Driver::load(name, window.0)?;
            if driver.sample_rate().ok() != Some(wanted) {
                driver.set_sample_rate(wanted);
            }
        }
        let rate = driver.sample_rate()?.round() as u32;
        ensure!(
            matches!(rate, 44_100 | 48_000),
            "the driver runs at {rate} Hz, but only 44100 and 48000 Hz can be recorded; change the rate in its panel \
             or on the mixer"
        );

        let (inputs, outputs) = driver.channels()?;
        ensure!(inputs > 0, "the driver has no inputs");
        let buffer_frames = driver.buffer_frames()? as u32;
        let count = inputs.min(MAX_CHANNELS);
        let mut formats = Vec::with_capacity(count);
        let mut names = Vec::with_capacity(count);
        for channel in 0..count {
            let info = driver.channel_info(channel as i32, true)?;
            let number = channel + 1;
            formats.push(Format::from_asio(info.sample_type).with_context(|| {
                format!("input {number} has sample type {}, which this program cannot read", info.sample_type)
            })?);
            let name = text(&info.name);
            names.push(if name.is_empty() { format!("Input {number}") } else { name });
        }

        let info = StreamInfo { driver: name.to_owned(), sample_rate: rate, buffer_frames, inputs: names };
        Ok(Self { info, formats, outputs, stream: None, driver, _window: window, _com: com, _slot: slot })
    }

    /// Buffers for every input; if the driver will not do that, with two outputs besides, or the other way round.
    fn create_buffers(&mut self, frames: usize) -> anyhow::Result<Vec<BufferInfo>> {
        let buffer = |is_input, channel| BufferInfo { is_input, channel, buffers: [null_mut(); 2] };
        let first = WITH_OUTPUTS.load(SeqCst);
        for with_outputs in [first, !first] {
            let outputs = if with_outputs { self.outputs.min(2) } else { 0 };
            if with_outputs && outputs == 0 {
                continue;
            }
            let inputs = (0..self.formats.len()).map(|c| buffer(abi::TRUE, c as i32));
            let mut buffers: Vec<BufferInfo> =
                inputs.chain((0..outputs).map(|c| buffer(abi::FALSE, c as i32))).collect();
            let result = self.driver.create_buffers(&mut buffers, frames);
            if result == abi::OK {
                return Ok(buffers);
            }
            let refused = self.driver.check(result, "prepare its buffers");
            // It may have kept a part.
            self.driver.dispose_buffers();
            if with_outputs != first || self.outputs == 0 {
                refused?;
            }
        }
        bail!("the driver could not prepare its buffers")
    }

    /// Whether the driver now runs in another way than the stream was made for.
    fn settings_changed(&self) -> bool {
        self.driver.buffer_frames().ok() != Some(self.info.buffer_frames as usize)
            || self.driver.sample_rate().ok().map(|rate| rate.round() as u32) != Some(self.info.sample_rate)
            || self.driver.channels().ok().map(|(inputs, _)| inputs.min(MAX_CHANNELS)) != Some(self.formats.len())
    }

    fn new_stream(&self, buffers: &[BufferInfo], frames: usize, writer: CaptureWriter) -> anyhow::Result<Box<Stream>> {
        let (input_buffers, output_buffers) = buffers.split_at(self.formats.len());
        let mut inputs = Vec::with_capacity(self.formats.len());
        for (buffer, &format) in input_buffers.iter().zip(&self.formats) {
            let [first, second] = buffer.buffers;
            ensure!(!first.is_null() && !second.is_null(), "the driver gave no buffer for an input");
            inputs.push(Input { format, buffers: [first.cast_const().cast(), second.cast_const().cast()] });
        }
        // The outputs are only there to please the driver: silence, and never touched again.
        for output in output_buffers {
            let info = self.driver.channel_info(output.channel, false)?;
            let Some(format) = Format::from_asio(info.sample_type) else { continue };
            for half in output.buffers {
                if !half.is_null() {
                    // SAFETY: the driver's output buffer of `frames` samples of this format.
                    unsafe { half.cast::<u8>().write_bytes(0, frames * format.bytes()) };
                }
            }
        }
        let state =
            State { writer, block: vec![0; frames * inputs.len()], positions: Positions::new(self.info.sample_rate) };
        Ok(Box::new(Stream {
            driver: self.driver.object,
            output_ready: self.driver.output_ready(),
            frames,
            inputs,
            rate: f64::from(self.info.sample_rate),
            created: Instant::now(),
            called: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            state: UnsafeCell::new(state),
        }))
    }
}

impl Source for Host {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn start(&mut self, writer: CaptureWriter) -> anyhow::Result<()> {
        ensure!(
            self.stream.is_none() && !self.driver.abandoned.get(),
            "the driver must be opened again before a start"
        );
        ensure!(
            writer.channels() == self.formats.len(),
            "the ring has {} channels, the driver has {}",
            writer.channels(),
            self.formats.len()
        );
        let frames = self.driver.buffer_frames()?;
        ensure!(frames == self.info.buffer_frames as usize, "the buffer size of the driver changed; open it again");
        let line = self.driver.claim.line();
        line.clear();

        let with_outputs = WITH_OUTPUTS.load(SeqCst);
        let buffers = self.create_buffers(frames)?;
        let stream = match self.new_stream(&buffers, frames, writer) {
            Ok(stream) => NonNull::from(Box::leak(stream)),
            Err(error) => {
                self.driver.dispose_buffers();
                return Err(error);
            }
        };
        // Before the start: the driver may call back from inside it.
        line.active.store(stream.as_ptr(), SeqCst);
        self.stream = Some(stream);
        // SAFETY: no arguments.
        let result = unsafe { self.driver.call(self.driver.vtbl().start as _, [0; 4]) };
        if let Err(error) = self.driver.check(result, "start") {
            self.stop();
            // The other way next time. Not a second switch: `stop` may have made one.
            WITH_OUTPUTS.store(!with_outputs, SeqCst);
            return Err(error);
        }
        Ok(())
    }

    fn tick(&mut self) -> SourceEvents {
        pump_messages();
        // Without a stream, what is left in the flags is about an earlier one.
        let Some(stream) = self.stream else { return SourceEvents::default() };
        // SAFETY: freed only by `stop`, on this thread.
        let young = unsafe { stream.as_ref() }.created.elapsed() < SETTLING;
        let line = self.driver.claim.line();
        let reset = line.reopen.swap(false, SeqCst);
        let reset_ignored = reset && young && !self.settings_changed();
        let rate = line.rate.swap(NO_RATE, SeqCst);
        // A rate of 0 means that the clock is gone.
        let rate_changed = rate != NO_RATE && f64::from_bits(rate).round() != f64::from(self.info.sample_rate);
        SourceEvents {
            reopen: (reset && !reset_ignored) || rate_changed || line.broken.swap(false, SeqCst),
            overload: line.overload.swap(false, SeqCst),
            resync: line.resync.swap(false, SeqCst),
            reset_ignored,
            count_leapt: line.leapt.swap(false, SeqCst),
        }
    }

    fn open_control_panel(&mut self) -> anyhow::Result<()> {
        // SAFETY: no arguments.
        match unsafe { self.driver.call(self.driver.vtbl().control_panel as _, [0; 4]) } {
            abi::OK => Ok(()),
            abi::NOT_PRESENT => bail!("this driver has no control panel"),
            result => self.driver.check(result, "open its control panel"),
        }
    }

    fn stop(&mut self) {
        let Some(stream) = self.stream.take() else { return };
        // SAFETY: no arguments.
        unsafe { self.driver.call(self.driver.vtbl().stop as _, [0; 4]) };
        let line = self.driver.claim.line();
        line.active.store(null_mut(), SeqCst);
        {
            // SAFETY: freed below at the earliest.
            let stream = unsafe { stream.as_ref() };
            if !stream.called.load(SeqCst) && stream.created.elapsed() > DUMB {
                WITH_OUTPUTS.fetch_xor(true, SeqCst);
            }
        }
        let mut waited = 0;
        while line.inside.load(SeqCst) != 0 {
            if waited == 2000 {
                // A callback hangs inside the driver. Freeing what it can reach would crash the program, so the
                // stream and the driver are left behind.
                self.driver.abandon();
                return;
            }
            waited += 1;
            std::thread::sleep(Duration::from_millis(1));
        }
        // Not after a crash: a thread of the driver may still use its buffers. The stream is ours and can go.
        self.driver.dispose_buffers();
        // SAFETY: leaked by `start`; no callback holds it and none can find it any more.
        drop(unsafe { Box::from_raw(stream.as_ptr()) });
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_answered_as_the_host_supports_them() {
        let ask = |which, value| {
            // SAFETY: the pointers are not used.
            unsafe { asio_message::<0>(which, value, null_mut(), null_mut()) }
        };
        let supported: Vec<i32> = (0..=16).filter(|&s| ask(selector::SELECTOR_SUPPORTED, s) == 1).collect();
        assert_eq!(supported, [1, 2, 3, 5, 6, 7, 15]);
        assert_eq!(ask(selector::ENGINE_VERSION, 0), 2);
        assert_eq!(ask(selector::SUPPORTS_TIME_INFO, 0), 1);
        assert_eq!(ask(selector::BUFFER_SIZE_CHANGE, 256), 0);
        assert_eq!(ask(8, 0), 0, "time code is not wanted");
    }

    #[test]
    fn every_driver_has_a_line_of_its_own() {
        for (number, line) in LINES.iter().enumerate() {
            line.clear();
            // Copied out: the structure is packed.
            let (message, rate) = (CALLBACKS[number].asio_message, CALLBACKS[number].sample_rate_did_change);
            // SAFETY: the pointers are not used.
            unsafe {
                message(selector::RESYNC_REQUEST, 0, null_mut(), null_mut());
                rate(44_100.0);
            }
            assert!(line.resync.swap(false, SeqCst), "{number}");
            assert_eq!(f64::from_bits(line.rate.swap(NO_RATE, SeqCst)), 44_100.0, "{number}");
            assert!(LINES.iter().all(|line| !line.resync.load(SeqCst)), "{number}");
        }
    }

    #[test]
    fn a_line_is_given_back_unless_its_driver_was_left_behind() {
        let first = Claim::take().unwrap();
        let number = first.number;
        drop(first);
        let mut again = Claim::take().unwrap();
        assert_eq!(again.number, number);
        again.keep = true;
        drop(again);
        let rest: Vec<Claim> = std::iter::from_fn(|| Claim::take().ok()).collect();
        assert_eq!(rest.len(), LINE_COUNT - 1);
        assert!(rest.iter().all(|claim| claim.number != number));
        let message = Claim::take().err().expect("none is left").to_string();
        assert!(message.contains("start it again"), "{message}");
        drop(rest);
        LINES[number].taken.store(false, SeqCst);
    }
}
