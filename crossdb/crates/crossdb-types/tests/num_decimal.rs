//! `DECIMAL`: parsing and the canonical text, numeric equality, the rounding modes (with .NET `MidpointRounding`
//! meanings, https://learn.microsoft.com/en-us/dotnet/api/system.midpointrounding), exact arithmetic that fails
//! rather than round, and the normalized form used by the key encoding.
#![forbid(unsafe_code)]

use RoundingMode::{AwayFromZero, ToEven, ToNegativeInfinity, ToPositiveInfinity, ToZero};
use crossdb_types::ValueError;
use crossdb_types::num::{Decimal, RoundingMode};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

const MODES: [RoundingMode; 5] = [
    ToEven,
    AwayFromZero,
    ToZero,
    ToNegativeInfinity,
    ToPositiveInfinity,
];

fn d(text: &str) -> Decimal {
    Decimal::parse(text).unwrap()
}

fn hash(v: Decimal) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

#[test]
fn parse_keeps_the_written_scale_and_formats_canonically() {
    for (text, c, s) in [
        ("12.50", 1250, 2),
        ("0", 0, 0),
        ("0.00", 0, 2),
        ("-1", -1, 0),
        ("-0.001", -1, 3),
        (
            "99999999999999999999999999999999999999",
            99_999_999_999_999_999_999_999_999_999_999_999_999,
            0,
        ),
        ("0.00000000000000000000000000000000000001", 1, 38),
        (
            "-9.9999999999999999999999999999999999999",
            -99_999_999_999_999_999_999_999_999_999_999_999_999,
            37,
        ),
    ] {
        let v = d(text);
        assert_eq!((v.coefficient(), v.scale()), (c, s), "{text}");
        assert_eq!(v.to_string(), text);
    }
    // −0 is zero, with no sign
    assert_eq!(d("-0").coefficient(), 0);
    assert_eq!(d("-0").to_string(), "0");
    assert_eq!(d("-0.00").to_string(), "0.00");
    assert_eq!(Decimal::new(5, 3).unwrap().to_string(), "0.005");
    assert_eq!(Decimal::new(-123456, 2).unwrap().to_string(), "-1234.56");
}

#[test]
fn parse_rejects_non_canonical_and_out_of_range_text() {
    for bad in [
        "", "-", "+1", "01", "-01", "00.5", ".5", "5.", "1.2.3", "1e5", "1E5", " 1", "1 ", "1_0",
        "0x10", "--1", "NaN", "１",
    ] {
        assert!(
            matches!(Decimal::parse(bad), Err(ValueError::Parse { .. })),
            "{bad:?}"
        );
    }
    assert!(matches!(
        Decimal::parse("100000000000000000000000000000000000000"),
        Err(ValueError::OutOfRange { .. })
    ));
    assert!(Decimal::parse("1.0000000000000000000000000000000000000").is_ok());
    assert!(matches!(
        Decimal::parse("10.0000000000000000000000000000000000000"),
        Err(ValueError::OutOfRange { .. })
    ));
    assert!(matches!(
        Decimal::parse("0.000000000000000000000000000000000000001"), // scale 39
        Err(ValueError::OutOfRange { .. })
    ));
    assert!(Decimal::new(10i128.pow(38), 0).is_err());
    assert!(Decimal::new(-(10i128.pow(38)), 0).is_err());
    assert!(Decimal::new(1, 39).is_err());
}

#[test]
fn equality_order_and_hash_are_numeric() {
    assert_eq!(d("1.0"), d("1.00"));
    assert_eq!(d("1"), d("1.000"));
    assert_eq!(hash(d("1.0")), hash(d("1.00")));
    assert_eq!(hash(d("0")), hash(d("0.000")));
    assert_eq!(hash(d("-0.50")), hash(d("-0.5")));
    assert!(d("1.01") > d("1.009"));
    assert!(d("-1.01") < d("-1.009"));
    assert!(d("-0.0001") < d("0"));
    let max = d("99999999999999999999999999999999999999");
    let tiny = d("0.00000000000000000000000000000000000001");
    assert!(max > tiny && -max < -tiny);
    let mut v = [d("2.5"), d("-1"), d("0.10"), d("0.1"), d("-1.000"), d("10")];
    v.sort();
    let texts: Vec<String> = v.iter().map(|x| x.to_string()).collect();
    assert_eq!(texts, ["-1", "-1.000", "0.10", "0.1", "2.5", "10"]);
}

#[test]
fn rounding_modes_match_dotnet_midpoint_rounding() {
    // The documented examples' behaviour: 2.5 and −2.5 to an integer under each mode.
    let table = [
        ("2.5", ["2", "3", "2", "2", "3"]),
        ("-2.5", ["-2", "-3", "-2", "-3", "-2"]),
        ("3.5", ["4", "4", "3", "3", "4"]),
        ("2.4", ["2", "2", "2", "2", "3"]),
        ("2.6", ["3", "3", "2", "2", "3"]),
        ("-2.6", ["-3", "-3", "-2", "-3", "-2"]),
        ("-0.4", ["0", "0", "0", "-1", "0"]),
        ("0.0", ["0", "0", "0", "0", "0"]),
        ("2.50000000001", ["3", "3", "2", "2", "3"]),
    ];
    for (text, want) in table {
        for (m, w) in MODES.iter().zip(want) {
            assert_eq!(
                d(text).rescale(0, *m).unwrap().to_string(),
                w,
                "{text} {m:?}"
            );
        }
    }
    assert_eq!(d("1.2345").rescale(2, ToEven).unwrap().to_string(), "1.23");
    assert_eq!(d("1.2350").rescale(2, ToEven).unwrap().to_string(), "1.24");
    assert_eq!(d("1.2250").rescale(2, ToEven).unwrap().to_string(), "1.22");
    assert_eq!(d("1.5").rescale(3, ToZero).unwrap().to_string(), "1.500");
    assert_eq!(
        d("9.99").rescale(1, AwayFromZero).unwrap().to_string(),
        "10.0"
    );
}

#[test]
fn rescale_overflow_and_exactness() {
    let v = d("9999999999999999999999999999999999999.9"); // 38 digits at scale 1
    assert!(matches!(
        v.rescale(2, ToEven),
        Err(ValueError::Overflow { .. })
    ));
    assert_eq!(
        v.rescale(0, ToZero).unwrap().to_string(),
        "9999999999999999999999999999999999999"
    );
    assert!(v.rescale(0, AwayFromZero).is_ok());
    assert!(matches!(
        d("1.25").rescale_exact(1),
        Err(ValueError::Inexact { .. })
    ));
    assert_eq!(d("1.20").rescale_exact(1).unwrap().to_string(), "1.2");
    assert_eq!(d("1.2").rescale_exact(4).unwrap().to_string(), "1.2000");
    assert!(d("1").rescale(39, ToEven).is_err());
}

#[test]
fn arithmetic_is_exact_or_fails() {
    assert_eq!(d("1.5").checked_add(d("2.25")).unwrap().to_string(), "3.75");
    assert_eq!(
        d("1.50").checked_add(d("-1.5")).unwrap().to_string(),
        "0.00"
    );
    assert_eq!(
        d("0.1").checked_sub(d("0.30")).unwrap().to_string(),
        "-0.20"
    );
    assert_eq!(
        d("1.5").checked_mul(d("-2.25")).unwrap().to_string(),
        "-3.375"
    );
    assert_eq!(d("-0.5").checked_mul(d("0")).unwrap().to_string(), "0.0");
    let max = d("99999999999999999999999999999999999999");
    assert!(matches!(
        max.checked_add(d("1")),
        Err(ValueError::Overflow { .. })
    ));
    assert!(matches!(
        max.checked_sub(-d("1")),
        Err(ValueError::Overflow { .. })
    ));
    assert!(matches!(
        max.checked_mul(d("2")),
        Err(ValueError::Overflow { .. })
    ));
    // the product's scale (40) is above 38, but the two dropped digits are zeros: exact at scale 38
    let a = d("0.10000000000000000000"); // scale 20
    let b = d("0.10000000000000000000");
    assert_eq!(
        a.checked_mul(b).unwrap().to_string(),
        format!("0.01{}", "0".repeat(36))
    );
    // a non-zero digit below scale 38 can't be dropped
    let c = d("0.00000000000000000001"); // 1e-20
    assert!(matches!(c.checked_mul(c), Err(ValueError::Overflow { .. })));
    // too many digits, but trailing zeros: dropping them fits
    let e = d("1000000000.0000000000"); // 10^9: coefficient 10^19 (20 digits), scale 10
    // e × e = 10^18: coefficient 10^38 at scale 20 needs 39 digits; one trailing zero goes, scale 19
    assert_eq!(
        e.checked_mul(e).unwrap().to_string(),
        format!("1{}.{}", "0".repeat(18), "0".repeat(19))
    );
    // 10^19 × 10^19 = 10^38 needs 39 digits even at scale 0
    let f = d("10000000000000000000.0");
    assert!(matches!(f.checked_mul(f), Err(ValueError::Overflow { .. })));
}

#[test]
fn division_rounds_with_the_mode() {
    let one = d("1");
    let three = d("3");
    assert_eq!(
        one.checked_div(three, 5, ToEven).unwrap().to_string(),
        "0.33333"
    );
    assert_eq!(
        one.checked_div(three, 5, ToPositiveInfinity)
            .unwrap()
            .to_string(),
        "0.33334"
    );
    assert_eq!(
        (-one)
            .checked_div(three, 2, ToNegativeInfinity)
            .unwrap()
            .to_string(),
        "-0.34"
    );
    assert_eq!(
        (-one).checked_div(three, 2, ToZero).unwrap().to_string(),
        "-0.33"
    );
    assert_eq!(
        d("5").checked_div(d("2"), 0, ToEven).unwrap().to_string(),
        "2"
    );
    assert_eq!(
        d("5")
            .checked_div(d("2"), 0, AwayFromZero)
            .unwrap()
            .to_string(),
        "3"
    );
    assert_eq!(
        d("0.001")
            .checked_div(d("1000"), 2, ToEven)
            .unwrap()
            .to_string(),
        "0.00"
    );
    assert_eq!(
        d("-0.001")
            .checked_div(d("1000"), 2, ToEven)
            .unwrap()
            .to_string(),
        "0.00"
    );
    assert_eq!(
        d("7.5")
            .checked_div(d("0.25"), 1, ToEven)
            .unwrap()
            .to_string(),
        "30.0"
    );
    assert!(matches!(
        one.checked_div(d("0.00"), 2, ToEven),
        Err(ValueError::DivisionByZero)
    ));
    let max = d("99999999999999999999999999999999999999");
    assert!(matches!(
        max.checked_div(d("0.1"), 0, ToEven),
        Err(ValueError::Overflow { .. })
    ));
    let tiny = d("0.00000000000000000000000000000000000001");
    // 1 at scale 38 needs 39 digits; at scale 37 it fits
    assert!(matches!(
        max.checked_div(max, 38, ToEven),
        Err(ValueError::Overflow { .. })
    ));
    assert_eq!(
        max.checked_div(max, 37, ToEven).unwrap().to_string(),
        format!("1.{}", "0".repeat(37))
    );
    assert!(max.checked_div(tiny, 0, ToEven).is_err());
}

#[test]
fn normalized_form_round_trips() {
    for (text, neg, e, digits) in [
        ("12.50", false, 2, vec![1u8, 2, 5]),
        ("-0.00123", true, -2, vec![1, 2, 3]),
        ("100", false, 3, vec![1]),
        ("0.1", false, 0, vec![1]),
        (
            "99999999999999999999999999999999999999",
            false,
            38,
            vec![9; 38],
        ),
        (
            "0.00000000000000000000000000000000000001",
            false,
            -37,
            vec![1],
        ),
    ] {
        let v = d(text);
        assert_eq!(v.normalized(), Some((neg, e, digits.clone())), "{text}");
        let back = Decimal::from_normalized(neg, e, &digits, v.scale()).unwrap();
        assert_eq!(
            (back.coefficient(), back.scale()),
            (v.coefficient(), v.scale()),
            "{text}"
        );
    }
    assert_eq!(d("0.000").normalized(), None);
    assert_eq!(d("12.50").digits(), 4);
    assert_eq!(d("0").digits(), 0);
    assert_eq!(d("-0.001").digits(), 1);
    // at another scale: 12.5 at scale 4 is 12.5000
    assert_eq!(
        Decimal::from_normalized(false, 2, &[1, 2, 5], 4)
            .unwrap()
            .to_string(),
        "12.5000"
    );
    // not normalized, not representable without rounding, or too many digits
    assert!(Decimal::from_normalized(false, 1, &[], 0).is_err());
    assert!(Decimal::from_normalized(false, 1, &[0, 1], 2).is_err());
    assert!(Decimal::from_normalized(false, 2, &[1, 0], 2).is_err());
    assert!(Decimal::from_normalized(false, 1, &[10], 2).is_err());
    assert!(matches!(
        Decimal::from_normalized(false, 1, &[1, 5], 0),
        Err(ValueError::Inexact { .. })
    ));
    assert!(Decimal::from_normalized(false, 39, &[1], 0).is_err());
    assert!(Decimal::from_normalized(false, 38, &[1], 1).is_err());
    assert!(Decimal::from_normalized(false, i32::MAX, &[1], 0).is_err());
    assert!(matches!(
        Decimal::from_normalized(false, i32::MIN, &[1], 38),
        Err(ValueError::Inexact { .. })
    ));
    // every value from a pseudo-random coefficient and scale
    let mut s: u64 = 0x2545_f491_4f6c_dd1d;
    for _ in 0..20_000 {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        let c = (i128::from(s as i64) * i128::from((s >> 20) as u32)) % 10i128.pow(38);
        let scale = (s >> 58) as u8 % 39;
        let v = Decimal::new(c, scale).unwrap();
        match v.normalized() {
            None => assert_eq!(c, 0),
            Some((neg, e, digits)) => {
                let back = Decimal::from_normalized(neg, e, &digits, scale).unwrap();
                assert_eq!((back.coefficient(), back.scale()), (c, scale));
                assert_eq!(Decimal::parse(&v.to_string()).unwrap().coefficient(), c);
            }
        }
    }
}
