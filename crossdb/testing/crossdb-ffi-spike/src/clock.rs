//! The per-operation stamp the .NET benchmark takes (user decision, 2026-12-09): the CPU's own counter, because .NET's
//! `Stopwatch` ticks at 10 MHz on Windows (100 ns per tick), coarser than the differences the spike must resolve.
//!
//! - x86_64: `RDTSC`, the time-stamp counter. On processors with an invariant TSC (CPUID leaf 0x8000_0007, EDX bit 8)
//!   it runs at a constant rate in every power state and is synchronized across cores (Intel 64 and IA-32
//!   Architectures Software Developer's Manual, volume 3B, section 18.17 "Time-Stamp Counter").
//! - aarch64: `CNTVCT_EL0`, the virtual count of the generic timer, a constant-rate system counter (Arm Architecture
//!   Reference Manual for A-profile, chapter D11 "The Generic Timer").
//! - Elsewhere: nanoseconds from `std::time::Instant`.
//!
//! The counter's rate is not read from the CPU: the benchmark calibrates it against `Stopwatch` over each run.

/// The counter's current value.
#[inline]
pub fn ticks() -> u64 {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    {
        // SAFETY: RDTSC reads a counter and has no memory effects; every x86_64 processor implements it.
        unsafe { core::arch::x86_64::_rdtsc() }
    }
    #[cfg(all(target_arch = "aarch64", not(miri)))]
    {
        let v: u64;
        // SAFETY: reading CNTVCT_EL0 has no side effects; EL0 access is enabled by Linux and Windows on aarch64.
        unsafe {
            core::arch::asm!("mrs {}, cntvct_el0", out(reg) v, options(nomem, nostack, preserves_flags))
        };
        v
    }
    #[cfg(any(miri, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
    {
        use std::sync::OnceLock;
        use std::time::Instant;
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }
}

/// Whether the counter runs at a constant rate across power states and cores: the invariant-TSC bit on x86_64;
/// always true for the generic timer and the `Instant` fallback.
pub fn invariant() -> bool {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    {
        let max = core::arch::x86_64::__cpuid(0x8000_0000).eax;
        max >= 0x8000_0007 && core::arch::x86_64::__cpuid(0x8000_0007).edx & (1 << 8) != 0
    }
    #[cfg(not(all(target_arch = "x86_64", not(miri))))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_counter_moves_forward() {
        let a = ticks();
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert!(ticks() > a);
        let _ = invariant();
    }
}
