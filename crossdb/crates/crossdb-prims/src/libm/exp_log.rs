//! `exp`, `ln` and `log10`: fdlibm's `e_exp.c`, `e_log.c` and (as FreeBSD's msun and musl revised it) `e_log10.c`.

use super::{from_words, hi, scalbn, trunc_lo};

const LN2_HI: f64 = 6.931_471_803_691_238_164_90e-01; // 0x3FE62E42 FEE00000
const LN2_LO: f64 = 1.908_214_929_270_587_700_02e-10; // 0x3DEA39EF 35793C76
const INVLN2: f64 = 1.442_695_040_888_963_387_00e+00; // 0x3FF71547 652B82FE
pub(super) const P1: f64 = 1.666_666_666_666_660_190_37e-01; // 0x3FC55555 5555553E
pub(super) const P2: f64 = -2.777_777_777_701_559_338_42e-03; // 0xBF66C16C 16BEBD93
pub(super) const P3: f64 = 6.613_756_321_437_934_361_17e-05; // 0x3F11566A AF25DE2C
pub(super) const P4: f64 = -1.653_390_220_546_525_153_90e-06; // 0xBEBBBD41 C5D26BF1
pub(super) const P5: f64 = 4.138_136_797_057_238_460_39e-08; // 0x3E663769 72BEA4D0

/// e raised to `x`, within 1 ulp. exp(±0) = 1, exp(-∞) = +0, exp(+∞) = +∞; overflows to +∞ above about 709.78.
pub fn exp(mut x: f64) -> f64 {
    let hx = hi(x);
    let negative = hx >> 31 != 0;
    let hx = hx & 0x7fff_ffff;
    if hx >= 0x4086_232b {
        // |x| >= 708.39 or NaN.
        if x.is_nan() {
            return x;
        }
        if x > 709.782_712_893_383_973_096 {
            return x * f64::from_bits(0x7fe0_0000_0000_0000); // overflow to +∞ (or +∞ itself)
        }
        if x < -745.133_219_101_941_108_42 {
            return 0.0; // underflow to +0 (or exp(-∞))
        }
    }
    // Reduce: x = k ln2 + r, |r| <= 0.5 ln2, r carried as hi - lo.
    let (k, hi_part, lo_part) = if hx > 0x3fd6_2e42 {
        // |x| > 0.5 ln2.
        let k = if hx >= 0x3ff0_a2b2 {
            // |x| >= 1.5 ln2.
            (INVLN2 * x + if negative { -0.5 } else { 0.5 }) as i32
        } else if negative {
            -1
        } else {
            1
        };
        let kf = k as f64;
        let h = x - kf * LN2_HI; // exact: k ln2_hi has trailing zeros
        let l = kf * LN2_LO;
        x = h - l;
        (k, h, l)
    } else if hx > 0x3e30_0000 {
        // 2^-28 < |x| <= 0.5 ln2.
        (0, x, 0.0)
    } else {
        return 1.0 + x; // |x| <= 2^-28
    };
    // exp(r) = 1 + r + r c / (2 - c), with c the Remez approximation of r - r^2 (...).
    let xx = x * x;
    let c = x - xx * (P1 + xx * (P2 + xx * (P3 + xx * (P4 + xx * P5))));
    let y = 1.0 + (x * c / (2.0 - c) - lo_part + hi_part);
    if k == 0 { y } else { scalbn(y, k) }
}

const LG1: f64 = 6.666_666_666_666_735_130e-01; // 0x3FE55555 55555593
const LG2: f64 = 3.999_999_999_940_941_908e-01; // 0x3FD99999 9997FA04
const LG3: f64 = 2.857_142_874_366_239_149e-01; // 0x3FD24924 94229359
const LG4: f64 = 2.222_219_843_214_978_396e-01; // 0x3FCC71C5 1D8E78AF
const LG5: f64 = 1.818_357_216_161_805_012e-01; // 0x3FC74664 96CB03DE
const LG6: f64 = 1.531_383_769_920_937_332e-01; // 0x3FC39A09 D078C69F
const LG7: f64 = 1.479_819_860_511_658_591e-01; // 0x3FC2F112 DF3E5244

/// The reduction both logarithms share: x = 2^k (1 + f), √2/2 < 1 + f < √2. `Err` carries the result of a special
/// case (±0, negative, ∞, NaN, 1).
fn reduce(mut x: f64) -> Result<(i32, f64), f64> {
    let mut u = x.to_bits();
    let mut hx = (u >> 32) as u32;
    let mut k = 0i32;
    if hx < 0x0010_0000 || hx >> 31 != 0 {
        if u << 1 == 0 {
            return Err(-1.0 / (x * x)); // log(±0) = -∞
        }
        if hx >> 31 != 0 {
            return Err(f64::NAN); // log(negative) = NaN
        }
        // Subnormal: scale up.
        k -= 54;
        x *= f64::from_bits(0x4350_0000_0000_0000); // 2^54
        u = x.to_bits();
        hx = (u >> 32) as u32;
    } else if hx >= 0x7ff0_0000 {
        return Err(x); // +∞ or NaN
    } else if hx == 0x3ff0_0000 && u << 32 == 0 {
        return Err(0.0); // log(1) = +0
    }
    // Reduce x into [√2/2, √2].
    hx += 0x3ff0_0000 - 0x3fe6_a09e;
    k += (hx >> 20) as i32 - 0x3ff;
    hx = (hx & 0x000f_ffff) + 0x3fe6_a09e;
    let x = from_words(hx, u as u32);
    Ok((k, x - 1.0))
}

/// The polynomial part: with s = f / (2 + f), returns (hfsq, s, R) where log(1 + f) = f - hfsq + s (hfsq + R).
fn kernel(f: f64) -> (f64, f64, f64) {
    let hfsq = 0.5 * f * f;
    let s = f / (2.0 + f);
    let z = s * s;
    let w = z * z;
    let t1 = w * (LG2 + w * (LG4 + w * LG6));
    let t2 = z * (LG1 + w * (LG3 + w * (LG5 + w * LG7)));
    (hfsq, s, t2 + t1)
}

/// The natural logarithm of `x`, within 1 ulp. ln(±0) = -∞, ln(1) = +0, ln(+∞) = +∞; NaN when x < 0.
pub fn ln(x: f64) -> f64 {
    let (k, f) = match reduce(x) {
        Ok(v) => v,
        Err(special) => return special,
    };
    let (hfsq, s, r) = kernel(f);
    let dk = k as f64;
    s * (hfsq + r) + dk * LN2_LO - hfsq + f + dk * LN2_HI
}

const IVLN10HI: f64 = 4.342_944_818_781_688_809_39e-01; // 0x3FDBCB7B 15200000
const IVLN10LO: f64 = 2.508_294_671_164_527_522_98e-11; // 0x3DBB9438 CA9AADD5
const LOG10_2HI: f64 = 3.010_299_956_636_117_713_06e-01; // 0x3FD34413 509F6000
const LOG10_2LO: f64 = 3.694_239_077_158_930_786_16e-13; // 0x3D59FEF3 11F12B36

/// The base-10 logarithm of `x`, within 1 ulp. log10(±0) = -∞, log10(1) = +0, log10(+∞) = +∞; NaN when x < 0.
pub fn log10(x: f64) -> f64 {
    let (k, f) = match reduce(x) {
        Ok(v) => v,
        Err(special) => return special,
    };
    let (hfsq, s, r) = kernel(f);
    // hi + lo = f - hfsq + s (hfsq + R) ~ log(1 + f), with hi's low word cleared so hi * IVLN10HI is exact.
    let h = trunc_lo(f - hfsq);
    let l = f - h - hfsq + s * (hfsq + r);
    // val_hi + val_lo ~ log10(1 + f) + k log10(2).
    let mut val_hi = h * IVLN10HI;
    let dk = k as f64;
    let y = dk * LOG10_2HI;
    let mut val_lo = dk * LOG10_2LO + (l + h) * IVLN10LO + l * IVLN10HI;
    // Add y with extra precision: not needed for the error bound (no large cancellation near √2 or √2/2), but it
    // lowers the error for many arguments (msun's comment).
    let w = y + val_hi;
    val_lo += (y - w) + val_hi;
    val_hi = w;
    val_lo + val_hi
}

#[cfg(test)]
mod tests {
    use super::*;
    #[allow(unused_imports)]
    use crate::libm::{from_words, lo};

    #[test]
    fn the_coefficients_match_their_published_bits() {
        let words = |x: f64| (hi(x), lo(x));
        assert_eq!(words(LN2_HI), (0x3FE62E42, 0xFEE00000));
        assert_eq!(words(LN2_LO), (0x3DEA39EF, 0x35793C76));
        assert_eq!(words(INVLN2), (0x3FF71547, 0x652B82FE));
        assert_eq!(words(P1), (0x3FC55555, 0x5555553E));
        assert_eq!(words(P2), (0xBF66C16C, 0x16BEBD93));
        assert_eq!(words(P3), (0x3F11566A, 0xAF25DE2C));
        assert_eq!(words(P4), (0xBEBBBD41, 0xC5D26BF1));
        assert_eq!(words(P5), (0x3E663769, 0x72BEA4D0));
        assert_eq!(words(LG1), (0x3FE55555, 0x55555593));
        assert_eq!(words(LG2), (0x3FD99999, 0x9997FA04));
        assert_eq!(words(LG3), (0x3FD24924, 0x94229359));
        assert_eq!(words(LG4), (0x3FCC71C5, 0x1D8E78AF));
        assert_eq!(words(LG5), (0x3FC74664, 0x96CB03DE));
        assert_eq!(words(LG6), (0x3FC39A09, 0xD078C69F));
        assert_eq!(words(LG7), (0x3FC2F112, 0xDF3E5244));
        assert_eq!(words(IVLN10HI), (0x3FDBCB7B, 0x15200000));
        assert_eq!(words(IVLN10LO), (0x3DBB9438, 0xCA9AADD5));
        assert_eq!(words(LOG10_2HI), (0x3FD34413, 0x509F6000));
        assert_eq!(words(LOG10_2LO), (0x3D59FEF3, 0x11F12B36));
    }
}
