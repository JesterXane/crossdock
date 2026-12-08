//! The C ABI of the C and C++ rivals: `shim/rivals.h`, built by `build.sh`.

use std::ffi::{c_char, c_void};

unsafe extern "C" {
    pub fn rv_crc32c_corsix(buf: *const u8, len: usize) -> u32;
    pub fn rv_crc32c_isal(buf: *const u8, len: usize) -> u32;
    pub fn rv_xxh64(buf: *const u8, len: usize) -> u64;
    pub fn rv_xxh3_64(buf: *const u8, len: usize) -> u64;
    pub fn rv_xxh3_128(buf: *const u8, len: usize, out: *mut u64);
    pub fn rv_siphash13(buf: *const u8, len: usize, key: *const u8) -> u64;
    pub fn rv_siphash24(buf: *const u8, len: usize, key: *const u8) -> u64;

    pub fn rv_fastlanes_unpack_u32_scalar(input: *const u32, out: *mut u32, bw: u8);
    pub fn rv_fastlanes_unpack_u32_avx2(input: *const u32, out: *mut u32, bw: u8);

    pub fn rv_maskedvbyte_decode(input: *const u8, out: *mut u32, n: u64) -> usize;
    pub fn rv_vbyte_encode(input: *const u32, n: usize, out: *mut u8) -> usize;

    pub fn rv_sux_rank9sel_new(words: *const u64, num_bits: u64) -> *mut c_void;
    pub fn rv_sux_rank9sel_rank(s: *mut c_void, i: u64) -> u64;
    pub fn rv_sux_rank9sel_select(s: *mut c_void, k: u64) -> u64;
    pub fn rv_sux_simpleselect_new(words: *const u64, num_bits: u64) -> *mut c_void;
    pub fn rv_sux_simpleselect_select(s: *mut c_void, k: u64) -> u64;
    pub fn rv_pasta_flat_new(words: *const u64, num_bits: u64) -> *mut c_void;
    pub fn rv_pasta_flat_rank(s: *mut c_void, i: u64) -> u64;
    pub fn rv_pasta_flat_select(s: *mut c_void, k: u64) -> u64;

    pub fn rv_hwy_lt_i32(col: *const i32, n: usize, c: i32, bits: *mut u64);
    pub fn rv_hwy_between_i32(col: *const i32, n: usize, lo: i32, hi: i32, bits: *mut u64);
    pub fn rv_hwy_select(bits: *const u64, n: usize, out: *mut u32) -> usize;
    pub fn rv_hwy_filter_ge_i32(col: *const i32, sel: *const u32, n: usize, c: i32, out: *mut u32) -> usize;
    pub fn rv_hwy_gather_u32(values: *const u32, rows: *const u32, n: usize, out: *mut u32);
    pub fn rv_hwy_target() -> *const c_char;

    pub fn rv_duck_new(col: *const i32, n: usize) -> *mut c_void;
    pub fn rv_duck_count_lt(d: *mut c_void, c: i32) -> i64;
    pub fn rv_duck_count_between(d: *mut c_void, lo: i32, hi: i32) -> i64;
    pub fn rv_duck_noop(d: *mut c_void) -> i64;
}
