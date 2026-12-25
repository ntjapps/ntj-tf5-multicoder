//! OBS starts and stops a real recording: the window's logic, the engine, the link and a fake OBS.

mod obs_support;

use std::fs;
use std::thread;
use std::time::{Duration, Instant};

use multicoder::alert::Alerts;
use multicoder::engine::{Engine, Origin, Status};
use multicoder::settings::Settings;
use multicoder::sink::Format;
use multicoder::source::TEST_SIGNAL;
use multicoder::ui::{App, Env, Recorder};
use obs_support::Server;

/// Runs the window's logic, as the window does, until the recorder is where it should be.
fn run_until(app: &mut App, what: &str, condition: impl Fn(&Status) -> bool) -> Status {
    let ctx = egui::Context::default();
    let limit = Instant::now() + Duration::from_secs(20);
    loop {
        app.logic(&ctx);
        if condition(app.status()) {
            return app.status().clone();
        }
        assert!(Instant::now() < limit, "no {what}: {:?}", app.status());
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_recording_of_obs_makes_a_take_with_every_ticked_channel() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::new();
    let mut settings = Settings { format: Format::Wav, ..Settings::default() };
    settings.folder = Some(folder.path().to_owned());
    settings.obs.enabled = true;
    settings.obs.port = server.listener.local_addr().unwrap().port();
    let env = Env { save: Box::new(|_| Ok(())), ..Env::system(None, Vec::new(), Alerts::default()) };
    let recorder: Box<dyn Recorder> = Box::new(Engine::spawn());
    let mut app = App::new(recorder, settings, None, env);
    app.select_driver(TEST_SIGNAL.to_owned());

    let mut obs = server.accept();
    obs.ready(false);
    obs.record_state("STARTED", true);
    let status = run_until(&mut app, "take", |s| s.take.as_ref().is_some_and(|t| t.elapsed.as_millis() > 300));
    assert_eq!(status.take.unwrap().origin, Origin::Obs);
    obs.record_state("STOPPED", false);
    let last = run_until(&mut app, "end", |s| s.take.is_none() && s.last_take.is_some()).last_take.unwrap();
    assert!(last.expected && last.reason.contains("OBS"), "{last:?}");

    let sizes: Vec<u64> = fs::read_dir(&last.status.folder)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "wav"))
        .map(|entry| entry.metadata().unwrap().len())
        .collect();
    assert_eq!(sizes.len(), 32, "the default is 32 channels");
    assert!(sizes[0] > 80 && sizes.iter().all(|&size| size == sizes[0]), "{sizes:?}");
}
