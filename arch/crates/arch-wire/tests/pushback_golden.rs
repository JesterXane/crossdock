//! Rule 14: the retry pushback golden cases of revision 1.2 (ARCH 13) in `golden/rpc/v1/` (wiki ARCH-RPC-Format,
//! "Retry pushback"): `pushback-<name>.trailers`, the trailer fields of a failed call, one `name: value` line each,
//! and `pushback-<name>.pushback`, what a client must read from them: `wait <ms>`, `no-retry`, or empty when the field
//! is absent. A server given that pushback must write the field byte for byte, for the cases named
//! `pushback-write-*`.
//!
//! `ARCH_GOLDEN_WRITE=1 cargo test -p arch-wire --test pushback_golden` writes the cases listed here that are missing
//! (never changes a file); rule 14's DIGESTS gate refuses any change to a committed golden file.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use arch_wire::{RETRY_PUSHBACK_FIELD, RetryPushback};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/rpc/v1")
}

/// The cases: a name and the pushback field's value, if present.
const CASES: [(&str, Option<&str>); 11] = [
    ("pushback-write-wait-250", Some("250")),
    ("pushback-write-wait-0", Some("0")),
    ("pushback-write-wait-max", Some("2147483647")),
    ("pushback-write-no-retry", Some("-1")),
    ("pushback-negative", Some("-250")),
    ("pushback-leading-zero", Some("0250")),
    ("pushback-negative-zero", Some("-0")),
    ("pushback-overflow", Some("2147483648")),
    ("pushback-plus", Some("+5")),
    ("pushback-text", Some("soon")),
    ("pushback-absent", None),
];

fn trailers(value: Option<&str>) -> String {
    let mut t = String::from("grpc-status: 14\ngrpc-message: shutting%20down\n");
    if let Some(v) = value {
        t.push_str(&format!("{RETRY_PUSHBACK_FIELD}: {v}\n"));
    }
    t
}

fn read(trailers: &str) -> String {
    let field = trailers
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{RETRY_PUSHBACK_FIELD}: ")));
    match field.map(|v| RetryPushback::read(v.as_bytes())) {
        Some(RetryPushback::Wait(ms)) => format!("wait {ms}\n"),
        Some(RetryPushback::NoRetry) => "no-retry\n".to_string(),
        None => String::new(),
    }
}

#[test]
fn revision_1_2_pushback_cases_read_and_write() {
    let write = std::env::var_os("ARCH_GOLDEN_WRITE").is_some();
    for (name, value) in CASES {
        let tp = dir().join(format!("{name}.trailers"));
        let vp = dir().join(format!("{name}.pushback"));
        if write && !tp.exists() && !vp.exists() {
            let t = trailers(value);
            fs::write(&vp, read(&t)).unwrap();
            fs::write(&tp, t).unwrap();
        }
        let t = fs::read_to_string(&tp).unwrap_or_else(|e| panic!("{name}: {e}"));
        let v = fs::read_to_string(&vp).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(read(&t), v, "{name}");
        if name.starts_with("pushback-write-") {
            let p = RetryPushback::read(value.unwrap().as_bytes());
            assert_eq!(
                p.write(),
                value.unwrap(),
                "{name}: a server writes the field as given"
            );
        }
    }
}
