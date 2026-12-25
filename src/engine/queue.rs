//! The chunks that wait for the encoder threads of a take. The chunks are shared, so that a second folder costs no
//! more memory than the first.

use std::collections::VecDeque;
use std::slice;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use super::destination::DestShared;
use super::lock;

/// What the pump sends to every encoder.
#[derive(Clone)]
pub(super) enum Work {
    /// Interleaved samples of all inputs.
    Audio(Arc<Vec<i32>>),
    /// `written` frames of silence stand for `reported` lost ones.
    Silence { reported: u64, written: u64 },
}

/// The queue of one encoder thread.
#[derive(Default)]
pub(super) struct Lane {
    state: Mutex<LaneState>,
    changed: Condvar,
}

#[derive(Default)]
struct LaneState {
    /// Each with its place in the take.
    waiting: VecDeque<(u64, Work)>,
    /// From this place on the other folder has the audio too, if it has any.
    elsewhere: Option<u64>,
    /// Nothing more comes.
    closed: bool,
    /// The encoder has ended.
    ended: bool,
}

impl Lane {
    fn push(&self, at: u64, work: Work) {
        let mut state = lock(&self.state);
        // An encoder that is gone is noticed by the control thread.
        if !state.ended {
            state.waiting.push_back((at, work));
            self.changed.notify_one();
        }
    }

    fn close(&self) {
        lock(&self.state).closed = true;
        self.changed.notify_one();
    }

    /// Forgets the newest chunks until only `count` wait, but none that the other folder does not have.
    fn keep(&self, count: usize) {
        let mut state = lock(&self.state);
        let Some(from) = state.elsewhere else { return };
        while state.waiting.len() > count && state.waiting.back().is_some_and(|(at, _)| *at >= from) {
            state.waiting.pop_back();
        }
    }

    pub fn waiting(&self) -> usize {
        lock(&self.state).waiting.len()
    }

    /// Forgets all that waits.
    pub fn clear(&self) {
        lock(&self.state).waiting.clear();
    }

    /// The encoder ended although more was to come.
    pub fn died(&self) -> bool {
        let state = lock(&self.state);
        state.ended && !state.closed
    }

    fn ended(&self) -> bool {
        lock(&self.state).ended
    }
}

/// The encoder's end of a lane.
pub(super) struct LaneEnd(pub Arc<Lane>);

impl LaneEnd {
    /// `Disconnected` when the lane is closed and empty.
    pub fn next(&self, limit: Duration) -> Result<Work, RecvTimeoutError> {
        let state = lock(&self.0.state);
        let (mut state, _) = (self.0.changed)
            .wait_timeout_while(state, limit, |state| state.waiting.is_empty() && !state.closed)
            .unwrap_or_else(PoisonError::into_inner);
        match state.waiting.pop_front() {
            Some((_, work)) => Ok(work),
            None if state.closed => Err(RecvTimeoutError::Disconnected),
            None => Err(RecvTimeoutError::Timeout),
        }
    }
}

impl Drop for LaneEnd {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.ended = true;
        state.waiting.clear();
    }
}

/// The way into one folder. Dropping it tells its encoders to finish their files.
pub(super) struct Outlet {
    pub shared: Arc<DestShared>,
    pub lanes: Vec<Arc<Lane>>,
    pub tracks: usize,
    /// The place in the take of the first piece that it got.
    pub begun: Option<u64>,
}

impl Outlet {
    fn has_room(&self, limit: usize) -> bool {
        self.lanes.iter().all(|lane| lane.waiting() < limit)
    }

    /// Something of it still reaches a file. The control thread takes one away that does not work.
    fn works(&self) -> bool {
        !self.shared.all_failed(self.tracks) && !self.lanes.iter().any(|lane| lane.ended())
    }

    /// Nothing more comes; `others` go on.
    fn leave_to(&self, others: &[Outlet]) {
        let from = others.iter().filter(|other| other.works()).filter_map(|other| other.begun).min();
        self.lanes.iter().for_each(|lane| lock(&lane.state).elsewhere = from);
    }
}

impl Drop for Outlet {
    fn drop(&mut self) {
        self.lanes.iter().for_each(|lane| lane.close());
    }
}

/// The folders that a take is written to. The control thread adds and removes them, the pump fills them.
pub(super) struct Outlets {
    /// `None` after the end of the take.
    open: Mutex<Option<Open>>,
    /// Chunks that may wait, here and in folders that were given up.
    limit: usize,
}

struct Open {
    outlets: Vec<Outlet>,
    /// Lanes that get nothing more but still hold audio.
    held: Vec<Arc<Lane>>,
}

impl Outlets {
    pub fn new(limit: usize, held: Vec<Arc<Lane>>) -> Self {
        Self { open: Mutex::new(Some(Open { outlets: Vec::new(), held })), limit }
    }

    pub fn add(&self, outlet: Outlet) {
        if let Some(open) = lock(&self.open).as_mut() {
            open.outlets.push(outlet);
        }
    }

    /// False for the last folder: it can only end with the take.
    pub fn remove(&self, shared: &Arc<DestShared>) -> bool {
        let mut open = lock(&self.open);
        let Some(open) = open.as_mut() else { return false };
        if !open.outlets.iter().any(|o| !Arc::ptr_eq(&o.shared, shared)) {
            return false;
        }
        if let Some(at) = open.outlets.iter().position(|o| Arc::ptr_eq(&o.shared, shared)) {
            let outlet = open.outlets.remove(at);
            outlet.leave_to(&open.outlets);
            open.held.extend(outlet.lanes.iter().cloned());
        }
        true
    }

    /// The pump waits for no folder any more.
    pub fn close(&self) {
        let Some(Open { outlets, .. }) = lock(&self.open).take() else { return };
        // One of the two may be left behind.
        if let [a, b] = &outlets[..] {
            a.leave_to(slice::from_ref(b));
            b.leave_to(slice::from_ref(a));
        }
    }

    /// Records that the last `frames` of the take were lost.
    pub fn cut_off(&self, frames: u64) {
        for outlet in lock(&self.open).iter().flat_map(|open| &open.outlets) {
            outlet.shared.cut_off(frames);
        }
    }

    /// Hands the same piece to every encoder, so that all tracks get exactly the same number of samples. `at` is its place
    /// in the take. A folder without room is given up when another one that works has room. False when none has: nothing was done.
    pub fn send(&self, work: &Work, at: u64, frames: u64) -> bool {
        let mut open = lock(&self.open);
        let Some(Open { outlets, held }) = open.as_mut() else { return true };
        // One that has failed takes everything at once and keeps nothing.
        let any_works = outlets.iter().any(Outlet::works);
        if !outlets.iter().any(|outlet| outlet.has_room(self.limit) && (!any_works || outlet.works())) {
            return false;
        }
        let full: Vec<Outlet> = outlets.extract_if(.., |outlet| !outlet.has_room(self.limit)).collect();
        let mut most = 0;
        for outlet in &mut *outlets {
            if outlet.begun.is_none() && at > 0 {
                outlet.shared.begins_at(at);
            }
            outlet.begun.get_or_insert(at);
            for lane in &outlet.lanes {
                lane.push(at, work.clone());
                most = most.max(lane.waiting());
            }
            outlet.shared.count(work, frames);
        }
        for outlet in full {
            outlet.shared.give_up();
            outlet.leave_to(outlets);
            held.extend(outlet.lanes.iter().cloned());
        }
        held.retain(|lane| !lane.ended());
        held.iter().for_each(|lane| lane.keep(self.limit.saturating_sub(most)));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outlet() -> (Outlet, LaneEnd) {
        let lane = Arc::new(Lane::default());
        let shared = Arc::new(DestShared::new(None, 48_000));
        (Outlet { shared, lanes: vec![lane.clone()], tracks: 1, begun: None }, LaneEnd(lane))
    }

    fn send(outlets: &Outlets, n: u64) -> bool {
        outlets.send(&Work::Audio(Arc::new(vec![n as i32])), n, 1)
    }

    fn next(end: &LaneEnd) -> Option<i32> {
        match end.next(Duration::ZERO) {
            Ok(Work::Audio(chunk)) => Some(chunk[0]),
            _ => None,
        }
    }

    #[test]
    fn a_full_folder_is_given_up_only_when_another_one_has_room() {
        let outlets = Outlets::new(3, Vec::new());
        let ((a, a_end), (b, b_end)) = (outlet(), outlet());
        let (a_shared, b_shared) = (a.shared.clone(), b.shared.clone());
        outlets.add(a);
        outlets.add(b);
        assert!((0..3).all(|n| send(&outlets, n)));
        assert!(!send(&outlets, 3), "both are full");
        assert!(!a_shared.given_up() && !b_shared.given_up());
        assert_eq!(next(&b_end), Some(0));
        assert!(send(&outlets, 3));
        assert!(a_shared.given_up() && !b_shared.given_up());
        assert!(!send(&outlets, 4), "the last one is waited for");
        assert!(!outlets.remove(&b_shared), "and never removed");
        assert_eq!([(); 4].map(|()| next(&b_end)), [Some(1), Some(2), Some(3), None]);
        assert_eq!(next(&a_end), None, "the memory went to the folder that needs it");
        assert!(matches!(a_end.next(Duration::ZERO), Err(RecvTimeoutError::Disconnected)));
    }

    #[test]
    fn what_waits_in_a_folder_that_was_given_up_counts_as_waiting() {
        let outlets = Outlets::new(10, Vec::new());
        let ((a, a_end), (b, b_end)) = (outlet(), outlet());
        outlets.add(a);
        outlets.add(b);
        for n in 0..11 {
            assert!(send(&outlets, n));
            assert_eq!(next(&b_end), Some(n as i32));
        }
        for waiting in 1..=10 {
            assert!(a_end.0.waiting() + b_end.0.waiting() <= 10);
            assert!(send(&outlets, 10 + waiting));
        }
        assert_eq!((a_end.0.waiting(), b_end.0.waiting()), (0, 10));
    }

    #[test]
    fn only_what_the_other_folder_has_is_dropped() {
        // The first folder still has two chunks in memory when the second one comes, and is then left behind.
        for way in ["it is full", "it has failed", "the take ended"] {
            let mut outlets = Outlets::new(3, Vec::new());
            let ((a, a_end), (b, b_end), (next_take, _end)) = (outlet(), outlet(), outlet());
            let (a_shared, held) = (a.shared.clone(), a.lanes.clone());
            outlets.add(a);
            assert!(send(&outlets, 0) && send(&outlets, 1));
            outlets.add(b);
            assert!(send(&outlets, 2));
            assert_eq!(next(&b_end), Some(2));
            match way {
                "it is full" => {}
                "it has failed" => assert!(outlets.remove(&a_shared)),
                _ => {
                    outlets.close();
                    outlets = Outlets::new(3, held);
                    outlets.add(next_take);
                }
            }
            assert!((3..6).all(|n| send(&outlets, n)));
            assert_eq!([(); 3].map(|()| next(&a_end)), [Some(0), Some(1), None], "{way}");
        }
    }

    #[test]
    fn a_full_folder_is_not_given_up_for_one_that_has_failed() {
        for dies in [true, false] {
            let outlets = Outlets::new(1, Vec::new());
            let ((a, a_end), (b, b_end)) = (outlet(), outlet());
            let (a_shared, b_shared) = (a.shared.clone(), b.shared.clone());
            outlets.add(a);
            outlets.add(b);
            assert!(send(&outlets, 0));
            assert_eq!(next(&b_end), Some(0));
            if dies {
                drop(b_end);
            } else {
                b_shared.fail("01.mp3", "the disk is gone");
            }
            assert!(!send(&outlets, 1) && !a_shared.given_up());
            assert_eq!(next(&a_end), Some(0));
            assert!(send(&outlets, 1));
        }
    }

    #[test]
    fn an_encoder_that_died_does_not_look_like_a_full_folder() {
        let outlets = Outlets::new(2, Vec::new());
        let (a, end) = outlet();
        outlets.add(a);
        assert!(send(&outlets, 0) && send(&outlets, 1) && !send(&outlets, 2));
        let lane = end.0.clone();
        drop(end);
        assert!(lane.died());
        assert!((2..9).all(|n| send(&outlets, n)));
    }

    #[test]
    fn a_folder_that_comes_after_the_end_is_closed() {
        let outlets = Outlets::new(2, Vec::new());
        outlets.close();
        let (a, end) = outlet();
        outlets.add(a);
        assert!(matches!(end.next(Duration::ZERO), Err(RecvTimeoutError::Disconnected)));
        assert!(!end.0.died());
    }
}
