//! Message and tone on macOS.

use std::process::Command;
use std::time::Duration;

use super::unix::{run, tone_file};
use crate::alert::judge::Message;
use crate::alert::tone::allowed_on;

const PATIENCE: Duration = Duration::from_secs(10);

/// Through the script program of the system: macOS shows messages of an app itself only when it is signed and was allowed
/// to. It makes no sound.
pub fn show(message: &Message) -> Result<(), String> {
    let mut command = Command::new("/usr/bin/osascript");
    for line in ["on run argv", "display notification (item 1 of argv) with title (item 2 of argv)", "end run"] {
        command.args(["-e", line]);
    }
    command.args([message.text, message.title()]);
    run(&mut command, PATIENCE, &|| true).ok_or("osascript is missing")?.map(drop)
}

/// The message goes away by itself, or stays in the list of the system.
pub fn clear() {}

pub fn play(recorded: &str, go_on: &dyn Fn() -> bool) -> Result<(), String> {
    allowed_on(&crate::coreaudio::default_output().unwrap_or_default(), recorded)?;
    let mut command = Command::new("/usr/bin/afplay");
    command.arg(tone_file()?);
    run(&mut command, PATIENCE, go_on).ok_or("afplay is missing")?.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alert::judge::Level;

    /// A computer for tests may have no sound output and no desktop, so the results are only shown.
    #[test]
    fn the_calls_come_back() {
        println!("output: {:?}", crate::coreaudio::default_output());
        println!("message: {:?}", show(&Message { level: Level::Notice, text: "This is a test." }));
    }
}
