//! The built-in test signal, through the whole engine.

mod engine_support;

use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use engine_support::{Disk, Journal};
use multicoder::engine::{Command, Engine, Origin, Parts, Status, TakeConfig, Track};
use multicoder::sink::Format;
use multicoder::source::TEST_SIGNAL;

fn wait(engine: &Engine, condition: impl Fn(&Status) -> bool) -> Status {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let status = engine.status();
        if condition(&status) {
            return status;
        }
        assert!(Instant::now() < deadline, "{status:?}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn the_test_signal_records_34_different_tracks_in_real_time() {
    let journal = Journal::default();
    let disk = Disk::new(&journal);
    let for_create = disk.clone();
    let create = Arc::new(move |path: &std::path::Path, spec| for_create.create(path, spec));
    let engine = Engine::spawn_with(Parts { create, ..Parts::default() });
    let out = tempfile::tempdir().unwrap();
    let tracks = (0..34).map(|input| Track { input, name: String::new() }).collect();
    let config = TakeConfig { folder: out.path().to_owned(), copy: None, tracks, format: Format::Wav, bitrate: 192 };

    engine.send(Command::Open { driver: TEST_SIGNAL.into() });
    engine.send(Command::Start { config, origin: Origin::User });
    let started = Instant::now();
    let folder = wait(&engine, |s| s.take.as_ref().is_some_and(|t| t.elapsed >= Duration::from_millis(500)))
        .take
        .unwrap()
        .folder;
    assert!(started.elapsed() >= Duration::from_millis(450), "faster than a device can be");
    let meters = engine.meters();
    assert_eq!(meters.channels(), 34);
    assert!((0..34).all(|c| (0.01..0.5).contains(&meters.take(c))));
    engine.send(Command::Stop { origin: Origin::User });
    let last = wait(&engine, |s| s.take.is_none()).last_take.unwrap();
    engine.shutdown();

    assert_eq!(last.status.gaps, 0);
    let tracks: Vec<Vec<i32>> = (1..=34).map(|n| disk.samples(&folder, &format!("{n:02} CH {n:02}.wav"))).collect();
    assert!(tracks.iter().all(|t| t.len() == tracks[0].len() && t.len() >= 24_000));
    assert!(tracks.windows(2).all(|pair| pair[0] != pair[1]));
}
