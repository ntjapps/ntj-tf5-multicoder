//! The buffers of Core Audio, one per stream of the device, as one interleaved block. Runs in the audio callback.

const BYTES: usize = size_of::<f32>();
/// The callbacks come about 47 times a second with it: rare enough for a busy computer, often enough for the meters.
const WANTED_FRAMES: f64 = 1024.0;

/// Whole frames in a buffer of `channels` interleaved channels.
pub(super) fn frames_in(bytes: usize, channels: usize) -> usize {
    if channels == 0 { 0 } else { bytes / (BYTES * channels) }
}

/// Writes the frames of one stream from frame `from` on into the channels `first..first + channels` of the block
/// `out`, which has `width` channels. What `data` does not hold becomes silence; the result is false then.
pub(super) fn interleave(
    data: &[u8],
    channels: usize,
    from: usize,
    out: &mut [i32],
    first: usize,
    width: usize,
) -> bool {
    if channels == 0 || width == 0 || first + channels > width {
        return channels == 0;
    }
    let mut source = data.chunks_exact(BYTES * channels).skip(from);
    let mut complete = true;
    for frame in out.chunks_exact_mut(width) {
        let places = &mut frame[first..first + channels];
        if let Some(samples) = source.next() {
            for (place, sample) in places.iter_mut().zip(samples.as_chunks::<BYTES>().0) {
                *place = full_scale(f32::from_ne_bytes(*sample));
            }
        } else {
            places.fill(0);
            complete = false;
        }
    }
    complete
}

/// Full scale of a float sample is 1.0; `as` clips what is outside and turns NaN into silence.
fn full_scale(sample: f32) -> i32 {
    (f64::from(sample) * 2_147_483_648.0) as i32
}

/// The buffer size to ask for, given what the device allows.
pub(super) fn buffer_size(min: f64, max: f64) -> u32 {
    // Not `clamp`, which panics when a device mixes them up or gives a NaN.
    WANTED_FRAMES.min(max).max(min).max(1.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(samples: &[f32]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_ne_bytes()).collect()
    }

    #[test]
    fn floats_scale_clip_and_never_produce_noise_from_nan() {
        let cases = [
            (0.0, 0),
            (0.5, 0x4000_0000),
            (-1.0, i32::MIN),
            (1.0, i32::MAX),
            (3.0, i32::MAX),
            (f32::NEG_INFINITY, i32::MIN),
            (f32::NAN, 0),
            // One step of 24 bits, which is what the mixer sends.
            (1.0 / 8_388_608.0, 256),
        ];
        for (sample, expected) in cases {
            assert_eq!(full_scale(sample), expected, "{sample}");
        }
    }

    #[test]
    fn several_streams_become_one_block() {
        let (stereo, mono) = (bytes(&[0.5, -0.5, 0.25, -0.25]), bytes(&[-1.0, 0.0]));
        let mut out = [9; 6];
        assert!(interleave(&stereo, 2, 0, &mut out, 0, 3));
        assert!(interleave(&mono, 1, 0, &mut out, 2, 3));
        assert_eq!(out, [0x4000_0000, -0x4000_0000, i32::MIN, 0x2000_0000, -0x2000_0000, 0]);
    }

    #[test]
    fn a_long_buffer_is_read_in_parts() {
        let data = bytes(&[0.5, 0.25, -0.5]);
        let mut out = [9; 2];
        assert!(interleave(&data, 1, 0, &mut out, 0, 1));
        assert_eq!(out, [0x4000_0000, 0x2000_0000]);
        assert!(interleave(&data, 1, 2, &mut out[..1], 0, 1));
        assert_eq!(out[0], -0x4000_0000);
    }

    #[test]
    fn a_short_buffer_is_told_and_never_read_beyond_its_end() {
        let mut data = bytes(&[0.5, 0.5, 0.5]);
        data.push(7);
        let mut out = [9; 4];
        assert!(!interleave(&data, 2, 0, &mut out, 0, 2));
        assert_eq!(out, [0x4000_0000, 0x4000_0000, 0, 0]);
        assert!(!interleave(&[], 2, 0, &mut out, 0, 2));
        assert_eq!(out, [0; 4]);
        assert_eq!((frames_in(13, 2), frames_in(16, 2), frames_in(16, 0)), (1, 2, 0));
    }

    #[test]
    fn a_layout_that_does_not_fit_writes_nothing() {
        let mut out = [9; 4];
        assert!(!interleave(&bytes(&[0.5; 4]), 2, 0, &mut out, 1, 2));
        assert_eq!(out, [9; 4]);
    }

    #[test]
    fn the_buffer_size_stays_in_the_range_of_the_device() {
        assert_eq!(buffer_size(15.0, 4096.0), 1024);
        assert_eq!(buffer_size(16.0, 512.0), 512);
        assert_eq!(buffer_size(2048.0, 4096.0), 2048);
        assert_eq!(buffer_size(f64::NAN, f64::NAN), 1024);
        assert_eq!(buffer_size(0.0, 0.0), 1);
    }
}
