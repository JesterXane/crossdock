//! `bitpack`: `seq-pack/1` and `fastlanes-pack/1` from `crossdb-prims` (DB 4, JAM-731; wiki CrossDB-Storage-Format).
//!
//! Unpacking runs on every SIMD tier the CPU has, and every tier must give the same values or the same error as the
//! scalar tier. A run that unpacks must pack back to exactly its bytes. FastLanes vectors also go through the
//! Unified Transposed Layout and back.
//!
//! Input: a mode byte (`seq`, or FastLanes over `u8`, `u16`, `u32` or `u64`), a width byte, a count byte (`seq` with
//! width 0 only), then the packed bytes. For `seq` the value count is as many as the bytes hold (at most 4096); for
//! FastLanes the bytes are read as little-endian words and zero-padded to one vector.

use crossdb_fuzz::target::{Target, no_seeds};
use crossdb_prims::bitpack::fastlanes::{self, VECTOR, Word};
use crossdb_prims::bitpack::seq;
use crossdb_prims::simd::{ALL_TIERS, Tier};

const HEADER: usize = 3;
const MODES: u8 = 5;

/// The target.
pub const TARGET: Target = Target {
    name: "bitpack",
    run,
    dictionary: &[],
    layout: None,
    seeds,
    max_len: 9 * 1024,
};

#[cfg(test)]
/// Where width `w`'s run starts in the `seq-pack` golden file (runs for widths 0 to 64, 1000 values each).
fn seq_golden_offset(w: u32) -> usize {
    (0..w).map(|x| seq::packed_len(1000, x)).sum()
}

/// `seq` seeds: the first 64 golden values at a few widths, packed.
fn seeds() -> Vec<Vec<u8>> {
    let mut v = no_seeds();
    for w in [1u32, 7, 13, 32, 63, 64] {
        let values: Vec<u64> = seq::golden_values(w).into_iter().take(64).collect();
        let mut s = vec![0, w as u8, 0];
        seq::pack(&values, w, &mut s).expect("golden values fit");
        v.push(s);
    }
    for (mode, w) in [(1u8, 3u8), (2, 11), (3, 17), (4, 40)] {
        v.push(vec![mode, w, 0, 0xA5, 0x5A, 0xFF]);
    }
    v
}

fn available() -> impl Iterator<Item = Tier> {
    ALL_TIERS.into_iter().filter(|t| t.is_available())
}

fn run_seq(width: u32, count_byte: u8, bytes: &[u8]) {
    let count = if width == 0 {
        usize::from(count_byte)
    } else {
        (bytes.len() * 8 / width as usize).min(4096)
    };
    let bytes = &bytes[..seq::packed_len(count, width).min(bytes.len())];
    let mut scalar = vec![0u64; count];
    let want =
        seq::unpack_with(Tier::Scalar, bytes, width, &mut scalar).expect("scalar always runs");
    for tier in available() {
        let mut out = vec![0u64; count];
        let got = seq::unpack_with(tier, bytes, width, &mut out).expect("available");
        assert_eq!(
            got,
            want,
            "seq: tier {} disagrees on the result",
            tier.label()
        );
        if got.is_ok() {
            assert_eq!(
                out,
                scalar,
                "seq: tier {} disagrees on the values",
                tier.label()
            );
        }
    }
    if want.is_ok() {
        let mut again = Vec::new();
        seq::pack(&scalar, width, &mut again).expect("unpacked values fit");
        assert_eq!(again, bytes, "seq: repacking differs");
    }
}

fn run_fastlanes<T: Word>(width: u32, bytes: &[u8]) {
    let size = (T::BITS / 8) as usize;
    let len = fastlanes::packed_len::<T>(width.min(T::BITS));
    let mut packed = vec![T::default(); len];
    for (i, w) in packed.iter_mut().enumerate() {
        let mut v = 0u64;
        for k in 0..size {
            v |= u64::from(bytes.get(i * size + k).copied().unwrap_or(0)) << (8 * k);
        }
        *w = T::from_u64(v);
    }
    let mut scalar = [T::default(); VECTOR];
    let want = fastlanes::unpack_with(Tier::Scalar, &packed, width, &mut scalar)
        .expect("scalar always runs");
    for tier in available() {
        let mut out = [T::default(); VECTOR];
        let got = fastlanes::unpack_with(tier, &packed, width, &mut out).expect("available");
        assert_eq!(
            got,
            want,
            "fastlanes: tier {} disagrees on the result",
            tier.label()
        );
        if got.is_ok() {
            assert_eq!(
                out,
                scalar,
                "fastlanes: tier {} disagrees on the values",
                tier.label()
            );
        }
    }
    if want.is_ok() {
        for tier in available() {
            let mut again = vec![T::default(); len];
            fastlanes::pack_with(tier, &scalar, width, &mut again)
                .expect("available")
                .expect("unpacked values fit");
            assert_eq!(
                again,
                packed,
                "fastlanes: repacking on tier {} differs",
                tier.label()
            );
        }
        let mut t = [T::default(); VECTOR];
        let mut back = [T::default(); VECTOR];
        fastlanes::transpose(&scalar, &mut t);
        fastlanes::untranspose(&t, &mut back);
        assert_eq!(back, scalar, "fastlanes: transpose round trip");
    }
}

fn run(d: &[u8]) {
    let mut h = [0u8; HEADER];
    for (i, x) in h.iter_mut().enumerate() {
        *x = d.get(i).copied().unwrap_or(0);
    }
    let bytes = d.get(HEADER..).unwrap_or(&[]);
    // Widths up to one above the type's width, so the width check is exercised too.
    match h[0] % MODES {
        0 => run_seq(u32::from(h[1]) % 66, h[2], bytes),
        1 => run_fastlanes::<u8>(u32::from(h[1]) % 10, bytes),
        2 => run_fastlanes::<u16>(u32::from(h[1]) % 18, bytes),
        3 => run_fastlanes::<u32>(u32::from(h[1]) % 34, bytes),
        _ => run_fastlanes::<u64>(u32::from(h[1]) % 66, bytes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "Miri: it reads the golden file from disk")]
    fn the_seeds_run_and_match_the_golden_file() {
        let golden = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/crossdb-prims/golden/seq-pack/v1/seq-pack.bin"
        ))
        .unwrap();
        assert_eq!(seq_golden_offset(65), golden.len());
        for s in seeds() {
            run(&s);
            if s[0] == 0 {
                // The first 64 values of a golden run, packed, are the first bytes of that run in the golden file
                // when 64 values fill whole bytes (64 w bits always do).
                let w = u32::from(s[1]);
                let at = seq_golden_offset(w);
                assert_eq!(
                    &s[HEADER..],
                    &golden[at..at + s.len() - HEADER],
                    "width {w}"
                );
            }
        }
    }
}
