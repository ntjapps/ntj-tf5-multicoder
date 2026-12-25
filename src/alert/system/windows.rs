//! Message and tone on Windows.

use std::cell::Cell;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Media::Audio::{
    HWAVEOUT, PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT, WAVE_MAPPER, WAVEOUTCAPSW, waveOutGetDevCapsW,
    waveOutGetNumDevs, waveOutMessage,
};
use windows_sys::Win32::Media::Multimedia::DRVM_MAPPER_PREFERRED_GET;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIIF_NOSOUND, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, HWND_MESSAGE, IDI_WARNING, LoadIconW};
use windows_sys::w;

use crate::alert::judge::{Level, Message};
use crate::alert::tone::{allowed_on, wav};

thread_local! {
    /// An invisible window that owns the icon beside the clock; Windows shows messages only for such an icon. It is not
    /// the window of the program, which may have failed.
    static OWNER: Cell<HWND> = const { Cell::new(null_mut()) };
}

/// Call it and `clear` on the same thread.
pub fn show(message: &Message) -> Result<(), String> {
    if OWNER.get().is_null() {
        // SAFETY: a class of the system, a window that only gets messages meant for it, and no pointers to keep.
        let window = unsafe {
            CreateWindowExW(0, w!("STATIC"), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), null_mut(), null())
        };
        OWNER.set(window);
    }
    let mut icon = icon();
    icon.uFlags = NIF_ICON | NIF_TIP | NIF_INFO;
    // SAFETY: an icon of the system, which is never freed.
    icon.hIcon = unsafe { LoadIconW(null_mut(), IDI_WARNING) };
    // The sound of a message could come out of the loudspeakers.
    icon.dwInfoFlags = NIIF_NOSOUND
        | match message.level {
            Level::Alarm => NIIF_ERROR,
            Level::Notice => NIIF_WARNING,
            Level::Well => NIIF_INFO,
        };
    copy("TF5 Multicoder", &mut icon.szTip);
    copy(message.title(), &mut icon.szInfoTitle);
    copy(message.text, &mut icon.szInfo);
    // SAFETY: the structure is filled and lives during the calls. The first fails when there is no such icon yet.
    let shown = unsafe { Shell_NotifyIconW(NIM_MODIFY, &icon) != 0 || Shell_NotifyIconW(NIM_ADD, &icon) != 0 };
    if shown { Ok(()) } else { Err("Windows could not show the message".to_owned()) }
}

/// Takes the icon away.
pub fn clear() {
    // SAFETY: the structure lives during the call, which fails when there is no icon.
    unsafe { Shell_NotifyIconW(NIM_DELETE, &icon()) };
}

fn icon() -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: OWNER.get(),
        uID: 1,
        ..NOTIFYICONDATAW::default()
    }
}

/// Cuts the text off where there is no room, and ends it with zero.
fn copy(text: &str, to: &mut [u16]) {
    let room = to.len() - 1;
    for (to, from) in to[..room].iter_mut().zip(text.encode_utf16()) {
        *to = from;
    }
}

pub fn play(recorded: &str, go_on: &dyn Fn() -> bool) -> Result<(), String> {
    static WAV: OnceLock<Vec<u8>> = OnceLock::new();
    const LENGTH: Duration = Duration::from_millis(1300);

    allowed_on(&default_output().unwrap_or_default(), recorded)?;
    let flags = SND_MEMORY | SND_ASYNC | SND_NODEFAULT;
    // SAFETY: a whole WAV file that is never freed, since Windows reads it while it plays.
    if unsafe { PlaySoundW(WAV.get_or_init(wav).as_ptr().cast(), null_mut(), flags) } == 0 {
        return Err("Windows could not play the tone".to_owned());
    }
    let since = Instant::now();
    while since.elapsed() < LENGTH && go_on() {
        std::thread::sleep(Duration::from_millis(50));
    }
    // SAFETY: ends what plays; there are no pointers.
    unsafe { PlaySoundW(null(), null_mut(), 0) };
    Ok(())
}

/// The output that `PlaySoundW` uses. Nothing is opened for this. The name is cut off after 31 letters.
fn default_output() -> Option<String> {
    // SAFETY: a call without arguments. It also makes the list of devices, which Wine does not do in the next call.
    if unsafe { waveOutGetNumDevs() } == 0 {
        return None;
    }
    let (mut device, mut flags) = (u32::MAX, 0_u32);
    let (to_device, to_flags) = ((&raw mut device) as usize, (&raw mut flags) as usize);
    // SAFETY: this message takes the mapper in place of an open device, and fills two numbers that live during the call.
    let result =
        unsafe { waveOutMessage(WAVE_MAPPER as usize as HWAVEOUT, DRVM_MAPPER_PREFERRED_GET, to_device, to_flags) };
    if result != 0 || device == u32::MAX {
        return None;
    }
    let mut about = WAVEOUTCAPSW::default();
    // SAFETY: the structure is writable and has the size that is said.
    if unsafe { waveOutGetDevCapsW(device as usize, &mut about, size_of::<WAVEOUTCAPSW>() as u32) } != 0 {
        return None;
    }
    // The structure is packed, so it is copied first.
    let name = about.szPname;
    let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
    Some(String::from_utf16_lossy(&name[..end]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A computer for tests may have no sound output and no desktop, so the results are only shown.
    #[test]
    fn the_calls_come_back() {
        println!("output: {:?}", default_output());
        println!("message: {:?}", show(&Message { level: Level::Notice, text: "This is a test." }));
        clear();
        println!("tone: {:?}", play("", &|| false));
    }

    #[test]
    fn a_text_that_is_too_long_is_cut_off() {
        let mut room = [0; 4];
        copy("ab", &mut room);
        assert_eq!(room, [97, 98, 0, 0]);
        copy("abcdef", &mut room);
        assert_eq!(room, [97, 98, 99, 0]);
    }
}
