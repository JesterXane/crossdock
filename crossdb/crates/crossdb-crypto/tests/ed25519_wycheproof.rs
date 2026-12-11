//! Ed25519 verification against Project Wycheproof's `ed25519_test.json`, pinned in `crossdb/data/wycheproof/` (see
//! `crossdb/data/README.md`). CLAUDE.md rule 19: edge cases that broke real libraries (non-canonical encodings,
//! small-order points, malleable and truncated signatures).
//!
//! Wycheproof marks each case valid, invalid or acceptable. Valid cases must verify and invalid ones must not.
//! "Acceptable" cases may go either way; our strict, cofactorless rule (ARCH 59 decision 5) decides them, and the
//! outcome for each is fixed in `ACCEPTABLE_OUTCOMES` so any change in behaviour fails this test.
#![forbid(unsafe_code)]

use crossdb_crypto::ed25519::verify;
use std::path::PathBuf;

struct Case {
    tc_id: u32,
    pk: String,
    msg: String,
    sig: String,
    result: String,
    comment: String,
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex digit"))
        .collect()
}

/// The string value after `"key": "` at `from`, and where it ends.
fn string_after(text: &str, key: &str, from: usize) -> Option<(String, usize)> {
    let pat = format!("\"{key}\": \"");
    let at = text[from..].find(&pat)? + from + pat.len();
    let end = at + text[at..].find('"')?;
    Some((text[at..end].to_string(), end))
}

/// Walks the file in order: each test group's `"pk"` comes before its tests, and each test lists `tcId`, `comment`,
/// `flags`, `msg`, `sig` and `result` (the order of the published file; the counts are checked below).
fn cases() -> Vec<Case> {
    let p =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/wycheproof/ed25519_test.json");
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
    let mut out = Vec::new();
    let mut pos = 0;
    let mut pk = String::new();
    loop {
        let next_pk = text[pos..].find("\"pk\": \"").map(|i| i + pos);
        let next_tc = text[pos..].find("\"tcId\": ").map(|i| i + pos);
        match (next_pk, next_tc) {
            (Some(a), Some(b)) if a < b => {
                let (v, end) = string_after(&text, "pk", a).expect("pk value");
                pk = v;
                pos = end;
            }
            (_, Some(b)) => {
                let num_start = b + "\"tcId\": ".len();
                let num_end = num_start
                    + text[num_start..]
                        .find(|c: char| !c.is_ascii_digit())
                        .expect("tcId end");
                let tc_id = text[num_start..num_end].parse().expect("tcId");
                let (comment, _) = string_after(&text, "comment", num_end).expect("comment");
                let (msg, e1) = string_after(&text, "msg", num_end).expect("msg");
                let (sig, e2) = string_after(&text, "sig", e1).expect("sig");
                let (result, e3) = string_after(&text, "result", e2).expect("result");
                out.push(Case {
                    tc_id,
                    pk: pk.clone(),
                    msg,
                    sig,
                    result,
                    comment,
                });
                pos = e3;
            }
            _ => break,
        }
    }
    out
}

/// Our verdict on each "acceptable" case, as tcId and whether it verifies.
const ACCEPTABLE_OUTCOMES: &[(u32, bool)] = &[
    // 152: the identity public key (universal forgery); 153-159: the seven other torsion points. Refused: small-order
    // public keys are rejected (user-approved 2026-12-09).
    (152, false),
    (153, false),
    (154, false),
    (155, false),
    (156, false),
    (157, false),
    (158, false),
    (159, false),
    // 160-180: a prime-order point plus a nonidentity torsion point (mixed order). The cofactorless equation decides
    // them; these signatures satisfy it.
    (160, true),
    (161, true),
    (162, true),
    (163, true),
    (164, true),
    (165, true),
    (166, true),
    (167, true),
    (168, true),
    (169, true),
    (170, true),
    (171, true),
    (172, true),
    (173, true),
    (174, true),
    (175, true),
    (176, true),
    (177, true),
    (178, true),
    (179, true),
    (180, true),
];

fn verifies(c: &Case) -> bool {
    let (pk, msg, sig) = (unhex(&c.pk), unhex(&c.msg), unhex(&c.sig));
    let (Ok(pk), Ok(sig)) = (
        <[u8; 32]>::try_from(pk.as_slice()),
        <[u8; 64]>::try_from(sig.as_slice()),
    ) else {
        return false;
    };
    verify(&pk, &msg, &sig).is_ok()
}

#[test]
fn ed25519_test_json() {
    let cases = cases();
    assert_eq!(cases.len(), 210, "numberOfTests");
    let mut acceptable = Vec::new();
    for c in &cases {
        let ok = verifies(c);
        match c.result.as_str() {
            "valid" => assert!(ok, "tcId {} ({}) must verify", c.tc_id, c.comment),
            "invalid" => assert!(!ok, "tcId {} ({}) must not verify", c.tc_id, c.comment),
            "acceptable" => acceptable.push((c.tc_id, ok, c.comment.clone())),
            other => panic!("tcId {}: unknown result {other}", c.tc_id),
        }
    }
    let got: Vec<(u32, bool)> = acceptable.iter().map(|(id, ok, _)| (*id, *ok)).collect();
    if got != ACCEPTABLE_OUTCOMES {
        for (id, ok, comment) in &acceptable {
            eprintln!("    ({id}, {ok}), // {comment}");
        }
        panic!("acceptable outcomes changed; see the list above");
    }
}
