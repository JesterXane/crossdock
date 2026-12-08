// FastLanes, MaskedVByte, sux and pasta rivals. See rivals.h.
#include "rivals.h"

#include <pasta/bit_vector/bit_vector.hpp>
#include <pasta/bit_vector/support/flat_rank_select.hpp>
#include <sux/bits/Rank9Sel.hpp>
#include <sux/bits/SimpleSelect.hpp>

extern "C" {
#include "varintdecode.h"
#include "varintencode.h"
}

// The FastLanes authors' generated kernels (compiled from their files unchanged by build.sh).
namespace generated {
namespace unpack::fallback::scalar {
void unpack(const uint32_t* __restrict in, uint32_t* __restrict out, uint8_t bw);
}
namespace unpack::x86_64::avx2 {
void unpack(const uint32_t* __restrict in, uint32_t* __restrict out, uint8_t bw);
}
}  // namespace generated

extern "C" {

void rv_fastlanes_unpack_u32_scalar(const uint32_t* in, uint32_t* out, uint8_t bw) {
  generated::unpack::fallback::scalar::unpack(in, out, bw);
}

void rv_fastlanes_unpack_u32_avx2(const uint32_t* in, uint32_t* out, uint8_t bw) {
  generated::unpack::x86_64::avx2::unpack(in, out, bw);
}

size_t rv_maskedvbyte_decode(const uint8_t* in, uint32_t* out, uint64_t n) { return masked_vbyte_decode(in, out, n); }
size_t rv_vbyte_encode(const uint32_t* in, size_t n, uint8_t* out) { return vbyte_encode(in, n, out); }

void* rv_sux_rank9sel_new(const uint64_t* words, uint64_t num_bits) {
  return new sux::bits::Rank9Sel<>(words, num_bits);
}
uint64_t rv_sux_rank9sel_rank(void* s, uint64_t i) { return static_cast<sux::bits::Rank9Sel<>*>(s)->rank(i); }
uint64_t rv_sux_rank9sel_select(void* s, uint64_t k) { return static_cast<sux::bits::Rank9Sel<>*>(s)->select(k); }
void rv_sux_rank9sel_free(void* s) { delete static_cast<sux::bits::Rank9Sel<>*>(s); }

void* rv_sux_simpleselect_new(const uint64_t* words, uint64_t num_bits) {
  // 3 is the max_log2_longwords_per_subinventory the sux documentation suggests as a good default.
  return new sux::bits::SimpleSelect<>(words, num_bits, 3);
}
uint64_t rv_sux_simpleselect_select(void* s, uint64_t k) {
  return static_cast<sux::bits::SimpleSelect<>*>(s)->select(k);
}
void rv_sux_simpleselect_free(void* s) { delete static_cast<sux::bits::SimpleSelect<>*>(s); }

struct Pasta {
  pasta::BitVector bv;
  pasta::FlatRankSelect<pasta::OptimizedFor::DONT_CARE> rs;
  Pasta(pasta::BitVector&& b) : bv(std::move(b)), rs(bv) {}
};

void* rv_pasta_flat_new(const uint64_t* words, uint64_t num_bits) {
  pasta::BitVector bv(num_bits);
  auto data = bv.data();
  for (uint64_t w = 0; w < (num_bits + 63) / 64; w++) data[w] = words[w];
  return new Pasta(std::move(bv));
}
uint64_t rv_pasta_flat_rank(void* s, uint64_t i) { return static_cast<Pasta*>(s)->rs.rank1(i); }
// pasta's select1 counts ranks from 1.
uint64_t rv_pasta_flat_select(void* s, uint64_t k) { return static_cast<Pasta*>(s)->rs.select1(k + 1); }
void rv_pasta_flat_free(void* s) { delete static_cast<Pasta*>(s); }

}  // extern "C"
