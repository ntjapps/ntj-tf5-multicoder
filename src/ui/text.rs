//! Numbers as words for the window.

use std::time::Duration;

use crate::sink::TrackSpec;

/// The engine ends a take when less than this is free.
const DISK_RESERVE: u64 = 500 << 20;

pub(super) fn clock(time: Duration) -> String {
    let s = time.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

pub(super) fn span(seconds: u64) -> String {
    match (seconds / 3600, seconds / 60 % 60) {
        (0, 0) => "less than 1 min".to_owned(),
        (0, m) => format!("{m} min"),
        (h, m) => format!("{h} h {m:02} min"),
    }
}

pub(super) fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / f64::from(1u32 << 30))
}

/// How long `tracks` files can still grow on a disk with `free` bytes.
pub(super) fn seconds_left(free: u64, tracks: usize, spec: TrackSpec) -> Option<u64> {
    free.saturating_sub(DISK_RESERVE).checked_div(spec.bytes_per_second() * tracks as u64)
}

pub(super) fn lost_audio(frames: u64, gaps: u32, sample_rate: u32) -> String {
    if frames == 0 {
        return "none".to_owned();
    }
    let seconds = frames as f64 / f64::from(sample_rate.max(1));
    let places = if gaps == 1 { "place" } else { "places" };
    format!("{seconds:.2} s in {gaps} {places}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sink::Format;

    #[test]
    fn times_are_written_for_people() {
        assert_eq!(clock(Duration::from_secs(0)), "00:00:00");
        assert_eq!(clock(Duration::from_secs(100 * 3600 + 61)), "100:01:01");
        assert_eq!(span(59), "less than 1 min");
        assert_eq!(span(25 * 60 + 59), "25 min");
        assert_eq!(span(13 * 3600 + 5 * 60), "13 h 05 min");
    }

    #[test]
    fn time_left_keeps_the_reserve_of_the_engine() {
        // 32 tracks of 24 000 bytes per second.
        let spec = TrackSpec { format: Format::Mp3, bitrate: 192, sample_rate: 48_000 };
        assert_eq!(seconds_left(DISK_RESERVE + 768_000 * 60, 32, spec), Some(60));
        assert_eq!(seconds_left(1000, 32, spec), Some(0));
        assert_eq!(seconds_left(1 << 40, 0, spec), None);
    }

    #[test]
    fn lost_audio_is_given_in_seconds() {
        assert_eq!(lost_audio(0, 0, 48_000), "none");
        assert_eq!(lost_audio(24_000, 1, 48_000), "0.50 s in 1 place");
        assert_eq!(lost_audio(96_000, 3, 48_000), "2.00 s in 3 places");
    }
}
