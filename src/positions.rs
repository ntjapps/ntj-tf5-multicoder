//! Finds lost audio from the driver's sample position and the clock of the computer, for ASIO and Core Audio. Pure
//! arithmetic in frames, called from the audio callback: no allocation, lock or panic.
//!
//! The *lag* of a block is the clock minus all audio counted so far, silence included. A callback may come late but
//! never before its audio exists, so the smallest lag over a while says how count and clock stand to each other. A
//! jump that would push the lag clearly below it is not lost audio. A smallest lag that has grown means that audio is
//! missing which no position told of.

/// The sample position is believed after so many blocks in a row that followed each other exactly. A driver that counts
/// in its own way never gets there, and no silence is put into good audio because of it.
const TRUST: u32 = 3;
/// A longer jump of the position is not lost audio but a driver that restarted its count: with no callback for so
/// long, the engine has opened the driver again long before.
const MAX_GAP_SECONDS: u64 = 60;
/// One trouble is reported once: what follows within this time waits, and is then reported together.
const QUIET_SECONDS: u64 = 10;

/// What differs between the systems whose positions are looked at.
#[derive(Debug, Clone, Copy)]
pub struct Rules {
    /// A position that is off by so many frames is still exact.
    pub inexact: u64,
    /// Audio is lost by whole buffers: a jump of less than half of one is a counter that is not exact.
    pub whole_buffers: bool,
    /// After so many exact blocks the count is known to be good, and any leap in it means something.
    pub proven: u32,
    /// A jump is disproved when the audio would have come too early by more than so many blocks, and by more than this
    /// part of a second.
    pub early: (u64, u64),
    /// How far the clocks of the device and the computer may drift apart, in millionths. Slow losses below it are not
    /// noticed.
    pub drift: u64,
}

impl Rules {
    pub const ASIO: Self = Self {
        inexact: 0,
        whole_buffers: true,
        // A second or two.
        proven: 100,
        early: BEHIND,
        // Real clocks stay below 200 together.
        drift: 300,
    };
}

/// Room for callbacks that jitter and for a driver that fills its own buffers anew: four blocks or 50 ms.
const BEHIND: (u64, u64) = (4, 20);

/// What is to be done before a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Before {
    /// It follows the last one, or the count is not to be trusted.
    Nothing,
    /// So much audio is missing.
    Lost(u64),
    /// The count was good until now, or audio is missing by the clock. How much cannot be told.
    Unknown,
}

pub struct Positions {
    rules: Rules,
    /// Frames in a second.
    rate: u64,
    /// Blocks that followed each other exactly, except for losses that were believed.
    exact: u32,
    /// Position of the next block if nothing is lost.
    expected: u64,
    /// Frames of all blocks, and of the silence for the lost ones.
    counted: u64,
    /// Blocks until the lag means something. A driver may call from inside `start`, long before its device runs.
    settling: u32,
    /// The smallest lag, as far as it is known. `None` before the first block and after a leap.
    floor: Option<i64>,
    /// Silence was added since `floor` was measured. If it was wrong it lowers the lag, so `floor` no longer follows.
    filled: bool,
    /// Clock at the first block of the present window of a second.
    window: Option<u64>,
    /// The smallest lag in this window.
    lowest: i64,
    /// Something is to be reported, not before `quiet_until`.
    owed: bool,
    quiet_until: u64,
}

impl Positions {
    /// For ASIO.
    pub fn new(sample_rate: u32) -> Self {
        Self::with_rules(sample_rate, Rules::ASIO)
    }

    pub fn with_rules(sample_rate: u32, rules: Rules) -> Self {
        Self {
            rules,
            rate: u64::from(sample_rate),
            exact: 0,
            expected: 0,
            counted: 0,
            settling: TRUST,
            floor: None,
            filled: false,
            window: None,
            lowest: i64::MAX,
            owed: false,
            quiet_until: 0,
        }
    }

    /// What is missing before the block at `position`. `clock` is the time in frames, from any start.
    pub fn before(&mut self, position: Option<u64>, frames: u64, clock: u64) -> Before {
        let slack = |(blocks, part): (u64, u64)| (blocks * frames).max(self.rate / part) as i64;
        let (early, behind) = (slack(self.rules.early), slack(BEHIND));
        self.counted = self.counted.wrapping_add(frames);
        let mut lag = clock.wrapping_sub(self.counted) as i64;
        let found = self.compare(position, frames, lag, early);
        match found {
            Before::Nothing => {}
            Before::Lost(gap) => {
                self.counted = self.counted.wrapping_add(gap);
                lag = lag.wrapping_sub(gap as i64);
                self.filled = true;
            }
            Before::Unknown => self.owed = true,
        }
        self.follow(lag, clock, early, behind);
        if let Before::Lost(_) = found {
            return found;
        }
        if self.owed && clock >= self.quiet_until {
            self.owed = false;
            self.quiet_until = clock.saturating_add(QUIET_SECONDS * self.rate);
            return Before::Unknown;
        }
        Before::Nothing
    }

    /// Compares the position with the end of the last block. `lag` is what it is if nothing is missing.
    fn compare(&mut self, position: Option<u64>, frames: u64, lag: i64, early: i64) -> Before {
        let Some(position) = position else {
            // No position for this block: take it that it follows the last one.
            self.expected = self.expected.wrapping_add(frames);
            return Before::Nothing;
        };
        let jump = position.wrapping_sub(self.expected);
        self.expected = position.wrapping_add(frames);
        if (jump as i64).unsigned_abs() <= self.rules.inexact {
            self.exact = self.exact.saturating_add(1);
            return Before::Nothing;
        }
        let long_enough = !self.rules.whole_buffers || jump >= frames.div_ceil(2);
        let possible = long_enough && jump <= MAX_GAP_SECONDS * self.rate;
        if possible && self.exact >= TRUST {
            // Only too early disproves it. A callback may come as late as it likes.
            if self.floor.is_none_or(|floor| lag.wrapping_sub(jump as i64) >= floor.wrapping_sub(early)) {
                return Before::Lost(jump);
            }
            self.exact = 0;
            return Before::Unknown;
        }
        let proven = self.exact >= self.rules.proven;
        self.exact = 0;
        if !proven {
            return Before::Nothing;
        }
        // Should audio be missing here, that is said now and not once more by the clock: measure from here on.
        self.floor = None;
        self.window = None;
        Before::Unknown
    }

    /// Keeps `floor` true, and notices when the audio falls behind the clock for good.
    fn follow(&mut self, lag: i64, clock: u64, early: i64, behind: i64) {
        if self.settling > 0 {
            self.settling -= 1;
            self.floor = Some(lag);
            return;
        }
        let mut floor = *self.floor.get_or_insert_with(|| {
            self.filled = false;
            lag
        });
        // The first callbacks may all have been late. After silence was added only a large difference says so.
        if lag < floor && (!self.filled || lag < floor.wrapping_sub(early)) {
            floor = lag;
        }
        // The window begins with a block, so that a pause is never a window of its own: callbacks that were held up
        // have this second to catch up.
        let begin = *self.window.get_or_insert_with(|| {
            self.lowest = i64::MAX;
            clock
        });
        self.lowest = self.lowest.min(lag);
        let time = clock.saturating_sub(begin);
        if time >= self.rate {
            self.window = None;
            if self.lowest > floor.wrapping_add(behind) {
                self.owed = true;
                self.filled = false;
                floor = self.lowest;
            } else {
                let drift = (time.saturating_mul(self.rules.drift) / 1_000_000) as i64;
                floor = self.lowest.clamp(floor.saturating_sub(drift), floor.saturating_add(drift));
            }
        }
        self.floor = Some(floor);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u64 = 48_000;
    const BLOCK: u64 = 512;

    /// A driver and its clocks.
    struct Rig {
        tracker: Positions,
        /// Time on the computer's clock when the next block is due, in frames.
        time: f64,
        /// The computer's clock runs so much faster than the mixer's.
        speed: f64,
        position: u64,
        found: Vec<Before>,
    }

    impl Rig {
        fn new() -> Self {
            let tracker = Positions::new(RATE as u32);
            Self { tracker, time: 3000.0, speed: 1.0, position: 1000, found: Vec::new() }
        }

        /// One block at `position`, whose callback comes `late` frames after it could.
        fn block(&mut self, position: Option<u64>, late: u64) -> Before {
            self.time += BLOCK as f64 * self.speed;
            let found = self.tracker.before(position, BLOCK, self.time as u64 + late);
            self.position = position.unwrap_or(self.position) + BLOCK;
            if found != Before::Nothing {
                self.found.push(found);
            }
            found
        }

        /// `count` good blocks with some jitter.
        fn run(&mut self, count: u64) -> &mut Self {
            for n in 0..count {
                self.block(Some(self.position), (n * 7919) % 300);
            }
            self
        }

        fn seconds(&mut self, seconds: u64) -> &mut Self {
            self.run(seconds * RATE / BLOCK)
        }

        /// Audio is lost while time passes, and the position tells of it.
        fn lose(&mut self, frames: u64, late: u64) {
            self.time += frames as f64 * self.speed;
            assert_eq!(self.block(Some(self.position + frames), late), Before::Lost(frames));
        }

        fn silence(&self) -> u64 {
            self.found.iter().map(|before| if let Before::Lost(frames) = before { *frames } else { 0 }).sum()
        }

        fn reports(&self) -> usize {
            self.found.iter().filter(|before| **before == Before::Unknown).count()
        }
    }

    #[test]
    fn a_loss_is_measured_exactly_however_long_and_however_late() {
        for frames in [BLOCK / 2, BLOCK, 777, 4800, 2 * RATE, 60 * RATE] {
            for late in [0, 300, 5000, 2 * RATE] {
                for before in [4, 10, 200, 10_000] {
                    let mut rig = Rig::new();
                    rig.run(before).lose(frames, late);
                    rig.seconds(30);
                    assert_eq!(rig.found, [Before::Lost(frames)], "{frames} frames, {late} late, after {before}");
                }
            }
        }
    }

    #[test]
    fn a_loss_after_late_first_callbacks_is_measured() {
        let mut rig = Rig::new();
        for _ in 0..4 {
            rig.block(Some(rig.position), 2000);
        }
        rig.lose(4800, 0);
        rig.seconds(30);
        assert_eq!(rig.found, [Before::Lost(4800)]);
    }

    #[test]
    fn many_losses_in_a_row_are_all_measured() {
        for before in [4, 200] {
            let mut rig = Rig::new();
            rig.run(before);
            for n in 0..5000 {
                rig.lose(BLOCK * (1 + n % 3), (n * 7919) % 300);
            }
            rig.seconds(30);
            assert_eq!((rig.found.len(), rig.reports()), (5000, 0));
        }
    }

    #[test]
    fn a_leap_that_the_clock_disproves_adds_no_silence_and_is_reported_once() {
        for leap in [4800, RATE, 30 * RATE, 61 * RATE, 1 << 40] {
            for before in [101, 10_000] {
                let mut rig = Rig::new();
                rig.run(before).position += leap;
                rig.run(1);
                assert_eq!(rig.found, [Before::Unknown], "reported at once: {leap} after {before}");
                rig.seconds(30);
                assert_eq!(rig.found, [Before::Unknown], "{leap} after {before}");
                // The count is good again.
                rig.lose(4800, 0);
            }
        }
    }

    #[test]
    fn a_leap_in_the_first_blocks_adds_no_silence_either() {
        let mut rig = Rig::new();
        rig.run(4).position += 30 * RATE;
        rig.seconds(30);
        assert_eq!((rig.silence(), rig.reports()), (0, 1));
        // Not enough blocks to trust the count at all: nothing to report.
        let mut rig = Rig::new();
        rig.run(3).position += 5000;
        rig.seconds(30);
        assert_eq!(rig.found, []);
    }

    #[test]
    fn small_false_leaps_do_not_add_up() {
        let mut rig = Rig::new();
        rig.seconds(5);
        for _ in 0..200 {
            rig.position += 2 * BLOCK;
            rig.seconds(1);
        }
        assert!(rig.silence() < RATE / 2, "{}", rig.silence());
    }

    #[test]
    fn a_count_that_starts_again_is_reported_once() {
        for lost in [0, RATE] {
            let mut rig = Rig::new();
            rig.seconds(60).position = 0;
            rig.time += lost as f64;
            rig.seconds(60);
            assert_eq!(rig.found, [Before::Unknown], "{lost}");
        }
    }

    #[test]
    fn a_count_that_goes_twice_as_fast_from_now_on_adds_almost_nothing() {
        let mut rig = Rig::new();
        rig.seconds(5);
        for _ in 0..5000 {
            rig.block(Some(rig.position + BLOCK), 0);
        }
        assert!(rig.silence() <= RATE / 20 + BLOCK, "{}", rig.silence());
        assert_eq!(rig.reports(), 1);
    }

    #[test]
    fn a_counter_that_is_not_exact_never_puts_silence_into_good_audio() {
        let mut rig = Rig::new();
        for n in 0..5000 {
            rig.block(Some(n * 2 * BLOCK), 0);
        }
        assert_eq!(rig.found, []);
        let mut rig = Rig::new();
        for n in 0..5000 {
            rig.block(Some(n * BLOCK + (n % 3) * 7), 0);
        }
        assert_eq!(rig.found, []);
    }

    #[test]
    fn a_loss_that_the_position_does_not_tell_of_is_reported_once() {
        for lost in [4800, 72_000] {
            for positions in [true, false] {
                for before in [3, 500, 10_000] {
                    let mut rig = Rig::new();
                    let go = |rig: &mut Rig, blocks: u64| {
                        for n in 0..blocks {
                            rig.block(positions.then_some(rig.position), (n * 7919) % 300);
                        }
                    };
                    go(&mut rig, before);
                    rig.time += lost as f64;
                    go(&mut rig, 3 * RATE / BLOCK);
                    assert_eq!(rig.found, [Before::Unknown], "within 3 s: {lost}, {positions}, after {before}");
                    go(&mut rig, 60 * RATE / BLOCK);
                    assert_eq!(rig.found, [Before::Unknown], "only once: {lost}, {positions}, after {before}");
                }
            }
        }
    }

    #[test]
    fn a_later_loss_is_reported_again_but_not_all_the_time() {
        let mut rig = Rig::new();
        for _ in 0..10 {
            rig.seconds(60).time += 48_000.0;
        }
        rig.seconds(60);
        assert_eq!(rig.found, [Before::Unknown; 10]);
        // One soon after the other: said when the quiet time is over.
        let mut rig = Rig::new();
        rig.seconds(5).time += 48_000.0;
        rig.seconds(3).time += 48_000.0;
        rig.seconds(4);
        assert_eq!(rig.reports(), 1);
        rig.seconds(10);
        assert_eq!(rig.reports(), 2);
        // A device that runs at another rate than it says.
        let mut rig = Rig::new();
        rig.speed = 48_000.0 / 44_100.0;
        rig.seconds(600);
        assert!((50..=66).contains(&rig.reports()), "{}", rig.reports());
    }

    #[test]
    fn small_losses_that_go_on_are_noticed() {
        let mut rig = Rig::new();
        for _ in 0..60 {
            rig.seconds(2).time += BLOCK as f64;
        }
        assert!(rig.reports() > 0);
        assert_eq!(rig.silence(), 0);
    }

    #[test]
    fn hours_of_drift_are_not_a_loss() {
        for speed in [1.0 + 200e-6, 1.0 - 200e-6] {
            let mut rig = Rig::new();
            rig.speed = speed;
            for _ in 0..12 {
                rig.seconds(1800).lose(777, 0);
            }
            assert_eq!((rig.found.len(), rig.reports()), (12, 0), "{speed}");
        }
    }

    #[test]
    fn callbacks_that_were_held_up_and_catch_up_are_not_a_loss() {
        // At every place of the one-second window, and right after the start.
        for before in (1..200).chain([5000]) {
            let mut rig = Rig::new();
            rig.run(before);
            let mut late = 72_000;
            while late > 0 {
                rig.block(Some(rig.position), late);
                late = late.saturating_sub(BLOCK * 9 / 10 + 460);
            }
            rig.seconds(30);
            assert_eq!(rig.found, [], "after {before}");
        }
    }

    #[test]
    fn a_block_without_a_position_is_taken_to_follow_the_last_one() {
        let mut rig = Rig::new();
        rig.run(10).block(None, 0);
        rig.run(1);
        assert_eq!(rig.found, []);
        rig.block(None, 0);
        rig.lose(600, 0);
    }

    #[test]
    fn a_device_that_begins_after_the_first_callbacks_is_not_a_loss() {
        // Drivers may call once or twice from inside `start`, long before the device runs.
        for early in [1, 2] {
            let mut rig = Rig::new();
            rig.run(early).time += 10_000.0;
            rig.seconds(30).lose(4800, 0);
            assert_eq!(rig.found, [Before::Lost(4800)], "{early}");
        }
    }

    #[test]
    fn large_and_strange_numbers_do_no_harm() {
        for frames in [0, 1, 1 << 16] {
            let mut tracker = Positions::new(RATE as u32);
            let mut state = 1_u64;
            for _ in 0..10_000 {
                state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                tracker.before(Some(state), frames, state.rotate_left(17));
                tracker.before(Some(u64::MAX), frames, u64::MAX);
                tracker.before(Some(0), frames, 0);
            }
        }
    }
}
