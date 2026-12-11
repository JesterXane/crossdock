//! Secrets kept across a restart of the runner (JAM-727 decisions 17 and 77). `restart` reuses the secrets of the
//! last `start`, so the runner keeps them in a memory-only tmpfs, never on disk:
//!
//! ```text
//! /run/arch-run/secrets/          mode 0700, root
//!   <instance id>/                mode 0700, one per instance, deleted on `remove`
//!     <secret name>               mode 0400, the value's bytes
//! ```
//!
//! They survive a runner restart but not a reboot, like the instances themselves. `serve` refuses to start unless the
//! directory is on a tmpfs (statfs `TMPFS_MAGIC`); systemd mounts `/run` as one (`man 7 file-hierarchy`).

use crate::api::{InstanceId, MAX_SECRET_BYTES, MAX_SECRETS, Secret};
use crate::state::id_hex;
use arch_artifact::manifest::component_ok;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The store's directory on a node.
pub const DEFAULT_DIR: &str = "/run/arch-run/secrets";
const NEW: &str = "new";

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

#[cfg(unix)]
fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_: &Path, _: u32) -> io::Result<()> {
    Ok(())
}

/// The secrets directory.
#[derive(Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// Opens the store, making its directory (mode 0700) if it is missing. A leftover half-written instance
    /// directory (`<id>.new`) is deleted.
    pub fn open(dir: &Path) -> io::Result<Store> {
        fs::create_dir_all(dir)?;
        set_mode(dir, 0o700)?;
        for e in fs::read_dir(dir)? {
            let p = e?.path();
            if p.extension().is_some_and(|x| x == NEW) {
                fs::remove_dir_all(&p)?;
            }
        }
        Ok(Store {
            dir: dir.to_path_buf(),
        })
    }

    /// Checks that the store is on a tmpfs, so no secret reaches a disk (decision 77).
    #[cfg(target_os = "linux")]
    pub fn check_memory_only(&self) -> io::Result<()> {
        use crossdb_sys::isolation::{TMPFS_MAGIC, file_system_type};
        let t = file_system_type(&self.dir)?;
        if t != TMPFS_MAGIC {
            return Err(io::Error::other(format!(
                "{} is on a file system of type {t:#x}, not a tmpfs ({TMPFS_MAGIC:#x}): secrets must stay in memory; \
                 /run must be a tmpfs",
                self.dir.display()
            )));
        }
        Ok(())
    }

    fn path(&self, id: &InstanceId) -> PathBuf {
        self.dir.join(id_hex(id))
    }

    /// Replaces an instance's secrets: written in full to `<id>.new`, then swapped in, so a crash leaves the old set
    /// or the new one.
    pub fn save(&self, id: &InstanceId, secrets: &[Secret]) -> io::Result<()> {
        let new = self.dir.join(format!("{}.{NEW}", id_hex(id)));
        if new.exists() {
            fs::remove_dir_all(&new)?;
        }
        fs::create_dir(&new)?;
        set_mode(&new, 0o700)?;
        for s in secrets {
            if !component_ok(&s.name) {
                return Err(invalid(format!("{:?} is not a secret name", s.name)));
            }
            let f = new.join(&s.name);
            fs::write(&f, &s.value)?;
            set_mode(&f, 0o400)?;
        }
        let old = self.path(id);
        if old.exists() {
            fs::remove_dir_all(&old)?;
        }
        fs::rename(&new, &old)
    }

    /// An instance's secrets, sorted by name; none if it has none.
    pub fn load(&self, id: &InstanceId) -> io::Result<Vec<Secret>> {
        let dir = self.path(id);
        let entries = match fs::read_dir(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            r => r?,
        };
        let mut out = Vec::new();
        let mut total = 0usize;
        for e in entries {
            let e = e?;
            let name = e
                .file_name()
                .into_string()
                .ok()
                .filter(|n| component_ok(n))
                .ok_or_else(|| invalid(format!("{}: not a secret name", e.path().display())))?;
            let value = fs::read(e.path())?;
            total += value.len();
            out.push(Secret { name, value });
        }
        if out.len() > MAX_SECRETS || total > MAX_SECRET_BYTES {
            return Err(invalid(format!(
                "{}: more secrets than a start request can carry",
                dir.display()
            )));
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Deletes an instance's secrets; nothing to delete is not an error.
    pub fn remove(&self, id: &InstanceId) -> io::Result<()> {
        match fs::remove_dir_all(self.path(id)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(name: &str, value: &[u8]) -> Secret {
        Secret {
            name: name.into(),
            value: value.to_vec(),
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("arch-run-secrets-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn secrets_are_saved_replaced_loaded_and_removed() {
        let d = scratch("cycle");
        let s = Store::open(&d).unwrap();
        let id = [0x5a; 16];
        assert!(s.load(&id).unwrap().is_empty());
        s.save(
            &id,
            &[
                secret("tls.key", &[0, 255]),
                secret("db-password", b"hunter2"),
            ],
        )
        .unwrap();
        assert_eq!(
            s.load(&id).unwrap(),
            [
                secret("db-password", b"hunter2"),
                secret("tls.key", &[0, 255])
            ]
        );
        s.save(&id, &[secret("db-password", b"rotated")]).unwrap();
        assert_eq!(s.load(&id).unwrap(), [secret("db-password", b"rotated")]);
        s.remove(&id).unwrap();
        s.remove(&id).unwrap();
        assert!(s.load(&id).unwrap().is_empty());
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_half_written_set_is_deleted_at_open_and_bad_names_are_refused() {
        let d = scratch("half");
        let s = Store::open(&d).unwrap();
        let id = [0x6b; 16];
        s.save(&id, &[secret("a", b"old")]).unwrap();
        let half = d.join(format!("{}.new", id_hex(&id)));
        fs::create_dir(&half).unwrap();
        fs::write(half.join("a"), b"half").unwrap();
        let s = Store::open(&d).unwrap();
        assert!(!half.exists());
        assert_eq!(s.load(&id).unwrap(), [secret("a", b"old")]);
        assert!(s.save(&id, &[secret("..", b"x")]).is_err());
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn files_are_owner_read_only_in_owner_only_directories() {
        use std::os::unix::fs::PermissionsExt;
        let d = scratch("modes");
        let s = Store::open(&d).unwrap();
        let id = [0x7c; 16];
        s.save(&id, &[secret("k", b"v")]).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&d), 0o700);
        assert_eq!(mode(&d.join(id_hex(&id))), 0o700);
        assert_eq!(mode(&d.join(id_hex(&id)).join("k")), 0o400);
        s.remove(&id).unwrap();
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_tmpfs_counts_as_memory_only() {
        let shm = Path::new("/dev/shm").join(format!("arch-run-secrets-{}", std::process::id()));
        let s = Store::open(&shm).unwrap();
        s.check_memory_only().unwrap();
        fs::remove_dir_all(&shm).unwrap();
        let proc_dir = Store {
            dir: "/proc".into(),
        };
        assert!(proc_dir.check_memory_only().is_err());
    }
}
