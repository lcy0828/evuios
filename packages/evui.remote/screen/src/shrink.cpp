#include "shrink.h"

#include <emmintrin.h>

#include <algorithm>

// BT.709，亮度 16 到 235。放大了 32768 倍，三个颜色的系数加起来正好是 0，灰色不会偏色。
namespace {
constexpr int kShift = 15, kHalf = 1 << (kShift - 1);
constexpr int kYb = 2032, kYg = 20127, kYr = 5983;
constexpr int kUb = 14392, kUg = -11094, kUr = -3298;
constexpr int kVb = -1320, kVg = -13072, kVr = 14392;

inline uint8_t clamp(int v) { return uint8_t(std::clamp(v, 0, 255)); }

inline __m128i load(const void* p) { return _mm_loadu_si128(static_cast<const __m128i*>(p)); }

inline __m128i factors(int b, int g, int r) {
    return _mm_set_epi16(0, int16_t(r), int16_t(g), int16_t(b), 0, int16_t(r), int16_t(g), int16_t(b));
}

// 每个寄存器里两个点，各有蓝、绿、红三个数。乘上系数加起来，得到四个点的结果。
inline __m128i weigh(__m128i two, __m128i next_two, __m128i f) {
    const __m128 a = _mm_castsi128_ps(_mm_madd_epi16(two, f)), b = _mm_castsi128_ps(_mm_madd_epi16(next_two, f));
    return _mm_add_epi32(_mm_castps_si128(_mm_shuffle_ps(a, b, _MM_SHUFFLE(2, 0, 2, 0))),
                         _mm_castps_si128(_mm_shuffle_ps(a, b, _MM_SHUFFLE(3, 1, 3, 1))));
}

void to_light(const uint8_t* px, int width, uint8_t* y) {
    const __m128i zero = _mm_setzero_si128(), f = factors(kYb, kYg, kYr);
    const __m128i more = _mm_set1_epi32((16 << kShift) + kHalf);
    int x = 0;
    for (; x + 16 <= width; x += 16, px += 64) {
        __m128i four[4];
        for (int i = 0; i < 4; ++i) {
            const __m128i p = load(px + i * 16);
            const __m128i v = weigh(_mm_unpacklo_epi8(p, zero), _mm_unpackhi_epi8(p, zero), f);
            four[i] = _mm_srai_epi32(_mm_add_epi32(v, more), kShift);
        }
        _mm_storeu_si128(reinterpret_cast<__m128i*>(y + x),
                         _mm_packus_epi16(_mm_packs_epi32(four[0], four[1]), _mm_packs_epi32(four[2], four[3])));
    }
    for (; x < width; ++x, px += 4) y[x] = clamp((px[0] * kYb + px[1] * kYg + px[2] * kYr + (16 << kShift) + kHalf) >> kShift);
}

// 上下两行里每四个点合成一个颜色。
void to_color(const uint8_t* up, const uint8_t* down, int width, uint8_t* u, uint8_t* v) {
    const __m128i zero = _mm_setzero_si128(), fu = factors(kUb, kUg, kUr), fv = factors(kVb, kVg, kVr);
    const __m128i more = _mm_set1_epi32((128 << (kShift + 2)) + (kHalf << 2));
    int x = 0;
    for (; x + 16 <= width; x += 16, up += 64, down += 64) {
        __m128i sum[4]; // 每个里面两个颜色，是四个点的和
        for (int i = 0; i < 4; ++i) {
            const __m128i a = load(up + i * 16), b = load(down + i * 16);
            const __m128i lo = _mm_add_epi16(_mm_unpacklo_epi8(a, zero), _mm_unpacklo_epi8(b, zero));
            const __m128i hi = _mm_add_epi16(_mm_unpackhi_epi8(a, zero), _mm_unpackhi_epi8(b, zero));
            sum[i] = _mm_add_epi16(_mm_unpacklo_epi64(lo, hi), _mm_unpackhi_epi64(lo, hi));
        }
        const auto eight = [&](__m128i f) {
            const __m128i a = _mm_srai_epi32(_mm_add_epi32(weigh(sum[0], sum[1], f), more), kShift + 2);
            const __m128i b = _mm_srai_epi32(_mm_add_epi32(weigh(sum[2], sum[3], f), more), kShift + 2);
            const __m128i both = _mm_packs_epi32(a, b);
            return _mm_packus_epi16(both, both);
        };
        _mm_storel_epi64(reinterpret_cast<__m128i*>(u + x / 2), eight(fu));
        _mm_storel_epi64(reinterpret_cast<__m128i*>(v + x / 2), eight(fv));
    }
    for (; x < width; x += 2, up += 8, down += 8) {
        const int b = up[0] + up[4] + down[0] + down[4], g = up[1] + up[5] + down[1] + down[5], r = up[2] + up[6] + down[2] + down[6];
        const auto one = [&](int fb, int fg, int fr) {
            return clamp((b * fb + g * fg + r * fr + (128 << (kShift + 2)) + (kHalf << 2)) >> (kShift + 2));
        };
        u[x / 2] = one(kUb, kUg, kUr);
        v[x / 2] = one(kVb, kVg, kVr);
    }
}

// 一行乘上它占的份量，`first` 时是第一行，后面的加上去。份量加起来是 256，正好放进 16 位。
void add_row(const uint8_t* px, int bytes, int weight, bool first, uint16_t* sum) {
    const __m128i zero = _mm_setzero_si128(), w = _mm_set1_epi16(int16_t(weight));
    for (int i = 0; i < bytes; i += 16) {
        const __m128i p = load(px + i);
        __m128i lo = _mm_mullo_epi16(_mm_unpacklo_epi8(p, zero), w), hi = _mm_mullo_epi16(_mm_unpackhi_epi8(p, zero), w);
        auto* at = reinterpret_cast<__m128i*>(sum + i);
        if (!first) {
            lo = _mm_add_epi16(lo, _mm_loadu_si128(at));
            hi = _mm_add_epi16(hi, _mm_loadu_si128(at + 1));
        }
        _mm_storeu_si128(at, lo);
        _mm_storeu_si128(at + 1, hi);
    }
}
} // namespace

void plain_color(int b, int g, int r, int& y, int& u, int& v) {
    y = clamp((b * kYb + g * kYg + r * kYr + (16 << kShift) + kHalf) >> kShift);
    u = clamp((b * kUb + g * kUg + r * kUr + (128 << kShift) + kHalf) >> kShift);
    v = clamp((b * kVb + g * kVg + r * kVr + (128 << kShift) + kHalf) >> kShift);
}

std::vector<Shrinker::Reach> Shrinker::reaches(int from, int to, std::vector<int16_t>& weights) {
    std::vector<Reach> all;
    for (int64_t i = 0; i < to; ++i) {
        // 都乘上 `to`，就不用小数：新的第 i 个从 i*from 到 (i+1)*from，原来的每个宽 `to`。
        const int64_t begin = i * from, end = begin + from;
        Reach r{int(begin / to), 0, int(weights.size())};
        int left = 256, largest = r.at;
        for (int64_t k = r.first; k * to < end; ++k) {
            const int64_t part = std::min(end, (k + 1) * to) - std::max(begin, k * to);
            const int w = int((part * 256 + from / 2) / from);
            weights.push_back(int16_t(w));
            if (w > weights[size_t(largest)]) largest = int(weights.size()) - 1;
            left -= w;
            ++r.count;
        }
        weights[size_t(largest)] = int16_t(weights[size_t(largest)] + left); // 四舍五入差的一点
        all.push_back(r);
    }
    return all;
}

Shrinker::Shrinker(int from_width, int from_height, int to_width, int to_height)
    : from_width_(from_width), to_width_(to_width), to_height_(to_height),
      same_size_(from_width == to_width && from_height == to_height) {
    rows_ = reaches(from_height, to_height, row_weights_);
    std::vector<int16_t> weights;
    columns_ = reaches(from_width, to_width, weights);
    for (Reach& c : columns_) {
        const int at = int(pairs_.size());
        for (int k = 0; k < c.count; k += 2) {
            const uint16_t a = uint16_t(weights[size_t(c.at + k)]), b = k + 1 < c.count ? uint16_t(weights[size_t(c.at + k + 1)]) : 0;
            pairs_.push_back(uint32_t(a) | uint32_t(b) << 16);
        }
        c.count = int(pairs_.size()) - at;
        c.at = at;
    }
    // 多留一点：一次读写 16 字节，最后一对可能伸出去一个点。
    sum_.resize(size_t(from_width) * 4 + 32);
    upper_.resize(size_t(to_width) * 4 + 64);
    lower_.resize(size_t(to_width) * 4 + 64);
}

const uint8_t* Shrinker::line(const Raw& from, int y, std::vector<uint8_t>& room) {
    const Reach& r = rows_[size_t(y)];
    const uint8_t* px = from.at + ptrdiff_t(from.stride) * r.first;
    if (same_size_) return px;
    for (int k = 0; k < r.count; ++k, px += from.stride) {
        // 最后不满 16 字节的几个点另外放好再读，不碰画面以外的内存。
        const int all = from_width_ * 4, most = all & ~15, weight = row_weights_[size_t(r.at + k)];
        add_row(px, most, weight, k == 0, sum_.data());
        if (most < all) {
            alignas(16) uint8_t rest[16] = {};
            std::memcpy(rest, px + most, size_t(all - most));
            add_row(rest, 16, weight, k == 0, sum_.data() + most);
        }
    }
    const __m128i half = _mm_set1_epi32(1 << 14);
    uint8_t* out = room.data();
    for (const Reach& c : columns_) {
        const uint16_t* p = sum_.data() + c.first * 4;
        const uint32_t* w = pairs_.data() + c.at;
        __m128i all = half;
        for (int k = 0; k < c.count; ++k, p += 8) {
            const __m128i two = _mm_srli_epi16(load(p), 1); // 要当有符号的数乘，先让出一位
            const __m128i mixed = _mm_unpacklo_epi16(two, _mm_srli_si128(two, 8));
            all = _mm_add_epi32(all, _mm_madd_epi16(mixed, _mm_set1_epi32(int(w[k]))));
        }
        all = _mm_srli_epi32(all, 15);
        all = _mm_packs_epi32(all, all);
        const int px4 = _mm_cvtsi128_si32(_mm_packus_epi16(all, all));
        std::memcpy(out, &px4, 4);
        out += 4;
    }
    return room.data();
}

void Shrinker::run(const Raw& from, int first, int end, Yuv& to) {
    if (first >= end) return;
    int y = int(int64_t(first) * to_height_ / from.height) & ~1;
    const int last = int(std::min<int64_t>(to_height_, (int64_t(end) * to_height_ + from.height - 1) / from.height));
    for (; y < last; y += 2) {
        const uint8_t* up = line(from, y, upper_);
        const uint8_t* down = line(from, y + 1, lower_);
        to_light(up, to_width_, to.y() + ptrdiff_t(to.stride()) * y);
        to_light(down, to_width_, to.y() + ptrdiff_t(to.stride()) * (y + 1));
        to_color(up, down, to_width_, to.u() + ptrdiff_t(to.color_stride()) * (y / 2), to.v() + ptrdiff_t(to.color_stride()) * (y / 2));
    }
}
