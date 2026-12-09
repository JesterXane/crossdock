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
//! - [`performance_cores`]: one logical CPU per physical core of the fastest core type, for pinning (JAM-1000).
//! - [`performance_core_cpus`]: every logical CPU of the fastest core type, SMT siblings included (JAM-1000, for
//!   Lane 4's JAM-954 spike).
//!
//! On Linux these read `/proc` and `/sys` and call `setpriority(2)`; on Windows they call `GlobalMemoryStatusEx`,
//! `GetLogicalProcessorInformationEx`, `RtlGetVersion`, `GetSystemTimes`, `SetPriorityClass`,
//! `SetThreadPriority` and `GetThreadGroupAffinity`, declared below as documented by Microsoft.

use std::collections::BTreeMap;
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

/// One logical CPU index per physical core of the fastest core type, without SMT siblings, in ascending order,
/// each in the form [`crate::thread::pin_current_thread`] accepts (JAM-1000, for pinning benchmark threads to
/// their own performance cores). Of each core, the lowest-numbered logical CPU is returned. A machine whose cores
/// are all one type gives one CPU per physical core.
///
/// - **Linux:** the fastest type is, in order of preference, the CPUs in
///   `/sys/bus/event_source/devices/cpu_core/cpus` (hybrid Intel: the performance cores' PMU), else the CPUs with
///   the highest `/sys/devices/system/cpu/cpuN/cpu_capacity` (Arm big.LITTLE and similar), else every online CPU. Cores are (`physical_package_id`, `core_id`) pairs.
/// - **Windows:** the cores with the highest `EfficiencyClass` in `GetLogicalProcessorInformationEx`'s
///   `RelationProcessorCore` records (a higher class is a faster, less efficient core). Only cores in the calling
///   thread's processor group are returned, because `pin_current_thread` names a CPU within that group; a machine
///   with up to 64 logical processors has one group (JAM-1000, decision 1).
pub fn performance_cores() -> io::Result<Vec<usize>> {
    let cpus = imp::cpus()?;
    if cpus.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "the OS described no CPU",
        ));
    }
    Ok(fastest_one_per_core(&cpus))
}

/// Every logical CPU of the fastest core type, SMT siblings included (both hardware threads of each two-thread
/// performance core), in ascending order, each in the form [`crate::thread::pin_current_thread`] accepts
/// (JAM-1000, requested by Lane 4 for the JAM-954 MVCC spike). The fastest type and the Windows processor-group
/// limit are those of [`performance_cores`], which returns one CPU of each of these cores. A machine whose cores are
/// all one type gives every logical CPU (of the calling thread's processor group on Windows).
pub fn performance_core_cpus() -> io::Result<Vec<usize>> {
    let cpus = imp::cpus()?;
    if cpus.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "the OS described no CPU",
        ));
    }
    Ok(fastest_all(&cpus))
}

/// One logical CPU as [`performance_cores`] and [`performance_core_cpus`] see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cpu {
    /// The index `pin_current_thread` takes.
    index: usize,
    /// The physical core it belongs to: (package, core) on Linux, (record number, 0) on Windows.
    core: (u64, u64),
    /// Higher is a faster core type; equal for every CPU of a machine with one core type.
    rank: u64,
}

/// The CPUs whose rank is the highest present.
fn fastest(cpus: &[Cpu]) -> impl Iterator<Item = &Cpu> {
    let best = cpus.iter().map(|c| c.rank).max();
    cpus.iter().filter(move |c| Some(c.rank) == best)
}

/// Every CPU whose rank is the highest present, in ascending order, without duplicates.
fn fastest_all(cpus: &[Cpu]) -> Vec<usize> {
    let mut out: Vec<usize> = fastest(cpus).map(|c| c.index).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The lowest-numbered CPU of each core whose rank is the highest present, in ascending order.
fn fastest_one_per_core(cpus: &[Cpu]) -> Vec<usize> {
    let mut first: BTreeMap<(u64, u64), usize> = BTreeMap::new();
    for c in fastest(cpus) {
        first
            .entry(c.core)
            .and_modify(|i| *i = (*i).min(c.index))
            .or_insert(c.index);
    }
    let mut out: Vec<usize> = first.into_values().collect();
    out.sort_unstable();
    out
}

/// Parses a Linux CPU list such as `0-11,16,18-19` (the kernel's `cpulist` format, used by
/// `/sys/bus/event_source/devices/cpu_core/cpus` and `/sys/devices/system/cpu/online`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_cpu_list(s: &str) -> io::Result<Vec<usize>> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, format!("not a CPU list: {s:?}"));
    let mut out = Vec::new();
    for part in s.trim().split(',').filter(|p| !p.is_empty()) {
        let (lo, hi) = match part.split_once('-') {
            Some((a, b)) => (
                a.parse::<usize>().map_err(|_| bad())?,
                b.parse::<usize>().map_err(|_| bad())?,
            ),
            None => {
                let v = part.parse::<usize>().map_err(|_| bad())?;
                (v, v)
            }
        };
        if lo > hi || hi - lo > 1 << 16 {
            return Err(bad());
        }
        out.extend(lo..=hi);
    }
    Ok(out)
}

/// One `RelationProcessorCore` record of `GetLogicalProcessorInformationEx`: its `EfficiencyClass` and its
/// (group, mask) pairs.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
struct CoreRecord {
    efficiency: u8,
    groups: Vec<(u16, u64)>,
}

/// Parses the buffer `GetLogicalProcessorInformationEx(RelationProcessorCore)` fills. Each
/// SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX starts with Relationship (u32) and Size (u32); with
/// RelationProcessorCore there is one per core. Its PROCESSOR_RELATIONSHIP follows at offset 8: Flags (u8),
/// EfficiencyClass (u8, offset 9), RelativePerformance (u16), RelativeEfficiency (u16), Reserved (16 bytes),
/// GroupCount (u16, offset 30; always 1 for a core), then GroupCount GROUP_AFFINITY records at offset 32, 16 bytes each: the KAFFINITY mask (u64 on 64-bit Windows), then the group
/// number (u16, offset 8). Parsing stops at a truncated or zero-size record.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_core_records(buf: &[u8]) -> Vec<CoreRecord> {
    let u16_at = |i: usize| u16::from_le_bytes([buf[i], buf[i + 1]]);
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 8 <= buf.len() {
        let size = u32::from_le_bytes(buf[at + 4..at + 8].try_into().expect("4 bytes")) as usize;
        if size == 0 || at + size > buf.len() {
            break;
        }
        let mut record = CoreRecord {
            efficiency: if size > 9 { buf[at + 9] } else { 0 },
            groups: Vec::new(),
        };
        if size >= 32 {
            for g in 0..u16_at(at + 30) as usize {
                let m = at + 32 + 16 * g;
                if m + 16 > at + size {
                    break;
                }
                let mask = u64::from_le_bytes(buf[m..m + 8].try_into().expect("8 bytes"));
                record.groups.push((u16_at(m + 8), mask));
            }
        }
        out.push(record);
        at += size;
    }
    out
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

    /// Every online CPU (`cpuN` with a `topology` directory), with its (package, core) and its rank: membership of
    /// `/sys/bus/event_source/devices/cpu_core/cpus` on hybrid Intel, else `cpu_capacity`, else 0 for all.
    pub fn cpus() -> io::Result<Vec<super::Cpu>> {
        let root = std::path::Path::new("/sys/devices/system/cpu");
        let p_cores: Option<BTreeSet<usize>> =
            std::fs::read_to_string("/sys/bus/event_source/devices/cpu_core/cpus")
                .ok()
                .map(|s| super::parse_cpu_list(&s))
                .transpose()?
                .map(|v| v.into_iter().collect());
        let mut out = Vec::new();
        let mut capacities = true;
        for entry in std::fs::read_dir(root)? {
            let path = entry?.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let Some(index) = name
                .strip_prefix("cpu")
                .and_then(|n| n.parse::<usize>().ok())
            else {
                continue;
            };
            let read = |f: &str| -> Option<u64> {
                std::fs::read_to_string(path.join(f))
                    .ok()?
                    .trim()
                    .parse()
                    .ok()
            };
            let (Some(pkg), Some(core)) = (
                read("topology/physical_package_id"),
                read("topology/core_id"),
            ) else {
                continue;
            };
            let capacity = read("cpu_capacity");
            capacities &= capacity.is_some();
            let rank = match &p_cores {
                Some(set) => u64::from(set.contains(&index)),
                None => capacity.unwrap_or(0),
            };
            out.push(super::Cpu {
                index,
                core: (pkg, core),
                rank,
            });
        }
        // `cpu_capacity` counts only when every online CPU has one; otherwise all CPUs are one type.
        if p_cores.is_none() && !capacities {
            for c in &mut out {
                c.rank = 0;
            }
        }
        Ok(out)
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

    /// GROUP_AFFINITY (winnt.h): KAFFINITY Mask, WORD Group, WORD Reserved[3].
    #[repr(C)]
    struct GroupAffinity {
        mask: usize,
        group: u16,
        reserved: [u16; 3],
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
    // GetCurrentThread, SetPriorityClass and SetThreadPriority (processthreadsapi.h), GetThreadGroupAffinity
    // (processtopologyapi.h, a PGROUP_AFFINITY out-parameter), all in kernel32.dll; and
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
        fn GetThreadGroupAffinity(thread: *mut c_void, affinity: *mut GroupAffinity) -> i32;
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

    /// The buffer `GetLogicalProcessorInformationEx(RelationProcessorCore)` fills: one record per core.
    fn core_buffer() -> io::Result<Vec<u8>> {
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
        // The second call writes the length it filled; parse only that, as before JAM-1000.
        buf.truncate(len as usize);
        Ok(buf)
    }

    /// Physical and logical cores, from one `RelationProcessorCore` record per core.
    pub fn cores() -> io::Result<(usize, usize)> {
        let records = super::parse_core_records(&core_buffer()?);
        let cores = records.len();
        let logical: usize = records
            .iter()
            .flat_map(|r| &r.groups)
            .map(|&(_, mask)| mask.count_ones() as usize)
            .sum();
        Ok((cores, logical.max(cores)))
    }

    /// Every logical CPU in the calling thread's processor group, ranked by its core's `EfficiencyClass`.
    pub fn cpus() -> io::Result<Vec<super::Cpu>> {
        let mut own = GroupAffinity {
            mask: 0,
            group: 0,
            reserved: [0; 3],
        };
        // SAFETY: the pseudo-handle of the current thread is always valid; `own` is a writable GROUP_AFFINITY.
        if unsafe { GetThreadGroupAffinity(GetCurrentThread(), &mut own) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut out = Vec::new();
        for (n, r) in super::parse_core_records(&core_buffer()?)
            .iter()
            .enumerate()
        {
            for &(group, mask) in &r.groups {
                if group != own.group {
                    continue;
                }
                for bit in 0..64 {
                    if mask & (1 << bit) != 0 {
                        out.push(super::Cpu {
                            index: bit,
                            core: (n as u64, 0),
                            rank: u64::from(r.efficiency),
                        });
                    }
                }
            }
        }
        Ok(out)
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

    fn cpu(index: usize, core: u64, rank: u64) -> Cpu {
        Cpu {
            index,
            core: (0, core),
            rank,
        }
    }

    /// A synthetic hybrid machine with three core types: 6 two-thread performance cores (CPUs 0-11, rank 2), 8
    /// efficient cores (12-19, rank 1) and 2 low-power cores (20-21, rank 0), listed out of order.
    fn hybrid() -> Vec<Cpu> {
        let mut cpus = Vec::new();
        for c in 0..6 {
            cpus.push(cpu(2 * c + 1, c as u64, 2));
            cpus.push(cpu(2 * c, c as u64, 2));
        }
        cpus.extend((12..20).map(|i| cpu(i, i as u64, 1)));
        cpus.extend((20..22).map(|i| cpu(i, i as u64, 0)));
        cpus.reverse();
        cpus
    }

    #[test]
    fn the_fastest_type_gives_one_cpu_per_core() {
        let cpus = hybrid();
        assert_eq!(fastest_one_per_core(&cpus), vec![0, 2, 4, 6, 8, 10]);
        // One core type: one CPU per core, the lower sibling.
        let flat: Vec<Cpu> = (0..8).map(|i| cpu(i, (i % 4) as u64, 0)).collect();
        assert_eq!(fastest_one_per_core(&flat), vec![0, 1, 2, 3]);
        assert!(fastest_one_per_core(&[]).is_empty());
        // The same core_id in two packages is two cores.
        let two = [
            Cpu {
                index: 0,
                core: (0, 0),
                rank: 0,
            },
            Cpu {
                index: 1,
                core: (1, 0),
                rank: 0,
            },
        ];
        assert_eq!(fastest_one_per_core(&two), vec![0, 1]);
    }

    #[test]
    fn the_fastest_type_gives_every_cpu_of_its_cores() {
        // The same hybrid machine: both siblings of each performance core, and no efficient or low-power CPU.
        let cpus = hybrid();
        assert_eq!(fastest_all(&cpus), (0..12).collect::<Vec<_>>());
        // It is a superset of one CPU per core, and every core contributes.
        let all = fastest_all(&cpus);
        assert!(fastest_one_per_core(&cpus).iter().all(|c| all.contains(c)));
        let mut cores: Vec<_> = cpus
            .iter()
            .filter(|c| all.contains(&c.index))
            .map(|c| c.core)
            .collect();
        cores.sort_unstable();
        cores.dedup();
        assert_eq!(cores.len(), 6);
        // One core type: every CPU, both siblings of each core.
        let flat: Vec<Cpu> = (0..8).map(|i| cpu(i, (i % 4) as u64, 0)).collect();
        assert_eq!(fastest_all(&flat), (0..8).collect::<Vec<_>>());
        assert!(fastest_all(&[]).is_empty());
        // A CPU listed twice appears once.
        assert_eq!(
            fastest_all(&[cpu(3, 0, 1), cpu(3, 0, 1), cpu(1, 0, 1)]),
            vec![1, 3]
        );
    }

    #[test]
    fn cpu_lists_parse_and_bad_ones_are_refused() {
        assert_eq!(
            parse_cpu_list("0-3,8,10-11\n").unwrap(),
            vec![0, 1, 2, 3, 8, 10, 11]
        );
        assert_eq!(parse_cpu_list("5").unwrap(), vec![5]);
        assert!(parse_cpu_list("").unwrap().is_empty());
        for bad in ["3-1", "a", "1-", "0-999999999"] {
            assert!(parse_cpu_list(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn core_records_parse_and_truncation_stops_parsing() {
        // Two records: a 2-thread core of class 1 in group 0 (mask 0b11), and a 1-thread core of class 0 in group
        // 1 (mask 0b100), each 48 bytes (header 8, relationship 24, one GROUP_AFFINITY 16).
        fn record(class: u8, group: u16, mask: u64) -> Vec<u8> {
            let mut r = vec![0u8; 48];
            r[4..8].copy_from_slice(&48u32.to_le_bytes());
            r[9] = class;
            r[30..32].copy_from_slice(&1u16.to_le_bytes());
            r[32..40].copy_from_slice(&mask.to_le_bytes());
            r[40..42].copy_from_slice(&group.to_le_bytes());
            r
        }
        let mut buf = record(1, 0, 0b11);
        buf.extend(record(0, 1, 0b100));
        let want = vec![
            CoreRecord {
                efficiency: 1,
                groups: vec![(0, 0b11)],
            },
            CoreRecord {
                efficiency: 0,
                groups: vec![(1, 0b100)],
            },
        ];
        assert_eq!(parse_core_records(&buf), want);
        assert_eq!(parse_core_records(&buf[..60]), want[..1].to_vec());
        assert!(parse_core_records(&[0u8; 8]).is_empty());
    }

    #[test]
    #[cfg_attr(miri, ignore)] // Miri cannot call the OS.
    fn the_performance_cores_are_distinct_pinnable_cpus() {
        let p = performance_cores().unwrap();
        let cores = physical_cores().unwrap();
        let logical = logical_cores().unwrap();
        assert!(!p.is_empty() && p.len() <= cores, "{p:?} of {cores} cores");
        assert!(p.windows(2).all(|w| w[0] < w[1]), "{p:?}");
        assert!(p.iter().all(|&c| c < logical), "{p:?} of {logical}");
        for &c in &p {
            std::thread::spawn(move || crate::thread::pin_current_thread(c).unwrap())
                .join()
                .unwrap();
        }
        eprintln!("performance cores: {p:?} of {cores} cores, {logical} logical");
    }

    #[test]
    #[cfg_attr(miri, ignore)] // Miri cannot call the OS.
    fn the_performance_core_cpus_are_distinct_pinnable_cpus_of_those_cores() {
        let all = performance_core_cpus().unwrap();
        let one = performance_cores().unwrap();
        let logical = logical_cores().unwrap();
        assert!(
            !all.is_empty() && all.len() <= logical,
            "{all:?} of {logical}"
        );
        assert!(all.windows(2).all(|w| w[0] < w[1]), "{all:?}");
        assert!(all.iter().all(|&c| c < logical), "{all:?} of {logical}");
        // A superset of one CPU per core.
        assert!(
            one.iter().all(|c| all.contains(c)),
            "{one:?} not in {all:?}"
        );
        // Every core in it contributes at least one CPU: its CPUs belong to exactly the cores `performance_cores`
        // names, so their cores are those of `one`.
        let cpus = imp::cpus().unwrap();
        let core_of = |i: usize| cpus.iter().find(|c| c.index == i).map(|c| c.core).unwrap();
        let mut cores: Vec<_> = all.iter().map(|&i| core_of(i)).collect();
        cores.sort_unstable();
        cores.dedup();
        assert_eq!(cores.len(), one.len(), "{all:?} against {one:?}");
        for &c in &all {
            std::thread::spawn(move || crate::thread::pin_current_thread(c).unwrap())
                .join()
                .unwrap();
        }
        eprintln!("performance core CPUs: {all:?} (one per core: {one:?}), {logical} logical");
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
