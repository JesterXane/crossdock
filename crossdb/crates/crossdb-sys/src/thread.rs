//! Pinning threads to CPUs (DB 3, JAM-730), for the thread-per-core runtime: each core's thread runs on one
//! logical processor, so its caches stay warm and the OS does not move it.
//!
//! Linux: `sched_setaffinity(0, ...)` with a `cpu_set_t` of 1024 bits (`man 2 sched_setaffinity`; glibc's
//! `cpu_set_t` is 128 bytes). Windows: `SetThreadAffinityMask(GetCurrentThread(), 1 << cpu)`, which covers the 64
//! logical processors of the thread's processor group.

use std::io;

/// The logical processors this process may run on, as `std` reports them.
pub fn available_cpus() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// Pins the calling thread to logical processor `cpu`.
pub fn pin_current_thread(cpu: usize) -> io::Result<()> {
    crate::os::pin_current_thread(cpu)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "calls the OS")]
    fn a_thread_can_be_pinned_to_cpu_0_and_not_to_a_missing_one() {
        std::thread::spawn(|| {
            pin_current_thread(0).unwrap();
            assert!(pin_current_thread(4096).is_err());
        })
        .join()
        .unwrap();
        assert!(available_cpus() >= 1);
    }
}
