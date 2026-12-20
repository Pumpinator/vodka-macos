// The x64 process hands over whole batches, never one translated call per
// block or descriptor. Pointers are borrowed until return, no staging copy.
#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include "libdeflate.h"

#define EXPORT __declspec(dllexport)

EXPORT void *vodka_alloc_v1(void) { return libdeflate_alloc_decompressor(); }
EXPORT void vodka_free_v1(void *d) { libdeflate_free_decompressor(d); }
EXPORT int vodka_zlib_v1(void *d, const void *src, size_t n, void *dst, size_t cap,
                         size_t *written) {
    size_t consumed;
    return libdeflate_zlib_decompress_ex(d, src, n, dst, cap, &consumed, written);
}

// Decode immutable descriptor layouts a run at a time. The largest
// index tells the caller whether to use its malformed-layout fallback.
EXPORT uint32_t vodka_decode_v1(const uint8_t *words, uint32_t *dst,
                                size_t a, size_t b, size_t c) {
    const size_t sizes[] = {a, b, c};
    uint32_t highest = 0;
    for (unsigned kind = 0; kind < 3; ++kind) {
        for (size_t i = 0; i < sizes[kind]; ++i) {
            uint32_t word;
            memcpy(&word, words + 4*i, 4);
            uint32_t index = (word >> 16) & 0x3ff;
            highest = index > highest ? index : highest;
            dst[i] = index | (kind << 16);
        }
        words += sizes[kind] * 4;
        dst += sizes[kind];
    }
    return highest;
}

// Only complete thin macro-tiles reach here. The validated layout supplies
// the per-axis byte offsets. Specialize fixed-width loads and stores so
// clang can use NEON without assuming alignment on the upload buffer.
#define DEFINE_STRIPS(name, rows, width, reverse)                                 \
static void name(const uint8_t *src, uint8_t *dst, size_t pitch, size_t tiles,    \
                 size_t columns, size_t height, const uint16_t *x, const uint32_t *y) { \
    const size_t strip = (rows) * (width);                                        \
    const size_t block = columns * height * (width);                              \
    for (size_t t = 0; t < tiles; ++t) {                                         \
        for (size_t r = 0; r < height; r += (rows)) {                           \
            for (size_t c = 0; c < columns; ++c) {                               \
                const size_t off = t * block + (y[r] | (size_t)x[c] * strip);    \
                const size_t lin = r * pitch + (t * columns + c) * (width);       \
                for (unsigned k = 0; k < (rows); ++k) {                          \
                    if (reverse) memcpy(dst + off + k*(width), src + lin + k*pitch, width); \
                    else memcpy(dst + lin + k*pitch, src + off + k*(width), width); \
                }                                                                \
            }                                                                    \
        }                                                                        \
    }                                                                            \
}
DEFINE_STRIPS(read4, 4, 16, 0)
DEFINE_STRIPS(read2, 2, 16, 0)
DEFINE_STRIPS(read32, 2, 32, 0)
DEFINE_STRIPS(write4, 4, 16, 1)
DEFINE_STRIPS(write2, 2, 16, 1)
DEFINE_STRIPS(write32, 2, 32, 1)

EXPORT void vodka_strips_v1(const uint8_t *src, uint8_t *dst, size_t pitch, size_t tiles,
                            size_t columns, size_t height, const uint16_t *x, const uint32_t *y,
                            uint32_t mode) {
    typedef void (*kernel)(const uint8_t *, uint8_t *, size_t, size_t, size_t, size_t,
                           const uint16_t *, const uint32_t *);
    static kernel const ops[] = {read4, read2, read32, write4, write2, write32};
    ops[mode](src, dst, pitch, tiles, columns, height, x, y);
}
