//! The content-addressed file store (wiki ARCH-Artifact-Format, "Store layout"): one read-only file per distinct
//! content and mode, named by its SHA-512 (with `.x` for the executable copy, mode 0o555; JAM-727 decision 62). A
//! node's store and a directory source (ARCH 59 decision 11) share the layout. An instance's root is built from hard
//! links to these files, and a link shares its file's mode, so an executable needs its own blob.
//!
//! A file enters the store only through [`Store::ingest`], which hashes it while copying it to a temporary name in the
//! blob's own directory, syncs it, checks the hash, makes it read-only and renames it into place, then syncs the
//! directory. A crash at any point leaves either no blob or a whole one under its real name.

use crate::manifest::Manifest;
use crate::signed::hex;
use crossdb_crypto::sha512::Sha512;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The copy buffer size: 1 MiB.
const CHUNK: usize = 1 << 20;

/// A store rooted at a directory.
#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

/// What [`Store::fill_from`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FillReport {
    /// Files already in the store.
    pub present: usize,
    /// Files copied in from the source.
    pub fetched: usize,
    /// Bytes copied in.
    pub bytes: u64,
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

impl Store {
    /// The store at `root`, creating `root/blobs` if needed.
    pub fn open(root: &Path) -> io::Result<Store> {
        fs::create_dir_all(root.join("blobs"))?;
        Ok(Store {
            root: root.to_path_buf(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where the blob with this SHA-512 and mode lives.
    pub fn blob_path(&self, sha512: &[u8; 64], executable: bool) -> PathBuf {
        let h = hex(sha512);
        let name = if executable {
            format!("{h}.x")
        } else {
            h.clone()
        };
        self.root.join("blobs").join(&h[..2]).join(name)
    }

    /// Where a directory source keeps an artifact file.
    pub fn artifact_path(&self, unit: &str, release: &str) -> PathBuf {
        self.root
            .join("artifacts")
            .join(unit)
            .join(format!("{release}.cxa"))
    }

    /// Whether the blob is present. The name is the hash and only verified files are ever renamed into place, so
    /// presence means the content is right.
    pub fn has(&self, sha512: &[u8; 64], executable: bool) -> bool {
        self.blob_path(sha512, executable).is_file()
    }

    /// Copies `src` into the store as a blob of mode 0o444, or 0o555 if `executable`, hashing as it goes, and returns
    /// its SHA-512 and size. If `expect` is given, the copy is refused (and nothing enters the store) unless the content
    /// has that hash and size.
    pub fn ingest(
        &self,
        src: &Path,
        expect: Option<(&[u8; 64], u64)>,
        executable: bool,
    ) -> io::Result<([u8; 64], u64)> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let mut input = File::open(src)?;
        // The temporary file goes in the blobs/ directory until the hash is known, then moves to its own directory.
        let tmp = self.root.join("blobs").join(format!(
            ".tmp-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let result = (|| {
            let mut out = File::create(&tmp)?;
            let mut h = Sha512::new();
            let mut buf = vec![0u8; CHUNK];
            let mut size = 0u64;
            loop {
                let n = input.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                out.write_all(&buf[..n])?;
                size += n as u64;
            }
            out.sync_all()?;
            let sha = h.finish();
            if let Some((want, want_size)) = expect
                && (*want != sha || want_size != size)
            {
                return Err(invalid(format!(
                    "{} has SHA-512 {} and {size} bytes; the manifest says {} and {want_size} bytes",
                    src.display(),
                    hex(&sha),
                    hex(want)
                )));
            }
            Ok((sha, size))
        })();
        let (sha, size) = match result {
            Ok(v) => v,
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
        };
        let dest = self.blob_path(&sha, executable);
        if dest.is_file() {
            fs::remove_file(&tmp)?;
            return Ok((sha, size));
        }
        let dir = dest.parent().expect("a blob has a directory");
        fs::create_dir_all(dir)?;
        set_read_only(&tmp, executable)?;
        fs::rename(&tmp, &dest)?;
        crossdb_sys::sync_dir(dir)?;
        Ok((sha, size))
    }

    /// Copies every file of `m` that this store lacks from `source`, checking each one's hash and size.
    pub fn fill_from(&self, source: &Store, m: &Manifest) -> io::Result<FillReport> {
        let mut r = FillReport::default();
        for f in &m.files {
            if self.has(&f.sha512, f.executable) {
                r.present += 1;
                continue;
            }
            self.ingest(
                &source.blob_path(&f.sha512, f.executable),
                Some((&f.sha512, f.size)),
                f.executable,
            )?;
            r.fetched += 1;
            r.bytes += f.size;
        }
        Ok(r)
    }
}

#[cfg(unix)]
fn set_read_only(p: &Path, executable: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        p,
        fs::Permissions::from_mode(if executable { 0o555 } else { 0o444 }),
    )
}

#[cfg(not(unix))]
fn set_read_only(p: &Path, _executable: bool) -> io::Result<()> {
    let mut perm = fs::metadata(p)?.permissions();
    perm.set_readonly(true);
    fs::set_permissions(p, perm)
}
