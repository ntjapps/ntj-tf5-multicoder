//! The Core Audio source on a real Mac. What needs an audio input or the permission to use it is skipped where they are
//! missing, and says so: run with `--nocapture` to see it.
//!
//! `the_loop_brings_back_every_sample` needs a virtual device that plays into its own input: BlackHole
//! (`brew install blackhole-64ch`, any of its sizes). With `MULTICODER_LOOPBACK=1` it fails instead of skipping.
#![cfg(target_os = "macos")]

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use multicoder::capture::{CaptureReader, capture_ring};
use multicoder::coreaudio::{Permission, permission};
use multicoder::engine::{Command, DeviceState, Engine};
use multicoder::source::{self, Source, TEST_SIGNAL};
use objc2_core_audio as ca;
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioTimeStamp};

/// One test at a time uses the devices.
fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn inputs() -> Vec<String> {
    let mut names = source::list_drivers();
    assert_eq!(names.pop().as_deref(), Some(TEST_SIGNAL));
    names
}

/// Opening would make macOS ask, and nobody may be there to answer.
fn allowed(test: &str) -> bool {
    let permission = permission();
    println!("{test}: permission for audio inputs: {permission:?}");
    if permission == Permission::Undecided {
        println!("SKIPPED {test}: nobody has decided about the permission");
    }
    permission != Permission::Undecided
}

/// Runs an open device and returns every block that arrived: its samples, and the frames lost before it.
fn run(device: &mut dyn Source, length: Duration) -> Vec<(u64, Vec<i32>)> {
    let info = device.info().clone();
    let (writer, mut reader) = capture_ring(info.inputs.len(), info.sample_rate as usize * 10, 32);
    if let Err(error) = device.start(writer) {
        println!("{} did not start: {error:#}", info.driver);
        return Vec::new();
    }
    let started = Instant::now();
    let mut blocks = Vec::new();
    while started.elapsed() < length {
        let events = device.tick();
        if events != Default::default() {
            println!("{}: {events:?}", info.driver);
        }
        drain(&mut reader, &mut blocks);
        thread::sleep(Duration::from_millis(20));
    }
    let stopping = Instant::now();
    device.stop();
    assert!(stopping.elapsed() < Duration::from_secs(10), "the stop took {:?}", stopping.elapsed());
    drain(&mut reader, &mut blocks);
    assert!(reader.is_finished(), "the writer lives on after the stop");
    let stats = reader.stats();
    println!(
        "{}: {} inputs, {} Hz, buffer {}, {} blocks, {} frames, {} lost",
        info.driver,
        info.inputs.len(),
        info.sample_rate,
        info.buffer_frames,
        blocks.len(),
        stats.frames.load(Ordering::Relaxed),
        stats.driver_gap_frames.load(Ordering::Relaxed),
    );
    blocks
}

fn drain(reader: &mut CaptureReader, blocks: &mut Vec<(u64, Vec<i32>)>) {
    let mut block = Vec::new();
    while let Some(header) = reader.pop_into(&mut block) {
        blocks.push((header.gap_before, std::mem::take(&mut block)));
    }
}

#[test]
fn the_list_has_every_input_once_and_stays_the_same() {
    let _turn = turn();
    let names = inputs();
    println!("inputs: {names:?}");
    for (n, name) in names.iter().enumerate() {
        assert!(!name.trim().is_empty());
        assert!(!names[..n].contains(name), "{name} is there twice");
    }
    assert_eq!(names, inputs());
}

#[test]
fn a_name_that_is_not_there_is_refused_in_words() {
    let _turn = turn();
    let error = source::open("No such mixer", 48_000).err().expect("there is no such device");
    assert!(error.to_string().contains("not there"), "{error:#}");

    let engine = Engine::spawn();
    engine.send(Command::Open { driver: "No such mixer".into() });
    let limit = Instant::now() + Duration::from_secs(20);
    loop {
        match engine.status().device {
            DeviceState::Lost { reason, .. } => break println!("the window says: {reason}"),
            DeviceState::Running(info) => panic!("{info:?} runs"),
            _ => assert!(Instant::now() < limit, "the engine says nothing"),
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn every_input_opens_or_says_why_not() {
    let _turn = turn();
    if !allowed("every_input_opens_or_says_why_not") {
        return;
    }
    let names = inputs();
    if names.is_empty() {
        println!("SKIPPED every_input_opens_or_says_why_not: this Mac has no audio input");
    }
    for name in names {
        let mut device = match source::open(&name, 48_000) {
            Ok(device) => device,
            Err(error) => {
                println!("{name} was refused: {error:#}");
                assert!(!error.to_string().is_empty());
                continue;
            }
        };
        assert_eq!(permission(), Permission::Allowed, "{name} opened without the permission: it would be silent");
        let info = device.info().clone();
        assert_eq!(info.driver, name);
        assert!(matches!(info.sample_rate, 44_100 | 48_000) && info.buffer_frames > 0 && !info.inputs.is_empty());
        // Twice: a device must start again after a stop.
        for _ in 0..2 {
            let blocks = run(&mut *device, Duration::from_millis(1500));
            let frames: usize = blocks.iter().map(|(_, block)| block.len() / info.inputs.len()).sum();
            // Not more than the time allows, with room for the first blocks. Fewer is the fault of a busy machine.
            assert!(frames < info.sample_rate as usize * 3, "{frames} frames in 1.5 s");
        }
    }
}

/// The value played on channel `c` at frame `n` of the device's count: 22 bits, never zero, exact as a float.
fn signal(n: i64, c: usize) -> i32 {
    ((n + 1000 * c as i64).rem_euclid(1 << 22) as i32) + 1
}

/// Plays `signal` on every output.
unsafe extern "C-unwind" fn play(
    _device: u32,
    _now: NonNull<AudioTimeStamp>,
    _input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    time: NonNull<AudioTimeStamp>,
    _client: *mut c_void,
) -> i32 {
    // SAFETY: Core Audio's structures, valid for the length of the callback, with float samples in buffers of the
    // sizes they give.
    unsafe {
        let start = time.as_ref().mSampleTime.round() as i64;
        let first = (&raw const (*output.as_ptr()).mBuffers).cast::<AudioBuffer>();
        let mut channel = 0;
        for b in 0..output.as_ref().mNumberBuffers as usize {
            let buffer = first.add(b).read();
            let channels = buffer.mNumberChannels as usize;
            if !buffer.mData.is_null() && channels > 0 {
                let samples = buffer.mDataByteSize as usize / 4;
                for (i, sample) in
                    std::slice::from_raw_parts_mut(buffer.mData.cast::<f32>(), samples).iter_mut().enumerate()
                {
                    *sample = signal(start + (i / channels) as i64, channel + i % channels) as f32 / 8_388_608.0;
                }
            }
            channel += channels;
        }
    }
    0
}

/// Core Audio's number for the first device whose UID begins like this.
fn device_id(uid_start: &str) -> Option<u32> {
    use objc2_core_foundation::{CFRetained, CFString};
    let address = |selector| ca::AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: ca::kAudioObjectPropertyScopeGlobal,
        mElement: ca::kAudioObjectPropertyElementMain,
    };
    let mut ids = [0_u32; 256];
    let mut size = size_of_val(&ids) as u32;
    let (mut list, mut uid) = (address(ca::kAudioHardwarePropertyDevices), address(ca::kAudioDevicePropertyDeviceUID));
    // SAFETY: places for the answers with their sizes. A UID is one CFString that the caller releases.
    unsafe {
        let status = ca::AudioObjectGetPropertyData(
            ca::kAudioObjectSystemObject as u32,
            NonNull::from(&mut list),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut ids).cast(),
        );
        assert_eq!(status, 0);
        ids[..size as usize / 4].iter().copied().find(|&id| {
            let mut text: *mut CFString = std::ptr::null_mut();
            let mut size = size_of_val(&text) as u32;
            let status = ca::AudioObjectGetPropertyData(
                id,
                NonNull::from(&mut uid),
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
                NonNull::from(&mut text).cast(),
            );
            NonNull::new(text)
                .filter(|_| status == 0)
                .is_some_and(|text| CFRetained::from_raw(text).to_string().starts_with(uid_start))
        })
    }
}

/// Whatever the source calls lost must be exactly what is missing: every sample is checked against its place.
#[test]
fn the_loop_brings_back_every_sample() {
    const TEST: &str = "the_loop_brings_back_every_sample";
    let _turn = turn();
    let must = std::env::var_os("MULTICODER_LOOPBACK").is_some();
    let name = inputs().into_iter().find(|name| name.starts_with("BlackHole"));
    let (Some(name), true) = (name, allowed(TEST)) else {
        assert!(!must, "no BlackHole device, or no permission");
        println!("SKIPPED {TEST}: no BlackHole device, or no permission");
        return;
    };
    let mut device = match source::open(&name, 48_000) {
        Ok(device) => device,
        Err(error) => {
            assert!(!must, "{name}: {error:#}");
            return println!("SKIPPED {TEST}: {name}: {error:#}");
        }
    };
    let id = device_id("BlackHole").expect("the device has a UID that begins like its name");
    let mut player = None;
    // SAFETY: a callback of the right kind that uses no client data.
    unsafe {
        assert_eq!(ca::AudioDeviceCreateIOProcID(id, Some(play), std::ptr::null_mut(), NonNull::from(&mut player)), 0);
        assert_eq!(ca::AudioDeviceStart(id, player), 0);
    }
    thread::sleep(Duration::from_millis(500));
    let channels = device.info().inputs.len();
    let blocks = run(&mut *device, Duration::from_secs(5));
    // SAFETY: created and started above.
    unsafe {
        ca::AudioDeviceStop(id, player);
        ca::AudioDeviceDestroyIOProcID(id, player);
    }

    // The place of a frame is what came before it and what was reported lost. The first sound says where that begins.
    let (mut place, mut start) = (0_i64, None);
    let (mut right, mut wrong, mut silent) = (0_u64, 0_u64, 0_u64);
    for (gap, block) in &blocks {
        place += *gap as i64;
        for frame in block.chunks_exact(channels) {
            if frame.iter().all(|&s| s == 0) {
                // The player was too late here; that is not the source's fault.
                silent += 1;
            } else {
                let start = *start.get_or_insert_with(|| i64::from(frame[0] >> 8) - 1 - place);
                let good = frame.iter().enumerate().all(|(c, &s)| s == signal(start + place, c) << 8);
                *(if good { &mut right } else { &mut wrong }) += 1;
            }
            place += 1;
        }
    }
    println!("{TEST}: {right} frames right, {wrong} wrong, {silent} silent");
    assert!(right > 0, "no sound came back");
    // A player that is late leaves old sound in the loop for a moment. A loss that was not measured would make every
    // later frame wrong.
    assert!(wrong * 20 <= right, "{wrong} frames are not where they belong");
}
