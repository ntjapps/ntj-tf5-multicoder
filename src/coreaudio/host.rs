//! One open device and its stream.
//!
//! What Core Audio calls gets a pointer to a `Gate`, which is never freed: a callback or a notification may still come
//! after the device was stopped or pulled out, and Core Audio does not say when the last one is through. A callback
//! counts itself in `inside` before it looks for the stream; `stop` takes the stream out of the gate and then waits
//! for the count to reach zero before the stream is freed. Both use `SeqCst`, so one of the two sees the other.

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::Command;
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::Ordering::{Acquire, Release, SeqCst};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize};
use std::sync::{Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail, ensure};
use objc2_core_audio as ca;
use objc2_core_audio::{AudioDeviceIOProcID, AudioObjectID, AudioObjectPropertyAddress};
use objc2_core_audio_types::{
    AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp, AudioTimeStampFlags, AudioValueRange,
    kAudioFormatFlagIsBigEndian, kAudioFormatFlagIsFloat, kAudioFormatLinearPCM,
};

use super::names::{self, Device, NotFound};
use super::permission::{self, Permission, permission};
use super::positions::{Before, Positions};
use super::{hal, samples};
use crate::capture::CaptureWriter;
use crate::source::{MAX_CHANNELS, Source, SourceEvents, StreamInfo};

/// A device takes a new sample rate some time after it was asked to.
const RATE_PATIENCE: Duration = Duration::from_secs(2);
/// A device that is gone may hold up the calls that end its stream.
const STOP_PATIENCE: Duration = Duration::from_secs(3);
/// The callback converts this many frames at a time, or a whole buffer if that is more.
const BLOCK_FRAMES: usize = 4096;
/// Audio that may be missing is told once in this time, not for every block.
const LEAP_PAUSE: Duration = Duration::from_secs(1);
/// After this long without any sound, the permission is looked at again.
const SILENCE: Duration = Duration::from_secs(5);

/// Name and UID of the device opened last.
static LAST: Mutex<Option<(String, String)>> = Mutex::new(None);

struct Gate {
    stream: AtomicPtr<Stream>,
    inside: AtomicUsize,
    /// Something about the device changed; `tick` finds out whether it matters.
    look: AtomicBool,
    overload: AtomicBool,
    /// Nothing useful arrives any more until the device is opened again.
    broken: AtomicBool,
    leapt: AtomicBool,
    /// A sample other than zero arrived.
    heard: AtomicBool,
}

/// What the callback works on.
struct Stream {
    channels: usize,
    rate: f64,
    created: Instant,
    /// Held by the callback that uses `state`.
    busy: AtomicBool,
    state: UnsafeCell<State>,
}

struct State {
    writer: CaptureWriter,
    /// Interleaved, made before the start: the callback allocates nothing.
    block: Vec<i32>,
    positions: Positions,
}

impl Stream {
    /// # Safety
    /// Only from the callback, with what it was given.
    unsafe fn block(&self, gate: &Gate, time: *const AudioTimeStamp, input: *const AudioBufferList) {
        // Core Audio makes one call at a time. Should it not, the block is dropped, and its sample time shows the loss.
        if self.busy.swap(true, Acquire) {
            return;
        }
        // SAFETY: `busy` makes this the only reference.
        let state = unsafe { &mut *self.state.get() };
        // SAFETY: Core Audio's list, complete and valid for the length of the callback.
        let buffers = unsafe { hal::buffers(input) };
        let streams = buffers.iter().map(|buffer| {
            let data = if buffer.mData.is_null() {
                &[][..]
            } else {
                // SAFETY: Core Audio's buffer of so many bytes, filled and unchanged until we return.
                unsafe { std::slice::from_raw_parts(buffer.mData.cast::<u8>(), buffer.mDataByteSize as usize) }
            };
            (data, buffer.mNumberChannels as usize)
        });
        let frames = streams.clone().map(|(data, channels)| samples::frames_in(data.len(), channels)).max();
        let frames = frames.unwrap_or(0);
        if streams.clone().map(|(_, channels)| channels).sum::<usize>() != self.channels {
            gate.broken.store(true, SeqCst);
        } else if frames > 0 {
            // SAFETY: null, or Core Audio's structure, valid for the length of the callback.
            let time = unsafe { time.as_ref() };
            let time = time.filter(|time| time.mFlags.contains(AudioTimeStampFlags::SampleTimeValid));
            let position = time.map(|time| time.mSampleTime);
            let clock = (self.created.elapsed().as_secs_f64() * self.rate) as u64;
            let mut gap = match state.positions.before(position, frames as u64, clock) {
                Before::Nothing => 0,
                Before::Lost(frames) => frames,
                Before::Unknown => {
                    gate.leapt.store(true, SeqCst);
                    0
                }
            };
            let most = state.block.len() / self.channels;
            let mut from = 0;
            while from < frames {
                let part = (frames - from).min(most);
                let block = &mut state.block[..part * self.channels];
                let mut first = 0;
                for (data, channels) in streams.clone() {
                    // A stream that delivers less than the others is silent for the rest, and that is told.
                    if !samples::interleave(data, channels, from, block, first, self.channels) {
                        gate.leapt.store(true, SeqCst);
                    }
                    first += channels;
                }
                if block.iter().any(|&sample| sample != 0) {
                    gate.heard.store(true, SeqCst);
                }
                state.writer.push(block, gap);
                gap = 0;
                from += part;
            }
        }
        // With no frames nothing is pushed: the engine's watchdog then sees a device that delivers nothing.
        self.busy.store(false, Release);
    }
}

/// The type of `io_proc`. The bindings say that no pointer is null, which the documentation does not.
type IoProc = unsafe extern "C-unwind" fn(
    AudioObjectID,
    *const AudioTimeStamp,
    *const AudioBufferList,
    *const AudioTimeStamp,
    *mut AudioBufferList,
    *const AudioTimeStamp,
    *mut c_void,
) -> i32;

type NonNullProc = unsafe extern "C-unwind" fn(
    AudioObjectID,
    NonNull<AudioTimeStamp>,
    NonNull<AudioBufferList>,
    NonNull<AudioTimeStamp>,
    NonNull<AudioBufferList>,
    NonNull<AudioTimeStamp>,
    *mut c_void,
) -> i32;

unsafe extern "C-unwind" fn io_proc(
    _device: AudioObjectID,
    _now: *const AudioTimeStamp,
    input: *const AudioBufferList,
    input_time: *const AudioTimeStamp,
    output: *mut AudioBufferList,
    _output_time: *const AudioTimeStamp,
    gate: *mut c_void,
) -> i32 {
    // A mixer also has outputs, and whatever is left in their buffers would be played.
    // SAFETY: Core Audio's lists, complete and valid for the length of the callback.
    for buffer in unsafe { hal::buffers(output) } {
        if !buffer.mData.is_null() {
            // SAFETY: a buffer of so many bytes that is ours to fill.
            unsafe { buffer.mData.cast::<u8>().write_bytes(0, buffer.mDataByteSize as usize) };
        }
    }
    // SAFETY: the pointer given with the callback, to a gate that is never freed.
    let gate = unsafe { &*gate.cast::<Gate>() };
    gate.inside.fetch_add(1, SeqCst);
    // SAFETY: a stream that is still in the gate is not freed while `inside` counts us.
    if let Some(stream) = unsafe { gate.stream.load(SeqCst).as_ref() } {
        // A panic must not reach Core Audio. The stream stays `busy`, and the engine opens the device again.
        // SAFETY: what the callback was given.
        if catch_unwind(AssertUnwindSafe(|| unsafe { stream.block(gate, input_time, input) })).is_err() {
            gate.broken.store(true, SeqCst);
        }
    }
    gate.inside.fetch_sub(1, SeqCst);
    0
}

/// Called from any thread, also in the middle of our own calls: only flags are set here.
unsafe extern "C-unwind" fn changed(
    _object: AudioObjectID,
    count: u32,
    addresses: NonNull<AudioObjectPropertyAddress>,
    gate: *mut c_void,
) -> i32 {
    // SAFETY: the pointer given with the listener, to a gate that is never freed.
    let gate = unsafe { &*gate.cast::<Gate>() };
    // SAFETY: Core Audio's list of so many addresses.
    for address in unsafe { std::slice::from_raw_parts(addresses.as_ptr(), count as usize) } {
        match address.mSelector {
            ca::kAudioDeviceProcessorOverload => gate.overload.store(true, SeqCst),
            ca::kAudioDevicePropertyIOStoppedAbnormally => gate.broken.store(true, SeqCst),
            _ => gate.look.store(true, SeqCst),
        }
    }
    0
}

/// Every device that has inputs.
pub(super) fn devices() -> anyhow::Result<Vec<Device>> {
    hal::use_own_thread();
    let ids = hal::objects(hal::SYSTEM, hal::global(ca::kAudioHardwarePropertyDevices))?;
    let devices = ids.into_iter().filter_map(|id| {
        let hidden = hal::get::<u32>(id, hal::global(ca::kAudioDevicePropertyIsHidden)).is_ok_and(|h| h != 0);
        // A device that is being unplugged answers with errors, and is left out.
        let has_inputs = hal::input_streams(id).is_ok_and(|streams| streams.iter().sum::<usize>() > 0);
        let uid = hal::text(id, hal::global(ca::kAudioDevicePropertyDeviceUID))?;
        let name = hal::text(id, hal::global(ca::kAudioObjectPropertyName)).unwrap_or_else(|| uid.clone());
        (has_inputs && !hidden).then_some(Device { id, name, uid })
    });
    Ok(devices.collect())
}

/// How a device runs: the stream was made for this, and a change means that it must be opened again.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Setup {
    rate: u32,
    /// Channels of each input stream.
    streams: Vec<usize>,
}

impl Setup {
    fn read(device: AudioObjectID) -> anyhow::Result<Self> {
        let alive = hal::get::<u32>(device, hal::global(ca::kAudioDevicePropertyDeviceIsAlive))?;
        ensure!(alive != 0, "the device is gone");
        let rate = rate(device)?;
        let streams = hal::input_streams(device).context("the device does not say which inputs it has")?;
        for stream in input_stream_objects(device).context("the device does not list its streams")? {
            let format: AudioStreamBasicDescription =
                hal::get(stream, hal::global(ca::kAudioStreamPropertyVirtualFormat))
                    .context("the device does not say which kind of samples it has")?;
            let float = format.mFormatFlags & (kAudioFormatFlagIsFloat | kAudioFormatFlagIsBigEndian);
            ensure!(
                format.mFormatID == kAudioFormatLinearPCM
                    && float == kAudioFormatFlagIsFloat
                    && format.mBitsPerChannel == 32
                    && format.mBytesPerFrame == 4 * format.mChannelsPerFrame,
                "the device delivers a kind of samples that this program cannot read. Another program may have changed \
                 it: close other audio programs"
            );
        }
        Ok(Self { rate, streams })
    }
}

fn rate(device: AudioObjectID) -> anyhow::Result<u32> {
    let rate: f64 = hal::get(device, hal::global(ca::kAudioDevicePropertyNominalSampleRate))
        .context("the device does not say its sample rate")?;
    Ok(rate.round() as u32)
}

fn input_stream_objects(device: AudioObjectID) -> anyhow::Result<Vec<AudioObjectID>> {
    hal::objects(device, hal::input(ca::kAudioDevicePropertyStreams, 0))
}

/// Asks for the rate and waits until the device has it. A device that refuses stays as it is.
fn ask_for_rate(device: AudioObjectID, wanted: u32) {
    let address = hal::global(ca::kAudioDevicePropertyNominalSampleRate);
    if rate(device).ok() == Some(wanted) || hal::set(device, address, f64::from(wanted)).is_err() {
        return;
    }
    let asked = Instant::now();
    while rate(device).is_ok_and(|rate| rate != wanted) && asked.elapsed() < RATE_PATIENCE {
        thread::sleep(Duration::from_millis(20));
    }
}

/// Asks for our buffer size and returns the one that the device then has.
fn ask_for_buffer(device: AudioObjectID) -> anyhow::Result<u32> {
    let address = hal::global(ca::kAudioDevicePropertyBufferFrameSize);
    if let Ok(range) = hal::get::<AudioValueRange>(device, hal::global(ca::kAudioDevicePropertyBufferFrameSizeRange)) {
        // Whatever the answer: every block says how long it is.
        let _ = hal::set(device, address, samples::buffer_size(range.mMinimum, range.mMaximum));
    }
    hal::get(device, address).context("the device does not say its buffer size")
}

/// Time that this computer has slept since it was started. No audio arrives meanwhile, and most clocks stand still.
fn slept() -> Duration {
    unsafe extern "C" {
        fn clock_gettime_nsec_np(clock: i32) -> u64;
    }
    const MONOTONIC_RAW: i32 = 4;
    const UPTIME_RAW: i32 = 8;
    // SAFETY: takes the number of a clock only. The first of these goes on during sleep, the second does not.
    let (all, awake) = unsafe { (clock_gettime_nsec_np(MONOTONIC_RAW), clock_gettime_nsec_np(UPTIME_RAW)) };
    Duration::from_nanos(all.saturating_sub(awake))
}

/// A stream that was started, or nearly.
struct Running {
    gate: &'static Gate,
    proc_id: AudioDeviceIOProcID,
    listeners: Vec<(AudioObjectID, AudioObjectPropertyAddress)>,
    slept: Duration,
    leap_told: Option<Instant>,
    listened: Instant,
}

pub(super) struct Host {
    info: StreamInfo,
    device: AudioObjectID,
    setup: Setup,
    running: Option<Running>,
}

impl Host {
    pub fn open(name: &str, sample_rate: u32) -> anyhow::Result<Self> {
        let devices = devices().context("the audio devices of this Mac cannot be listed")?;
        let last = LAST.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let last_uid = last.as_ref().filter(|(n, _)| n == name).map(|(_, uid)| uid.as_str());
        let device = names::find(name, &devices, last_uid).map_err(|not_found| match not_found {
            NotFound::Missing => anyhow!("the device is not there. Is it on and connected?"),
            NotFound::Several => anyhow!("several devices have this name. Choose one of them in the list"),
        })?;
        permission::ensure()?;

        ask_for_rate(device.id, sample_rate);
        let setup = Setup::read(device.id)?;
        ensure!(
            matches!(setup.rate, 44_100 | 48_000),
            "the device runs at {} Hz, but only 44100 and 48000 Hz can be recorded; change the rate in Audio MIDI Setup \
             or on the mixer",
            setup.rate
        );
        let channels: usize = setup.streams.iter().sum();
        ensure!(channels > 0, "the device has no inputs");
        ensure!(channels <= MAX_CHANNELS, "the device has {channels} inputs, but only {MAX_CHANNELS} can be recorded");
        let buffer_frames = ask_for_buffer(device.id)?;
        let inputs = (1..=channels)
            .map(|number| {
                hal::text(device.id, hal::input(ca::kAudioObjectPropertyElementName, number as u32))
                    .unwrap_or_else(|| format!("Input {number}"))
            })
            .collect();

        *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some((name.to_owned(), device.uid.clone()));
        let info = StreamInfo { driver: name.to_owned(), sample_rate: setup.rate, buffer_frames, inputs };
        Ok(Self { info, device: device.id, setup, running: None })
    }

    fn unchanged(&self) -> bool {
        Setup::read(self.device).is_ok_and(|setup| setup == self.setup)
    }

    /// Has `changed` called for everything that matters. Returns what was accepted.
    fn listen(&self, gate: &'static Gate) -> anyhow::Result<Vec<(AudioObjectID, AudioObjectPropertyAddress)>> {
        let needed = [
            (self.device, hal::global(ca::kAudioDevicePropertyDeviceIsAlive)),
            (self.device, hal::global(ca::kAudioDevicePropertyNominalSampleRate)),
        ];
        let useful = [
            (self.device, hal::input(ca::kAudioDevicePropertyStreamConfiguration, 0)),
            (self.device, hal::global(ca::kAudioDeviceProcessorOverload)),
            (self.device, hal::global(ca::kAudioDevicePropertyIOStoppedAbnormally)),
        ];
        let formats = input_stream_objects(self.device)?
            .into_iter()
            .map(|stream| (stream, hal::global(ca::kAudioStreamPropertyVirtualFormat)));
        let mut listeners = Vec::new();
        for (n, (object, mut address)) in needed.into_iter().chain(useful).chain(formats).enumerate() {
            let address_ptr = NonNull::from(&mut address);
            // SAFETY: a listener of the right kind, with a gate that is never freed.
            let status = unsafe {
                ca::AudioObjectAddPropertyListener(
                    object,
                    address_ptr,
                    Some(changed),
                    std::ptr::from_ref(gate) as *mut _,
                )
            };
            match hal::check(status) {
                Ok(()) => listeners.push((object, address)),
                Err(error) if n < needed.len() => {
                    unlisten(gate, &listeners);
                    return Err(error.context("the device cannot be watched"));
                }
                Err(_) => {}
            }
        }
        Ok(listeners)
    }
}

fn unlisten(gate: &'static Gate, listeners: &[(AudioObjectID, AudioObjectPropertyAddress)]) {
    for &(object, mut address) in listeners {
        let address = NonNull::from(&mut address);
        // An object that is gone has no listeners any more, so the answer does not matter.
        // SAFETY: the same arguments as when it was added.
        let _ = unsafe {
            ca::AudioObjectRemovePropertyListener(object, address, Some(changed), std::ptr::from_ref(gate) as *mut _)
        };
    }
}

impl Source for Host {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn start(&mut self, writer: CaptureWriter) -> anyhow::Result<()> {
        ensure!(self.running.is_none(), "the device must be stopped before a start");
        let channels = self.info.inputs.len();
        ensure!(
            writer.channels() == channels,
            "the ring has {} channels, the device has {channels}",
            writer.channels()
        );
        let stream = Box::new(Stream {
            channels,
            rate: f64::from(self.info.sample_rate),
            created: Instant::now(),
            busy: AtomicBool::new(false),
            state: UnsafeCell::new(State {
                writer,
                block: vec![0; channels * BLOCK_FRAMES.max(self.info.buffer_frames as usize)],
                positions: Positions::new(self.info.sample_rate),
            }),
        });
        // A few bytes for every start, see the top of this file.
        let gate: &'static Gate = Box::leak(Box::new(Gate {
            stream: AtomicPtr::new(Box::into_raw(stream)),
            inside: AtomicUsize::new(0),
            look: AtomicBool::new(false),
            overload: AtomicBool::new(false),
            broken: AtomicBool::new(false),
            leapt: AtomicBool::new(false),
            heard: AtomicBool::new(false),
        }));
        // From here on `stop` clears up.
        let running = self.running.insert(Running {
            gate,
            proc_id: None,
            listeners: Vec::new(),
            slept: slept(),
            leap_told: None,
            listened: Instant::now(),
        });
        let proc_id = NonNull::from(&mut running.proc_id);
        let client = std::ptr::from_ref(gate) as *mut c_void;
        // SAFETY: only the types of the pointers differ, and those are passed in the same way.
        let callback = unsafe { std::mem::transmute::<IoProc, NonNullProc>(io_proc) };
        // SAFETY: a callback of the right kind, with a gate that is never freed.
        let created =
            hal::check(unsafe { ca::AudioDeviceCreateIOProcID(self.device, Some(callback), client, proc_id) });
        let started = created.and_then(|()| self.listen(gate)).and_then(|listeners| {
            let running = self.running.as_mut().context("internal error")?;
            running.listeners = listeners;
            let proc_id = running.proc_id;
            // What changed before the listeners were there is seen here, what changes later by them.
            ensure!(self.unchanged(), "the device changed; open it again");
            // SAFETY: the callback created above.
            hal::check(unsafe { ca::AudioDeviceStart(self.device, proc_id) })
                .context("is another program using it alone?")
        });
        if let Err(error) = started {
            self.stop();
            return Err(error.context("the device could not be started"));
        }
        Ok(())
    }

    fn tick(&mut self) -> SourceEvents {
        let Some(running) = &mut self.running else { return SourceEvents::default() };
        let gate = running.gate;
        let mut reopen = gate.broken.swap(false, SeqCst);
        let slept = slept();
        if slept.saturating_sub(running.slept) > Duration::from_secs(1) {
            running.slept = slept;
            reopen = true;
        }
        let count_leapt =
            running.leap_told.is_none_or(|told| told.elapsed() >= LEAP_PAUSE) && gate.leapt.swap(false, SeqCst);
        if count_leapt {
            running.leap_told = Some(Instant::now());
        }
        if running.listened.elapsed() >= SILENCE {
            running.listened = Instant::now();
            // Zeros from every input are what a program gets whose permission was taken away.
            reopen |= !gate.heard.swap(false, SeqCst) && permission() != Permission::Allowed;
        }
        reopen |= gate.look.swap(false, SeqCst) && !self.unchanged();
        SourceEvents { reopen, overload: gate.overload.swap(false, SeqCst), count_leapt, ..SourceEvents::default() }
    }

    fn open_control_panel(&mut self) -> anyhow::Result<()> {
        // The settings of every device are in this program of macOS.
        let opened = Command::new("/usr/bin/open").args(["-b", "com.apple.audio.AudioMIDISetup"]).status()?;
        if !opened.success() {
            bail!("Audio MIDI Setup could not be opened");
        }
        Ok(())
    }

    fn stop(&mut self) {
        let Some(Running { gate, proc_id, listeners, .. }) = self.running.take() else { return };
        let stream = gate.stream.swap(null_mut(), SeqCst);
        // Our callback only computes, so this is short. Without an end the stream is left behind: freeing it would
        // crash the program.
        let since = Instant::now();
        while gate.inside.load(SeqCst) != 0 && since.elapsed() < STOP_PATIENCE {
            thread::sleep(Duration::from_millis(1));
        }
        if gate.inside.load(SeqCst) == 0 && !stream.is_null() {
            // SAFETY: from the box made by `start`; no callback holds it and none can find it any more.
            drop(unsafe { Box::from_raw(stream) });
        }

        // On a thread that can be left behind: these calls may hang when the device was pulled out, and what comes of
        // them later finds only the gate.
        let device = self.device;
        let (done, ended) = mpsc::channel::<()>();
        let end = move || {
            unlisten(gate, &listeners);
            if proc_id.is_some() {
                // The answers do not matter: a device that is gone has stopped.
                // SAFETY: the callback that `start` created.
                unsafe {
                    ca::AudioDeviceStop(device, proc_id);
                    ca::AudioDeviceDestroyIOProcID(device, proc_id);
                }
            }
            drop(done);
        };
        if thread::Builder::new().name("stop device".into()).spawn(end).is_ok() {
            // An error is the end of the thread or of our patience.
            let _ = ended.recv_timeout(STOP_PATIENCE);
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop();
    }
}
