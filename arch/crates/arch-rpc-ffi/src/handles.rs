//! The two handle types (wiki ARCH-RPC-FFI-Format, "Handles and threads").
//!
//! - A host handle ([`archrpc_host`]) is shared by any number of threads: its state is behind locks and atomics.
//!   One thread at a time may drain its queue: `queue_in_use` is that flag.
//! - A call handle ([`archrpc_call`]) is used by one thread at a time: `in_use` is its flag. Its state on the
//!   runtime's side is a separate, shared [`CallShared`].

#![allow(non_camel_case_types)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::host::{CallShared, Shared};

/// A host: one service on its own runtime thread, and its completion queue.
pub struct archrpc_host {
    pub(crate) shared: Arc<Shared>,
    pub(crate) thread: Mutex<Option<JoinHandle<()>>>,
    pub(crate) queue_in_use: AtomicBool,
}

/// One call.
pub struct archrpc_call {
    pub(crate) shared: Arc<Shared>,
    pub(crate) call: Arc<CallShared>,
    pub(crate) in_use: AtomicBool,
    /// Whether the caller has ended its messages. Read and written only under `in_use`.
    pub(crate) closed: AtomicBool,
}

/// An "in use" flag held for the length of one export.
pub(crate) struct InUse<'a>(&'a AtomicBool);

impl<'a> InUse<'a> {
    /// Takes the flag, or `None` when another thread holds it.
    pub(crate) fn take(flag: &'a AtomicBool) -> Option<InUse<'a>> {
        flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| InUse(flag))
    }
}

impl Drop for InUse<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
