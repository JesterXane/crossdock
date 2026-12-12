//! A level-triggered operating-system signal: an object that is signalled while some condition holds, so a caller
//! can wait for it in its own event loop (DB 27's completion-queue wait handle, wiki CrossDB-C-ABI, "The completion
//! queue").
//!
//! - Linux: an `eventfd`, readable while its counter is above zero ([eventfd(2)](https://man7.org/linux/man-pages/man2/eventfd.2.html)).
//!   [`Signal::set`] adds 1 once; [`Signal::reset`] reads the counter back to zero.
//! - Windows: a manual-reset event, set by `SetEvent` and cleared by `ResetEvent`
//!   ([CreateEventW](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-createeventw),
//!   [SetEvent](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-setevent),
//!   [ResetEvent](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-resetevent)).
//!
//! The signal does not remember whether it is set: the owner tracks that, under its own lock, and calls `set` only
//! on a change from clear to set and `reset` only on a change from set to clear. Calls are then never redundant, and
//! on Linux `reset` never blocks.

use std::io;

/// A level-triggered signal owned by one queue.
pub struct Signal {
    #[cfg(target_os = "linux")]
    fd: crate::uring::EventFd,
    #[cfg(windows)]
    event: std::os::windows::io::OwnedHandle,
}

impl Signal {
    /// A new, clear signal.
    pub fn new() -> io::Result<Signal> {
        #[cfg(target_os = "linux")]
        {
            Ok(Signal {
                fd: crate::uring::EventFd::new()?,
            })
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::FromRawHandle;
            // SAFETY: null attributes and name are allowed; a manual-reset (1), initially clear (0) event.
            let raw = unsafe {
                crate::windows::CreateEventW(std::ptr::null_mut(), 1, 0, std::ptr::null())
            };
            if raw.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Signal {
                // SAFETY: `CreateEventW` just returned this valid handle, owned by nobody else.
                event: unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(raw) },
            })
        }
    }

    /// Signals: the object becomes readable (Linux) or set (Windows). Call only when the signal is clear.
    pub fn set(&self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            self.fd.notify()
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: the handle is a valid event this signal owns.
            if unsafe { crate::windows::SetEvent(self.event.as_raw_handle()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }

    /// Clears the signal. Call only when it is set (on Linux the read would otherwise block).
    pub fn reset(&self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            self.fd.read_blocking().map(|_| ())
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: the handle is a valid event this signal owns.
            if unsafe { crate::windows::ResetEvent(self.event.as_raw_handle()) } == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }

    /// The raw object for the caller's event loop: the eventfd descriptor on Linux, the event `HANDLE` on Windows,
    /// widened to 64 bits.
    pub fn raw(&self) -> u64 {
        #[cfg(target_os = "linux")]
        {
            self.fd.raw() as u64
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            self.event.as_raw_handle() as usize as u64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether the signal is set now, without changing it: `poll` with a zero timeout on Linux,
    /// `WaitForSingleObject` with a zero timeout on Windows.
    fn is_set(s: &Signal) -> bool {
        #[cfg(target_os = "linux")]
        {
            let mut entries = [crate::isolation::PollEntry {
                fd: s.raw() as i32,
                events: crate::isolation::POLL_IN,
                revents: 0,
            }];
            crate::isolation::poll(&mut entries, 0).expect("poll") == 1
        }
        #[cfg(windows)]
        {
            crate::windows::wait_signalled(s.raw() as usize as crate::windows::Handle, 0)
                .expect("wait")
        }
    }

    #[test]
    fn set_and_reset_follow_the_level() {
        let s = Signal::new().expect("signal");
        assert!(!is_set(&s));
        s.set().expect("set");
        assert!(is_set(&s));
        assert!(is_set(&s), "reading the state does not clear it");
        s.reset().expect("reset");
        assert!(!is_set(&s));
        s.set().expect("set again");
        assert!(is_set(&s));
    }
}
