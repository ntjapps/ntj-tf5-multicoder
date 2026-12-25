//! Compares the frames a device has counted with the clock: how much was lost when it had to be started again, and
//! whether audio went missing, or the rate changed, without a word.
//!
//! The lag is the clock, in frames, minus the count. A thread that looks late only makes it larger, so the least lag
//! of about a second is a good measure. Nothing older is used: the clock of the device drifts by some
//! milliseconds per minute.

/// Looks in a window at least; with fewer the least lag may still be one of a late look.
const LOOKS: u32 = 20;
/// Windows in a row at another rate before it is believed.
const OFF: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    Steady,
    /// The count fell behind the clock: audio may be missing.
    Leapt,
    /// It ran at the right rate before, and now runs at another one.
    OtherRate,
}

pub struct Timeline {
    /// One second, in frames.
    rate: i64,
    window: Option<Window>,
    /// Least lag of the window before this one.
    before: Option<i64>,
    /// Windows since the start; the first one is not compared, as devices settle in it.
    windows: u32,
    was_right: bool,
    off: u32,
    last_step: i64,
}

struct Window {
    opened: i64,
    looks: u32,
    least: i64,
}

impl Timeline {
    pub fn new(rate: u32) -> Self {
        let rate = i64::from(rate);
        Self { rate, window: None, before: None, windows: 0, was_right: false, off: 0, last_step: 0 }
    }

    /// For every look at a device that has delivered something. `clock` is in frames, from any start.
    pub fn look(&mut self, clock: i64, count: i64) -> Pace {
        let lag = clock - count;
        let window = self.window.get_or_insert(Window { opened: clock, looks: 0, least: lag });
        window.looks += 1;
        window.least = window.least.min(lag);
        let length = clock - window.opened;
        if length < self.rate || window.looks < LOOKS {
            return Pace::Steady;
        }
        let least = window.least;
        self.window = None;
        self.windows += 1;
        match self.before.replace(least) {
            Some(before) if self.windows > 2 => self.judge(least - before, length),
            _ => Pace::Steady,
        }
    }

    fn judge(&mut self, step: i64, length: i64) -> Pace {
        // 44100 instead of 48000 Hz is 8 % off, in every window by the same.
        if step.abs() > length / 20 {
            let same = (step - self.last_step).abs() < length / 50;
            self.off = if self.off > 0 && same { self.off + 1 } else { 1 };
            self.last_step = step;
            if self.off >= OFF {
                // One that was never right would be opened again for ever; its audio is worth more than that.
                return if self.was_right { Pace::OtherRate } else { Pace::Leapt };
            }
        } else {
            self.off = 0;
            self.was_right |= step.abs() < length / 50;
        }
        // 5 ms: far more than a clock drifts in a window.
        if step > self.rate / 200 { Pace::Leapt } else { Pace::Steady }
    }

    /// The device was started again and its count goes on from where it was: what was lost in between.
    pub fn restarted(&mut self, clock: i64, count: i64) -> u64 {
        let window = self.window.take().map(|w| w.least);
        let least = [window, self.before.take()].into_iter().flatten().min();
        (self.windows, self.off) = (0, 0);
        least.map_or(0, |least| u64::try_from(clock - count - least).unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: i64 = 48_000;

    /// Looks every 1000 frames for `seconds`, up to 700 frames late, at a device that runs `speed` times as fast as
    /// it should. Returns what was not steady.
    fn run(line: &mut Timeline, clock: &mut i64, count: &mut f64, speed: f64, seconds: i64) -> Vec<Pace> {
        let mut said = Vec::new();
        for look in 0..seconds * RATE / 1000 {
            *clock += 1000;
            *count += 1000.0 * speed;
            let pace = line.look(*clock + (look * 7919) % 700, *count as i64);
            if pace != Pace::Steady {
                said.push(pace);
            }
        }
        said
    }

    #[test]
    fn hours_of_drift_and_late_looks_are_not_a_loss() {
        for speed in [1.0, 1.0003, 0.9997] {
            let (mut clock, mut count) = (0, 0.0);
            assert_eq!(run(&mut Timeline::new(48_000), &mut clock, &mut count, speed, 7200), []);
        }
    }

    #[test]
    fn frames_that_vanish_without_a_word_are_noticed_once() {
        let (mut line, mut clock, mut count) = (Timeline::new(48_000), 0, 0.0);
        assert_eq!(run(&mut line, &mut clock, &mut count, 1.0, 10), []);
        count -= 480.0;
        assert_eq!(run(&mut line, &mut clock, &mut count, 1.0, 10), [Pace::Leapt]);
    }

    #[test]
    fn a_change_of_rate_is_told_from_a_loss() {
        for speed in [44_100.0 / 48_000.0, 48_000.0 / 44_100.0] {
            let (mut line, mut clock, mut count) = (Timeline::new(48_000), 0, 0.0);
            run(&mut line, &mut clock, &mut count, 1.0, 10);
            let said = run(&mut line, &mut clock, &mut count, speed, 5);
            assert!(said.contains(&Pace::OtherRate), "{said:?}");
        }
    }

    #[test]
    fn a_rate_that_was_wrong_from_the_start_is_shown_but_does_not_ask_for_a_restart() {
        for speed in [44_100.0 / 48_000.0, 48_000.0 / 44_100.0] {
            let (mut line, mut clock, mut count) = (Timeline::new(48_000), 0, 0.0);
            let said = run(&mut line, &mut clock, &mut count, speed, 20);
            assert!(!said.is_empty() && said.iter().all(|pace| *pace == Pace::Leapt), "{said:?}");
        }
    }

    #[test]
    fn a_restart_measures_what_was_lost() {
        let (mut line, mut clock, mut count) = (Timeline::new(48_000), 0, 0.0);
        assert_eq!(line.restarted(500, 0), 0, "nothing was there to lose");
        run(&mut line, &mut clock, &mut count, 1.0001, 600);
        let lost = line.restarted(clock + 24_000, count as i64);
        assert!((23_950..24_050).contains(&lost), "{lost}");
        // It never gives less than nothing.
        line.look(clock, count as i64);
        assert_eq!(line.restarted(clock, count as i64 + 100), 0);
    }
}
