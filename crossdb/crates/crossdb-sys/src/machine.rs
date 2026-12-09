//! Facts about the machine, and process priority, for the benchmark harness (DB 9, JAM-736; proof decisions 6
//! and 7).
//!
//! - [`total_memory`]: physical memory in bytes.
//! - [`physical_cores`]: processor cores (not hardware threads).
//! - [`logical_cores`]: hardware threads of the whole machine, whatever the calling thread's affinity (unlike
//!   `std::thread::available_parallelism`, which counts only the CPUs the caller may run on).
//! - [`os_build`]: the kernel release (Linux) or the Windows version and build.
//! - [`cpu_times`]: cumulative idle and total CPU time of the whole machine, to tell whether it was busy.
//! - [`raise_priority`]: raises this process's (and on Windows this thread's) scheduling priority.
//!
//! On Linux these read `/proc` and `/sys` and call `setpriority(2)`; on Windows they call `GlobalMemoryStatusEx`,
//! `GetLogicalProcessorInformationEx`, `RtlGetVersion`, `GetSystemTimes`, `SetPriorityClass` and
//! `SetThreadPriority`, declared below as documented by Microsoft.

use std::io;

/// Physical memory in bytes.
pub fn total_memory() -> io::Result<u64> {
    imp::total_memory()
}

/// The number of processor cores.
pub fn physical_cores() -> io::Result<usize> {
    imp::cores().map(|(physical, _)| physical)
}

/// The number of hardware threads (logical processors) of the machine, not limited by the calling thread's
/// affinity: the harness pins its thread to one CPU before it reads the machine's class.
pub fn logical_cores() -> io::Result<usize> {
    imp::cores().map(|(_, logical)| logical)
}

/// The OS kernel release or build, for example `6.8.0-1017-azure` or `Windows 10.0.26300`.
pub fn os_build() -> io::Result<String> {
    imp::os_build()
}

/// Cumulative CPU time of the whole machine, in the OS's own units: `(idle, total)`. The difference of two
/// readings gives the busy fraction between them.
pub fn cpu_times() -> io::Result<(u64, u64)> {
    imp::cpu_times()
}

/// Raises the scheduling priority: `nice -10` on Linux (needs `CAP_SYS_NICE`; otherwise an error), and on Windows
/// the process's priority class to `HIGH_PRIORITY_CLASS` and this thread's priority to `THREAD_PRIORITY_HIGHEST`.
pub fn raise_priority() -> io::Result<()> {
    imp::raise_priority()
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::BTreeSet;
    use std::io;

    fn invalid(what: &str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, what.to_string())
    }

    pub fn total_memory() -> io::Result<u64> {
        let s = std::fs::read_to_string("/proc/meminfo")?;
        let kib: u64 = s
            .lines()
            .find_map(|l| l.strip_prefix("MemTotal:"))
            .and_then(|v| v.trim().strip_suffix("kB"))
            .and_then(|v| v.trim().parse().ok())
            .ok_or_else(|| invalid("no MemTotal in /proc/meminfo"))?;
        Ok(kib * 1024)
    }

    /// Physical and logical cores: the online CPUs (`cpuN` with a `topology` directory) and their distinct
    /// (package, core) pairs.
    pub fn cores() -> io::Result<(usize, usize)> {
        let mut cores = BTreeSet::new();
        let mut logical = 0;
        for entry in std::fs::read_dir("/sys/devices/system/cpu")? {
            let path = entry?.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !(name.starts_with("cpu")
                && name[3..].chars().all(|c| c.is_ascii_digit())
                && name.len() > 3)
            {
                continue;
            }
            let read = |f: &str| std::fs::read_to_string(path.join("topology").join(f));
            if let (Ok(pkg), Ok(core)) = (read("physical_package_id"), read("core_id")) {
                cores.insert((pkg.trim().to_string(), core.trim().to_string()));
                logical += 1;
            }
        }
        if cores.is_empty() {
            return Err(invalid("no CPU topology in /sys/devices/system/cpu"));
        }
        Ok((cores.len(), logical))
    }

    pub fn os_build() -> io::Result<String> {
        Ok(std::fs::read_to_string("/proc/sys/kernel/osrelease")?
            .trim()
            .to_string())
    }

    pub fn cpu_times() -> io::Result<(u64, u64)> {
        // proc(5): the first line of /proc/stat is "cpu user nice system idle iowait irq softirq steal ...".
        let s = std::fs::read_to_string("/proc/stat")?;
        let fields: Vec<u64> = s
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("cpu "))
            .ok_or_else(|| invalid("no cpu line in /proc/stat"))?
            .split_whitespace()
            .take(8)
            .map(|v| v.parse().unwrap_or(0))
            .collect();
        let idle = fields.get(3).copied().unwrap_or(0) + fields.get(4).copied().unwrap_or(0);
        Ok((idle, fields.iter().sum()))
    }

    // SAFETY: matches `int setpriority(int which, id_t who, int prio)` in glibc's <sys/resource.h> (`id_t` is a
    // 32-bit unsigned integer on Linux); it reads and writes no memory of ours.
    unsafe extern "C" {
        fn setpriority(which: i32, who: u32, prio: i32) -> i32;
    }

    pub fn raise_priority() -> io::Result<()> {
        const PRIO_PROCESS: i32 = 0;
        // SAFETY: `who = 0` means the calling process; the call has no memory arguments.
        if unsafe { setpriority(PRIO_PROCESS, 0, -10) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::io;

    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }

    #[repr(C)]
    struct OsVersionInfoW {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd_version: [u16; 128],
    }

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    impl FileTime {
        fn get(&self) -> u64 {
            (u64::from(self.high) << 32) | u64::from(self.low)
        }
    }

    // SAFETY: each declaration matches the documented prototype: GlobalMemoryStatusEx and GetSystemTimes
    // (sysinfoapi.h / processthreadsapi.h), GetLogicalProcessorInformationEx (sysinfoapi.h), GetCurrentProcess,
    // GetCurrentThread, SetPriorityClass and SetThreadPriority (processthreadsapi.h), all in kernel32.dll; and
    // RtlGetVersion (wdm.h) in ntdll.dll. BOOL is i32, DWORD u32, HANDLE a pointer, NTSTATUS i32.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
        fn GetLogicalProcessorInformationEx(
            relationship: u32,
            buffer: *mut u8,
            length: *mut u32,
        ) -> i32;
        fn GetSystemTimes(idle: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
        fn GetCurrentThread() -> *mut c_void;
        fn SetPriorityClass(process: *mut c_void, class: u32) -> i32;
        fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
    }

    // SAFETY: matches RtlGetVersion's documented prototype (wdm.h), exported by ntdll.dll: NTSTATUS (i32) and a
    // pointer to RTL_OSVERSIONINFOW.
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfoW) -> i32;
    }

    pub fn total_memory() -> io::Result<u64> {
        let mut m = MemoryStatusEx {
            length: size_of::<MemoryStatusEx>() as u32,
            memory_load: 0,
            total_phys: 0,
            avail_phys: 0,
            total_page_file: 0,
            avail_page_file: 0,
            total_virtual: 0,
            avail_virtual: 0,
            avail_extended_virtual: 0,
        };
        // SAFETY: `m` is a valid, writable MEMORYSTATUSEX with `dwLength` set, as the function requires.
        if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(m.total_phys)
    }

    /// Physical and logical cores, from one `RelationProcessorCore` record per core.
    pub fn cores() -> io::Result<(usize, usize)> {
        const RELATION_PROCESSOR_CORE: u32 = 0;
        let mut len = 0u32;
        // SAFETY: a null buffer with length 0 asks for the required length, written to `len`; the call fails with
        // ERROR_INSUFFICIENT_BUFFER, as documented.
        unsafe {
            GetLogicalProcessorInformationEx(
                RELATION_PROCESSOR_CORE,
                std::ptr::null_mut(),
                &mut len,
            )
        };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buf = vec![0u8; len as usize];
        // SAFETY: `buf` is writable for `len` bytes, the length the previous call asked for.
        if unsafe {
            GetLogicalProcessorInformationEx(RELATION_PROCESSOR_CORE, buf.as_mut_ptr(), &mut len)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // Each SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX starts with Relationship (u32) and Size (u32); with
        // RelationProcessorCore there is one per core. Its PROCESSOR_RELATIONSHIP follows at offset 8: Flags (u8),
        // EfficiencyClass (u8), Reserved (20 bytes), GroupCount (u16, offset 30), then GroupCount GROUP_AFFINITY
        // records at offset 32, 16 bytes each, whose first field is the KAFFINITY mask (u64 on 64-bit Windows) of
        // the core's logical processors.
        let (mut at, mut cores, mut logical) = (0usize, 0usize, 0usize);
        let end = len as usize;
        while at + 8 <= end {
            let size =
                u32::from_le_bytes(buf[at + 4..at + 8].try_into().expect("4 bytes")) as usize;
            if size == 0 || at + size > end {
                break;
            }
            cores += 1;
            if size >= 32 {
                let groups =
                    u16::from_le_bytes(buf[at + 30..at + 32].try_into().expect("2 bytes")) as usize;
                for g in 0..groups {
                    let m = at + 32 + 16 * g;
                    if m + 8 > at + size {
                        break;
                    }
                    let mask = u64::from_le_bytes(buf[m..m + 8].try_into().expect("8 bytes"));
                    logical += mask.count_ones() as usize;
                }
            }
            at += size;
        }
        Ok((cores, logical.max(cores)))
    }

    pub fn os_build() -> io::Result<String> {
        let mut v = OsVersionInfoW {
            size: size_of::<OsVersionInfoW>() as u32,
            major: 0,
            minor: 0,
            build: 0,
            platform: 0,
            csd_version: [0; 128],
        };
        // SAFETY: `v` is a valid, writable RTL_OSVERSIONINFOW with its size set, as RtlGetVersion requires.
        let status = unsafe { RtlGetVersion(&mut v) };
        if status != 0 {
            return Err(io::Error::other(format!(
                "RtlGetVersion returned {status:#x}"
            )));
        }
        Ok(format!("Windows {}.{}.{}", v.major, v.minor, v.build))
    }

    pub fn cpu_times() -> io::Result<(u64, u64)> {
        let (mut idle, mut kernel, mut user) = (
            FileTime::default(),
            FileTime::default(),
            FileTime::default(),
        );
        // SAFETY: three valid, writable FILETIMEs.
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // Kernel time includes idle time (GetSystemTimes documentation).
        Ok((idle.get(), kernel.get() + user.get()))
    }

    pub fn raise_priority() -> io::Result<()> {
        const HIGH_PRIORITY_CLASS: u32 = 0x0000_0080;
        const THREAD_PRIORITY_HIGHEST: i32 = 2;
        // SAFETY: the pseudo-handles of the current process and thread are always valid and need no closing.
        let ok = unsafe {
            SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS) != 0
                && SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) != 0
        };
        if ok {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore)] // Miri cannot call the OS.
    fn the_machine_facts_are_plausible() {
        let mem = total_memory().unwrap();
        assert!(mem >= 256 << 20, "{mem} bytes of memory");
        let cores = physical_cores().unwrap();
        let logical = logical_cores().unwrap();
        let usable = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        assert!(
            cores >= 1 && cores <= logical && usable <= logical,
            "{cores} cores, {logical} logical, {usable} usable"
        );
        let os = os_build().unwrap();
        assert!(!os.is_empty());
        let (idle1, total1) = cpu_times().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let (idle2, total2) = cpu_times().unwrap();
        assert!(total2 >= total1 && idle2 >= idle1 && total2 - total1 >= idle2 - idle1);
        // Raising priority may be refused (Linux without CAP_SYS_NICE); either way it must not panic.
        let _ = raise_priority();
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn pinning_the_thread_does_not_change_the_logical_core_count() {
        let before = logical_cores().unwrap();
        let after = std::thread::spawn(move || {
            crate::thread::pin_current_thread(0).unwrap();
            logical_cores().unwrap()
        })
        .join()
        .unwrap();
        assert_eq!(before, after);
    }
}
