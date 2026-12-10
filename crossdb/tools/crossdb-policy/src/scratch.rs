//! Scratch copies of a workspace in the temp folder, for the gate tests and the gates demo. A copy is deleted when
//! it is dropped.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A temporary folder holding a workspace.
pub struct Scratch {
    pub root: PathBuf,
}

impl Scratch {
    /// A new empty folder under the system temp folder.
    pub fn empty(label: &str) -> io::Result<Scratch> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "crossdb-{label}-{}-{n}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root)?;
        Ok(Scratch { root })
    }

    /// A copy of the workspace at `source`, without `target/` and `.git`.
    pub fn copy_of(source: &Path, label: &str) -> io::Result<Scratch> {
        let scratch = Scratch::empty(label)?;
        copy_dir(source, &scratch.root)?;
        Ok(scratch)
    }

    /// Copies the folder `source` to `rel` in this scratch folder, without `target/` and `.git`.
    pub fn copy_into(&self, source: &Path, rel: &str) -> io::Result<()> {
        copy_dir(source, &self.path(rel))
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    pub fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
    }

    pub fn write(&self, rel: &str, content: &str) {
        let path = self.path(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .unwrap_or_else(|e| panic!("create {}: {e}", parent.display()));
        }
        fs::write(&path, content).unwrap_or_else(|e| panic!("write {rel}: {e}"));
    }

    pub fn append(&self, rel: &str, text: &str) {
        let mut content = self.read(rel);
        content.push_str(text);
        self.write(rel, &content);
    }

    /// Replaces the only occurrence of `from` in the file. Panics if it occurs zero or several times. In a file
    /// with CRLF line endings (a Windows checkout with `core.autocrlf`), `\n` in `from` and `to` means `\r\n`.
    pub fn replace(&self, rel: &str, from: &str, to: &str) {
        let content = self.read(rel);
        let (from, to) = if content.contains("\r\n") {
            (from.replace('\n', "\r\n"), to.replace('\n', "\r\n"))
        } else {
            (from.to_string(), to.to_string())
        };
        let (from, to) = (from.as_str(), to.as_str());
        assert_eq!(
            content.matches(from).count(),
            1,
            "{rel} must contain {from:?} exactly once"
        );
        self.write(rel, &content.replacen(from, to, 1));
    }

    pub fn remove(&self, rel: &str) {
        fs::remove_file(self.path(rel)).unwrap_or_else(|e| panic!("remove {rel}: {e}"));
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        let path = entry.path();
        if path.is_dir() {
            if name == "target" || name == ".git" {
                continue;
            }
            copy_dir(&path, &to.join(&name))?;
        } else {
            fs::copy(&path, to.join(&name))?;
        }
    }
    Ok(())
}
