// CRC32C, xxHash and SipHash rivals. See rivals.h.
#include "rivals.h"

#include <crc.h>  // ISA-L

#define XXH_INLINE_ALL
#include "xxhash.h"

// corsix/fast-crc32's generated function (build.sh compiles the variant its sweep found fastest here).
uint32_t crc32_impl(uint32_t crc0, const char* buf, size_t len);

uint32_t rv_crc32c_corsix(const uint8_t* buf, size_t len) { return crc32_impl(0, (const char*)buf, len); }

uint32_t rv_crc32c_isal(const uint8_t* buf, size_t len) {
  // ISA-L works on the raw register: start from all ones and invert the result. Lengths fit an int here.
  return ~crc32_iscsi((unsigned char*)buf, (int)len, 0xFFFFFFFFu);
}

uint64_t rv_xxh64(const uint8_t* buf, size_t len) { return XXH64(buf, len, 0); }
uint64_t rv_xxh3_64(const uint8_t* buf, size_t len) { return XXH3_64bits(buf, len); }
void rv_xxh3_128(const uint8_t* buf, size_t len, uint64_t out[2]) {
  XXH128_hash_t h = XXH3_128bits(buf, len);
  out[0] = h.low64;
  out[1] = h.high64;
}

// The SipHash reference, compiled twice by build.sh with -DcROUNDS/-DdROUNDS and renamed.
int rv_siphash13_impl(const void* in, const size_t inlen, const void* k, uint8_t* out, const size_t outlen);
int rv_siphash24_impl(const void* in, const size_t inlen, const void* k, uint8_t* out, const size_t outlen);

static uint64_t le64(const uint8_t* p) {
  uint64_t v = 0;
  for (int i = 7; i >= 0; i--) v = (v << 8) | p[i];
  return v;
}

uint64_t rv_siphash13(const uint8_t* buf, size_t len, const uint8_t key[16]) {
  uint8_t out[8];
  rv_siphash13_impl(buf, len, key, out, 8);
  return le64(out);
}

uint64_t rv_siphash24(const uint8_t* buf, size_t len, const uint8_t key[16]) {
  uint8_t out[8];
  rv_siphash24_impl(buf, len, key, out, 8);
  return le64(out);
}
