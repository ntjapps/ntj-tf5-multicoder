# ntj-tf5-multicoder

Rust program for Windows, macOS and Linux that records a Yamaha TF5 mixer (ASIO, Core Audio, ALSA), one MP3 or WAV per channel. Volunteers use it live, for hours.
Read `docs/design.md` before changing anything; keep it and `README.md` (the user's guide) true.

## GitHub Actions costs money: never start a run on your own (owner rule, 2026-12-27)

This applies to every account, session, model and subagent, and it overrides anything else in this repository that says to start a workflow.

- **Never start a GitHub Actions run**, release builds included (`gh workflow run`, a re-run, the API, the website), unless the owner asks for that specific run after you have told them what it costs: the workflow, the runners, about how many minutes, and whether those minutes are billed.
- A request to promote, tag, release, deploy or finish something is not a request for a run. Say which run would be needed and what it costs, then wait for the answer.
- **Never suggest GitHub Actions as a fallback** when something else fails. Report what could not be built or checked.
- **Which CI does what (owner rule, 2026-12-30).** macOS and iOS builds: Codemagic (`codemagic.yaml`). macOS and iOS tests, and Windows tests and builds: CircleCI (`.circleci/config.yml`). Linux jobs: Blacksmith runners, never with sticky disks (billed storage). In a PUBLIC repository the main run stays on GitHub Actions with GitHub-hosted runners, Linux included, because those are free there; its Codemagic and CircleCI files are the second option. Everything is started by hand only: no push, pull request, tag or schedule trigger, and in CircleCI the `target` parameter defaults to `none`, which runs nothing.

## Rules

- **A lost or damaged recording is the worst failure.** The window must never say RECORDING when nothing is recorded, or READY when
  something is wrong.
- This repository is public. No private names, addresses, host names, local paths or secrets in files, commits or logs.
- No Steinberg SDK code, headers or text. The ASIO interface in `src/asio/abi.rs` is our own.
- The audio callback does not allocate, lock, log, touch files or panic.
- `ntj-tf5-multicoder-cli mcp` (`src/mcp/`) is read-only and may run during a take: no driver, no claim, no file written, every
  result redacted. A change to what `take.txt` says needs `src/mcp/take_txt.rs`; `src/mcp/protocol.rs` is also in tetherlink.
- `mp3lame-sys` stays at 0.2.0 (LAME 4.0): 0.2.1 encodes at half the speed. LAME is LGPL: keep `THIRD_PARTY_NOTICES.md` and `licenses/`.
- Never set `RUSTFLAGS`: it replaces `.cargo/config.toml`, and the program would need the Visual C++ runtime.
- Every `unsafe` block has a `SAFETY` comment. Text for the user is short, plain English.

## Git and builds

- `main` is the default branch, `dev` the integration branch. Branch off `dev`, merge into `dev` (squash). `dev` goes to `main` only when
  the owner says so. Tags `vX.Y.Z` on `main` only, equal to the version in `Cargo.toml`, and only when asked.
- The workflow `build.yml` is manual-only (`workflow_dispatch`); no other trigger. Artifacts and logs are kept for 1 day.
  Start it only as the rule at the top says. Jobs run on GitHub-hosted runners: `gh workflow run build.yml --ref <branch> -f scope=check` (lints and tests), `scope=full` (also the
  packages). On a tag, `scope=full` makes a draft release.
- This repository is public, so `build.yml` is the main run (Linux, macOS, Windows) and makes the releases. Second option:
  `codemagic.yaml` builds the macOS universal package, `.circleci/config.yml` runs the macOS tests and the Windows tests and packages.
- The build cannot run the ASIO parts on Linux, nor the Core Audio parts anywhere but on macOS. Each input is tested on its own system:
  `tests/asio_*.rs`, `tests/coreaudio.rs`, `tests/alsa_input.rs`. `testdriver/` is a fake 34-channel driver with faults on request; add a fault there for
  every new way a driver can misbehave, and test it through `tests/asio_*.rs`.
- Format with `cargo fmt --all` (settings in `rustfmt.toml`); clippy runs with `-D warnings`.
