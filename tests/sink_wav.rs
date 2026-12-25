//! The WAV / RF64 files of `multicoder::sink`.

use std::fs;
use std::path::Path;

use multicoder::sink::wav::{HEADER_LEN, header};
use multicoder::sink::{Format, TrackSpec, create};

const SPEC: TrackSpec = TrackSpec { format: Format::Wav, bitrate: 192, sample_rate: 48_000 };

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// The samples of a file, after checking that header and length agree.
fn read(path: &Path) -> Vec<i32> {
    let bytes = fs::read(path).unwrap();
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..16], b"WAVEJUNK");
    assert_eq!(&bytes[48..52], b"fmt ");
    assert_eq!(&bytes[72..76], b"data");
    let data = u32_at(&bytes, 76) as usize;
    assert_eq!(bytes.len(), HEADER_LEN + data + data % 2, "data size does not match the file");
    assert_eq!(u32_at(&bytes, 4) as usize, bytes.len() - 8, "RIFF size does not match the file");
    bytes[HEADER_LEN..HEADER_LEN + data].chunks(3).map(|c| i32::from_le_bytes([0, c[0], c[1], c[2]])).collect()
}

fn ramp(from: i32, count: usize) -> Vec<i32> {
    (0..count as i32).map(|i| (from + i) << 8).collect()
}

#[test]
fn samples_are_stored_as_the_upper_24_bits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.wav");
    let mut sink = create(&path, SPEC).unwrap();
    sink.write(&[0, i32::MAX, i32::MIN, 0x1234_56ff]).unwrap();
    sink.write(&[-256, -1]).unwrap();
    sink.finish().unwrap();

    assert_eq!(read(&path), [0, 0x7fff_ff00, i32::MIN, 0x1234_5600, -256, -256]);
    let bytes = fs::read(&path).unwrap();
    assert_eq!((u16_at(&bytes, 56), u16_at(&bytes, 58)), (1, 1));
    assert_eq!((u32_at(&bytes, 60), u32_at(&bytes, 64)), (48_000, 144_000));
    assert_eq!((u16_at(&bytes, 68), u16_at(&bytes, 70)), (3, 24));
}

#[test]
fn an_odd_number_of_samples_gets_a_pad_byte() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.wav");
    let mut sink = create(&path, SPEC).unwrap();
    sink.write(&ramp(1, 5)).unwrap();
    sink.finish().unwrap();

    assert_eq!(fs::metadata(&path).unwrap().len(), 80 + 15 + 1);
    assert_eq!(read(&path), ramp(1, 5));
}

#[test]
fn every_checkpoint_leaves_a_complete_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.wav");
    let mut sink = create(&path, SPEC).unwrap();
    assert!(read(&path).is_empty(), "a new file is already valid");

    // 40001 samples: more than one block, and an odd count.
    sink.write(&ramp(0, 40_001)).unwrap();
    sink.checkpoint().unwrap();
    assert_eq!(read(&path), ramp(0, 40_001));

    // The next samples go over the pad byte of the checkpoint.
    sink.write(&ramp(40_001, 100)).unwrap();
    sink.checkpoint().unwrap();
    assert_eq!(read(&path), ramp(0, 40_101));

    // Without `finish`, as after a crash, the file is as the last checkpoint left it.
    drop(sink);
    assert_eq!(read(&path), ramp(0, 40_101));
}

#[test]
fn header_stays_riff_up_to_the_last_sample_that_fits() {
    // 72 + data + pad has to fit in 32 bits.
    let last = 1_431_655_740u64 * 3;
    let h = header(48_000, last);
    assert_eq!(&h[0..4], b"RIFF");
    assert_eq!(&h[12..16], b"JUNK");
    assert_eq!(u64::from(u32_at(&h, 4)), last + 72);
    assert_eq!(u64::from(u32_at(&h, 76)), last);
    assert!(h[20..48].iter().all(|&b| b == 0));
}

#[test]
fn header_becomes_rf64_above_4_gb() {
    for samples in [1_431_655_741u64, 4_000_000_000] {
        let data = samples * 3;
        let h = header(44_100, data);
        assert_eq!(&h[0..4], b"RF64");
        assert_eq!(&h[8..16], b"WAVEds64");
        assert_eq!(u32_at(&h, 4), u32::MAX);
        assert_eq!(u32_at(&h, 16), 28);
        assert_eq!(u64_at(&h, 20), 72 + data + data % 2);
        assert_eq!(u64_at(&h, 28), data);
        assert_eq!(u64_at(&h, 36), samples);
        assert_eq!(u32_at(&h, 44), 0);
        assert_eq!(&h[48..52], b"fmt ");
        assert_eq!(u32_at(&h, 60), 44_100);
        assert_eq!(&h[72..76], b"data");
        assert_eq!(u32_at(&h, 76), u32::MAX);
    }
}

#[test]
fn an_existing_file_is_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    for format in [Format::Wav, Format::Mp3] {
        let path = dir.path().join("taken");
        fs::write(&path, b"last Sunday").unwrap();
        let error = create(&path, TrackSpec { format, ..SPEC }).err().unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"last Sunday");
        fs::remove_file(&path).unwrap();
    }
}
