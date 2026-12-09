// The ICU4C side of the JAM-942 head-to-head (CLAUDE.md rules 17 and 18). Test-only, never shipped.
//
// ICU's tries are built by ICU's own builder (umutablecptrie) from the same property values as CrossDB's designs,
// then read with ICU's own lookup macros (ucptrie.h): UCPTRIE_FAST_GET and UCPTRIE_SMALL_GET over code points, and
// UCPTRIE_FAST_U8_NEXT (fast tries) or U8_NEXT then UCPTRIE_SMALL_GET (small tries) over UTF-8. ICU's public
// property API (u_getIntPropertyValue) is measured too, as context only: it serves ICU's own data, not ours.
#include <stdint.h>
#include <stddef.h>
#include <unicode/ucptrie.h>
#include <unicode/umutablecptrie.h>
#include <unicode/uchar.h>
#include <unicode/utf8.h>

// The ten properties, in crossdb-unicode-tables' PROPERTY_NAMES order, have these value widths.
static const UCPTrieValueWidth WIDTHS[10] = {
    UCPTRIE_VALUE_BITS_8,  UCPTRIE_VALUE_BITS_8, UCPTRIE_VALUE_BITS_8,  UCPTRIE_VALUE_BITS_8,
    UCPTRIE_VALUE_BITS_8,  UCPTRIE_VALUE_BITS_16, UCPTRIE_VALUE_BITS_8, UCPTRIE_VALUE_BITS_16,
    UCPTRIE_VALUE_BITS_8,  UCPTRIE_VALUE_BITS_32,
};

// Builds a trie from one value per code point (0x110000 values). width: 8, 16 or 32. Returns NULL on error.
void *rv_icu_build(const uint32_t *values, int fast, int width) {
  UErrorCode err = U_ZERO_ERROR;
  UMutableCPTrie *m = umutablecptrie_open(0, 0, &err);
  if (U_FAILURE(err)) return NULL;
  uint32_t start = 0;
  for (uint32_t c = 1; c <= 0x110000; c++) {
    if (c == 0x110000 || values[c] != values[start]) {
      if (values[start] != 0) umutablecptrie_setRange(m, (UChar32)start, (UChar32)(c - 1), values[start], &err);
      start = c;
    }
  }
  UCPTrieValueWidth w = width == 8 ? UCPTRIE_VALUE_BITS_8 : width == 16 ? UCPTRIE_VALUE_BITS_16 : UCPTRIE_VALUE_BITS_32;
  UCPTrie *t = umutablecptrie_buildImmutable(m, fast ? UCPTRIE_TYPE_FAST : UCPTRIE_TYPE_SMALL, w, &err);
  umutablecptrie_close(m);
  return U_FAILURE(err) ? NULL : t;
}

// The trie's serialized size in bytes (ucptrie_toBinary's preflight): its header, index and data arrays.
int32_t rv_icu_size(const void *t) {
  UErrorCode err = U_ZERO_ERROR;
  int32_t n = ucptrie_toBinary((const UCPTrie *)t, NULL, 0, &err);
  return (err == U_BUFFER_OVERFLOW_ERROR || U_SUCCESS(err)) ? n : -1;
}

// The trie's serialized form, for ICU4X (same format). Returns its length, or -1.
int32_t rv_icu_binary(const void *t, void *out, int32_t cap) {
  UErrorCode err = U_ZERO_ERROR;
  int32_t n = ucptrie_toBinary((const UCPTrie *)t, out, cap, &err);
  return U_SUCCESS(err) ? n : -1;
}

// The trie's fields as ICU4X's CodePointTrieHeader names them, plus the array pointers and lengths.
typedef struct {
  const uint16_t *index;
  int32_t index_length;
  const void *data;
  int32_t data_length;
  uint32_t high_start;
  uint16_t shifted12_high_start;
  uint16_t index3_null_offset;
  uint32_t data_null_offset;
  uint32_t null_value;
  int32_t type;  // 0 fast, 1 small (UCPTrieType)
} rv_icu_parts;

void rv_icu_parts_of(const void *tp, rv_icu_parts *p) {
  const UCPTrie *t = (const UCPTrie *)tp;
  p->index = t->index;
  p->index_length = t->indexLength;
  p->data = t->data.ptr0;
  p->data_length = t->dataLength;
  p->high_start = (uint32_t)t->highStart;
  p->shifted12_high_start = t->shifted12HighStart;
  p->index3_null_offset = t->index3NullOffset;
  p->data_null_offset = (uint32_t)t->dataNullOffset;
  p->null_value = t->nullValue;
  p->type = t->type;
}

uint32_t rv_icu_get(const void *t, uint32_t c) { return ucptrie_get((const UCPTrie *)t, (UChar32)c); }

// Folds: the wrapping sum of the values of every code point (cps) or of every code point of valid UTF-8 text.
#define FOLDS(W, ACCESS)                                                                                    \
  uint64_t rv_icu_cps_fast##W(const void *tp, const uint32_t *cps, size_t n) {                            \
    const UCPTrie *t = (const UCPTrie *)tp;                                                               \
    uint64_t s = 0;                                                                                       \
    for (size_t i = 0; i < n; i++) {                                                                      \
      UChar32 c = (UChar32)cps[i];                                                                        \
      s += UCPTRIE_FAST_GET(t, ACCESS, c);                                                                \
    }                                                                                                     \
    return s;                                                                                             \
  }                                                                                                       \
  uint64_t rv_icu_cps_small##W(const void *tp, const uint32_t *cps, size_t n) {                           \
    const UCPTrie *t = (const UCPTrie *)tp;                                                               \
    uint64_t s = 0;                                                                                       \
    for (size_t i = 0; i < n; i++) {                                                                      \
      UChar32 c = (UChar32)cps[i];                                                                        \
      s += UCPTRIE_SMALL_GET(t, ACCESS, c);                                                               \
    }                                                                                                     \
    return s;                                                                                             \
  }                                                                                                       \
  uint64_t rv_icu_utf8_fast##W(const void *tp, const uint8_t *src, size_t len) {                          \
    const UCPTrie *t = (const UCPTrie *)tp;                                                               \
    const uint8_t *limit = src + len;                                                                     \
    uint64_t s = 0;                                                                                       \
    while (src < limit) {                                                                                 \
      int32_t v;                                                                                          \
      UCPTRIE_FAST_U8_NEXT(t, ACCESS, src, limit, v);                                                     \
      s += (uint32_t)v;                                                                                   \
    }                                                                                                     \
    return s;                                                                                             \
  }                                                                                                       \
  uint64_t rv_icu_utf8_small##W(const void *tp, const uint8_t *src, size_t len) {                         \
    const UCPTrie *t = (const UCPTrie *)tp;                                                               \
    int32_t i = 0, n = (int32_t)len;                                                                      \
    uint64_t s = 0;                                                                                       \
    while (i < n) {                                                                                       \
      UChar32 c;                                                                                          \
      U8_NEXT_UNSAFE(src, i, c);                                                                          \
      s += UCPTRIE_SMALL_GET(t, ACCESS, c);                                                               \
    }                                                                                                     \
    return s;                                                                                             \
  }

FOLDS(8, UCPTRIE_8)
FOLDS(16, UCPTRIE_16)
FOLDS(32, UCPTRIE_32)

// The value of one of the ten tries, with the access macro for its width.
#define GET_FAST(t, i, c)                                                                                  \
  (WIDTHS[i] == UCPTRIE_VALUE_BITS_8    ? (uint32_t)UCPTRIE_FAST_GET(t[i], UCPTRIE_8, c)                     \
   : WIDTHS[i] == UCPTRIE_VALUE_BITS_16 ? (uint32_t)UCPTRIE_FAST_GET(t[i], UCPTRIE_16, c)                    \
                                        : (uint32_t)UCPTRIE_FAST_GET(t[i], UCPTRIE_32, c))
#define GET_SMALL(t, i, c)                                                                                 \
  (WIDTHS[i] == UCPTRIE_VALUE_BITS_8    ? (uint32_t)UCPTRIE_SMALL_GET(t[i], UCPTRIE_8, c)                    \
   : WIDTHS[i] == UCPTRIE_VALUE_BITS_16 ? (uint32_t)UCPTRIE_SMALL_GET(t[i], UCPTRIE_16, c)                   \
                                        : (uint32_t)UCPTRIE_SMALL_GET(t[i], UCPTRIE_32, c))
#define SUM10(GET, t, c)                                                                                    \
  ((uint64_t)GET(t, 0, c) + GET(t, 1, c) + GET(t, 2, c) + GET(t, 3, c) + GET(t, 4, c) + GET(t, 5, c) +     \
   GET(t, 6, c) + GET(t, 7, c) + GET(t, 8, c) + GET(t, 9, c))

// The combined folds over the ten tries (all fast or all small): each code point decoded once (U8_NEXT_UNSAFE: the
// text is valid UTF-8) and looked up in all ten.
uint64_t rv_icu_combined_utf8(const void *const *tp, int fast, const uint8_t *src, size_t len) {
  const UCPTrie *const *t = (const UCPTrie *const *)tp;
  int32_t i = 0, n = (int32_t)len;
  uint64_t s = 0;
  if (fast) {
    while (i < n) { UChar32 c; U8_NEXT_UNSAFE(src, i, c); s += SUM10(GET_FAST, t, c); }
  } else {
    while (i < n) { UChar32 c; U8_NEXT_UNSAFE(src, i, c); s += SUM10(GET_SMALL, t, c); }
  }
  return s;
}

uint64_t rv_icu_combined_cps(const void *const *tp, int fast, const uint32_t *cps, size_t n) {
  const UCPTrie *const *t = (const UCPTrie *const *)tp;
  uint64_t s = 0;
  if (fast) {
    for (size_t i = 0; i < n; i++) { UChar32 c = (UChar32)cps[i]; s += SUM10(GET_FAST, t, c); }
  } else {
    for (size_t i = 0; i < n; i++) { UChar32 c = (UChar32)cps[i]; s += SUM10(GET_SMALL, t, c); }
  }
  return s;
}

// Context only: ICU's public property API on ICU's own data, four properties per code point.
uint64_t rv_icu_api_utf8(const uint8_t *src, size_t len) {
  int32_t i = 0, n = (int32_t)len;
  uint64_t s = 0;
  while (i < n) {
    UChar32 c;
    U8_NEXT_UNSAFE(src, i, c);
    s += (uint32_t)u_getIntPropertyValue(c, UCHAR_GRAPHEME_CLUSTER_BREAK) +
         (uint32_t)u_getIntPropertyValue(c, UCHAR_WORD_BREAK) +
         (uint32_t)u_getIntPropertyValue(c, UCHAR_SENTENCE_BREAK) + u_getCombiningClass(c);
  }
  return s;
}

const char *rv_icu_version(void) { return U_ICU_VERSION; }
