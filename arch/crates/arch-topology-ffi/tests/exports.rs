//! The exports through their C signatures (wiki ARCH-Topology-FFI-Format, "Exports" and "Status codes"), and the
//! golden declaration snapshots ("Golden files").

use std::path::{Path, PathBuf};

use arch_topology_ffi::abi::*;
use arch_topology_ffi::exports::{archtopo_abi_version, archtopo_free, archtopo_plan};

fn text() -> archtopo_text {
    archtopo_text {
        size: std::mem::size_of::<archtopo_text>() as u32,
        ..archtopo_text::zeroed()
    }
}

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../arch-topology/golden/topology/v1")
}

/// Calls `archtopo_plan` and frees the text: the status and the text.
fn plan(manifest: &str, unit: &str) -> (i32, String) {
    let mut out = text();
    // SAFETY: both strings are live for the call, and `out` is a writable archtopo_text with its size set.
    let status = unsafe {
        archtopo_plan(
            manifest.as_ptr(),
            manifest.len() as u64,
            unit.as_ptr(),
            unit.len() as u64,
            &mut out,
        )
    };
    if out.text.is_null() {
        return (status, String::new());
    }
    // SAFETY: the library wrote `text_len` bytes at `text`, which stay valid until archtopo_free.
    let bytes = unsafe { std::slice::from_raw_parts(out.text, out.text_len as usize) };
    let s = String::from_utf8(bytes.to_vec()).unwrap();
    // SAFETY: `out` is exactly as archtopo_plan wrote it.
    let freed = unsafe { archtopo_free(&mut out) };
    assert_eq!(freed, ARCHTOPO_OK);
    assert!(out.text.is_null());
    assert_eq!(out.text_len, 0);
    (status, s)
}

#[test]
fn version_is_1_0() {
    assert_eq!(archtopo_abi_version(), 1 << 16);
}

#[test]
fn plan_of_a_unit_matches_the_library() {
    let manifest = golden().join("example.cxt");
    let manifest = manifest.to_str().unwrap();
    let (status, s) = plan(manifest, "pim");
    assert_eq!(status, ARCHTOPO_OK);
    assert_eq!(
        Ok(s.clone()),
        arch_topology_ffi::exports::plan_text(manifest, "pim")
    );
    assert!(
        s.starts_with("plan 1\ntopology full-split\nunit pim\nlisten 127.0.0.1:8101\n"),
        "{s}"
    );
}

#[test]
fn errors_are_one_located_line() {
    let manifest = golden().join("bad-duplicate-service.cxt");
    let manifest = manifest.to_str().unwrap();
    let (status, s) = plan(manifest, "pim");
    assert_eq!(status, ARCHTOPO_ERROR);
    assert!(
        s.starts_with(&format!("{manifest}:8:14: duplicate-service: ")),
        "{s}"
    );

    let (status, s) = plan(golden().join("example.cxt").to_str().unwrap(), "nope");
    assert_eq!(status, ARCHTOPO_ERROR);
    assert!(s.contains(": unknown-unit: "), "{s}");

    let (status, s) = plan("/nonexistent/topology.cxt", "pim");
    assert_eq!(status, ARCHTOPO_ERROR);
    assert!(s.starts_with("/nonexistent/topology.cxt:1:1: io: "), "{s}");
}

#[test]
fn invalid_arguments_write_nothing() {
    let unit = "pim";
    // SAFETY: a null out pointer is refused before anything is read.
    let status = unsafe { archtopo_plan(unit.as_ptr(), 3, unit.as_ptr(), 3, std::ptr::null_mut()) };
    assert_eq!(status, ARCHTOPO_INVALID_ARGUMENT);

    let mut wrong_size = archtopo_text::zeroed();
    // SAFETY: the strings are live; `wrong_size` is writable.
    let status = unsafe { archtopo_plan(unit.as_ptr(), 3, unit.as_ptr(), 3, &mut wrong_size) };
    assert_eq!(status, ARCHTOPO_INVALID_ARGUMENT);

    let mut reserved = text();
    reserved.reserved = 1;
    // SAFETY: as above.
    let status = unsafe { archtopo_plan(unit.as_ptr(), 3, unit.as_ptr(), 3, &mut reserved) };
    assert_eq!(status, ARCHTOPO_INVALID_ARGUMENT);

    let bad = [0xff_u8, 0xfe];
    let mut out = text();
    // SAFETY: `bad` is 2 live bytes; `out` is writable.
    let status = unsafe { archtopo_plan(bad.as_ptr(), 2, unit.as_ptr(), 3, &mut out) };
    assert_eq!(status, ARCHTOPO_INVALID_ARGUMENT);
    assert!(out.text.is_null());

    // SAFETY: a null pointer with a non-zero length is refused before it is read.
    let status = unsafe { archtopo_plan(std::ptr::null(), 3, unit.as_ptr(), 3, &mut out) };
    assert_eq!(status, ARCHTOPO_INVALID_ARGUMENT);

    // SAFETY: `out`'s pointer is null, which archtopo_free accepts.
    let status = unsafe { archtopo_free(&mut out) };
    assert_eq!(status, ARCHTOPO_OK);
    // SAFETY: a null text pointer is refused.
    let status = unsafe { archtopo_free(std::ptr::null_mut()) };
    assert_eq!(status, ARCHTOPO_INVALID_ARGUMENT);
}

#[test]
fn every_snapshot_is_kept_by_the_current_declarations() {
    use crossdb_abigen::{ARCHTOPO, compatible, parse_as};
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let current = parse_as(
        &std::fs::read_to_string(crate_dir.join("abi/archtopo.abi")).unwrap(),
        &ARCHTOPO,
    )
    .unwrap();
    let dir = crate_dir.join("golden/topology-ffi/v1");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".abi"))
        .collect();
    names.sort();
    assert_eq!(names, ["archtopo-1.0.abi"]);
    for name in &names {
        let old = parse_as(&std::fs::read_to_string(dir.join(name)).unwrap(), &ARCHTOPO).unwrap();
        assert_eq!(
            *name,
            format!("archtopo-{}.{}.abi", old.version.major, old.version.minor)
        );
        let problems = compatible(&old, &current);
        assert!(problems.is_empty(), "{name}: {problems:?}");
    }
}
