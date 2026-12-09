//! Artifact format 1: round trips, every refusal the wiki page lists, and the signature-first reading order.
#![forbid(unsafe_code)]

use arch_artifact::manifest::{
    Error, ExtraSyscall, FileEntry, Manifest, Protocol, Resources, Runtime,
};
use arch_artifact::signed::{OpenError, open, seal};
use crossdb_crypto::ed25519::{SigningKey, VerifyError};

fn file(path: &str, executable: bool, fill: u8) -> FileEntry {
    FileEntry {
        path: path.into(),
        executable,
        size: 10,
        sha512: [fill; 64],
    }
}

fn sample() -> Manifest {
    Manifest {
        unit: "crossdb-server".into(),
        release: "2026.12.09-1".into(),
        runtime: Runtime::StaticNative,
        entry: "bin/crossdb-server".into(),
        args: vec!["--data".into(), "/data".into()],
        env: vec![
            ("CROSSDB_LOG".into(), "info".into()),
            ("TZ".into(), "UTC".into()),
        ],
        resources: Resources {
            cpu_weight: 100,
            cpu_quota_us: 200_000,
            cpu_period_us: 100_000,
            memory_max: 512 << 20,
            io_weight: 100,
            pids_max: 256,
        },
        ports: vec![(Protocol::Tcp, 7400), (Protocol::Udp, 7400)],
        identity: "crossdb-server.crossdock".into(),
        extra_syscalls: vec![ExtraSyscall {
            name: "io_uring_setup".into(),
            reason: "DB 3 runtime".into(),
        }],
        files: vec![
            file("bin/crossdb-server", true, 1),
            file("etc/crossdb.conf", false, 2),
        ],
    }
}

#[test]
fn round_trips() {
    let m = sample();
    let bytes = m.encode().unwrap();
    assert_eq!(Manifest::decode(&bytes).unwrap(), m);
}

#[test]
fn every_truncation_is_refused() {
    let bytes = sample().encode().unwrap();
    for n in 0..bytes.len() {
        let e = Manifest::decode(&bytes[..n]).unwrap_err();
        assert!(
            matches!(e, Error::Truncated { .. }),
            "prefix of {n} bytes: {e}"
        );
    }
}

#[test]
fn trailing_bytes_are_refused() {
    let mut bytes = sample().encode().unwrap();
    bytes.push(0);
    assert_eq!(Manifest::decode(&bytes).unwrap_err(), Error::TrailingBytes);
}

#[test]
fn header_errors() {
    let good = sample().encode().unwrap();
    let mut b = good.clone();
    b[0] = b'X';
    assert_eq!(Manifest::decode(&b).unwrap_err(), Error::BadMagic);
    let mut b = good.clone();
    b[4] = 2;
    assert_eq!(
        Manifest::decode(&b).unwrap_err(),
        Error::UnsupportedFormat(2)
    );
    let mut b = good;
    b[6] = 1;
    assert_eq!(Manifest::decode(&b).unwrap_err(), Error::ReservedNotZero);
}

fn refused(change: impl FnOnce(&mut Manifest)) -> Error {
    let mut m = sample();
    change(&mut m);
    m.validate().unwrap_err()
}

#[test]
fn rule_violations_are_refused() {
    assert_eq!(refused(|m| m.unit = "Crossdb".into()).code(), "bad-text");
    assert_eq!(refused(|m| m.unit = "9db".into()).code(), "bad-text");
    assert_eq!(refused(|m| m.release = "1 0".into()).code(), "bad-text");
    assert_eq!(refused(|m| m.env.reverse()).code(), "not-sorted");
    assert_eq!(refused(|m| m.env[0].0 = "1X".into()).code(), "bad-text");
    assert_eq!(
        refused(|m| m.resources.cpu_weight = 0).code(),
        "out-of-range"
    );
    assert_eq!(
        refused(|m| m.resources.cpu_period_us = 999).code(),
        "out-of-range"
    );
    assert_eq!(
        refused(|m| m.resources.memory_max = 4097).code(),
        "out-of-range"
    );
    assert_eq!(refused(|m| m.resources.pids_max = 0).code(), "out-of-range");
    assert_eq!(refused(|m| m.ports.reverse()).code(), "not-sorted");
    assert_eq!(refused(|m| m.ports[0].1 = 0).code(), "out-of-range");
    assert_eq!(refused(|m| m.identity = String::new()).code(), "bad-text");
    assert_eq!(
        refused(|m| m.args = vec![String::new(); 257]).code(),
        "too-many"
    );
    assert_eq!(refused(|m| m.files.clear()).code(), "too-many");
    assert_eq!(refused(|m| m.files.reverse()).code(), "not-sorted");
    assert_eq!(
        refused(|m| m.entry = "etc/crossdb.conf".into()).code(),
        "bad-entry"
    );
    assert_eq!(
        refused(|m| m.entry = "bin/missing".into()).code(),
        "bad-entry"
    );
}

#[test]
fn bad_paths_are_refused() {
    for p in [
        "", "/abs", "a/", "a//b", "./a", "a/../b", "..", "a b", "a\\b", "a:b",
    ] {
        let e = refused(|m| m.files[1].path = p.into());
        assert!(
            matches!(e, Error::BadPath { .. } | Error::NotSorted { .. }),
            "{p:?}: {e}"
        );
    }
}

#[test]
fn a_file_cannot_also_be_a_directory_even_with_paths_between() {
    // "a" < "a-x" < "a/b": '-' sorts before '/', so the clash is not between neighbours.
    let e = refused(|m| {
        m.files = vec![
            file("a", true, 1),
            file("a-x", false, 2),
            file("a/b", false, 3),
        ];
        m.entry = "a".into();
    });
    assert_eq!(e, Error::PathPrefix { index: 2 });
}

#[test]
fn bad_mode_and_runtime_bytes_are_refused() {
    let m = sample();
    let mut b = m.encode().unwrap();
    // The runtime byte follows magic (4), format (2), reserved (2), unit and release texts.
    let at = 8 + 2 + m.unit.len() + 2 + m.release.len();
    b[at] = 3;
    assert_eq!(
        Manifest::decode(&b).unwrap_err(),
        Error::OutOfRange {
            field: "runtime",
            value: 3
        }
    );
}

#[test]
fn a_huge_file_count_is_refused_before_allocating() {
    let m = sample();
    let mut b = m.encode().unwrap();
    // The file count is the four bytes before the first file entry.
    let files_len: usize = m.files.iter().map(|f| 2 + f.path.len() + 2 + 8 + 64).sum();
    let at = b.len() - files_len - 4;
    b[at..at + 4].copy_from_slice(&1_000_000u32.to_le_bytes());
    assert_eq!(
        Manifest::decode(&b).unwrap_err(),
        Error::Truncated { field: "files" }
    );
}

#[test]
fn sealed_artifacts_open_only_for_trusted_keys_and_intact_bytes() {
    let key = SigningKey::from_seed(&[9; 32]);
    let other = SigningKey::from_seed(&[8; 32]);
    let sealed = seal(&sample(), &key).unwrap();
    let opened = open(&sealed, &[key.public_key()]).unwrap();
    assert_eq!(opened.manifest, sample());
    assert_eq!(opened.signer, key.public_key());

    assert_eq!(
        open(&sealed, &[other.public_key()]).unwrap_err(),
        OpenError::UntrustedKey(key.public_key())
    );

    // Flip one byte of the manifest: the signature no longer matches, so nothing is parsed.
    let mut tampered = sealed.clone();
    tampered[20] ^= 1;
    assert_eq!(
        open(&tampered, &[key.public_key()]).unwrap_err(),
        OpenError::BadSignature(VerifyError::Mismatch)
    );

    // A manifest that breaks a rule but carries a valid signature is still refused, after the signature.
    // Build the bytes by hand, since encode refuses invalid manifests: swap the two encoded files.
    let mut body = Vec::new();
    let good = sample().encode().unwrap();
    let entry = |f: &FileEntry| 2 + f.path.len() + 2 + 8 + 64;
    let (e0, e1) = (entry(&sample().files[0]), entry(&sample().files[1]));
    let split = good.len() - e0 - e1;
    body.extend_from_slice(&good[..split]);
    body.extend_from_slice(&good[split + e0..]);
    body.extend_from_slice(&good[split..split + e0]);
    let sig = key.sign(&crossdb_crypto::sha512::Sha512::digest(&body));
    body.extend_from_slice(b"CXAS");
    body.extend_from_slice(&[1, 0, 0, 0]);
    body.extend_from_slice(&key.public_key());
    body.extend_from_slice(&sig);
    let e = open(&body, &[key.public_key()]).unwrap_err();
    assert_eq!(e.code(), "not-sorted", "{e}");

    let mut block = sealed.clone();
    let n = block.len();
    block[n - 104] = b'X';
    assert_eq!(
        open(&block, &[key.public_key()]).unwrap_err(),
        OpenError::BadSignatureBlock
    );
    assert_eq!(
        open(&sealed[..50], &[key.public_key()]).unwrap_err(),
        OpenError::BadSize(50)
    );
}
