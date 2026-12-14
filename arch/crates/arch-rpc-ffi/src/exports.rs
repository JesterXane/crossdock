//! The exports of `rpc-ffi/1` (wiki ARCH-RPC-FFI-Format, "Exports"): the crate's unsafe boundary.
//!
//! These functions are not exported symbols themselves: [`crate::export!`] defines the library's `#[no_mangle]`
//! symbols as calls to them, so one crate serves every service. `crate::abi` checks each signature against
//! `archrpc.abi` at compile time.
//!
//! Each export checks its pointers, lengths and struct sizes, takes the handle's in-use flag where the wiki asks for
//! one, runs its body under `catch_unwind` (unwinding out of an `extern "C"` function aborts the process: the Rust
//! Reference, "Behavior considered undefined"), keeps a failure in the host's error record for the calling thread,
//! and returns a status.
//!
//! Every pointer argument is the caller's promise, as in every C library: a non-null pointer points to memory of the
//! documented size, and a handle is one this library returned and has not freed. The library checks for null; it
//! cannot check the rest.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use arch_wire::call::MethodKind;
use arch_wire::meta::{Metadata, Priority, context_string_text, idempotency_key_text};
use crossdb_types::uuid::Uuid;

use crate::abi::*;
use crate::handles::{InUse, archrpc_call, archrpc_host};
use crate::host::{CallShared, Cmd, Item, Shared, Start, start};

// ------------------------------------------------------------------------------------------------------- helpers

/// An export's failure: its status and the message for the error record.
type Fail = (i32, String);
type Outcome = Result<i32, Fail>;

fn invalid(m: impl Into<String>) -> Fail {
    (ARCHRPC_INVALID_ARGUMENT, m.into())
}

/// The operating system refused a resource the export needs (decision 32): a thread, an event, a timer.
fn os_error(m: impl Into<String>) -> Fail {
    (ARCHRPC_ERROR, m.into())
}

fn misuse(m: impl Into<String>) -> Fail {
    (ARCHRPC_MISUSE, m.into())
}

const PANICKED: &str = "the library panicked during this export; the host is now poisoned";
const POISONED: &str = "the host is poisoned by an earlier panic";

thread_local! {
    /// The calling thread's last `archrpc_open` failure, which `archrpc_host_error(NULL, …)` reads: there is no host
    /// to keep it in.
    static OPEN_ERROR: RefCell<Option<Fail>> = const { RefCell::new(None) };
}

/// Runs an export's body on `shared`: clears this thread's error record, refuses a poisoned host unless
/// `allow_poisoned`, catches a panic (which poisons the host) and keeps a failure in the error record.
fn on_host(shared: &Shared, allow_poisoned: bool, body: impl FnOnce() -> Outcome) -> i32 {
    let run = catch_unwind(AssertUnwindSafe(|| {
        shared.clear_error();
        if !allow_poisoned && shared.is_poisoned() {
            return Err((ARCHRPC_POISONED, POISONED.to_owned()));
        }
        body()
    }));
    match run {
        Ok(Ok(status)) => status,
        Ok(Err((status, message))) => {
            let _ = catch_unwind(AssertUnwindSafe(|| shared.set_error(status, message)));
            status
        }
        Err(_) => {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                shared.poison();
                shared.set_error(ARCHRPC_PANIC, PANICKED.to_owned());
            }));
            ARCHRPC_PANIC
        }
    }
}

/// Runs an export's body on a host handle.
///
/// # Safety
///
/// `host` is null or a live host handle.
unsafe fn host_call(
    host: *mut archrpc_host,
    allow_poisoned: bool,
    body: impl FnOnce(&archrpc_host) -> Outcome,
) -> i32 {
    if host.is_null() {
        return ARCHRPC_INVALID_ARGUMENT;
    }
    // SAFETY: non-null (checked), and live by the caller's contract. Hosts are shared between threads: every field
    // is behind a lock or an atomic.
    let h = unsafe { &*host };
    on_host(&h.shared, allow_poisoned, || body(h))
}

/// Runs an export's body that drains the host's queue, holding the queue's in-use flag.
///
/// # Safety
///
/// As [`host_call`].
unsafe fn drain_call(host: *mut archrpc_host, body: impl FnOnce(&archrpc_host) -> Outcome) -> i32 {
    // SAFETY: the caller's contract, passed on.
    unsafe {
        host_call(host, true, |h| {
            let Some(_in_use) = InUse::take(&h.queue_in_use) else {
                return Err(misuse("another thread is draining this host's queue"));
            };
            body(h)
        })
    }
}

/// Runs an export's body on a call handle, holding its in-use flag.
///
/// # Safety
///
/// `call` is null or a live call handle.
unsafe fn call_call(
    call: *mut archrpc_call,
    allow_poisoned: bool,
    body: impl FnOnce(&archrpc_call) -> Outcome,
) -> i32 {
    if call.is_null() {
        return ARCHRPC_INVALID_ARGUMENT;
    }
    // SAFETY: non-null (checked), and live by the caller's contract. The in-use flag below keeps a second thread out
    // of the fields that are not atomics or behind a lock.
    let c = unsafe { &*call };
    on_host(&c.shared, allow_poisoned, || {
        let Some(_in_use) = InUse::take(&c.in_use) else {
            return Err(misuse("another thread is using this call"));
        };
        body(c)
    })
}

/// The caller's bytes.
///
/// # Safety
///
/// A non-null `ptr` points to `len` readable bytes that stay unchanged during the call.
unsafe fn bytes<'a>(ptr: *const u8, len: u64, what: &str) -> Result<&'a [u8], Fail> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(invalid(format!("{what} is null but its length is {len}")));
    }
    let len = usize::try_from(len)
        .ok()
        .filter(|&l| l <= isize::MAX as usize)
        .ok_or_else(|| invalid(format!("{what}'s length {len} is too large")))?;
    // SAFETY: the caller's contract above; the length fits in isize (checked).
    Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// The caller's UTF-8 text.
///
/// # Safety
///
/// As [`bytes`].
unsafe fn utf8<'a>(ptr: *const u8, len: u64, what: &str) -> Result<&'a str, Fail> {
    // SAFETY: the caller's contract, passed on.
    let b = unsafe { bytes(ptr, len, what) }?;
    std::str::from_utf8(b).map_err(|e| invalid(format!("{what} is not valid UTF-8: {e}")))
}

/// The caller's optional field: `None` for null with length 0.
///
/// # Safety
///
/// As [`bytes`].
unsafe fn field<'a>(ptr: *const u8, len: u64, what: &str) -> Result<Option<&'a [u8]>, Fail> {
    if ptr.is_null() && len == 0 {
        return Ok(None);
    }
    // SAFETY: the caller's contract, passed on.
    unsafe { bytes(ptr, len, what) }.map(Some)
}

/// Reads a caller's input struct that starts with a `uint32_t size`. `None` for a null pointer.
///
/// # Safety
///
/// A non-null `ptr` points to at least `size` readable bytes, where `size` is the struct's first field.
unsafe fn input<T: Copy>(ptr: *const T, what: &str) -> Result<Option<T>, Fail> {
    if ptr.is_null() {
        return Ok(None);
    }
    // SAFETY: every input struct starts with a u32 `size`, readable by the caller's contract; any alignment is
    // tolerated.
    let size = unsafe { ptr.cast::<u32>().read_unaligned() };
    if (size as usize) < size_of::<T>() {
        return Err(invalid(format!(
            "{what}.size is {size}, smaller than the {} bytes of its version 1.0",
            size_of::<T>()
        )));
    }
    // SAFETY: the caller's struct is at least `size_of::<T>()` bytes (checked above); fields past it, from a later
    // minor version, are ignored.
    Ok(Some(unsafe { ptr.read_unaligned() }))
}

/// Writes an out parameter.
///
/// # Safety
///
/// `out` is non-null (callers check) and points to writable memory for a `T`.
unsafe fn write<T>(out: *mut T, value: T) {
    // SAFETY: the caller's contract above; any alignment is tolerated.
    unsafe { out.write_unaligned(value) }
}

/// A pointer to `b`, or null when it is empty.
fn ptr_of(b: &[u8]) -> *const u8 {
    if b.is_empty() {
        std::ptr::null()
    } else {
        b.as_ptr()
    }
}

// ------------------------------------------------------------------------------------------------------ the host

/// The library's ABI version, `(major << 16) | minor`.
pub extern "C" fn archrpc_abi_version() -> u32 {
    (u32::from(ARCHRPC_ABI_MAJOR) << 16) | u32::from(ARCHRPC_ABI_MINOR)
}

fn open(options: Option<archrpc_open_options>) -> Result<Box<archrpc_host>, Fail> {
    let o = options.ok_or_else(|| invalid("options is null"))?;
    if o.reserved != 0 {
        return Err(invalid("options.reserved is not zero"));
    }
    if o.abi_major != ARCHRPC_ABI_MAJOR || o.abi_minor > ARCHRPC_ABI_MINOR {
        return Err((
            ARCHRPC_VERSION_MISMATCH,
            format!(
                "this library is RPC FFI {ARCHRPC_ABI_MAJOR}.{ARCHRPC_ABI_MINOR}; the caller was built for {}.{}",
                o.abi_major, o.abi_minor
            ),
        ));
    }
    if o.threads > 1 {
        return Err(invalid(format!(
            "options.threads is {}: this library runs its service on one thread, so only 0 or 1 is served",
            o.threads
        )));
    }
    let make = crate::factory().ok_or_else(|| {
        misuse("no service is registered: build the library with arch_rpc_ffi::export!")
    })?;
    let shared = Arc::new(
        Shared::new()
            .map_err(|e| os_error(format!("the host's wait handle could not be made: {e}")))?,
    );
    let thread = start(&shared, make).map_err(os_error)?;
    Ok(Box::new(archrpc_host {
        shared,
        thread: std::sync::Mutex::new(Some(thread)),
        queue_in_use: std::sync::atomic::AtomicBool::new(false),
    }))
}

/// Opens a host: starts its runtime thread and makes its service there.
///
/// # Safety
///
/// `options` is null or points to a readable `archrpc_open_options` whose `size` the caller set; `out_host` is null
/// or writable.
pub unsafe extern "C" fn archrpc_open(
    options: *const archrpc_open_options,
    out_host: *mut *mut archrpc_host,
) -> archrpc_status {
    let run = catch_unwind(AssertUnwindSafe(|| -> Result<(), Fail> {
        if out_host.is_null() {
            return Err(invalid("out_host is null"));
        }
        // SAFETY: the export's contract.
        let options = unsafe { input(options, "options") }?;
        let host = open(options)?;
        // SAFETY: non-null (checked) and writable by the contract.
        unsafe { write(out_host, Box::into_raw(host)) };
        Ok(())
    }));
    let (status, record) = match run {
        Ok(Ok(())) => (ARCHRPC_OK, None),
        Ok(Err(f)) => (f.0, Some(f)),
        Err(_) => (
            ARCHRPC_PANIC,
            Some((
                ARCHRPC_PANIC,
                "the library panicked while opening a host".to_owned(),
            )),
        ),
    };
    OPEN_ERROR.with(|e| *e.borrow_mut() = record);
    status
}

/// Closes a host: stops its runtime and frees it. `ARCHRPC_MISUSE` while any of its calls is unreleased.
///
/// # Safety
///
/// `host` is null or a live host handle. On `ARCHRPC_OK` it is freed and must not be used again.
pub unsafe extern "C" fn archrpc_close(host: *mut archrpc_host) -> archrpc_status {
    // SAFETY: the export's contract.
    let status = unsafe {
        host_call(host, true, |h| {
            let Some(_in_use) = InUse::take(&h.queue_in_use) else {
                return Err(misuse("another thread is draining this host's queue"));
            };
            let n = h.shared.in_flight.load(Ordering::SeqCst);
            if n > 0 {
                return Err(misuse(format!("{n} calls of this host are unreleased")));
            }
            h.shared.send(Cmd::Shutdown);
            if let Some(t) = crate::host::lock(&h.thread).take() {
                let _ = t.join();
            }
            Ok(ARCHRPC_OK)
        })
    };
    if status == ARCHRPC_OK {
        // SAFETY: the host came from `Box::into_raw` in `archrpc_open`, its runtime thread has exited, no call
        // refers to it, and the caller gives up the handle.
        drop(unsafe { Box::from_raw(host) });
    }
    status
}

/// The host's error record for the calling thread; with a null host, the thread's last `archrpc_open` failure.
///
/// # Safety
///
/// `host` is null or a live host handle; `out_info` is null or points to a writable `archrpc_error_info` whose
/// `size` the caller set.
pub unsafe extern "C" fn archrpc_host_error(
    host: *mut archrpc_host,
    out_info: *mut archrpc_error_info,
) -> archrpc_status {
    let run = catch_unwind(AssertUnwindSafe(|| {
        if out_info.is_null() {
            return ARCHRPC_INVALID_ARGUMENT;
        }
        // SAFETY: the caller set `size`, the struct's first field.
        let size = unsafe { out_info.cast::<u32>().read_unaligned() };
        if (size as usize) < size_of::<archrpc_error_info>() {
            return ARCHRPC_INVALID_ARGUMENT;
        }
        let (status, message, message_len) = if host.is_null() {
            OPEN_ERROR.with(|e| match &*e.borrow() {
                Some((s, m)) => (*s, ptr_of(m.as_bytes()), m.len() as u64),
                None => (ARCHRPC_OK, std::ptr::null(), 0),
            })
        } else {
            // SAFETY: non-null (checked), and live by the caller's contract.
            let h = unsafe { &*host };
            h.shared
                .error()
                .unwrap_or((ARCHRPC_OK, std::ptr::null(), 0))
        };
        let info = archrpc_error_info {
            size: size_of::<archrpc_error_info>() as u32,
            status,
            message,
            message_len,
        };
        // SAFETY: the caller's struct is at least as large as ours (checked).
        unsafe { write(out_info, info) };
        ARCHRPC_OK
    }));
    run.unwrap_or(ARCHRPC_PANIC)
}

/// The service's methods. Writes up to `capacity` entries and sets `*out_count` to the number of methods, which may
/// be more than `capacity`.
///
/// # Safety
///
/// `host` is null or a live host handle; `methods` is null or holds `capacity` writable entries; `out_count` is null
/// or writable.
pub unsafe extern "C" fn archrpc_methods(
    host: *mut archrpc_host,
    methods: *mut archrpc_method_info,
    capacity: u32,
    out_count: *mut u32,
) -> archrpc_status {
    // SAFETY: the export's contract.
    unsafe {
        host_call(host, false, |h| {
            if out_count.is_null() || (capacity > 0 && methods.is_null()) {
                return Err(invalid(
                    "out_count is null, or methods is null with a capacity above 0",
                ));
            }
            let list = h.shared.methods.get().copied().unwrap_or(&[]);
            for (i, m) in list.iter().take(capacity as usize).enumerate() {
                let info = archrpc_method_info {
                    size: size_of::<archrpc_method_info>() as u32,
                    kind: match m.kind {
                        MethodKind::Unary => ARCHRPC_UNARY,
                        MethodKind::ServerStreaming => ARCHRPC_SERVER_STREAMING,
                        MethodKind::ClientStreaming => ARCHRPC_CLIENT_STREAMING,
                    },
                    path: m.path.as_ptr(),
                    path_len: m.path.len() as u64,
                    command: u32::from(m.command),
                    reserved: 0,
                };
                // SAFETY: `methods` holds `capacity` entries and i < capacity.
                write(methods.add(i), info);
            }
            // SAFETY: non-null (checked).
            write(out_count, list.len() as u32);
            Ok(ARCHRPC_OK)
        })
    }
}

// --------------------------------------------------------------------------------------------------------- calls

/// The call's metadata, read from the options as the HTTP/2 server reads header fields: each value is put in its
/// header form and read back with [`Metadata::read`], so a value that would be dropped there is dropped here.
///
/// # Safety
///
/// Each non-null pointer in `o` points to its length of readable bytes.
unsafe fn metadata(o: &archrpc_call_options) -> Result<Metadata, Fail> {
    let mut fields: Vec<(&'static str, Vec<u8>)> = Vec::new();
    // SAFETY: the caller's contract for `o`'s pointers (and for each block below).
    if let Some(v) = unsafe { field(o.traceparent, o.traceparent_len, "traceparent") }? {
        let text = std::str::from_utf8(v)
            .map_err(|e| invalid(format!("traceparent is not valid UTF-8: {e}")))?;
        fields.push(("traceparent", text.as_bytes().to_vec()));
    }
    // SAFETY: as above.
    if let Some(v) = unsafe { field(o.identity, o.identity_len, "identity") }? {
        fields.push(("crossdock-identity", v.to_vec()));
    }
    // SAFETY: as above.
    if let Some(v) = unsafe { field(o.baggage, o.baggage_len, "baggage") }? {
        let text = std::str::from_utf8(v)
            .map_err(|e| invalid(format!("baggage is not valid UTF-8: {e}")))?;
        fields.push(("baggage", text.as_bytes().to_vec()));
    }
    let strings = [
        ("crossdock-actor", o.actor, o.actor_len, "actor"),
        (
            "crossdock-correlation-id",
            o.correlation_id,
            o.correlation_id_len,
            "correlation_id",
        ),
        ("crossdock-tenant", o.tenant, o.tenant_len, "tenant"),
        ("crossdock-cell", o.cell, o.cell_len, "cell"),
    ];
    for (name, ptr, len, what) in strings {
        if ptr.is_null() && len == 0 {
            continue;
        }
        // SAFETY: as above.
        let v = unsafe { utf8(ptr, len, what) }?;
        // A value the header form can't carry is dropped, as the server drops the field.
        if let Some(text) = context_string_text(v) {
            fields.push((name, text.into_bytes()));
        }
    }
    if o.flags & ARCHRPC_HAS_IDEMPOTENCY_KEY != 0 {
        let text = idempotency_key_text(&Uuid(o.idempotency_key));
        fields.push(("idempotency-key", text.into_bytes()));
    }
    let mut m = Metadata::read(|name| {
        fields
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.as_slice())
    });
    m.priority = Priority {
        urgency: o.priority_urgency,
        incremental: o.priority_incremental == 1,
    };
    Ok(m)
}

/// Starts a call to `path`.
///
/// # Safety
///
/// `host` is null or a live host handle; `path` is null or points to `path_len` readable bytes; `options` is null
/// or points to a readable `archrpc_call_options` whose `size` the caller set, and whose pointers each point to
/// their length of readable bytes; `out_call` is null or writable.
pub unsafe extern "C" fn archrpc_call_start(
    host: *mut archrpc_host,
    path: *const u8,
    path_len: u64,
    options: *const archrpc_call_options,
    out_call: *mut *mut archrpc_call,
) -> archrpc_status {
    let now = Instant::now();
    // SAFETY: the export's contract.
    unsafe {
        host_call(host, false, |h| {
            if out_call.is_null() {
                return Err(invalid("out_call is null"));
            }
            let path = utf8(path, path_len, "path")?.to_owned();
            let o = input(options, "options")?.unwrap_or_else(|| archrpc_call_options {
                size: size_of::<archrpc_call_options>() as u32,
                ..archrpc_call_options::zeroed()
            });
            if o.flags & !(ARCHRPC_HAS_DEADLINE | ARCHRPC_HAS_IDEMPOTENCY_KEY) != 0 {
                return Err(invalid(format!(
                    "options.flags {:#x} has an unknown flag",
                    o.flags
                )));
            }
            if o.reserved != [0; 6] {
                return Err(invalid("options.reserved is not zero"));
            }
            if o.priority_urgency > 7 || o.priority_incremental > 1 {
                return Err(invalid(format!(
                    "options.priority_urgency {} is not 0 to 7, or options.priority_incremental {} is not 0 or 1",
                    o.priority_urgency, o.priority_incremental
                )));
            }
            let metadata = metadata(&o)?;
            let deadline = (o.flags & ARCHRPC_HAS_DEADLINE != 0)
                .then(|| now.checked_add(Duration::from_nanos(o.deadline_ns)))
                .map(|d| d.unwrap_or(now + Duration::from_secs(u32::MAX as u64)));
            let shared = &h.shared;
            if shared
                .in_flight
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                    (n < ARCHRPC_MAX_IN_FLIGHT).then_some(n + 1)
                })
                .is_err()
            {
                return Err((
                    ARCHRPC_QUEUE_FULL,
                    format!("the host already has {ARCHRPC_MAX_IN_FLIGHT} calls unreleased"),
                ));
            }
            let call = Arc::new(CallShared::new(o.tag));
            let handle = Box::into_raw(Box::new(archrpc_call {
                shared: Arc::clone(shared),
                call: Arc::clone(&call),
                in_use: std::sync::atomic::AtomicBool::new(false),
                closed: std::sync::atomic::AtomicBool::new(false),
            }));
            call.handle.store(handle as usize, Ordering::SeqCst);
            shared.add_live(&call);
            shared.send(Cmd::Start(
                call,
                Box::new(Start {
                    path,
                    deadline,
                    metadata,
                }),
            ));
            // SAFETY: non-null (checked) and writable by the contract.
            write(out_call, handle);
            Ok(ARCHRPC_OK)
        })
    }
}

/// Fails with `ARCHRPC_MISUSE` once the caller has closed its side or the call has ended.
fn check_open(c: &archrpc_call) -> Result<(), Fail> {
    if c.closed.load(Ordering::SeqCst) {
        return Err(misuse("the call's messages are already closed"));
    }
    if c.call.has_ended() {
        return Err(misuse("the call has ended"));
    }
    Ok(())
}

/// Sends one message, a cxw record with no length prefix.
///
/// # Safety
///
/// `call` is null or a live call handle; `message` is null or points to `message_len` readable bytes.
pub unsafe extern "C" fn archrpc_call_send(
    call: *mut archrpc_call,
    message: *const u8,
    message_len: u64,
) -> archrpc_status {
    // SAFETY: the export's contract.
    unsafe {
        call_call(call, false, |c| {
            if message_len > ARCHRPC_MAX_MESSAGE_BYTES {
                return Err(invalid(format!(
                    "a message of {message_len} bytes is over the limit of {ARCHRPC_MAX_MESSAGE_BYTES}"
                )));
            }
            let m = bytes(message, message_len, "message")?.to_vec();
            check_open(c)?;
            c.call.push(m);
            Ok(ARCHRPC_OK)
        })
    }
}

/// Ends the caller's messages.
///
/// # Safety
///
/// `call` is null or a live call handle.
pub unsafe extern "C" fn archrpc_call_close(call: *mut archrpc_call) -> archrpc_status {
    // SAFETY: the export's contract.
    unsafe {
        call_call(call, false, |c| {
            check_open(c)?;
            c.closed.store(true, Ordering::SeqCst);
            c.call.close();
            Ok(ARCHRPC_OK)
        })
    }
}

/// Cancels the call: it ends with status 1, `CANCELLED`, unless it has already ended.
///
/// # Safety
///
/// `call` is null or a live call handle.
pub unsafe extern "C" fn archrpc_call_cancel(call: *mut archrpc_call) -> archrpc_status {
    // SAFETY: the export's contract.
    unsafe {
        call_call(call, false, |c| {
            c.call.cancel();
            Ok(ARCHRPC_OK)
        })
    }
}

/// Frees a call handle, cancelling the call first if it has not ended.
///
/// # Safety
///
/// `call` is null or a live call handle. On `ARCHRPC_OK` it is freed and must not be used again.
pub unsafe extern "C" fn archrpc_call_release(call: *mut archrpc_call) -> archrpc_status {
    // SAFETY: the export's contract.
    let status = unsafe {
        call_call(call, true, |c| {
            if !c.call.has_ended() {
                c.call.cancel();
            }
            c.shared.in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok(ARCHRPC_OK)
        })
    };
    if status == ARCHRPC_OK {
        // SAFETY: the handle came from `Box::into_raw` in `archrpc_call_start`, its in-use flag was released when
        // `call_call` returned, and the caller gives it up. The runtime holds only the shared `CallShared`.
        drop(unsafe { Box::from_raw(call) });
    }
    status
}

// ------------------------------------------------------------------------------------------- the completion queue

fn completion(item: &Item) -> archrpc_completion {
    archrpc_completion {
        size: size_of::<archrpc_completion>() as u32,
        kind: item.kind,
        tag: item.tag,
        call: item.call as *mut archrpc_call,
        message: ptr_of(&item.message),
        message_len: item.message.len() as u64,
        grpc_status: item.status,
        reserved: 0,
        detail: ptr_of(item.detail.as_bytes()),
        detail_len: item.detail.len() as u64,
    }
}

/// Copies up to `capacity` completions and returns at once. Their bytes stay valid until the next `archrpc_poll` on
/// the host, or until it is closed.
///
/// # Safety
///
/// `host` is null or a live host handle; `completions` is null or holds `capacity` writable entries; `out_count` is
/// null or writable.
pub unsafe extern "C" fn archrpc_poll(
    host: *mut archrpc_host,
    completions: *mut archrpc_completion,
    capacity: u32,
    out_count: *mut u32,
) -> archrpc_status {
    // SAFETY: the export's contract.
    unsafe {
        drain_call(host, |h| {
            if out_count.is_null() || (capacity > 0 && completions.is_null()) {
                return Err(invalid(
                    "out_count is null, or completions is null with a capacity above 0",
                ));
            }
            h.shared.queue.take(capacity as usize, |items| {
                for (i, item) in items.iter().enumerate() {
                    // SAFETY: `completions` holds `capacity` entries, and `take` gives at most that many.
                    write(completions.add(i), completion(item));
                }
                // SAFETY: non-null (checked).
                write(out_count, items.len() as u32);
            });
            Ok(ARCHRPC_OK)
        })
    }
}

/// Blocks until the queue is non-empty (`ARCHRPC_OK`) or `timeout_ms` passes (`ARCHRPC_TIMEOUT`);
/// `ARCHRPC_WAIT_FOREVER` waits without a timeout.
///
/// # Safety
///
/// `host` is null or a live host handle.
pub unsafe extern "C" fn archrpc_wait(host: *mut archrpc_host, timeout_ms: u32) -> archrpc_status {
    // SAFETY: the export's contract.
    unsafe {
        drain_call(host, |h| {
            let timeout = (timeout_ms != ARCHRPC_WAIT_FOREVER)
                .then(|| Duration::from_millis(timeout_ms.into()));
            Ok(if h.shared.queue.wait(timeout) {
                ARCHRPC_OK
            } else {
                ARCHRPC_TIMEOUT
            })
        })
    }
}

/// The OS object signalled while the queue is non-empty: an eventfd on Linux, an event `HANDLE` on Windows.
///
/// # Safety
///
/// `host` is null or a live host handle; `out_handle` is null or writable.
pub unsafe extern "C" fn archrpc_wait_handle(
    host: *mut archrpc_host,
    out_handle: *mut u64,
) -> archrpc_status {
    // SAFETY: the export's contract.
    unsafe {
        host_call(host, true, |h| {
            if out_handle.is_null() {
                return Err(invalid("out_handle is null"));
            }
            // SAFETY: non-null (checked) and writable by the contract.
            write(out_handle, h.shared.queue.raw_signal());
            Ok(ARCHRPC_OK)
        })
    }
}
