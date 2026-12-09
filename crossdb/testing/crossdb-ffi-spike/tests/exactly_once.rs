//! Every design completes every statement exactly once, with the right result, under seeded random delays and
//! out-of-order completion (the engine holds entries and completes them shuffled). The same seeds run under Miri
//! with smaller counts, which checks the shared-memory protocols for data races and undefined behaviour.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use crossdb_ffi_spike::engine::{Engine, EngineConfig};
use crossdb_ffi_spike::ffi;
use crossdb_ffi_spike::inplace::{InPlaceCaller, InPlaceEngine, InPlaceShared};
use crossdb_ffi_spike::mem::{Cqe, FLAG_MORE};
use crossdb_ffi_spike::rings::{RingCaller, RingEngine, RingShared};
use crossdb_ffi_spike::work::{MAX_PAYLOAD, Workload, checksum};

/// Statements per run, and the most statements in flight.
#[cfg(not(miri))]
const STATEMENTS: usize = 20_000;
#[cfg(miri)]
const STATEMENTS: usize = 60;
const ENTRIES: u32 = 64;

trait Caller {
    fn submit(&mut self, tag: u64, payloads: &[&[u8]]) -> bool;
    fn wait(&mut self, out: &mut Vec<Cqe>);
}

impl Caller for RingCaller {
    fn submit(&mut self, tag: u64, payloads: &[&[u8]]) -> bool {
        RingCaller::submit(self, tag, payloads)
    }
    fn wait(&mut self, out: &mut Vec<Cqe>) {
        RingCaller::wait(self, out);
    }
}

impl Caller for InPlaceCaller {
    fn submit(&mut self, tag: u64, payloads: &[&[u8]]) -> bool {
        InPlaceCaller::submit(self, tag, payloads)
    }
    fn wait(&mut self, out: &mut Vec<Cqe>) {
        InPlaceCaller::wait(self, out);
    }
}

/// The proven design, through its C exports.
struct QueueExports(*mut ffi::QueueHandle);

/// Submits through a queue handle's export.
fn q_submit(h: *mut ffi::QueueHandle, tag: u64, payloads: &[&[u8]]) -> bool {
    let lens: Vec<u32> = payloads.iter().map(|p| p.len() as u32).collect();
    let data: Vec<u8> = payloads.concat();
    let rc =
        // SAFETY: a live handle used by this thread only; `lens` and `data` match.
        unsafe { ffi::spike_q_submit(h, tag, data.as_ptr(), lens.as_ptr(), lens.len() as u32) };
    assert!(rc == 0 || rc == ffi::ERR_FULL, "spike_q_submit: {rc}");
    rc == 0
}

impl Caller for QueueExports {
    fn submit(&mut self, tag: u64, payloads: &[&[u8]]) -> bool {
        q_submit(self.0, tag, payloads)
    }
    fn wait(&mut self, out: &mut Vec<Cqe>) {
        let mut buf = [Cqe::default(); 64];
        // SAFETY: a live handle; `buf` holds 64 completions.
        let n = unsafe { ffi::spike_q_wait(self.0, buf.as_mut_ptr(), 64) };
        assert!(n > 0, "spike_q_wait: {n}");
        out.extend_from_slice(&buf[..n as usize]);
    }
}

impl Drop for QueueExports {
    fn drop(&mut self) {
        // SAFETY: the handle is live and not used again.
        unsafe { ffi::spike_q_destroy(self.0) };
    }
}

/// The platform option: completions arrive on the engine thread through a callback into a shared list.
struct Callbacks {
    handle: *mut ffi::QueueHandle,
    inbox: Arc<(Mutex<Vec<Cqe>>, std::sync::Condvar)>,
}

/// The test's completion callback: it pushes the completion into the inbox and wakes the waiter.
///
/// # Safety
///
/// `context` is the inbox `Arc`'s pointer, alive until the handle is destroyed; `c` is valid for this call.
unsafe extern "C" fn on_complete(context: *mut c_void, c: *const Cqe) {
    // SAFETY: `context` is the `Arc`'s pointer, alive until the handle is destroyed; `c` is valid for this call.
    let inbox = unsafe { &*(context as *const (Mutex<Vec<Cqe>>, std::sync::Condvar)) };
    // SAFETY: as above.
    let c = unsafe { *c };
    inbox.0.lock().unwrap().push(c);
    inbox.1.notify_one();
}

impl Caller for Callbacks {
    fn submit(&mut self, tag: u64, payloads: &[&[u8]]) -> bool {
        q_submit(self.handle, tag, payloads)
    }
    fn wait(&mut self, out: &mut Vec<Cqe>) {
        let mut list = self.inbox.0.lock().unwrap();
        while list.is_empty() {
            list = self.inbox.1.wait(list).unwrap();
        }
        out.append(&mut list);
    }
}

impl Drop for Callbacks {
    fn drop(&mut self) {
        // SAFETY: the handle is live and not used again; the engine stops before `inbox` is dropped.
        unsafe { ffi::spike_q_destroy(self.handle) };
    }
}

/// Runs `STATEMENTS` statements in entries of 1 to `max_batch`, keeping at most `ENTRIES` statements in flight, and
/// checks exactly-once completion with the right results.
fn drive(caller: &mut dyn Caller, seed: u64, max_batch: usize) {
    let mut w = Workload::new(seed, MAX_PAYLOAD);
    // tag -> expected results, and which have arrived.
    let mut pending: HashMap<u64, (Vec<u64>, Vec<bool>)> = HashMap::new();
    let mut in_flight = 0usize;
    let mut sent = 0usize;
    let mut done = 0usize;
    let mut tag = 1u64;
    let mut out = Vec::new();
    let mut bufs = vec![[0u8; MAX_PAYLOAD]; max_batch];
    while done < STATEMENTS {
        while sent < STATEMENTS {
            let n = (1 + w.below(max_batch as u64) as usize).min(STATEMENTS - sent);
            if in_flight + n > ENTRIES as usize {
                break;
            }
            let mut lens = Vec::with_capacity(n);
            for b in bufs.iter_mut().take(n) {
                lens.push(w.next_payload(b));
            }
            let payloads: Vec<&[u8]> = bufs.iter().zip(&lens).map(|(b, &l)| &b[..l]).collect();
            let expected: Vec<u64> = payloads.iter().map(|p| checksum(p)).collect();
            if !caller.submit(tag, &payloads) {
                break;
            }
            pending.insert(tag, (expected, vec![false; n]));
            in_flight += n;
            sent += n;
            tag += 1;
        }
        out.clear();
        caller.wait(&mut out);
        for c in &out {
            let (expected, seen) = pending
                .get_mut(&c.tag)
                .unwrap_or_else(|| panic!("a completion for unknown tag {}", c.tag));
            let i = c.index as usize;
            assert!(
                i < expected.len(),
                "index {i} out of range for tag {}",
                c.tag
            );
            assert!(!seen[i], "statement {i} of tag {} completed twice", c.tag);
            assert_eq!(
                c.result, expected[i],
                "wrong result for statement {i} of tag {}",
                c.tag
            );
            assert_eq!(
                c.flags & FLAG_MORE != 0,
                i + 1 < expected.len(),
                "FLAG_MORE on tag {}",
                c.tag
            );
            seen[i] = true;
            in_flight -= 1;
            done += 1;
            if seen.iter().all(|&s| s) {
                pending.remove(&c.tag);
            }
        }
    }
    assert!(
        pending.is_empty(),
        "{} entries never completed",
        pending.len()
    );
}

fn configs(seed: u64) -> [EngineConfig; 3] {
    [
        EngineConfig::PLAIN,
        EngineConfig {
            hold: 8,
            max_delay_ns: 2_000,
            seed,
            ..EngineConfig::PLAIN
        },
        EngineConfig {
            hold: 4,
            max_delay_ns: 500,
            max_spin_ns: 20_000,
            seed: seed ^ 0x9E37_79B9_7F4A_7C15,
            ..EngineConfig::PLAIN
        },
    ]
}

const SEEDS: [u64; 2] = [0x00DD_BA11, 0x00C0_FFEE];

#[test]
fn rings_with_event_wait_and_with_spin_then_park() {
    for seed in SEEDS {
        for cfg in configs(seed) {
            for caller_spin in [0u32, 20_000] {
                for max_batch in [1usize, 8] {
                    let sh = RingShared::new(ENTRIES);
                    let _engine = Engine::start(RingEngine::new(Arc::clone(&sh)), cfg).unwrap();
                    drive(&mut RingCaller::new(sh, caller_spin), seed, max_batch);
                }
            }
        }
    }
}

#[test]
fn in_place_completion() {
    for seed in SEEDS {
        for cfg in configs(seed) {
            for caller_spin in [0u32, 20_000] {
                for max_batch in [1usize, 8] {
                    let sh = InPlaceShared::new(ENTRIES);
                    let _engine = Engine::start(InPlaceEngine::new(Arc::clone(&sh)), cfg).unwrap();
                    drive(&mut InPlaceCaller::new(sh, caller_spin), seed, max_batch);
                }
            }
        }
    }
}

#[test]
fn the_proven_design_through_its_exports() {
    for seed in SEEDS {
        for cfg in configs(seed) {
            for max_batch in [1usize, 8] {
                // SAFETY: `cfg` is a readable config.
                let h = unsafe { ffi::spike_q_create(ENTRIES, &cfg) };
                assert!(!h.is_null());
                drive(&mut QueueExports(h), seed, max_batch);
            }
        }
    }
}

#[test]
fn completion_callbacks_through_their_exports() {
    for seed in SEEDS {
        for cfg in configs(seed) {
            for max_batch in [1usize, 8] {
                let inbox = Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new()));
                let context = Arc::as_ptr(&inbox) as *mut c_void;
                // SAFETY: `on_complete` never unwinds and `context` outlives the handle (`Callbacks` drops the
                // handle before its `inbox`).
                let h = unsafe { ffi::spike_cb_create(ENTRIES, &cfg, Some(on_complete), context) };
                assert!(!h.is_null());
                drive(&mut Callbacks { handle: h, inbox }, seed, max_batch);
            }
        }
    }
}

#[test]
fn bad_arguments_are_refused_not_crashed_on() {
    // SAFETY: null config means the plain config; 3 is not a power of two, so no handle is made.
    assert!(unsafe { ffi::spike_q_create(3, std::ptr::null()) }.is_null());
    // SAFETY: as above.
    assert!(unsafe { ffi::spike_ring_create(1, std::ptr::null()) }.is_null());
    // SAFETY: as above.
    assert!(unsafe { ffi::spike_inplace_create(0, std::ptr::null()) }.is_null());
    // SAFETY: a null handle is refused.
    let rc = unsafe {
        ffi::spike_q_submit(
            std::ptr::null_mut(),
            1,
            std::ptr::null(),
            std::ptr::null(),
            1,
        )
    };
    assert_eq!(rc, ffi::ERR_ARG);
    // SAFETY: null handles are ignored.
    unsafe {
        ffi::spike_q_destroy(std::ptr::null_mut());
        ffi::spike_ring_destroy(std::ptr::null_mut());
        ffi::spike_inplace_destroy(std::ptr::null_mut());
    }
    assert_eq!(ffi::spike_abi_version(), 1);
}

#[test]
fn the_checksum_export_matches_the_engine() {
    let data = b"crossdb";
    // SAFETY: `data` is readable for its length.
    let sum = unsafe { ffi::spike_checksum(data.as_ptr(), data.len() as u32) };
    assert_eq!(sum, checksum(data));
    // SAFETY: a zero length needs no data.
    let empty = unsafe { ffi::spike_checksum(std::ptr::null(), 0) };
    assert_eq!(empty, checksum(&[]));
}
