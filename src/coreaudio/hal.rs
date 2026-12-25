//! Properties of Core Audio's objects, in Rust types.

use std::ffi::c_void;
use std::mem::{MaybeUninit, offset_of};
use std::ptr::{NonNull, null};
use std::sync::Once;

use anyhow::{Context, ensure};
use objc2_core_audio as ca;
use objc2_core_audio::{AudioObjectID, AudioObjectPropertyAddress};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioValueRange};
use objc2_core_foundation::{CFRetained, CFString};

/// Plain data that Core Audio fills in.
///
/// # Safety
/// Every pattern of bits is a value of the type.
pub(super) unsafe trait Plain: Copy {}
// SAFETY: numbers.
unsafe impl Plain for u32 {}
// SAFETY: numbers.
unsafe impl Plain for f64 {}
// SAFETY: a structure of numbers.
unsafe impl Plain for AudioValueRange {}
// SAFETY: a structure of numbers.
unsafe impl Plain for AudioStreamBasicDescription {}

pub(super) const SYSTEM: AudioObjectID = ca::kAudioObjectSystemObject as AudioObjectID;

pub(super) fn global(selector: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: ca::kAudioObjectPropertyScopeGlobal,
        mElement: ca::kAudioObjectPropertyElementMain,
    }
}

/// A property of the inputs; `element` 0 is the device itself, then the channels follow.
pub(super) fn input(selector: u32, element: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress { mSelector: selector, mScope: ca::kAudioObjectPropertyScopeInput, mElement: element }
}

pub(super) fn check(status: i32) -> anyhow::Result<()> {
    if status == 0 {
        return Ok(());
    }
    // Most errors are four letters.
    let letters = status.to_be_bytes();
    let code = if letters.iter().all(u8::is_ascii_graphic) {
        letters.iter().map(|&b| char::from(b)).collect()
    } else {
        status.to_string()
    };
    anyhow::bail!("Core Audio error {code}")
}

/// Reads up to `size` bytes to `out` and returns how many there were.
///
/// # Safety
/// `out` must be writable for `size` bytes.
unsafe fn read(
    object: AudioObjectID,
    mut address: AudioObjectPropertyAddress,
    out: *mut c_void,
    mut size: u32,
) -> anyhow::Result<usize> {
    let out = NonNull::new(out).context("no place for the answer")?;
    let asked = size;
    // SAFETY: `out` holds `size` bytes, by the caller's promise; the other pointers are to locals.
    check(unsafe {
        ca::AudioObjectGetPropertyData(object, NonNull::from(&mut address), 0, null(), NonNull::from(&mut size), out)
    })?;
    Ok(size.min(asked) as usize)
}

pub(super) fn get<T: Plain>(object: AudioObjectID, address: AudioObjectPropertyAddress) -> anyhow::Result<T> {
    let mut value = MaybeUninit::<T>::zeroed();
    // SAFETY: the place is as large as is said.
    let size = unsafe { read(object, address, value.as_mut_ptr().cast(), size_of::<T>() as u32) }?;
    ensure!(size == size_of::<T>(), "Core Audio gave {size} bytes instead of {}", size_of::<T>());
    // SAFETY: filled, and `Plain` allows every pattern of bits.
    Ok(unsafe { value.assume_init() })
}

pub(super) fn set<T: Plain>(
    object: AudioObjectID,
    mut address: AudioObjectPropertyAddress,
    mut value: T,
) -> anyhow::Result<()> {
    let data = NonNull::from(&mut value).cast();
    // SAFETY: the pointers are to locals, and `data` holds the size that is said.
    check(unsafe {
        ca::AudioObjectSetPropertyData(object, NonNull::from(&mut address), 0, null(), size_of::<T>() as u32, data)
    })
}

/// A property of any length, as words of 8 bytes and the number of bytes that were filled.
fn words(object: AudioObjectID, mut address: AudioObjectPropertyAddress) -> anyhow::Result<(Vec<u64>, usize)> {
    let mut size = 0;
    // SAFETY: the pointers are to locals.
    check(unsafe {
        ca::AudioObjectGetPropertyDataSize(object, NonNull::from(&mut address), 0, null(), NonNull::from(&mut size))
    })?;
    let mut words = vec![0_u64; (size as usize).div_ceil(8).max(1)];
    // SAFETY: at least `size` bytes were allocated.
    let filled = unsafe { read(object, address, words.as_mut_ptr().cast(), size) }?;
    Ok((words, filled))
}

/// A list of objects.
pub(super) fn objects(
    object: AudioObjectID,
    address: AudioObjectPropertyAddress,
) -> anyhow::Result<Vec<AudioObjectID>> {
    let (words, filled) = words(object, address)?;
    let ids = words.iter().flat_map(|word| {
        let bytes = word.to_ne_bytes();
        bytes.as_chunks::<4>().0.iter().map(|id| AudioObjectID::from_ne_bytes(*id)).collect::<Vec<_>>()
    });
    Ok(ids.take(filled / size_of::<AudioObjectID>()).collect())
}

/// `None` also when the text is empty.
pub(super) fn text(object: AudioObjectID, address: AudioObjectPropertyAddress) -> Option<String> {
    let mut string: *mut CFString = std::ptr::null_mut();
    // SAFETY: these properties are one pointer to a CFString.
    let size = unsafe { read(object, address, (&raw mut string).cast(), size_of::<*mut CFString>() as u32) }.ok()?;
    if size != size_of::<*mut CFString>() {
        return None;
    }
    // SAFETY: a string from a property belongs to the caller, who releases it.
    let string = unsafe { CFRetained::from_raw(NonNull::new(string)?) };
    let text = string.to_string().trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// The number of channels in each input stream of a device.
pub(super) fn input_streams(device: AudioObjectID) -> anyhow::Result<Vec<usize>> {
    let (words, filled) = words(device, input(ca::kAudioDevicePropertyStreamConfiguration, 0))?;
    if filled < offset_of!(AudioBufferList, mBuffers) {
        return Ok(Vec::new());
    }
    let list: *const AudioBufferList = words.as_ptr().cast();
    // SAFETY: the words are aligned like the list and hold its count.
    let count = unsafe { (&raw const (*list).mNumberBuffers).read() } as usize;
    let room = (filled - offset_of!(AudioBufferList, mBuffers)) / size_of::<AudioBuffer>();
    ensure!(count <= room, "Core Audio gave an incomplete list of streams");
    // SAFETY: all `count` buffers are within what was filled.
    Ok(unsafe { buffers(list) }.iter().map(|b| b.mNumberChannels as usize).collect())
}

/// The buffers of a list, which is declared with one but holds as many as it says.
///
/// # Safety
/// `list` must be null or point to a list with all of its buffers, unchanged and alive for `'a`.
pub(super) unsafe fn buffers<'a>(list: *const AudioBufferList) -> &'a [AudioBuffer] {
    if list.is_null() {
        return &[];
    }
    // SAFETY: by the caller's promise.
    unsafe { std::slice::from_raw_parts((&raw const (*list).mBuffers).cast(), (*list).mNumberBuffers as usize) }
}

/// Has notifications sent from a thread of Core Audio. The default may be the run loop of the main thread, which the
/// command-line program does not have.
pub(super) fn use_own_thread() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let mut address = global(ca::kAudioHardwarePropertyRunLoop);
        let mut run_loop: *mut c_void = std::ptr::null_mut();
        // The answer does not matter: the deliveries are also watched, and the rate is read at the start.
        // SAFETY: this property is one pointer to a run loop, and null asks for a thread of Core Audio.
        let _ = unsafe {
            ca::AudioObjectSetPropertyData(
                SYSTEM,
                NonNull::from(&mut address),
                0,
                null(),
                size_of::<*mut c_void>() as u32,
                NonNull::from(&mut run_loop).cast(),
            )
        };
    });
}
