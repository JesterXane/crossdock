//! Which logical processors share a physical core (simultaneous multithreading), for candidate 4: the caller on the
//! engine core's sibling hardware thread.
//!
//! Linux: `/sys/devices/system/cpu/cpuN/topology/thread_siblings_list` (kernel documentation,
//! `Documentation/admin-guide/cputopology.rst`). Windows: `GetLogicalProcessorInformationEx(RelationProcessorCore)`,
//! one `PROCESSOR_RELATIONSHIP` per physical core, with its `GROUP_AFFINITY` masks, its `LTP_PC_SMT` flag and its
//! `EfficiencyClass` ("SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX" and "PROCESSOR_RELATIONSHIP", learn.microsoft.com).
//! Only processor group 0 is read, the group `crossdb_sys::thread::pin_current_thread` pins within.

/// A logical processor's core. `#[repr(C)]`: returned through `spike_core_info`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CoreInfo {
    /// The other logical processor on the same physical core, or -1 if there is none.
    pub sibling: i32,
    /// Windows' efficiency class (higher is faster; on hybrid Intel parts the performance cores have the highest),
    /// or -1 where the OS does not report one.
    pub efficiency_class: i32,
}

#[cfg(target_os = "linux")]
pub fn core_info(cpu: usize) -> Option<CoreInfo> {
    let path = format!("/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list");
    let text = std::fs::read_to_string(path).ok()?;
    let mut sibling = -1;
    for part in text.trim().split(',') {
        let (lo, hi) = match part.split_once('-') {
            Some((a, b)) => (a.parse::<usize>().ok()?, b.parse::<usize>().ok()?),
            None => {
                let v = part.parse::<usize>().ok()?;
                (v, v)
            }
        };
        for c in lo..=hi {
            if c != cpu {
                sibling = c as i32;
            }
        }
    }
    Some(CoreInfo {
        sibling,
        efficiency_class: -1,
    })
}

#[cfg(windows)]
pub fn core_info(cpu: usize) -> Option<CoreInfo> {
    if cpu >= 64 {
        return None;
    }
    // SAFETY: the declaration matches GetLogicalProcessorInformationEx's documented signature in kernel32.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLogicalProcessorInformationEx(
            relationship: i32,
            buffer: *mut u8,
            length: *mut u32,
        ) -> i32;
    }
    const RELATION_PROCESSOR_CORE: i32 = 0;
    let mut len = 0u32;
    // SAFETY: a null buffer with length 0 asks for the required size; `len` is a live u32.
    unsafe {
        GetLogicalProcessorInformationEx(RELATION_PROCESSOR_CORE, std::ptr::null_mut(), &mut len)
    };
    if len == 0 {
        return None;
    }
    // u64 storage keeps the buffer 8-byte aligned, as the structures' `KAFFINITY` fields require.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` has at least `len` writable bytes and `len` is a live u32.
    let ok = unsafe {
        GetLogicalProcessorInformationEx(RELATION_PROCESSOR_CORE, buf.as_mut_ptr().cast(), &mut len)
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: `buf` holds `len` initialized bytes, viewed as bytes (u8 has no alignment or validity requirement).
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), len as usize) };
    let u16_at = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap_or_default());
    let u64_at = |o: usize| u64::from_le_bytes(bytes[o..o + 8].try_into().unwrap_or_default());
    let want = 1u64 << cpu;
    let mut at = 0usize;
    while at + 8 <= bytes.len() {
        let size = u32_at(at + 4) as usize;
        if size == 0 || at + size > bytes.len() {
            break;
        }
        // PROCESSOR_RELATIONSHIP at +8: Flags (u8), EfficiencyClass (u8), Reserved[20], GroupCount (u16) at +30,
        // then GROUP_AFFINITY[GroupCount] at +32 (aligned to 8), each { Mask: u64, Group: u16, Reserved[3]: u16 }.
        let efficiency = bytes[at + 9];
        let groups = u16_at(at + 8 + 22) as usize;
        for g in 0..groups {
            let ga = at + 8 + 24 + g * 16;
            if ga + 16 > at + size {
                break;
            }
            let (mask, group) = (u64_at(ga), u16_at(ga + 8));
            if group == 0 && mask & want != 0 {
                let others = mask & !want;
                return Some(CoreInfo {
                    sibling: if others == 0 {
                        -1
                    } else {
                        others.trailing_zeros() as i32
                    },
                    efficiency_class: i32::from(efficiency),
                });
            }
        }
        at += size;
    }
    None
}

#[cfg(not(any(target_os = "linux", windows)))]
pub fn core_info(_cpu: usize) -> Option<CoreInfo> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "calls the OS")]
    fn cpu_0_has_a_core_and_siblings_point_back() {
        let info = core_info(0).expect("cpu 0's core");
        if info.sibling >= 0 {
            let back = core_info(info.sibling as usize).expect("the sibling's core");
            assert_eq!(back.sibling, 0);
        }
    }
}
