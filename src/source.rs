//! What an audio driver looks like to the engine.

use crate::capture::CaptureWriter;

/// Name of the built-in test signal, listed after the real drivers.
pub const TEST_SIGNAL: &str = "Test signal (no mixer)";

/// The most channels the program handles.
pub const MAX_CHANNELS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamInfo {
    pub driver: String,
    pub sample_rate: u32,
    pub buffer_frames: u32,
    /// Name of every input as the driver gives it; its length is the channel count of the stream.
    pub inputs: Vec<String>,
}

/// What a running driver reported since the last `tick`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceEvents {
    /// The driver wants to be closed and opened again (reset request, buffer size change, rate change, lost clock).
    pub reopen: bool,
    pub overload: bool,
    pub resync: bool,
    /// The driver asked for a restart right after the start although nothing had changed; it was left running.
    pub reset_ignored: bool,
    /// The driver's count of samples leapt, or fell behind the clock, in a way that does not say how much audio is
    /// missing, if any.
    pub count_leapt: bool,
}

/// An open device. Created, used and dropped on one thread (the engine's control thread, an STA on Windows).
pub trait Source {
    fn info(&self) -> &StreamInfo;
    /// Starts the callbacks, which push blocks of `info().inputs.len()` channels into `writer`.
    fn start(&mut self, writer: CaptureWriter) -> anyhow::Result<()>;
    /// Called every 20 ms or so: pumps window messages and returns what the driver reported.
    fn tick(&mut self) -> SourceEvents;
    fn open_control_panel(&mut self) -> anyhow::Result<()>;
    /// Stops the callbacks. After it returns the writer is dropped and no callback runs any more.
    fn stop(&mut self);
}

/// Names of the installed drivers without loading any of them, best choice first, the test signal last.
pub fn list_drivers() -> Vec<String> {
    #[allow(unused_mut)]
    let mut names: Vec<String> = Vec::new();
    #[cfg(windows)]
    names.extend(crate::asio::driver_names());
    #[cfg(target_os = "macos")]
    names.extend(crate::coreaudio::driver_names());
    #[cfg(target_os = "linux")]
    names.extend(crate::alsa_input::driver_names());
    names.sort_by_key(|n| (preference(n), n.to_lowercase()));
    names.push(TEST_SIGNAL.to_owned());
    names
}

/// The mixer first, what is built into a computer (or a camera) last.
pub(crate) fn preference(name: &str) -> u8 {
    let name = name.to_lowercase();
    // On Windows the driver has the name of its maker, elsewhere the device has its own, like "Yamaha TF".
    let mixer = name.contains("yamaha") && name.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with("tf"));
    if name.starts_with("yamaha steinberg usb") || mixer {
        0
    } else if name.starts_with("dante virtual soundcard") {
        1
    } else if BUILT_IN.iter().any(|word| name.contains(word)) {
        3
    } else {
        2
    }
}

/// Words in the names of inputs that belong to a computer, a phone or a camera.
const BUILT_IN: [&str; 12] = [
    "microphone",
    "mikrofon",
    "built-in",
    "macbook",
    "imac",
    "iphone",
    "webcam",
    "camera",
    "hda ",
    "hd-audio",
    "sof-",
    "acp",
];

/// A device made for this program's job, which may be opened without being asked for.
pub fn is_preferred(name: &str) -> bool {
    preference(name) <= 1
}

/// Loads the driver and asks for `sample_rate`. Must be called on the thread that will use the source.
pub fn open(name: &str, sample_rate: u32) -> anyhow::Result<Box<dyn Source>> {
    if name == TEST_SIGNAL {
        return Ok(Box::new(crate::sim::SimSource::new(sample_rate)));
    }
    #[cfg(windows)]
    return crate::asio::open(name, sample_rate);
    #[cfg(target_os = "macos")]
    return crate::coreaudio::open(name, sample_rate);
    #[cfg(target_os = "linux")]
    return crate::alsa_input::open(name, sample_rate);
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    anyhow::bail!("{name}: this system is not supported")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mixer_is_first_and_the_microphone_of_the_computer_last() {
        let sorted = [
            "Yamaha Steinberg USB ASIO",
            "Yamaha Corporation TF5",
            "Yamaha TF (usb-0000:00:14.0-2)",
            "Dante Virtual Soundcard (x64)",
            "Focusrite Scarlett 2i2 USB",
            "Loopback",
            "Yamaha MG-XU",
            "HD Webcam C525",
            "HDA Intel PCH: ALC257 Analog",
            "sof-hda-dsp: DMIC",
            "MacBook Pro Microphone",
        ];
        assert_eq!(sorted.map(preference), [0, 0, 0, 1, 2, 2, 2, 3, 3, 3, 3]);
        assert_eq!(sorted.map(is_preferred).iter().filter(|preferred| **preferred).count(), 4);
    }
}
