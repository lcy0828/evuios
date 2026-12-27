#pragma once
// EvuiOS native QtCar bridge.
// Reads the car table: which build of the car's software this is, and what its signals are called. The table comes
// with the plugin (`car_table.gen.hpp`) or, newer, from the daemon, which has checked the official signature.
//
// The table only gives names. What may be done, and only while parked, is decided in evuios_hub_view.cpp.
// A table that breaks any rule here is not used at all.

#include <cstddef>
#include <cstdint>
#include <cstdlib>
#include <cstring>

namespace evuios::qtcar {

struct HostBuildIds {
    char gui[41]{};
    char framework[41]{};
    char qt[41]{};
};

// Speed is in miles per hour, whatever the car shows. The display is 0 while it is off.
enum Read : size_t { kGear, kSpeed, kSoc, kDayMode, kDisplay, kBlindSpot, kLatitude, kLongitude, kReadCount };
constexpr const char* kReadNames[kReadCount] = {"gear", "speed", "soc", "day_mode", "display", "blind_spot", "latitude", "longitude"};

// Every action there is. A table can name the signal for one of these, never add another.
constexpr const char* kActions[] = {"vent_windows", "close_windows", "open_charge_port", "open_rear_trunk",
                                    "open_frunk", "lock_doors", "unlock_doors"};
constexpr size_t kActionCount = sizeof(kActions) / sizeof(kActions[0]);

constexpr size_t kAlternatives = 4;
constexpr size_t kCarTableMax = 64 * 1024;

struct CarProfile {
    unsigned version = 0;
    size_t view_size = 0;
    int frame[4]{};
    size_t wheel[4]{};  // next, prev, press, voice; 0: not known
    size_t volume_target = 0;  // SteeringWheelControlsManager volume target struct offset; 0: not known
    size_t volume_source = 0;  // SteeringWheelControlsManager volume source field offset (target + 40)
    char reads[kReadCount][kAlternatives][65]{};
    char act_signal[kActionCount][65]{};
    char act_value[kActionCount][33]{};
    // A signal, and what it says when there is nothing left to do: a value, or `&32` for a bit in a number.
    char done_signal[kActionCount][65]{};
    char done_value[kActionCount][33]{};
};

namespace detail {

inline bool starts_with(const char* s, const char* p) noexcept { return std::strncmp(s, p, std::strlen(p)) == 0; }

inline bool is_word(const char* s, size_t max) noexcept {
    size_t n = 0;
    for (; s[n]; ++n) {
        const char c = s[n];
        if (!((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '_')) return false;
    }
    return n > 0 && n <= max;
}

// Up to the end of the text or of the line. Not strtoul or sscanf: built here, those want a newer libc than the car's.
inline bool number(const char* s, unsigned long max, unsigned long& out) noexcept {
    const char* from = s;
    out = 0;
    for (; *s && *s != '\n'; ++s) {
        if (*s < '0' || *s > '9') return false;
        out = out * 10 + static_cast<unsigned long>(*s - '0');
        if (out > max) return false;
    }
    return s != from;
}

// 1: true, 0: false, -1: something else.
inline int truth(const char* s) noexcept {
    static const char* const kWords[][2] = {{"false", "true"}, {"False", "True"}, {"0", "1"}, {"Off", "On"}, {"Inactive", "Active"}};
    for (const auto& w : kWords) {
        for (int i = 0; i < 2; ++i) {
            if (std::strcmp(s, w[i]) == 0) return i;
        }
    }
    return -1;
}

// Whether `said` is what `want` in a table asks for: 1 or 0, and -1 when nobody can tell.
inline int says(const char* said, const char* want) noexcept {
    unsigned long n = 0, bit = 0;
    if (want[0] == '&') return number(said, 0xFFFFFFFFUL, n) && number(want + 1, 0x7FFFFFFFUL, bit) ? (n & bit) != 0 : -1;
    const int asked = truth(want), is = truth(said);
    if (asked < 0) return std::strcmp(said, want) == 0;
    return is < 0 ? -1 : is == asked;
}

}  // namespace detail

// Steering, brakes, drive and keys. Neither a table nor the daemon can get these written.
inline bool is_tier0_forbidden_dv(const char* key) noexcept {
    if (!key || !key[0]) return true;
    static const char* const kPrefixes[] = {"DAS_steering", "DAS_autopilotControl", "ESP_brake", "DI_torque",
                                            "DI_accelPedal", "SCCM_steering", "VCFRONT_vehicleLockBypass"};
    for (const char* p : kPrefixes) {
        if (detail::starts_with(key, p)) return true;
    }
    return std::strcmp(key, "VAPI_shiftState") == 0 || std::strcmp(key, "VAPI_authToken") == 0 || std::strcmp(key, "saccess") == 0;
}

// `VAPI_shiftState`: a name of this form is never a function of some library.
inline bool is_signal(const char* s) noexcept {
    static const char* const kPrefixes[] = {"VAPI_", "GUI_", "CD_", "LOC_"};
    if (!detail::is_word(s, 64) || std::strcmp(s, "VAPI_authToken") == 0) return false;
    for (const char* p : kPrefixes) {
        if (detail::starts_with(s, p)) return true;
    }
    return false;
}

// The version of `text`, or 0 when it is not a complete table.
inline unsigned car_table_version(const char* text) noexcept {
    static const char kHead[] = "evuios-car-table 1 ";
    const size_t len = std::strlen(text);
    if (len < 5 || std::strcmp(text + len - 5, "\nend\n") != 0 || !detail::starts_with(text, kHead)) return 0;
    unsigned long v = 0;
    return detail::number(text + sizeof(kHead) - 1, 0xFFFFFFFFUL, v) ? static_cast<unsigned>(v) : 0;
}

// Finds the car with these build numbers. False: not in the table, or the table is not sound.
inline bool find_car(const char* text, const HostBuildIds& ids, CarProfile& out) noexcept {
    CarProfile p;
    p.version = car_table_version(text);
    if (p.version == 0) return false;
    bool mine = false;
    const char* at = std::strchr(text, '\n') + 1;
    while (*at) {
        const char* end = std::strchr(at, '\n');
        if (!end || size_t(end - at) >= 512) return false;
        char line[512];
        std::memcpy(line, at, size_t(end - at));
        line[end - at] = '\0';
        at = end + 1;

        char* w[10]{};
        size_t n = 0;
        for (char* save = nullptr, *t = ::strtok_r(line, " ", &save); t; t = ::strtok_r(nullptr, " ", &save)) {
            if (n == 10) return false;
            w[n++] = t;
        }
        if (n == 0) return false;

        if (std::strcmp(w[0], "car") == 0 || std::strcmp(w[0], "end") == 0) {
            if (mine) break;
            if (w[0][0] == 'e') return false;
            if (n != 9) return false;
            mine = std::strcmp(w[1], ids.gui) == 0 && std::strcmp(w[2], ids.framework) == 0 && std::strcmp(w[3], ids.qt) == 0;
            if (!mine) continue;
            unsigned long v = 0;
            if (!detail::number(w[4], 65536, v) || v < 256 || v % 8 != 0) return false;
            p.view_size = v;
            for (size_t i = 0; i < 4; ++i) {
                if (!detail::number(w[5 + i], 8192, v) || (i >= 2 && v < 320)) return false;
                p.frame[i] = int(v);
            }
        } else if (!mine) {
            continue;
        } else if (std::strcmp(w[0], "wheel") == 0) {
            if (n != 4 && n != 5) return false;
            p.wheel[3] = 0;
            for (size_t i = 0; i < n - 1; ++i) {
                unsigned long v = 0;
                if (!detail::number(w[1 + i], 16384, v) || v < 8 || v % 8 != 0) return false;
                p.wheel[i] = v;
            }
        } else if (std::strcmp(w[0], "wheel_volume") == 0) {
            if (n != 3) return false;
            unsigned long target = 0, source = 0;
            if (!detail::number(w[1], 16384, target) || !detail::number(w[2], 16384, source) ||
                target < 8 || target % 8 != 0 || source != target + 40) return false;
            p.volume_target = target;
            p.volume_source = source;
        } else if (std::strcmp(w[0], "read") == 0) {
            if (n < 3 || n > 2 + kAlternatives) return false;
            for (size_t i = 2; i < n; ++i) {
                if (!is_signal(w[i])) return false;
            }
            for (size_t r = 0; r < kReadCount; ++r) {
                if (std::strcmp(kReadNames[r], w[1]) != 0) continue;
                for (size_t i = 2; i < n; ++i) std::strcpy(p.reads[r][i - 2], w[i]);
            }
        } else if (std::strcmp(w[0], "act") == 0) {
            if ((n != 4 && n != 6) || !is_signal(w[2]) || is_tier0_forbidden_dv(w[2]) || !detail::is_word(w[3], 32)) return false;
            unsigned long bit = 0;
            if (n == 6 && (!is_signal(w[4]) || !(detail::is_word(w[5], 32) || (w[5][0] == '&' && detail::number(w[5] + 1, 0x7FFFFFFFUL, bit) && bit > 0)))) return false;
            for (size_t a = 0; a < kActionCount; ++a) {
                if (std::strcmp(kActions[a], w[1]) != 0) continue;
                std::strcpy(p.act_signal[a], w[2]);
                std::strcpy(p.act_value[a], w[3]);
                if (n == 6) {
                    std::strcpy(p.done_signal[a], w[4]);
                    std::strcpy(p.done_value[a], w[5]);
                }
            }
        }
        // Other words belong to newer plugins.
    }
    if (!p.reads[kGear][0][0] || !p.reads[kSpeed][0][0]) return false;
    for (const auto& act : p.act_signal) {
        for (const auto& read : p.reads) {
            for (const auto& name : read) {
                if (act[0] && std::strcmp(act, name) == 0) return false;
            }
        }
        for (const auto& done : p.done_signal) {
            if (act[0] && std::strcmp(act, done) == 0) return false;
        }
    }
    out = p;
    return true;
}

}  // namespace evuios::qtcar
