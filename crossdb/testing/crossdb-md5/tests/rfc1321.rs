//! RFC 1321's test suite (appendix A.5), the constant table, incremental feeding, and a differential test against
//! `openssl dgst -md5` (rule 19, DB 6 decision W).
#![forbid(unsafe_code)]

use crossdb_md5::{Md5, T, digest, hex};

/// RFC 1321 appendix A.5, "Test suite": each input and its digest, as printed by the reference `mddriver -x`.
const SUITE: [(&str, &str); 7] = [
    ("", "d41d8cd98f00b204e9800998ecf8427e"),
    ("a", "0cc175b9c0f1b6a831c399e269772661"),
    ("abc", "900150983cd24fb0d6963f7d28e17f72"),
    ("message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
    (
        "abcdefghijklmnopqrstuvwxyz",
        "c3fcd3d76192e4007dfb496cca67e13b",
    ),
    (
        "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
        "d174ab98d277d9f5a5611c2c9f419d9f",
    ),
    (
        "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
        "57edf4a22be3c955ac49da2e2107b67a",
    ),
];

#[test]
fn the_rfc_1321_test_suite_passes() {
    for (input, want) in SUITE {
        assert_eq!(hex(&digest(input.as_bytes())), want, "MD5({input:?})");
    }
}

#[test]
fn the_constant_table_is_the_integer_part_of_2_to_the_32_times_abs_sin_i() {
    for (i, &t) in T.iter().enumerate() {
        let want = (4_294_967_296.0 * ((i + 1) as f64).sin().abs()).floor() as u32;
        assert_eq!(t, want, "T[{}]", i + 1);
    }
}

#[test]
fn feeding_in_pieces_gives_the_one_shot_digest() {
    let data: Vec<u8> = (0..1000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    for len in [0, 1, 55, 56, 57, 63, 64, 65, 119, 120, 128, 999, 1000] {
        let whole = digest(&data[..len]);
        for step in [1, 3, 63, 64, 65] {
            let mut m = Md5::new();
            for piece in data[..len].chunks(step) {
                m.update(piece);
            }
            assert_eq!(m.finish(), whole, "len {len}, step {step}");
        }
    }
}

/// The digest of every length from 0 to 300 bytes (all padding cases) and of a 1 MiB input agrees with OpenSSL.
#[test]
#[cfg_attr(miri, ignore = "runs openssl")]
fn the_digest_agrees_with_openssl() {
    let dir = std::env::temp_dir().join(format!("crossdb-md5-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut lens: Vec<usize> = (0..=300).collect();
    lens.push(1 << 20);
    let data: Vec<u8> = (0..(1u32 << 20))
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let mut files = Vec::new();
    for &len in &lens {
        let f = dir.join(format!("{len}.bin"));
        std::fs::write(&f, &data[..len]).unwrap();
        files.push(f);
    }
    let out = match std::process::Command::new("openssl")
        .args(["dgst", "-md5", "-r"])
        .args(&files)
        .output()
    {
        Ok(o) if o.status.success() => o,
        other => {
            let _ = std::fs::remove_dir_all(&dir);
            if std::env::var("CROSSDB_ORACLES_REQUIRED").is_ok_and(|v| v == "1") {
                panic!("openssl dgst -md5 failed: {other:?}");
            }
            eprintln!("skipped: openssl is not available ({other:?})");
            return;
        }
    };
    let text = String::from_utf8(out.stdout).unwrap();
    let got: Vec<&str> = text
        .lines()
        .map(|l| l.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(got.len(), lens.len());
    for (&len, want) in lens.iter().zip(got) {
        assert_eq!(hex(&digest(&data[..len])), want, "length {len}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
