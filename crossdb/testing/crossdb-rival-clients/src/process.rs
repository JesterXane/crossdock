//! Restricting another process to a set of logical CPUs: a PostgreSQL backend, so the rivals' server-side work stays
//! on the P-cores (JAM-954, user decision Q9, 2026-12-09).
//!
//! - Windows: `OpenProcess` with `PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION`, then
//!   `SetProcessAffinityMask` (Microsoft, processthreadsapi.h and winbase.h). The mask covers processor group 0,
//!   which holds every CPU of a machine with up to 64 logical processors.
//! - Linux: `sched_setaffinity(pid, ...)` (Linux man-pages, sched_setaffinity(2)). It sets the affinity of the
//!   thread whose ID is `pid`, which for a single-threaded process such as a PostgreSQL backend is the whole
//!   process.

use std::io;

/// Restricts process `pid` to the logical CPUs `cpus`.
pub fn set_affinity(pid: u32, cpus: &[usize]) -> io::Result<()> {
    if cpus.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no CPUs to restrict the process to",
        ));
    }
    os::set_affinity(pid, cpus)
}

#[cfg(windows)]
mod os {
    use std::ffi::c_void;
    use std::io;

    const PROCESS_SET_INFORMATION: u32 = 0x0200;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    // SAFETY: the signatures match Microsoft's documentation: `OpenProcess(DWORD, BOOL, DWORD) -> HANDLE`,
    // `SetProcessAffinityMask(HANDLE, DWORD_PTR) -> BOOL`, `CloseHandle(HANDLE) -> BOOL`, all in kernel32.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn SetProcessAffinityMask(process: *mut c_void, mask: usize) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    pub fn set_affinity(pid: u32, cpus: &[usize]) -> io::Result<()> {
        let mut mask = 0usize;
        for &c in cpus {
            if c >= usize::BITS as usize {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("CPU {c} is outside processor group 0"),
                ));
            }
            mask |= 1 << c;
        }
        // SAFETY: plain call; the handle is checked and closed below.
        let h = unsafe {
            OpenProcess(
                PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `h` is an open process handle with PROCESS_SET_INFORMATION access.
        let ok = unsafe { SetProcessAffinityMask(h, mask) };
        let err = io::Error::last_os_error();
        // SAFETY: `h` is open and closed once, here.
        unsafe { CloseHandle(h) };
        if ok == 0 { Err(err) } else { Ok(()) }
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::io;

    /// glibc's `cpu_set_t`: 1024 bits.
    const SET_BYTES: usize = 128;

    // SAFETY: the signature matches sched.h: `int sched_setaffinity(pid_t pid, size_t cpusetsize, const cpu_set_t
    // *mask)`; glibc provides it in libc, which std links.
    unsafe extern "C" {
        fn sched_setaffinity(pid: i32, size: usize, mask: *const u8) -> i32;
    }

    pub fn set_affinity(pid: u32, cpus: &[usize]) -> io::Result<()> {
        let mut set = [0u8; SET_BYTES];
        for &c in cpus {
            if c >= SET_BYTES * 8 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("CPU {c} is outside cpu_set_t"),
                ));
            }
            set[c / 8] |= 1 << (c % 8);
        }
        let pid = i32::try_from(pid).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        // SAFETY: `set` is a readable `cpu_set_t` of the size passed.
        let r = unsafe { sched_setaffinity(pid, SET_BYTES, set.as_ptr()) };
        if r == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod os {
    use std::io;

    pub fn set_affinity(_pid: u32, _cpus: &[usize]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "setting another process's CPU affinity is implemented for Windows and Linux only",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_set_is_refused() {
        assert!(set_affinity(std::process::id(), &[]).is_err());
    }

    #[test]
    fn a_child_process_can_be_restricted_to_cpu_0() {
        // A child that waits on its stdin, so it lives until this test closes it.
        let mut cmd = if cfg!(windows) {
            let mut c = std::process::Command::new("cmd");
            c.args(["/C", "more"]);
            c
        } else {
            std::process::Command::new("cat")
        };
        let mut child = cmd.stdin(std::process::Stdio::piped()).spawn().unwrap();
        let r = set_affinity(child.id(), &[0]);
        drop(child.stdin.take());
        child.wait().unwrap();
        r.unwrap();
    }
}
