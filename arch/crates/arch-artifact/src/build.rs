//! Building an artifact from a folder: walk it, put every file into a source store, and list each file's path, mode,
//! size and SHA-512 in a manifest.

use crate::manifest::{self, FileEntry, Manifest};
use crate::store::Store;
use std::fs;
use std::io;
use std::path::Path;

/// Everything in a manifest except its file list, which [`from_dir`] fills in.
pub type Spec = Manifest;

/// Why a folder could not become an artifact.
#[derive(Debug)]
pub enum BuildError {
    Io(io::Error),
    /// A file's path breaks format 1's path rules (wiki "Files").
    BadPath(String),
    /// Something other than a regular file or directory: format 1 has no links or device files.
    NotRegular(String),
    /// The finished manifest breaks a rule.
    Manifest(manifest::Error),
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BuildError::Io(e) => write!(f, "{e}"),
            BuildError::BadPath(p) => write!(
                f,
                "{p}: path breaks the artifact path rules (wiki ARCH-Artifact-Format)"
            ),
            BuildError::NotRegular(p) => write!(
                f,
                "{p}: not a regular file; format 1 holds regular files only"
            ),
            BuildError::Manifest(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BuildError {}

impl From<io::Error> for BuildError {
    fn from(e: io::Error) -> Self {
        BuildError::Io(e)
    }
}

/// Builds the manifest for the files under `dir`, copying each into `source`. `spec`'s `files` is replaced; its
/// `entry` must name one of the files, which is marked executable along with any file whose mode has an execute bit
/// (on Unix).
pub fn from_dir(dir: &Path, source: &Store, mut spec: Spec) -> Result<Manifest, BuildError> {
    let mut paths = Vec::new();
    walk(dir, "", &mut paths)?;
    paths.sort();
    let mut files = Vec::with_capacity(paths.len());
    for rel in paths {
        let full = dir.join(&rel);
        let executable = rel == spec.entry || has_exec_bit(&full)?;
        let (sha512, size) = source.ingest(&full, None, executable)?;
        files.push(FileEntry {
            path: rel,
            executable,
            size,
            sha512,
        });
    }
    spec.files = files;
    spec.validate().map_err(BuildError::Manifest)?;
    Ok(spec)
}

fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) -> Result<(), BuildError> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e
            .file_name()
            .into_string()
            .map_err(|n| BuildError::BadPath(format!("{prefix}{n:?}")))?;
        let rel = format!("{prefix}{name}");
        let ty = e.file_type()?;
        if ty.is_dir() {
            walk(&e.path(), &format!("{rel}/"), out)?;
        } else if ty.is_file() {
            if !manifest::path_ok(&rel) {
                return Err(BuildError::BadPath(rel));
            }
            out.push(rel);
        } else {
            return Err(BuildError::NotRegular(rel));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn has_exec_bit(p: &Path) -> io::Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    Ok(fs::metadata(p)?.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn has_exec_bit(_: &Path) -> io::Result<bool> {
    Ok(false)
}
