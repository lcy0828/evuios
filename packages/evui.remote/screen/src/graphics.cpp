#include "graphics.h"

#include <dlfcn.h>
#include <fcntl.h>
#include <unistd.h>

#include <vector>

// 只用到 libva 里的几个函数，车上不一定有这个库，所以运行时再找。
std::string graphics() {
    const auto no = [](const char* why) { return std::string("{\"why\":\"") + why + "\"}"; };
    void* va = dlopen("libva.so.2", RTLD_NOW);
    void* drm = dlopen("libva-drm.so.2", RTLD_NOW);
    if (!va || !drm) return no("没有 libva");
    const int fd = open("/dev/dri/renderD128", O_RDWR | O_CLOEXEC);
    if (fd < 0) return no("打不开显卡");
    const auto get = reinterpret_cast<void* (*)(int)>(dlsym(drm, "vaGetDisplayDRM"));
    const auto start = reinterpret_cast<int (*)(void*, int*, int*)>(dlsym(va, "vaInitialize"));
    const auto maker = reinterpret_cast<const char* (*)(void*)>(dlsym(va, "vaQueryVendorString"));
    const auto most = reinterpret_cast<int (*)(void*)>(dlsym(va, "vaMaxNumEntrypoints"));
    const auto entries = reinterpret_cast<int (*)(void*, int, int*, int*)>(dlsym(va, "vaQueryConfigEntrypoints"));
    const auto end = reinterpret_cast<int (*)(void*)>(dlsym(va, "vaTerminate"));
    if (!get || !start || !maker || !most || !entries || !end) return no("libva 里少了东西");
    void* display = get(fd);
    int major = 0, minor = 0;
    if (!display || start(display, &major, &minor) != 0) return close(fd), no("驱动没有起来");
    std::string out = "{\"maker\":\"" + std::string(maker(display) ? maker(display) : "") + "\"";
    const struct { const char* name; int id; } kinds[] = {{"h264_baseline", 13}, {"h264_main", 6}, {"h264_high", 7}, {"hevc_main", 17}};
    for (const auto& k : kinds) {
        std::vector<int> all(size_t(most(display)) + 1);
        int n = 0;
        if (entries(display, k.id, all.data(), &n) != 0) n = 0;
        bool reads = false, writes = false;
        for (int i = 0; i < n; ++i) reads |= all[size_t(i)] == 1, writes |= all[size_t(i)] == 6 || all[size_t(i)] == 8;
        out += std::string(",\"") + k.name + "\":\"" + (writes ? "能压" : reads ? "只能解" : "没有") + "\"";
    }
    end(display);
    close(fd);
    return out + "}";
}
