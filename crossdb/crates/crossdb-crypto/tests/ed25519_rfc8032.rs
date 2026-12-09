//! Ed25519 against RFC 8032 section 7.1, "Test Vectors for Ed25519", read from the RFC's own text pinned in
//! `crossdb/data/rfc/rfc8032.txt` (see `crossdb/data/README.md`). CLAUDE.md rule 19: the standard's official vectors.
#![forbid(unsafe_code)]

use crossdb_crypto::ed25519::{SigningKey, verify};
use std::path::PathBuf;

struct Vector {
    name: String,
    secret: Vec<u8>,
    public: Vec<u8>,
    message: Vec<u8>,
    signature: Vec<u8>,
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex digit"))
        .collect()
}

/// The vectors of section 7.1: everything between its heading and section 7.2's, with page headers and footers
/// dropped. Each field is a label line ("SECRET KEY:", "MESSAGE (length N bytes):", ...) followed by hex lines.
fn vectors() -> Vec<Vector> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/rfc/rfc8032.txt");
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
    let start = text
        .find("\n7.1.  Test Vectors for Ed25519")
        .expect("section 7.1");
    let end = start + text[start..].find("\n7.2.  ").expect("section 7.2");
    let mut out = Vec::new();
    let mut field = String::new();
    let mut current: Option<(String, [String; 4], usize)> = None;
    for line in text[start..end]
        .lines()
        .map(|l| l.trim_matches(|c: char| c.is_whitespace() || c == '\x0c'))
    {
        if line.contains("[Page ") || line.starts_with("RFC 8032") {
            continue;
        }
        if let Some(name) = line.strip_prefix("-----TEST ") {
            if let Some(v) = current.take() {
                out.push(finish(v));
            }
            current = Some((name.to_string(), Default::default(), 0));
            continue;
        }
        let Some(cur) = current.as_mut() else {
            continue;
        };
        if line.ends_with(':') {
            field = line.to_string();
            if let Some(n) = line
                .strip_prefix("MESSAGE (length ")
                .and_then(|r| r.split(' ').next())
            {
                cur.2 = n.parse().expect("message length");
            }
            continue;
        }
        let slot = match field.as_str() {
            "SECRET KEY:" => 0,
            "PUBLIC KEY:" => 1,
            "SIGNATURE:" => 3,
            f if f.starts_with("MESSAGE") => 2,
            _ => continue,
        };
        if !line.is_empty() && line.chars().all(|c| c.is_ascii_hexdigit()) {
            cur.1[slot].push_str(line);
        }
    }
    if let Some(v) = current.take() {
        out.push(finish(v));
    }
    out
}

fn finish((name, f, msg_len): (String, [String; 4], usize)) -> Vector {
    let v = Vector {
        name,
        secret: unhex(&f[0]),
        public: unhex(&f[1]),
        message: unhex(&f[2]),
        signature: unhex(&f[3]),
    };
    assert_eq!(v.message.len(), msg_len, "TEST {}: message length", v.name);
    v
}

#[test]
fn section_7_1() {
    let vs = vectors();
    let names: Vec<&str> = vs.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(
        names,
        ["1", "2", "3", "1024", "SHA(abc)"],
        "the five vectors of section 7.1"
    );
    for v in &vs {
        let key = SigningKey::from_seed(v.secret.as_slice().try_into().expect("32-byte secret"));
        assert_eq!(
            key.public_key().as_slice(),
            v.public.as_slice(),
            "TEST {}: public key",
            v.name
        );
        let sig = key.sign(&v.message);
        assert_eq!(
            sig.as_slice(),
            v.signature.as_slice(),
            "TEST {}: signature",
            v.name
        );
        let public: [u8; 32] = v.public.as_slice().try_into().expect("32 bytes");
        assert_eq!(
            verify(&public, &v.message, &sig),
            Ok(()),
            "TEST {}: verify",
            v.name
        );
    }
}
