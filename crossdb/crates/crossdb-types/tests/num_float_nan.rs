//! The exact NaN text at every width: every NaN bit pattern (quiet or signaling, either sign, any payload) has a
//! `to_hex_text` form that `parse` reads back to the same bits, in the form the .NET side writes: `NaN` for the
//! default NaN only, `[-]NaN(0x<payload>)` for every other quiet NaN, `[-]sNaN(0x<payload>)` for a signaling NaN,
//! the payload being the trailing significand without the quiet bit, lowercase, no leading zeros. The canonical
//! `to_text` stays `NaN`.
#![forbid(unsafe_code)]

use crossdb_types::num::{F16, F128, F256, Ieee, U256};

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
}

/// Random NaN bit patterns of `T` (payloads of every length, both signs, quiet and signaling) round-trip.
fn round_trip<T: Ieee + std::fmt::Debug>(seed: u64) {
    let (e, t) = (T::EXPONENT_BITS, T::FRACTION_BITS);
    let quiet_bit = U256::ONE << (t - 1);
    let mut r = Rng(seed);
    for i in 0..5_000 {
        let random = U256([r.next(), r.next(), r.next(), r.next()]);
        let len = (r.next() % u64::from(t)) as u32; // payload bits kept: 0 to t − 1
        let payload = random & (U256::ONE << len).wrapping_sub(U256::ONE);
        let quiet = r.next() & 1 == 1 || payload.is_zero();
        let neg = r.next() & 1 == 1;
        let mut bits = (U256::ONE << (e + t)).wrapping_sub(U256::ONE << t) | payload;
        if quiet {
            bits = bits | quiet_bit;
        }
        if neg {
            bits = bits | (U256::ONE << (e + t));
        }
        let v = T::from_bits256(bits);
        assert!(v.is_nan());
        assert_eq!(v.to_text(), "NaN");
        let text = v.to_hex_text();
        let back = T::parse(&text).unwrap_or_else(|e| panic!("#{i} {text}: {e}"));
        assert_eq!(back.to_bits256(), bits, "#{i} {text}");
        let hex = format!(
            "0x{}",
            text.split("0x")
                .nth(1)
                .unwrap_or("0)")
                .trim_end_matches(')')
        );
        let expected = if quiet && !neg && payload.is_zero() {
            "NaN".to_string()
        } else {
            format!(
                "{}{}NaN({hex})",
                if neg { "-" } else { "" },
                if quiet { "" } else { "s" }
            )
        };
        assert_eq!(text, expected);
        let digits = hex.trim_start_matches("0x");
        assert!(digits == "0" || !digits.starts_with('0'), "{text}");
        assert!(!digits.bytes().any(|b| b.is_ascii_uppercase()), "{text}");
    }
}

#[test]
fn every_width_round_trips_random_nans() {
    round_trip::<F16>(16);
    round_trip::<f32>(32);
    round_trip::<f64>(64);
    round_trip::<F128>(128);
    round_trip::<F256>(256);
}

#[test]
fn binary16_every_nan_round_trips() {
    for bits in 0..=u16::MAX {
        let v = F16(bits);
        if v.is_nan() {
            assert_eq!(
                F16::parse(&v.to_hex_text()).unwrap().0,
                bits,
                "{}",
                v.to_hex_text()
            );
        }
    }
}

#[test]
fn forms_agree_with_the_dotnet_examples() {
    let quiet = 0x7ff8_0000_0000_0000u64;
    for (bits, text) in [
        (quiet, "NaN"),
        (quiet | 0x123, "NaN(0x123)"),
        (quiet | (1 << 63), "-NaN(0x0)"),
        (0xfff7_ffff_ffff_ffff, "-sNaN(0x7ffffffffffff)"),
        (0x7ff0_0000_0000_0001, "sNaN(0x1)"),
    ] {
        let v = f64::from_bits(bits);
        assert_eq!(Ieee::to_hex_text(v), text);
        assert_eq!(
            <f64 as Ieee>::parse(text).unwrap().to_bits(),
            bits,
            "{text}"
        );
        assert_eq!(Ieee::to_text(v), "NaN");
    }
    // `-NaN` is read as the negative quiet NaN with payload 0
    assert_eq!(
        <f64 as Ieee>::parse("-NaN").unwrap().to_bits(),
        quiet | (1 << 63)
    );
    assert_eq!(F16(0x7e00).to_hex_text(), "NaN");
    assert_eq!(F16(0x7c01).to_hex_text(), "sNaN(0x1)");
    assert_eq!(F16(0xfdff).to_hex_text(), "-sNaN(0x1ff)");
    // a payload that needs the quiet bit's position, or more, does not fit
    assert!(F16::parse("NaN(0x200)").is_err());
    assert!(F16::parse("NaN(0x1ff)").is_ok());
    let wide = format!("NaN(0x7{})", "f".repeat(58)); // 235 bits: binary256's payload width
    assert!(F256::parse(&wide).is_ok());
    assert!(F128::parse(&wide).is_err());
}
