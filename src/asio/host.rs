//! One loaded driver and its stream.
//!
//! The driver's callbacks carry no pointer of ours, so the stream they feed is in a static and only one driver can be
//! open at a time. A callback counts itself in `INSIDE` before it looks at `ACTIVE`; `stop` clears `ACTIVE` and then
//! waits for the count to reach zero before anything is freed. Both use `SeqCst`, so one of the two sees the other.

use std::cell::UnsafeCell;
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
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};
use windows_sys::w;

use super::abi::{self, BufferInfo, Callbacks, ChannelInfo, IAsio, Split64, Time, selector, time_flags};
use super::sample::Format;
use super::{direct, guard, registry};
use crate::capture::CaptureWriter;
use crate::source::{MAX_CHANNELS, Source, SourceEvents, StreamInfo};

/// Longest buffer that is taken seriously, in frames.
const MAX_FRAMES: usize = 1 << 16;
/// The sample position is believed after so many blocks in a row that followed each other exactly. A driver that counts
/// in its own way never gets there, and no silence is put into good audio because of it.
const TRUST: u32 = 3;
/// A longer jump of the position is not lost audio but a driver that restarted its count: with no callback for so
/// long, the engine has opened the driver again long before.
const MAX_GAP_SECONDS: u64 = 60;
/// After so many exact blocks (a second or two) the count is known to be good, and a leap in it means something.
const PROVEN: u32 = 100;
/// Some drivers ask for a restart each time they are started. A request in this time counts only if something changed.
const SETTLING: Duration = Duration::from_secs(5);
/// A stream without any callback for this long was not merely stopped early.
const DUMB: Duration = Duration::from_millis(1500);
const NO_RATE: u64 = u64::MAX;

static OPEN: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicPtr<Stream> = AtomicPtr::new(null_mut());
static INSIDE: AtomicUsize = AtomicUsize::new(0);
static REOPEN: AtomicBool = AtomicBool::new(false);
/// A callback panicked: nothing arrives any more until the driver is opened again.
static BROKEN: AtomicBool = AtomicBool::new(false);
static LEAPT: AtomicBool = AtomicBool::new(false);
/// Whether two silent outputs are created besides the inputs. Changes when a start without callbacks shows that the
/// other way may be the right one for this driver.
static WITH_OUTPUTS: AtomicBool = AtomicBool::new(false);
static RESYNC: AtomicBool = AtomicBool::new(false);
static OVERLOAD: AtomicBool = AtomicBool::new(false);
/// Bits of the last sample rate the driver reported, or `NO_RATE`.
static REPORTED_RATE: AtomicU64 = AtomicU64::new(NO_RATE);

static CALLBACKS: Callbacks =
    Callbacks { buffer_switch, sample_rate_did_change, asio_message, buffer_switch_time_info };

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

/// Finds lost audio from the driver's sample position.
struct Positions {
    /// Blocks in a row that began where the last one ended.
    exact: u32,
    expected: u64,
    limit: u64,
    /// Position and clock of the last block of a proven count.
    proven: Option<(u64, u64)>,
}

/// What a block's position says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Before {
    /// It follows the last one, or the count is not to be trusted.
    Nothing,
    Lost(u64),
    /// The count was good until now; how much is missing cannot be told.
    Unknown,
}

impl Positions {
    fn new(limit: u64) -> Self {
        Self { exact: 0, expected: 0, limit, proven: None }
    }

    /// What is missing before the block at `position`. `clock` is the time in frames, from any start.
    fn before(&mut self, position: Option<u64>, frames: u64, clock: u64) -> Before {
        let Some(position) = position else {
            // No position for this block: take it that it follows the last one.
            self.expected = self.expected.wrapping_add(frames);
            return Before::Nothing;
        };
        let jump = position.wrapping_sub(self.expected);
        self.expected = position.wrapping_add(frames);
        if jump == 0 {
            self.exact = self.exact.saturating_add(1);
            if self.exact >= PROVEN {
                self.proven = Some((position, clock));
            }
            return Before::Nothing;
        }
        // Drivers lose whole buffers; less than half of one is a counter that is not exact.
        let possible = jump >= frames.div_ceil(2) && jump <= self.limit;
        // After a loss that was believed a second one may follow at once. Any more must agree with the clock.
        let in_time =
            self.proven.is_some_and(|(p, c)| position.wrapping_sub(p).abs_diff(clock.wrapping_sub(c)) <= 2 * frames);
        if possible && (self.exact >= TRUST || in_time) {
            self.exact = if self.exact > TRUST { TRUST } else { 0 };
            return Before::Lost(jump);
        }
        self.exact = 0;
        if self.proven.take().is_some() { Before::Unknown } else { Before::Nothing }
    }
}

impl Stream {
    /// # Safety
    /// Only from a callback of the driver, with `time` null or the pointer it was given.
    unsafe fn block(&self, index: i32, time: *const Time) {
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
            REPORTED_RATE.store(info.sample_rate.to_bits(), SeqCst);
        }
        self.called.store(true, SeqCst);
        let clock = (self.created.elapsed().as_secs_f64() * self.rate) as u64;
        let gap = match state.positions.before(position, self.frames as u64, clock) {
            Before::Nothing => 0,
            Before::Lost(frames) => frames,
            Before::Unknown => {
                LEAPT.store(true, SeqCst);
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
unsafe fn deliver(index: i32, time: *const Time) {
    INSIDE.fetch_add(1, SeqCst);
    // SAFETY: a stream that `ACTIVE` still holds is not freed while `INSIDE` counts us.
    if let Some(stream) = unsafe { ACTIVE.load(SeqCst).as_ref() } {
        // A panic must not reach the driver. The stream stays `busy`, and the engine opens the driver again.
        // SAFETY: passed on from the caller.
        if catch_unwind(AssertUnwindSafe(|| unsafe { stream.block(index, time) })).is_err() {
            BROKEN.store(true, SeqCst);
        }
    }
    INSIDE.fetch_sub(1, SeqCst);
}

unsafe extern "system" fn buffer_switch(index: i32, _direct: i32) {
    // SAFETY: called by the driver.
    unsafe { deliver(index, null()) }
}

unsafe extern "system" fn buffer_switch_time_info(time: *mut Time, index: i32, _direct: i32) -> *mut Time {
    // SAFETY: called by the driver.
    unsafe { deliver(index, time) }
    null_mut()
}

unsafe extern "system" fn sample_rate_did_change(rate: f64) {
    REPORTED_RATE.store(rate.to_bits(), SeqCst);
}

/// The driver may call this from any thread, also while it is being set up: only flags are set here.
unsafe extern "system" fn asio_message(which: i32, value: i32, _message: *mut c_void, _opt: *mut f64) -> i32 {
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
            REOPEN.store(true, SeqCst);
            1
        }
        // Answering "no" makes the driver send a reset request; not every driver does.
        selector::BUFFER_SIZE_CHANGE => {
            REOPEN.store(true, SeqCst);
            0
        }
        selector::RESYNC_REQUEST => {
            RESYNC.store(true, SeqCst);
            1
        }
        selector::OVERLOAD => {
            OVERLOAD.store(true, SeqCst);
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

/// The COM object, released on drop.
struct Driver {
    object: NonNull<IAsio>,
    /// Set when a callback hangs inside it, or when it crashed: nothing may be called on it any more.
    abandoned: bool,
}

impl Driver {
    fn load(name: &str, window: HWND) -> anyhow::Result<Self> {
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
        let driver = Self { object: object.cast(), abandoned: false };
        // SAFETY: a live driver.
        if unsafe { (driver.vtbl().init)(driver.this(), window) } == abi::FALSE {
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

    fn last_error(&self) -> String {
        let mut message = [0; 512];
        // SAFETY: the specification asks for 124 bytes.
        unsafe { (self.vtbl().get_error_message)(self.this(), message.as_mut_ptr()) };
        let message = text(&message);
        if message.is_empty() { "no reason given".to_owned() } else { message }
    }

    fn check(&self, result: i32, what: &str) -> anyhow::Result<()> {
        ensure!(result == abi::OK, "the driver could not {what}: {} (error {result})", self.last_error());
        Ok(())
    }

    /// Number of inputs and outputs.
    fn channels(&self) -> anyhow::Result<(usize, usize)> {
        let (mut inputs, mut outputs) = (0, 0);
        // SAFETY: a live driver and two places for the result.
        let result = unsafe { (self.vtbl().get_channels)(self.this(), &mut inputs, &mut outputs) };
        self.check(result, "say how many channels it has")?;
        Ok((inputs.max(0) as usize, outputs.max(0) as usize))
    }

    /// The buffer size set in the driver's panel.
    fn buffer_frames(&self) -> anyhow::Result<usize> {
        let (mut min, mut max, mut preferred, mut granularity) = (0, 0, 0, 0);
        // SAFETY: a live driver and four places for the result.
        let result =
            unsafe { (self.vtbl().get_buffer_size)(self.this(), &mut min, &mut max, &mut preferred, &mut granularity) };
        self.check(result, "say its buffer size")?;
        usize::try_from(preferred)
            .ok()
            .filter(|frames| (1..=MAX_FRAMES).contains(frames))
            .with_context(|| format!("the driver reports a buffer of {preferred} samples"))
    }

    fn sample_rate(&self) -> anyhow::Result<f64> {
        let mut rate = 0.0;
        // SAFETY: a live driver and a place for the result.
        let result = unsafe { (self.vtbl().get_sample_rate)(self.this(), &mut rate) };
        self.check(result, "say its sample rate (is its clock there?)")?;
        Ok(rate)
    }

    /// True when the driver took the rate.
    fn set_sample_rate(&self, rate: f64) -> bool {
        // SAFETY: a live driver.
        unsafe {
            (self.vtbl().can_sample_rate)(self.this(), rate) == abi::OK
                && (self.vtbl().set_sample_rate)(self.this(), rate) == abi::OK
        }
    }

    fn channel_info(&self, channel: i32, is_input: bool) -> anyhow::Result<ChannelInfo> {
        let is_input = if is_input { abi::TRUE } else { abi::FALSE };
        let mut info = ChannelInfo { channel, is_input, is_active: 0, group: 0, sample_type: -1, name: [0; 32] };
        // SAFETY: a live driver and a structure with the question filled in.
        let result = unsafe { (self.vtbl().get_channel_info)(self.this(), &mut info) };
        self.check(result, "describe a channel")?;
        Ok(info)
    }

    fn create_buffers(&self, buffers: &mut [BufferInfo], frames: usize) -> i32 {
        let (count, frames) = (buffers.len() as i32, frames as i32);
        // SAFETY: `count` entries, and callbacks that live for ever.
        unsafe { (self.vtbl().create_buffers)(self.this(), buffers.as_mut_ptr(), count, frames, &CALLBACKS) }
    }

    fn dispose_buffers(&mut self) {
        self.end(self.vtbl().dispose_buffers);
    }

    /// One of the calls that end things. A driver whose device is gone may crash in them.
    fn end(&mut self, call: unsafe extern "system" fn(*mut IAsio) -> i32) {
        if self.abandoned {
            return;
        }
        // SAFETY: only the type of the pointer differs, and it points to a live driver.
        let result = unsafe {
            let call = std::mem::transmute::<unsafe extern "system" fn(*mut IAsio) -> i32, guard::Call>(call);
            guard::call(call, self.this().cast())
        };
        if result.is_err() {
            self.abandon();
        }
    }

    fn abandon(&mut self) {
        self.abandoned = true;
        // One initialisation that is never undone: COM must not unload the driver's DLL under it.
        std::mem::forget(Com::new());
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        // SAFETY: a count as `u32` or as `i32` is returned in the same way.
        let release = unsafe {
            std::mem::transmute::<
                unsafe extern "system" fn(*mut IAsio) -> u32,
                unsafe extern "system" fn(*mut IAsio) -> i32,
            >(self.vtbl().release)
        };
        // The one reference that `load` got.
        self.end(release);
    }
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
        // SAFETY: a live driver.
        let output_ready = unsafe { (self.driver.vtbl().output_ready)(self.driver.this()) } == abi::OK;
        let state = State {
            writer,
            block: vec![0; frames * inputs.len()],
            positions: Positions::new(MAX_GAP_SECONDS * u64::from(self.info.sample_rate)),
        };
        Ok(Box::new(Stream {
            driver: self.driver.object,
            output_ready,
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
        ensure!(self.stream.is_none() && !self.driver.abandoned, "the driver must be opened again before a start");
        ensure!(
            writer.channels() == self.formats.len(),
            "the ring has {} channels, the driver has {}",
            writer.channels(),
            self.formats.len()
        );
        let frames = self.driver.buffer_frames()?;
        ensure!(frames == self.info.buffer_frames as usize, "the buffer size of the driver changed; open it again");
        for flag in [&REOPEN, &RESYNC, &OVERLOAD, &BROKEN, &LEAPT] {
            flag.store(false, SeqCst);
        }
        REPORTED_RATE.store(NO_RATE, SeqCst);

        let buffers = self.create_buffers(frames)?;
        let stream = match self.new_stream(&buffers, frames, writer) {
            Ok(stream) => NonNull::from(Box::leak(stream)),
            Err(error) => {
                self.driver.dispose_buffers();
                return Err(error);
            }
        };
        // Before the start: the driver may call back from inside it.
        ACTIVE.store(stream.as_ptr(), SeqCst);
        self.stream = Some(stream);
        // SAFETY: a live driver with buffers.
        let result = unsafe { (self.driver.vtbl().start)(self.driver.this()) };
        if let Err(error) = self.driver.check(result, "start") {
            self.stop();
            WITH_OUTPUTS.fetch_xor(true, SeqCst);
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
        let reset = REOPEN.swap(false, SeqCst);
        let reset_ignored = reset && young && !self.settings_changed();
        let rate = REPORTED_RATE.swap(NO_RATE, SeqCst);
        // A rate of 0 means that the clock is gone.
        let rate_changed = rate != NO_RATE && f64::from_bits(rate).round() != f64::from(self.info.sample_rate);
        SourceEvents {
            reopen: (reset && !reset_ignored) || rate_changed || BROKEN.swap(false, SeqCst),
            overload: OVERLOAD.swap(false, SeqCst),
            resync: RESYNC.swap(false, SeqCst),
            reset_ignored,
            count_leapt: LEAPT.swap(false, SeqCst),
        }
    }

    fn open_control_panel(&mut self) -> anyhow::Result<()> {
        // SAFETY: a live driver.
        match unsafe { (self.driver.vtbl().control_panel)(self.driver.this()) } {
            abi::OK => Ok(()),
            abi::NOT_PRESENT => bail!("this driver has no control panel"),
            result => self.driver.check(result, "open its control panel"),
        }
    }

    fn stop(&mut self) {
        let Some(stream) = self.stream.take() else { return };
        self.driver.end(self.driver.vtbl().stop);
        ACTIVE.store(null_mut(), SeqCst);
        {
            // SAFETY: freed below at the earliest.
            let stream = unsafe { stream.as_ref() };
            if !stream.called.load(SeqCst) && stream.created.elapsed() > DUMB {
                WITH_OUTPUTS.fetch_xor(true, SeqCst);
            }
        }
        let mut waited = 0;
        while INSIDE.load(SeqCst) != 0 {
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

    fn gaps(positions: &[Option<u64>]) -> Vec<u64> {
        let mut tracker = Positions::new(10_000);
        let lost = |before| if let Before::Lost(frames) = before { frames } else { 0 };
        positions.iter().map(|&p| lost(tracker.before(p, 100, 0))).collect()
    }

    /// A tracker that has seen 200 exact blocks of 100 frames, in time.
    fn proven() -> Positions {
        let mut tracker = Positions::new(10_000);
        for n in 0..200 {
            assert_eq!(tracker.before(Some(n * 100), 100, n * 100), Before::Nothing);
        }
        tracker
    }

    #[test]
    fn many_losses_in_a_row_are_believed_while_they_agree_with_the_clock() {
        let mut tracker = proven();
        for n in 0..50 {
            // Every second buffer is lost.
            let position = 20_100 + n * 200;
            assert_eq!(tracker.before(Some(position), 100, position + 30), Before::Lost(100), "{n}");
        }
        assert_eq!(tracker.before(Some(30_000), 100, 30_000), Before::Nothing);
    }

    #[test]
    fn a_good_count_that_goes_wrong_is_reported_once_and_adds_no_silence() {
        // It starts again from zero.
        let mut tracker = proven();
        assert_eq!(tracker.before(Some(0), 100, 60_000), Before::Unknown);
        assert_eq!(tracker.before(Some(100), 100, 60_100), Before::Nothing);
        // It counts twice as fast from now on.
        let mut tracker = proven();
        let after: Vec<Before> =
            (0..50).map(|n| tracker.before(Some(20_100 + n * 200), 100, 20_000 + n * 100)).collect();
        assert!(after.iter().filter(|b| matches!(b, Before::Lost(_))).count() <= 3, "{after:?}");
        assert_eq!(after.iter().filter(|b| **b == Before::Unknown).count(), 1);
    }

    #[test]
    fn a_jump_of_the_position_is_the_lost_audio() {
        let got = gaps(&[Some(700), Some(800), Some(900), Some(1000), Some(1377), Some(1477)]);
        assert_eq!(got, [0, 0, 0, 0, 277, 0]);
    }

    #[test]
    fn the_first_callbacks_are_not_trusted() {
        assert_eq!(gaps(&[Some(0), Some(0), Some(5000), Some(5100), Some(5300)]), [0, 0, 0, 0, 0]);
    }

    #[test]
    fn a_position_that_restarts_or_leaps_is_followed_without_silence() {
        let start = [Some(0), Some(100), Some(200), Some(300), Some(400)];
        assert_eq!(gaps(&[&start[..], &[Some(0), Some(100)]].concat()), [0; 7]);
        assert_eq!(gaps(&[&start[..], &[Some(1 << 40), Some((1 << 40) + 100)]].concat()), [0; 7]);
    }

    #[test]
    fn a_counter_that_is_not_exact_never_puts_silence_into_good_audio() {
        let double: Vec<_> = (0..50).map(|n| Some(n * 200)).collect();
        assert_eq!(gaps(&double), [0; 50]);
        let jitter: Vec<_> = (0..50).map(|n| Some(n * 100 + (n % 3) * 7)).collect();
        assert_eq!(gaps(&jitter), [0; 50]);
        // Exact at first, then counting in another way: at most two blocks are taken for losses.
        let turns: Vec<_> = (0..20).map(|n| Some(n * 100)).chain((0..30).map(|n| Some(2100 + n * 200))).collect();
        assert!(gaps(&turns).iter().filter(|&&gap| gap > 0).count() <= 2);
    }

    #[test]
    fn two_losses_in_a_row_are_both_measured() {
        let got = gaps(&[Some(0), Some(100), Some(200), Some(300), Some(400), Some(600), Some(900), Some(1000)]);
        assert_eq!(got, [0, 0, 0, 0, 0, 100, 200, 0]);
    }

    #[test]
    fn a_block_without_a_position_is_taken_to_follow_the_last_one() {
        assert_eq!(gaps(&[Some(0), Some(100), Some(200), None, Some(400), Some(560)]), [0, 0, 0, 0, 0, 60]);
    }

    #[test]
    fn messages_are_answered_as_the_host_supports_them() {
        let ask = |which, value| {
            // SAFETY: the pointers are not used.
            unsafe { asio_message(which, value, null_mut(), null_mut()) }
        };
        let supported: Vec<i32> = (0..=16).filter(|&s| ask(selector::SELECTOR_SUPPORTED, s) == 1).collect();
        assert_eq!(supported, [1, 2, 3, 5, 6, 7, 15]);
        assert_eq!(ask(selector::ENGINE_VERSION, 0), 2);
        assert_eq!(ask(selector::SUPPORTS_TIME_INFO, 0), 1);
        assert_eq!(ask(selector::BUFFER_SIZE_CHANGE, 256), 0);
        assert_eq!(ask(8, 0), 0, "time code is not wanted");
    }
}
