//! A fake obs-websocket server on the loopback.

#![allow(dead_code)]

use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use multicoder::obs::ObsLink;
use multicoder::settings::ObsSettings;
use serde_json::{Value, json};
use tungstenite::protocol::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::{Message, WebSocket};

/// The example values of the protocol description; the answer was computed independently of this program.
pub const PASSWORD: &str = "supersecretpassword";
const SALT: &str = "lM1GncleQOaCu9lT1yeUZhFYnqhsLLP1G5lAGo3ixaI=";
const CHALLENGE: &str = "+IxH4CnCiqpX1rM9scsNynZzbOpCmz5JwEvHu6O+T8c=";
pub const ANSWER: &str = "1iNZ9p8M4i3eK3qRe9F64Q7UkRU3JOo8z5BEsEkeBz4=";

pub const PATIENCE: Duration = Duration::from_secs(10);

pub struct Server {
    pub listener: TcpListener,
}

impl Server {
    pub fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        Self { listener }
    }

    pub fn link(&self, password: &str) -> ObsLink {
        link_to(self.listener.local_addr().unwrap().port(), password)
    }

    pub fn accept_tcp(&self) -> TcpStream {
        let end = Instant::now() + PATIENCE;
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(PATIENCE)).unwrap();
                    return stream;
                }
                Err(e) => assert!(Instant::now() < end, "the link did not connect: {e}"),
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn accept(&self) -> Peer {
        Peer(tungstenite::accept(self.accept_tcp()).unwrap())
    }
}

pub fn link_to(port: u16, password: &str) -> ObsLink {
    ObsLink::start(ObsSettings { enabled: true, host: "127.0.0.1".into(), port, password: password.into() })
}

/// The server's end of one connection.
pub struct Peer(pub WebSocket<TcpStream>);

impl Peer {
    pub fn send(&mut self, op: u8, data: Value) {
        self.0.send(Message::text(json!({ "op": op, "d": data }).to_string())).unwrap();
    }

    pub fn receive(&mut self) -> Value {
        loop {
            if let Message::Text(text) = self.0.read().unwrap() {
                return serde_json::from_str(&text).unwrap();
            }
        }
    }

    pub fn hello(&mut self, authentication: bool) {
        let mut data = json!({ "obsWebSocketVersion": "5.5.0", "rpcVersion": 1 });
        if authentication {
            data["authentication"] = json!({ "challenge": CHALLENGE, "salt": SALT });
        }
        self.send(0, data);
    }

    /// Greets and reads `Identify` and the status request; returns the data of `Identify`.
    pub fn greet(&mut self, authentication: bool) -> Value {
        self.hello(authentication);
        let identify = self.receive();
        assert_eq!(identify["op"], 1);
        self.send(2, json!({ "negotiatedRpcVersion": 1 }));
        self.expect_status_request();
        identify["d"].clone()
    }

    pub fn expect_status_request(&mut self) {
        let request = self.receive();
        assert_eq!((&request["op"], &request["d"]["requestType"]), (&json!(6), &json!("GetRecordStatus")));
        assert_eq!(request["d"]["requestId"], "record-status");
    }

    pub fn status(&mut self, recording: bool) {
        self.status_with_length(recording, 3_600_000);
    }

    /// `length` is that of the recording, in milliseconds.
    pub fn status_with_length(&mut self, recording: bool, length: u64) {
        self.send(
            7,
            json!({
                "requestType": "GetRecordStatus",
                "requestId": "record-status",
                "requestStatus": { "result": true, "code": 100 },
                "responseData": { "outputActive": recording, "outputPaused": false, "outputDuration": length },
            }),
        );
    }

    /// A whole greeting without password.
    pub fn ready(&mut self, recording: bool) {
        self.greet(false);
        self.status(recording);
    }

    pub fn record_state(&mut self, state: &str, active: bool) {
        let data = json!({ "outputActive": active, "outputState": format!("OBS_WEBSOCKET_OUTPUT_{state}") });
        self.send(5, json!({ "eventType": "RecordStateChanged", "eventIntent": 64, "eventData": data }));
    }

    pub fn close_with(mut self, code: u16) {
        self.0.close(Some(CloseFrame { code: CloseCode::from(code), reason: "".into() })).unwrap();
        while self.0.read().is_ok() {}
    }
}
