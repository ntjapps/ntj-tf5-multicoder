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

#[test]
fn a_safety_copy_is_the_same_and_the_same_folder_is_refused() {
    let out = tempfile::tempdir().unwrap();
    let [main, copy] = ["takes", "copy"].map(|name| out.path().join(name));
    let record = |copy: &std::path::Path| {
        let folders = [main.to_str().unwrap(), copy.to_str().unwrap()];
        run(&[
            "record",
            "--driver",
            "Test signal (no mixer)",
            "--channels",
            "1-2",
            "--seconds",
            "1",
            "--out",
            folders[0],
            "--copy",
            folders[1],
        ])
    };
    let (output, text) = record(&main);
    assert!(!output.status.success() && text.contains("needs another folder"), "{text}");
    assert!(!main.exists());
    let (output, text) = record(&copy);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("both folders are on the same disk"), "{text}");
    let files = [&main, &copy].map(|folder| {
        let take = folder.read_dir().unwrap().next().unwrap().unwrap().path();
        std::fs::read(take.join("02 CH 02.mp3")).unwrap()
    });
    assert!(files[0] == files[1] && files[0].len() > 10_000, "{}", files[0].len());
}

#[test]
fn a_check_reports_every_point_and_fails_unless_all_is_good() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().to_str().unwrap();
    let test_signal = ["check", "--driver", "Test signal (no mixer)", "--channels", "1-2", "--out", folder];
    let (output, text) = run(&[&test_signal[..], &["--seconds", "2"]].concat());
    assert_eq!(output.status.code(), Some(1), "{text}");
    for part in ["Have every microphone used once", "NOT the mixer", "2 files, all readable", "NOT GOOD", "Check 20"] {
        assert!(text.contains(part), "{part:?} is missing in {text}");
    }
    let made = out.path().read_dir().unwrap().next().unwrap().unwrap().path();
    assert_eq!(made.read_dir().unwrap().count(), 3, "they stay, because not all is good");
}

#[cfg(unix)]
#[test]
fn a_recording_started_with_nohup_outlives_its_terminal() {
    use std::process::Stdio;
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    for (ignored, before) in [(true, "trap '' HUP; "), (false, "")] {
        let out = tempfile::tempdir().unwrap();
        // As `nohup` does it.
        let mut recorder = Command::new("sh")
            .args([
                "-c",
                &format!("{before}exec \"$0\" record --driver 'Test signal (no mixer)' --channels 1 --out \"$1\""),
            ])
            .args([env!("CARGO_BIN_EXE_ntj-tf5-multicoder-cli").as_ref(), out.path().as_os_str()])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let since = Instant::now();
        while out.path().read_dir().unwrap().next().is_none() {
            assert!(since.elapsed() < Duration::from_secs(20), "no recording");
            sleep(Duration::from_millis(50));
        }
        // SAFETY: takes numbers only, and the child was not waited for yet.
        let send = |signal| unsafe { libc::kill(recorder.id() as libc::pid_t, signal) };
        send(libc::SIGHUP);
        sleep(Duration::from_secs(4));
        send(libc::SIGTERM);
        assert!(recorder.wait().unwrap().success());
        let take = out.path().read_dir().unwrap().next().unwrap().unwrap().path().join("take.txt");
        let take = std::fs::read_to_string(take).unwrap();
        let long = !take.contains("length: 0:00:00") && !take.contains("length: 0:00:01");
        assert_eq!(long, ignored, "{take}");
    }
}
