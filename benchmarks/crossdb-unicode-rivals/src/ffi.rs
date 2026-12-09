//! The C ABI of the ICU4C shim (`shim/icu.c`), built by `build.sh`.

use std::ffi::{c_char, c_void};

#[repr(C)]
pub struct Parts {
    pub index: *const u16,
    pub index_length: i32,
    pub data: *const c_void,
    pub data_length: i32,
    pub high_start: u32,
    pub shifted12_high_start: u16,
    pub index3_null_offset: u16,
    pub data_null_offset: u32,
    pub null_value: u32,
    pub trie_type: i32,
}

pub type CpsFold = unsafe extern "C" fn(*const c_void, *const u32, usize) -> u64;
pub type Utf8Fold = unsafe extern "C" fn(*const c_void, *const u8, usize) -> u64;

unsafe extern "C" {
    pub fn rv_icu_build(values: *const u32, fast: i32, width: i32) -> *mut c_void;
    pub fn rv_icu_size(t: *const c_void) -> i32;
    pub fn rv_icu_parts_of(t: *const c_void, p: *mut Parts);
    pub fn rv_icu_get(t: *const c_void, c: u32) -> u32;
    pub fn rv_icu_cps_fast8(t: *const c_void, cps: *const u32, n: usize) -> u64;
    pub fn rv_icu_cps_small8(t: *const c_void, cps: *const u32, n: usize) -> u64;
    pub fn rv_icu_cps_fast16(t: *const c_void, cps: *const u32, n: usize) -> u64;
    pub fn rv_icu_cps_small16(t: *const c_void, cps: *const u32, n: usize) -> u64;
    pub fn rv_icu_cps_fast32(t: *const c_void, cps: *const u32, n: usize) -> u64;
    pub fn rv_icu_cps_small32(t: *const c_void, cps: *const u32, n: usize) -> u64;
    pub fn rv_icu_utf8_fast8(t: *const c_void, s: *const u8, n: usize) -> u64;
    pub fn rv_icu_utf8_small8(t: *const c_void, s: *const u8, n: usize) -> u64;
    pub fn rv_icu_utf8_fast16(t: *const c_void, s: *const u8, n: usize) -> u64;
    pub fn rv_icu_utf8_small16(t: *const c_void, s: *const u8, n: usize) -> u64;
    pub fn rv_icu_utf8_fast32(t: *const c_void, s: *const u8, n: usize) -> u64;
    pub fn rv_icu_utf8_small32(t: *const c_void, s: *const u8, n: usize) -> u64;
    pub fn rv_icu_combined_utf8(t: *const *const c_void, fast: i32, s: *const u8, n: usize) -> u64;
    pub fn rv_icu_combined_cps(
        t: *const *const c_void,
        fast: i32,
        cps: *const u32,
        n: usize,
    ) -> u64;
    pub fn rv_icu_api_utf8(s: *const u8, n: usize) -> u64;
    pub fn rv_icu_version() -> *const c_char;
}

/// The shim's fold functions for a trie of `width` bits, fast or small.
pub fn folds(fast: bool, width: u32) -> (CpsFold, Utf8Fold) {
    match (fast, width) {
        (true, 8) => (rv_icu_cps_fast8, rv_icu_utf8_fast8),
        (false, 8) => (rv_icu_cps_small8, rv_icu_utf8_small8),
        (true, 16) => (rv_icu_cps_fast16, rv_icu_utf8_fast16),
        (false, 16) => (rv_icu_cps_small16, rv_icu_utf8_small16),
        (true, 32) => (rv_icu_cps_fast32, rv_icu_utf8_fast32),
        (false, 32) => (rv_icu_cps_small32, rv_icu_utf8_small32),
        _ => unreachable!("width {width}"),
    }
}
