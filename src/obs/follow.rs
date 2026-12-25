//! What a change in OBS means for the recording (the table in `docs/design.md`).

use super::ObsEvent;
use crate::engine::Origin;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowAction {
    /// Start a take with origin `Obs`.
    Start,
    /// Stop the take with origin `Obs`.
    Stop,
}

#[derive(Debug, Clone, Default)]
pub struct Follow {
    /// Whether OBS records, as last heard. Kept while the link is lost.
    recording: bool,
    /// The user stopped a take during this recording of OBS.
    held: bool,
}

impl Follow {
    /// `running` is the origin of the take that runs now.
    pub fn on_event(&mut self, event: &ObsEvent, running: Option<Origin>) -> Option<FollowAction> {
        let start = |held: bool| (running.is_none() && !held).then_some(FollowAction::Start);
        match *event {
            ObsEvent::RecordingStarted => {
                // A new recording: an earlier stop of the user was about the one before.
                self.recording = true;
                self.held = false;
                start(false)
            }
            ObsEvent::Connected { recording: true } => {
                self.recording = true;
                start(self.held)
            }
            ObsEvent::Connected { recording: false } => {
                // It ended while the link was down. The take goes on: only a stop that OBS reports ends one.
                self.recording = false;
                self.held = false;
                None
            }
            ObsEvent::RecordingStopped => {
                self.recording = false;
                self.held = false;
                (running == Some(Origin::Obs)).then_some(FollowAction::Stop)
            }
            ObsEvent::Disconnected => None,
        }
    }

    /// The user pressed Record.
    pub fn user_started(&mut self) {
        self.held = false;
    }

    /// The user pressed Stop.
    pub fn user_stopped(&mut self) {
        self.held = self.recording;
    }
}
