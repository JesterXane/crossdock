//! Building an instance's root directory from store links (JAM-727 decisions 9, 62 and 72): every artifact file is a
//! hard link to its blob, and the directories init mounts over are created empty.

use arch_artifact::manifest::Manifest;
use arch_artifact::store::Store;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The directories init mounts over (decisions 17, 51 and 55), relative to the root.
pub const MOUNT_POINTS: [&str; 4] = ["tmp", "dev", "proc", "run/secrets"];

/// `<state>/roots/<instance id in hex>` (decision 72).
pub fn dir(state: &Path, id_hex: &str) -> PathBuf {
    state.join("roots").join(id_hex)
}

fn mount_point(root: &Path, rel: &str) -> io::Result<()> {
    let p = root.join(rel);
    if p.exists() && !p.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("/{rel} is a file in the artifact, so nothing can be mounted there"),
        ));
    }
    fs::create_dir_all(&p)
}

/// Builds the root at `dir`, replacing any root left there: one hard link per file, then the mount points and the
/// mount point of each volume (`volume_mounts`, absolute paths inside the instance).
pub fn build(store: &Store, m: &Manifest, dir: &Path, volume_mounts: &[&str]) -> io::Result<()> {
    remove(dir)?;
    fs::create_dir_all(dir)?;
    for f in &m.files {
        let to = dir.join(&f.path);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::hard_link(store.blob_path(&f.sha512, f.executable), &to)
            .map_err(|e| io::Error::new(e.kind(), format!("link {}: {e}", f.path)))?;
    }
    for rel in MOUNT_POINTS {
        mount_point(dir, rel)?;
    }
    for v in volume_mounts {
        mount_point(dir, v.trim_start_matches('/'))?;
    }
    Ok(())
}

/// Deletes a root. The links go; the blobs they point at stay in the store.
pub fn remove(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Whether two directories are on the same file system, as hard links need (decision 72).
#[cfg(unix)]
pub fn same_file_system(a: &Path, b: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::metadata(a)?.dev() == fs::metadata(b)?.dev())
}
