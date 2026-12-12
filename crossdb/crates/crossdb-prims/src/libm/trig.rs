//! `sin`, `cos` and `tan`: fdlibm's `s_sin.c`, `s_cos.c`, `s_tan.c`, their kernels `k_sin.c`, `k_cos.c`, `k_tan.c`,
//! and the argument reduction `e_rem_pio2.c` with `k_rem_pio2.c` (Payne–Hanek, for |x| >= 2^20 π/2).

use super::{hi, scalbn, trunc_lo};

// ---- Kernels: |x| <= π/4, x = x + y with |y| below half an ulp of x. ----

const S1: f64 = -1.666_666_666_666_663_243_48e-01; // 0xBFC55555 55555549
const S2: f64 = 8.333_333_333_322_489_461_24e-03; // 0x3F811111 1110F8A6
const S3: f64 = -1.984_126_982_985_794_931_34e-04; // 0xBF2A01A0 19C161D5
const S4: f64 = 2.755_731_370_707_006_767_89e-06; // 0x3EC71DE3 57B1FE7D
const S5: f64 = -2.505_076_025_340_686_341_95e-08; // 0xBE5AE5E6 8A2B9CEB
const S6: f64 = 1.589_690_995_211_550_102_21e-10; // 0x3DE5D93A 5ACFD57C

/// sin(x + y) on [-π/4, π/4]; `iy` is false when `y` is known to be zero.
fn k_sin(x: f64, y: f64, iy: bool) -> f64 {
    let z = x * x;
    let w = z * z;
    let r = S2 + z * (S3 + z * S4) + z * w * (S5 + z * S6);
    let v = z * x;
    if !iy {
        x + v * (S1 + z * r)
    } else {
        x - ((z * (0.5 * y - v * r) - y) - v * S1)
    }
}

const C1: f64 = 4.166_666_666_666_660_190_37e-02; // 0x3FA55555 5555554C
const C2: f64 = -1.388_888_888_887_410_957_49e-03; // 0xBF56C16C 16C15177
const C3: f64 = 2.480_158_728_947_672_941_78e-05; // 0x3EFA01A0 19CB1590
const C4: f64 = -2.755_731_435_139_066_330_35e-07; // 0xBE927E4F 809C52AD
const C5: f64 = 2.087_572_321_298_174_827_90e-09; // 0x3E21EE9E BDB4B1C4
const C6: f64 = -1.135_964_755_778_819_482_65e-11; // 0xBDA8FAE9 BE8838D4

/// cos(x + y) on [-π/4, π/4].
fn k_cos(x: f64, y: f64) -> f64 {
    let z = x * x;
    let w = z * z;
    let r = z * (C1 + z * (C2 + z * C3)) + w * w * (C4 + z * (C5 + z * C6));
    let hz = 0.5 * z;
    let w = 1.0 - hz;
    w + (((1.0 - w) - hz) + (z * r - x * y))
}

const T: [f64; 13] = [
    3.333_333_333_333_340_919_86e-01,  // 0x3FD55555 55555563
    1.333_333_333_332_012_426_99e-01,  // 0x3FC11111 1110FE7A
    5.396_825_397_622_605_213_77e-02,  // 0x3FABA1BA 1BB341FE
    2.186_948_829_485_954_245_99e-02,  // 0x3F9664F4 8406D637
    8.863_239_823_599_300_057_37e-03,  // 0x3F8226E3 E96E8493
    3.592_079_107_591_312_353_56e-03,  // 0x3F6D6D22 C9560328
    1.456_209_454_325_290_255_16e-03,  // 0x3F57DBC8 FEE08315
    5.880_412_408_202_640_968_74e-04,  // 0x3F4344D8 F2F26501
    2.464_631_348_184_699_068_12e-04,  // 0x3F3026F7 1A8D1068
    7.817_944_429_395_570_923_00e-05,  // 0x3F147E88 A03792A6
    7.140_724_913_826_081_903_05e-05,  // 0x3F12B80F 32F0A7E9
    -1.855_863_748_552_754_566_54e-05, // 0xBEF375CB DB605373
    2.590_730_518_636_337_128_84e-05,  // 0x3EFB2A70 74BF7AD4
];
const PIO4: f64 = 7.853_981_633_974_482_789_99e-01; // 0x3FE921FB 54442D18
const PIO4_LO: f64 = 3.061_616_997_868_383_017_93e-17; // 0x3C81A626 33145C07

/// tan(x + y) on [-π/4, π/4], or -1/tan(x + y) when `odd`.
fn k_tan(mut x: f64, mut y: f64, odd: bool) -> f64 {
    let hx = hi(x);
    let big = (hx & 0x7fff_ffff) >= 0x3fe5_9428; // |x| >= 0.6744
    let negative = hx >> 31 != 0;
    if big {
        if negative {
            x = -x;
            y = -y;
        }
        x = (PIO4 - x) + (PIO4_LO - y);
        y = 0.0;
    }
    let z = x * x;
    let w = z * z;
    // Break x^5*(T[1]+x^2*T[2]+...) into x^5(T[1]+x^4*T[3]+...+x^20*T[11]) + x^5(x^2*(T[2]+x^4*T[4]+...+x^22*T[12])).
    let r = T[1] + w * (T[3] + w * (T[5] + w * (T[7] + w * (T[9] + w * T[11]))));
    let v = z * (T[2] + w * (T[4] + w * (T[6] + w * (T[8] + w * (T[10] + w * T[12])))));
    let s = z * x;
    let r = y + z * (s * (r + v) + y) + s * T[0];
    let w = x + r;
    if big {
        let s = if odd { -1.0 } else { 1.0 };
        let v = s - 2.0 * (x + (r - w * w / (w + s)));
        return if negative { -v } else { v };
    }
    if !odd {
        return w;
    }
    // -1/(x+r) has up to 2 ulps of error, so compute it accurately: w0 + v = x + r, a0 = -1/w rounded to 21 bits.
    let w0 = trunc_lo(w);
    let v = r - (w0 - x);
    let a = -1.0 / w;
    let a0 = trunc_lo(a);
    a0 + a * (1.0 + a0 * w0 + a0 * v)
}

// ---- Argument reduction: x = n π/2 + (y0 + y1), |y0 + y1| <= π/4. ----

const TOINT: f64 = 1.5 / f64::EPSILON; // 1.5 * 2^52: adding and subtracting it rounds to an integer
const INVPIO2: f64 = 6.366_197_723_675_813_824_33e-01; // 0x3FE45F30 6DC9C883
const PIO2_1: f64 = 1.570_796_326_734_125_614_17e+00; // 0x3FF921FB 54400000, first 33 bits of π/2
const PIO2_1T: f64 = 6.077_100_506_506_192_249_32e-11; // 0x3DD0B461 1A626331, π/2 - PIO2_1
const PIO2_2: f64 = 6.077_100_506_303_965_976_60e-11; // 0x3DD0B461 1A600000, second 33 bits
const PIO2_2T: f64 = 2.022_266_248_795_950_631_54e-21; // 0x3BA3198A 2E037073
const PIO2_3: f64 = 2.022_266_248_711_166_455_80e-21; // 0x3BA3198A 2E000000, third 33 bits
const PIO2_3T: f64 = 8.478_427_660_368_899_569_97e-32; // 0x397B839A 252049C1

/// The reduction by small multiples of π/2 with the 2-word π/2: x - k π/2 for k in 1..=4.
fn reduce_small(x: f64, k: f64) -> (f64, f64) {
    let z = x - k * PIO2_1;
    let y0 = z - k * PIO2_1T;
    (y0, (z - y0) - k * PIO2_1T)
}

/// Returns `(n mod 8 or the quadrant's sign-carrying count, y0, y1)` with x = n π/2 + y0 + y1 (fdlibm's
/// `__ieee754_rem_pio2`). Only `n & 3` matters to the callers.
pub(super) fn rem_pio2(x: f64) -> (i32, f64, f64) {
    let u = x.to_bits();
    let negative = u >> 63 != 0;
    let ix = (u >> 32) as u32 & 0x7fff_ffff;
    let s = if negative { -1.0 } else { 1.0 };
    let n_sign = if negative { -1 } else { 1 };
    let medium = |x: f64, ix: u32| -> (i32, f64, f64) {
        let mut f = x * INVPIO2 + TOINT - TOINT;
        let mut n = f as i32;
        let mut r = x - f * PIO2_1;
        let mut w = f * PIO2_1T; // first round, good to 85 bits
        // Only matters with directed rounding; kept from musl so the reduction is exact to the same bits.
        if r - w < -PIO4 {
            n -= 1;
            f -= 1.0;
            r = x - f * PIO2_1;
            w = f * PIO2_1T;
        } else if r - w > PIO4 {
            n += 1;
            f += 1.0;
            r = x - f * PIO2_1;
            w = f * PIO2_1T;
        }
        let mut y0 = r - w;
        let ex = (ix >> 20) as i32;
        let ey = ((y0.to_bits() >> 52) & 0x7ff) as i32;
        if ex - ey > 16 {
            // Second round, good to 118 bits.
            let t = r;
            w = f * PIO2_2;
            r = t - w;
            w = f * PIO2_2T - ((t - r) - w);
            y0 = r - w;
            let ey = ((y0.to_bits() >> 52) & 0x7ff) as i32;
            if ex - ey > 49 {
                // Third round, good to 151 bits: covers every double.
                let t = r;
                w = f * PIO2_3;
                r = t - w;
                w = f * PIO2_3T - ((t - r) - w);
                y0 = r - w;
            }
        }
        let y1 = (r - y0) - w;
        (n, y0, y1)
    };
    if ix <= 0x400f_6a7a {
        // |x| ~<= 5π/4.
        if (ix & 0xfffff) == 0x921fb {
            // |x| ~= π/2 or 2π/2: cancellation, use the medium path.
            return medium(x, ix);
        }
        let k = if ix <= 0x4002_d97c { 1.0 } else { 2.0 }; // |x| ~<= 3π/4
        let (y0, y1) = reduce_small(s * x, k);
        return (n_sign * k as i32, s * y0, s * y1);
    }
    if ix <= 0x401c_463b {
        // |x| ~<= 9π/4.
        if ix <= 0x4015_fdbc {
            // |x| ~<= 7π/4.
            if ix == 0x4012_d97c {
                return medium(x, ix); // |x| ~= 3π/2
            }
            let (y0, y1) = reduce_small(s * x, 3.0);
            return (n_sign * 3, s * y0, s * y1);
        }
        if ix == 0x4019_21fb {
            return medium(x, ix); // |x| ~= 4π/2
        }
        let (y0, y1) = reduce_small(s * x, 4.0);
        return (n_sign * 4, s * y0, s * y1);
    }
    if ix < 0x4139_21fb {
        // |x| ~< 2^20 π/2.
        return medium(x, ix);
    }
    if ix >= 0x7ff0_0000 {
        // Infinity or NaN.
        return (0, f64::NAN, f64::NAN);
    }
    // Large arguments: z = |x| scaled to [2^23, 2^24), split into three 24-bit pieces.
    let mut z = f64::from_bits((u & (u64::MAX >> 12)) | ((0x3ff + 23) << 52));
    let mut tx = [0.0f64; 3];
    for t in tx.iter_mut().take(2) {
        *t = z as i32 as f64;
        z = (z - *t) * f64::from_bits(0x4170_0000_0000_0000); // 2^24
    }
    tx[2] = z;
    let mut nx = 3;
    while tx[nx - 1] == 0.0 {
        nx -= 1;
    }
    let mut ty = [0.0f64; 2];
    let n = rem_pio2_large(&tx[..nx], &mut ty, (ix >> 20) as i32 - (0x3ff + 23));
    if negative {
        (-n, -ty[0], -ty[1])
    } else {
        (n, ty[0], ty[1])
    }
}

/// The 24-bit pieces of the fraction of 2/π: 2/π = sum IPIO2[i] * 2^(-24(i+1)). Enough for every double's exponent.
/// `tests::the_tables_are_two_over_pi_and_pi_over_two` recomputes them from scratch.
const IPIO2: [i32; 66] = [
    0xA2F983, 0x6E4E44, 0x1529FC, 0x2757D1, 0xF534DD, 0xC0DB62, 0x95993C, 0x439041, 0xFE5163,
    0xABDEBB, 0xC561B7, 0x246E3A, 0x424DD2, 0xE00649, 0x2EEA09, 0xD1921C, 0xFE1DEB, 0x1CB129,
    0xA73EE8, 0x8235F5, 0x2EBB44, 0x84E99C, 0x7026B4, 0x5F7E41, 0x3991D6, 0x398353, 0x39F49C,
    0x845F8B, 0xBDF928, 0x3B1FF8, 0x97FFDE, 0x05980F, 0xEF2F11, 0x8B5A0A, 0x6D1F6D, 0x367ECF,
    0x27CB09, 0xB74F46, 0x3F669E, 0x5FEA2D, 0x7527BA, 0xC7EBE5, 0xF17B3D, 0x0739F7, 0x8A5292,
    0xEA6BFB, 0x5FB11F, 0x8D5D08, 0x560330, 0x46FC7B, 0x6BABF0, 0xCFBC20, 0x9AF436, 0x1DA9E3,
    0x91615E, 0xE61B08, 0x659985, 0x5F14A0, 0x68408D, 0xFFD880, 0x4D7327, 0x310606, 0x1556CA,
    0x73A8C9, 0x60E27B, 0xC08C6B,
];

/// π/2 in 24-bit pieces: PIO2[i] holds bits 24i to 24i+23 of π/2, so each product with a 24-bit integer is exact.
const PIO2: [f64; 8] = [
    f64::from_bits(0x3ff9_21fb_4000_0000),
    f64::from_bits(0x3e74_442d_0000_0000),
    f64::from_bits(0x3cf8_4698_8000_0000),
    f64::from_bits(0x3b78_cc51_6000_0000),
    f64::from_bits(0x39f0_1b83_8000_0000),
    f64::from_bits(0x387a_2520_4000_0000),
    f64::from_bits(0x36e3_8222_8000_0000),
    f64::from_bits(0x3569_f31d_0000_0000),
];

/// fdlibm's `__kernel_rem_pio2` for double precision (prec = 1, jk = 4): `x` holds the input's 24-bit pieces, its
/// value being sum x[i] * 2^(e0 - 24i); writes y[0] + y[1] = x mod π/2 and returns the quadrant count mod 8.
fn rem_pio2_large(x: &[f64], y: &mut [f64; 2], e0: i32) -> i32 {
    const JK: usize = 4;
    const JP: usize = JK;
    let two24 = f64::from_bits(0x4170_0000_0000_0000);
    let twon24 = f64::from_bits(0x3e70_0000_0000_0000);
    let jx = x.len() - 1;
    let jv = ((e0 - 3) / 24).max(0) as usize;
    let mut q0 = e0 - 24 * (jv as i32 + 1);

    // f[0..=jx+jk] where f[jx+jk] = IPIO2[jv+jk].
    let mut f = [0.0f64; 20];
    let m = jx + JK;
    for (i, slot) in f.iter_mut().enumerate().take(m + 1) {
        let j = jv as isize - jx as isize + i as isize;
        *slot = if j < 0 { 0.0 } else { IPIO2[j as usize] as f64 };
    }
    let mut q = [0.0f64; 20];
    for i in 0..=JK {
        let mut fw = 0.0;
        for j in 0..=jx {
            fw += x[j] * f[jx + i - j];
        }
        q[i] = fw;
    }

    let mut jz = JK;
    let mut iq = [0i32; 20];
    let mut z;
    let mut n;
    let mut ih;
    loop {
        // Distill q[] into iq[], reversed.
        z = q[jz];
        let mut i = 0;
        let mut j = jz;
        while j > 0 {
            let fw = (twon24 * z) as i32 as f64;
            iq[i] = (z - two24 * fw) as i32;
            z = q[j - 1] + fw;
            i += 1;
            j -= 1;
        }
        // The integer part n, mod 8.
        z = scalbn(z, q0);
        z -= 8.0 * (z * 0.125).floor();
        n = z as i32;
        z -= n as f64;
        ih = 0;
        if q0 > 0 {
            // iq[jz-1] holds bits of n.
            let i = iq[jz - 1] >> (24 - q0);
            n += i;
            iq[jz - 1] -= i << (24 - q0);
            ih = iq[jz - 1] >> (23 - q0);
        } else if q0 == 0 {
            ih = iq[jz - 1] >> 23;
        } else if z >= 0.5 {
            ih = 2;
        }
        if ih > 0 {
            // The fraction is above 0.5: take 1 - fraction and count one more quadrant.
            n += 1;
            let mut carry = 0;
            for v in iq.iter_mut().take(jz) {
                let j = *v;
                if carry == 0 {
                    if j != 0 {
                        carry = 1;
                        *v = 0x100_0000 - j;
                    }
                } else {
                    *v = 0xff_ffff - j;
                }
            }
            if q0 > 0 {
                // Rare: the top piece holds bits of n.
                match q0 {
                    1 => iq[jz - 1] &= 0x7f_ffff,
                    2 => iq[jz - 1] &= 0x3f_ffff,
                    _ => {}
                }
            }
            if ih == 2 {
                z = 1.0 - z;
                if carry != 0 {
                    z -= scalbn(1.0, q0);
                }
            }
        }
        // Recompute with more pieces of 2/π when the fraction cancelled to zero.
        if z == 0.0 {
            let mut j = 0;
            let mut i = jz - 1;
            while i >= JK {
                j |= iq[i];
                i -= 1;
            }
            if j == 0 {
                let mut k = 1;
                while iq[JK - k] == 0 {
                    k += 1;
                }
                for i in jz + 1..=jz + k {
                    f[jx + i] = IPIO2[jv + i] as f64;
                    let mut fw = 0.0;
                    for j in 0..=jx {
                        fw += x[j] * f[jx + i - j];
                    }
                    q[i] = fw;
                }
                jz += k;
                continue;
            }
        }
        break;
    }

    // Chop off zero terms.
    if z == 0.0 {
        jz -= 1;
        q0 -= 24;
        while iq[jz] == 0 {
            jz -= 1;
            q0 -= 24;
        }
    } else {
        // Break z into 24-bit pieces if needed.
        z = scalbn(z, -q0);
        if z >= two24 {
            let fw = (twon24 * z) as i32 as f64;
            iq[jz] = (z - two24 * fw) as i32;
            jz += 1;
            q0 += 24;
            iq[jz] = fw as i32;
        } else {
            iq[jz] = z as i32;
        }
    }

    // Convert the integer pieces to floating point.
    let mut fw = scalbn(1.0, q0);
    let mut i = jz as isize;
    while i >= 0 {
        q[i as usize] = fw * iq[i as usize] as f64;
        fw *= twon24;
        i -= 1;
    }

    // fq[jz-i] = PIO2[0..=jp] * q[i..=jz].
    let mut fq = [0.0f64; 20];
    let mut i = jz as isize;
    while i >= 0 {
        let iu = i as usize;
        let mut fw = 0.0;
        let mut k = 0;
        while k <= JP && k <= jz - iu {
            fw += PIO2[k] * q[iu + k];
            k += 1;
        }
        fq[jz - iu] = fw;
        i -= 1;
    }

    // Compress fq[] into y[0] + y[1].
    let mut fw = 0.0;
    let mut i = jz as isize;
    while i >= 0 {
        fw += fq[i as usize];
        i -= 1;
    }
    y[0] = if ih == 0 { fw } else { -fw };
    let mut fw = fq[0] - fw;
    for v in fq.iter().take(jz + 1).skip(1) {
        fw += v;
    }
    y[1] = if ih == 0 { fw } else { -fw };
    n & 7
}

/// The sine of `x` (radians), within 1 ulp. sin(±0) = ±0; sin(±∞) and sin(NaN) are NaN.
pub fn sin(x: f64) -> f64 {
    let ix = hi(x) & 0x7fff_ffff;
    if ix <= 0x3fe9_21fb {
        // |x| ~< π/4.
        if ix < 0x3e50_0000 {
            return x; // |x| < 2^-26: sin(x) rounds to x
        }
        return k_sin(x, 0.0, false);
    }
    if ix >= 0x7ff0_0000 {
        return f64::NAN; // ±∞ or NaN
    }
    let (n, y0, y1) = rem_pio2(x);
    match n & 3 {
        0 => k_sin(y0, y1, true),
        1 => k_cos(y0, y1),
        2 => -k_sin(y0, y1, true),
        _ => -k_cos(y0, y1),
    }
}

/// The cosine of `x` (radians), within 1 ulp. cos(±0) = 1; cos(±∞) and cos(NaN) are NaN.
pub fn cos(x: f64) -> f64 {
    let ix = hi(x) & 0x7fff_ffff;
    if ix <= 0x3fe9_21fb {
        if ix < 0x3e46_a09e {
            return 1.0; // |x| < 2^-27 √2: cos(x) rounds to 1
        }
        return k_cos(x, 0.0);
    }
    if ix >= 0x7ff0_0000 {
        return f64::NAN; // ±∞ or NaN
    }
    let (n, y0, y1) = rem_pio2(x);
    match n & 3 {
        0 => k_cos(y0, y1),
        1 => -k_sin(y0, y1, true),
        2 => -k_cos(y0, y1),
        _ => k_sin(y0, y1, true),
    }
}

/// The tangent of `x` (radians), within 1 ulp. tan(±0) = ±0; tan(±∞) and tan(NaN) are NaN.
pub fn tan(x: f64) -> f64 {
    let ix = hi(x) & 0x7fff_ffff;
    if ix <= 0x3fe9_21fb {
        if ix < 0x3e40_0000 {
            return x; // |x| < 2^-27
        }
        return k_tan(x, 0.0, false);
    }
    if ix >= 0x7ff0_0000 {
        return f64::NAN; // ±∞ or NaN
    }
    let (n, y0, y1) = rem_pio2(x);
    k_tan(y0, y1, n & 1 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[allow(unused_imports)]
    use crate::libm::{from_words, lo};

    /// The coefficients' decimal literals against fdlibm's hexadecimal words (two independent records of them).
    #[test]
    fn the_coefficients_match_their_published_bits() {
        let words = |x: f64| ((x.to_bits() >> 32) as u32, x.to_bits() as u32);
        assert_eq!(words(S1), (0xBFC55555, 0x55555549));
        assert_eq!(words(S2), (0x3F811111, 0x1110F8A6));
        assert_eq!(words(S3), (0xBF2A01A0, 0x19C161D5));
        assert_eq!(words(S4), (0x3EC71DE3, 0x57B1FE7D));
        assert_eq!(words(S5), (0xBE5AE5E6, 0x8A2B9CEB));
        assert_eq!(words(S6), (0x3DE5D93A, 0x5ACFD57C));
        assert_eq!(words(C1), (0x3FA55555, 0x5555554C));
        assert_eq!(words(C2), (0xBF56C16C, 0x16C15177));
        assert_eq!(words(C3), (0x3EFA01A0, 0x19CB1590));
        assert_eq!(words(C4), (0xBE927E4F, 0x809C52AD));
        assert_eq!(words(C5), (0x3E21EE9E, 0xBDB4B1C4));
        assert_eq!(words(C6), (0xBDA8FAE9, 0xBE8838D4));
        let t = [
            (0x3FD55555, 0x55555563),
            (0x3FC11111, 0x1110FE7A),
            (0x3FABA1BA, 0x1BB341FE),
            (0x3F9664F4, 0x8406D637),
            (0x3F8226E3, 0xE96E8493),
            (0x3F6D6D22, 0xC9560328),
            (0x3F57DBC8, 0xFEE08315),
            (0x3F4344D8, 0xF2F26501),
            (0x3F3026F7, 0x1A8D1068),
            (0x3F147E88, 0xA03792A6),
            (0x3F12B80F, 0x32F0A7E9),
            (0xBEF375CB, 0xDB605373),
            (0x3EFB2A70, 0x74BF7AD4),
        ];
        for (c, w) in T.iter().zip(t) {
            assert_eq!(words(*c), w);
        }
        assert_eq!(words(PIO4), (0x3FE921FB, 0x54442D18));
        assert_eq!(words(PIO4_LO), (0x3C81A626, 0x33145C07));
        assert_eq!(words(INVPIO2), (0x3FE45F30, 0x6DC9C883));
        assert_eq!(words(PIO2_1), (0x3FF921FB, 0x54400000));
        assert_eq!(words(PIO2_1T), (0x3DD0B461, 0x1A626331));
        assert_eq!(words(PIO2_2), (0x3DD0B461, 0x1A600000));
        assert_eq!(words(PIO2_2T), (0x3BA3198A, 0x2E037073));
        assert_eq!(words(PIO2_3), (0x3BA3198A, 0x2E000000));
        assert_eq!(words(PIO2_3T), (0x397B839A, 0x252049C1));
        assert_eq!(
            from_words(0x3ff921fb, 0x54442d18),
            std::f64::consts::FRAC_PI_2
        );
    }

    /// Fixed-point numbers with 32-bit limbs, most significant first, for recomputing the tables.
    fn limbs_div_small(a: &[u32], d: u32) -> Vec<u32> {
        let mut out = Vec::with_capacity(a.len());
        let mut rem = 0u64;
        for &l in a {
            let cur = (rem << 32) | l as u64;
            out.push((cur / d as u64) as u32);
            rem = cur % d as u64;
        }
        out
    }

    fn limbs_add(a: &[u32], b: &[u32], negate_b: bool) -> Vec<u32> {
        let mut out = vec![0u32; a.len()];
        let mut carry = 0i64;
        for i in (0..a.len()).rev() {
            let v = a[i] as i64
                + if negate_b {
                    -(b[i] as i64)
                } else {
                    b[i] as i64
                }
                + carry;
            out[i] = v.rem_euclid(1 << 32) as u32;
            carry = v.div_euclid(1 << 32);
        }
        out
    }

    fn is_zero(a: &[u32]) -> bool {
        a.iter().all(|&l| l == 0)
    }

    /// atan(1/n) * 2^(32 (len - 1)) by its Taylor series.
    fn atan_inv(n: u32, len: usize) -> Vec<u32> {
        let mut one = vec![0u32; len];
        one[0] = 1;
        let mut power = limbs_div_small(&one, n); // 1/n^(2k+1)
        let mut sum = power.clone();
        let mut k = 1u32;
        while !is_zero(&power) {
            power = limbs_div_small(&limbs_div_small(&power, n), n);
            let term = limbs_div_small(&power, 2 * k + 1);
            sum = limbs_add(&sum, &term, k % 2 == 1);
            k += 1;
        }
        sum
    }

    #[test]
    fn the_tables_are_two_over_pi_and_pi_over_two() {
        // π by Machin's formula, 16 atan(1/5) - 4 atan(1/239), to 70 limbs (2,208 bits) of fraction.
        let len = 71;
        let a = atan_inv(5, len);
        let b = atan_inv(239, len);
        let mul = |x: &[u32], m: u32| -> Vec<u32> {
            let mut out = vec![0u32; x.len()];
            let mut carry = 0u64;
            for i in (0..x.len()).rev() {
                let v = x[i] as u64 * m as u64 + carry;
                out[i] = v as u32;
                carry = v >> 32;
            }
            out
        };
        let pi = limbs_add(&mul(&a, 16), &mul(&b, 4), true);
        assert_eq!(pi[0], 3);
        assert_eq!(pi[1], 0x243F6A88);
        // π/2's 24-bit pieces, from bit 0 (the units bit) down.
        let half = limbs_div_small(&pi, 2);
        let bit = |v: &[u32], i: usize| -> u32 { (v[i / 32] >> (31 - i % 32)) & 1 }; // bit i of the fixed point, i = 31 is the units bit
        for (k, expected) in PIO2.iter().enumerate() {
            let mut piece = 0u32;
            for j in 0..24 {
                piece = (piece << 1) | bit(&half, 31 + 24 * k + j);
            }
            assert_eq!(
                piece as f64 * 2f64.powi(-23 - 24 * k as i32),
                *expected,
                "PIO2[{k}]"
            );
        }
        // 2/π's pieces: check IPIO2 * π lies within 2^-1584 π of 2, which fixes all 1,584 bits.
        let mut two_over_pi = vec![0u32; 51]; // 66 * 24 = 1584 bits = 49.5 limbs, after the units limb
        for (k, &p) in IPIO2.iter().enumerate() {
            for j in 0..24 {
                if (p >> (23 - j)) & 1 == 1 {
                    let pos = 24 * k + j; // fraction bit index from 0
                    two_over_pi[1 + pos / 32] |= 1 << (31 - pos % 32);
                }
            }
        }
        // product = two_over_pi * pi, both fixed point with one units limb.
        let mut product = vec![0u64; two_over_pi.len() + pi.len()];
        for (i, &x) in two_over_pi.iter().enumerate() {
            for (j, &y) in pi.iter().enumerate() {
                product[i + j + 1] += (x as u64 * y as u64) & 0xffff_ffff;
                product[i + j] += (x as u64 * y as u64) >> 32;
            }
        }
        for i in (1..product.len()).rev() {
            product[i - 1] += product[i] >> 32;
            product[i] &= 0xffff_ffff;
        }
        // The units limb is product[1] (one units limb from each factor). 2 - 2^-1584 * 4 < product < 2.
        assert_eq!(product[1], 1, "IPIO2 * π is below 2");
        for (i, &l) in product.iter().enumerate().skip(2).take(49) {
            assert_eq!(l, 0xffff_ffff, "fraction limb {i} of IPIO2 * π");
        }
    }
}
