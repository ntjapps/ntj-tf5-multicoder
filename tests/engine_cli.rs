//! The command line program, as far as it runs without a mixer.

use std::process::{Command, Output};

fn run(arguments: &[&str]) -> (Output, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_ntj-tf5-multicoder-cli")).args(arguments).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    (output, text)
}

#[test]
fn version_names_the_commit_and_lame() {
    let (output, text) = run(&["--version"]);
    assert!(output.status.success());
    assert!(text.contains("This program uses LAME (https://lame.sourceforge.io), covered by the LGPL."), "{text}");
    assert!(text.contains(" ("), "{text}");
}

#[test]
fn probe_reports_the_channels_the_callbacks_and_the_levels() {
    let (output, text) = run(&["probe", "--driver", "Test signal (no mixer)", "--seconds", "1"]);
    assert!(output.status.success(), "{text}");
    for part in ["sample rate: 48000 Hz", "buffer: 1024 frames", "inputs: 34", "gaps: 0", "Test 34", "dBFS"] {
        assert!(text.contains(part), "{part:?} is missing in {text}");
    }
    assert!(!text.contains("callbacks: 0") && !text.contains("silent"), "{text}");
}

#[test]
fn record_fails_with_the_reason_when_the_driver_cannot_be_opened() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().join("takes");
    let (output, text) = run(&["record", "--driver", "No such driver", "--out", folder.to_str().unwrap()]);
    assert!(!output.status.success());
    assert!(text.contains("error: No such driver"), "{text}");
    assert!(!folder.exists());
}
