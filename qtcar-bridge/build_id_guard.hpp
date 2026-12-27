#pragma once
// EvuiOS native QtCar bridge.
// Reads which build of the car's interface (`QtCar`, Qt 4.8.7) we are loaded into.

#include <cstdint>
#include <cstring>
#include <string_view>

#include "car_table.hpp"

#if defined(__linux__)
#include <elf.h>
#include <link.h>
#endif

namespace evuios::qtcar {

#if defined(__linux__)
namespace detail {

inline void to_hex40(const uint8_t* src, char out[41]) noexcept {
    static constexpr char kHex[] = "0123456789abcdef";
    for (size_t i = 0; i < 20; ++i) {
        out[i * 2] = kHex[(src[i] >> 4) & 0x0F];
        out[i * 2 + 1] = kHex[src[i] & 0x0F];
    }
    out[40] = '\0';
}

inline bool read_gnu_build_id(const dl_phdr_info* info, char out[41]) noexcept {
    for (int i = 0; i < info->dlpi_phnum; ++i) {
        const auto& ph = info->dlpi_phdr[i];
        if (ph.p_type != PT_NOTE || ph.p_memsz < 36) continue;
        const auto* ptr = reinterpret_cast<const uint8_t*>(info->dlpi_addr + ph.p_vaddr);
        const auto* end = ptr + ph.p_memsz;
        while (ptr + sizeof(Elf64_Nhdr) <= end) {
            const auto* nh = reinterpret_cast<const Elf64_Nhdr*>(ptr);
            ptr += sizeof(Elf64_Nhdr);
            const size_t n_al = (nh->n_namesz + 3U) & ~size_t(3U);
            const size_t d_al = (nh->n_descsz + 3U) & ~size_t(3U);
            if (ptr + n_al + d_al > end) break;
            if (nh->n_type == NT_GNU_BUILD_ID && nh->n_namesz == 4 &&
                std::memcmp(ptr, "GNU\0", 4) == 0 && nh->n_descsz == 20) {
                to_hex40(ptr + n_al, out);
                return true;
            }
            ptr += n_al + d_al;
        }
    }
    return false;
}

struct FindCtx {
    HostBuildIds ids;
    bool bad = false;
};

inline int phdr_cb(dl_phdr_info* info, size_t, void* data) noexcept {
    auto* ctx = static_cast<FindCtx*>(data);
    if (!info->dlpi_name || !info->dlpi_name[0]) return 0;
    const std::string_view p(info->dlpi_name);
    char* out = p.find("libQtCarGUI.so") != p.npos          ? ctx->ids.gui
                : p.find("libQtCarUIFramework.so") != p.npos ? ctx->ids.framework
                : p.find("libQtCore.so.4") != p.npos         ? ctx->ids.qt
                                                             : nullptr;
    if (!out) return 0;
    // The same library twice: nobody knows which one is used.
    ctx->bad = out[0] != '\0' || !read_gnu_build_id(info, out);
    return ctx->bad ? 1 : 0;
}

} // namespace detail

inline bool read_host_build_ids(HostBuildIds& out) noexcept {
    detail::FindCtx ctx;
    dl_iterate_phdr(detail::phdr_cb, &ctx);
    out = ctx.ids;
    return !ctx.bad && out.gui[0] && out.framework[0] && out.qt[0];
}
#endif

} // namespace evuios::qtcar
