//! `asin`, `acos`, `atan` and `atan2`: fdlibm's `e_asin.c`, `e_acos.c`, `s_atan.c` and `e_atan2.c`.

use super::{TINY, hi, lo, trunc_lo};

const PIO2_HI: f64 = 1.570_796_326_794_896_558_00e+00; // 0x3FF921FB 54442D18
const PIO2_LO: f64 = 6.123_233_995_736_766_035_87e-17; // 0x3C91A626 33145C07
const PS0: f64 = 1.666_666_666_666_666_574_15e-01; // 0x3FC55555 55555555
const PS1: f64 = -3.255_658_186_224_009_154_05e-01; // 0xBFD4D612 03EB6F7D
const PS2: f64 = 2.012_125_321_348_629_258_81e-01; // 0x3FC9C155 0E884455
const PS3: f64 = -4.005_553_450_067_941_140_27e-02; // 0xBFA48228 B5688F3B
const PS4: f64 = 7.915_349_942_898_145_321_76e-04; // 0x3F49EFE0 7501B288
const PS5: f64 = 3.479_331_075_960_211_675_70e-05; // 0x3F023DE1 0DFDF709
const QS1: f64 = -2.403_394_911_734_414_218_78e+00; // 0xC0033A27 1C8A2D4B
const QS2: f64 = 2.020_945_760_233_505_694_71e+00; // 0x40002AE5 9C598AC8
const QS3: f64 = -6.882_839_716_054_532_930_30e-01; // 0xBFE6066C 1B8D0159
const QS4: f64 = 7.703_815_055_590_193_527_91e-02; // 0x3FB3B8C5 B12E9282

/// The rational approximation of (asin(√z) - √z) / √z^3 on [0, 0.25].
fn r(z: f64) -> f64 {
    let p = z * (PS0 + z * (PS1 + z * (PS2 + z * (PS3 + z * (PS4 + z * PS5)))));
    let q = 1.0 + z * (QS1 + z * (QS2 + z * (QS3 + z * QS4)));
    p / q
}

/// The arcsine of `x` in [-π/2, π/2], within 1 ulp. asin(±0) = ±0; NaN when |x| > 1.
pub fn asin(x: f64) -> f64 {
    let hx = hi(x);
    let ix = hx & 0x7fff_ffff;
    if ix >= 0x3ff0_0000 {
        // |x| >= 1 or NaN.
        if (ix - 0x3ff0_0000) | lo(x) == 0 {
            return x * PIO2_HI + TINY; // asin(±1) = ±π/2, inexact
        }
        return f64::NAN; // |x| > 1
    }
    if ix < 0x3fe0_0000 {
        // |x| < 0.5.
        if (0x0010_0000..0x3e50_0000).contains(&ix) {
            return x; // 2^-1022 <= |x| < 2^-26
        }
        return x + x * r(x * x);
    }
    // 0.5 <= |x| < 1: asin(x) = π/2 - 2 asin(√((1-|x|)/2)).
    let z = (1.0 - x.abs()) * 0.5;
    let s = z.sqrt();
    let rz = r(z);
    let y = if ix >= 0x3fef_3333 {
        // |x| > 0.975.
        PIO2_HI - (2.0 * (s + s * rz) - PIO2_LO)
    } else {
        // f + c = √z.
        let f = trunc_lo(s);
        let c = (z - f * f) / (s + f);
        0.5 * PIO2_HI - (2.0 * s * rz - (PIO2_LO - 2.0 * c) - (0.5 * PIO2_HI - 2.0 * f))
    };
    if hx >> 31 != 0 { -y } else { y }
}

/// The arccosine of `x` in [0, π], within 1 ulp. acos(1) = +0; NaN when |x| > 1.
pub fn acos(x: f64) -> f64 {
    let hx = hi(x);
    let ix = hx & 0x7fff_ffff;
    if ix >= 0x3ff0_0000 {
        if (ix - 0x3ff0_0000) | lo(x) == 0 {
            if hx >> 31 != 0 {
                return 2.0 * PIO2_HI + TINY; // acos(-1) = π
            }
            return 0.0; // acos(1) = 0
        }
        return f64::NAN; // |x| > 1
    }
    if ix < 0x3fe0_0000 {
        // |x| < 0.5.
        if ix <= 0x3c60_0000 {
            return PIO2_HI + TINY; // |x| < 2^-57
        }
        return PIO2_HI - (x - (PIO2_LO - x * r(x * x)));
    }
    if hx >> 31 != 0 {
        // x < -0.5: acos(x) = π - 2 asin(√((1+x)/2)).
        let z = (1.0 + x) * 0.5;
        let s = z.sqrt();
        let w = r(z) * s - PIO2_LO;
        return 2.0 * (PIO2_HI - (s + w));
    }
    // x > 0.5: acos(x) = 2 asin(√((1-x)/2)).
    let z = (1.0 - x) * 0.5;
    let s = z.sqrt();
    let df = trunc_lo(s);
    let c = (z - df * df) / (s + df);
    let w = r(z) * s + c;
    2.0 * (df + w)
}

const ATANHI: [f64; 4] = [
    4.636_476_090_008_060_935_15e-01, // atan(0.5) hi, 0x3FDDAC67 0561BB4F
    7.853_981_633_974_482_789_99e-01, // atan(1.0) hi, 0x3FE921FB 54442D18
    9.827_937_232_473_290_540_82e-01, // atan(1.5) hi, 0x3FEF730B D281F69B
    1.570_796_326_794_896_558_00e+00, // atan(inf) hi, 0x3FF921FB 54442D18
];
const ATANLO: [f64; 4] = [
    2.269_877_745_296_168_709_24e-17, // atan(0.5) lo, 0x3C7A2B7F 222F65E2
    3.061_616_997_868_383_017_93e-17, // atan(1.0) lo, 0x3C81A626 33145C07
    1.390_331_103_123_099_845_16e-17, // atan(1.5) lo, 0x3C700788 7AF0CBBD
    6.123_233_995_736_766_035_87e-17, // atan(inf) lo, 0x3C91A626 33145C07
];
const AT: [f64; 11] = [
    3.333_333_333_333_293_180_27e-01,  // 0x3FD55555 5555550D
    -1.999_999_999_987_648_324_76e-01, // 0xBFC99999 9998EBC4
    1.428_571_427_250_346_637_11e-01,  // 0x3FC24924 920083FF
    -1.111_111_040_546_235_578_80e-01, // 0xBFBC71C6 FE231671
    9.090_887_133_436_506_561_96e-02,  // 0x3FB745CD C54C206E
    -7.691_876_205_044_829_994_95e-02, // 0xBFB3B0F2 AF749A6D
    6.661_073_137_387_531_206_69e-02,  // 0x3FB10D66 A0D03D51
    -5.833_570_133_790_573_486_45e-02, // 0xBFADDE2D 52DEFD9A
    4.976_877_994_615_932_360_17e-02,  // 0x3FA97B4B 24760DEB
    -3.653_157_274_421_691_552_70e-02, // 0xBFA2B444 2C6A6C2F
    1.628_582_011_536_578_236_23e-02,  // 0x3F90AD3A E322DA11
];

/// The arctangent of `x` in [-π/2, π/2], within 1 ulp. atan(±0) = ±0; atan(±∞) = ±π/2.
pub fn atan(x: f64) -> f64 {
    let hx = hi(x);
    let negative = hx >> 31 != 0;
    let ix = hx & 0x7fff_ffff;
    if ix >= 0x4410_0000 {
        // |x| >= 2^66.
        if x.is_nan() {
            return x;
        }
        let z = ATANHI[3] + TINY;
        return if negative { -z } else { z };
    }
    let (id, x) = if ix < 0x3fdc_0000 {
        // |x| < 0.4375.
        if ix < 0x3e40_0000 {
            return x; // |x| < 2^-27
        }
        (None, x)
    } else {
        let x = x.abs();
        if ix < 0x3ff3_0000 {
            // |x| < 1.1875.
            if ix < 0x3fe6_0000 {
                (Some(0), (2.0 * x - 1.0) / (2.0 + x)) // 7/16 <= |x| < 11/16
            } else {
                (Some(1), (x - 1.0) / (x + 1.0)) // 11/16 <= |x| < 19/16
            }
        } else if ix < 0x4003_8000 {
            (Some(2), (x - 1.5) / (1.0 + 1.5 * x)) // |x| < 2.4375
        } else {
            (Some(3), -1.0 / x) // 2.4375 <= |x| < 2^66
        }
    };
    let z = x * x;
    let w = z * z;
    // Break the sum of AT[i] z^(i+1) into odd and even polynomials.
    let s1 = z * (AT[0] + w * (AT[2] + w * (AT[4] + w * (AT[6] + w * (AT[8] + w * AT[10])))));
    let s2 = w * (AT[1] + w * (AT[3] + w * (AT[5] + w * (AT[7] + w * AT[9]))));
    let Some(id) = id else {
        return x - x * (s1 + s2);
    };
    let z = ATANHI[id] - ((x * (s1 + s2) - ATANLO[id]) - x);
    if negative { -z } else { z }
}

const PI: f64 = 3.141_592_653_589_793_116_0e+00; // 0x400921FB 54442D18
const PI_LO: f64 = 1.224_646_799_147_353_177_2e-16; // 0x3CA1A626 33145C07

/// The angle of the point (x, y) from the positive x axis, in [-π, π], within 1 ulp, with every special case of
/// C11 Annex F.10.1.4 (for example atan2(±0, -0) = ±π and atan2(±∞, -∞) = ±3π/4).
pub fn atan2(y: f64, x: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        return x + y;
    }
    let (mut ix, lx) = (hi(x), lo(x));
    let (mut iy, ly) = (hi(y), lo(y));
    if ix.wrapping_sub(0x3ff0_0000) | lx == 0 {
        return atan(y); // x = 1.0
    }
    let m = ((iy >> 31) & 1) | ((ix >> 30) & 2); // 2 * sign(x) + sign(y)
    ix &= 0x7fff_ffff;
    iy &= 0x7fff_ffff;
    if iy | ly == 0 {
        // y = ±0.
        return match m {
            0 | 1 => y, // atan2(±0, +anything) = ±0
            2 => PI,    // atan2(+0, -anything) = π
            _ => -PI,   // atan2(-0, -anything) = -π
        };
    }
    if ix | lx == 0 {
        // x = ±0.
        return if m & 1 != 0 { -PI / 2.0 } else { PI / 2.0 };
    }
    if ix == 0x7ff0_0000 {
        // x = ±∞.
        return if iy == 0x7ff0_0000 {
            match m {
                0 => PI / 4.0,
                1 => -PI / 4.0,
                2 => 3.0 * PI / 4.0,
                _ => -3.0 * PI / 4.0,
            }
        } else {
            match m {
                0 => 0.0,
                1 => -0.0,
                2 => PI,
                _ => -PI,
            }
        };
    }
    if ix + (64 << 20) < iy || iy == 0x7ff0_0000 {
        // |y/x| > 2^64.
        return if m & 1 != 0 { -PI / 2.0 } else { PI / 2.0 };
    }
    // z = atan(|y/x|) without a spurious underflow.
    let z = if m & 2 != 0 && iy + (64 << 20) < ix {
        0.0 // |y/x| < 2^-64 and x < 0
    } else {
        atan((y / x).abs())
    };
    match m {
        0 => z,
        1 => -z,
        2 => PI - (z - PI_LO),
        _ => (z - PI_LO) - PI,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_coefficients_match_their_published_bits() {
        let words = |x: f64| ((x.to_bits() >> 32) as u32, x.to_bits() as u32);
        assert_eq!(words(PIO2_HI), (0x3FF921FB, 0x54442D18));
        assert_eq!(words(PIO2_LO), (0x3C91A626, 0x33145C07));
        assert_eq!(words(PS0), (0x3FC55555, 0x55555555));
        assert_eq!(words(PS1), (0xBFD4D612, 0x03EB6F7D));
        assert_eq!(words(PS2), (0x3FC9C155, 0x0E884455));
        assert_eq!(words(PS3), (0xBFA48228, 0xB5688F3B));
        assert_eq!(words(PS4), (0x3F49EFE0, 0x7501B288));
        assert_eq!(words(PS5), (0x3F023DE1, 0x0DFDF709));
        assert_eq!(words(QS1), (0xC0033A27, 0x1C8A2D4B));
        assert_eq!(words(QS2), (0x40002AE5, 0x9C598AC8));
        assert_eq!(words(QS3), (0xBFE6066C, 0x1B8D0159));
        assert_eq!(words(QS4), (0x3FB3B8C5, 0xB12E9282));
        let hi = [
            (0x3FDDAC67, 0x0561BB4F),
            (0x3FE921FB, 0x54442D18),
            (0x3FEF730B, 0xD281F69B),
            (0x3FF921FB, 0x54442D18),
        ];
        let lo = [
            (0x3C7A2B7F, 0x222F65E2),
            (0x3C81A626, 0x33145C07),
            (0x3C700788, 0x7AF0CBBD),
            (0x3C91A626, 0x33145C07),
        ];
        for i in 0..4 {
            assert_eq!(words(ATANHI[i]), hi[i]);
            assert_eq!(words(ATANLO[i]), lo[i]);
        }
        let at = [
            (0x3FD55555, 0x5555550D),
            (0xBFC99999, 0x9998EBC4),
            (0x3FC24924, 0x920083FF),
            (0xBFBC71C6, 0xFE231671),
            (0x3FB745CD, 0xC54C206E),
            (0xBFB3B0F2, 0xAF749A6D),
            (0x3FB10D66, 0xA0D03D51),
            (0xBFADDE2D, 0x52DEFD9A),
            (0x3FA97B4B, 0x24760DEB),
            (0xBFA2B444, 0x2C6A6C2F),
            (0x3F90AD3A, 0xE322DA11),
        ];
        for (c, w) in AT.iter().zip(at) {
            assert_eq!(words(*c), w);
        }
        assert_eq!(words(PI), (0x400921FB, 0x54442D18));
        assert_eq!(words(PI_LO), (0x3CA1A626, 0x33145C07));
    }
}
