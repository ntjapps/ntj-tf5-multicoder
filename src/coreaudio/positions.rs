//! Finds lost audio from the sample time of Core Audio, by the arithmetic of `crate::positions`.
//!
//! The HAL reads the input out of a ring that is addressed by the sample time, so a jump forward is audio that was
//! skipped, and its length is exact. It need not be a whole buffer. A device that counts in its own way must still not
//! put silence into good audio, so a jump must also agree with the clock of the computer. A late block often comes just
//! before the jump that it caused, so being late never means anything by itself: only audio that stays behind the
//! clock for a whole second is missing.

pub(super) use crate::positions::Before;
use crate::positions::{self, Rules};

const RULES: Rules = Rules {
    // Aggregate devices count in fractions, and rounding may give one frame more or less.
    inexact: 1,
    whole_buffers: false,
    // The count is the address of the audio: a leap means something as soon as the count is believed at all.
    proven: 3,
    // Two blocks or, with small blocks, 20 ms for the scheduling of the system.
    early: (2, 50),
    // Any device can be opened here, also one with a clock that is wrong by a thousandth.
    drift: 1500,
};

pub(super) struct Positions(positions::Positions);

impl Positions {
    pub fn new(rate: u32) -> Self {
        Self(positions::Positions::with_rules(rate, RULES))
    }

    /// What is missing before the block of `frames` at `position`. `clock` is the time in frames, from any start.
    pub fn before(&mut self, position: Option<f64>, frames: u64, clock: u64) -> Before {
        // A count may begin below zero. Only differences matter, and those are right in `u64` too.
        let position = position.filter(|position| position.is_finite()).map(|position| position.round() as i64 as u64);
        self.0.before(position, frames, clock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: u64 = 1024;

    /// A count that began at `start` and was good for ten blocks.
    fn good(start: i64) -> (Positions, i64, u64) {
        let mut positions = Positions::new(48_000);
        for n in 0..10 {
            let position = start + n * BLOCK as i64;
            assert_eq!(positions.before(Some(position as f64), BLOCK, n as u64 * BLOCK), Before::Nothing);
        }
        (positions, start + 10 * BLOCK as i64, 10 * BLOCK)
    }

    #[test]
    fn a_count_may_begin_anywhere() {
        for start in [0, 12_345_678_901, -5000] {
            good(start);
        }
    }

    #[test]
    fn a_loss_is_measured_to_the_frame() {
        for lost in [2, 300, 1024, 5000, 48_000] {
            let (mut positions, at, clock) = good(700);
            let before = positions.before(Some((at + lost) as f64), BLOCK, clock + lost as u64);
            assert_eq!(before, Before::Lost(lost as u64));
            let next = at + lost + BLOCK as i64;
            assert_eq!(positions.before(Some(next as f64), BLOCK, clock + lost as u64 + BLOCK), Before::Nothing);
        }
    }

    #[test]
    fn a_late_callback_does_not_hide_a_loss() {
        let (mut positions, at, clock) = good(0);
        let late = clock + 1024 + 1500;
        assert_eq!(positions.before(Some((at + 1024) as f64), BLOCK, late), Before::Lost(1024));
        // Small blocks are late by many blocks.
        let mut positions = Positions::new(48_000);
        for n in 0..10_u64 {
            positions.before(Some((n * 64) as f64), 64, n * 64);
        }
        assert_eq!(positions.before(Some(704.0), 64, 640 + 64 + 500), Before::Lost(64));
    }

    #[test]
    fn a_loss_after_a_late_callback_is_measured() {
        // The thread wakes late and still gets the block that was due; the next one shows what was skipped meanwhile.
        for late in [1500, 5000, 48_000] {
            let (mut positions, at, clock) = good(0);
            assert_eq!(positions.before(Some(at as f64), BLOCK, clock + late), Before::Nothing);
            let (at, clock) = (at + (BLOCK + late) as i64, clock + BLOCK + late);
            assert_eq!(positions.before(Some(at as f64), BLOCK, clock), Before::Lost(late), "{late}");
        }
    }

    #[test]
    fn a_device_with_a_slightly_wrong_clock_is_still_measured_after_hours() {
        for speed in [0.999, 1.001] {
            let mut positions = Positions::new(48_000);
            let clock = |frame: u64| (frame as f64 * speed) as u64;
            let blocks = 500_000;
            for n in 0..blocks {
                assert_eq!(positions.before(Some((n * BLOCK) as f64), BLOCK, clock(n * BLOCK)), Before::Nothing);
            }
            let at = (blocks + 2) * BLOCK;
            assert_eq!(positions.before(Some(at as f64), BLOCK, clock(at)), Before::Lost(2 * BLOCK));
        }
    }

    #[test]
    fn many_losses_in_a_row_are_believed_while_they_agree_with_the_clock() {
        let (mut positions, mut at, mut clock) = good(0);
        for _ in 0..50 {
            (at, clock) = (at + 1024, clock + 1024);
            assert_eq!(positions.before(Some(at as f64), BLOCK, clock), Before::Lost(1024));
            (at, clock) = (at + 1024, clock + 1024);
        }
    }

    #[test]
    fn a_leap_against_the_clock_adds_no_silence_and_is_told_once() {
        for leap in [1_000_000, -1_000_000, -512] {
            let (mut positions, at, clock) = good(0);
            assert_eq!(positions.before(Some((at + leap) as f64), BLOCK, clock), Before::Unknown, "{leap}");
            for n in 1..5_u64 {
                let next = at + leap + (n * BLOCK) as i64;
                assert_eq!(positions.before(Some(next as f64), BLOCK, clock + n * BLOCK), Before::Nothing);
            }
        }
    }

    #[test]
    fn a_count_in_another_unit_is_not_believed() {
        let silence = |positions: &mut Positions, at: i64, clock: u64| -> u64 {
            (0..50)
                .map(|n| match positions.before(Some((at + n * 2048) as f64), BLOCK, clock + n as u64 * BLOCK) {
                    Before::Lost(frames) => frames,
                    _ => 0,
                })
                .sum()
        };
        assert_eq!(silence(&mut Positions::new(48_000), 0, 0), 0);
        let (mut positions, at, clock) = good(0);
        assert!(silence(&mut positions, at, clock) <= 2 * BLOCK);
    }

    #[test]
    fn fractions_and_missing_positions_are_not_losses() {
        let mut positions = Positions::new(48_000);
        for n in 0..1000_u64 {
            let position = (n % 7 != 3).then_some(n as f64 * 1024.0005);
            assert_eq!(positions.before(position, BLOCK, n * BLOCK), Before::Nothing);
        }
        assert_eq!(positions.before(Some(f64::NAN), BLOCK, 0), Before::Nothing);
        for odd in [f64::MAX, f64::MIN, f64::INFINITY] {
            positions.before(Some(odd), BLOCK, u64::MAX);
        }
    }

    const RATE: u64 = 48_000;

    /// A device whose sample time tells nothing of audio that it lost by itself.
    struct Device {
        positions: Positions,
        block: u64,
        /// The computer's clock runs so much faster than the device's.
        speed: f64,
        /// Time on the computer's clock, in frames.
        time: f64,
        sample_time: f64,
        found: Vec<Before>,
    }

    impl Device {
        fn new(block: u64, speed: f64) -> Self {
            let positions = Positions::new(RATE as u32);
            Self { positions, block, speed, time: 3000.0, sample_time: -700.3, found: Vec::new() }
        }

        /// One block whose callback comes `late` frames after it could.
        fn call(&mut self, late: u64) {
            self.time += self.block as f64 * self.speed;
            match self.positions.before(Some(self.sample_time), self.block, self.time as u64 + late) {
                Before::Nothing => {}
                found => self.found.push(found),
            }
            // Fractions, as aggregate devices have them.
            self.sample_time += self.block as f64 + 0.0004;
        }

        /// Good blocks, some of them late.
        fn seconds(&mut self, seconds: u64) {
            for n in 0..seconds * RATE / self.block {
                self.call(if n % 97 == 5 { 3 * self.block / 2 } else { (n * 7919) % 300 });
            }
        }

        /// The system skips audio while the thread sleeps: the block that was due comes late, then the time jumps.
        fn skip(&mut self, frames: u64) {
            self.call(frames);
            self.time += frames as f64 * self.speed;
            self.sample_time += frames as f64;
        }
    }

    #[test]
    fn a_loss_without_a_jump_is_told_once() {
        for block in [64, 512, 1024, 4096] {
            for lost in [4 * block + 4800, RATE, 10 * RATE] {
                for before in [1, 60, 3600] {
                    let mut device = Device::new(block, 1.0);
                    device.seconds(before);
                    device.time += lost as f64;
                    device.seconds(3);
                    assert_eq!(device.found, [Before::Unknown], "within 3 s: {block}, {lost} after {before} s");
                    device.seconds(60);
                    assert_eq!(device.found, [Before::Unknown], "only once: {block}, {lost} after {before} s");
                    // Jumps are still measured.
                    device.skip(300);
                    device.seconds(3);
                    assert_eq!(device.found[1..], [Before::Lost(300)], "{block}, {lost} after {before} s");
                }
            }
        }
    }

    #[test]
    fn a_loss_without_a_jump_is_told_without_sample_times_too() {
        let mut positions = Positions::new(RATE as u32);
        let mut found = Vec::new();
        for n in 0..1000 {
            let lost = if n < 500 { 0 } else { 9600 };
            found.push(positions.before(None, BLOCK, n * BLOCK + lost));
        }
        assert_eq!(found.iter().filter(|before| **before == Before::Unknown).count(), 1);
        assert!(!found.iter().any(|before| matches!(before, Before::Lost(_))));
    }

    #[test]
    fn hours_of_drift_and_late_callbacks_are_not_a_loss() {
        for (block, speed) in [(128, 1.0002), (512, 0.9998), (512, 1.001), (1024, 0.999), (4096, 1.0002)] {
            let mut device = Device::new(block, speed);
            for minute in 0..4 * 60 {
                device.seconds(60);
                // Held up for up to 1.5 s, then all blocks at once.
                let mut late = 300 * minute;
                while late > 0 {
                    device.call(late);
                    late = late.saturating_sub(block * 9 / 10);
                }
            }
            assert_eq!(device.found, [], "{block}, {speed}");
        }
    }

    #[test]
    fn a_late_block_before_its_jump_is_only_the_jump() {
        // At every place of the one-second window of the comparison with the clock.
        for lost in [2, 300, 5000, 72_000] {
            let mut device = Device::new(512, 1.0002);
            for n in 0..200 {
                device.seconds(5);
                (0..n % 100).for_each(|_| device.call(0));
                device.skip(lost);
            }
            device.seconds(30);
            // Rounding may move one frame.
            let exact = |before: &Before| matches!(before, Before::Lost(frames) if frames.abs_diff(lost) <= 1);
            assert!(device.found.len() == 200 && device.found.iter().all(exact), "{lost}: {:?}", device.found);
        }
    }
}
