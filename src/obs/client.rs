//! The connection itself: a client of obs-websocket protocol 5 over plain TCP.
//!
//! The socket does not block, so the thread notices within `POLL` that the link was dropped, also in the middle of the
//! handshake.

use std::convert::Infallible;
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tungstenite::client::client_with_config;
use tungstenite::error::ProtocolError;
use tungstenite::handshake::HandshakeError;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Bytes, Error, Message, WebSocket};

use super::{ObsEvent, ObsState};
use crate::settings::ObsSettings;

const CONNECT_LIMIT: Duration = Duration::from_secs(5);
/// From the TCP connection to the answer whether OBS records.
const GREETING_LIMIT: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = Duration::from_secs(5);
/// Nothing heard for this long, not even the answer to a ping: the peer is gone.
const SILENCE_LIMIT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(50);
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(10);
const MAX_MESSAGE: usize = 1 << 20;

const RPC_VERSION: u64 = 1;
/// Only the events of the outputs (recording, streaming).
const OUTPUT_EVENTS: u64 = 1 << 6;
/// Request status of OBS while it loads or closes.
const NOT_READY: u64 = 207;
const STATUS_ID: &str = "record-status";

const NO_GREETING: &str = "OBS did not greet. OBS 28 or later (obs-websocket 5) is needed.";
const INCOMPATIBLE: &str = "This version of OBS is not compatible; OBS 28 or later (obs-websocket 5) is needed.";
const LOST: &str = "The connection to OBS was lost.";

type Socket = WebSocket<TcpStream>;

/// What the thread tells the rest of the program.
pub(super) struct Report {
    pub(super) state: Arc<Mutex<ObsState>>,
    pub(super) events: Sender<ObsEvent>,
}

impl Report {
    fn set(&self, state: ObsState) {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = state;
    }

    fn send(&self, event: ObsEvent) {
        // Nobody listens any more while the link is being dropped.
        let _ = self.events.send(event);
    }
}

/// Why a connection ended.
enum End {
    /// The link was dropped.
    Dropped,
    Failed {
        reason: String,
        /// Trying again soon is pointless: something has to be changed first.
        slow: bool,
    },
}

fn failed(reason: impl Into<String>) -> End {
    End::Failed { reason: reason.into(), slow: false }
}

fn refused(reason: impl Into<String>) -> End {
    End::Failed { reason: reason.into(), slow: true }
}

/// Connects again and again, with a growing pause, until `stop` is closed.
pub(super) fn run(settings: &ObsSettings, report: &Report, stop: &Receiver<()>) {
    let mut pause = FIRST_PAUSE;
    let mut lost_at = None;
    loop {
        let mut connected = false;
        let End::Failed { reason, slow } = session(settings, report, stop, lost_at, &mut connected) else { return };
        report.set(ObsState::Failed { reason });
        if connected {
            report.send(ObsEvent::Disconnected);
            lost_at = Some(Instant::now());
            pause = FIRST_PAUSE;
        }
        let wait = if slow { LONGEST_PAUSE } else { pause };
        if !matches!(stop.recv_timeout(wait), Err(RecvTimeoutError::Timeout)) {
            return;
        }
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}

fn dropped(stop: &Receiver<()>) -> Result<(), End> {
    match stop.try_recv() {
        Err(TryRecvError::Disconnected) => Err(End::Dropped),
        _ => Ok(()),
    }
}

enum Phase {
    Hello,
    Identified,
    /// Waiting for the answer to `GetRecordStatus`; `seen` is what an event said in the meantime.
    Status {
        seen: Option<bool>,
    },
    Following {
        recording: bool,
    },
}

/// One connection from start to end. `connected` is set once `ObsEvent::Connected` was sent.
/// `lost_at` is when the one before ended.
fn session(
    settings: &ObsSettings,
    report: &Report,
    stop: &Receiver<()>,
    lost_at: Option<Instant>,
    connected: &mut bool,
) -> End {
    let Err(end) = connect(settings, stop).and_then(|(stream, address)| {
        let deadline = Instant::now() + GREETING_LIMIT;
        let socket = handshake(stream, address, stop, deadline)?;
        Connection { socket, settings, report, phase: Phase::Hello, ask_at: None, lost_at }
            .talk(stop, deadline, connected)
    });
    end
}

fn connect(settings: &ObsSettings, stop: &Receiver<()>) -> Result<(TcpStream, SocketAddr), End> {
    let host = settings.host.trim_start_matches('[').trim_end_matches(']');
    let port = settings.port;
    let addresses =
        (host, port).to_socket_addrs().map_err(|_| failed(format!("The OBS host name \"{host}\" is not known.")))?;
    for address in addresses {
        dropped(stop)?;
        if let Ok(stream) = TcpStream::connect_timeout(&address, CONNECT_LIMIT) {
            stream.set_nonblocking(true).map_err(|e| failed(format!("The connection to OBS failed: {e}")))?;
            // Only a matter of speed.
            let _ = stream.set_nodelay(true);
            return Ok((stream, address));
        }
    }
    Err(failed(format!("No answer from OBS at {host}:{port}. Is OBS running, with its WebSocket server switched on?")))
}

fn handshake(stream: TcpStream, address: SocketAddr, stop: &Receiver<()>, deadline: Instant) -> Result<Socket, End> {
    let config = WebSocketConfig::default()
        .read_buffer_size(16 * 1024)
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_MESSAGE)
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let mut attempt = client_with_config(format!("ws://{address}"), stream, Some(config));
    loop {
        match attempt {
            Ok((socket, _)) => return Ok(socket),
            Err(HandshakeError::Failure(_)) => {
                return Err(failed(format!("What answers at {address} is not the OBS WebSocket server.")));
            }
            Err(HandshakeError::Interrupted(half)) => {
                dropped(stop)?;
                if Instant::now() >= deadline {
                    return Err(failed(NO_GREETING));
                }
                thread::sleep(POLL);
                attempt = half.handshake();
            }
        }
    }
}

struct Connection<'a> {
    socket: Socket,
    settings: &'a ObsSettings,
    report: &'a Report,
    phase: Phase,
    /// When to ask for the recording status again.
    ask_at: Option<Instant>,
    lost_at: Option<Instant>,
}

impl Connection<'_> {
    fn talk(mut self, stop: &Receiver<()>, deadline: Instant, connected: &mut bool) -> Result<Infallible, End> {
        let mut heard = Instant::now();
        let mut pinged = heard;
        loop {
            if let Err(end) = dropped(stop) {
                // A polite goodbye; it does not matter whether it arrives.
                let _ = self.socket.close(None);
                return Err(end);
            }
            let now = Instant::now();
            let following = matches!(self.phase, Phase::Following { .. });
            if !following && now >= deadline {
                return Err(failed(NO_GREETING));
            }
            if now.duration_since(heard) >= SILENCE_LIMIT {
                return Err(failed("OBS does not answer any more."));
            }
            if following && now.duration_since(pinged) >= PING_EVERY {
                pinged = now;
                self.send(Message::Ping(Bytes::new()))?;
            }
            if self.ask_at.is_some_and(|at| now >= at) {
                self.ask_at = None;
                self.ask_record_status()?;
            }
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    heard = Instant::now();
                    self.receive(&text, connected)?;
                }
                Ok(Message::Close(frame)) => return Err(closed(frame.map(|f| u16::from(f.code)))),
                Ok(_) => heard = Instant::now(),
                Err(Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => {
                    // Sends what could not be sent before.
                    ignore_would_block(self.socket.flush())?;
                    thread::sleep(POLL);
                }
                Err(e) => return Err(broken(e)),
            }
        }
    }

    fn send(&mut self, message: Message) -> Result<(), End> {
        ignore_would_block(self.socket.send(message))
    }

    fn send_op(&mut self, op: u8, data: Value) -> Result<(), End> {
        self.send(Message::text(json!({ "op": op, "d": data }).to_string()))
    }

    fn ask_record_status(&mut self) -> Result<(), End> {
        self.send_op(6, json!({ "requestType": "GetRecordStatus", "requestId": STATUS_ID }))
    }

    fn receive(&mut self, text: &str, connected: &mut bool) -> Result<(), End> {
        let message: Value =
            serde_json::from_str(text).map_err(|_| failed("OBS sent a message that is not understood."))?;
        let data = &message["d"];
        match message["op"].as_u64() {
            // Hello
            Some(0) if matches!(self.phase, Phase::Hello) => {
                let identify = identify(data, &self.settings.password)?;
                self.send_op(1, identify)?;
                self.phase = Phase::Identified;
            }
            // Identified
            Some(2) if matches!(self.phase, Phase::Identified) => {
                self.phase = Phase::Status { seen: None };
                self.ask_record_status()?;
            }
            // Event
            Some(5) if data["eventType"] == "RecordStateChanged" => {
                // Starting, stopping, pause and resume change nothing for us.
                let recording = match data["eventData"]["outputState"].as_str() {
                    Some("OBS_WEBSOCKET_OUTPUT_STARTED") => true,
                    Some("OBS_WEBSOCKET_OUTPUT_STOPPED") => false,
                    _ => return Ok(()),
                };
                self.record_changed(recording);
            }
            // RequestResponse
            Some(7) if data["requestId"] == STATUS_ID => {
                let Phase::Status { seen } = self.phase else { return Ok(()) };
                let status = &data["requestStatus"];
                if status["result"] == true {
                    let answer = data["responseData"]["outputActive"].as_bool().ok_or_else(|| refused(INCOMPATIBLE))?;
                    // An event that overtook the answer is the newer news.
                    let recording = seen.unwrap_or(answer);
                    self.phase = Phase::Following { recording };
                    *connected = true;
                    self.report.set(ObsState::Connected { recording });
                    // Milliseconds. A recording shorter than the time without a link is not the one from before.
                    let length = data["responseData"]["outputDuration"].as_u64().map(Duration::from_millis);
                    let new = self.lost_at.is_some_and(|at| length.is_some_and(|length| length < at.elapsed()));
                    if recording && new {
                        self.report.send(ObsEvent::Connected { recording: false });
                        self.report.send(ObsEvent::RecordingStarted);
                    } else {
                        self.report.send(ObsEvent::Connected { recording });
                    }
                } else if status["code"].as_u64() == Some(NOT_READY) {
                    self.ask_at = Some(Instant::now() + FIRST_PAUSE);
                } else {
                    return Err(failed("OBS could not say whether it is recording."));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn record_changed(&mut self, now: bool) {
        match &mut self.phase {
            Phase::Status { seen } => *seen = Some(now),
            Phase::Following { recording } if *recording != now => {
                *recording = now;
                self.report.set(ObsState::Connected { recording: now });
                self.report.send(if now { ObsEvent::RecordingStarted } else { ObsEvent::RecordingStopped });
            }
            _ => {}
        }
    }
}

/// The `Identify` data that answers this `Hello`.
fn identify(hello: &Value, password: &str) -> Result<Value, End> {
    if hello["rpcVersion"].as_u64().is_none_or(|version| version < RPC_VERSION) {
        return Err(refused(INCOMPATIBLE));
    }
    let mut identify = json!({ "rpcVersion": RPC_VERSION, "eventSubscriptions": OUTPUT_EVENTS });
    if let Some(wanted) = hello.get("authentication") {
        if password.is_empty() {
            return Err(refused("OBS asks for a password. Enter it in the settings."));
        }
        let (Some(salt), Some(challenge)) = (wanted["salt"].as_str(), wanted["challenge"].as_str()) else {
            return Err(refused(INCOMPATIBLE));
        };
        let secret = BASE64_STANDARD.encode(Sha256::new().chain_update(password).chain_update(salt).finalize());
        let answer = BASE64_STANDARD.encode(Sha256::new().chain_update(secret).chain_update(challenge).finalize());
        identify["authentication"] = answer.into();
    }
    Ok(identify)
}

/// The words for a close code of obs-websocket.
fn closed(code: Option<u16>) -> End {
    match code {
        Some(4009) => refused("OBS refused the password. Check it in the settings."),
        Some(4010 | 4012) => refused(INCOMPATIBLE),
        Some(4011) => refused("OBS disconnected this program."),
        _ => failed("OBS closed the connection."),
    }
}

fn broken(error: Error) -> End {
    match error {
        Error::Capacity(_) => failed("OBS sent a message that is too large."),
        Error::Io(_)
        | Error::ConnectionClosed
        | Error::AlreadyClosed
        | Error::Protocol(ProtocolError::ResetWithoutClosingHandshake) => failed(LOST),
        other => failed(format!("The connection to OBS failed: {other}")),
    }
}

fn ignore_would_block(result: Result<(), Error>) -> Result<(), End> {
    match result {
        Ok(()) => Ok(()),
        Err(Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => Ok(()),
        Err(e) => Err(broken(e)),
    }
}
