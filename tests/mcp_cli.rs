//! `mcp` of the command line program, on a take of the test signal.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

const CLI: &str = env!("CARGO_BIN_EXE_ntj-tf5-multicoder-cli");
const PASSWORD: &str = "invented-obs-password";

#[test]
fn a_recorded_take_is_reported_without_secrets_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let takes = dir.path().join("takes");
    let recorded = Command::new(CLI)
        .args(["record", "--driver", "Test signal (no mixer)", "--channels", "1-2", "--seconds", "2", "--out"])
        .arg(&takes)
        .output()
        .unwrap();
    assert!(recorded.status.success(), "{}", String::from_utf8_lossy(&recorded.stdout));

    // Where the settings are on each system: all of them lead into the temporary folder.
    let config = dir.path().join("config");
    let of_the_program = if cfg!(target_os = "macos") {
        config.join("Library/Application Support/ntj-tf5-multicoder")
    } else {
        config.join("ntj-tf5-multicoder")
    };
    std::fs::create_dir_all(&of_the_program).unwrap();
    std::fs::write(of_the_program.join("settings.toml"), format!("[obs]\npassword = '{PASSWORD}'\n")).unwrap();

    let call = |id: u32, name: &str, arguments: Value| {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
               "params": {"name": name, "arguments": arguments}})
    };
    let folder = takes.read_dir().unwrap().next().unwrap().unwrap().file_name().into_string().unwrap();
    let messages = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        call(3, "settings_summary", json!({})),
        call(4, "take_report", json!({"take_id": format!("0:{folder}")})),
    ];
    let mut server = Command::new(CLI)
        .args(["mcp", "--takes"])
        .arg(&takes)
        .env("XDG_CONFIG_HOME", &config)
        .env("APPDATA", &config)
        .env("HOME", &config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = server.stdin.take().unwrap();
    for message in messages {
        writeln!(input, "{message}").unwrap();
    }
    drop(input);
    let output = server.wait_with_output().unwrap();
    assert!(output.status.success() && output.stderr.is_empty(), "{output:?}");

    let out = String::from_utf8(output.stdout).unwrap();
    assert!(!out.contains(PASSWORD), "{out}");
    let replies: Vec<Value> = out.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(replies.len(), 4, "{out}");
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "tf5-multicoder-debug");
    let tools: Vec<_> = replies[1]["result"]["tools"].as_array().unwrap().iter().map(|t| &t["name"]).collect();
    assert_eq!(tools, ["settings_summary", "list_takes", "take_report"]);
    let data = |reply: &Value| -> Value {
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(data(&replies[2])["obs"]["password_set"], true);
    let report = data(&replies[3]);
    assert!(report["ended"].is_string() && report["driver"] == "Test signal (no mixer)", "{report}");
    assert_eq!(report["failed_tracks"], 0, "{report}");
    let tracks = report["tracks"].as_array().unwrap();
    assert_eq!(tracks.len(), 2, "{report}");
    for track in tracks {
        assert!(track["bytes"].as_u64().unwrap() > 10_000 && track["problem"].is_null(), "{report}");
    }
    // The server claims no driver: that would make this file next to the settings.
    let left: Vec<_> = of_the_program.read_dir().unwrap().map(|entry| entry.unwrap().file_name()).collect();
    assert_eq!(left, ["settings.toml"]);
}
