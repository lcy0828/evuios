// 抓车机屏幕，压成 H.264，按 EVH2 格式写到标准输出。
#include <fcntl.h>
#include <poll.h>
#include <sys/resource.h>
#include <unistd.h>

#include <algorithm>
#include <chrono>
#include <cmath>
#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <cstring>

#include "encoder.h"
#include "graphics.h"
#include "screen.h"
#include "shrink.h"

namespace {
using Clock = std::chrono::steady_clock;
double ms_since(Clock::time_point t) { return std::chrono::duration<double, std::milli>(Clock::now() - t).count(); }

// 画面没变时也要让看的人知道还连着。
constexpr double kStillAlive = 900;
constexpr double kKeyEvery = 4000;
// 车机说了哪里变了就只抓那里，隔一会儿整个抓一遍，防着它漏说。
constexpr double kWholeEvery = 2000;
// 抓屏时车机的画面要等着，最多占它这么多时间。
constexpr double kBusy = 0.3;

bool send(const void* data, size_t size) {
    const char* at = static_cast<const char*>(data);
    while (size) {
        const ssize_t n = write(1, at, size);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return false;
        at += n;
        size -= size_t(n);
    }
    return true;
}

void put32(uint8_t* at, uint32_t v) { at[0] = uint8_t(v >> 24), at[1] = uint8_t(v >> 16), at[2] = uint8_t(v >> 8), at[3] = uint8_t(v); }

// 编码名里的三个数在关键帧开头的 SPS 里。
bool send_header(const std::vector<uint8_t>& key) {
    for (size_t i = 0; i + 7 < key.size(); ++i) {
        if (key[i] || key[i + 1] || key[i + 2] != 1 || (key[i + 3] & 31) != 7) continue;
        char h[17] = "EVH2\x0b";
        std::snprintf(h + 5, 12, "avc1.%02x%02x%02x", key[i + 4], key[i + 5], key[i + 6]);
        return send(h, 16);
    }
    return false;
}

// 和屏幕一样的长宽比，点数和要的差不多，不放大。竖着的屏幕也清楚。
void fit(const CarScreen& s, Wish& w) {
    const double by = std::min(1.0, std::sqrt(double(w.width) * w.height / (double(s.width()) * s.height())));
    w.width = std::max(64, int(std::lround(s.width() * by / 2)) * 2);
    w.height = std::max(64, int(std::lround(s.height() * by / 2)) * 2);
}

struct Commands {
    std::string rest;
    bool key = false, ended = false;
    int kbps = 0, fps = 0;

    void read_more() {
        char b[512];
        const ssize_t n = read(0, b, sizeof b);
        if (n <= 0) {
            ended = n == 0 || (errno != EINTR && errno != EAGAIN);
            return;
        }
        rest.append(b, size_t(n));
        for (size_t end; (end = rest.find('\n')) != std::string::npos; rest.erase(0, end + 1)) {
            const std::string line = rest.substr(0, end);
            if (line == "key") key = true;
            else if (line.starts_with("kbps ")) kbps = std::clamp(std::atoi(line.c_str() + 5), 100, 20000);
            else if (line.starts_with("fps ")) fps = std::clamp(std::atoi(line.c_str() + 4), 1, 60);
        }
        if (rest.size() > 4096) rest.clear();
    }
};

int show(Wish wish) {
    std::string why;
    const auto screen = CarScreen::open(why);
    if (!screen) return std::fprintf(stderr, "%s\n", why.c_str()), 2;
    fit(*screen, wish);
    const auto encoder = software_encoder(wish, why);
    if (!encoder) return std::fprintf(stderr, "%s\n", why.c_str()), 2;
    std::fprintf(stderr, "{\"encoder\":\"%s\",\"screen\":[%d,%d],\"size\":[%d,%d]}\n", encoder->name(), screen->width(), screen->height(), wish.width, wish.height);

    Shrinker shrink(screen->width(), screen->height(), wish.width, wish.height);
    Yuv picture(wish.width, wish.height);
    std::vector<uint8_t> out;
    Commands ask;
    const auto start = Clock::now();
    double sent = -1e9, key_at = -1e9, whole_at = -1e9, next = 0, grab_ms = 0;
    bool headed = false, slow = false;
    int fps = wish.fps;

    for (;;) {
        const double wait = std::max(0.0, next - ms_since(start));
        pollfd of[] = {{0, POLLIN, 0}, {screen->fd(), POLLIN, 0}};
        // 没到时间时，画面的消息先放着，只听命令。
        if (poll(of, wait > 0 ? 1 : 2, wait > 0 ? int(std::ceil(wait)) : 200) > 0 && of[0].revents) ask.read_more();
        if (ask.ended) return 0;
        if (!screen->listen()) return std::fprintf(stderr, "屏幕的大小变了\n"), 4;
        if (ask.kbps) encoder->set_kbps(ask.kbps), ask.kbps = 0;
        if (ask.fps) encoder->set_fps(ask.fps), fps = ask.fps, ask.fps = 0;
        double now = ms_since(start);
        if (now < next && !ask.key) continue;

        const bool whole = !screen->is_told() || now - whole_at >= kWholeEvery || !headed;
        const bool due = now - sent >= kStillAlive || ask.key || !headed;
        if (!whole && !screen->has_news() && !due) {
            next = now + 1000.0 / fps;
            continue;
        }
        CarScreen::Changed changed;
        if (whole || screen->has_news()) {
            const auto t = Clock::now();
            changed = screen->grab(whole);
            grab_ms += (ms_since(t) - grab_ms) * 0.2;
            if (whole) whole_at = now;
            if (!changed.ok) return std::fprintf(stderr, "抓不到车机的画面\n"), 3;
        }
        next = now + std::max(1000.0 / fps, grab_ms / kBusy);
        if (!slow && grab_ms / kBusy > 1000.0 / fps * 1.5) {
            slow = true;
            std::fprintf(stderr, "抓一次要 %.0f 毫秒，每秒最多 %.0f 帧\n", grab_ms, kBusy * 1000 / grab_ms);
        }
        const bool moved = changed.end > changed.first;
        if (moved || !headed) shrink.run(screen->picture(), headed ? changed.first : 0, headed ? changed.end : screen->height(), picture);
        if (!moved && !due) continue;

        bool key = ask.key || !headed || (moved && now - key_at >= kKeyEvery);
        ask.key = false;
        const uint32_t at = uint32_t(now);
        out.assign(9, 0);
        if (!encoder->encode(picture, at, key, out)) return std::fprintf(stderr, "没有压成功\n"), 3;
        if (out.size() == 9) continue;
        if (!headed && !(key && send_header(out))) return std::fprintf(stderr, "第一帧不是关键帧\n"), 3;
        headed = true;
        if (key) key_at = now;
        sent = now;
        put32(out.data(), uint32_t(out.size() - 9));
        out[4] = key;
        put32(out.data() + 5, at);
        if (!send(out.data(), out.size())) return 0; // 没有人看了
    }
}

// 上车看一眼用：什么都不改，也不留下东西。
int probe() {
    std::string why;
    std::printf("{\"graphics\":%s", graphics().c_str());
    const auto screen = CarScreen::open(why);
    if (!screen) return std::printf(",\"screen\":null,\"why\":\"%s\"}\n", why.c_str()), 0;
    std::vector<double> grabs, packs;
    for (int i = 0; i < 12; ++i) {
        const auto t = Clock::now();
        if (!screen->grab(true).ok) break;
        grabs.push_back(ms_since(t));
        usleep(30000);
    }
    const Raw& p = screen->picture();
    double light = 0;
    for (int y = 0; y < p.height; y += 7)
        for (int x = 0; x < p.width; x += 7) light += p.at[y * p.stride + x * 4 + 1];
    light /= double((p.height + 6) / 7) * ((p.width + 6) / 7);
    Wish w;
    fit(*screen, w);
    if (const auto e = software_encoder(w, why)) {
        Shrinker shrink(p.width, p.height, w.width, w.height);
        Yuv yuv(w.width, w.height);
        std::vector<uint8_t> out;
        for (int i = 0; i < 20; ++i) {
            const auto t = Clock::now();
            shrink.run(p, 0, p.height, yuv);
            bool key = i == 0;
            out.clear();
            e->encode(yuv, uint32_t(i * 33), key, out);
            packs.push_back(ms_since(t));
        }
    }
    const auto middle = [](std::vector<double>& v) { std::sort(v.begin(), v.end()); return v.empty() ? -1 : v[v.size() / 2]; };
    std::printf(",\"screen\":[%d,%d],\"depth\":%d,\"shared_memory\":%s,\"told_changes\":%s,\"grab_ms\":%.1f,\"encode_ms\":%.1f,\"light\":%.1f}\n", p.width, p.height,
                screen->depth(), screen->shares_memory() ? "true" : "false", screen->is_told() ? "true" : "false", middle(grabs), middle(packs), light);
    return 0;
}
} // namespace

int main(int argc, char** argv) {
    std::signal(SIGPIPE, SIG_IGN);
    // 车机自己的画面先走。
    setpriority(PRIO_PROCESS, 0, 5);
    Wish w;
    for (int i = 1; i < argc; ++i) {
        const auto value = [&] { return i + 1 < argc ? argv[++i] : ""; };
        if (!std::strcmp(argv[i], "--probe")) return probe();
        else if (!std::strcmp(argv[i], "--size")) { if (std::sscanf(value(), "%dx%d", &w.width, &w.height) != 2) w.width = 0; }
        else if (!std::strcmp(argv[i], "--fps")) w.fps = std::atoi(value());
        else if (!std::strcmp(argv[i], "--kbps")) w.kbps = std::atoi(value());
        else return std::fprintf(stderr, "不认识 %s\n", argv[i]), 64;
    }
    if (w.width < 64 || w.height < 64 || w.width > 4096 || w.height > 4096 || w.fps < 1 || w.fps > 60 || w.kbps < 100 || w.kbps > 20000)
        return std::fprintf(stderr, "用法：screen --size 1280x800 --fps 30 --kbps 2500，或者 screen --probe\n"), 64;
    return show(w);
}
