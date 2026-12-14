//! Rule 14: the metadata golden cases of revision 1.1 (ARCH 8) in `golden/rpc/v1/` (wiki ARCH-RPC-Format, "Golden
//! files"): `meta-<name>.headers`, a request's metadata header fields, and `meta-<name>.context`, what a reader must
//! build from them. A writer given that context must write the `.headers` file byte for byte, except for the cases
//! named `meta-drop-*`, whose malformed or oversized fields are dropped.
//!
//! `ARCH_GOLDEN_WRITE=1 cargo test -p arch-wire --test meta_golden` writes the cases listed here that are missing (never
//! changes a file); rule 14's DIGESTS gate refuses any change to a committed golden file.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use arch_wire::meta::{MAX_BAGGAGE_BYTES, MAX_BAGGAGE_MEMBERS, MAX_CONTEXT_STRING_BYTES, Metadata};
use arch_wire::text::{hex, uuid_text};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/rpc/v1")
}

/// `n` list-members of `k<i>=v`.
fn members(n: usize) -> String {
    (0..n)
        .map(|i| format!("k{i}=v"))
        .collect::<Vec<_>>()
        .join(",")
}

/// A baggage value of exactly `n` bytes.
fn baggage_bytes(n: usize) -> String {
    format!("k={}", "v".repeat(n - 2))
}

/// An RFC 9651 String whose value is `n` bytes.
fn string_of(n: usize) -> String {
    format!("\"{}\"", "a".repeat(n))
}

/// The cases: each a name and its header fields, in the order a client writes them.
fn cases() -> Vec<(String, Vec<(&'static str, String)>)> {
    let mut out: Vec<(String, Vec<(&'static str, String)>)> = vec![
        (
            "meta-all".into(),
            vec![
                (
                    "traceparent",
                    "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".into(),
                ),
                ("crossdock-identity", "svc:orders".into()),
                ("baggage", "userId=alice,serverNode=DF%2028;p1;p2=x".into()),
                ("crossdock-actor", "\"ops@example\"".into()),
                (
                    "crossdock-correlation-id",
                    "\"0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a70\"".into(),
                ),
                ("crossdock-tenant", "\"tenant-1\"".into()),
                ("crossdock-cell", "\"cell-eu-1\"".into()),
                (
                    "idempotency-key",
                    "\"0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a71\"".into(),
                ),
                ("priority", "u=1, i".into()),
            ],
        ),
        (
            "meta-actor-escapes".into(),
            vec![("crossdock-actor", "\"night \\\"ops\\\" \\\\ team\"".into())],
        ),
        (
            "meta-baggage-members-64".into(),
            vec![("baggage", members(MAX_BAGGAGE_MEMBERS))],
        ),
        (
            "meta-baggage-bytes-8192".into(),
            vec![("baggage", baggage_bytes(MAX_BAGGAGE_BYTES))],
        ),
        (
            "meta-drop-baggage-syntax".into(),
            vec![("baggage", "k=v,".into())],
        ),
        (
            "meta-drop-baggage-members-65".into(),
            vec![("baggage", members(MAX_BAGGAGE_MEMBERS + 1))],
        ),
        (
            "meta-drop-baggage-bytes-8193".into(),
            vec![("baggage", baggage_bytes(MAX_BAGGAGE_BYTES + 1))],
        ),
    ];
    for (short, field) in [
        ("actor", "crossdock-actor"),
        ("correlation-id", "crossdock-correlation-id"),
        ("tenant", "crossdock-tenant"),
        ("cell", "crossdock-cell"),
    ] {
        out.push((
            format!("meta-{short}-1024"),
            vec![(field, string_of(MAX_CONTEXT_STRING_BYTES))],
        ));
        out.push((
            format!("meta-drop-{short}-1025"),
            vec![(field, string_of(MAX_CONTEXT_STRING_BYTES + 1))],
        ));
        out.push((
            format!("meta-drop-{short}-token"),
            vec![(field, "ops".into())],
        ));
        out.push((
            format!("meta-drop-{short}-empty"),
            vec![(field, "\"\"".into())],
        ));
        out.push((
            format!("meta-drop-{short}-spaces"),
            vec![(field, "\"   \"".into())],
        ));
        out.push((
            format!("meta-drop-{short}-params"),
            vec![(field, "\"ops\";a=1".into())],
        ));
    }
    out
}

fn headers_text(fields: &[(&str, String)]) -> String {
    fields.iter().map(|(n, v)| format!("{n}: {v}\n")).collect()
}

/// The `.context` notation: one `field: value` line per present field, in the order of the Request table.
fn context_text(m: &Metadata) -> String {
    let mut o = String::new();
    let mut line = |n: &str, v: String| o.push_str(&format!("{n}: {v}\n"));
    if let Some(t) = &m.traceparent {
        line("traceparent", t.text());
    }
    if let Some(id) = &m.identity {
        line("crossdock-identity", hex(id));
    }
    if let Some(b) = &m.baggage {
        line("baggage", b.clone());
    }
    for (n, v) in [
        ("crossdock-actor", &m.actor),
        ("crossdock-correlation-id", &m.correlation_id),
        ("crossdock-tenant", &m.tenant),
        ("crossdock-cell", &m.cell),
    ] {
        if let Some(v) = v {
            line(n, v.clone());
        }
    }
    if let Some(k) = &m.idempotency_key {
        line("idempotency-key", uuid_text(&k.0));
    }
    if let Some(p) = m.priority.text() {
        line("priority", p);
    }
    o
}

fn read_headers(text: &str) -> Vec<(String, Vec<u8>)> {
    text.lines()
        .map(|l| {
            let (n, v) = l.split_once(": ").expect("a `name: value` line");
            (n.to_owned(), v.as_bytes().to_vec())
        })
        .collect()
}

fn read(fields: &[(String, Vec<u8>)]) -> Metadata {
    Metadata::read(|name| {
        fields
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_slice())
    })
}

fn file(path: &Path, make: &str) -> String {
    if !path.exists() && std::env::var_os("ARCH_GOLDEN_WRITE").is_some() {
        fs::write(path, make).unwrap();
    }
    fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        .replace("\r\n", "\n")
}

#[test]
fn every_metadata_case_reads_to_its_context_and_writes_back() {
    let cases = cases();
    assert!(cases.len() >= 30);
    for (name, fields) in &cases {
        let headers = file(
            &dir().join(format!("{name}.headers")),
            &headers_text(fields),
        );
        assert_eq!(
            headers,
            headers_text(fields),
            "{name}.headers differs from its source"
        );
        let parsed = read(&read_headers(&headers));
        let context = file(
            &dir().join(format!("{name}.context")),
            &context_text(&parsed),
        );
        assert_eq!(context_text(&parsed), context, "{name}");
        let written = headers_text(
            &parsed
                .header_fields(parsed.idempotency_key.as_ref())
                .into_iter()
                .map(|(n, v)| (n, String::from_utf8(v).unwrap()))
                .collect::<Vec<_>>(),
        );
        if name.starts_with("meta-drop-") {
            assert_eq!(context, "", "{name}: a dropped case keeps nothing");
            assert_eq!(written, "", "{name}");
        } else {
            assert_eq!(
                written, headers,
                "{name}: the writer must give the .headers file"
            );
        }
    }
    // Every committed meta case is listed here.
    let listed: Vec<&str> = cases.iter().map(|(n, _)| n.as_str()).collect();
    for e in fs::read_dir(dir()).unwrap() {
        let n = e.unwrap().file_name().into_string().unwrap();
        if let Some(stem) = n.strip_suffix(".headers") {
            assert!(listed.contains(&stem), "{stem} is not listed in this test");
        }
    }
}
