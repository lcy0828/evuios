#pragma once
// MIT License - EvuiOS Native QtCar Bridge
// Runtime ELF NT_GNU_BUILD_ID guard for Tesla INFOZ `2026.26.300.12` (`QtCar`, Qt 4.8.7).

#include <cstdint>
#include <cstring>
#include <string_view>

#if defined(__linux__)
#include <elf.h>
#include <link.h>
#endif

namespace evuios::qtcar {

struct ExpectedBuildIds {
    std::string_view qtcar_gui_hex;
    std::string_view qtcar_framework_hex;
    std::string_view qtcore_hex;
};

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

struct MatchCtx {
    ExpectedBuildIds expected;
    bool gui_ok = false;
    bool fw_ok = false;
    bool qt_ok = false;
    bool bad = false;
};

inline int phdr_cb(dl_phdr_info* info, size_t, void* data) noexcept {
    auto* ctx = static_cast<MatchCtx*>(data);
    if (!info->dlpi_name || !info->dlpi_name[0]) return 0;
    std::string_view p(info->dlpi_name);
    char hex[41]{};
    if (p.find("libQtCarGUI.so") != std::string_view::npos) {
        if (read_gnu_build_id(info, hex) && ctx->expected.qtcar_gui_hex == hex) ctx->gui_ok = true;
        else ctx->bad = true;
    } else if (p.find("libQtCarUIFramework.so") != std::string_view::npos) {
        if (read_gnu_build_id(info, hex) && ctx->expected.qtcar_framework_hex == hex) ctx->fw_ok = true;
        else ctx->bad = true;
    } else if (p.find("libQtCore.so.4") != std::string_view::npos) {
        if (read_gnu_build_id(info, hex) && ctx->expected.qtcore_hex == hex) ctx->qt_ok = true;
        else ctx->bad = true;
    }
    return ctx->bad ? 1 : 0;
}

} // namespace detail

inline bool verify_qtcar_build_ids(const ExpectedBuildIds& expected) noexcept {
    detail::MatchCtx ctx{expected};
    dl_iterate_phdr(detail::phdr_cb, &ctx);
    return !ctx.bad && ctx.gui_ok && ctx.fw_ok && ctx.qt_ok;
}
#endif

} // namespace evuios::qtcar
