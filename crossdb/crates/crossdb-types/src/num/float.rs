//! `FLOAT16` to `FLOAT256`: IEEE 754-2019 binary16, binary128 and binary256 in software, plus the common
//! interface over them and the native `f32` and `f64`.
//!
//! Formats (IEEE 754-2019, Table 3.5): binary16 k = 16, p = 11, emax = 15; binary32 k = 32, p = 24, emax = 127;
//! binary64 k = 64, p = 53, emax = 1023; binary128 k = 128, p = 113, emax = 16383; binary256 k = 256, p = 237,
//! emax = 262143. Every type, `f32` and `f64` included, runs its arithmetic through the one generic software core
//! (`soft`), so results, NaN payloads included, are the same on every machine and in every rounding direction.

use crate::error::ValueError;
use crate::num::big::Big;
use crate::num::soft::{self, Format};
use crate::num::{Decimal, I256, RoundingMode, U256, float_text};
use std::cmp::Ordering;

/// IEEE 754-2019 binary16, as its bit pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct F16(pub u16);
/// IEEE 754-2019 binary128, as its bit pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct F128(pub u128);
/// IEEE 754-2019 binary256, as its bit pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct F256(pub U256);

const MAX_DECIMAL_DIGITS: u64 = 38;

/// What every binary float type offers. Rounding is round-to-nearest-even unless a mode is given.
///
/// The arithmetic is IEEE 754-2019's (5.4.1): each result is the exact result rounded once with `mode`. A NaN
/// operand gives the first NaN operand, quieted, sign and payload kept; an invalid operation (7.2: ∞ − ∞, 0 × ∞,
/// 0 / 0, ∞ / ∞, the square root of a negative number) gives the default NaN, positive, payload only the quiet
/// bit. Exact zero results follow 6.3's sign rules. No exception flags are kept.
///
/// `f32` and `f64` have inherent methods with some of these names (`is_nan`, `sqrt`, `to_le_bytes`, …); call the
/// trait's as `Ieee::sqrt(x, mode)`.
pub trait Ieee: Copy + Sized {
    /// Storage width in bytes.
    const BYTES: usize;
    /// The exponent field width, w in IEEE 754-2019 Table 3.5.
    const EXPONENT_BITS: u32;
    /// The trailing significand field width, t = p − 1.
    const FRACTION_BITS: u32;
    /// The CrossQL type name, for errors.
    const TYPE_NAME: &'static str;

    /// The bit pattern, zero-extended to 256 bits.
    fn to_bits256(self) -> U256;
    /// The value with this bit pattern (the bits above the width are ignored).
    fn from_bits256(bits: U256) -> Self;

    /// The bit pattern, little-endian, `BYTES` long.
    fn to_le_bytes(self) -> Vec<u8> {
        self.to_bits256().to_le_bytes()[..Self::BYTES].to_vec()
    }

    /// The value of a little-endian bit pattern.
    ///
    /// # Panics
    ///
    /// If `b` is not `BYTES` long.
    fn from_le_bytes(b: &[u8]) -> Self {
        assert_eq!(
            b.len(),
            Self::BYTES,
            "{} takes {} bytes",
            Self::TYPE_NAME,
            Self::BYTES
        );
        let mut full = [0u8; 32];
        full[..b.len()].copy_from_slice(b);
        Self::from_bits256(U256::from_le_bytes(full))
    }

    fn is_nan(self) -> bool {
        soft::is_nan(format::<Self>(), self.to_bits256())
    }

    fn is_sign_negative(self) -> bool {
        soft::is_negative(format::<Self>(), self.to_bits256())
    }

    /// +0 for −0, the canonical quiet NaN (positive, payload only the quiet bit) for any NaN, else itself.
    fn canonical(self) -> Self {
        let f = format::<Self>();
        let bits = self.to_bits256();
        if soft::is_nan(f, bits) {
            Self::from_bits256(soft::default_nan(f))
        } else if bits == soft::zero(f, true) {
            Self::from_bits256(U256::ZERO)
        } else {
            self
        }
    }

    /// The canonical text: `NaN`, `Infinity`, `-Infinity`, `-0`, or the shortest decimal that reads back to the
    /// same value (the closest to the value when several are that short; of two equally close, the one whose last
    /// digit is even, as ECMA-262's Number::toString chooses), in scientific notation `d.ddde±x` when the
    /// decimal exponent x is below −5 or above 20, and plain otherwise (`0.1`, `1e+21`, `1.5e-7`).
    fn to_text(self) -> String {
        float_text::to_text(format::<Self>(), self.to_bits256())
    }

    /// The exact hexadecimal-significand text (IEEE 754-2019, 5.12.3), normalized: `0x1.8p+1` for 3,
    /// `-0x1p-1074` for the negative smallest binary64 subnormal, `0x0p+0` and `-0x0p+0` for the zeros,
    /// `Infinity` and `-Infinity`. Every NaN has an exact form, its payload being the trailing significand without
    /// the quiet bit, in lowercase hexadecimal with no leading zeros (`0x0` for zero): `NaN` for the default NaN
    /// (positive, quiet, payload 0), `[-]NaN(0x123)` for any other quiet NaN (`-NaN(0x0)` included), and
    /// `[-]sNaN(0x7ffffffffffff)` for a signaling NaN. `-NaN` is also read, as `-NaN(0x0)`. So every
    /// bit pattern has a text that [`Ieee::parse`] reads back to the same bits.
    fn to_hex_text(self) -> String {
        float_text::to_hex(format::<Self>(), self.to_bits256())
    }

    /// Parses decimal in every spelling of a CrossQL numeric literal with an optional `+` or `-` (`1`, `+1.5`,
    /// `007`, `.5`, `5.`, `1.e5`, `2E-3`; correctly rounded), `Infinity`, `-Infinity`, the exact NaN forms of
    /// [`Ieee::to_hex_text`] (`NaN`, `-NaN(0x0)`, `NaN(0x123)`, `-sNaN(0x7ffffffffffff)`, …, and `-NaN`; no `+`
    /// before a NaN or an infinity) or hexadecimal (`0x1.8p+1`, exact or
    /// correctly rounded), rounding to nearest, ties to even.
    fn parse(text: &str) -> Result<Self, ValueError> {
        Self::parse_rounded(text, RoundingMode::ToEven)
    }

    /// [`Ieee::parse`], rounding with `mode`.
    fn parse_rounded(text: &str, mode: RoundingMode) -> Result<Self, ValueError> {
        float_text::parse(format::<Self>(), text, mode)
            .map(Self::from_bits256)
            .map_err(|reason| ValueError::Parse {
                ty: Self::TYPE_NAME,
                text: text.to_string(),
                reason,
            })
    }

    /// The IEEE 754 comparison: `None` when either is NaN; −0 equals +0.
    fn ieee_cmp(self, other: Self) -> Option<Ordering> {
        soft::compare(format::<Self>(), self.to_bits256(), other.to_bits256())
    }

    /// The value in another format, rounded with `mode` (IEEE 754-2019, 5.4.2, convertFormat). A NaN keeps its
    /// sign and the top bits of its payload and is quieted.
    fn convert<T: Ieee>(self, mode: RoundingMode) -> T {
        T::from_bits256(soft::convert(
            format::<Self>(),
            format::<T>(),
            self.to_bits256(),
            mode,
        ))
    }

    /// The nearest `f64` (ties to even).
    fn to_f64(self) -> f64 {
        self.convert(RoundingMode::ToEven)
    }

    /// The `f64`'s value, exact when it fits and rounded to nearest (ties to even) otherwise.
    fn from_f64(v: f64) -> Self {
        v.convert(RoundingMode::ToEven)
    }

    /// The integer, rounded to nearest (ties to even); 0 is +0.
    fn from_i128(v: i128) -> Self {
        let f = format::<Self>();
        Self::from_bits256(soft::from_int(
            f,
            v < 0,
            &Big::from_u128(v.unsigned_abs()),
            RoundingMode::ToEven,
        ))
    }

    /// The integer, rounded to nearest (ties to even); 0 is +0.
    fn from_i256(v: I256) -> Self {
        let f = format::<Self>();
        let mag = Big::from_u256(v.unsigned_abs());
        Self::from_bits256(soft::from_int(
            f,
            v.is_negative(),
            &mag,
            RoundingMode::ToEven,
        ))
    }

    /// The integer, rounded to nearest (ties to even); 0 is +0.
    fn from_u256(v: U256) -> Self {
        Self::from_bits256(soft::from_int(
            format::<Self>(),
            false,
            &Big::from_u256(v),
            RoundingMode::ToEven,
        ))
    }

    /// The value truncated toward zero; `OutOfRange` for NaN, an infinity, or a value outside `INT256`.
    fn to_i256(self) -> Result<I256, ValueError> {
        let (neg, mag) = soft::to_int(format::<Self>(), self.to_bits256(), 256).ok_or(
            ValueError::OutOfRange {
                ty: "INT256",
                reason: "NaN, infinite, or outside -2^255 to 2^255 - 1",
            },
        )?;
        let mag = mag.to_u256().expect("at most 256 bits");
        I256::from_sign_magnitude(neg, mag)
    }

    /// The value truncated toward zero; `OutOfRange` for NaN, an infinity, or a value outside `UINT256` (a
    /// negative value above −1 truncates to 0).
    fn to_u256(self) -> Result<U256, ValueError> {
        let range = ValueError::OutOfRange {
            ty: "UINT256",
            reason: "NaN, infinite, negative, or above 2^256 - 1",
        };
        let (neg, mag) =
            soft::to_int(format::<Self>(), self.to_bits256(), 256).ok_or(range.clone())?;
        if neg {
            return Err(range);
        }
        Ok(mag.to_u256().expect("at most 256 bits"))
    }

    /// The decimal's value, rounded with `mode`.
    fn from_decimal(d: Decimal, mode: RoundingMode) -> Self {
        let f = format::<Self>();
        let mag = Big::from_u128(d.coefficient().unsigned_abs());
        if mag.is_zero() {
            return Self::from_bits256(soft::zero(f, false));
        }
        let den = Big::pow10(u64::from(d.scale()));
        Self::from_bits256(soft::round_ratio(f, d.is_negative(), &mag, &den, 0, mode))
    }

    /// The value as a `DECIMAL` at scale `scale`, rounded with `mode`. `OutOfRange` for NaN, an infinity, a
    /// scale above 38 or a result that needs more than 38 digits. −0 gives 0.
    fn to_decimal(self, scale: u8, mode: RoundingMode) -> Result<Decimal, ValueError> {
        let range = |reason| ValueError::OutOfRange {
            ty: "DECIMAL",
            reason,
        };
        if u64::from(scale) > MAX_DECIMAL_DIGITS {
            return Err(range("scale above 38"));
        }
        let (neg, class) = soft::unpack(format::<Self>(), self.to_bits256());
        let (m, e) = match class {
            soft::Class::Nan | soft::Class::Inf => return Err(range("NaN or infinite")),
            soft::Class::Zero => return Decimal::new(0, scale),
            soft::Class::Finite(m, e) => (m, e),
        };
        // coefficient = m × 2^e × 10^scale, rounded. 10^38 < 2^127, so anything at or above 2^128 is too big.
        if e + m.bit_len() as i64 + 4 * i64::from(scale) > 128 + 4 * 38 {
            return Err(range("more than 38 digits"));
        }
        let num = m.mul(&Big::pow10(u64::from(scale)));
        let q = if e >= 0 {
            num.shl(e as u64)
        } else {
            let den = Big::one().shl((-e) as u64);
            let (q, r) = num.divmod(&den);
            let (half, rest) = (r.bit((-e - 1) as u64), r.any_below((-e - 1) as u64));
            if mode.rounds_up(neg, q.is_odd(), half, rest) {
                q.add_u64(1)
            } else {
                q
            }
        };
        let mag = q
            .to_u128()
            .filter(|&m| m < 10u128.pow(38))
            .ok_or(range("more than 38 digits"))? as i128;
        Decimal::new(if neg { -mag } else { mag }, scale)
    }

    /// −self: the sign bit flipped, NaNs included (IEEE 754-2019, 5.5.1, negate).
    fn negate(self) -> Self {
        Self::from_bits256(soft::negate(format::<Self>(), self.to_bits256()))
    }

    fn add(self, other: Self, mode: RoundingMode) -> Self {
        Self::from_bits256(soft::add(
            format::<Self>(),
            self.to_bits256(),
            other.to_bits256(),
            mode,
        ))
    }

    fn sub(self, other: Self, mode: RoundingMode) -> Self {
        Self::from_bits256(soft::sub(
            format::<Self>(),
            self.to_bits256(),
            other.to_bits256(),
            mode,
        ))
    }

    fn mul(self, other: Self, mode: RoundingMode) -> Self {
        Self::from_bits256(soft::mul(
            format::<Self>(),
            self.to_bits256(),
            other.to_bits256(),
            mode,
        ))
    }

    fn div(self, other: Self, mode: RoundingMode) -> Self {
        Self::from_bits256(soft::div(
            format::<Self>(),
            self.to_bits256(),
            other.to_bits256(),
            mode,
        ))
    }

    fn sqrt(self, mode: RoundingMode) -> Self {
        Self::from_bits256(soft::sqrt(format::<Self>(), self.to_bits256(), mode))
    }

    /// (self × b) + c, rounded once (IEEE 754-2019, 5.4.1, fusedMultiplyAdd).
    fn fma(self, b: Self, c: Self, mode: RoundingMode) -> Self {
        let f = format::<Self>();
        Self::from_bits256(soft::fma(
            f,
            self.to_bits256(),
            b.to_bits256(),
            c.to_bits256(),
            mode,
        ))
    }
}

fn format<T: Ieee>() -> Format {
    Format {
        ebits: T::EXPONENT_BITS,
        fbits: T::FRACTION_BITS,
    }
}

impl Ieee for F16 {
    const BYTES: usize = 2;
    const EXPONENT_BITS: u32 = 5;
    const FRACTION_BITS: u32 = 10;
    const TYPE_NAME: &'static str = "FLOAT16";
    fn to_bits256(self) -> U256 {
        U256::from_u64(u64::from(self.0))
    }
    fn from_bits256(bits: U256) -> F16 {
        F16(bits.0[0] as u16)
    }
}

impl Ieee for f32 {
    const BYTES: usize = 4;
    const EXPONENT_BITS: u32 = 8;
    const FRACTION_BITS: u32 = 23;
    const TYPE_NAME: &'static str = "FLOAT32";
    fn to_bits256(self) -> U256 {
        U256::from_u64(u64::from(self.to_bits()))
    }
    fn from_bits256(bits: U256) -> f32 {
        f32::from_bits(bits.0[0] as u32)
    }
}

impl Ieee for f64 {
    const BYTES: usize = 8;
    const EXPONENT_BITS: u32 = 11;
    const FRACTION_BITS: u32 = 52;
    const TYPE_NAME: &'static str = "FLOAT64";
    fn to_bits256(self) -> U256 {
        U256::from_u64(self.to_bits())
    }
    fn from_bits256(bits: U256) -> f64 {
        f64::from_bits(bits.0[0])
    }
    fn to_f64(self) -> f64 {
        self
    }
    fn from_f64(v: f64) -> f64 {
        v
    }
}

impl Ieee for F128 {
    const BYTES: usize = 16;
    const EXPONENT_BITS: u32 = 15;
    const FRACTION_BITS: u32 = 112;
    const TYPE_NAME: &'static str = "FLOAT128";
    fn to_bits256(self) -> U256 {
        U256::from(self.0)
    }
    fn from_bits256(bits: U256) -> F128 {
        F128(u128::from(bits.0[0]) | (u128::from(bits.0[1]) << 64))
    }
}

impl Ieee for F256 {
    const BYTES: usize = 32;
    const EXPONENT_BITS: u32 = 19;
    const FRACTION_BITS: u32 = 236;
    const TYPE_NAME: &'static str = "FLOAT256";
    fn to_bits256(self) -> U256 {
        self.0
    }
    fn from_bits256(bits: U256) -> F256 {
        F256(bits)
    }
}

macro_rules! display_via_text {
    ($($t:ty),*) => {$(
        impl std::fmt::Display for $t {
            /// The canonical text ([`Ieee::to_text`]).
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&Ieee::to_text(*self))
            }
        }
    )*};
}
display_via_text!(F16, F128, F256);
