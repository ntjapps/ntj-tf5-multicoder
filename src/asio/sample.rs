//! The sample types of a driver, converted to full-scale `i32`. Runs in the audio callback.

use super::abi::sample_type as t;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Int16,
    /// Three bytes per sample, packed.
    Int24,
    Int32,
    /// Fewer than 32 bits, right-aligned in 32: how far to shift them up.
    Aligned(u32),
    Float32,
    Float64,
}

impl Format {
    /// `None` for the big-endian and DSD types, which drivers on Windows do not use for PCM.
    pub fn from_asio(sample_type: i32) -> Option<Self> {
        Some(match sample_type {
            t::INT16_LSB => Self::Int16,
            t::INT24_LSB => Self::Int24,
            t::INT32_LSB => Self::Int32,
            t::INT32_LSB16 => Self::Aligned(16),
            t::INT32_LSB18 => Self::Aligned(14),
            t::INT32_LSB20 => Self::Aligned(12),
            t::INT32_LSB24 => Self::Aligned(8),
            t::FLOAT32_LSB => Self::Float32,
            t::FLOAT64_LSB => Self::Float64,
            _ => return None,
        })
    }

    pub fn bytes(self) -> usize {
        match self {
            Self::Int16 => 2,
            Self::Int24 => 3,
            Self::Int32 | Self::Aligned(_) | Self::Float32 => 4,
            Self::Float64 => 8,
        }
    }

    /// Converts `frames` samples at `source` into every `stride`th place of `out`, starting at its first.
    ///
    /// # Safety
    /// `source` must be readable for `frames * self.bytes()` bytes.
    pub unsafe fn read(self, source: *const u8, frames: usize, out: &mut [i32], stride: usize) {
        /// # Safety
        /// As for `read`, with `N` the bytes per sample.
        unsafe fn each<const N: usize>(
            source: *const u8,
            frames: usize,
            out: &mut [i32],
            stride: usize,
            convert: impl Fn([u8; N]) -> i32,
        ) {
            for (i, sample) in out.iter_mut().step_by(stride).take(frames).enumerate() {
                // SAFETY: `i < frames`, and an array of bytes needs no alignment.
                *sample = convert(unsafe { source.add(i * N).cast::<[u8; N]>().read() });
            }
        }
        // Full scale of a float sample is 1.0; `as` clips what is outside and turns NaN into silence.
        const SCALE: f64 = 2_147_483_648.0;
        // SAFETY: the caller's promise, and each arm reads `self.bytes()` per sample.
        unsafe {
            match self {
                Self::Int16 => each(source, frames, out, stride, |b| i32::from(i16::from_le_bytes(b)) << 16),
                Self::Int24 => each(source, frames, out, stride, |[a, b, c]| i32::from_le_bytes([0, a, b, c])),
                Self::Int32 => each(source, frames, out, stride, i32::from_le_bytes),
                Self::Aligned(shift) => each(source, frames, out, stride, |b| i32::from_le_bytes(b) << shift),
                Self::Float32 => {
                    each(source, frames, out, stride, |b| (f64::from(f32::from_le_bytes(b)) * SCALE) as i32);
                }
                Self::Float64 => each(source, frames, out, stride, |b| (f64::from_le_bytes(b) * SCALE) as i32),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn convert(sample_type: i32, bytes: &[u8]) -> Vec<i32> {
        let format = Format::from_asio(sample_type).expect("known type");
        let frames = bytes.len() / format.bytes();
        let mut out = vec![7; frames];
        // SAFETY: `frames` whole samples are in `bytes`.
        unsafe { format.read(bytes.as_ptr(), frames, &mut out, 1) };
        out
    }

    fn words(values: &[i32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn integers_become_full_scale() {
        let int16: Vec<u8> = [0x7fff_i16, -0x8000, -1].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(convert(t::INT16_LSB, &int16), [0x7fff_0000, i32::MIN, -0x1_0000]);
        let int24 = [0x56, 0x34, 0x12, 0x00, 0x00, 0x80, 0xff, 0xff, 0xff];
        assert_eq!(convert(t::INT24_LSB, &int24), [0x1234_5600, i32::MIN, -0x100]);
        let int32 = [i32::MAX, i32::MIN, -1, 0x1234_5678];
        assert_eq!(convert(t::INT32_LSB, &words(&int32)), int32);
    }

    #[test]
    fn right_aligned_types_are_shifted_up() {
        for (sample_type, bits) in
            [(t::INT32_LSB16, 16), (t::INT32_LSB18, 18), (t::INT32_LSB20, 20), (t::INT32_LSB24, 24)]
        {
            let max = (1 << (bits - 1)) - 1;
            let step = 1 << (32 - bits);
            let got = convert(sample_type, &words(&[max, -max - 1, -1, 1]));
            assert_eq!(got, [max * step, i32::MIN, -step, step], "{bits} bits");
        }
    }

    #[test]
    fn floats_scale_clip_and_never_produce_noise_from_nan() {
        let values = [0.0_f32, 0.5, -1.0, 1.0, 2.0, -2.0, f32::NAN];
        let expected = [0, 0x4000_0000, i32::MIN, i32::MAX, i32::MAX, i32::MIN, 0];
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(convert(t::FLOAT32_LSB, &bytes), expected);
        let bytes: Vec<u8> = values.iter().flat_map(|&v| f64::from(v).to_le_bytes()).collect();
        assert_eq!(convert(t::FLOAT64_LSB, &bytes), expected);
    }

    #[test]
    fn a_stride_fills_one_channel_of_an_interleaved_block() {
        let bytes = words(&[1, 2, 3]);
        let mut out = [0; 9];
        // SAFETY: three samples are in `bytes`.
        unsafe { Format::Int32.read(bytes.as_ptr(), 3, &mut out[2..], 3) };
        assert_eq!(out, [0, 0, 1, 0, 0, 2, 0, 0, 3]);
    }

    #[test]
    fn big_endian_and_dsd_types_are_refused() {
        for sample_type in [t::INT16_MSB, t::INT32_MSB, t::FLOAT64_MSB, t::INT32_MSB24, 32, 33, 40, -1] {
            assert_eq!(Format::from_asio(sample_type), None, "{sample_type}");
        }
    }
}
