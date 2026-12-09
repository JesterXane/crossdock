//! The CPU's own counter, for timing benchmarks (DB 9, JAM-736; proof decision 3).
//!
//! - x86_64: the time-stamp counter, read with `RDTSC` between two `LFENCE`s. Intel's description of `RDTSC`
//!   (Intel 64 and IA-32 Architectures Software Developer's Manual, Vol. 2B) says `RDTSC` is not serializing, that
//!   an `LFENCE` immediately before it keeps it from running before earlier instructions complete, and one
//!   immediately after keeps later instructions from starting before it. The counter is usable for timing only if
//!   it is *invariant* (constant rate in every power state): CPUID leaf `8000_0007h`, EDX bit 8 (same manual,
//!   Vol. 3B, "Invariant TSC").
//! - aarch64: the generic timer's virtual count, `CNTVCT_EL0`, read after an `ISB` so it is not read early, and its
//!   frequency `CNTFRQ_EL0` (Arm Architecture Reference Manual for A-profile, "The Generic Timer"). The system
//!   counter runs at a fixed frequency by architecture.
//!
//! [`invariant`] says whether the counter may be used; [`read`] reads it. Converting ticks to time is the caller's
//! job (crossdb-bench calibrates against `std::time::Instant`).

/// Why the counter can't be used for timing on this machine, or `Ok` if it can.
pub fn invariant() -> Result<(), &'static str> {
    imp::invariant()
}

/// The counter's current value. Only meaningful when [`invariant`] is `Ok`; ticks are comparable only on one CPU
/// unless the platform keeps the counters in step (pin the thread when timing).
#[inline(always)]
pub fn read() -> u64 {
    imp::read()
}

/// The counter's frequency in ticks per second, when the hardware states it (aarch64 `CNTFRQ_EL0`); `None` on
/// x86_64, where the time-stamp counter's rate must be measured.
pub fn stated_frequency() -> Option<u64> {
    imp::stated_frequency()
}

#[cfg(target_arch = "x86_64")]
mod imp {
    use core::arch::x86_64::{__cpuid, _mm_lfence, _rdtsc};

    pub fn invariant() -> Result<(), &'static str> {
        // Leaf 0x8000_0000 reports the highest extended leaf; 0x8000_0007 is queried only when it exists.
        let max_extended = __cpuid(0x8000_0000).eax;
        if max_extended < 0x8000_0007 {
            return Err(
                "CPUID has no leaf 8000_0007h, so the time-stamp counter's invariance is unknown",
            );
        }
        let edx = __cpuid(0x8000_0007).edx;
        if edx & (1 << 8) == 0 {
            return Err(
                "the time-stamp counter is not invariant (CPUID 8000_0007h EDX bit 8 is clear)",
            );
        }
        Ok(())
    }

    #[inline(always)]
    pub fn read() -> u64 {
        // SAFETY: LFENCE (SSE2) and RDTSC are part of the x86_64 baseline; neither reads or writes memory the
        // program owns. RDTSC faults only if CR4.TSD is set, which user-mode Windows and Linux do not do.
        unsafe {
            _mm_lfence();
            let t = _rdtsc();
            _mm_lfence();
            t
        }
    }

    pub fn stated_frequency() -> Option<u64> {
        None
    }
}

#[cfg(target_arch = "aarch64")]
mod imp {
    use core::arch::asm;

    pub fn invariant() -> Result<(), &'static str> {
        if stated_frequency().is_some_and(|f| f > 0) {
            Ok(())
        } else {
            Err("CNTFRQ_EL0 is zero, so the generic timer's frequency is unknown")
        }
    }

    #[inline(always)]
    pub fn read() -> u64 {
        let t: u64;
        // SAFETY: EL0 reads of CNTVCT_EL0 are enabled by Linux (CNTKCTL_EL1.EL0VCTEN), which glibc's and the vDSO's
        // clock_gettime rely on; ISB and MRS touch no memory and no flags.
        unsafe {
            asm!("isb", "mrs {t}, cntvct_el0", t = out(reg) t, options(nomem, nostack, preserves_flags))
        };
        t
    }

    pub fn stated_frequency() -> Option<u64> {
        let f: u64;
        // SAFETY: CNTFRQ_EL0 is readable at EL0 under the same Linux setting; MRS touches no memory and no flags.
        unsafe {
            asm!("mrs {f}, cntfrq_el0", f = out(reg) f, options(nomem, nostack, preserves_flags))
        };
        Some(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore)] // Miri cannot run RDTSC, CPUID or inline assembly.
    fn the_counter_never_goes_back_on_one_thread() {
        crate::thread::pin_current_thread(0).ok();
        let mut last = read();
        for _ in 0..100_000 {
            let t = read();
            assert!(t >= last, "{t} after {last}");
            last = t;
        }
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn the_counter_advances_with_time() {
        let a = read();
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(read() > a);
        // Whether it may be used is reported either way; virtual machines may hide the invariance bit.
        let _ = invariant();
        #[cfg(target_arch = "aarch64")]
        assert!(stated_frequency().is_some_and(|f| f > 0));
        #[cfg(target_arch = "x86_64")]
        assert_eq!(stated_frequency(), None);
    }
}
