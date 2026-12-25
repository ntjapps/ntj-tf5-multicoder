//! Optional link to OBS: follows its recording through obs-websocket 5 (OBS 28 or later).
//!
//! The link only reports what OBS does; `Follow` decides what that means for the recording. It runs on its own thread,
//! and no failure here reaches the recording.

mod client;
mod follow;

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

pub use follow::{Follow, FollowAction};

use crate::settings::ObsSettings;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObsState {
    /// First attempt, nothing known yet.
    Connecting,
    Connected {
        recording: bool,
    },
    /// Not connected; the link keeps trying.
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObsEvent {
    /// The link is up, and whether OBS records at this moment.
    Connected {
        recording: bool,
    },
    RecordingStarted,
    RecordingStopped,
    /// A link that was up is lost.
    Disconnected,
}

/// How long `drop` waits for the thread. One stuck in a name lookup or a connect ends by itself later.
const DROP_WAIT: Duration = Duration::from_millis(500);

pub struct ObsLink {
    state: Arc<Mutex<ObsState>>,
    events: Receiver<ObsEvent>,
    /// Dropping it tells the thread to end.
    stop: Option<Sender<()>>,
    /// Closed when the thread has ended.
    done: Receiver<()>,
}

impl ObsLink {
    /// Starts the thread that connects and stays connected. Start a link only when the user switched it on:
    /// `settings.enabled` is not looked at here.
    pub fn start(settings: ObsSettings) -> Self {
        let state = Arc::new(Mutex::new(ObsState::Connecting));
        let (event_sender, events) = channel();
        let (stop, stopped) = channel();
        let (finished, done) = channel::<()>();
        let report = client::Report { state: state.clone(), events: event_sender };
        let spawned = thread::Builder::new().name("obs".to_owned()).spawn(move || {
            let _finished = finished;
            client::run(&settings, &report, &stopped);
        });
        if let Err(e) = spawned {
            let reason = format!("The OBS link could not be started: {e}");
            *state.lock().unwrap_or_else(PoisonError::into_inner) = ObsState::Failed { reason };
        }
        Self { state, events, stop: Some(stop), done }
    }

    /// What happened since the last call. Call it regularly, also while the window is not drawn.
    pub fn poll(&self) -> Vec<ObsEvent> {
        self.events.try_iter().collect()
    }

    pub fn state(&self) -> ObsState {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Drop for ObsLink {
    fn drop(&mut self) {
        self.stop = None;
        let _ = self.done.recv_timeout(DROP_WAIT);
    }
}
