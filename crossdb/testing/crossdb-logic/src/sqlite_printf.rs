//! SQLite's `printf("%.3f", r)`, digit for digit, for sqllogictest's `R` columns: the reference runner formats reals
//! with SQLite's own printf, whose float-to-decimal conversion is not C's.
//!
//! A port of four functions of SQLite 3.55.0's amalgamation (`sqlite3.c`, public domain): `powerOfTen`,
//! `sqlite3Fp2Convert10`, `sqlite3FpDecode` (for `%f`: `iRound` = -precision, `mxRound` = 16) and the `etFLOAT`
//! branch of `sqlite3_str_vappendf`. The conversion takes 18 approximate decimal digits, then rounds them half-up to
//! three decimals or 16 significant digits, whichever is fewer, so it can differ from rounding the exact binary value.
//! A test checks it against SQLite's `printf('%.3f', x)` itself.

/// `powerOfTen`'s `aScale[]`: the top 64 bits of 10^(27k) for k = -13..=12 (index 13 is the special case 10^-1).
const SCALE: [u64; 26] = [
    0x8049_a4ac_0c58_11ae,
    0xcf42_894a_5dce_35ea,
    0xa76c_5823_38ed_2621,
    0x873e_4f75_e222_4e68,
    0xda7f_5bf5_9096_6848,
    0xb080_392c_c434_9dec,
    0x8e93_8662_882a_f53e,
    0xe658_29b3_046b_0afa,
    0xba12_1a46_50e4_ddeb,
    0x964e_858c_91ba_2655,
    0xf2d5_6790_ab41_c2a2,
    0xc428_d05a_a475_1e4c,
    0x9e74_d1b7_91e0_7e48,
    0xcccc_cccc_cccc_cccc,
    0xcecb_8f27_f420_0f3a,
    0xa70c_3c40_a64e_6c51,
    0x86f0_ac99_b4e8_dafd,
    0xda01_ee64_1a70_8de9,
    0xb01a_e745_b101_e9e4,
    0x8e41_ade9_fbeb_c27d,
    0xe5d3_ef28_2a24_2e81,
    0xb9a7_4a06_37ce_2ee1,
    0x95f8_3d0a_1fb6_9cd9,
    0xf24a_01a7_3cf2_dccf,
    0xc3b8_3581_09e8_4f07,
    0x9e19_db92_b4e3_1ba9,
];

/// `powerOfTen`'s `aScaleLo[]`: the next 32 bits of each `SCALE` entry.
const SCALE_LO: [u32; 26] = [
    0x205b_896d,
    0x5206_4cad,
    0xaf2a_f2b8,
    0x5a77_44a7,
    0xaf39_a475,
    0xbd8d_794e,
    0x547e_b47b,
    0x0cb4_a5a3,
    0x92f3_4d62,
    0x3a6a_07f9,
    0xfae2_7299,
    0xaa97_e14c,
    0x775e_a265,
    0xcccc_cccc,
    0x0000_0000,
    0x9990_90b6,
    0x69a0_28bb,
    0xe80e_6f48,
    0x5ec0_5dd0,
    0x1458_8f14,
    0x8f16_68c9,
    0x6d95_3e2c,
    0x4abd_af10,
    0xbc63_3b39,
    0x0a86_2f81,
    0x6c07_a2c2,
];

/// `powerOfTen`'s `aBase[p]`: 10^p for p in 0..27, shifted so its top bit is bit 63. Exact: 10^p = 2^p * 5^p and
/// 5^26 < 2^61, so the shifted value has no bits below the 64.
fn base(p: u32) -> u64 {
    let v = 10u128.pow(p);
    ((v << v.leading_zeros()) >> 64) as u64
}

/// `sqlite3Multiply160`: the top 96 bits of (a·2^32 + lo)·b, as the top 64 and the next 32.
fn multiply160(a: u64, lo: u32, b: u64) -> (u64, u32) {
    let mut r = u128::from(a) * u128::from(b);
    r += (u128::from(lo) * u128::from(b)) >> 32;
    ((r >> 64) as u64, (r >> 32) as u32)
}

/// `powerOfTen(p)`: the most significant 64 bits of 10^p (and the next 32), for p in -348..=347.
fn power_of_ten(p: i32) -> (u64, u32) {
    let (g, n);
    if p < 0 {
        if p == -1 {
            return (SCALE[13], SCALE_LO[13]);
        }
        // C's `/` and `%` truncate toward zero, as Rust's do.
        let (mut gg, mut nn) = (p / 27, p % 27);
        if nn != 0 {
            gg -= 1;
            nn += 27;
        }
        (g, n) = (gg, nn);
    } else if p < 27 {
        return (base(p as u32), 0);
    } else {
        (g, n) = (p / 27, p % 27);
    }
    let i = (g + 13) as usize;
    let s = SCALE[i];
    if n == 0 {
        return (s, SCALE_LO[i]);
    }
    let (mut x, mut lo) = multiply160(s, SCALE_LO[i], base(n as u32));
    if x & (1 << 63) == 0 {
        x = (x << 1) | u64::from((lo >> 31) & 1);
        lo = (lo << 1) | 1;
    }
    (x, lo)
}

/// `pwr10to2` and `pwr2to10` (arithmetic right shifts, as in C on the platforms SQLite supports).
fn pwr10to2(p: i32) -> i32 {
    (p * 108_853) >> 15
}
fn pwr2to10(p: i32) -> i32 {
    (p * 78_913) >> 18
}

/// `sqlite3Fp2Convert10(m, e, 18)`: m·2^e ≈ d·10^p with at least 18 significant digits in d. Returns (d, p).
fn convert10_18(m: u64, e: i32) -> (u64, i32) {
    let p = 18 - 1 - pwr2to10(e + 63);
    let h = ((u128::from(m) * u128::from(power_of_ten(p).0)) >> 64) as u64;
    let h = h >> (-(e + pwr10to2(p) + 2)) as u32;
    ((h + ((h << 1) & 2)) >> 1, -p)
}

/// `sqlite3FpDecode(r, -3, 16)` for a finite, non-zero `r`: the significant digits (no trailing zeros) and the
/// position of the decimal point (`iDP`: digits before it).
fn decode(r: f64) -> (Vec<u8>, i32) {
    let bits = r.abs().to_bits();
    let mut e = ((bits >> 52) & 0x7ff) as i32;
    let mut v = bits & 0x000f_ffff_ffff_ffff;
    if e == 0 {
        let nn = v.leading_zeros() as i32;
        v <<= nn;
        e = -1074 - nn;
    } else {
        v = (v << 11) | (1 << 63);
        e -= 1086;
    }
    let (v, exp) = convert10_18(v, e);
    let mut z: Vec<u8> = v.to_string().into_bytes();
    let mut n = z.len() as i32;
    let mut idp = n + exp;
    // iRound <= 0: round to 3 digits right of the point, at most 16 significant digits.
    let mut iround = idp + 3;
    if iround == 0 && z[0] >= b'5' {
        iround = 1;
        z.insert(0, b'0');
        n += 1;
        idp += 1;
    }
    if iround > 0 && (iround < n || n > 16) {
        iround = iround.min(16);
        n = iround;
        if z[iround as usize] >= b'5' {
            let mut j = iround as usize - 1;
            loop {
                z[j] += 1;
                if z[j] <= b'9' {
                    break;
                }
                z[j] = b'0';
                if j == 0 {
                    z.insert(0, b'1');
                    n += 1;
                    idp += 1;
                    break;
                }
                j -= 1;
            }
        }
    }
    z.truncate(n as usize);
    while z.len() > 1 && z[z.len() - 1] == b'0' {
        z.pop();
    }
    (z, idp)
}

/// `printf("%.3f", r)` as SQLite writes it.
pub fn fixed3(r: f64) -> String {
    if r.is_nan() {
        return "NaN".into();
    }
    if r.is_infinite() {
        return if r < 0.0 { "-Inf".into() } else { "Inf".into() };
    }
    // `r == 0.0` (either sign) decodes as "+", one digit "0", iDP 1.
    let (z, idp, negative) = if r == 0.0 {
        (vec![b'0'], 1, false)
    } else {
        let (z, idp) = decode(r);
        (z, idp, r < 0.0)
    };
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    let mut precision: i32 = 3;
    let mut e2 = idp - 1;
    let mut j = 0usize;
    if e2 < 0 {
        out.push('0');
    } else {
        j = ((e2 + 1) as usize).min(z.len());
        out.extend(z[..j].iter().map(|&b| b as char));
        e2 -= j as i32;
        if e2 >= 0 {
            out.extend(std::iter::repeat_n('0', (e2 + 1) as usize));
            e2 = -1;
        }
    }
    out.push('.');
    if e2 < -1 {
        let nn = (-1 - e2).min(precision);
        out.extend(std::iter::repeat_n('0', nn as usize));
        precision -= nn;
    }
    if precision > 0 {
        let nn = ((z.len() - j) as i32).min(precision);
        if nn > 0 {
            out.extend(z[j..j + nn as usize].iter().map(|&b| b as char));
            precision -= nn;
        }
        out.extend(std::iter::repeat_n('0', precision as usize));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_base_table_matches_sqlite() {
        // A few of `aBase[]` as printed in sqlite3.c.
        assert_eq!(base(0), 0x8000_0000_0000_0000);
        assert_eq!(base(15), 0xe35f_a931_a000_0000);
        assert_eq!(base(1), 0xa000_0000_0000_0000);
    }

    #[test]
    fn known_values() {
        assert_eq!(
            fixed3(-9_223_372_036_854_775_808.0),
            "-9223372036854776000.000"
        );
        assert_eq!(
            fixed3(-18_446_744_073_709_551_616.0),
            "-18446744073709550000.000"
        );
        assert_eq!(fixed3(2.5), "2.500");
        assert_eq!(fixed3(-0.0), "0.000");
        assert_eq!(fixed3(0.0), "0.000");
        assert_eq!(fixed3(1.0 / 3.0), "0.333");
    }
}
