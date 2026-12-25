//! The sample formats of a device, converted to full-scale `i32`. Runs in the capture thread.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Int32,
    /// The lower three bytes of four.
    Int24,
    /// Three bytes per sample, packed.
    Int24Packed,
    Int16,
}

impl Format {
    pub fn bytes(self) -> usize {
        match self {
            Self::Int32 | Self::Int24 => 4,
            Self::Int24Packed => 3,
            Self::Int16 => 2,
        }
    }

    /// Converts as many samples as both sides hold.
    pub fn convert(self, bytes: &[u8], out: &mut [i32]) {
        fn each<const N: usize>(bytes: &[u8], out: &mut [i32], convert: impl Fn([u8; N]) -> i32) {
            for (sample, out) in bytes.as_chunks::<N>().0.iter().zip(out) {
                *out = convert(*sample);
            }
        }
        match self {
            Self::Int32 => each(bytes, out, i32::from_le_bytes),
            // The upper byte may hold anything; the shift drops it.
            Self::Int24 => each(bytes, out, |b| i32::from_le_bytes(b) << 8),
            Self::Int24Packed => each(bytes, out, |[a, b, c]| i32::from_le_bytes([0, a, b, c])),
            Self::Int16 => each(bytes, out, |[a, b]| i32::from_le_bytes([0, 0, a, b])),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn convert(format: Format, bytes: &[u8]) -> Vec<i32> {
        let mut out = vec![7; bytes.len() / format.bytes()];
        format.convert(bytes, &mut out);
        out
    }

    #[test]
    fn every_format_becomes_full_scale() {
        let int32: Vec<u8> = [i32::MAX, i32::MIN, -1, 0x1234_5678].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(convert(Format::Int32, &int32), [i32::MAX, i32::MIN, -1, 0x1234_5678]);
        let int24 = [0x56, 0x34, 0x12, 0xee, 0x00, 0x00, 0x80, 0x00, 0xff, 0xff, 0xff, 0xff];
        assert_eq!(convert(Format::Int24, &int24), [0x1234_5600, i32::MIN, -0x100]);
        let packed = [0x56, 0x34, 0x12, 0x00, 0x00, 0x80, 0xff, 0xff, 0xff];
        assert_eq!(convert(Format::Int24Packed, &packed), [0x1234_5600, i32::MIN, -0x100]);
        let int16: Vec<u8> = [0x7fff_i16, -0x8000, -1].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(convert(Format::Int16, &int16), [0x7fff_0000, i32::MIN, -0x1_0000]);
    }
}
