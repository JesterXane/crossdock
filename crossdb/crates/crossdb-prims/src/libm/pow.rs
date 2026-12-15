//! `pow`: fdlibm's `e_pow.c`. log2(|x|) is computed to about 70 bits as t1 + t2, multiplied by y in two pieces,
//! and 2 raised to the product as in `exp`.

use super::exp_log::{P1, P2, P3, P4, P5};
use super::{from_words, hi, lo, scalbn, with_hi};

const BP: [f64; 2] = [1.0, 1.5];
const DP_H: [f64; 2] = [0.0, 5.849_624_872_207_641_601_56e-01]; // 0x3FE2B803 40000000
const DP_L: [f64; 2] = [0.0, 1.350_039_202_129_748_971_28e-08]; // 0x3E4CFDEB 43CFD006
const TWO53: f64 = 9_007_199_254_740_992.0; // 0x43400000 00000000
const HUGE: f64 = 1.0e300;
const TINY: f64 = 1.0e-300;
// Coefficients for (3/2)(log(x) - 2s - (2/3)s^3).
const L1: f64 = 5.999_999_999_999_946_487_25e-01; // 0x3FE33333 33333303
const L2: f64 = 4.285_714_285_785_501_842_52e-01; // 0x3FDB6DB6 DB6FABFF
const L3: f64 = 3.333_333_298_183_774_329_18e-01; // 0x3FD55555 518F264D
const L4: f64 = 2.727_281_238_085_340_064_89e-01; // 0x3FD17460 A91D4101
const L5: f64 = 2.306_607_457_755_617_540_67e-01; // 0x3FCD864A 93C9DB65
const L6: f64 = 2.069_750_178_003_384_177_84e-01; // 0x3FCA7E28 4A454EEF
const LG2: f64 = 6.931_471_805_599_452_862_27e-01; // 0x3FE62E42 FEFA39EF
const LG2_H: f64 = 6.931_471_824_645_996_093_75e-01; // 0x3FE62E43 00000000
const LG2_L: f64 = -1.904_654_299_957_768_045_25e-09; // 0xBE205C61 0CA86C39
const OVT: f64 = 8.008_566_259_537_294_437_2e-17; // -(1024 - log2(ovfl + 0.5 ulp))
const CP: f64 = 9.617_966_939_259_755_543_29e-01; // 0x3FEEC709 DC3A03FD, 2/(3 ln2)
const CP_H: f64 = 9.617_967_009_544_372_558_59e-01; // 0x3FEEC709 E0000000, (float)CP
const CP_L: f64 = -7.028_461_650_952_758_265_16e-09; // 0xBE3E2FE0 145B01F5, tail of CP_H
const IVLN2: f64 = 1.442_695_040_888_963_387_00e+00; // 0x3FF71547 652B82FE, 1/ln2
const IVLN2_H: f64 = 1.442_695_021_629_333_496_09e+00; // 0x3FF71547 60000000, 24 bits of 1/ln2
const IVLN2_L: f64 = 1.925_962_991_126_617_468_87e-08; // 0x3E54AE0B F85DDF44, 1/ln2 tail

/// `x` with its low word cleared.
fn clear_lo(x: f64) -> f64 {
    from_words(hi(x), 0)
}

/// `x` raised to `y`, within 1 ulp, with every special case of C11 Annex F.10.4.4: pow(x, ±0) = 1 for any x (NaN
/// too), pow(1, y) = 1 for any y (NaN too), pow(-1, ±∞) = 1, pow(x, y) = NaN for finite x < 0 and finite non-integer
/// y, pow(±0, y) = ±∞ or ±0 by y's sign and parity, and the infinities by |x| against 1.
pub fn pow(x: f64, y: f64) -> f64 {
    let (hx, lx) = (hi(x) as i32, lo(x));
    let (hy, ly) = (hi(y) as i32, lo(y));
    let mut ix = hx & 0x7fff_ffff;
    let iy = hy & 0x7fff_ffff;

    if iy as u32 | ly == 0 {
        return 1.0; // x^0 = 1, even for NaN
    }
    if hx == 0x3ff0_0000 && lx == 0 {
        return 1.0; // 1^y = 1, even for NaN
    }
    if ix > 0x7ff0_0000
        || (ix == 0x7ff0_0000 && lx != 0)
        || iy > 0x7ff0_0000
        || (iy == 0x7ff0_0000 && ly != 0)
    {
        return x + y; // NaN
    }

    // When x < 0: yisint = 0 when y is not an integer, 1 when y is an odd integer, 2 when even.
    let mut yisint = 0;
    if hx < 0 {
        if iy >= 0x4340_0000 {
            yisint = 2; // |y| >= 2^53: even
        } else if iy >= 0x3ff0_0000 {
            let k = (iy >> 20) - 0x3ff; // exponent
            if k > 20 {
                let j = ly >> (52 - k);
                if j << (52 - k) == ly {
                    yisint = 2 - (j & 1) as i32;
                }
            } else if ly == 0 {
                let j = iy >> (20 - k);
                if j << (20 - k) == iy {
                    yisint = 2 - (j & 1);
                }
            }
        }
    }

    // Special values of y.
    if ly == 0 {
        if iy == 0x7ff0_0000 {
            // y = ±∞.
            return if (ix - 0x3ff0_0000) as u32 | lx == 0 {
                1.0 // (-1)^±∞ = 1
            } else if ix >= 0x3ff0_0000 {
                if hy >= 0 { y } else { 0.0 } // (|x| > 1)^±∞ = ∞, 0
            } else if hy >= 0 {
                0.0 // (|x| < 1)^+∞ = 0
            } else {
                -y // (|x| < 1)^-∞ = ∞
            };
        }
        if iy == 0x3ff0_0000 {
            // y = ±1.
            return if hy >= 0 { x } else { 1.0 / x };
        }
        if hy == 0x4000_0000 {
            return x * x; // y = 2
        }
        if hy == 0x3fe0_0000 && hx >= 0 {
            return x.sqrt(); // y = 0.5, x >= +0
        }
    }

    let mut ax = x.abs();
    // Special values of x: ±0, ±∞, ±1.
    if lx == 0 && (ix == 0x7ff0_0000 || ix == 0 || ix == 0x3ff0_0000) {
        let mut z = ax;
        if hy < 0 {
            z = 1.0 / z; // 1/|x|
        }
        if hx < 0 {
            if (ix - 0x3ff0_0000) | yisint == 0 {
                z = f64::NAN; // (-1)^non-integer is NaN
            } else if yisint == 1 {
                z = -z; // (x < 0)^odd = -(|x|^odd)
            }
        }
        return z;
    }

    let mut s = 1.0; // the result's sign
    if hx < 0 {
        if yisint == 0 {
            return f64::NAN; // (x < 0)^non-integer is NaN
        }
        if yisint == 1 {
            s = -1.0; // (x < 0)^odd
        }
    }

    // t1 + t2 = log2(ax) to extra precision.
    let (t1, t2);
    if iy > 0x41e0_0000 {
        // |y| > 2^31.
        if iy > 0x43f0_0000 {
            // |y| > 2^64: must overflow or underflow.
            if ix <= 0x3fef_ffff {
                return if hy < 0 { HUGE * HUGE } else { TINY * TINY };
            }
            if ix >= 0x3ff0_0000 {
                return if hy > 0 { HUGE * HUGE } else { TINY * TINY };
            }
        }
        // Over- or underflow when x is not close to 1.
        if ix < 0x3fef_ffff {
            return if hy < 0 {
                s * HUGE * HUGE
            } else {
                s * TINY * TINY
            };
        }
        if ix > 0x3ff0_0000 {
            return if hy > 0 {
                s * HUGE * HUGE
            } else {
                s * TINY * TINY
            };
        }
        // |1 - x| <= 2^-20 here: log(x) by x - x^2/2 + x^3/3 - x^4/4.
        let t = ax - 1.0; // t has 20 trailing zeros
        let w = (t * t) * (0.5 - t * (0.333_333_333_333_333_333_333_3 - t * 0.25));
        let u = IVLN2_H * t; // IVLN2_H has 21 significant bits
        let v = t * IVLN2_L - w * IVLN2;
        let a = clear_lo(u + v);
        t1 = a;
        t2 = v - (a - u);
    } else {
        let mut n = 0i32;
        if ix < 0x0010_0000 {
            // Subnormal x.
            ax *= TWO53;
            n -= 53;
            ix = hi(ax) as i32;
        }
        n += (ix >> 20) - 0x3ff;
        let j = ix & 0x000f_ffff;
        // Determine the interval.
        ix = j | 0x3ff0_0000; // normalize ix
        let k: usize = if j <= 0x3988e {
            0 // |x| < √(3/2)
        } else if j < 0xbb67a {
            1 // |x| < √3
        } else {
            n += 1;
            ix -= 0x0010_0000;
            0
        };
        ax = with_hi(ax, ix as u32);

        // ss = s_h + s_l = (x - 1)/(x + 1) or (x - 1.5)/(x + 1.5).
        let u = ax - BP[k];
        let v = 1.0 / (ax + BP[k]);
        let ss = u * v;
        let s_h = clear_lo(ss);
        // t_h = ax + BP[k], high part.
        let t_h = from_words(
            ((((ix as u32) >> 1) | 0x2000_0000) + 0x0008_0000) + ((k as u32) << 18),
            0,
        );
        let t_l = ax - (t_h - BP[k]);
        let s_l = v * ((u - s_h * t_h) - s_h * t_l);
        // log(ax).
        let mut s2 = ss * ss;
        let mut r = s2 * s2 * (L1 + s2 * (L2 + s2 * (L3 + s2 * (L4 + s2 * (L5 + s2 * L6)))));
        r += s_l * (s_h + ss);
        s2 = s_h * s_h;
        let t_h = clear_lo(3.0 + s2 + r);
        let t_l = r - ((t_h - 3.0) - s2);
        // u + v = ss (1 + ...).
        let u = s_h * t_h;
        let v = s_l * t_h + t_l * ss;
        // 2/(3 log2) (ss + ...).
        let p_h = clear_lo(u + v);
        let p_l = v - (p_h - u);
        let z_h = CP_H * p_h; // CP_H + CP_L = 2/(3 log2)
        let z_l = CP_L * p_h + p_l * CP + DP_L[k];
        // log2(ax) = (ss + ...) 2/(3 log2) = n + DP_H + z_h + z_l.
        let t = n as f64;
        let a = clear_lo(((z_h + z_l) + DP_H[k]) + t);
        t1 = a;
        t2 = z_l - (((a - t) - DP_H[k]) - z_h);
    }

    // Split y into y1 + y2 and compute (y1 + y2)(t1 + t2).
    let y1 = clear_lo(y);
    let p_l = (y - y1) * t1 + y * t2;
    let mut p_h = y1 * t1;
    let z = p_l + p_h;
    let j = hi(z) as i32;
    let i = lo(z);
    if j >= 0x4090_0000 {
        // z >= 1024.
        if (j - 0x4090_0000) as u32 | i != 0 {
            return s * HUGE * HUGE; // z > 1024: overflow
        }
        if p_l + OVT > z - p_h {
            return s * HUGE * HUGE; // overflow
        }
    } else if (j & 0x7fff_ffff) >= 0x4090_cc00 {
        // z <= -1075.
        if (j as u32).wrapping_sub(0xc090_cc00) | i != 0 {
            return s * TINY * TINY; // z < -1075: underflow
        }
        if p_l <= z - p_h {
            return s * TINY * TINY; // underflow
        }
    }

    // 2^(p_h + p_l).
    let i = j & 0x7fff_ffff;
    let mut k = (i >> 20) - 0x3ff;
    let mut n = 0i32;
    if i > 0x3fe0_0000 {
        // |z| > 0.5: n = [z + 0.5].
        n = j.wrapping_add(0x0010_0000 >> (k + 1));
        k = ((n & 0x7fff_ffff) >> 20) - 0x3ff; // the new k for n
        let t = from_words((n & !(0x000f_ffff >> k)) as u32, 0);
        n = ((n & 0x000f_ffff) | 0x0010_0000) >> (20 - k);
        if j < 0 {
            n = -n;
        }
        p_h -= t;
    }
    let t = clear_lo(p_l + p_h);
    let u = t * LG2_H;
    let v = (p_l - (t - p_h)) * LG2 + t * LG2_L;
    let mut z = u + v;
    let w = v - (z - u);
    let t = z * z;
    let t1 = z - t * (P1 + t * (P2 + t * (P3 + t * (P4 + t * P5))));
    let r = (z * t1) / (t1 - 2.0) - (w + z * w);
    z = 1.0 - (r - z);
    let j = (hi(z) as i32).wrapping_add(n.wrapping_shl(20));
    if (j >> 20) <= 0 {
        z = scalbn(z, n); // subnormal result
    } else {
        z = with_hi(z, j as u32);
    }
    s * z
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_coefficients_match_their_published_bits() {
        let words = |x: f64| (hi(x), lo(x));
        assert_eq!(words(DP_H[1]), (0x3FE2B803, 0x40000000));
        assert_eq!(words(DP_L[1]), (0x3E4CFDEB, 0x43CFD006));
        assert_eq!(words(TWO53), (0x43400000, 0));
        assert_eq!(words(L1), (0x3FE33333, 0x33333303));
        assert_eq!(words(L2), (0x3FDB6DB6, 0xDB6FABFF));
        assert_eq!(words(L3), (0x3FD55555, 0x518F264D));
        assert_eq!(words(L4), (0x3FD17460, 0xA91D4101));
        assert_eq!(words(L5), (0x3FCD864A, 0x93C9DB65));
        assert_eq!(words(L6), (0x3FCA7E28, 0x4A454EEF));
        assert_eq!(words(LG2), (0x3FE62E42, 0xFEFA39EF));
        assert_eq!(words(LG2_H), (0x3FE62E43, 0x00000000));
        assert_eq!(words(LG2_L), (0xBE205C61, 0x0CA86C39));
        assert_eq!(words(CP), (0x3FEEC709, 0xDC3A03FD));
        assert_eq!(words(CP_H), (0x3FEEC709, 0xE0000000));
        assert_eq!(words(CP_L), (0xBE3E2FE0, 0x145B01F5));
        assert_eq!(words(IVLN2), (0x3FF71547, 0x652B82FE));
        assert_eq!(words(IVLN2_H), (0x3FF71547, 0x60000000));
        assert_eq!(words(IVLN2_L), (0x3E54AE0B, 0xF85DDF44));
    }
}
