// 画面在内存里的两种样子。
#pragma once

#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <utility>

// 抓来的原样：每个点 4 字节，依次是蓝、绿、红和一个没用的。
struct Raw {
    const uint8_t* at = nullptr;
    int width = 0, height = 0, stride = 0;
};

// 要压的：一份亮度，两份长宽各一半的颜色（I420）。宽和高都是偶数。
class Yuv {
public:
    Yuv(int width, int height)
        : width_(width), height_(height), stride_((width + 63) & ~63), bytes_(size_t(stride_) * height * 3 / 2),
          at_(static_cast<uint8_t*>(std::aligned_alloc(64, (bytes_ + 63) & ~size_t(63)))) {
        if (!at_) std::abort();
        std::memset(at_, 16, size_t(stride_) * height);
        std::memset(u(), 128, bytes_ - size_t(stride_) * height);
    }
    ~Yuv() { std::free(at_); }
    Yuv(const Yuv&) = delete;
    Yuv& operator=(const Yuv&) = delete;

    int width() const { return width_; }
    int height() const { return height_; }
    int stride() const { return stride_; }
    int color_stride() const { return stride_ / 2; }
    uint8_t* y() const { return at_; }
    uint8_t* u() const { return at_ + size_t(stride_) * height_; }
    uint8_t* v() const { return u() + size_t(stride_ / 2) * (height_ / 2); }

    // 两张一样大。
    void copy_from(const Yuv& o) { std::memcpy(at_, o.at_, bytes_); }
    void swap(Yuv& o) { std::swap(at_, o.at_); }

private:
    int width_, height_, stride_;
    size_t bytes_;
    uint8_t* at_;
};
