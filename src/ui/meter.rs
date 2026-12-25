//! What one meter shows: level with a slow fall, peak hold, the clip mark, and whether anything was ever heard.

use std::time::{Duration, Instant};

/// Bottom of the meter, in dB below full scale.
pub(super) const FLOOR: f32 = -60.0;
/// The highest 24-bit sample is a little below 1.0.
const CLIP: f32 = 0.999;
/// -120 dBFS. A channel that the mixer does not send is all zeros; a connected input has noise above this.
const SILENCE: f32 = 1e-6;
const FALL_DB_PER_SECOND: f32 = 30.0;
const HOLD: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone)]
pub(super) struct Meter {
    pub level: f32,
    pub hold: f32,
    /// Stays until the user clicks it.
    pub clipped: bool,
    /// When it last had a signal, in this take.
    heard_at: Option<Instant>,
    held_at: Option<Instant>,
    updated: Option<Instant>,
}

impl Default for Meter {
    fn default() -> Self {
        Self { level: FLOOR, hold: FLOOR, clipped: false, heard_at: None, held_at: None, updated: None }
    }
}

impl Meter {
    /// `peak` is linear and the highest since the last call.
    pub fn update(&mut self, peak: f32, now: Instant) {
        let fall = self.updated.map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32()) * FALL_DB_PER_SECOND;
        self.updated = Some(now);
        let db = (20.0 * peak.log10()).max(FLOOR);
        self.level = db.max(self.level - fall).clamp(FLOOR, 0.0);
        if db >= self.hold {
            self.hold = db.min(0.0);
            self.held_at = Some(now);
        } else if self.held_at.is_none_or(|t| now.saturating_duration_since(t) > HOLD) {
            self.hold = (self.hold - fall).max(self.level);
        }
        self.clipped |= peak >= CLIP;
        if peak > SILENCE {
            self.heard_at = Some(now);
        }
    }

    pub fn start_of_take(&mut self) {
        self.heard_at = None;
    }

    /// Nothing but silence since `start_of_take`.
    pub fn silent(&self) -> bool {
        self.heard_at.is_none()
    }

    /// How long a channel that had a signal in this take has had none at all.
    pub fn quiet_for(&self, now: Instant) -> Option<Duration> {
        self.heard_at.map(|t| now.saturating_duration_since(t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_falls_slowly_and_the_peak_is_held() {
        let start = Instant::now();
        let mut m = Meter::default();
        m.update(0.5, start);
        assert!((m.level + 6.02).abs() < 0.01);
        m.update(0.0, start + Duration::from_secs(1));
        assert!((m.level + 36.02).abs() < 0.01);
        assert!((m.hold + 6.02).abs() < 0.01, "held for {HOLD:?}");
        m.update(0.0, start + Duration::from_secs(2));
        assert!(m.hold < -30.0);
        m.update(0.0, start + Duration::from_secs(60));
        assert_eq!((m.level, m.hold), (FLOOR, FLOOR));
    }

    #[test]
    fn clip_is_latched_at_the_highest_24_bit_sample() {
        let now = Instant::now();
        let mut m = Meter::default();
        m.update(0.99, now);
        assert!(!m.clipped);
        m.update(0x7FFF_FF00 as f32 / 2_147_483_648.0, now);
        m.update(0.0, now);
        assert!(m.clipped);
    }

    #[test]
    fn only_a_dead_channel_is_silent() {
        let now = Instant::now();
        let mut m = Meter::default();
        m.update(0.0, now);
        assert!(m.silent());
        m.update(0.000_02, now);
        assert!(!m.silent(), "noise of a preamp at -94 dBFS is a live channel");
        m.start_of_take();
        assert!(m.silent());
    }
}
