//! What the ring between the driver and the engine promises.

use std::sync::atomic::Ordering;

use multicoder::capture::{BlockHeader, capture_ring};

#[test]
fn a_block_that_does_not_fit_is_dropped_whole_and_reported_by_the_next_one() {
    let (mut writer, mut reader) = capture_ring(2, 8, 4);
    writer.push(&[1; 8], 0);
    writer.push(&[2; 8], 0);
    assert_eq!(reader.fill(), 1.0);
    writer.push(&[3; 8], 0);
    writer.push(&[4; 8], 0);
    let mut out = Vec::new();
    assert_eq!(reader.pop_into(&mut out), Some(BlockHeader { frames: 4, gap_before: 0 }));
    writer.push(&[5; 8], 0);
    assert_eq!(reader.pop_into(&mut out), Some(BlockHeader { frames: 4, gap_before: 0 }));
    assert_eq!(reader.pop_into(&mut out), Some(BlockHeader { frames: 4, gap_before: 8 }));
    assert_eq!(out, [[1; 8], [2; 8], [5; 8]].concat());
    assert_eq!(reader.stats().overflow_frames.load(Ordering::Relaxed), 8);
    assert_eq!(reader.stats().frames.load(Ordering::Relaxed), 12);
    assert_eq!(reader.stats().blocks.load(Ordering::Relaxed), 5);
}

#[test]
fn what_the_driver_lost_goes_with_the_next_block_that_arrives() {
    let (mut writer, mut reader) = capture_ring(1, 16, 4);
    writer.push(&[], 3);
    writer.push(&[7; 4], 5);
    drop(writer);
    let mut out = Vec::new();
    assert!(!reader.is_finished());
    assert_eq!(reader.pop_into(&mut out), Some(BlockHeader { frames: 4, gap_before: 8 }));
    assert!(reader.is_finished());
    assert_eq!(reader.pop_into(&mut out), None);
    assert_eq!(reader.stats().driver_gap_frames.load(Ordering::Relaxed), 8);
}
