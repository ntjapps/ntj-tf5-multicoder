//! The ASIO host against the fake driver of `testdriver/`. Register that first, as an administrator:
//! `cargo build -p multicoder-testdriver`, then `regsvr32 target\debug\multicoder_testdriver.dll`.
#![cfg(windows)]

mod asio_support;

use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use asio_support::{DRIVER, fake};
use multicoder::capture::{BlockHeader, CaptureReader, capture_ring};
use multicoder::source::{Source, SourceEvents, open};

const CHANNELS: usize = 34;
const BUFFER: usize = 512;

fn driver() -> Box<dyn Source> {
    open(DRIVER, 48_000).expect("the fake driver opens")
}

struct Take {
    blocks: Vec<(BlockHeader, Vec<i32>)>,
    events: SourceEvents,
}

fn collect(reader: &mut CaptureReader, blocks: &mut Vec<(BlockHeader, Vec<i32>)>) {
    loop {
        let mut samples = Vec::new();
        let Some(header) = reader.pop_into(&mut samples) else { break };
        blocks.push((header, samples));
    }
}

/// Ticks the source as the engine does, at least once.
fn tick_for(source: &mut dyn Source, time: Duration, events: &mut SourceEvents) {
    let until = Instant::now() + time;
    loop {
        let now = source.tick();
        events.reopen |= now.reopen;
        events.overload |= now.overload;
        events.resync |= now.resync;
        events.reset_ignored |= now.reset_ignored;
        events.count_leapt |= now.count_leapt;
        if Instant::now() >= until {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Starts, waits for `count` blocks, stops and hands over everything that came.
fn record(source: &mut dyn Source, count: usize) -> Take {
    let rate = source.info().sample_rate as usize;
    let (writer, mut reader) = capture_ring(source.info().inputs.len(), rate * 10, BUFFER);
    source.start(writer).expect("the fake driver starts");
    let mut take = Take { blocks: Vec::new(), events: SourceEvents::default() };
    let limit = Instant::now() + Duration::from_secs(20);
    while take.blocks.len() < count {
        assert!(Instant::now() < limit, "only {} of {count} blocks arrived", take.blocks.len());
        tick_for(source, Duration::from_millis(10), &mut take.events);
        collect(&mut reader, &mut take.blocks);
    }
    // What the driver said before the last of these blocks.
    tick_for(source, Duration::ZERO, &mut take.events);
    source.stop();
    collect(&mut reader, &mut take.blocks);
    assert!(reader.is_finished(), "stop drops the writer");
    assert_eq!(reader.stats().overflow_frames.load(Relaxed), 0);
    let lost: u64 = take.blocks.iter().map(|(header, _)| header.gap_before).sum();
    assert_eq!(reader.stats().driver_gap_frames.load(Relaxed), lost);
    take
}

/// Checks that every channel carries its own signal and that no sample is missing or repeated beyond what the headers
/// say. Returns the gaps as (block, frames).
fn check(take: &Take) -> Vec<(usize, u64)> {
    let mut expected: Option<u64> = None;
    let mut gaps = Vec::new();
    for (number, (header, samples)) in take.blocks.iter().enumerate() {
        assert_eq!(header.frames as usize, BUFFER);
        assert_eq!(samples.len(), BUFFER * CHANNELS);
        if header.gap_before > 0 {
            gaps.push((number, header.gap_before));
        }
        expected = expected.map(|position| (position + header.gap_before) % 509);
        for (frame, values) in samples.as_chunks::<CHANNELS>().0.iter().enumerate() {
            let position = expected.unwrap_or_else(|| u64::from(((values[0] >> 16) - 1) as u32 % 512));
            for (channel, &sample) in values.iter().enumerate() {
                let value = (channel * 512) as i32 + position as i32 + 1;
                let value = if channel % 2 == 1 { -value } else { value };
                assert_eq!(sample, value << 16, "block {number}, frame {frame}, channel {channel}");
            }
            expected = Some((position + 1) % 509);
        }
    }
    gaps
}

#[test]
fn every_channel_arrives_in_its_place_without_loss() {
    let Some(_one) = fake(&[]) else { return };
    let mut source = driver();
    let info = source.info().clone();
    assert_eq!((info.driver.as_str(), info.sample_rate, info.buffer_frames), (DRIVER, 48_000, BUFFER as u32));
    let names: Vec<String> = (1..=CHANNELS).map(|n| format!("Fake {n:02}")).collect();
    assert_eq!(info.inputs, names);
    let take = record(source.as_mut(), 100);
    assert_eq!(check(&take), []);
    assert_eq!(take.events, SourceEvents::default());
}

#[test]
fn every_sample_type_is_converted() {
    for sample_type in ["16", "17", "18", "19", "20", "24", "25", "26", "27"] {
        let Some(_one) = fake(&[("SAMPLE_TYPE", sample_type)]) else { return };
        let take = record(driver().as_mut(), 8);
        assert_eq!(check(&take), [], "sample type {sample_type}");
    }
}

#[test]
fn a_sample_type_that_cannot_be_read_is_refused() {
    let Some(_one) = fake(&[("SAMPLE_TYPE", "2")]) else { return };
    let message = open(DRIVER, 48_000).err().expect("big-endian is refused").to_string();
    assert!(message.contains(DRIVER) && message.contains("input 1") && message.contains("sample type 2"), "{message}");
}

#[test]
fn a_jump_of_the_sample_position_is_measured_exactly() {
    for timeinfo in ["1", "0"] {
        for frames in [777_u64, 2 * BUFFER as u64, 60_000] {
            let gap = format!("20:{frames}");
            let Some(_one) = fake(&[("GAP", &gap), ("TIMEINFO", timeinfo)]) else { return };
            let take = record(driver().as_mut(), 30);
            assert_eq!(check(&take), [(20, frames)], "time info {timeinfo}");
        }
    }
}

const LEAPT: SourceEvents =
    SourceEvents { reopen: false, overload: false, resync: false, reset_ignored: false, count_leapt: true };

#[test]
fn a_leap_of_the_position_without_a_loss_adds_no_silence_and_is_reported() {
    for timeinfo in ["1", "0"] {
        let Some(_one) = fake(&[("LEAP", "120:1440000"), ("TIMEINFO", timeinfo)]) else { return };
        let take = record(driver().as_mut(), 130);
        assert_eq!(check(&take), []);
        assert_eq!(take.events, LEAPT, "time info {timeinfo}");
    }
}

#[test]
fn a_loss_that_the_position_does_not_show_is_reported() {
    for position in ["valid", "none"] {
        let Some(_one) = fake(&[("PAUSE", "120:1000"), ("POSITION", position)]) else { return };
        // Two seconds after the pause.
        let take = record(driver().as_mut(), 330);
        assert_eq!(take.events, LEAPT, "position {position}");
        assert!(take.blocks.iter().all(|(header, _)| header.gap_before == 0), "how much is missing is not known");
    }
}

#[test]
fn a_device_that_begins_after_the_first_callback_is_no_loss() {
    let Some(_one) = fake(&[("PAUSE", "1:300")]) else { return };
    let take = record(driver().as_mut(), 300);
    assert_eq!(check(&take), []);
    assert_eq!(take.events, SourceEvents::default());
}

#[test]
fn callbacks_that_come_late_and_catch_up_are_no_loss() {
    let Some(_one) = fake(&[("LATE", "120:200")]) else { return };
    let take = record(driver().as_mut(), 450);
    assert_eq!(check(&take), []);
    assert_eq!(take.events, SourceEvents::default());
}

#[test]
fn a_callback_that_hangs_costs_only_its_own_driver() {
    let Some(_one) = fake(&[("HANG", "5:600000")]) else { return };
    let mut source = driver();
    let (writer, reader) = capture_ring(CHANNELS, 480_000, BUFFER);
    source.start(writer).expect("starts");
    tick_for(source.as_mut(), Duration::from_millis(500), &mut SourceEvents::default());
    assert_eq!(reader.stats().blocks.load(Relaxed), 6);
    // Given up after two seconds.
    drop(source);
    asio_support::set(&[]);
    for round in 0..3 {
        let mut source = driver();
        // It checks that the writer is dropped, which it is not when the driver is left behind.
        assert_eq!(check(&record(source.as_mut(), 8)), [], "round {round}");
        let closing = Instant::now();
        drop(source);
        assert!(closing.elapsed() < Duration::from_secs(1), "round {round}: {:?}", closing.elapsed());
    }
}

#[test]
fn a_driver_that_was_left_behind_does_not_reach_the_next_one() {
    // It goes on calling back after the crash, and asks for something 0.6 s later.
    let Some(_one) = fake(&[("CRASH", "running"), ("RESYNC", "60")]) else { return };
    let mut source = driver();
    assert_eq!(check(&record(source.as_mut(), 8)), []);
    drop(source);
    asio_support::set(&[]);
    let take = record(driver().as_mut(), 120);
    assert_eq!(check(&take), []);
    assert_eq!(take.events, SourceEvents::default());
    // No driver is open now, so COM is done. The one that was left behind still runs in its DLL, which must stay loaded.
    std::thread::sleep(Duration::from_millis(300));
}

#[test]
fn a_start_that_fails_late_leads_to_a_try_the_other_way() {
    // One of the two is the way that is tried first.
    for slow in ["inputs", "outputs"] {
        let Some(_one) = fake(&[("SLOW", slow)]) else { return };
        let started = (0..2).any(|_| {
            let mut source = driver();
            let (writer, _reader) = capture_ring(CHANNELS, 480_000, BUFFER);
            source.start(writer).is_ok()
        });
        assert!(started, "start fails with {slow}");
    }
}

#[test]
fn what_the_driver_asks_for_is_reported() {
    let none = SourceEvents::default();
    let reopen = SourceEvents { reopen: true, ..none };
    for (fault, value, expected) in [
        ("BUFFER", "5:1024", reopen),
        ("RESET", "5", SourceEvents { reset_ignored: true, ..none }),
        ("RESET_IN", "create", SourceEvents { reset_ignored: true, ..none }),
        ("RESET_IN", "start", SourceEvents { reset_ignored: true, ..none }),
        ("RESYNC", "5", SourceEvents { resync: true, ..none }),
        ("OVERLOAD", "5", SourceEvents { overload: true, ..none }),
        ("RATE_CHANGE", "5:44100", reopen),
        ("RATE_CHANGE", "5:0", reopen),
        ("RATE_CHANGE", "5:48000", none),
    ] {
        let Some(_one) = fake(&[(fault, value)]) else { return };
        let take = record(driver().as_mut(), 12);
        assert_eq!(take.events, expected, "{fault}={value}");
        assert_eq!(check(&take), [], "the recording goes on after {fault}={value}");
    }
}

#[test]
fn a_reset_request_counts_at_once_when_the_stream_is_old_enough() {
    let Some(_one) = fake(&[("RESET", "500")]) else { return };
    let take = record(driver().as_mut(), 505);
    assert_eq!(take.events, SourceEvents { reopen: true, ..SourceEvents::default() });
}

#[test]
fn a_driver_that_delivers_nothing_is_started_the_other_way_next_time() {
    // One of the two is the way that is tried first: the tests before this one may have changed it.
    let mut silent = 0;
    for mute in ["inputs", "outputs"] {
        let Some(_one) = fake(&[("MUTE", mute)]) else { return };
        let mut source = driver();
        let (writer, reader) = capture_ring(CHANNELS, 480_000, BUFFER);
        source.start(writer).expect("starts");
        tick_for(source.as_mut(), Duration::from_secs(2), &mut SourceEvents::default());
        silent += usize::from(reader.stats().blocks.load(Relaxed) == 0);
        drop(source);
        assert_eq!(check(&record(driver().as_mut(), 8)), [], "nothing with {mute}");
    }
    assert!(silent > 0);
}

#[test]
fn a_driver_that_crashes_when_it_is_closed_does_not_end_the_program() {
    for call in ["stop", "release"] {
        let Some(_one) = fake(&[("CRASH", call)]) else { return };
        let mut source = driver();
        assert_eq!(check(&record(source.as_mut(), 8)), [], "{call}");
        drop(source);
        asio_support::set(&[]);
        assert_eq!(check(&record(driver().as_mut(), 8)), [], "the next one works after a crash in {call}");
    }
}

#[test]
fn a_driver_that_crashes_when_it_is_opened_does_not_end_the_program() {
    for call in ["init", "query", "create", "start"] {
        let Some(_one) = fake(&[("CRASH", call)]) else { return };
        let error = open(DRIVER, 48_000).and_then(|mut source| {
            let (writer, _reader) = capture_ring(CHANNELS, 480_000, BUFFER);
            source.start(writer)
        });
        let message = error.expect_err(call).to_string();
        assert!(message.contains("crashed"), "{call}: {message}");
        asio_support::set(&[]);
        assert_eq!(check(&record(driver().as_mut(), 8)), [], "the next one works after a crash in {call}");
    }
}

#[test]
fn callbacks_that_stop_coming_are_visible_and_stop_still_works() {
    let Some(_one) = fake(&[("STOP", "6")]) else { return };
    let mut source = driver();
    let (writer, mut reader) = capture_ring(CHANNELS, 480_000, BUFFER);
    source.start(writer).expect("starts");
    let mut events = SourceEvents::default();
    tick_for(source.as_mut(), Duration::from_millis(500), &mut events);
    let blocks = reader.stats().blocks.load(Relaxed);
    tick_for(source.as_mut(), Duration::from_millis(200), &mut events);
    assert_eq!((blocks, reader.stats().blocks.load(Relaxed)), (6, 6));
    source.stop();
    let mut got = Vec::new();
    collect(&mut reader, &mut got);
    assert_eq!(got.len(), 6);
    assert!(reader.is_finished());
}

#[test]
fn a_driver_that_wants_outputs_gets_two_silent_ones() {
    // The fake driver refuses to start when an output buffer was not silenced.
    let Some(_one) = fake(&[("INPUT_ONLY", "refuse")]) else { return };
    assert_eq!(check(&record(driver().as_mut(), 8)), []);
}

#[test]
fn the_preferred_buffer_size_is_used_when_others_are_offered() {
    let Some(_one) = fake(&[("GRANULARITY", "-1")]) else { return };
    let mut source = driver();
    assert_eq!(source.info().buffer_frames as usize, BUFFER);
    assert_eq!(check(&record(source.as_mut(), 8)), []);
}

#[test]
fn the_rate_is_set_read_back_and_checked() {
    {
        let Some(_one) = fake(&[("RATE", "44100")]) else { return };
        assert_eq!(driver().info().sample_rate, 48_000);
    }
    {
        let Some(_one) = fake(&[("RATE", "44100"), ("CLOCK", "external")]) else { return };
        assert_eq!(driver().info().sample_rate, 44_100);
    }
    let Some(_one) = fake(&[("RATE", "96000"), ("CLOCK", "external")]) else { return };
    let message = open(DRIVER, 48_000).err().expect("96 kHz is refused").to_string();
    assert!(message.contains("96000"), "{message}");
}

#[test]
fn stop_and_open_again_many_times() {
    let Some(_one) = fake(&[]) else { return };
    for round in 0..40 {
        let mut source = driver();
        assert_eq!(check(&record(source.as_mut(), 2)), [], "round {round}");
        // The same source can be started again.
        assert_eq!(check(&record(source.as_mut(), 2)), [], "round {round}, second start");
        source.stop();
    }
}

#[test]
fn nothing_arrives_after_stop_or_drop() {
    let Some(_one) = fake(&[]) else { return };
    for by_drop in [false, true] {
        let mut source = driver();
        let (writer, reader) = capture_ring(CHANNELS, 480_000, BUFFER);
        source.start(writer).expect("starts");
        tick_for(source.as_mut(), Duration::from_millis(200), &mut SourceEvents::default());
        if by_drop {
            drop(source);
        } else {
            source.stop();
        }
        let blocks = reader.stats().blocks.load(Relaxed);
        assert!(blocks > 0);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(reader.stats().blocks.load(Relaxed), blocks);
    }
}

#[test]
fn a_ring_for_the_wrong_number_of_channels_is_refused() {
    let Some(_one) = fake(&[]) else { return };
    let mut source = driver();
    let (writer, _reader) = capture_ring(2, 48_000, BUFFER);
    assert!(source.start(writer).is_err());
    assert_eq!(check(&record(source.as_mut(), 2)), []);
}

#[test]
fn only_one_driver_is_open_at_a_time() {
    let Some(_one) = fake(&[]) else { return };
    let first = driver();
    let message = open(DRIVER, 48_000).err().expect("a second one is refused").to_string();
    assert!(message.contains("still open"), "{message}");
    drop(first);
    drop(driver());
}

#[test]
fn a_driver_that_is_not_installed_is_an_error() {
    let Some(_one) = fake(&[]) else { return };
    assert!(open("No such driver", 48_000).is_err());
    // The failed attempt must not keep the next one out.
    drop(driver());
}
