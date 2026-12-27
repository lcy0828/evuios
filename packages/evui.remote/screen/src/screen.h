// 抓车机屏幕上现在的样子。
#pragma once

#include <X11/Xlib.h>
#include <X11/extensions/XShm.h>

#include <cstdint>
#include <memory>
#include <string>
#include <vector>

#include "picture.h"

// 整个屏幕，包括所有窗口，不含鼠标指针。只在一个线程里用。
class CarScreen {
public:
    // 连 `$DISPLAY`，没有写时是 `:0`。连不上时是空的，原因写进 `why`。
    static std::unique_ptr<CarScreen> open(std::string& why);
    ~CarScreen();
    CarScreen(const CarScreen&) = delete;
    CarScreen& operator=(const CarScreen&) = delete;

    int width() const { return now_.width; }
    int height() const { return now_.height; }
    // 最近一次抓到的。
    const Raw& picture() const { return now_; }
    // 有新消息时可以读，给 `poll` 用。
    int fd() const { return ConnectionNumber(dpy_); }

    // 看看有没有新消息。`false`：屏幕大小变了，要从头来。
    bool listen();
    // 车机会不会告诉我们哪里变了。不会的话只能一直抓。
    bool is_told() const { return damage_ != 0 && missed_ < 2; }
    bool has_news() const { return x1_ > x0_; }

    struct Changed {
        bool ok = false;
        int first = 0, end = 0; // 变过的行，一样时没有
    };
    // 抓变过的那一块；`all` 时抓整个屏幕，顺便看看有没有漏报的。
    Changed grab(bool all);
    bool shares_memory() const { return attached_; }
    int depth() const { return depth_; }

private:
    explicit CarScreen(Display* dpy) : dpy_(dpy) {}
    bool start(std::string& why);
    bool share_memory(int mode);
    void watch();

    Display* dpy_;
    Window root_ = 0;
    Visual* visual_ = nullptr;
    int depth_ = 0;
    XShmSegmentInfo shm_{};
    bool attached_ = false;
    std::vector<uint8_t> pixels_;
    Raw now_;

    void* damage_library_ = nullptr;
    void (*forget_)(Display*, XID, XID, XID) = nullptr;
    XID damage_ = 0;
    int damage_event_ = 0;
    int missed_ = 0;
    int x0_ = 0, y0_ = 0, x1_ = 0, y1_ = 0; // 还没抓的变化
    bool resized_ = false;
};
