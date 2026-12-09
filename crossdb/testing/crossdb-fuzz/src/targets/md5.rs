//! `md5`: `crossdb-md5` (DB 6, JAM-733; rule 19, decision W). MD5 checks sqllogictest's hashed results; it is test
//! tooling, never shipped, and not used for security.
//!
//! - the digest equals an independent reference written here straight from RFC 1321's section 3 (the whole message
//!   padded up front, then the four rounds as the RFC's `FF`, `GG`, `HH` and `II` steps);
//! - feeding the input in pieces of any size gives the one-shot digest.
//!
//! Input: one byte giving the piece size (1 to 256), then the message.

use crossdb_fuzz::target::Target;
use crossdb_md5::{Md5, T, digest};

/// The target.
pub const TARGET: Target = Target {
    name: "md5",
    run,
    dictionary: &[&[0x80], &[0x00; 8]],
    layout: None,
    seeds,
    max_len: 4096,
};

fn seeds() -> Vec<Vec<u8>> {
    // RFC 1321 appendix A.5's inputs, and the padding edges (55, 56, 63, 64 bytes).
    let mut v: Vec<Vec<u8>> = [
        &b""[..],
        b"a",
        b"abc",
        b"message digest",
        b"abcdefghijklmnopqrstuvwxyz",
    ]
    .iter()
    .map(|m| [&[7u8][..], m].concat())
    .collect();
    for n in [55usize, 56, 63, 64, 119, 120] {
        let mut s = vec![13u8];
        s.extend((0..n).map(|i| i as u8));
        v.push(s);
    }
    v
}

fn run(input: &[u8]) {
    let Some((&step, message)) = input.split_first() else {
        return;
    };
    let want = reference(message);
    assert_eq!(
        digest(message),
        want,
        "one-shot digest differs from the reference"
    );
    let mut m = Md5::new();
    for piece in message.chunks(usize::from(step) + 1) {
        m.update(piece);
    }
    assert_eq!(
        m.finish(),
        want,
        "digest fed in pieces of {} differs",
        usize::from(step) + 1
    );
}

/// One of RFC 1321's auxiliary functions F, G, H, I (section 3.4).
type Aux = fn(u32, u32, u32) -> u32;
/// A round: its function, its four rotations, and which message word step `j` reads.
type Round = (Aux, [u32; 4], fn(usize) -> usize);

fn f(x: u32, y: u32, z: u32) -> u32 {
    (x & y) | (!x & z)
}
fn g(x: u32, y: u32, z: u32) -> u32 {
    (x & z) | (y & !z)
}
fn h(x: u32, y: u32, z: u32) -> u32 {
    x ^ y ^ z
}
fn i(x: u32, y: u32, z: u32) -> u32 {
    y ^ (x | !z)
}

/// RFC 1321 section 3, step by step: pad, append the length, then process each 16-word block.
pub fn reference(message: &[u8]) -> [u8; 16] {
    let mut m = message.to_vec();
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend_from_slice(&((message.len() as u64).wrapping_mul(8)).to_le_bytes());
    let (mut a, mut b, mut c, mut d) = (
        0x6745_2301u32,
        0xefcd_ab89u32,
        0x98ba_dcfeu32,
        0x1032_5476u32,
    );
    // `[abcd k s i]` means a = b + ((a + fun(b,c,d) + X[k] + T[i]) <<< s), with T 1-based as in the RFC.
    let step = |fun: Aux, a: u32, b: u32, c: u32, d: u32, x: u32, s: u32, t: usize| {
        b.wrapping_add(
            a.wrapping_add(fun(b, c, d))
                .wrapping_add(x)
                .wrapping_add(T[t - 1])
                .rotate_left(s),
        )
    };
    for block in m.chunks(64) {
        let x: Vec<u32> = block
            .chunks(4)
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
            .collect();
        let (aa, bb, cc, dd) = (a, b, c, d);
        let rounds: [Round; 4] = [
            (f, [7, 12, 17, 22], |j| j),
            (g, [5, 9, 14, 20], |j| (1 + 5 * j) % 16),
            (h, [4, 11, 16, 23], |j| (5 + 3 * j) % 16),
            (i, [6, 10, 15, 21], |j| (7 * j) % 16),
        ];
        let mut t = 1;
        for (fun, s, k) in rounds {
            for j in (0..16).step_by(4) {
                a = step(fun, a, b, c, d, x[k(j)], s[0], t);
                d = step(fun, d, a, b, c, x[k(j + 1)], s[1], t + 1);
                c = step(fun, c, d, a, b, x[k(j + 2)], s[2], t + 2);
                b = step(fun, b, c, d, a, x[k(j + 3)], s[3], t + 3);
                t += 4;
            }
        }
        a = a.wrapping_add(aa);
        b = b.wrapping_add(bb);
        c = c.wrapping_add(cc);
        d = d.wrapping_add(dd);
    }
    let mut out = [0u8; 16];
    for (n, w) in [a, b, c, d].iter().enumerate() {
        out[n * 4..n * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reference_passes_the_rfc_1321_test_suite() {
        for (input, want) in [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            (
                "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
                "57edf4a22be3c955ac49da2e2107b67a",
            ),
        ] {
            assert_eq!(crossdb_md5::hex(&reference(input.as_bytes())), want);
        }
    }

    #[test]
    fn the_seeds_run_clean() {
        for s in seeds() {
            run(&s);
        }
    }
}
