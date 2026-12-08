// The C ABI of the DB 4 (JAM-731) rivals, called from the Rust harness in ../src. Each function wraps one rival's
// public API unchanged; the wrappers only adapt types. Test-only, never shipped (CLAUDE.md rules 12 and 17).
#pragma once
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

// CRC32C. Each returns the finished CRC32C of buf (the same value as crossdb_prims::crc32c::crc32c).
uint32_t rv_crc32c_corsix(const uint8_t* buf, size_t len);
uint32_t rv_crc32c_isal(const uint8_t* buf, size_t len);

// xxHash (seed 0) and the SipHash reference (16-byte key).
uint64_t rv_xxh64(const uint8_t* buf, size_t len);
uint64_t rv_xxh3_64(const uint8_t* buf, size_t len);
void rv_xxh3_128(const uint8_t* buf, size_t len, uint64_t out[2]);  // out[0] low, out[1] high
uint64_t rv_siphash13(const uint8_t* buf, size_t len, const uint8_t key[16]);
uint64_t rv_siphash24(const uint8_t* buf, size_t len, const uint8_t key[16]);

// FastLanes unpack of one 1024-value u32 vector at width bw: the authors' scalar kernels (auto-vectorized) and their
// AVX2 intrinsic kernels.
void rv_fastlanes_unpack_u32_scalar(const uint32_t* in, uint32_t* out, uint8_t bw);
void rv_fastlanes_unpack_u32_avx2(const uint32_t* in, uint32_t* out, uint8_t bw);

// MaskedVByte: decodes n varints into out; returns the bytes read. Encodes n values; returns the bytes written.
size_t rv_maskedvbyte_decode(const uint8_t* in, uint32_t* out, uint64_t n);
size_t rv_vbyte_encode(const uint32_t* in, size_t n, uint8_t* out);

// Rank and select over num_bits bits of words (which must outlive the structure). rank(i): ones before i.
// select(k): position of the one with rank k, counted from 0.
void* rv_sux_rank9sel_new(const uint64_t* words, uint64_t num_bits);
uint64_t rv_sux_rank9sel_rank(void* s, uint64_t i);
uint64_t rv_sux_rank9sel_select(void* s, uint64_t k);
void rv_sux_rank9sel_free(void* s);
void* rv_sux_simpleselect_new(const uint64_t* words, uint64_t num_bits);
uint64_t rv_sux_simpleselect_select(void* s, uint64_t k);
void rv_sux_simpleselect_free(void* s);
void* rv_pasta_flat_new(const uint64_t* words, uint64_t num_bits);
uint64_t rv_pasta_flat_rank(void* s, uint64_t i);
uint64_t rv_pasta_flat_select(void* s, uint64_t k);
void rv_pasta_flat_free(void* s);

// Google Highway kernels written with Highway's documented operations, compiled for the build machine's best
// target (-march=native). n is a multiple of 64.
void rv_hwy_lt_i32(const int32_t* col, size_t n, int32_t c, uint64_t* bits);
void rv_hwy_between_i32(const int32_t* col, size_t n, int32_t lo, int32_t hi, uint64_t* bits);
size_t rv_hwy_select(const uint64_t* bits, size_t n, uint32_t* out);  // out has n + 64 slots
size_t rv_hwy_filter_ge_i32(const int32_t* col, const uint32_t* sel, size_t n, int32_t c, uint32_t* out);
void rv_hwy_gather_u32(const uint32_t* values, const uint32_t* rows, size_t n, uint32_t* out);
const char* rv_hwy_target(void);

// DuckDB through its C API: an in-memory table t(x INTEGER) holding col, one thread. Returns NULL on failure.
void* rv_duck_new(const int32_t* col, size_t n);
int64_t rv_duck_count_lt(void* d, int32_t c);                     // SELECT count(*) FROM t WHERE x < c
int64_t rv_duck_count_between(void* d, int32_t lo, int32_t hi);   // ... WHERE x BETWEEN lo AND hi
int64_t rv_duck_noop(void* d);                                    // SELECT 1: the per-query overhead
void rv_duck_free(void* d);

#ifdef __cplusplus
}
#endif
