// 把一张张画面压成 H.264。
#pragma once

#include <cstdint>
#include <memory>
#include <string>
#include <vector>

#include "picture.h"

class Encoder {
public:
    virtual ~Encoder() = default;
    virtual const char* name() const = 0;
    // 压一张，接在 `out` 后面，带起始码。`key` 时要一张不靠前面也能看的，返回时是实际是不是。
    virtual bool encode(const Yuv& picture, uint32_t at_ms, bool& key, std::vector<uint8_t>& out) = 0;
    virtual void set_kbps(int kbps) = 0;
    virtual void set_fps(int fps) = 0;
};

struct Wish {
    int width = 1280, height = 800, fps = 30, kbps = 2500;
};

// 用处理器压，哪台车都能用。以后加显卡的，只要再有一个这样的函数。
std::unique_ptr<Encoder> software_encoder(const Wish& wish, std::string& why);
