//! The alarm tone, on the default output of the system, but never on the device that is recorded: another program that
//! opens it can change its rate or its buffer, and the tone would come out of the loudspeakers of the room.

use std::f32::consts::TAU;

const RATE: u32 = 48_000;
/// Three times high and low.
const BEEPS: [f32; 6] = [880.0, 660.0, 880.0, 660.0, 880.0, 660.0];
const BEEP_FRAMES: u32 = RATE / 5;

/// A WAV file of about a second, 16 bit, mono.
pub fn wav() -> Vec<u8> {
    let bytes = BEEPS.len() as u32 * BEEP_FRAMES * 2;
    let mut wav = Vec::with_capacity(44 + bytes as usize);
    wav.extend(b"RIFF");
    wav.extend((36 + bytes).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16_u32.to_le_bytes());
    // PCM, one channel.
    wav.extend([1, 0, 1, 0]);
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 2).to_le_bytes());
    wav.extend([2, 0, 16, 0]);
    wav.extend(b"data");
    wav.extend(bytes.to_le_bytes());
    for beep in BEEPS {
        for frame in 0..BEEP_FRAMES {
            // Without the slopes it clicks.
            let slope = (frame.min(BEEP_FRAMES - frame) as f32 / 480.0).min(1.0);
            let value = (frame as f32 * beep / RATE as f32 * TAU).sin() * slope * 0.4;
            wav.extend(((value * f32::from(i16::MAX)) as i16).to_le_bytes());
        }
    }
    wav
}

/// Whether the tone may be played on `output`, the name of the default output in whatever form the system has it (on
/// Linux it may be a list). In doubt it may not: a tone that is missing does less harm than a recording that breaks.
pub fn allowed_on(output: &str, recorded: &str) -> Result<(), String> {
    /// In the names of many devices, so they do not tell which one it is.
    const COMMON: [&str; 16] = [
        "analog",
        "asio",
        "audio",
        "built",
        "card",
        "device",
        "digital",
        "driver",
        "generic",
        "input",
        "macbook",
        "microphone",
        "output",
        "signal",
        "sound",
        "stereo",
    ];
    /// The mixer has other names for its inputs than for its outputs on some systems.
    const MIXERS: [&str; 3] = ["yamaha", "steinberg", "dante"];
    let output = output.to_lowercase();
    let recorded = recorded.to_lowercase();
    let telling = recorded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.len() > 3 && word.chars().any(char::is_alphabetic) && !COMMON.contains(word));
    // Windows cuts names off, in the middle of a word.
    let last = output.rsplit(|c: char| !c.is_alphanumeric()).next().filter(|last| last.len() > 2);
    let named = |word: &str| output.contains(word) || last.is_some_and(|last| word.starts_with(last));
    // A device whose name has only common words, such as "USB Audio Device".
    let mut words = recorded.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).peekable();
    let same = words.peek().is_some() && words.all(|word| output.contains(word));
    if output.trim().is_empty() {
        Err("no sound output was found".to_owned())
    } else if same || telling.chain(MIXERS).any(named) {
        Err("the sound of this computer goes to the mixer, which would disturb the recording".to_owned())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tone_is_a_wav_file_of_about_a_second() {
        let wav = wav();
        assert_eq!(wav.len(), 44 + 6 * 9600 * 2);
        assert_eq!(wav[4..8], (wav.len() as u32 - 8).to_le_bytes());
        assert_eq!(wav[40..44], (wav.len() as u32 - 44).to_le_bytes());
        let peak = wav[44..].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b).unsigned_abs()).max();
        assert!(peak.is_some_and(|peak| (12_000..14_000).contains(&peak)), "{peak:?}");
    }

    #[test]
    fn the_tone_never_goes_to_the_recorded_device() {
        for (output, recorded) in [
            // The name of a Windows output is cut off after 31 letters.
            ("Lautsprecher (Yamaha Steinberg ", "Yamaha Steinberg USB ASIO"),
            ("Digital Output (USB) 1-2 (Yamah", "Yamaha Steinberg USB ASIO"),
            ("Yamaha TF", "Yamaha TF"),
            ("alsa_output.usb-Yamaha_Corporation_Yamaha_TF-00.pro-output-0", "Yamaha TF (usb-0000:00:14.0-2)"),
            ("Yamaha TF", ""),
            ("DVS Receive  1-2 (Dante Virtual", "Yamaha Steinberg USB ASIO"),
            ("MacBook Pro Speakers, Yamaha TF", "Yamaha TF"),
            ("Speakers (Focusrite USB Audio)", "Focusrite USB ASIO"),
            ("Speakers (USB Audio Device)", "USB Audio Device"),
            ("  ", "Yamaha TF"),
        ] {
            assert!(allowed_on(output, recorded).is_err(), "{output}, {recorded}");
        }
        for (output, recorded) in [
            ("Speakers (Realtek(R) Audio)", "Yamaha Steinberg USB ASIO"),
            ("MacBook Pro Speakers", "Yamaha TF"),
            ("Speakers (Realtek(R) Audio)", "USB Audio Device"),
            ("Speakers (Realtek(R) Audio)", ""),
            ("MacBook Air Speakers", "MacBook Air Microphone"),
            ("alsa_output.pci-0000_00_1f.3.analog-stereo", "Yamaha TF (usb-0000:00:14.0-2)"),
            ("Speakers (Realtek(R) Audio)", crate::source::TEST_SIGNAL),
        ] {
            assert_eq!(allowed_on(output, recorded), Ok(()), "{output}, {recorded}");
        }
    }
}
