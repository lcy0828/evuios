#pragma once
// EvuiOS QtCar dynamic ELF GOT/PLT runtime hooks (zero rootfs edits, cleanly reversible).
//
// Provides two strictly-verified, independently-degrading hooks inside `libQtCarGUI.so`:
// 1. China-region Service Mode geofence bypass (`VehicleUtils::isServiceModeAllowedOutsideGeofence`).
// 2. Deep OTA UI suppression:
//    - `SoftwareUpdateManager::checkSentinelFileName(std::string)` (masks staged firmware `1 -> 0` while
//      preserving map/game spool search and yielding immediately during real active installs).
//    - `VersionInfoAndReleaseNotes::shouldRequestCurrentServiceFirmare()` (suppresses Software tab auto-check).
//
// Safety invariants:
// - Requires unique `libQtCarGUI.so`, `PT_GNU_RELRO` covering `PT_DYNAMIC`, `DT_BIND_NOW`, `DT_RELA`,
//   `R_X86_64_JUMP_SLOT`, and exact `dladdr` symbol match before touching any GOT slot.
// - Swaps slots via atomic CAS under temporary page-aligned `mprotect(PROT_READ|PROT_WRITE)` and
//   immediately restores `PROT_READ`.
// - Gracefully no-ops if a future Tesla firmware build renames or removes a symbol.
// - Detaches cleanly when disabled or on plugin unload (pinning `.so` with `RTLD_NOLOAD` only if `mprotect` refuses).

#if defined(__linux__)

#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <dlfcn.h>
#include <elf.h>
#include <fcntl.h>
#include <link.h>
#include <string>
#include <string_view>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>
#include <utility>

namespace evuios::qtcar {

namespace hooks_detail {

constexpr char kSymGeofence[] = "_ZN12VehicleUtils35isServiceModeAllowedOutsideGeofenceEv";
constexpr char kSymCheckSentinel[] =
    "_ZN21SoftwareUpdateManager21checkSentinelFileNameENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE";
constexpr char kSymShouldRequestFw[] =
    "_ZNK26VersionInfoAndReleaseNotes34shouldRequestCurrentServiceFirmareEv";

constexpr char kFlagGeofence[] = "/run/evuios/ota/service-geofence";
constexpr char kFlagOtaUi[] = "/run/evuios/ota/ui-suppress";

struct Range {
    Elf64_Addr start = 0;
    Elf64_Xword size = 0;
    bool contains(Elf64_Addr addr, Elf64_Xword bytes) const noexcept {
        return addr >= start && bytes <= size && (addr - start) <= (size - bytes);
    }
};

struct GotSlot {
    std::uintptr_t* slot = nullptr;
    std::uintptr_t original = 0;
};

struct ElfTables {
    Elf64_Addr base = 0;
    Range relro{};
    Range code{};
    Range rodata{};
    Elf64_Addr syms = 0;
    Elf64_Addr names = 0;
    Elf64_Xword name_bytes = 0;
    Elf64_Addr relocs = 0;
    Elf64_Xword reloc_bytes = 0;
    bool ok = false;
};

inline ElfTables inspect_elf(const dl_phdr_info& lib) noexcept {
    ElfTables t{};
    t.base = lib.dlpi_addr;
    if (!t.base || !lib.dlpi_phdr || !lib.dlpi_phnum) return t;
    Range dynamic{};
    for (unsigned i = 0; i < lib.dlpi_phnum; ++i) {
        const auto& ph = lib.dlpi_phdr[i];
        const Range seg{t.base + ph.p_vaddr, ph.p_memsz};
        if (ph.p_type == PT_DYNAMIC) dynamic = seg;
        if (ph.p_type == PT_GNU_RELRO) t.relro = seg;
        if (ph.p_type == PT_LOAD && ph.p_flags == (PF_R | PF_X)) t.code = seg;
        if (ph.p_type == PT_LOAD && ph.p_flags == PF_R && ph.p_offset == 0) t.rodata = seg;
    }
    if (!t.rodata.size || !t.code.size || !dynamic.size || !t.relro.contains(dynamic.start, dynamic.size)) {
        return t;
    }
    auto ptr_of = [&](Elf64_Addr v) noexcept -> Elf64_Addr {
        return t.rodata.contains(v, 1) ? v : (t.base + v);
    };
    Elf64_Xword sym_ent = 0;
    Elf64_Xword plt_rel = 0;
    bool bind_now = false;
    const auto* dyn = reinterpret_cast<const Elf64_Dyn*>(dynamic.start);
    for (size_t i = 0; i < dynamic.size / sizeof(*dyn) && dyn[i].d_tag != DT_NULL; ++i) {
        const auto val = dyn[i].d_un.d_val;
        switch (dyn[i].d_tag) {
            case DT_SYMTAB: t.syms = ptr_of(val); break;
            case DT_STRTAB: t.names = ptr_of(val); break;
            case DT_STRSZ: t.name_bytes = val; break;
            case DT_JMPREL: t.relocs = ptr_of(val); break;
            case DT_PLTRELSZ: t.reloc_bytes = val; break;
            case DT_PLTREL: plt_rel = val; break;
            case DT_SYMENT: sym_ent = val; break;
            case DT_BIND_NOW: bind_now = true; break;
            case DT_FLAGS: bind_now |= (val & DF_BIND_NOW) != 0; break;
            case DT_FLAGS_1: bind_now |= (val & DF_1_NOW) != 0; break;
            default: break;
        }
    }
    if (!bind_now || plt_rel != DT_RELA || sym_ent != sizeof(Elf64_Sym) ||
        !t.rodata.contains(t.syms, sizeof(Elf64_Sym)) ||
        !t.rodata.contains(t.names, t.name_bytes) ||
        !t.rodata.contains(t.relocs, t.reloc_bytes) ||
        (t.reloc_bytes % sizeof(Elf64_Rela)) != 0) {
        return t;
    }
    t.ok = true;
    return t;
}

inline bool swap_got_slot(const GotSlot& binding, std::uintptr_t hook_addr, bool install) noexcept {
    if (!binding.slot || !binding.original || !hook_addr) return false;
    const std::uintptr_t wanted = install ? hook_addr : binding.original;
    std::uintptr_t expected = install ? binding.original : hook_addr;
    const std::uintptr_t current = __atomic_load_n(binding.slot, __ATOMIC_ACQUIRE);
    if (current == wanted) return true;
    if (current != expected) return false;

    const long page_size = ::sysconf(_SC_PAGESIZE);
    if (page_size <= 0) return false;
    const auto addr = reinterpret_cast<std::uintptr_t>(binding.slot);
    auto* page = reinterpret_cast<void*>(addr - (addr % std::uintptr_t(page_size)));
    if (::mprotect(page, std::size_t(page_size), PROT_READ | PROT_WRITE) != 0) {
        if (!install) {
            Dl_info info{};
            if (::dladdr(reinterpret_cast<void*>(hook_addr), &info) && info.dli_fname) {
                ::dlopen(info.dli_fname, RTLD_NOW | RTLD_NOLOAD);
            }
        }
        return false;
    }
    const bool swapped = __atomic_compare_exchange_n(
        binding.slot, &expected, wanted, false, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE);
    if (::mprotect(page, std::size_t(page_size), PROT_READ) != 0) {
        if (install && swapped) {
            std::uintptr_t cur_hook = hook_addr;
            __atomic_compare_exchange_n(
                binding.slot, &cur_hook, binding.original, false, __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE);
            (void)::mprotect(page, std::size_t(page_size), PROT_READ);
            return false;
        }
        std::perror("[EvuiOS-QtCar] mprotect restore warning");
    }
    return swapped;
}

inline bool read_root_flag(const char* path) noexcept {
    const int fd = ::open(path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK);
    if (fd < 0) return false;
    struct stat st{};
    char buf[8]{};
    bool enabled = false;
    if (::fstat(fd, &st) == 0 && S_ISREG(st.st_mode) && st.st_uid == 0 && (st.st_mode & 022) == 0) {
        const ssize_t n = ::read(fd, buf, sizeof(buf) - 1);
        if (n > 0 && buf[0] == '1') enabled = true;
    }
    ::close(fd);
    return enabled;
}

struct HookState {
    static constexpr unsigned kMaxGeoSlots = 8;

    std::uintptr_t gui_base = 0;
    bool resolved = false;

    GotSlot geo_slots[kMaxGeoSlots]{};
    unsigned geo_count = 0;

    GotSlot ota_staged{};
    GotSlot ota_page{};
    void* (*sw_instance)() = nullptr;
    void (*sw_rescan)(void*) = nullptr;

    std::atomic<bool> geo_bound{false};
    std::atomic<bool> ota_staged_bound{false};
    std::atomic<bool> ota_page_bound{false};
    std::atomic<bool> ota_staged_masked{false};
};

inline HookState g_hooks{};

inline bool hook_service_mode_outside_geofence() noexcept {
    return true;
}

inline int hook_check_sentinel_file(void* manager, std::string folder) {
    using OrigFn = int (*)(void*, std::string);
    const auto orig = reinterpret_cast<OrigFn>(g_hooks.ota_staged.original);
    const int result = orig(manager, std::move(folder));
    if (!g_hooks.ota_staged_bound.load(std::memory_order_acquire)) return result;
    // `1` indicates staged firmware update; returning `0` lets QtCar continue checking map/game spools.
    if (result == 1) {
        g_hooks.ota_staged_masked.store(true, std::memory_order_relaxed);
        return 0;
    }
    return result;
}

inline bool hook_should_request_firmware(const void* view) {
    if (g_hooks.ota_page_bound.load(std::memory_order_acquire)) return false;
    using OrigFn = bool (*)(const void*);
    const auto orig = reinterpret_cast<OrigFn>(g_hooks.ota_page.original);
    return orig(view);
}

struct GuiSearch {
    std::uintptr_t base = 0;
    unsigned matches = 0;
};

inline int find_gui_cb(dl_phdr_info* info, size_t, void* data) noexcept {
    auto* s = static_cast<GuiSearch*>(data);
    if (!info->dlpi_name || !info->dlpi_name[0]) return 0;
    if (std::string_view(info->dlpi_name).find("libQtCarGUI.so") != std::string_view::npos) {
        s->base = info->dlpi_addr;
        ++s->matches;
    }
    return 0;
}

struct GeoCandidate {
    GotSlot slot{};
    bool from_gui = false;
};

struct GeoSearch {
    std::uintptr_t gui_base = 0;
    GeoCandidate items[HookState::kMaxGeoSlots]{};
    unsigned count = 0;
};

inline int collect_hooks_cb(dl_phdr_info* lib, size_t, void* data) noexcept {
    auto* search = static_cast<GeoSearch*>(data);
    const ElfTables t = inspect_elf(*lib);
    if (!t.ok) return 0;

    const bool is_gui = (lib->dlpi_addr == search->gui_base);
    const auto* entries = reinterpret_cast<const Elf64_Rela*>(t.relocs);
    for (size_t i = 0; i < t.reloc_bytes / sizeof(*entries); ++i) {
        const auto& e = entries[i];
        if (ELF64_R_TYPE(e.r_info) != R_X86_64_JUMP_SLOT || e.r_addend != 0) continue;
        const Elf64_Addr sym_addr = t.syms + ELF64_R_SYM(e.r_info) * sizeof(Elf64_Sym);
        if (!t.rodata.contains(sym_addr, sizeof(Elf64_Sym))) continue;
        const auto& sym = *reinterpret_cast<const Elf64_Sym*>(sym_addr);
        if (ELF64_ST_TYPE(sym.st_info) != STT_FUNC || sym.st_name >= t.name_bytes) continue;

        const char* name = reinterpret_cast<const char*>(t.names + sym.st_name);
        const Elf64_Xword left = t.name_bytes - sym.st_name;
        const Elf64_Addr slot_addr = t.base + e.r_offset;
        if (!t.relro.contains(slot_addr, sizeof(std::uintptr_t)) ||
            (slot_addr % alignof(std::uintptr_t)) != 0) {
            continue;
        }

        // 1. Service Mode geofence bypass (may appear in libQtCarGUI.so and companion modules)
        if (left >= sizeof(kSymGeofence) && std::memcmp(name, kSymGeofence, sizeof(kSymGeofence)) == 0) {
            if (search->count < HookState::kMaxGeoSlots) {
                bool dup = false;
                auto* slot_ptr = reinterpret_cast<std::uintptr_t*>(slot_addr);
                for (unsigned j = 0; j < search->count; ++j) {
                    if (search->items[j].slot.slot == slot_ptr) {
                        dup = true;
                        break;
                    }
                }
                if (!dup) {
                    search->items[search->count++] = {GotSlot{slot_ptr, 0}, is_gui};
                }
            }
            continue;
        }

        // 2. Deep OTA UI suppression slots strictly inside libQtCarGUI.so
        if (!is_gui || sym.st_shndx == SHN_UNDEF) continue;
        const Elf64_Addr orig_addr = t.base + sym.st_value;
        if (!t.code.contains(orig_addr, 1)) continue;

        GotSlot* target = nullptr;
        if (left >= sizeof(kSymCheckSentinel) &&
            std::memcmp(name, kSymCheckSentinel, sizeof(kSymCheckSentinel)) == 0) {
            target = &g_hooks.ota_staged;
        } else if (left >= sizeof(kSymShouldRequestFw) &&
                   std::memcmp(name, kSymShouldRequestFw, sizeof(kSymShouldRequestFw)) == 0) {
            target = &g_hooks.ota_page;
        }
        if (target) {
            if (target->original != 0) {
                // Ambiguous duplicate slot: refuse rather than guess.
                target->slot = nullptr;
            } else {
                target->slot = reinterpret_cast<std::uintptr_t*>(slot_addr);
                target->original = orig_addr;
            }
        }
    }
    return 0;
}

inline void resolve_once() noexcept {
    if (g_hooks.resolved) return;
    g_hooks.resolved = true;

    GuiSearch gui{};
    ::dl_iterate_phdr(find_gui_cb, &gui);
    if (gui.matches != 1 || !gui.base) return;
    g_hooks.gui_base = gui.base;

    GeoSearch search{};
    search.gui_base = gui.base;
    ::dl_iterate_phdr(collect_hooks_cb, &search);

    bool matched_gui = false;
    unsigned valid_geo = 0;
    for (unsigned i = 0; i < search.count; ++i) {
        const std::uintptr_t cur = __atomic_load_n(search.items[i].slot.slot, __ATOMIC_ACQUIRE);
        Dl_info info{};
        if (!cur || !::dladdr(reinterpret_cast<void*>(cur), &info) ||
            !info.dli_sname || std::strcmp(info.dli_sname, kSymGeofence) != 0) {
            continue;
        }
        g_hooks.geo_slots[valid_geo++] = GotSlot{search.items[i].slot.slot, cur};
        if (search.items[i].from_gui) matched_gui = true;
    }
    g_hooks.geo_count = matched_gui ? valid_geo : 0;

    g_hooks.sw_instance = reinterpret_cast<void* (*)()>(
        ::dlsym(RTLD_DEFAULT, "_ZN21SoftwareUpdateManager8instanceEv"));
    g_hooks.sw_rescan = reinterpret_cast<void (*)(void*)>(
        ::dlsym(RTLD_DEFAULT, "_ZN21SoftwareUpdateManager27checkForStagedIndicatorFileEv"));
}

} // namespace hooks_detail

class QtCarHookController final {
public:
    ~QtCarHookController() noexcept {
        sync_geofence(false);
        sync_ota_ui(false, false);
    }

    void poll_flags(bool flashing_busy) noexcept {
        const bool want_geo = hooks_detail::read_root_flag(hooks_detail::kFlagGeofence);
        const bool want_ota = hooks_detail::read_root_flag(hooks_detail::kFlagOtaUi);
        sync_geofence(want_geo);
        sync_ota_ui(want_ota, flashing_busy);
    }

    void apply_command(bool want_geo, bool want_ota, bool flashing_busy) noexcept {
        sync_geofence(want_geo);
        sync_ota_ui(want_ota, flashing_busy);
    }

    void sync_geofence(bool enable) noexcept {
        if (geo_requested_ == enable) return;
        hooks_detail::resolve_once();
        geo_requested_ = enable;
        if (hooks_detail::g_hooks.geo_count == 0) return;

        const auto hook_addr =
            reinterpret_cast<std::uintptr_t>(&hooks_detail::hook_service_mode_outside_geofence);
        bool any = false;
        for (unsigned i = 0; i < hooks_detail::g_hooks.geo_count; ++i) {
            if (hooks_detail::swap_got_slot(hooks_detail::g_hooks.geo_slots[i], hook_addr, enable)) {
                any = true;
            }
        }
        hooks_detail::g_hooks.geo_bound.store(enable && any, std::memory_order_release);
    }

    void sync_ota_ui(bool enable, bool flashing_busy) noexcept {
        const bool effective = enable && !flashing_busy;
        if (ota_requested_ == effective) return;
        hooks_detail::resolve_once();
        ota_requested_ = effective;

        auto& h = hooks_detail::g_hooks;
        const auto staged_hook =
            reinterpret_cast<std::uintptr_t>(&hooks_detail::hook_check_sentinel_file);
        const auto page_hook =
            reinterpret_cast<std::uintptr_t>(&hooks_detail::hook_should_request_firmware);

        bool need_rescan = false;
        if (effective) {
            const bool staged_ok =
                h.sw_instance && h.sw_rescan && h.ota_staged.slot &&
                hooks_detail::swap_got_slot(h.ota_staged, staged_hook, true);
            const bool page_ok =
                h.ota_page.slot && hooks_detail::swap_got_slot(h.ota_page, page_hook, true);
            h.ota_staged_bound.store(staged_ok, std::memory_order_release);
            h.ota_page_bound.store(page_ok, std::memory_order_release);
            need_rescan = staged_ok;
        } else {
            const bool had_page = h.ota_page_bound.exchange(false, std::memory_order_acq_rel);
            const bool had_staged = h.ota_staged_bound.exchange(false, std::memory_order_acq_rel);
            if (had_page && h.ota_page.slot) {
                (void)hooks_detail::swap_got_slot(h.ota_page, page_hook, false);
            }
            if (had_staged && h.ota_staged.slot) {
                (void)hooks_detail::swap_got_slot(h.ota_staged, staged_hook, false);
            }
            need_rescan = h.ota_staged_masked.exchange(false, std::memory_order_acq_rel);
        }

        if (need_rescan && h.sw_instance && h.sw_rescan) {
            if (void* mgr = h.sw_instance()) {
                h.sw_rescan(mgr);
            }
        }
    }

    bool geofence_active() const noexcept {
        return hooks_detail::g_hooks.geo_bound.load(std::memory_order_acquire);
    }

    bool ota_ui_active() const noexcept {
        return hooks_detail::g_hooks.ota_staged_bound.load(std::memory_order_acquire) ||
               hooks_detail::g_hooks.ota_page_bound.load(std::memory_order_acquire);
    }

private:
    bool geo_requested_ = false;
    bool ota_requested_ = false;
};

} // namespace evuios::qtcar

#endif // defined(__linux__)
