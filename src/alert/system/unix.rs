//! What macOS and Linux have in common: their own small programs show the message and play the tone.

use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Runs a program and returns what it wrote. It is ended after `limit`, or as soon as `go_on` says no. `None` when it is
/// not installed.
pub fn run(command: &mut Command, limit: Duration, go_on: &dyn Fn() -> bool) -> Option<Result<String, String>> {
    let name = command.get_program().to_string_lossy().into_owned();
    let mut child = match command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == ErrorKind::NotFound => return None,
        Err(error) => return Some(Err(format!("{name} could not be started: {error}"))),
    };
    let since = Instant::now();
    let ended = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if since.elapsed() < limit && go_on() => std::thread::sleep(Duration::from_millis(50)),
            _ => break None,
        }
    };
    let Some(status) = ended else {
        let _ = child.kill();
        let _ = child.wait();
        return Some(if go_on() { Err(format!("{name} does not answer")) } else { Ok(String::new()) });
    };
    if !status.success() {
        return Some(Err(format!("{name} failed")));
    }
    // The few lines that are read here fit into the pipe, so the program did not have to wait for this.
    let mut text = Vec::new();
    if let Some(out) = child.stdout.take() {
        let _ = out.take(1 << 16).read_to_end(&mut text);
    }
    Some(Ok(String::from_utf8_lossy(&text).into_owned()))
}

/// The tone as a file, which the programs need. It is beside the settings: anybody may write to the folder for temporary
/// files.
pub fn tone_file() -> Result<PathBuf, String> {
    let settings = crate::settings::Settings::path().ok_or("no place for the file of the tone")?;
    let path = settings.with_file_name("alarm.wav");
    write_tone(&path).map_err(|error| format!("the file of the tone could not be written: {error}"))?;
    Ok(path)
}

fn write_tone(path: &Path) -> std::io::Result<()> {
    let wav = crate::alert::tone::wav();
    if std::fs::read(path).is_ok_and(|there| there == wav) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, wav)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(text: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", text]);
        command
    }

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn a_program_that_is_missing_fails_or_hangs_is_no_problem() {
        assert_eq!(run(&mut shell("echo yes"), LONG, &|| true), Some(Ok("yes\n".to_owned())));
        assert_eq!(run(&mut Command::new("/not/there"), LONG, &|| true), None);
        assert_eq!(run(&mut shell("exit 3"), LONG, &|| true), Some(Err("sh failed".to_owned())));
        let since = Instant::now();
        let hangs = run(&mut shell("exec sleep 60"), Duration::from_millis(200), &|| true);
        assert_eq!(hangs, Some(Err("sh does not answer".to_owned())));
        let silenced = run(&mut shell("exec sleep 60"), LONG, &|| since.elapsed() < Duration::from_millis(400));
        assert_eq!(silenced, Some(Ok(String::new())));
        assert!(since.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn the_file_of_the_tone_is_made_and_repaired() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new").join("alarm.wav");
        write_tone(&path).unwrap();
        std::fs::write(&path, "half").unwrap();
        write_tone(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), crate::alert::tone::wav());
    }
}
