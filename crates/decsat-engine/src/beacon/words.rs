// made by CasualArclamp
//! Ways to read a word in a telemetry frame: whole numbers, IEEE floats and
//! the MIL-STD-1750A floats that many flight computers use. All are
//! big-endian.
//!
//! The set of types follows `ccsds_raw_decode.py` in RobVK8FOES's
//! ccsds_decoding_tools (MIT licence, (c) 2026 RobVK8FOES).

/// How a word is read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WordType {
    #[default]
    Bits8,
    Bits16,
    Bits32,
    /// MIL-STD-1750A single precision, 32 bits.
    Float1750,
    /// MIL-STD-1750A extended precision, 48 bits.
    Float1750Long,
    /// IEEE 754, 32 and 64 bits.
    Float32,
    Float64,
}

impl WordType {
    /// In the order of the menu. The place in this list is the number kept
    /// in the prefs, so new types go at the end.
    pub const ALL: [WordType; 7] = [
        WordType::Bits8,
        WordType::Bits16,
        WordType::Bits32,
        WordType::Float1750,
        WordType::Float1750Long,
        WordType::Float32,
        WordType::Float64,
    ];

    pub fn name(self) -> &'static str {
        match self {
            WordType::Bits8 => "8 bits",
            WordType::Bits16 => "16 bits",
            WordType::Bits32 => "32 bits",
            WordType::Float1750 => "1750A float",
            WordType::Float1750Long => "1750A float, 48 bits",
            WordType::Float32 => "IEEE float",
            WordType::Float64 => "IEEE double",
        }
    }

    /// Its length, bytes.
    pub fn bytes(self) -> usize {
        match self {
            WordType::Bits8 => 1,
            WordType::Bits16 => 2,
            WordType::Bits32 | WordType::Float1750 | WordType::Float32 => 4,
            WordType::Float1750Long => 6,
            WordType::Float64 => 8,
        }
    }

    /// A whole number (which may be signed or not).
    pub fn is_whole(self) -> bool {
        matches!(self, WordType::Bits8 | WordType::Bits16 | WordType::Bits32)
    }

    /// The word at byte `at`; `signed` has a meaning for whole numbers
    /// only. `None` past the frame's end, or for a float that is not a
    /// number.
    pub fn read(self, frame: &[u8], at: usize, signed: bool) -> Option<f64> {
        let w = frame.get(at..at.checked_add(self.bytes())?)?;
        // Rust note: `try_into` turns the slice into the fixed-size array
        // `from_be_bytes` takes; `ok()?` leaves if the lengths differ
        // (they do not: `bytes()` gave the slice its length).
        let v = match (self, signed) {
            (WordType::Bits8, false) => f64::from(w[0]),
            (WordType::Bits8, true) => f64::from(w[0] as i8),
            (WordType::Bits16, false) => f64::from(u16::from_be_bytes(w.try_into().ok()?)),
            (WordType::Bits16, true) => f64::from(i16::from_be_bytes(w.try_into().ok()?)),
            (WordType::Bits32, false) => f64::from(u32::from_be_bytes(w.try_into().ok()?)),
            (WordType::Bits32, true) => f64::from(i32::from_be_bytes(w.try_into().ok()?)),
            (WordType::Float1750, _) => from_1750a(w.try_into().ok()?),
            (WordType::Float1750Long, _) => from_1750a_long(w.try_into().ok()?),
            (WordType::Float32, _) => f64::from(f32::from_be_bytes(w.try_into().ok()?)),
            (WordType::Float64, _) => f64::from_be_bytes(w.try_into().ok()?),
        };
        v.is_finite().then_some(v)
    }
}

/// A MIL-STD-1750A single-precision float: a 24-bit two's complement
/// fraction, then an 8-bit two's complement exponent of two.
pub fn from_1750a(b: [u8; 4]) -> f64 {
    // The fraction in the top 24 bits of an i32, shifted down with its sign.
    let m = i32::from_be_bytes(b) >> 8;
    f64::from(m) / f64::from(1 << 23) * 2f64.powi(i32::from(b[3] as i8))
}

/// A MIL-STD-1750A extended-precision float: the fraction's upper 24 bits,
/// the exponent, then the fraction's lower 16 bits.
pub fn from_1750a_long(b: [u8; 6]) -> f64 {
    let hi = i64::from(i32::from_be_bytes([b[0], b[1], b[2], b[3]]) >> 8);
    let m = (hi << 16) | i64::from(u16::from_be_bytes([b[4], b[5]]));
    m as f64 / (1i64 << 39) as f64 * 2f64.powi(i32::from(b[3] as i8))
}

/// `v` as a MIL-STD-1750A single-precision float (for test signals).
pub fn to_1750a(v: f64) -> [u8; 4] {
    if v == 0.0 {
        return [0; 4];
    }
    let mut e = v.abs().log2().floor() as i32 + 1;
    let mut m = (v / 2f64.powi(e) * f64::from(1 << 23)).round() as i32;
    // Rounded up to 1.0: one step up in the exponent.
    if m >= 1 << 23 {
        m /= 2;
        e += 1;
    }
    let b = m.to_be_bytes();
    [b[1], b[2], b[3], e as i8 as u8]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_1750a_standards_examples() {
        // MIL-STD-1750A, table of single-precision examples.
        assert_eq!(from_1750a([0x40, 0, 0, 0x00]), 0.5);
        assert_eq!(from_1750a([0x40, 0, 0, 0x01]), 1.0);
        assert_eq!(from_1750a([0x50, 0, 0, 0x04]), 10.0);
        assert_eq!(from_1750a([0x80, 0, 0, 0x00]), -1.0);
        assert_eq!(from_1750a([0x60, 0, 0, 0xFF]), 0.375);
        assert_eq!(from_1750a_long([0x40, 0, 0, 0x01, 0, 0]), 1.0);
        // The last bit of the long fraction.
        let v = from_1750a_long([0x40, 0, 0, 0x01, 0, 1]);
        assert_eq!(v - 1.0, 2f64.powi(-38));
    }

    #[test]
    fn writes_what_it_reads() {
        for v in [0.0, 1.0, -1.0, 42_164_900.0, -7.292e-5, 3.002, 0.999_999_99] {
            let back = from_1750a(to_1750a(v));
            assert!((back - v).abs() <= v.abs() * 2.4e-7, "{v} {back}");
        }
    }

    #[test]
    fn stops_at_the_frames_end_and_at_nan() {
        let f = [0xFF; 8];
        assert_eq!(WordType::Bits16.read(&f, 7, false), None);
        assert_eq!(WordType::Bits16.read(&f, 6, true), Some(-1.0));
        assert_eq!(WordType::Bits32.read(&f, 0, false), Some(4_294_967_295.0));
        assert_eq!(WordType::Float32.read(&f, 0, false), None);
        assert_eq!(WordType::Float64.read(&f, usize::MAX, false), None);
    }
}
