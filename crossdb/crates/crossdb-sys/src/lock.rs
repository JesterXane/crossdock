//! Process-exclusive file locks (DB 17a, JAM-953), and the host name for a lock's holder record.
//!
//! [`try_lock`] takes an exclusive advisory lock on one byte, [`LOCK_BYTE`], of an open file. The OS releases it
//! when the file is closed or the process ends, even when the process is killed, so a lock never outlives its holder.
//!
//! - Linux: an open file description lock (`fcntl(F_OFD_SETLK)`, `man 2 fcntl`, Linux 3.15 and later). It belongs
//!   to the open file, not the process: a second open of the same file conflicts with it even in the same process,
//!   and closing some other descriptor of the file does not release it (unlike `F_SETLK`'s process-owned locks).
//! - Windows: `LockFileEx` with `LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY`. Windows byte-range locks are
//!   mandatory: no other handle can read or write a locked range. The locked byte lies far past any data, so other
//!   processes can still read the bytes before it. `Drop` unlocks the byte before closing the handle, because
//!   Microsoft documents that the release at close or exit happens after a delay that "depends upon available system
//!   resources" (`LockFileEx` remarks).
//!
//! Locking a range past the end of a file is allowed on both systems (`man 2 fcntl`; `LockFileEx` remarks), so the
//! file never grows to [`LOCK_BYTE`].

use std::fs::File;
use std::io;

/// The offset of the locked byte: 2^62, far past any data a lock file holds.
pub const LOCK_BYTE: u64 = 1 << 62;

/// A file whose [`LOCK_BYTE`] this process holds. Dropping it releases the lock and closes the file.
#[derive(Debug)]
pub struct FileLock {
    file: File,
}

/// The result of [`try_lock`].
#[derive(Debug)]
pub enum TryLock {
    /// This handle now holds the lock.
    Locked(FileLock),
    /// Another open file (in this process or another) holds it. The file is handed back unlocked, so the caller can
    /// read what it holds.
    Held(File),
}

/// Tries once to take the exclusive lock on `file`'s [`LOCK_BYTE`]; never waits. On Windows `file` must be opened
/// for synchronous I/O, as `std::fs::File` is by default.
pub fn try_lock(file: File) -> io::Result<TryLock> {
    if os_lock(&file)? {
        Ok(TryLock::Locked(FileLock { file }))
    } else {
        Ok(TryLock::Held(file))
    }
}

impl FileLock {
    /// The locked file, to read and write what it holds.
    pub fn file(&self) -> &File {
        &self.file
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // Closing the file releases the lock on both systems; on Windows the explicit unlock makes the release
        // immediate (module docs). A failed unlock leaves the release to the close.
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            let _ = crate::os::unlock_byte(self.file.as_raw_handle(), LOCK_BYTE);
        }
    }
}

#[cfg(target_os = "linux")]
fn os_lock(file: &File) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    crate::os::ofd_lock_byte(file.as_raw_fd(), LOCK_BYTE, crate::os::F_WRLCK)
}

#[cfg(windows)]
fn os_lock(file: &File) -> io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    crate::os::lock_byte(file.as_raw_handle(), LOCK_BYTE)
}

/// This machine's host name: `gethostname(2)` on Linux, `GetComputerNameExW(ComputerNameDnsHostname)` on Windows.
pub fn host_name() -> io::Result<String> {
    crate::os::host_name()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::path::PathBuf;

    fn temp_file(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("crossdb-sys-lock-{}-{name}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    fn open(path: &PathBuf) -> File {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .unwrap()
    }

    #[test]
    #[cfg_attr(miri, ignore = "calls the OS")]
    fn a_second_open_file_is_refused_until_the_first_is_dropped() {
        let path = temp_file("second");
        let TryLock::Locked(first) = try_lock(open(&path)).unwrap() else {
            panic!("the first lock was refused");
        };
        // A second open of the same file conflicts even in this process: the lock belongs to the open file.
        assert!(matches!(try_lock(open(&path)).unwrap(), TryLock::Held(_)));
        drop(first);
        assert!(matches!(try_lock(open(&path)).unwrap(), TryLock::Locked(_)));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    #[cfg_attr(miri, ignore = "calls the OS")]
    fn a_refused_file_can_still_read_the_bytes_before_the_lock() {
        let path = temp_file("read");
        let TryLock::Locked(held) = try_lock(open(&path)).unwrap() else {
            panic!("the first lock was refused");
        };
        let mut f = held.file();
        f.write_all(b"holder record").unwrap();
        f.flush().unwrap();
        let TryLock::Held(mut other) = try_lock(open(&path)).unwrap() else {
            panic!("the second lock was not refused");
        };
        let mut text = String::new();
        other.seek(SeekFrom::Start(0)).unwrap();
        other.read_to_string(&mut text).unwrap();
        assert_eq!(text, "holder record");
        // The file did not grow to the locked byte.
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 13);
        drop(held);
        drop(other);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    #[cfg_attr(miri, ignore = "calls the OS")]
    fn the_host_name_is_not_empty() {
        let name = host_name().unwrap();
        assert!(!name.is_empty());
        assert!(!name.contains('\0'));
    }
}
