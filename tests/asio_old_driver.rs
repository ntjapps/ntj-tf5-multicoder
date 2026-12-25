//! A driver that is registered without a threading model, as some old ones are. Alone in its file, because it matters
//! which thread of the process used COM first. See `tests/asio_driver.rs` for the registration.
#![cfg(windows)]

mod asio_support;

use std::ptr::{null, null_mut};
use std::sync::mpsc::channel;
use std::thread;
use std::time::{Duration, Instant};

use asio_support::fake;
use multicoder::capture::capture_ring;
use multicoder::source::open;
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};

#[test]
fn it_is_loaded_beside_the_thread_of_a_window() {
    let Some(_one) = fake(&[]) else { return };
    let (ready, is_ready) = channel();
    let (_running, stopped) = channel::<()>();
    // The first apartment of the process, as the window's thread is: COM puts such a driver there.
    let window = thread::spawn(move || {
        // SAFETY: no reserved argument; `MSG` is plain data that PeekMessageW fills.
        unsafe {
            assert!(CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) >= 0);
            ready.send(()).unwrap();
            let mut message: MSG = std::mem::zeroed();
            while stopped.recv_timeout(Duration::from_millis(5)) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    DispatchMessageW(&message);
                }
            }
        }
    });
    is_ready.recv().unwrap();

    let mut source = open("Multicoder Test Driver (old)", 48_000).expect("the driver opens");
    let (writer, mut reader) = capture_ring(source.info().inputs.len(), 480_000, 512);
    source.start(writer).expect("the driver starts");
    let limit = Instant::now() + Duration::from_secs(20);
    let mut samples = Vec::new();
    while reader.pop_into(&mut samples).is_none() {
        assert!(Instant::now() < limit, "no audio");
        source.tick();
        thread::sleep(Duration::from_millis(5));
    }
    drop(source);
    drop(_running);
    window.join().unwrap();
}
