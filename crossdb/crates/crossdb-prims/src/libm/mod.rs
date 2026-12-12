//! CrossDB's own elementary functions (DB 18, JAM-745 decision 104): `sin`, `cos`, `tan`, `asin`, `acos`, `atan`,
//! `atan2`, `exp`, `ln`, `log10` and `pow` on `f64`.
//!
//! Each one implements the algorithm of Sun's fdlibm 5.3 (the Freely Distributable Math Library,
//! <https://www.netlib.org/fdlibm/>), as FreeBSD's msun and musl carry it on: the same argument reduction, the same
//! polynomial or rational approximations and the same coefficients. fdlibm states an error below 1 ulp for each of
//! them. The code uses only IEEE 754 basic operations (`+`, `-`, `*`, `/`, comparisons, conversions between `f64`
//! and integers, and bit access), plus `f64::sqrt` and `f64::floor`, which IEEE 754 also requires to be exact
//! (correctly rounded). Rust never fuses a multiply and an add into an FMA unless asked (`f64::mul_add`), and its
//! `f64` arithmetic is IEEE 754 binary64 with round to nearest on every target CrossDB builds for, so every result
//! is the same bit pattern on every platform. That is the point of the module: `f64::sin` and its kin call the
//! platform's C library, whose results differ between platforms, so a stored or indexed value computed by them could
//! differ between a writer on Linux and one on Windows.
//!
//! The tests check every special case of C11 Annex F (ISO/IEC 9899:2011, F.10) for these functions exactly,
//! require every round-to-nearest vector of libc-test's `sanity`, `special` and `ucb` sets
//! (`crossdb/data/libc-test/`) to be within 1 ulp of its exact value, and compare each function with the platform's
//! on a million seeded inputs (`tests/libm.rs`).
//!
//! NaN results are a quiet NaN; their sign and payload are not specified (Annex F does not specify them either).
//!
//! The coefficients keep fdlibm's published decimal digits, more than a double holds, so each can be traced to the
//! source; each module's tests check every one against fdlibm's hexadecimal words. Hence the two lint allowances.
#![allow(clippy::excessive_precision, clippy::approx_constant)]

mod exp_log;
mod inv;
mod pow;
mod trig;

pub use exp_log::{exp, ln, log10};
pub use inv::{acos, asin, atan, atan2};
pub use pow::pow;
pub use trig::{cos, sin, tan};

/// The high 32 bits of `x`: its sign, exponent and top 20 bits of fraction.
#[inline]
fn hi(x: f64) -> u32 {
    (x.to_bits() >> 32) as u32
}

/// The low 32 bits of `x`'s fraction.
#[inline]
fn lo(x: f64) -> u32 {
    x.to_bits() as u32
}

/// The `f64` with high word `h` and low word `l`.
#[inline]
fn from_words(h: u32, l: u32) -> f64 {
    f64::from_bits(((h as u64) << 32) | l as u64)
}

/// `x` with its low word cleared: its top 21 significant bits, so products of two such values are exact.
#[inline]
fn trunc_lo(x: f64) -> f64 {
    f64::from_bits(x.to_bits() & 0xffff_ffff_0000_0000)
}

/// `x` with its high word replaced by `h`.
#[inline]
fn with_hi(x: f64, h: u32) -> f64 {
    from_words(h, lo(x))
}

/// `x * 2^n`, computed exactly when the result is normal (C's `scalbn`, as musl writes it).
fn scalbn(x: f64, mut n: i32) -> f64 {
    let x1p1023 = f64::from_bits(0x7fe0_0000_0000_0000);
    let x1p53 = f64::from_bits(0x4340_0000_0000_0000);
    let x1p_1022 = f64::from_bits(0x0010_0000_0000_0000);
    let mut y = x;
    if n > 1023 {
        y *= x1p1023;
        n -= 1023;
        if n > 1023 {
            y *= x1p1023;
            n -= 1023;
            if n > 1023 {
                n = 1023;
            }
        }
    } else if n < -1022 {
        // Scale by 2^(-1022+53) so the final multiply rounds only once, into the subnormals.
        y *= x1p_1022 * x1p53;
        n += 1022 - 53;
        if n < -1022 {
            y *= x1p_1022 * x1p53;
            n += 1022 - 53;
            if n < -1022 {
                n = -1022;
            }
        }
    }
    y * f64::from_bits(((0x3ff + n) as u64) << 52)
}

/// 2^-120 as fdlibm's `0x1p-120f`: added to a result to make it inexact without changing it.
const TINY: f64 = f64::from_bits(0x3870_0000_0000_0000);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalbn_scales_into_and_out_of_the_subnormals() {
        assert_eq!(scalbn(1.0, 10), 1024.0);
        assert_eq!(scalbn(1.0, -1074), f64::from_bits(1));
        assert_eq!(scalbn(1.0, -1075), 0.0);
        assert_eq!(scalbn(1.5, 1023), f64::from_bits(0x7fe8_0000_0000_0000));
        assert_eq!(scalbn(1.0, 1024), f64::INFINITY);
        assert_eq!(
            scalbn(f64::MIN_POSITIVE, 2000),
            f64::from_bits(0x7d10_0000_0000_0000)
        );
        assert_eq!(
            scalbn(f64::MAX, -2000),
            f64::from_bits(0x02ef_ffff_ffff_ffff)
        );
        assert_eq!(TINY, 2f64.powi(-120));
    }
}
