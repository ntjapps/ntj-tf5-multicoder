//! The threads of the alerts, with a fake engine, and a small server in place of the one for the phone.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use multicoder::alert::{Alerts, Level, Parts, PhoneTiming, Way};
use multicoder::engine::{DeviceState, Origin, Status, TakeStatus, Writing};
use multicoder::settings::AlertSettings;
use multicoder::source::StreamInfo;

const PATIENCE: Duration = Duration::from_secs(60);

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let since = Instant::now();
    while !done() {
        assert!(since.elapsed() < PATIENCE, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A take that runs without a problem.
fn fine() -> Status {
    Status {
        device: DeviceState::Running(StreamInfo {
            driver: "Yamaha TF".into(),
            sample_rate: 48_000,
            buffer_frames: 1024,
            inputs: vec![String::new(); 34],
        }),
        take: Some(TakeStatus {
            nowhere: 0,
            disks: Vec::new(),
            folder: PathBuf::from("Private folder"),
            origin: Origin::User,
            elapsed: Duration::ZERO,
            tracks: 32,
            failed: Vec::new(),
            lost_frames: 0,
            gaps: 0,
        }),
        ..Status::default()
    }
}

fn losing() -> Status {
    Status { writing: Writing::Losing, ..fine() }
}

type Log = Arc<Mutex<Vec<String>>>;

/// Parts that only write down what they are asked for.
fn parts(shown: &Log, played: &Log) -> Parts {
    let (shown, played) = (shown.clone(), played.clone());
    Parts {
        on_battery: Box::new(|| false),
        show: Box::new(move |message| {
            shown.lock().unwrap().extend(message.map(|m| m.text.to_owned()));
            Ok(())
        }),
        play: Box::new(move |recorded, _| {
            played.lock().unwrap().push(recorded.to_owned());
            Ok(())
        }),
        timing: PhoneTiming {
            retry_first: Duration::from_millis(100),
            retry_max: Duration::from_millis(400),
            give_up: Duration::from_secs(3600),
        },
    }
}

fn phone(address: String) -> AlertSettings {
    AlertSettings { system: false, sound: false, phone: true, address }
}

struct Server {
    listener: TcpListener,
}

impl Server {
    fn new() -> Self {
        Self { listener: TcpListener::bind("127.0.0.1:0").unwrap() }
    }

    fn address(&self) -> String {
        format!("http://{}/tf5-topic", self.listener.local_addr().unwrap())
    }

    fn accept(&self) -> TcpStream {
        self.listener.set_nonblocking(true).unwrap();
        let mut stream = None;
        wait_for("a connection", || {
            stream = self.listener.accept().ok();
            stream.is_some()
        });
        let (stream, _) = stream.unwrap();
        stream.set_nonblocking(false).unwrap();
        stream
    }

    /// Reads one request to its end and gives this answer.
    fn answer(&self, status: &str) -> String {
        let mut stream = self.accept();
        let request = read_request(&mut stream);
        write!(stream, "HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
        request
    }
}

fn read_request(stream: &mut TcpStream) -> String {
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    let mut text = Vec::new();
    loop {
        let mut part = [0; 1024];
        let count = stream.read(&mut part).unwrap();
        assert!(count > 0, "the request ended early: {}", String::from_utf8_lossy(&text));
        text.extend(&part[..count]);
        let request = String::from_utf8_lossy(&text).into_owned();
        let length = |head: &str| {
            let lower = head.to_lowercase();
            lower.lines().find_map(|line| line.strip_prefix("content-length:")?.trim().parse::<usize>().ok())
        };
        if let Some((head, body)) = request.split_once("\r\n\r\n")
            && body.len() >= length(head).unwrap_or(0)
        {
            return request;
        }
    }
}

#[test]
fn an_alert_goes_only_where_it_is_switched_on() {
    let (shown, played) = (Log::default(), Log::default());
    let alerts = Alerts::default();
    let server = Server::new();
    // An address alone sends nothing.
    alerts.set(AlertSettings { address: server.address(), ..AlertSettings::default() });
    alerts.start(|| Some(losing()), parts(&shown, &played));
    wait_for("a message", || !shown.lock().unwrap().is_empty());
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(*shown.lock().unwrap(), ["Audio is being lost."], "once");
    assert!(played.lock().unwrap().is_empty() && !alerts.ringing());
    server.listener.set_nonblocking(true).unwrap();
    assert!(server.listener.accept().is_err(), "nothing may be sent");

    // The tone is switched on later, and knows what it must not play on.
    alerts.set(AlertSettings { sound: true, ..AlertSettings::default() });
    wait_for("the tone, again and again", || played.lock().unwrap().len() >= 2);
    assert_eq!(played.lock().unwrap()[0], "Yamaha TF");
    alerts.silence();
    assert!(!alerts.ringing());
}

#[test]
fn a_phone_message_has_the_form_of_ntfy_and_no_names() {
    let server = Server::new();
    let alerts = Alerts::default();
    alerts.set(phone(server.address()));
    alerts.start(|| Some(losing()), parts(&Log::default(), &Log::default()));
    let request = server.answer("200 OK");
    let lower = request.to_lowercase();
    assert!(request.starts_with("POST /tf5-topic HTTP/1.1\r\n"), "{request}");
    assert!(lower.contains("\r\ntitle: recording problem\r\n") && lower.contains("\r\npriority: 5\r\n"), "{request}");
    assert!(request.ends_with("\r\n\r\nAudio is being lost."), "{request}");
    assert!(!request.contains("Private") && !request.contains("Yamaha"), "{request}");
}

#[test]
fn a_phone_message_is_tried_again_until_it_is_taken() {
    let server = Server::new();
    let alerts = Alerts::default();
    alerts.set(phone(server.address()));
    alerts.start(|| Some(losing()), parts(&Log::default(), &Log::default()));
    // Cut off, refused, and sent elsewhere, which is not followed.
    drop(server.accept());
    let note = || alerts.note(Way::Phone).unwrap_or_default();
    wait_for("the failure is shown", || note().contains("not sent: there is no connection"));
    server.answer("429 Too Many Requests");
    wait_for("the failure is shown", || note().contains("error 429"));
    server.answer("302 Found\r\nLocation: http://127.0.0.1:1/other");
    wait_for("the failure is shown", || note().contains("error 302"));
    let request = server.answer("200 OK");
    assert!(request.starts_with("POST /tf5-topic ") && request.ends_with("Audio is being lost."));
    wait_for("the note is gone", || alerts.note(Way::Phone).is_none());
    server.listener.set_nonblocking(true).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert!(server.listener.accept().is_err(), "once is enough");
}

#[test]
fn an_https_address_never_gets_plain_text() {
    let server = Server::new();
    let alerts = Alerts::default();
    alerts.set(phone(server.address().replace("http:", "https:")));
    alerts.start(|| Some(losing()), parts(&Log::default(), &Log::default()));
    let mut stream = server.accept();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    let mut first = [0; 3];
    stream.read_exact(&mut first).unwrap();
    assert_eq!(first[..2], [0x16, 0x03], "the start of a TLS connection");
}

#[test]
fn the_test_of_the_phone_says_what_came_of_it() {
    let server = Server::new();
    let alerts = Alerts::default();
    alerts.start(|| Some(Status::default()), parts(&Log::default(), &Log::default()));
    let note = || alerts.note(Way::Phone).unwrap_or_default();
    // Without the tick, and first without an address.
    alerts.test(Way::Phone);
    wait_for("a note about the address", || note().contains("not sent: Enter an address"));
    alerts.set(AlertSettings { phone: false, ..phone(server.address()) });
    alerts.test(Way::Phone);
    assert!(server.answer("200 OK").contains("This is a test."));
    wait_for("a note about success", || note().contains("Look at the phone"));
    alerts.set(phone("http://ntfy.example.org/topic".to_owned()));
    alerts.test(Way::Phone);
    wait_for("a note about http", || note().contains("Use https"));
}

#[test]
fn a_way_that_hangs_or_panics_stops_no_other_one_and_not_the_window() {
    let (shown, played) = (Log::default(), Log::default());
    let server = Server::new();
    let alerts = Alerts::default();
    alerts.set(AlertSettings { system: true, sound: true, ..phone(server.address()) });
    let tries = Arc::new(AtomicUsize::new(0));
    let counted = tries.clone();
    let looks = Arc::new(AtomicUsize::new(0));
    let counted_looks = looks.clone();
    let parts = Parts {
        // It hangs.
        play: Box::new(|_, _| {
            std::thread::sleep(PATIENCE * 2);
            Ok(())
        }),
        show: Box::new(move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
            panic!("the first way");
        }),
        ..parts(&shown, &played)
    };
    let status = move || {
        // The state cannot be read the first time.
        assert!(counted_looks.fetch_add(1, Ordering::Relaxed) > 0, "the engine");
        Some(losing())
    };
    alerts.start(status, parts);
    assert!(server.answer("200 OK").ends_with("Audio is being lost."));
    wait_for("the panic is shown", || alerts.note(Way::System).is_some());
    wait_for("the tone is wanted", || alerts.ringing());
    alerts.test(Way::System);
    wait_for("another try", || tries.load(Ordering::Relaxed) >= 2);
}

#[test]
fn the_threads_end_with_the_last_handle() {
    let alerts = Alerts::default();
    let alive = Arc::new(());
    let held = alive.clone();
    alerts.start(
        move || {
            let _ = &held;
            None
        },
        parts(&Log::default(), &Log::default()),
    );
    let copy = alerts.clone();
    drop(alerts);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(Arc::strong_count(&alive), 2);
    drop(copy);
    wait_for("the thread is gone", || Arc::strong_count(&alive) == 1);
}

#[test]
fn the_icon_is_flashed_once_for_a_message() {
    let alerts = Alerts::default();
    alerts.start(|| Some(losing()), parts(&Log::default(), &Log::default()));
    let mut level = None;
    wait_for("attention", || {
        level = alerts.take_attention();
        level.is_some()
    });
    assert_eq!(level, Some(Level::Alarm));
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(alerts.take_attention(), None);
}

#[test]
fn the_program_waits_for_the_last_alerts_but_not_for_ever() {
    let server = Server::new();
    let shown = Log::default();
    let alerts = Alerts::default();
    alerts.set(AlertSettings { system: true, ..phone(server.address()) });
    alerts.start(|| Some(losing()), parts(&shown, &Log::default()));
    let since = Instant::now();
    alerts.deliver(Duration::from_secs(2));
    assert!(since.elapsed() >= Duration::from_secs(2), "the server has not answered yet");
    let answer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        server.answer("200 OK")
    });
    alerts.deliver(PATIENCE);
    assert_eq!(shown.lock().unwrap().len(), 1);
    assert!(since.elapsed() < PATIENCE && alerts.note(Way::Phone).is_none());
    answer.join().unwrap();
}
