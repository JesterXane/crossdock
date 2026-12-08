// Column kernels written with Google Highway's documented operations (Lt, Ge, Le, And, StoreMaskBits,
// LoadMaskBits, CompressStore, CountTrue, GatherIndex), compiled for the build machine's best static target.
// See rivals.h.
#include "rivals.h"

#include <hwy/highway.h>

namespace hn = hwy::HWY_NAMESPACE;

extern "C" {

const char* rv_hwy_target(void) { return hwy::TargetName(HWY_STATIC_TARGET); }

void rv_hwy_lt_i32(const int32_t* col, size_t n, int32_t c, uint64_t* bits) {
  const hn::ScalableTag<int32_t> d;
  const size_t N = hn::Lanes(d);
  const auto vc = hn::Set(d, c);
  uint8_t* out = reinterpret_cast<uint8_t*>(bits);
  for (size_t i = 0; i < n; i += N) {
    hn::StoreMaskBits(d, hn::Lt(hn::LoadU(d, col + i), vc), out + i / 8);
  }
}

void rv_hwy_between_i32(const int32_t* col, size_t n, int32_t lo, int32_t hi, uint64_t* bits) {
  const hn::ScalableTag<int32_t> d;
  const size_t N = hn::Lanes(d);
  const auto vlo = hn::Set(d, lo);
  const auto vhi = hn::Set(d, hi);
  uint8_t* out = reinterpret_cast<uint8_t*>(bits);
  for (size_t i = 0; i < n; i += N) {
    const auto v = hn::LoadU(d, col + i);
    hn::StoreMaskBits(d, hn::And(hn::Ge(v, vlo), hn::Le(v, vhi)), out + i / 8);
  }
}

size_t rv_hwy_select(const uint64_t* bits, size_t n, uint32_t* out) {
  const hn::ScalableTag<uint32_t> d;
  const size_t N = hn::Lanes(d);
  const uint8_t* in = reinterpret_cast<const uint8_t*>(bits);
  size_t count = 0;
  for (size_t i = 0; i < n; i += N) {
    const auto m = hn::LoadMaskBits(d, in + i / 8);
    count += hn::CompressStore(hn::Iota(d, static_cast<uint32_t>(i)), m, d, out + count);
  }
  return count;
}

size_t rv_hwy_filter_ge_i32(const int32_t* col, const uint32_t* sel, size_t n, int32_t c, uint32_t* out) {
  const hn::ScalableTag<int32_t> di;
  const hn::ScalableTag<uint32_t> du;
  const size_t N = hn::Lanes(di);
  const auto vc = hn::Set(di, c);
  size_t count = 0;
  size_t i = 0;
  for (; i + N <= n; i += N) {
    const auto idx = hn::LoadU(du, sel + i);
    const auto v = hn::GatherIndex(di, col, hn::BitCast(di, idx));
    count += hn::CompressStore(idx, hn::RebindMask(du, hn::Ge(v, vc)), du, out + count);
  }
  for (; i < n; i++) {
    if (col[sel[i]] >= c) out[count++] = sel[i];
  }
  return count;
}

void rv_hwy_gather_u32(const uint32_t* values, const uint32_t* rows, size_t n, uint32_t* out) {
  const hn::ScalableTag<uint32_t> du;
  const hn::ScalableTag<int32_t> di;
  const size_t N = hn::Lanes(du);
  size_t i = 0;
  for (; i + N <= n; i += N) {
    const auto idx = hn::BitCast(di, hn::LoadU(du, rows + i));
    hn::StoreU(hn::GatherIndex(du, values, idx), du, out + i);
  }
  for (; i < n; i++) out[i] = values[rows[i]];
}

}  // extern "C"
