// 把抓来的画面缩到要的大小，换成编码器要的颜色。
#pragma once

#include <cstdint>
#include <vector>

#include "picture.h"

// 缩小时，原来的每个点按盖住的面积算进去，细字的笔画不会断。颜色是 BT.709，亮度 16 到 235。
class Shrinker {
public:
    Shrinker(int from_width, int from_height, int to_width, int to_height);

    // 原画面里 [first, end) 这些行变过，把受影响的部分重新算进 `to`。
    void run(const Raw& from, int first, int end, Yuv& to);

private:
    // 新的一行或一列盖住原来从 `first` 起的 `count` 个，各占多少在 `at` 起。
    struct Reach {
        int first, count, at;
    };
    static std::vector<Reach> reaches(int from, int to, std::vector<int16_t>& weights);
    const uint8_t* line(const Raw& from, int y, std::vector<uint8_t>& room);

    int from_width_, to_width_, to_height_;
    bool same_size_;
    std::vector<Reach> rows_, columns_;
    std::vector<int16_t> row_weights_;
    std::vector<uint32_t> pairs_; // 一次算两个点，两个权重并在一起
    std::vector<uint16_t> sum_;
    std::vector<uint8_t> upper_, lower_;
};

// 和上面用同样的公式，一个点一个点算，测试时拿来对。
void plain_color(int b, int g, int r, int& y, int& u, int& v);
