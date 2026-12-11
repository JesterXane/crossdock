//! Building an instance's root from store links (decision 72).
#![forbid(unsafe_code)]

use arch_artifact::build::from_dir;
use arch_artifact::manifest::{Manifest, Resources, Runtime};
use arch_artifact::store::Store;
use arch_run::root;
use std::fs;
use std::path::PathBuf;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("arch-run-root-{name}-{}", std::process::id()));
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
fn a_root_is_links_plus_empty_mount_points_and_is_rebuilt() {
    let d = scratch("build");
    let app = d.join("app");
    fs::create_dir_all(app.join("bin")).unwrap();
    fs::write(app.join("bin/run"), b"#!entry").unwrap();
    fs::write(app.join("data.txt"), b"data").unwrap();
    let store = Store::open(&d.join("store")).unwrap();
    let m = from_dir(&app, &store, spec("bin/run")).unwrap();
    let r = root::dir(&d.join("state"), "ab");
    root::build(&store, &m, &r, &["/data", "/var/cache"]).unwrap();
    assert_eq!(fs::read(r.join("bin/run")).unwrap(), b"#!entry");
    for p in ["tmp", "dev", "proc", "run/secrets", "data", "var/cache"] {
        assert!(r.join(p).is_dir(), "{p}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let link = fs::metadata(r.join("bin/run")).unwrap();
        let blob = fs::metadata(store.blob_path(&m.files[0].sha512, true)).unwrap();
        assert_eq!(
            (link.ino(), link.dev()),
            (blob.ino(), blob.dev()),
            "a hard link, not a copy"
        );
        assert_eq!(link.permissions().mode() & 0o777, 0o555);
        assert_eq!(
            fs::metadata(r.join("data.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o444
        );
        assert!(root::same_file_system(&d.join("store"), &d).unwrap());
    }
    // A stray file from an earlier start is gone after a rebuild.
    fs::write(r.join("tmp/stray"), b"x").unwrap();
    root::build(&store, &m, &r, &[]).unwrap();
    assert!(!r.join("tmp/stray").exists() && !r.join("data").exists());
    root::remove(&r).unwrap();
    assert!(!r.exists());
    root::remove(&r).unwrap();
}

#[test]
fn a_mount_point_that_is_an_artifact_file_is_refused() {
    let d = scratch("clash");
    let app = d.join("app");
    fs::create_dir_all(&app).unwrap();
    fs::write(app.join("run"), b"x").unwrap();
    fs::write(app.join("proc"), b"not a directory").unwrap();
    let store = Store::open(&d.join("store")).unwrap();
    let m = from_dir(&app, &store, spec("run")).unwrap();
    let e = root::build(&store, &m, &root::dir(&d, "cd"), &[]).unwrap_err();
    assert!(e.to_string().contains("/proc"), "{e}");
}
