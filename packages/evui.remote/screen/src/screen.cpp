#include "screen.h"

#include <X11/Xutil.h>
#include <dlfcn.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <unistd.h>

#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <cstring>

namespace {
bool g_refused = false;

int on_error(Display*, XErrorEvent*) {
    g_refused = true;
    return 0;
}

// 车机的画面程序退出了。Xlib 在这以后什么都做不了。
int on_lost(Display*) {
    static const char said[] = "车机的画面断开了\n";
    [[maybe_unused]] const auto n = write(2, said, sizeof said - 1);
    _exit(3);
}

// libXdamage 里的一小部分。车上不一定有这个库，所以运行时再找。
struct DamageEvent {
    int type;
    unsigned long serial;
    Bool send_event;
    Display* display;
    Drawable drawable;
    XID damage;
    int level;
    Bool more;
    Time timestamp;
    XRectangle area, geometry;
};
constexpr int kReportBoundingBox = 2;
} // namespace

std::unique_ptr<CarScreen> CarScreen::open(std::string& why) {
    const char* name = std::getenv("DISPLAY");
    if (!name || !*name) name = ":0";
    Display* dpy = XOpenDisplay(name);
    if (!dpy) {
        why = std::string("连不上车机的画面（") + name + "）";
        return nullptr;
    }
    XSetErrorHandler(on_error);
    XSetIOErrorHandler(on_lost);
    std::unique_ptr<CarScreen> s(new CarScreen(dpy));
    if (!s->start(why)) return nullptr;
    return s;
}

bool CarScreen::start(std::string& why) {
    root_ = DefaultRootWindow(dpy_);
    XWindowAttributes a;
    if (!XGetWindowAttributes(dpy_, root_, &a)) {
        why = "读不到屏幕的大小";
        return false;
    }
    visual_ = a.visual;
    depth_ = a.depth;
    if ((depth_ != 24 && depth_ != 32) || visual_->red_mask != 0xff0000 || visual_->green_mask != 0xff00 || visual_->blue_mask != 0xff ||
        ImageByteOrder(dpy_) != LSBFirst) {
        why = "屏幕的颜色格式没见过：" + std::to_string(depth_) + " 位";
        return false;
    }
    now_.width = a.width;
    now_.height = a.height;
    now_.stride = a.width * 4;
    pixels_.assign(size_t(now_.stride) * size_t(a.height), 0);
    now_.at = pixels_.data();
    // 不给其他用户读屏幕的权限。X 服务不能共用私有内存时走 XGetImage。
    if (XShmQueryExtension(dpy_)) share_memory(0600);
    watch();
    XSelectInput(dpy_, root_, StructureNotifyMask);
    return true;
}

bool CarScreen::share_memory(int mode) {
    shm_.shmid = shmget(IPC_PRIVATE, pixels_.size(), IPC_CREAT | mode);
    if (shm_.shmid < 0) return false;
    shm_.shmaddr = static_cast<char*>(shmat(shm_.shmid, nullptr, 0));
    shm_.readOnly = False;
    if (shm_.shmaddr != reinterpret_cast<char*>(-1)) {
        XSync(dpy_, False);
        g_refused = false;
        attached_ = XShmAttach(dpy_, &shm_);
        XSync(dpy_, False);
        attached_ = attached_ && !g_refused;
    }
    // 两边都接上了，现在就说不要了：程序不管怎么结束，都不会留下它。
    shmctl(shm_.shmid, IPC_RMID, nullptr);
    if (!attached_ && shm_.shmaddr != reinterpret_cast<char*>(-1)) shmdt(shm_.shmaddr);
    return attached_;
}

void CarScreen::watch() {
    damage_library_ = dlopen("libXdamage.so.1", RTLD_NOW | RTLD_LOCAL);
    if (!damage_library_) return;
    const auto has = reinterpret_cast<Bool (*)(Display*, int*, int*)>(dlsym(damage_library_, "XDamageQueryExtension"));
    const auto agree = reinterpret_cast<Status (*)(Display*, int*, int*)>(dlsym(damage_library_, "XDamageQueryVersion"));
    const auto create = reinterpret_cast<XID (*)(Display*, Drawable, int)>(dlsym(damage_library_, "XDamageCreate"));
    forget_ = reinterpret_cast<void (*)(Display*, XID, XID, XID)>(dlsym(damage_library_, "XDamageSubtract"));
    int error = 0, major = 1, minor = 1;
    if (!has || !agree || !create || !forget_ || !has(dpy_, &damage_event_, &error) || !agree(dpy_, &major, &minor)) return;
    g_refused = false;
    damage_ = create(dpy_, root_, kReportBoundingBox);
    XSync(dpy_, False);
    if (g_refused) damage_ = 0;
}

CarScreen::~CarScreen() {
    if (attached_) {
        XShmDetach(dpy_, &shm_);
        XSync(dpy_, False);
        shmdt(shm_.shmaddr);
    }
    XCloseDisplay(dpy_);
    if (damage_library_) dlclose(damage_library_);
}

bool CarScreen::listen() {
    while (XPending(dpy_)) {
        XEvent e;
        XNextEvent(dpy_, &e);
        if (damage_ && e.type == damage_event_) {
            const XRectangle a = reinterpret_cast<const DamageEvent&>(e).area;
            const int x0 = std::max(0, int(a.x)), y0 = std::max(0, int(a.y));
            const int x1 = std::min(now_.width, a.x + a.width), y1 = std::min(now_.height, a.y + a.height);
            if (x1 <= x0 || y1 <= y0) continue;
            if (!has_news()) {
                x0_ = x0, y0_ = y0, x1_ = x1, y1_ = y1;
            } else {
                x0_ = std::min(x0_, x0), y0_ = std::min(y0_, y0), x1_ = std::max(x1_, x1), y1_ = std::max(y1_, y1);
            }
        } else if (e.type == ConfigureNotify && e.xconfigure.window == root_) {
            resized_ |= e.xconfigure.width != now_.width || e.xconfigure.height != now_.height;
        }
    }
    return !resized_;
}

CarScreen::Changed CarScreen::grab(bool all) {
    const bool was_told = has_news();
    if (all || !was_told) x0_ = y0_ = 0, x1_ = now_.width, y1_ = now_.height;
    const int x = x0_, y = y0_, w = x1_ - x0_, h = y1_ - y0_;
    // 先说知道了再抓：这中间又变的会重新告诉我们，不会漏掉。
    if (damage_) forget_(dpy_, damage_, None, None);
    x0_ = y0_ = x1_ = y1_ = 0;

    Changed c;
    g_refused = false;
    XImage* image = nullptr;
    if (attached_) {
        image = XShmCreateImage(dpy_, visual_, unsigned(depth_), ZPixmap, shm_.shmaddr, &shm_, unsigned(w), unsigned(h));
        c.ok = image && image->bits_per_pixel == 32 && XShmGetImage(dpy_, root_, image, x, y, AllPlanes) && !g_refused;
    } else {
        image = XGetImage(dpy_, root_, x, y, unsigned(w), unsigned(h), AllPlanes, ZPixmap);
        c.ok = image && image->bits_per_pixel == 32 && !g_refused;
    }
    if (c.ok) {
        const uint8_t* from = reinterpret_cast<const uint8_t*>(image->data);
        uint8_t* to = pixels_.data() + ptrdiff_t(now_.stride) * y + x * 4;
        for (int i = 0; i < h; ++i, from += image->bytes_per_line, to += now_.stride) {
            if (std::memcmp(from, to, size_t(w) * 4) == 0) continue;
            std::memcpy(to, from, size_t(w) * 4);
            if (c.first == c.end) c.first = y + i;
            c.end = y + i + 1;
        }
    }
    if (image) {
        if (attached_) image->data = nullptr; // 那是共用的内存
        XDestroyImage(image);
    }
    // 没人告诉我们，画面却变了。抓的同时刚好变了的不算，消息就在后面。
    if (c.ok && all && !was_told && damage_ && c.end > c.first) {
        listen();
        missed_ = has_news() ? missed_ : missed_ + 1;
    }
    return c;
}
