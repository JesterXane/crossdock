//! The rpc/v1 golden files (wiki ARCH-RPC-Format, "Golden files"), read by the reference codec (decision 25).
//!
//! `ARCH_GOLDEN_WRITE=1 cargo test -p arch-wire-ref` writes the files that are missing: the `.cxw` and `.json` of
//! each `.value`, and the binary inputs listed in this file (skip, bad and frames cases). It never changes a file
//! that exists; rule 14's DIGESTS gate refuses any change to a committed golden file.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use arch_idl::Model;
use arch_wire::Code;
use arch_wire::frame::{self, DEFAULT_MAX_MESSAGE_BYTES};
use arch_wire_ref::codec;
use arch_wire_ref::value::{self, Head, Top};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/arch-wire/golden/rpc/v1")
}

fn writing() -> bool {
    std::env::var_os("ARCH_GOLDEN_WRITE").is_some()
}

fn model(name: &str) -> Model {
    arch_idl::read_case(&dir(), name).unwrap_or_else(|e| panic!("{name}.cxi: {e:?}"))
}

/// The file's bytes; in write mode, `make()` writes it first when it is missing.
fn golden(path: &Path, make: impl FnOnce() -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    if !path.exists()
        && writing()
        && let Some(b) = make()
    {
        fs::write(path, b).unwrap();
    }
    fs::read(path).ok()
}

fn text(path: &Path) -> String {
    let s = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert!(
        s.ends_with('\n') && !s.ends_with("\n\n"),
        "{}: must end with one LF",
        path.display()
    );
    assert!(
        !s.contains('\r'),
        "{}: LF line endings only",
        path.display()
    );
    s.trim_end_matches('\n').to_owned()
}

fn hex(s: &str) -> Vec<u8> {
    let s: String = s.split_whitespace().collect();
    arch_wire::text::parse_hex(&s, true).unwrap_or_else(|| panic!("bad hex in the table: {s}"))
}

fn varint(mut v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
    out
}

/// A `Tree` with `levels` nested children below the top one, as cxw.
fn deep_tree_cxw(levels: u32) -> Vec<u8> {
    let mut body = vec![0x0a, 0x00]; // name: ""
    for _ in 0..levels {
        let mut outer = vec![0x0a, 0x00];
        outer.push(0x12);
        outer.extend(varint(body.len() as u64));
        outer.extend(&body);
        body = outer;
    }
    body
}

/// The same tree in the value notation.
fn deep_tree_value(levels: u32) -> String {
    let mut s = String::from("Tree { name: \"\", children: [] }");
    for _ in 1..levels {
        s = format!("Tree {{ name: \"\", children: [{s}] }}");
    }
    if levels == 0 {
        return "sample.Tree { name: \"\", children: [] }".to_owned();
    }
    format!("sample.Tree {{ name: \"\", children: [{s}] }}")
}

/// The same tree in JSON.
fn deep_tree_json(levels: u32) -> String {
    let mut s = String::from(r#"{"name":"","children":[]}"#);
    for _ in 0..levels {
        s = format!(r#"{{"name":"","children":[{s}]}}"#);
    }
    s
}

/// Skip cases: each `.cxw` is this value written by `sample-next.cxi`.
const SKIP_SOURCES: &[(&str, &str)] = &[
    (
        "skip-new-field",
        r#"sample.Optionals { name: "a", note: "new" }"#,
    ),
    (
        "skip-unknown-enum-optional",
        "sample.Optionals { kind: rented }",
    ),
    (
        "skip-unknown-enum-item",
        "sample.Collections { numbers: [], names: [], maybe: [], grid: [], by_name: {}, by_id: {}, by_day: {}, \
         flags: {}, tables: [], notes: {}, kinds: [], doubles: [], singles: [], wides: [], blobs: [], \
         maybe_kinds: [stock, rented, absent] }",
    ),
    (
        "skip-new-param",
        r#"sample.Catalog.find(name: "a", exact: true)"#,
    ),
];

/// Bad cxw inputs, as hex.
const BAD_CXW: &[(&str, &str)] = &[
    ("bad-truncated-varint", "08"),
    ("bad-truncated-len", "1a 05 61"),
    ("bad-truncated-fixed", "55 00 00"),
    ("bad-truncated-packed", "62 03 00 00 00"),
    ("bad-varint-not-shortest", "10 80 00"),
    ("bad-varint-wide", "10 ff ff ff ff ff ff ff ff ff 02"),
    ("bad-wire-type-group", "0b"),
    ("bad-wire-type-7", "0f"),
    ("bad-tag-zero", "00 00"),
    ("bad-tag-high", "80 80 80 80 10 00"),
    ("bad-wrong-wire-type", "12 00"),
    ("bad-missing-field", ""),
    ("bad-repeated-field", "10 01 10 02"),
    ("bad-out-of-range-boolean", "08 02"),
    ("bad-out-of-range-int8", "10 80 02"),
    ("bad-out-of-range-enum-zero", "20 00"),
    ("bad-out-of-range-date", "88 01 db f3 de 01"),
    ("bad-out-of-range-decimal", "40 80 a8 d6 b9 07"),
    ("bad-unknown-enum", "a8 01 03"),
    ("bad-utf8", "1a 01 ff"),
    (
        "bad-uuid",
        "82 01 0f 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00",
    ),
    ("bad-decimal-not-minimal", "6a 02 00 01"),
    ("bad-decimal-empty", "6a 00"),
    (
        "bad-repeated-key",
        "2a 05 0a 01 61 10 02 2a 05 0a 01 61 10 04",
    ),
    ("bad-reply-both", "0a 04 08 00 12 00 12 02 0a 00"),
    ("bad-reply-neither", ""),
];

/// Frames cases, as hex.
const FRAMES: &[(&str, &str)] = &[
    (
        "frames-two",
        "00 00 00 00 04 08 00 12 00 00 00 00 00 07 08 96 01 12 02 45 55",
    ),
    ("frames-empty", ""),
    ("frames-cut-prefix", "00 00 00"),
    ("frames-cut-message", "00 00 00 00 05 01 02"),
    ("frames-compressed", "01 00 00 00 00"),
    ("frames-flag-2", "02 00 00 00 00"),
    ("frames-oversize", "00 00 40 00 01"),
];

/// The bytes of a binary input listed in this file.
fn binary_input(name: &str) -> Option<Vec<u8>> {
    if let Some((_, h)) = BAD_CXW.iter().chain(FRAMES).find(|(n, _)| *n == name) {
        return Some(hex(h));
    }
    match name {
        "bad-too-deep" => Some(deep_tree_cxw(64)),
        "bad-too-many-items" => {
            let n = arch_wire::cxw::MAX_ITEMS as u64 + 1;
            let mut b = vec![0x0a];
            b.extend(varint(n));
            b.extend(std::iter::repeat_n(0u8, n as usize));
            Some(b)
        }
        _ => None,
    }
}

/// Every case name, from the files in the directory.
fn stems() -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for e in fs::read_dir(dir()).unwrap() {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap().to_str().unwrap().to_owned();
        if let Some((stem, ext)) = name.rsplit_once('.') {
            out.entry(stem.to_owned())
                .or_default()
                .insert(ext.to_owned());
        }
    }
    out
}

fn head_of(top: &Top) -> Head {
    match top {
        Top::Record(r, _) => Head::Record(r.clone()),
        Top::Request(m, _) => Head::Request(m.clone()),
        Top::Reply(m, _) => Head::Reply(m.clone()),
    }
}

#[test]
fn every_value_case_round_trips_in_cxw_and_json() {
    let m = model("sample");
    let ctx = m.package("sample").unwrap();
    let mut n = 0;
    for (stem, exts) in stems() {
        if !exts.contains("value") {
            continue;
        }
        n += 1;
        let base = dir().join(&stem);
        let src = text(&base.with_extension("value"));
        let top = value::parse(&m, ctx, &src).unwrap_or_else(|e| panic!("{stem}.value: {e}"));
        assert_eq!(
            value::print(&m, &top),
            src,
            "{stem}.value is not in canonical form"
        );
        let bytes = codec::encode(&m, &top).unwrap_or_else(|e| panic!("{stem}: {e}"));
        let cxw = golden(&base.with_extension("cxw"), || Some(bytes.clone())).expect("a .cxw");
        assert_eq!(bytes, cxw, "{stem}.cxw");
        let back =
            codec::decode(&m, &head_of(&top), &cxw).unwrap_or_else(|e| panic!("{stem}.cxw: {e}"));
        assert_eq!(value::print(&m, &back), src, "{stem}.cxw reads back");

        let json = codec::to_json(&m, &top).map(|j| j.to_text());
        // A value JSON can't hold (a NaN payload) has no .json: its JSON reads back to another value.
        let holds = json.as_ref().is_some_and(|j| {
            codec::from_json(&m, &head_of(&top), j.as_bytes())
                .is_ok_and(|t| value::print(&m, &t) == src)
        });
        let file = golden(&base.with_extension("json"), || {
            holds.then(|| format!("{}\n", json.clone().unwrap()).into_bytes())
        });
        match file {
            Some(_) => {
                let j = text(&base.with_extension("json"));
                assert!(holds, "{stem}.json exists, but JSON can't hold this value");
                assert_eq!(Some(&j), json.as_ref(), "{stem}.json");
                let t = codec::from_json(&m, &head_of(&top), j.as_bytes()).unwrap();
                assert_eq!(value::print(&m, &t), src, "{stem}.json reads back");
            }
            None => assert!(
                !holds,
                "{stem}: JSON holds the value, so {stem}.json is missing"
            ),
        }
    }
    assert!(n >= 20, "only {n} value cases");
}

#[test]
fn an_older_reader_skips_what_a_newer_writer_added() {
    let old = model("sample");
    let new = model("sample-next");
    let (old_ctx, new_ctx) = (
        old.package("sample").unwrap(),
        new.package("sample").unwrap(),
    );
    for (stem, src) in SKIP_SOURCES {
        let base = dir().join(stem);
        let written =
            value::parse(&new, new_ctx, src).unwrap_or_else(|e| panic!("{stem} source: {e}"));
        let bytes = codec::encode(&new, &written).unwrap();
        let cxw = golden(&base.with_extension("cxw"), || Some(bytes.clone())).expect("a .cxw");
        assert_eq!(cxw, bytes, "{stem}.cxw is the newer writer's record");
        let skip = text(&base.with_extension("skip"));
        let expected =
            value::parse(&old, old_ctx, &skip).unwrap_or_else(|e| panic!("{stem}.skip: {e}"));
        assert_eq!(
            value::print(&old, &expected),
            skip,
            "{stem}.skip is not in canonical form"
        );
        let seen = codec::decode(&old, &head_of(&expected), &cxw)
            .unwrap_or_else(|e| panic!("{stem}: {e}"));
        assert_eq!(
            value::print(&old, &seen),
            skip,
            "{stem}: what the older reader sees"
        );
    }
    let listed: BTreeSet<&str> = SKIP_SOURCES.iter().map(|(n, _)| *n).collect();
    let files: BTreeSet<String> = stems()
        .into_iter()
        .filter(|(_, e)| e.contains("skip"))
        .map(|(s, _)| s)
        .collect();
    assert_eq!(
        files.iter().map(String::as_str).collect::<BTreeSet<_>>(),
        listed
    );
}

#[test]
fn every_bad_case_is_refused_with_its_code() {
    let m = model("sample");
    let ctx = m.package("sample").unwrap();
    let mut seen: BTreeSet<Code> = BTreeSet::new();
    for (stem, exts) in stems() {
        if !stem.starts_with("bad-") {
            continue;
        }
        let base = dir().join(&stem);
        let head = value::parse_head(&m, ctx, &text(&base.with_extension("type")))
            .unwrap_or_else(|e| panic!("{stem}.type: {e}"));
        let want = Code::parse(&text(&base.with_extension("error")))
            .unwrap_or_else(|| panic!("{stem}.error is not a code"));
        let got = if exts.contains("cxw") {
            let b = fs::read(base.with_extension("cxw")).unwrap();
            if let Some(src) = binary_input(&stem) {
                assert_eq!(b, src, "{stem}.cxw differs from its source in this test");
            }
            codec::decode(&m, &head, &b)
        } else {
            codec::from_json(&m, &head, text(&base.with_extension("json")).as_bytes())
        };
        let e = got.expect_err(&format!("{stem} must be refused"));
        assert_eq!(e.code, want, "{stem}: {e}");
        seen.insert(want);
    }
    for c in Code::ALL {
        assert!(seen.contains(&c), "no bad case has code `{c}`");
    }
}

#[test]
fn bad_cxw_inputs_are_written_from_this_file() {
    // Write mode: the binary inputs, with the .type and .error files written by hand beside them.
    for (name, _) in BAD_CXW {
        golden(&dir().join(format!("{name}.cxw")), || binary_input(name));
    }
    for name in ["bad-too-deep", "bad-too-many-items"] {
        golden(&dir().join(format!("{name}.cxw")), || binary_input(name));
    }
    golden(&dir().join("bad-json-too-deep.json"), || {
        Some(format!("{}\n", deep_tree_json(64)).into_bytes())
    });
    let n = arch_wire::codec::JSON_MAX_NESTING + 1;
    golden(&dir().join("bad-json-nesting.json"), || {
        Some(format!("{}{}\n", "[".repeat(n), "]".repeat(n)).into_bytes())
    });
    golden(&dir().join("tree-depth-64.value"), || {
        Some(format!("{}\n", deep_tree_value(63)).into_bytes())
    });
    for (name, _) in BAD_CXW {
        assert!(
            dir().join(format!("{name}.cxw")).exists(),
            "{name}.cxw is missing"
        );
    }
}

#[test]
fn every_frames_case_has_its_status() {
    for (name, _) in FRAMES {
        let base = dir().join(name);
        let body =
            golden(&base.with_extension("frames"), || binary_input(name)).expect("a .frames");
        assert_eq!(
            Some(body.clone()),
            binary_input(name),
            "{name}.frames differs from its source"
        );
        let got = match frame::read_messages(&body, DEFAULT_MAX_MESSAGE_BYTES) {
            Ok(msgs) => format!("0 OK {}", msgs.len()),
            Err(f) => f.status.to_string(),
        };
        assert_eq!(text(&base.with_extension("status")), got, "{name}");
    }
}

#[test]
fn the_two_contracts_are_one_minor_version_apart() {
    let old = model("sample");
    let new = model("sample-next");
    let grade = arch_idl::api::grade(
        old.package("sample").unwrap(),
        new.package("sample").unwrap(),
    );
    assert_eq!(grade.bump, arch_idl::api::Bump::Minor, "{}", grade.reason);
}
