// Writes reference output of the FastLanes authors' generated scalar kernels (github.com/cwida/FastLanes, MIT):
// fallback_scalar_aav_1024_uf1_{pack,unpack,transpose,untranspose}_src.cpp, compiled into this file unmodified.
//
//   driver <out-dir>  writes  <out-dir>/fastlanes-pack.bin   and  <out-dir>/fastlanes-transpose.txt
//
// fastlanes-pack.bin: for T = 8, 16, 32, 64 and, for each T, W = 0 ..= T, in that order: the W * 1024 / T packed
// T-bit words of one 1024-value vector, each word little-endian. Input value i of vector (T, W) is the i-th output
// of SplitMix64 seeded with T * 1000 + W, masked to its low W bits. The driver also unpacks every vector and stops
// with an error unless it gets the input back.
//
// fastlanes-transpose.txt: one line per T: "transpose T" then the 1024 values out[k] of transpose_i applied to
// in[i] = i (for T = 8: in[i] = i mod 256 and a second pass with in[i] = i / 256, recombined), so out[k] names the
// input position that lands at position k. The driver checks that untranspose_i(transpose_i(x)) == x and that the
// _o variants (the same permutations written as scatters) give the same result as the _i variants.
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#include "fallback_scalar_aav_1024_uf1_pack_src.cpp"
#include "fallback_scalar_aav_1024_uf1_unpack_src.cpp"
#include "fallback_scalar_aav_1024_uf1_transpose_src.cpp"
#include "fallback_scalar_aav_1024_uf1_untranspose_src.cpp"

static uint64_t splitmix64(uint64_t& x) {
    uint64_t z = (x += 0x9e3779b97f4a7c15ULL);
    z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ULL;
    z = (z ^ (z >> 27)) * 0x94d049bb133111ebULL;
    return z ^ (z >> 31);
}

static void fail(const char* what, unsigned t, unsigned w) {
    std::fprintf(stderr, "%s failed for T=%u W=%u\n", what, t, w);
    std::exit(1);
}

template <typename U>
static void vectors(FILE* bin) {
    const unsigned t = sizeof(U) * 8;
    for (unsigned w = 0; w <= t; w++) {
        uint64_t state = t * 1000ULL + w;
        const uint64_t mask = w == 64 ? ~0ULL : ((1ULL << w) - 1);
        std::vector<U> in(1024), packed(1024, 0), back(1024, 0);
        for (int i = 0; i < 1024; i++) in[i] = (U)(splitmix64(state) & mask);
        generated::pack::fallback::scalar::pack(in.data(), packed.data(), (uint8_t)w);
        generated::unpack::fallback::scalar::unpack(packed.data(), back.data(), (uint8_t)w);
        if (std::memcmp(in.data(), back.data(), 1024 * sizeof(U)) != 0) fail("unpack(pack(x)) == x", t, w);
        const size_t words = (size_t)w * 1024 / t;
        for (size_t k = 0; k < words; k++)
            for (unsigned b = 0; b < sizeof(U); b++) std::fputc((int)((uint64_t)packed[k] >> (8 * b)) & 0xff, bin);
    }
}

template <typename U>
static void permutation(FILE* txt) {
    const unsigned t = sizeof(U) * 8;
    std::vector<U> in(1024), out(1024), back(1024), lo(1024), hi(1024);
    std::vector<unsigned> perm(1024);
    if (t == 8) {
        for (int i = 0; i < 1024; i++) in[i] = (U)(i & 0xff);
        generated::transpose::fallback::scalar::transpose_i(in.data(), lo.data());
        for (int i = 0; i < 1024; i++) in[i] = (U)(i >> 8);
        generated::transpose::fallback::scalar::transpose_i(in.data(), hi.data());
        for (int k = 0; k < 1024; k++) perm[k] = (unsigned)lo[k] | ((unsigned)hi[k] << 8);
    } else {
        for (int i = 0; i < 1024; i++) in[i] = (U)i;
        generated::transpose::fallback::scalar::transpose_i(in.data(), out.data());
        for (int k = 0; k < 1024; k++) perm[k] = (unsigned)out[k];
    }
    std::vector<int> seen(1024, 0);
    for (int k = 0; k < 1024; k++) {
        if (perm[k] >= 1024 || seen[perm[k]]++) fail("transpose_i is a permutation", t, 0);
    }
    uint64_t state = 42;
    for (int i = 0; i < 1024; i++) in[i] = (U)splitmix64(state);
    generated::transpose::fallback::scalar::transpose_i(in.data(), out.data());
    for (int k = 0; k < 1024; k++)
        if (out[k] != in[perm[k]]) fail("transpose_i gathers out[k] = in[perm[k]]", t, 0);
    generated::untranspose::fallback::scalar::untranspose_i(out.data(), back.data());
    if (std::memcmp(in.data(), back.data(), 1024 * sizeof(U)) != 0) fail("untranspose_i(transpose_i(x)) == x", t, 0);
    generated::transpose::fallback::scalar::transpose_o(in.data(), back.data());
    if (std::memcmp(out.data(), back.data(), 1024 * sizeof(U)) != 0) fail("transpose_o(x) == transpose_i(x)", t, 0);
    std::vector<U> back2(1024);
    generated::untranspose::fallback::scalar::untranspose_i(out.data(), back.data());
    generated::untranspose::fallback::scalar::untranspose_o(out.data(), back2.data());
    if (std::memcmp(back.data(), back2.data(), 1024 * sizeof(U)) != 0) fail("untranspose_o(x) == untranspose_i(x)", t, 0);
    std::fprintf(txt, "transpose %u", t);
    for (int k = 0; k < 1024; k++) std::fprintf(txt, " %u", perm[k]);
    std::fprintf(txt, "\n");
}

int main(int argc, char** argv) {
    if (argc != 2) {
        std::fprintf(stderr, "usage: driver <out-dir>\n");
        return 2;
    }
    std::string dir = argv[1];
    FILE* bin = std::fopen((dir + "/fastlanes-pack.bin").c_str(), "wb");
    FILE* txt = std::fopen((dir + "/fastlanes-transpose.txt").c_str(), "wb");
    if (!bin || !txt) return 1;
    vectors<uint8_t>(bin);
    vectors<uint16_t>(bin);
    vectors<uint32_t>(bin);
    vectors<uint64_t>(bin);
    permutation<uint8_t>(txt);
    permutation<uint16_t>(txt);
    permutation<uint32_t>(txt);
    permutation<uint64_t>(txt);
    std::fclose(bin);
    std::fclose(txt);
    return 0;
}
