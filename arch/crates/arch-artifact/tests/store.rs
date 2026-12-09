//! The content-addressed store and the folder builder.
#![forbid(unsafe_code)]

use arch_artifact::build::from_dir;
use arch_artifact::manifest::{Manifest, Resources, Runtime};
use arch_artifact::store::Store;
use crossdb_crypto::sha512::Sha512;
use std::fs;
use std::path::PathBuf;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("arch-artifact-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn spec(entry: &str) -> Manifest {
    Manifest {
        unit: "demo".into(),
        release: "1".into(),
        runtime: Runtime::StaticNative,
        entry: entry.into(),
        args: vec![],
        env: vec![],
        resources: Resources {
            cpu_weight: 100,
            cpu_quota_us: 0,
            cpu_period_us: 100_000,
            memory_max: 64 << 20,
            io_weight: 100,
            pids_max: 64,
        },
        ports: vec![],
        identity: "demo".into(),
        extra_syscalls: vec![],
        files: vec![],
    }
}

#[test]
fn ingest_names_blobs_by_hash_and_dedupes() {
    let d = scratch("ingest");
    let store = Store::open(&d.join("store")).unwrap();
    fs::write(d.join("a"), b"same bytes").unwrap();
    fs::write(d.join("b"), b"same bytes").unwrap();
    let (sha_a, size) = store.ingest(&d.join("a"), None).unwrap();
    let (sha_b, _) = store.ingest(&d.join("b"), None).unwrap();
    assert_eq!(sha_a, Sha512::digest(b"same bytes"));
    assert_eq!((sha_a, size), (sha_b, 10));
    assert!(store.has(&sha_a));
    assert_eq!(fs::read(store.blob_path(&sha_a)).unwrap(), b"same bytes");
    assert!(
        fs::metadata(store.blob_path(&sha_a))
            .unwrap()
            .permissions()
            .readonly()
    );
    // No temporary file is left behind.
    let leftovers: Vec<_> = fs::read_dir(d.join("store/blobs"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn ingest_with_a_wrong_expected_hash_stores_nothing() {
    let d = scratch("expect");
    let store = Store::open(&d.join("store")).unwrap();
    fs::write(d.join("f"), b"tampered").unwrap();
    let want = Sha512::digest(b"original");
    let e = store.ingest(&d.join("f"), Some((&want, 8))).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
    assert!(!store.has(&want));
    assert!(!store.has(&Sha512::digest(b"tampered")));
}

#[test]
fn build_then_fill_a_node_store_from_the_source() {
    let d = scratch("build");
    let app = d.join("app");
    fs::create_dir_all(app.join("bin")).unwrap();
    fs::create_dir_all(app.join("lib")).unwrap();
    fs::write(app.join("bin/run"), b"#!entry").unwrap();
    fs::write(app.join("lib/a.dll"), b"runtime").unwrap();
    fs::write(app.join("lib/b.dll"), b"runtime").unwrap(); // same content: one blob
    let source = Store::open(&d.join("source")).unwrap();
    let m = from_dir(&app, &source, spec("bin/run")).unwrap();
    let paths: Vec<&str> = m.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["bin/run", "lib/a.dll", "lib/b.dll"]);
    assert!(m.files[0].executable);
    assert_eq!(m.files[1].sha512, m.files[2].sha512);

    let node = Store::open(&d.join("node")).unwrap();
    let r = node.fill_from(&source, &m).unwrap();
    assert_eq!(
        (r.fetched, r.present),
        (2, 1),
        "the second copy of the shared file is already present"
    );
    let again = node.fill_from(&source, &m).unwrap();
    assert_eq!((again.fetched, again.present), (0, 3));
}

#[test]
fn build_refuses_a_bad_file_name() {
    let d = scratch("badname");
    let app = d.join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(app.join("run"), b"x").unwrap();
    fs::write(app.join("has space.txt"), b"x").unwrap();
    let source = Store::open(&d.join("source")).unwrap();
    let e = from_dir(&app, &source, spec("run")).unwrap_err();
    assert!(e.to_string().starts_with("has space.txt"), "{e}");
}
