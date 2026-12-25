//! The policy of the OBS link: the table in `docs/design.md`.

use multicoder::engine::Origin;
use multicoder::obs::{Follow, FollowAction, ObsEvent};

const IDLE: Option<Origin> = None;
const OBS_TAKE: Option<Origin> = Some(Origin::Obs);
const USER_TAKE: Option<Origin> = Some(Origin::User);
const CONNECTED: ObsEvent = ObsEvent::Connected { recording: false };
const ALREADY_RECORDING: ObsEvent = ObsEvent::Connected { recording: true };
const STARTED: ObsEvent = ObsEvent::RecordingStarted;
const STOPPED: ObsEvent = ObsEvent::RecordingStopped;

#[test]
fn a_recording_of_obs_starts_a_take_unless_one_runs() {
    for event in [STARTED, ALREADY_RECORDING] {
        assert_eq!(Follow::default().on_event(&event, IDLE), Some(FollowAction::Start));
        assert_eq!(Follow::default().on_event(&event, USER_TAKE), None);
        assert_eq!(Follow::default().on_event(&event, OBS_TAKE), None);
    }
    assert_eq!(Follow::default().on_event(&CONNECTED, IDLE), None);
}

#[test]
fn obs_stops_only_a_take_that_obs_started() {
    let mut follow = Follow::default();
    follow.on_event(&STARTED, IDLE);
    assert_eq!(follow.clone().on_event(&STOPPED, OBS_TAKE), Some(FollowAction::Stop));
    assert_eq!(follow.clone().on_event(&STOPPED, USER_TAKE), None);
    assert_eq!(follow.on_event(&STOPPED, IDLE), None);
}

#[test]
fn a_lost_connection_never_stops_a_take() {
    for running in [IDLE, OBS_TAKE, USER_TAKE] {
        let mut follow = Follow::default();
        follow.on_event(&STARTED, running);
        assert_eq!(follow.on_event(&ObsEvent::Disconnected, running), None);
        // Also not when OBS turns out to have stopped while the link was down.
        assert_eq!(follow.on_event(&CONNECTED, running), None);
    }
}

#[test]
fn what_the_user_stopped_stays_stopped_during_that_recording() {
    let mut follow = Follow::default();
    follow.on_event(&STARTED, IDLE);
    follow.user_stopped();
    follow.on_event(&ObsEvent::Disconnected, IDLE);
    assert_eq!(follow.on_event(&ALREADY_RECORDING, IDLE), None);
    assert_eq!(follow.on_event(&STOPPED, IDLE), None);
    // The next recording of OBS counts again.
    assert_eq!(follow.on_event(&STARTED, IDLE), Some(FollowAction::Start));
}

#[test]
fn a_new_recording_ends_the_hold_even_if_its_stop_was_missed() {
    let mut follow = Follow::default();
    follow.on_event(&ALREADY_RECORDING, IDLE);
    follow.user_stopped();
    assert_eq!(follow.on_event(&STARTED, IDLE), Some(FollowAction::Start));
}

#[test]
fn a_recording_that_ended_while_the_link_was_down_ends_the_hold() {
    let mut follow = Follow::default();
    follow.on_event(&STARTED, IDLE);
    follow.user_stopped();
    follow.on_event(&ObsEvent::Disconnected, IDLE);
    follow.on_event(&CONNECTED, IDLE);
    follow.on_event(&ObsEvent::Disconnected, IDLE);
    assert_eq!(follow.on_event(&ALREADY_RECORDING, IDLE), Some(FollowAction::Start));
}

#[test]
fn a_stop_while_the_link_is_down_counts_for_the_recording_last_seen() {
    let mut follow = Follow::default();
    follow.on_event(&STARTED, IDLE);
    follow.on_event(&ObsEvent::Disconnected, OBS_TAKE);
    follow.user_stopped();
    assert_eq!(follow.on_event(&ALREADY_RECORDING, IDLE), None);
}

#[test]
fn a_stop_while_obs_does_not_record_holds_nothing() {
    let mut follow = Follow::default();
    follow.on_event(&CONNECTED, USER_TAKE);
    follow.user_stopped();
    follow.on_event(&ObsEvent::Disconnected, IDLE);
    assert_eq!(follow.on_event(&ALREADY_RECORDING, IDLE), Some(FollowAction::Start));
}

#[test]
fn pressing_record_ends_the_hold() {
    let mut follow = Follow::default();
    follow.on_event(&STARTED, IDLE);
    follow.user_stopped();
    follow.user_started();
    follow.on_event(&ObsEvent::Disconnected, IDLE);
    assert_eq!(follow.on_event(&ALREADY_RECORDING, IDLE), Some(FollowAction::Start));
}
