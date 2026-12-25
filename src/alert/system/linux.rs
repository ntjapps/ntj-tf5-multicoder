//! Message and tone on Linux.

use std::process::Command;
use std::time::Duration;

use super::unix::{run, tone_file};
use crate::alert::judge::{Level, Message};
use crate::alert::tone::allowed_on;

const PATIENCE: Duration = Duration::from_secs(10);

pub fn show(message: &Message) -> Result<(), String> {
    let urgency = if message.level == Level::Alarm { "critical" } else { "normal" };
    let mut command = Command::new("notify-send");
    command.args(["--app-name=TF5 Multicoder", "--icon=ntj-tf5-multicoder", "--urgency", urgency]);
    command.args([message.title(), message.text]);
    run(&mut command, PATIENCE, &|| true).ok_or("notify-send is not installed")?.map(drop)
}

/// The message goes away by itself, or stays in the list of the desktop.
pub fn clear() {}

pub fn play(recorded: &str, go_on: &dyn Fn() -> bool) -> Result<(), String> {
    let (output, player) = output()?;
    allowed_on(&output, recorded)?;
    let mut command = Command::new(player[0]);
    command.args(&player[1..]).arg(tone_file()?);
    run(&mut command, PATIENCE, go_on).ok_or_else(|| format!("{} is not installed", player[0]))?.map(drop)
}

/// The default output, and the program that plays on it.
fn output() -> Result<(String, &'static [&'static str]), String> {
    let mut pulse = Command::new("pactl");
    pulse.arg("info").env("LC_ALL", "C");
    if let Some(Ok(info)) = run(&mut pulse, PATIENCE, &|| true) {
        return Ok((default_sink(&info).unwrap_or_default().to_owned(), &["paplay"]));
    }
    let mut pipewire = Command::new("wpctl");
    pipewire.args(["inspect", "@DEFAULT_AUDIO_SINK@"]);
    if let Some(Ok(sink)) = run(&mut pipewire, PATIENCE, &|| true) {
        return Ok((sink, &["pw-play"]));
    }
    // Without a sound server ALSA takes a sound card of its choice, so no card may be the mixer.
    let cards = std::fs::read_to_string("/proc/asound/cards").unwrap_or_default();
    Ok((cards, &["aplay", "-q"]))
}

fn default_sink(info: &str) -> Option<&str> {
    info.lines().find_map(|line| line.trim().strip_prefix("Default Sink:")).map(str::trim)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_output_is_read_from_the_sound_server() {
        let info = "Server Name: PulseAudio (on PipeWire 1.0.5)\nDefault Sink: alsa_output.usb-Yamaha_TF-00.pro\n\
                    Default Source: alsa_input.pci-0000_00_1f.3\n";
        assert_eq!(default_sink(info), Some("alsa_output.usb-Yamaha_TF-00.pro"));
        assert_eq!(default_sink("Connection refused"), None);
    }
}
