//! The exports of `topology-ffi/1` (wiki ARCH-Topology-FFI-Format, "Exports").
//!
//! Each export runs its body under `catch_unwind`, since unwinding out of an `extern "C"` function aborts the process
//! (the Rust Reference, "Behavior considered undefined"), and returns `ARCHTOPO_PANIC` instead. Every pointer
//! argument is the caller's promise, as in every C library: a non-null pointer points to memory of the documented size
//! and stays valid for the call. The library checks for null, sizes and reserved fields. It holds no state between
//! calls, so every export is safe to call from any thread.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use crate::abi::{
    ARCHTOPO_ABI_MAJOR, ARCHTOPO_ABI_MINOR, ARCHTOPO_ERROR, ARCHTOPO_INVALID_ARGUMENT, ARCHTOPO_OK,
    ARCHTOPO_PANIC, archtopo_status, archtopo_text,
};

/// `(major << 16) | minor`.
// SAFETY: no other symbol in this library or in arch-rpc-ffi has this name; the `archtopo_` prefix is this ABI's own.
#[unsafe(no_mangle)]
pub extern "C" fn archtopo_abi_version() -> u32 {
    (u32::from(ARCHTOPO_ABI_MAJOR) << 16) | u32::from(ARCHTOPO_ABI_MINOR)
}

/// The caller's UTF-8 string, or `None` for a null pointer with a non-zero length, invalid UTF-8 or a length that
/// does not fit the address space.
///
/// # Safety
///
/// A non-null `ptr` points to `len` readable bytes that stay valid and unchanged for the call.
unsafe fn utf8<'a>(ptr: *const u8, len: u64) -> Option<&'a str> {
    let len = usize::try_from(len).ok()?;
    if len == 0 {
        return Some("");
    }
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` is non-null (checked above) and, by the caller's contract, points to `len` readable bytes that
    // stay valid and unchanged for the call; the returned slice does not outlive the export that called this.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes).ok()
}

/// Whether `text` is a caller's `archtopo_text` this version can write: the right size and a zero reserved field.
fn valid_out(text: &archtopo_text) -> bool {
    text.size as usize == std::mem::size_of::<archtopo_text>() && text.reserved == 0
}

/// Moves `s` to the heap and points `out` at it. `archtopo_free` takes it back.
fn give(out: &mut archtopo_text, s: String) {
    let boxed: Box<[u8]> = s.into_bytes().into_boxed_slice();
    out.text_len = boxed.len() as u64;
    out.text = Box::into_raw(boxed).cast::<u8>().cast_const();
}

/// Reads the manifest at `manifest`, runs the manifest checks, and writes the plan of the unit named `unit` to
/// `out_text` (`ARCHTOPO_OK`), or the error line `<path>:<line>:<column>: <code>: <message>` (`ARCHTOPO_ERROR`).
///
/// # Safety
///
/// `manifest` and `unit` point to `manifest_len` and `unit_len` readable bytes (or have length 0); `out_text` is null
/// or points to a writable `archtopo_text` whose `size` the caller set.
// SAFETY: no other symbol in this library or in arch-rpc-ffi has this name; the `archtopo_` prefix is this ABI's own.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn archtopo_plan(
    manifest: *const u8,
    manifest_len: u64,
    unit: *const u8,
    unit_len: u64,
    out_text: *mut archtopo_text,
) -> archtopo_status {
    if out_text.is_null() {
        return ARCHTOPO_INVALID_ARGUMENT;
    }
    // SAFETY: non-null (checked above), and by the caller's contract a writable `archtopo_text` that nothing else
    // touches during the call.
    let out = unsafe { &mut *out_text };
    if !valid_out(out) {
        return ARCHTOPO_INVALID_ARGUMENT;
    }
    // SAFETY: the caller's contract for `manifest` and `unit`, passed on.
    let (Some(manifest), Some(unit)) = (unsafe { utf8(manifest, manifest_len) }, unsafe {
        utf8(unit, unit_len)
    }) else {
        return ARCHTOPO_INVALID_ARGUMENT;
    };
    let run = catch_unwind(AssertUnwindSafe(|| plan_text(manifest, unit)));
    match run {
        Ok(Ok(plan)) => {
            give(out, plan);
            ARCHTOPO_OK
        }
        Ok(Err(error)) => {
            give(out, error);
            ARCHTOPO_ERROR
        }
        Err(_) => ARCHTOPO_PANIC,
    }
}

/// The plan of `unit` in the manifest at `manifest`, or its error line.
pub fn plan_text(manifest: &str, unit: &str) -> Result<String, String> {
    let path = Path::new(manifest);
    let dir = path.parent().unwrap_or(Path::new(""));
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    arch_topology::read(path)
        .and_then(|t| arch_topology::plan(&t, unit, dir))
        .map_err(|e| format!("{manifest}:{e}"))
}

/// Releases a text `archtopo_plan` returned, and sets its pointer to null and its length to 0. A null pointer is
/// `ARCHTOPO_OK`.
///
/// # Safety
///
/// `text` is null or points to a writable `archtopo_text` whose `text` and `text_len` are null and 0, or exactly as
/// `archtopo_plan` wrote them and not freed since.
// SAFETY: no other symbol in this library or in arch-rpc-ffi has this name; the `archtopo_` prefix is this ABI's own.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn archtopo_free(text: *mut archtopo_text) -> archtopo_status {
    if text.is_null() {
        return ARCHTOPO_INVALID_ARGUMENT;
    }
    // SAFETY: non-null (checked above), and by the caller's contract a writable `archtopo_text`.
    let t = unsafe { &mut *text };
    if !valid_out(t) {
        return ARCHTOPO_INVALID_ARGUMENT;
    }
    if t.text.is_null() {
        t.text_len = 0;
        return ARCHTOPO_OK;
    }
    let Ok(len) = usize::try_from(t.text_len) else {
        return ARCHTOPO_INVALID_ARGUMENT;
    };
    let ptr = std::ptr::slice_from_raw_parts_mut(t.text.cast_mut(), len);
    // SAFETY: by the caller's contract `text` and `text_len` are exactly what `give` wrote: the pointer and length of
    // a `Box<[u8]>` leaked by `Box::into_raw` and not freed since, so rebuilding the box frees it exactly once.
    drop(unsafe { Box::from_raw(ptr) });
    t.text = std::ptr::null();
    t.text_len = 0;
    ARCHTOPO_OK
}
