//! Commit hash for `--version`, a check that the Windows program needs no Visual C++ redistributable, and the icon
//! and manifest of the Windows programs.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]).filter(|p| std::path::Path::new(p).exists()) {
        println!("cargo:rerun-if-changed={log}");
    }
    let hash = git(&["rev-parse", "--short=7", "HEAD"])
        .or_else(|| std::env::var("GITHUB_SHA").ok().and_then(|s| s.get(..7).map(str::to_owned)))
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=MULTICODER_COMMIT={hash}");

    let target = std::env::var("TARGET").unwrap_or_default();
    let features = std::env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
    if target.ends_with("windows-msvc") && !features.split(',').any(|f| f == "crt-static") {
        panic!("crt-static is off: unset RUSTFLAGS, it replaces the setting in .cargo/config.toml");
    }

    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        println!("cargo:rerun-if-changed=assets");
        if let Err(error) = embed_resource::compile("assets/app.rc", embed_resource::NONE).manifest_required() {
            panic!("assets/app.rc: {error}");
        }
        println!("cargo:rerun-if-changed=src/asio/guard.c");
        cc::Build::new().file("src/asio/guard.c").compile("multicoder_guard");
    }
}
