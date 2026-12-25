//! The OBS link against a fake obs-websocket server on the loopback.

mod obs_support;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use multicoder::obs::{ObsEvent, ObsLink, ObsState};
use obs_support::{ANSWER, PASSWORD, PATIENCE, Server, link_to};
use serde_json::json;
use tungstenite::Message;

/// The next `count` events, in order.
fn events(link: &ObsLink, count: usize) -> Vec<ObsEvent> {
    let end = Instant::now() + PATIENCE + PATIENCE;
    let mut events = Vec::new();
    while events.len() < count {
        assert!(Instant::now() < end, "waited for {count} events, got {events:?}, state {:?}", link.state());
        thread::sleep(Duration::from_millis(10));
        events.extend(link.poll());
    }
    events
}

/// Waits until the link reports a failure and returns its words.
fn failure(link: &ObsLink) -> String {
    let end = Instant::now() + PATIENCE + PATIENCE;
    loop {
        if let ObsState::Failed { reason } = link.state() {
            return reason;
        }
        assert!(Instant::now() < end, "no failure, state {:?}", link.state());
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn it_identifies_with_the_password_and_follows_the_recording() {
    let server = Server::new();
    let link = server.link(PASSWORD);
    assert_eq!(link.state(), ObsState::Connecting);
    let mut peer = server.accept();
    let identify = peer.greet(true);
    assert_eq!(identify, json!({ "rpcVersion": 1, "eventSubscriptions": 64, "authentication": ANSWER }));
    peer.status(false);
    assert_eq!(events(&link, 1), [ObsEvent::Connected { recording: false }]);
    assert_eq!(link.state(), ObsState::Connected { recording: false });

    peer.record_state("STARTING", false);
    peer.record_state("STARTED", true);
    assert_eq!(events(&link, 1), [ObsEvent::RecordingStarted]);
    assert_eq!(link.state(), ObsState::Connected { recording: true });

    // Only the stop counts.
    peer.record_state("PAUSED", true);
    peer.record_state("RESUMED", true);
    peer.record_state("STOPPING", true);
    peer.record_state("STOPPED", false);
    assert_eq!(events(&link, 1), [ObsEvent::RecordingStopped]);
    assert_eq!(link.state(), ObsState::Connected { recording: false });
}

#[test]
fn a_wrong_password_is_named() {
    let server = Server::new();
    let link = server.link("not it");
    let mut peer = server.accept();
    peer.hello(true);
    assert_ne!(peer.receive()["d"]["authentication"], ANSWER);
    peer.close_with(4009);
    let reason = failure(&link);
    assert!(reason.contains("refused the password") && !reason.contains("not it"), "{reason}");
    assert!(link.poll().is_empty());
}

#[test]
fn a_missing_password_is_named() {
    let server = Server::new();
    let link = server.link("");
    let mut peer = server.accept();
    peer.hello(true);
    assert!(failure(&link).contains("asks for a password"));
}

#[test]
fn an_incompatible_version_is_named() {
    let server = Server::new();
    let link = server.link("");
    let mut peer = server.accept();
    peer.hello(false);
    peer.receive();
    peer.close_with(4010);
    assert!(failure(&link).contains("not compatible"));
}

#[test]
fn obs_that_records_already_is_reported_at_connect() {
    let server = Server::new();
    let link = server.link("");
    let mut peer = server.accept();
    let identify = peer.greet(false);
    assert!(identify.get("authentication").is_none());
    peer.status(true);
    assert_eq!(events(&link, 1), [ObsEvent::Connected { recording: true }]);
}

#[test]
fn an_event_that_overtakes_the_status_wins() {
    let server = Server::new();
    let link = server.link("");
    let mut peer = server.accept();
    peer.greet(false);
    peer.record_state("STARTED", true);
    peer.status(false);
    assert_eq!(events(&link, 1), [ObsEvent::Connected { recording: true }]);
}

#[test]
fn obs_that_is_not_ready_is_asked_again() {
    let server = Server::new();
    let link = server.link("");
    let mut peer = server.accept();
    peer.greet(false);
    peer.send(7, json!({ "requestId": "record-status", "requestStatus": { "result": false, "code": 207 } }));
    peer.expect_status_request();
    peer.status(false);
    assert_eq!(events(&link, 1), [ObsEvent::Connected { recording: false }]);
}

#[test]
fn a_lost_connection_is_reported_and_made_again() {
    let server = Server::new();
    let link = server.link("");
    let mut peer = server.accept();
    peer.ready(true);
    assert_eq!(events(&link, 1), [ObsEvent::Connected { recording: true }]);

    drop(peer);
    assert_eq!(events(&link, 1), [ObsEvent::Disconnected]);
    assert!(!failure(&link).is_empty());

    let mut peer = server.accept();
    peer.ready(false);
    assert_eq!(events(&link, 1), [ObsEvent::Connected { recording: false }]);
    assert_eq!(link.state(), ObsState::Connected { recording: false });
}

#[test]
fn a_recording_that_began_without_a_link_is_a_new_one() {
    let server = Server::new();
    let link = server.link("");
    let mut peer = server.accept();
    peer.ready(true);
    assert_eq!(events(&link, 1), [ObsEvent::Connected { recording: true }]);
    drop(peer);
    assert_eq!(events(&link, 1), [ObsEvent::Disconnected]);
    let mut peer = server.accept();
    peer.greet(false);
    peer.status_with_length(true, 200);
    assert_eq!(events(&link, 2), [ObsEvent::Connected { recording: false }, ObsEvent::RecordingStarted]);

    drop(peer);
    assert_eq!(events(&link, 1), [ObsEvent::Disconnected]);
    let mut peer = server.accept();
    peer.ready(true);
    assert_eq!(events(&link, 1), [ObsEvent::Connected { recording: true }], "the one from before goes on");
}

#[test]
fn a_peer_that_went_silent_is_noticed() {
    let server = Server::new();
    let link = server.link("");
    let mut peer = server.accept();
    peer.ready(false);
    assert_eq!(events(&link, 1), [ObsEvent::Connected { recording: false }]);

    // The peer is not read any more, so no ping is answered; the connection itself stays open.
    let quiet = Instant::now();
    assert_eq!(events(&link, 1), [ObsEvent::Disconnected]);
    assert!(quiet.elapsed() > Duration::from_secs(10), "gave up after {:?}", quiet.elapsed());
    assert!(failure(&link).contains("does not answer"));
}

#[test]
fn a_message_beyond_the_limit_ends_the_connection() {
    let server = Server::new();
    let link = server.link("");
    let mut peer = server.accept();
    peer.ready(false);
    assert_eq!(events(&link, 1), [ObsEvent::Connected { recording: false }]);
    // The link may close before all of it is written.
    let _ = peer.0.send(Message::text("x".repeat(2 << 20)));
    assert_eq!(events(&link, 1), [ObsEvent::Disconnected]);
    assert!(failure(&link).contains("too large"));
}

#[test]
fn something_else_on_the_port_is_named() {
    let server = Server::new();
    let link = server.link("");
    let mut stream = server.accept_tcp();
    let _ = stream.read(&mut [0; 1024]);
    stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").unwrap();
    assert!(failure(&link).contains("not the OBS WebSocket server"));
}

#[test]
fn a_refused_connection_is_named() {
    // A port that was just free, with nothing listening.
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let link = link_to(port, "");
    let reason = failure(&link);
    assert!(reason.contains("No answer from OBS") && reason.contains(&port.to_string()), "{reason}");
}

#[test]
fn dropping_the_link_is_quick_in_every_state() {
    let quick = |link: ObsLink| {
        let start = Instant::now();
        drop(link);
        assert!(start.elapsed() < Duration::from_millis(400), "{:?}", start.elapsed());
    };

    // In the middle of a handshake that nobody answers.
    let server = Server::new();
    let link = server.link("");
    let _stream = server.accept_tcp();
    quick(link);

    // Connected: the server is told.
    let link = server.link("");
    let mut peer = server.accept();
    peer.ready(false);
    events(&link, 1);
    quick(link);
    assert!(matches!(peer.0.read(), Ok(Message::Close(_))));

    // Waiting before the next attempt.
    let link = server.link("");
    drop(server.accept_tcp());
    failure(&link);
    quick(link);
}
