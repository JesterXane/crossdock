//! Sleeping and waking, the same for every design.
//!
//! Both sides sleep with `std::thread::park` and are woken with `Thread::unpark`. The standard library implements
//! these with a futex on Linux and `WaitOnAddress` on Windows (its `sys` parker), and an `unpark` that comes before
//! the `park` is not lost: the thread's token makes the next `park` return at once (`std::thread::park` docs). So
//! every design pays the same price to sleep and wake, and the measured differences come from the transports.
//!
//! Who sleeps is announced through a flag the other side reads after publishing its own work, with a sequentially
//! consistent fence on each side between the write and the read (the Dekker pattern): at least one side sees the
//! other's write, so a sleeper is never left asleep with work pending. The flags live in each transport's memory,
//! because the ring designs share them with the .NET caller.

use std::sync::{Mutex, OnceLock};
use std::thread::{self, Thread};

/// The two threads a transport may need to wake.
#[derive(Default)]
pub struct Wake {
    engine: OnceLock<Thread>,
    caller: Mutex<Option<Thread>>,
}

impl Wake {
    /// Called on the engine thread before it starts (`EngineSide::on_start`).
    pub fn set_engine_current(&self) {
        let _ = self.engine.set(thread::current());
    }

    /// The doorbell: wakes the engine if it is parked (harmless if it is not).
    pub fn wake_engine(&self) {
        if let Some(t) = self.engine.get() {
            t.unpark();
        }
    }

    /// Records the calling thread as the caller to wake. Called before the caller announces it is waiting.
    pub fn set_caller_current(&self) {
        let me = thread::current();
        let mut slot = self.caller.lock().unwrap_or_else(|p| p.into_inner());
        if slot.as_ref().map(Thread::id) != Some(me.id()) {
            *slot = Some(me);
        }
    }

    /// Wakes the waiting caller, if one is recorded.
    pub fn wake_caller(&self) {
        let slot = self.caller.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(t) = slot.as_ref() {
            t.unpark();
        }
    }
}
