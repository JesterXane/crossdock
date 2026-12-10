//! `INT256` and `UINT256` against Rust's `i128`/`u128` where the values fit, plus the boundaries, the byte orders
//! and the canonical text.
#![forbid(unsafe_code)]

use crossdb_types::ValueError;
use crossdb_types::num::{I256, U256};

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    /// A u128 with a random number of significant bits, so small and large values both occur.
    fn u128(&mut self) -> u128 {
        let v = u128::from(self.next()) | (u128::from(self.next()) << 64);
        v >> (self.next() % 128)
    }
    fn i128(&mut self) -> i128 {
        let v = self.u128() as i128;
        if self.next() & 1 == 1 {
            v.wrapping_neg()
        } else {
            v
        }
    }
}

/// 2^n in decimal, by repeated doubling of a digit string (independent of the crate's arithmetic).
fn pow2_decimal(n: u32) -> String {
    let mut digits = vec![1u8]; // little-endian decimal digits
    for _ in 0..n {
        let mut carry = 0;
        for d in digits.iter_mut() {
            let v = *d * 2 + carry;
            *d = v % 10;
            carry = v / 10;
        }
        if carry > 0 {
            digits.push(carry);
        }
    }
    digits.iter().rev().map(|d| char::from(b'0' + d)).collect()
}

fn minus_one(decimal: &str) -> String {
    let mut d: Vec<u8> = decimal.bytes().map(|b| b - b'0').collect();
    let mut i = d.len() - 1;
    while d[i] == 0 {
        d[i] = 9;
        i -= 1;
    }
    d[i] -= 1;
    let s: String = d.iter().map(|x| char::from(b'0' + x)).collect();
    s.trim_start_matches('0').to_string()
}

#[test]
fn boundaries_and_text() {
    let two_256 = pow2_decimal(256);
    let two_255 = pow2_decimal(255);
    assert_eq!(U256::MAX.to_string(), minus_one(&two_256));
    assert_eq!(I256::MAX.to_string(), minus_one(&two_255));
    assert_eq!(I256::MIN.to_string(), format!("-{two_255}"));
    assert_eq!(U256::parse(&U256::MAX.to_string()).unwrap(), U256::MAX);
    assert_eq!(I256::parse(&I256::MIN.to_string()).unwrap(), I256::MIN);
    assert_eq!(I256::parse(&I256::MAX.to_string()).unwrap(), I256::MAX);
    assert!(matches!(
        U256::parse(&two_256),
        Err(ValueError::OutOfRange { .. })
    ));
    assert!(matches!(
        I256::parse(&two_255),
        Err(ValueError::OutOfRange { .. })
    ));
    assert!(I256::parse(&format!("-{}", pow2_decimal(255).replace('8', "9"))).is_err());
    assert!(I256::parse(&format!("-{two_255}")).is_ok());
    assert_eq!(U256::ZERO.to_string(), "0");
    assert_eq!(I256::MINUS_ONE.to_string(), "-1");
    assert_eq!(I256::parse("-0").unwrap(), I256::ZERO);
    for bad in [
        "", "-", "+1", "01", "-01", " 1", "1 ", "1.0", "1e3", "0x1", "١",
    ] {
        assert!(
            matches!(I256::parse(bad), Err(ValueError::Parse { .. })),
            "{bad:?}"
        );
    }
    for bad in ["-1", "-0", "", "00"] {
        assert!(U256::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn bytes_both_orders() {
    let v = U256([
        0x0102_0304_0506_0708,
        0x1112_1314_1516_1718,
        0x2122_2324_2526_2728,
        0x3132_3334_3536_3738,
    ]);
    let le = v.to_le_bytes();
    assert_eq!(&le[..8], &0x0102_0304_0506_0708u64.to_le_bytes());
    assert_eq!(le[31], 0x31);
    let be = v.to_be_bytes();
    assert_eq!(be[0], 0x31);
    assert_eq!(be[31], 0x08);
    assert_eq!(U256::from_le_bytes(le), v);
    assert_eq!(U256::from_be_bytes(be), v);
    let n = I256::from(-2i128);
    assert_eq!(n.to_le_bytes()[0], 0xfe);
    assert!(n.to_le_bytes()[1..].iter().all(|&b| b == 0xff));
    assert_eq!(I256::from_be_bytes(n.to_be_bytes()), n);
    assert_eq!(I256::from_le_bytes(n.to_le_bytes()), n);
}

#[test]
fn signed_arithmetic_against_i128() {
    let mut r = Rng(256);
    for i in 0..100_000 {
        let (a, b) = (r.i128(), r.i128());
        let (x, y) = (I256::from(a), I256::from(b));
        assert_eq!(x.cmp(&y), a.cmp(&b), "#{i}");
        assert_eq!(i128::try_from(x).unwrap(), a);
        assert_eq!(x.to_string(), a.to_string());
        assert_eq!(I256::parse(&a.to_string()).unwrap(), x);
        // in 256 bits these never overflow; compare with i128 where it doesn't overflow either
        let sum = x.checked_add(y).unwrap();
        let diff = x.checked_sub(y).unwrap();
        let prod = x.checked_mul(y).unwrap();
        if let Some(s) = a.checked_add(b) {
            assert_eq!(sum, I256::from(s));
        } else {
            assert!(i128::try_from(sum).is_err());
        }
        if let Some(s) = a.checked_sub(b) {
            assert_eq!(diff, I256::from(s));
        }
        if let Some(p) = a.checked_mul(b) {
            assert_eq!(prod, I256::from(p));
        }
        assert_eq!(sum.checked_sub(y).unwrap(), x);
        if b != 0 {
            let (q, rem) = (x.checked_div(y).unwrap(), x.checked_rem(y).unwrap());
            if let (Some(qq), Some(rr)) = (a.checked_div(b), a.checked_rem(b)) {
                assert_eq!((q, rem), (I256::from(qq), I256::from(rr)), "#{i} {a} / {b}");
            }
            assert_eq!(q.checked_mul(y).unwrap().checked_add(rem).unwrap(), x);
            if !prod.is_zero() {
                assert_eq!(prod.checked_div(y).unwrap(), x);
            }
        } else {
            assert_eq!(x.checked_div(y), Err(ValueError::DivisionByZero));
            assert_eq!(x.checked_rem(y), Err(ValueError::DivisionByZero));
        }
        assert_eq!(x.checked_neg().unwrap().checked_neg().unwrap(), x);
    }
}

#[test]
fn unsigned_arithmetic_against_u128() {
    let mut r = Rng(255);
    for i in 0..100_000 {
        let (a, b) = (r.u128(), r.u128());
        let (x, y) = (U256::from(a), U256::from(b));
        assert_eq!(x.cmp(&y), a.cmp(&b), "#{i}");
        assert_eq!(x.to_string(), a.to_string());
        assert_eq!(U256::parse(&a.to_string()).unwrap(), x);
        let sum = x.checked_add(y).unwrap();
        if let Some(s) = a.checked_add(b) {
            assert_eq!(sum, U256::from(s));
        } else {
            assert!(u128::try_from(sum).is_err());
        }
        match a.checked_sub(b) {
            Some(d) => assert_eq!(x.checked_sub(y).unwrap(), U256::from(d)),
            None => assert!(matches!(x.checked_sub(y), Err(ValueError::Overflow { .. }))),
        }
        let prod = x.checked_mul(y).unwrap();
        if let Some(p) = a.checked_mul(b) {
            assert_eq!(prod, U256::from(p));
        }
        if let (Some(q), Some(rem)) = (a.checked_div(b), a.checked_rem(b)) {
            assert_eq!(x.checked_div(y).unwrap(), U256::from(q));
            assert_eq!(x.checked_rem(y).unwrap(), U256::from(rem));
            assert_eq!(prod.checked_div(y).unwrap(), x);
        }
        // shifts
        let n = (r.next() % 260) as u32;
        let shifted = x << n;
        if n < 128 {
            assert_eq!(shifted >> n, x & (U256::MAX >> n));
        } else if n >= 256 {
            assert!(shifted.is_zero());
        }
        assert_eq!(x.bit_len(), 128 - a.leading_zeros());
    }
}

#[test]
fn overflow_at_the_boundaries() {
    assert!(matches!(
        U256::MAX.checked_add(U256::ONE),
        Err(ValueError::Overflow { .. })
    ));
    assert!(matches!(
        U256::MAX.checked_mul(U256::from(2u64)),
        Err(ValueError::Overflow { .. })
    ));
    assert!(matches!(
        U256::ONE.checked_neg(),
        Err(ValueError::Overflow { .. })
    ));
    assert_eq!(U256::ZERO.checked_neg().unwrap(), U256::ZERO);
    assert!(matches!(
        I256::MAX.checked_add(I256::ONE),
        Err(ValueError::Overflow { .. })
    ));
    assert!(matches!(
        I256::MIN.checked_sub(I256::ONE),
        Err(ValueError::Overflow { .. })
    ));
    assert!(matches!(
        I256::MIN.checked_neg(),
        Err(ValueError::Overflow { .. })
    ));
    assert!(matches!(
        I256::MIN.checked_div(I256::MINUS_ONE),
        Err(ValueError::Overflow { .. })
    ));
    assert_eq!(I256::MIN.checked_rem(I256::MINUS_ONE).unwrap(), I256::ZERO);
    assert!(matches!(
        I256::MIN.checked_mul(I256::MINUS_ONE),
        Err(ValueError::Overflow { .. })
    ));
    assert_eq!(I256::MIN.checked_mul(I256::ONE).unwrap(), I256::MIN);
    assert_eq!(I256::MAX.checked_add(I256::MIN).unwrap(), I256::MINUS_ONE);
    assert!(I256::MIN < I256::MINUS_ONE && I256::MINUS_ONE < I256::ZERO && I256::ZERO < I256::MAX);
    assert_eq!(I256::MIN.unsigned_abs(), U256::ONE << 255);
    assert_eq!(
        U256::MAX.div_rem(U256::MAX).unwrap(),
        (U256::ONE, U256::ZERO)
    );
    assert_eq!(
        U256::MAX.div_rem(U256::ONE << 255).unwrap(),
        (U256::ONE, U256::MAX >> 1)
    );
    assert!(U256::try_from(I256::MINUS_ONE).is_err());
    assert!(I256::try_from(U256::ONE << 255).is_err());
    assert!(u128::try_from(U256::ONE << 128).is_err());
    assert!(i128::try_from(I256::from(i128::MIN)).is_ok());
    assert!(i128::try_from(I256::from(i128::MIN).checked_sub(I256::ONE).unwrap()).is_err());
    assert!(i128::try_from(I256::from(u128::MAX)).is_err());
}
