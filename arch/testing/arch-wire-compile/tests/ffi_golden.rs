//! `rpc-ffi/1`'s golden files (ARCH 8, JAM-675; wiki ARCH-RPC-FFI-Format, "Golden files"): the current declaration
//! file, `abi/archrpc.abi`, keeps every declaration of every released snapshot in `golden/rpc-ffi/v1/` unchanged, as
//! DB 27's `c-abi/1` snapshots require of `crossdb.abi`. `crossdb-policy formats` checks the snapshots' DIGESTS.
#![forbid(unsafe_code)]

use std::path::Path;

use crossdb_abigen::{ARCHRPC, compatible, parse_as};

#[test]
fn every_snapshot_is_kept_by_the_current_declarations() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/arch-rpc-ffi");
    let current_text = std::fs::read_to_string(crate_dir.join("abi/archrpc.abi")).unwrap();
    let current = parse_as(&current_text, &ARCHRPC).unwrap();
    let dir = crate_dir.join("golden/rpc-ffi/v1");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".abi"))
        .collect();
    names.sort();
    assert_eq!(names, ["archrpc-1.0.abi"]);
    for name in &names {
        let old = parse_as(&std::fs::read_to_string(dir.join(name)).unwrap(), &ARCHRPC).unwrap();
        assert_eq!(
            *name,
            format!("archrpc-{}.{}.abi", old.version.major, old.version.minor)
        );
        let problems = compatible(&old, &current);
        assert!(problems.is_empty(), "{name}: {problems:?}");
    }
}
