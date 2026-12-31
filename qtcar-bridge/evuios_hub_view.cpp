// EvuiOS Native QtCar Dock Host & Bidirectional Vehicle Signal Bridge (`libEvuiOsHubView.so`)
//
// Responsibilities:
// 1. Registers fixed native Tesla Dock app `EvuiOS` (`apps/EvuiOSHub/app.conf` -> `LoadPlugin`), eliminating
//    any need to restart `QtCar` when installing/uninstalling/updating apps inside EvuiOS!
// 2. Creates native borderless `ExternalInteractiveView` (`"EvuiOSHub"`, `(0, 60) 1920x1040`), auto-hiding
//    immediately on Reverse gear or `CameraPopup` and staying strictly below `BlindSpotOverlayView`.
// 3. Streams live vehicle telemetry (`gear`, `speed_kph`, `battery_soc_percent`, `day_mode`, `display_on`,
//    `display_off_seconds`, `vin`, `lat_e6`, `lon_e6`) and physical steering-wheel media keys over
//    `/run/evuios/vehicle.sock` to `evuios-daemon`.
// 4. Knows the car's software only through the car table (`car_table.hpp`), which can be updated without a new plugin.
// 5. Executes transactional `DataValue` ledger writes/rollbacks and body comfort actions, behind a chassis
//    blacklist. What opens (trunks, charge port, locks) moves only at `Park && speed_kph == 0`, checked here in C++.

#if defined(__linux__)

#include "build_id_guard.hpp"
#include "car_table.gen.hpp"
#include "load_guard.hpp"
#include "qt4_abi.hpp"
#include "qtcar_hooks.hpp"

#include <cerrno>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <dlfcn.h>
#include <fcntl.h>
#include <new>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

namespace {

using namespace evuios::qtcar;

constexpr const char* kVehicleBridgeSock = "/run/evuios/vehicle.sock";
// Written by the daemon after it has checked the official signature.
constexpr const char* kCarTableFile = "/opt/games/usr/evuios/car-table";

#define QT4_SIGNAL(sig) "2" #sig
#define QT4_SLOT(slt)   "1" #slt

int64_t monotonic_sec() noexcept {
    timespec ts{};
    ::clock_gettime(CLOCK_MONOTONIC, &ts);
    return int64_t(ts.tv_sec);
}

DataValue* lookup_dv_checked(const char* sym) noexcept {
    void* at = ::dlsym(RTLD_DEFAULT, sym);
    if (!at) return nullptr;
    Dl_info info{};
    const ElfW(Sym)* found = nullptr;
    // Whatever a table says, a function is not a signal.
    if (::dladdr1(at, &info, reinterpret_cast<void**>(const_cast<ElfW(Sym)**>(&found)), RTLD_DL_SYMENT) != 0 && found) {
        const int type = ELF64_ST_TYPE(found->st_info);
        if (type != STT_OBJECT && type != STT_NOTYPE) return nullptr;
    }
    return static_cast<DataValue*>(at);
}

DataValue* lookup_dv(const char* sym) noexcept {
    if (!is_signal(sym)) return nullptr;
    return lookup_dv_checked(sym);
}

// Built-in read-only safety alert signals may also live under DAS_ / APP_ / PARK_ prefixes.
DataValue* lookup_alert_dv(const char* sym) noexcept {
    static const char* const kAlertPrefixes[] = {"VAPI_", "GUI_", "CD_", "LOC_", "DAS_", "APP_", "PARK_"};
    if (!sym || !detail::is_word(sym, 64)) return nullptr;
    for (const char* p : kAlertPrefixes) {
        if (detail::starts_with(sym, p)) return lookup_dv_checked(sym);
    }
    return nullptr;
}

// Only root can have written it: the vehicle side must not follow anyone else's idea of the car.
char* read_car_table_file() noexcept {
    const int fd = ::open(kCarTableFile, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK);
    if (fd < 0) return nullptr;
    struct stat st{};
    char* text = nullptr;
    if (::fstat(fd, &st) == 0 && S_ISREG(st.st_mode) && st.st_uid == 0 && (st.st_mode & 022) == 0 && st.st_size > 0 &&
        size_t(st.st_size) <= kCarTableMax) {
        text = static_cast<char*>(std::calloc(size_t(st.st_size) + 1, 1));
        if (text && ::read(fd, text, size_t(st.st_size)) != st.st_size) {
            std::free(text);
            text = nullptr;
        }
    }
    ::close(fd);
    return text;
}

struct Chosen {
    CarProfile car;
    const char* source = "builtin";
};

// The newer of both tables that knows this car. `update`: whether the daemon's may be used at all.
bool choose_car(bool update, Chosen& out) noexcept {
    HostBuildIds ids;
    if (!read_host_build_ids(ids)) return false;
    const bool own = find_car(kBuiltinCarTable, ids, out.car);
    out.source = "builtin";
    char* text = read_car_table_file();
    if (!text) return own;
    CarProfile newer;
    const bool better = car_table_version(text) > car_table_version(kBuiltinCarTable) && find_car(text, ids, newer);
    std::free(text);
    if (better && update) {
        out.car = newer;
        out.source = "update";
        return true;
    }
    if (better) out.source = "fallback";
    return own;
}

unsigned waiting_table_version() noexcept {
    char* text = read_car_table_file();
    const unsigned v = text ? car_table_version(text) : 0;
    std::free(text);
    return v;
}

bool read_dv_cstr(const DataValue* dv, char* out, size_t cap) noexcept {
    if (!dv || !dv->isValid() || cap == 0) return false;
    QString s = dv->toString();
    QByteArray utf8 = s.toUtf8();
    const char* raw = utf8.constData();
    if (!raw || !raw[0]) return false;
    std::strncpy(out, raw, cap - 1);
    out[cap - 1] = '\0';
    return true;
}

// 1: yes, 0: no, -1: not known.
int read_dv_truth(const DataValue* dv) noexcept {
    char buf[32]{};
    return read_dv_cstr(dv, buf, sizeof(buf)) ? detail::truth(buf) : -1;
}

double parse_dv_double(const DataValue* dv, double fallback) noexcept {
    char buf[64]{};
    if (!read_dv_cstr(dv, buf, sizeof(buf))) return fallback;
    char* end = nullptr;
    double v = std::strtod(buf, &end);
    return (end != buf) ? v : fallback;
}

// The same for a display, which has a number: only 0 is off.
int read_display(const DataValue* dv) noexcept {
    const double state = parse_dv_double(dv, -1.0);
    return state >= 0.0 ? state != 0.0 : read_dv_truth(dv);
}

const char* json_truth(int t) noexcept {
    return t < 0 ? "null" : t ? "true" : "false";
}

const char* read_gear_str(const DataValue* shift_dv) noexcept {
    if (VehicleUtils::isGearReverse()) return "reverse";
    char buf[32]{};
    if (read_dv_cstr(shift_dv, buf, sizeof(buf))) {
        if (std::strcmp(buf, "P") == 0 || std::strstr(buf, "Park") != nullptr) return "park";
        if (std::strcmp(buf, "R") == 0 || std::strstr(buf, "Reverse") != nullptr) return "reverse";
        if (std::strcmp(buf, "N") == 0 || std::strstr(buf, "Neutral") != nullptr) return "neutral";
        if (std::strcmp(buf, "D") == 0 || std::strstr(buf, "Drive") != nullptr) return "drive";
    }
    if (VehicleUtils::inDrivingGear(false)) return "drive";
    // Fail closed: an unreadable gear signal must never be reported as "park".
    return "unknown";
}

// Only these DataValues may be overridden by apps. Mirrors WRITABLE_SIGNALS in crates/evuios-vehicle.
struct WritableSignal {
    const char* key;
    bool requires_park;
};
constexpr WritableSignal kWritableSignals[] = {
    {"GUI_otaBlocked", false},
};

const WritableSignal* find_writable_signal(const char* key) noexcept {
    for (const auto& sig : kWritableSignals) {
        if (std::strcmp(sig.key, key) == 0) return &sig;
    }
    return nullptr;
}

// Windows may move at any time, everything else opens something. Mirrors `Cap::requires_park` in crates/evpkg-spec.
bool action_requires_park(const char* action) noexcept {
    return std::strcmp(action, "vent_windows") != 0 && std::strcmp(action, "close_windows") != 0;
}

// Copies `src` keeping only characters that need no JSON escaping.
// Returns false when anything had to be dropped, i.e. the copy is not a faithful value.
bool copy_json_safe(const char* src, char* out, size_t cap) noexcept {
    size_t j = 0;
    bool faithful = true;
    for (size_t i = 0; src[i]; ++i) {
        const auto c = static_cast<unsigned char>(src[i]);
        if (c < 0x20 || c == '"' || c == '\\' || j + 1 >= cap) {
            faithful = false;
            continue;
        }
        out[j++] = src[i];
    }
    out[j] = '\0';
    return faithful;
}

bool extract_json_str(const char* json, const char* field, char* out, size_t cap) noexcept {
    char pat[64]{};
    std::snprintf(pat, sizeof(pat), "\"%s\":\"", field);
    const char* p = std::strstr(json, pat);
    if (!p) return false;
    p += std::strlen(pat);
    size_t i = 0;
    while (*p && *p != '"' && i + 1 < cap) {
        if (*p == '\\' && *(p + 1)) ++p;
        out[i++] = *p++;
    }
    out[i] = '\0';
    return true;
}

bool extract_json_bool(const char* json, const char* field, bool& out) noexcept {
    char pat[64]{};
    std::snprintf(pat, sizeof(pat), "\"%s\":", field);
    const char* p = std::strstr(json, pat);
    if (!p) return false;
    p += std::strlen(pat);
    while (*p == ' ' || *p == '\t') ++p;
    if (std::strncmp(p, "true", 4) == 0) {
        out = true;
        return true;
    }
    if (std::strncmp(p, "false", 5) == 0) {
        out = false;
        return true;
    }
    return false;
}

QRect frame_of(const CarProfile& car) noexcept {
    return QRect(car.frame[0], car.frame[1], car.frame[2], car.frame[3]);
}

DisplayView* find_subview(DisplayView* root, const char* name) noexcept {
    if (!root || !name) return nullptr;
    return root->getSubViewByUIMarkupName(QString::fromUtf8(name), true);
}

bool is_subview_visible(DisplayView* root, const char* name) noexcept {
    DisplayView* v = find_subview(root, name);
    return v && v->isVisible(nullptr);
}

QObject* lookup_voice_control_handler() noexcept {
    using InstanceFn = QObject* (*)();
    static InstanceFn fn = reinterpret_cast<InstanceFn>(::dlsym(RTLD_DEFAULT, "_ZN19VoiceControlHandler8instanceEv"));
    return fn ? fn() : nullptr;
}

bool is_center_controls_panel_open(CenterDisplay* center) noexcept {
    if (!center) return false;
    using PanelFn = bool (*)(CenterDisplay*);
    static PanelFn fn = reinterpret_cast<PanelFn>(::dlsym(RTLD_DEFAULT, "_ZN13CenterDisplay19isControlsPanelOpenEv"));
    return fn ? fn(center) : false;
}

void invoke_stw_update_volume_source(SteeringWheelControlsManager* stw) noexcept {
    if (!stw) return;
    using Fn = void (*)(SteeringWheelControlsManager*);
    static Fn fn = reinterpret_cast<Fn>(::dlsym(RTLD_DEFAULT, "_ZN28SteeringWheelControlsManager18updateVolumeSourceEv"));
    if (fn) fn(stw);
}

void invoke_stw_volume_mode_changed(SteeringWheelControlsManager* stw) noexcept {
    if (!stw) return;
    using Fn = void (*)(SteeringWheelControlsManager*);
    static Fn fn = reinterpret_cast<Fn>(::dlsym(RTLD_DEFAULT, "_ZN28SteeringWheelControlsManager24volumeControlModeChangedEv"));
    if (fn) fn(stw);
}

// Read visual FCW flag from VizClient's live FlatBuffer table (vtable slot 0x36), optional via dlsym.
bool is_visual_fcw_active() noexcept {
    using InstFn = void* (*)();
    using DataFn = const unsigned char* (*)(const void*);
    static InstFn inst_fn = reinterpret_cast<InstFn>(::dlsym(RTLD_DEFAULT, "_ZN9VizClient8instanceEv"));
    static DataFn data_fn = reinterpret_cast<DataFn>(::dlsym(RTLD_DEFAULT, "_ZNK9VizClient4dataEv"));
    if (!inst_fn || !data_fn) return false;
    void* viz = inst_fn();
    if (!viz) return false;
    const unsigned char* table = data_fn(viz);
    if (!table) return false;
    constexpr unsigned kSlot = 0x36;
    int32_t distance = 0;
    std::memcpy(&distance, table, sizeof(distance));
    if (distance < int(kSlot + 2) || distance > 512) return false;
    const unsigned char* vtable = table - distance;
    auto u16_at = [vtable](unsigned off) -> unsigned {
        return unsigned(vtable[off]) | (unsigned(vtable[off + 1]) << 8);
    };
    const unsigned bytes = u16_at(0), size = u16_at(2);
    if (bytes < kSlot + 2 || bytes > unsigned(distance) || size > 1024) return false;
    const unsigned field = u16_at(kSlot);
    return field >= sizeof(distance) && field < size && table[field] == 1;
}

struct StwVolumeTarget {
    DataValue* level;
    DataValue* mute;
    double step;
    double minimum;
    double maximum;
    int source;
};
static_assert(offsetof(StwVolumeTarget, source) == 40, "StwVolumeTarget source offset must match 0x90 - 0x68");

enum class PhoneCallState : uint8_t { None = 0, Ringing = 1, Active = 2 };

bool dv_equals_or_zero(const DataValue* dv, const char* expected_word) noexcept {
    if (!dv) return true;
    char buf[48]{};
    if (!read_dv_cstr(dv, buf, sizeof(buf))) return true;
    if (std::strcmp(buf, expected_word) == 0 || std::strcmp(buf, "0") == 0) return true;
    return false;
}

int parse_dv_int(const DataValue* dv, int fallback) noexcept {
    char buf[48]{};
    if (!read_dv_cstr(dv, buf, sizeof(buf))) return fallback;
    const char* s = buf;
    while (*s == ' ' || *s == '\t') ++s;
    bool neg = false;
    if (*s == '-') {
        neg = true;
        ++s;
    } else if (*s == '+') {
        ++s;
    }
    if (*s < '0' || *s > '9') return fallback;
    long v = 0;
    for (; *s >= '0' && *s <= '9'; ++s) {
        v = v * 10 + (*s - '0');
        if (v > 100000000L) return fallback;
    }
    return int(neg ? -v : v);
}

struct GpsSample {
    bool valid = false;
    uint64_t utc_ms = 0;
    double lat = 0.0;
    double lon = 0.0;
    bool has_alt = false;
    double alt_m = 0.0;
    bool has_hdop = false;
    double hdop = 0.0;
    int sats = -1;
    bool has_speed = false;
    double speed_mps = 0.0;
    bool has_course = false;
    double course_deg = 0.0;
};

static const uint32_t kHubMetaData[] = {
    6, 0, 0, 0,
    11, 14,
    0, 0, 0, 0, 0, 0, 0, 0,
    19, 18, 18, 18, 0x0a,  // 0: onSignalChanged()
    37, 18, 18, 18, 0x0a,  // 1: onStwNext()
    49, 18, 18, 18, 0x0a,  // 2: onStwPrev()
    61, 18, 18, 18, 0x0a,  // 3: onStwPlayPause()
    78, 18, 18, 18, 0x0a,  // 4: onStwVoicePressed()
    98, 18, 18, 18, 0x0a,  // 5: onStwVoiceHeld()
    115, 18, 18, 18, 0x0a, // 6: onStwVoiceReleased()
    136, 18, 18, 18, 0x0a, // 7: onStwTopPressed()
    154, 18, 18, 18, 0x0a, // 8: onStwTopHeld()
    169, 18, 18, 18, 0x0a, // 9: onStwBottomPressed()
    190, 18, 18, 18, 0x0a, // 10: onStwBottomHeld()
    0
};

static constexpr char kHubMetaStrings[] =
    "EvuiOsBridgeAgent\0"    // 0..17
    "\0"                     // 18
    "onSignalChanged()\0"    // 19..36
    "onStwNext()\0"          // 37..48
    "onStwPrev()\0"          // 49..60
    "onStwPlayPause()\0"     // 61..77
    "onStwVoicePressed()\0"  // 78..97
    "onStwVoiceHeld()\0"     // 98..114
    "onStwVoiceReleased()\0" // 115..135
    "onStwTopPressed()\0"    // 136..153
    "onStwTopHeld()\0"       // 154..168
    "onStwBottomPressed()\0" // 169..189
    "onStwBottomHeld()\0";   // 190..207

static_assert(sizeof(kHubMetaStrings) == 209, "kHubMetaStrings layout must match kHubMetaData offsets");
static_assert(kHubMetaStrings[19] == 'o' && kHubMetaStrings[37] == 'o' && kHubMetaStrings[49] == 'o' &&
              kHubMetaStrings[61] == 'o' && kHubMetaStrings[78] == 'o' && kHubMetaStrings[98] == 'o' &&
              kHubMetaStrings[115] == 'o' && kHubMetaStrings[136] == 'o' && kHubMetaStrings[154] == 'o' &&
              kHubMetaStrings[169] == 'o' && kHubMetaStrings[190] == 'o', "kHubMetaStrings offsets mismatch");

class EvuiOsBridgeAgent final : public QObject {
public:
    EvuiOsBridgeAgent(ExternalInteractiveView* host_view, const Chosen& chosen, unsigned waiting)
        : QObject(host_view), view_(host_view), now_(chosen), waiting_(waiting), started_s_(monotonic_sec()) {
        load_cached_vin();
        bind_vehicle_signals();
        bind_steering_buttons();
        timer_id_ = startTimer(250);
        sync_tick();
    }

    ~EvuiOsBridgeAgent() override {
        restore_all_ui_tweaks();
        restore_prompt_volume();
        restore_voice_native();
        if (timer_id_ != 0) killTimer(timer_id_);
        if (steady_) LoadGuard{}.note(0, waiting_);
        close_sock();
    }

    const QMetaObject* metaObject() const override { return &staticMetaObject; }

    void* qt_metacast(const char* clname) override {
        if (!clname) return nullptr;
        if (std::strcmp(clname, kHubMetaStrings) == 0) return static_cast<void*>(this);
        return QObject::qt_metacast(clname);
    }

    int qt_metacall(QMetaObject::Call call, int id, void** argv) override {
        id = QObject::qt_metacall(call, id, argv);
        if (id < 0) return id;
        if (call == QMetaObject::InvokeMetaMethod) {
            switch (id) {
                case 0: sync_tick(); break;
                case 1: send_steering_key("next"); break;
                case 2: send_steering_key("prev"); break;
                case 3: send_steering_key("play_pause"); break;
                case 4: on_stw_voice_pressed(); break;
                case 5: on_stw_voice_held(); break;
                case 6: on_stw_voice_released(); break;
                case 7: on_stw_call_btn_pressed(true); break;
                case 8: on_stw_call_btn_held(true); break;
                case 9: on_stw_call_btn_pressed(false); break;
                case 10: on_stw_call_btn_held(false); break;
                default: break;
            }
            id -= 11;
        }
        return id;
    }

    static const QMetaObject staticMetaObject;

protected:
    void timerEvent(QTimerEvent*) override {
        if (!steady_ && monotonic_sec() - started_s_ >= kSteadyAfterSec) {
            steady_ = true;
            LoadGuard{}.note(0, waiting_);
        }
        if ((tick_count_++ & 3U) == 0U) {
            hooks_.poll_flags(is_flashing_busy());
        }
        sync_tick();
        drain_daemon_commands();
    }

private:
    void load_cached_vin() noexcept {
        int fd = ::open("/var/etc/vin", O_RDONLY | O_CLOEXEC);
        if (fd >= 0) {
            char tmp[32]{};
            ssize_t n = ::read(fd, tmp, sizeof(tmp) - 1);
            ::close(fd);
            if (n >= 11) {
                size_t j = 0;
                for (ssize_t i = 0; i < n && j + 1 < sizeof(vin_); ++i) {
                    if (tmp[i] > ' ' && tmp[i] <= '~') vin_[j++] = tmp[i];
                }
                vin_[j] = '\0';
            }
        }
    }

    void bind_vehicle_signals() noexcept {
        for (size_t r = 0; r < kReadCount; ++r) {
            reads_[r] = nullptr;
            for (const auto& name : now_.car.reads[r]) {
                if (!reads_[r] && name[0]) reads_[r] = lookup_dv(name);
            }
        }
        for (size_t a = 0; a < kActionCount; ++a) {
            acts_[a] = now_.car.act_signal[a][0] ? lookup_dv(now_.car.act_signal[a]) : nullptr;
            done_[a] = now_.car.done_signal[a][0] ? lookup_dv(now_.car.done_signal[a]) : nullptr;
            // Without a way to tell whether it is open, the same button could just as well close it.
            if (now_.car.done_signal[a][0] && !done_[a]) acts_[a] = nullptr;
        }

        DataValue* watched[] = {reads_[kGear], reads_[kDayMode], reads_[kBlindSpot], reads_[kSpeed], reads_[kSoc]};
        for (DataValue* dv : watched) {
            if (dv && dv->metaObject() && dv->metaObject()->indexOfSignal("valueChanged()") >= 0) {
                QObject::connect(dv, QT4_SIGNAL(valueChanged()), this, QT4_SLOT(onSignalChanged()), Qt::UniqueConnection);
            }
        }

        // Direct in-process external-antenna GPS DataValues (unredacted inside QtCar).
        dv_geo_valid_ = lookup_dv("LOC_geoValidFix");
        dv_geo_ts_ = lookup_dv("LOC_geoTimestamp");
        dv_geo_lat_ = lookup_dv("LOC_geoLat");
        dv_geo_lon_ = lookup_dv("LOC_geoLon");
        dv_geo_elv_ = lookup_dv("LOC_geoElv");
        dv_geo_hdop_ = lookup_dv("LOC_geoHDOP");
        dv_geo_sats_ = lookup_dv("LOC_geoSatellitesInUse");
        dv_geo_spd_ = lookup_dv("LOC_geoSpd");
        dv_geo_hdg_ = lookup_dv("LOC_geoHdg");
        dv_geo_true_hdg_ = lookup_dv("LOC_geoUsingTrueHeading");

        // Native Tesla popup & steering-wheel mode DataValues.
        dv_stw_mode_ = lookup_dv("GUI_steeringWheelControlsMode");
        dv_msg_display_ = lookup_dv("GUI_messageDisplayState");
        dv_hvac_popup_ = lookup_dv("GUI_hvacPopupActive");
        dv_controls_drawer_ = lookup_dv("GUI_controlsDrawerVizVisible");
        dv_assistant_open_ = lookup_dv("GUI_assistantViewOpen");
        dv_car_assist_open_ = lookup_dv("GUI_carAssistViewOpen");
        dv_voice_cmd_open_ = lookup_dv("GUI_voiceCommandViewOpen");
        dv_voice_rec_state_ = lookup_dv("GUI_voiceRecState");
        dv_bug_report_ = lookup_dv("GUI_bugReportPopupShowing");
        dv_ponr_popup_ = lookup_dv("GUI_ponrPopupActive");
        dv_mirrors_popup_ = lookup_dv("GUI_mirrorsPopupVisibility");
        dv_seats_popup_ = lookup_dv("GUI_seatsPopupVisibility");
        dv_ambient_popup_ = lookup_dv("GUI_ambientColorizerPopupOpen");

        // Volume target DataValues for independent navigation prompt scroll-wheel volume.
        dv_audio_vol_ = lookup_dv("GUI_audioVolume");
        dv_nav_vol_ = lookup_dv("GUI_navAudioVolume");
        dv_mute_audio_ = lookup_dv("GUI_muteAudioRequest");
        dv_mute_nav_ = lookup_dv("GUI_muteNavVolume");

        // Driver-assist & safety alert DataValues (FCW / ADDW / DDAW / Park Assist / AP takeover).
        dv_fcw_ = lookup_alert_dv("DAS_longCollisionWarning");
        dv_addw_ = lookup_alert_dv("APP_ADDWSystemStatus");
        dv_ddaw_ = lookup_alert_dv("APP_DDAWSystemStatus");
        dv_addw_en_ = lookup_alert_dv("GUI_driverDistractionWarningEnabled");
        dv_ddaw_en_ = lookup_alert_dv("GUI_driverDrowsinessWarningEnabled");
        dv_hands_on_ = lookup_alert_dv("DAS_autopilotHandsOnState");
        dv_park_assist_ = lookup_alert_dv("GUI_parkAssistActive");
        dv_park_ap_ = lookup_alert_dv("PARK_AP_parkAssistActive");
        dv_alert_img_ = lookup_alert_dv("GUI_showingAlertImageContextMessage");
        dv_ap_takeover_ = lookup_alert_dv("GUI_autopilotNotificationTakeover");
        dv_center_takeover_ = lookup_alert_dv("GUI_centerDisplayTakeOverNow");

        // Software update flashing interlocks (ensures deep OTA UI hooks yield during real installs).
        dv_sw_installing_ = lookup_dv("GUI_softwareUpdateInProgress");
        dv_sw_gw_installing_ = lookup_dv("GUI_softwareUpdateGatewayInProgress");
    }

    static QObject* verified_stw_btn(SteeringWheelControlsManager* stw, size_t off) noexcept {
        if (off == 0) return nullptr;
        auto* obj = reinterpret_cast<QObject*>(reinterpret_cast<uint8_t*>(stw) + off);
        const QMetaObject* mo = obj->metaObject();
        if (!mo || mo->indexOfSignal("released()") < 0) return nullptr;
        return obj;
    }

    void bind_steering_buttons() noexcept {
        SteeringWheelControlsManager* stw = SteeringWheelControlsManager::instance();
        if (!stw || now_.car.wheel[0] == 0) return;
        QObject* top = verified_stw_btn(stw, now_.car.wheel[0]);
        has_wheel_ = top != nullptr;
        if (top) {
            QObject::connect(top, QT4_SIGNAL(released()), this, QT4_SLOT(onStwNext()), Qt::UniqueConnection);
            const QMetaObject* mo = top->metaObject();
            if (mo && mo->indexOfSignal("pressed()") >= 0 && mo->indexOfSignal("held()") >= 0) {
                QObject::connect(top, QT4_SIGNAL(pressed()), this, QT4_SLOT(onStwTopPressed()), Qt::UniqueConnection);
                QObject::connect(top, QT4_SIGNAL(held()), this, QT4_SLOT(onStwTopHeld()), Qt::UniqueConnection);
            }
        }
        if (QObject* bot = verified_stw_btn(stw, now_.car.wheel[1])) {
            QObject::connect(bot, QT4_SIGNAL(released()), this, QT4_SLOT(onStwPrev()), Qt::UniqueConnection);
            const QMetaObject* mo = bot->metaObject();
            if (mo && mo->indexOfSignal("pressed()") >= 0 && mo->indexOfSignal("held()") >= 0) {
                QObject::connect(bot, QT4_SIGNAL(pressed()), this, QT4_SLOT(onStwBottomPressed()), Qt::UniqueConnection);
                QObject::connect(bot, QT4_SIGNAL(held()), this, QT4_SLOT(onStwBottomHeld()), Qt::UniqueConnection);
            }
        }
        if (QObject* mid = verified_stw_btn(stw, now_.car.wheel[2])) {
            QObject::connect(mid, QT4_SIGNAL(released()), this, QT4_SLOT(onStwPlayPause()), Qt::UniqueConnection);
        }
        if (QObject* voice = verified_stw_btn(stw, now_.car.wheel[3])) {
            const QMetaObject* mo = voice->metaObject();
            if (mo && mo->indexOfSignal("held()") >= 0) {
                voice_btn_ = voice;
                if (mo->indexOfSignal("pressed()") >= 0) {
                    QObject::connect(voice, QT4_SIGNAL(pressed()), this, QT4_SLOT(onStwVoicePressed()), Qt::UniqueConnection);
                }
                QObject::connect(voice, QT4_SIGNAL(held()), this, QT4_SLOT(onStwVoiceHeld()), Qt::UniqueConnection);
                QObject::connect(voice, QT4_SIGNAL(released()), this, QT4_SLOT(onStwVoiceReleased()), Qt::UniqueConnection);
                if (mo->indexOfSignal("releasedAfterHold()") >= 0) {
                    QObject::connect(voice, QT4_SIGNAL(releasedAfterHold()), this, QT4_SLOT(onStwVoiceReleased()), Qt::UniqueConnection);
                }
                if (mo->indexOfSignal("releasedAfterDoublePress()") >= 0) {
                    QObject::connect(voice, QT4_SIGNAL(releasedAfterDoublePress()), this, QT4_SLOT(onStwVoiceReleased()), Qt::UniqueConnection);
                }
            }
        }
    }

    void on_stw_voice_pressed() noexcept {
        if (!voice_capture_active_ || !voice_btn_ || voice_hold_detached_) return;
        if (!dv_equals_or_zero(dv_msg_display_, "None") || !dv_equals_or_zero(dv_stw_mode_, "Normal")) return;
        // Leave released() -> voiceButtonPressed() untouched so short tap ALWAYS runs Tesla native voice.
        // Only detach held() -> voiceButtonHeld() while the button is down so long press routes to phone assistant.
        if (QObject* handler = lookup_voice_control_handler()) {
            if (QObject::disconnect(voice_btn_, QT4_SIGNAL(held()), handler, QT4_SLOT(voiceButtonHeld()))) {
                voice_hold_detached_ = true;
            }
        }
    }

    void on_stw_voice_held() noexcept {
        if (!voice_capture_active_) return;
        if (!dv_equals_or_zero(dv_msg_display_, "None") || !dv_equals_or_zero(dv_stw_mode_, "Normal")) return;
        // Guard against QtCar reconnecting voiceButtonHeld mid-press.
        if (voice_btn_) {
            if (QObject* handler = lookup_voice_control_handler()) {
                if (QObject::disconnect(voice_btn_, QT4_SIGNAL(held()), handler, QT4_SLOT(voiceButtonHeld()))) {
                    voice_hold_detached_ = true;
                }
            }
        }
        send_steering_key("voice_long");
    }

    void on_stw_voice_released() noexcept {
        restore_voice_native();
    }

    void on_stw_call_btn_pressed(bool is_top) noexcept {
        const size_t idx = is_top ? 0 : 1;
        call_hold_armed_[idx] = false;
        const bool match = (is_top && phone_state_ == PhoneCallState::Ringing) ||
                           (!is_top && phone_state_ == PhoneCallState::Active);
        if (!match) return;
        if (!dv_equals_or_zero(dv_stw_mode_, "Normal") || !dv_equals_or_zero(dv_msg_display_, "None")) return;
        call_hold_armed_[idx] = true;
    }

    void on_stw_call_btn_held(bool is_top) noexcept {
        const size_t idx = is_top ? 0 : 1;
        const bool armed = call_hold_armed_[idx];
        call_hold_armed_[idx] = false;
        if (!armed) return;
        const bool match = (is_top && phone_state_ == PhoneCallState::Ringing) ||
                           (!is_top && phone_state_ == PhoneCallState::Active);
        if (!match) return;
        if (!dv_equals_or_zero(dv_stw_mode_, "Normal") || !dv_equals_or_zero(dv_msg_display_, "None")) return;
        send_steering_key(is_top ? "call_accept" : "call_reject");
    }

    void restore_prompt_volume() noexcept {
        if (!prompt_volume_selected_) return;
        prompt_volume_selected_ = false;
        if (SteeringWheelControlsManager* stw = SteeringWheelControlsManager::instance()) {
            if (has_saved_volume_target_ && now_.car.volume_target != 0) {
                auto* slot = reinterpret_cast<uint8_t*>(stw) + now_.car.volume_target;
                std::memcpy(slot, &saved_volume_target_, sizeof(saved_volume_target_));
                has_saved_volume_target_ = false;
            }
            invoke_stw_update_volume_source(stw);
        }
    }

    void sync_prompt_volume() noexcept {
        SteeringWheelControlsManager* stw = SteeringWheelControlsManager::instance();
        if (!prompt_playing_ || !stw || now_.car.volume_target == 0 ||
            now_.car.volume_source != now_.car.volume_target + 40 ||
            !dv_audio_vol_ || !dv_nav_vol_ || !dv_mute_audio_ || !dv_mute_nav_ ||
            !dv_equals_or_zero(dv_stw_mode_, "Normal")) {
            restore_prompt_volume();
            return;
        }
        auto* slot = reinterpret_cast<uint8_t*>(stw) + now_.car.volume_target;
        StwVolumeTarget current{};
        std::memcpy(&current, slot, sizeof(current));
        if (current.source != 1) prompt_volume_selected_ = false;
        if (current.source != 0 && !prompt_volume_selected_) return;
        if (read_dv_truth(dv_mute_nav_) != 0 || !(parse_dv_double(dv_nav_vol_, 0.0) > 0.0)) {
            restore_prompt_volume();
            return;
        }
        if (prompt_volume_selected_ || current.level != dv_audio_vol_ || current.mute != dv_mute_audio_ ||
            !std::isfinite(current.maximum) || current.maximum < 1.0) {
            return;
        }
        saved_volume_target_ = current;
        has_saved_volume_target_ = true;
        const StwVolumeTarget nav{dv_nav_vol_, dv_mute_nav_, 1.0, 1.0, current.maximum, 1};
        std::memcpy(slot, &nav, sizeof(nav));
        prompt_volume_selected_ = true;
        invoke_stw_volume_mode_changed(stw);
    }

    bool is_flashing_busy() const noexcept {
        return read_dv_truth(dv_sw_installing_) == 1 || read_dv_truth(dv_sw_gw_installing_) == 1;
    }

    uint32_t detect_driver_alert_mask() const noexcept {
        uint32_t mask = 0;
        if (read_dv_truth(dv_park_assist_) == 1 || read_dv_truth(dv_park_ap_) == 1) mask |= (1u << 0);
        if (read_dv_truth(dv_alert_img_) == 1) mask |= (1u << 1);
        if (read_dv_truth(dv_ap_takeover_) == 1) mask |= (1u << 2);
        if (read_dv_truth(dv_center_takeover_) == 1) mask |= (1u << 3);
        const int hands = parse_dv_int(dv_hands_on_, 0);
        if ((hands >= 3 && hands <= 7) || hands == 9 || hands == 10) mask |= (1u << 4);
        const int fcw = parse_dv_int(dv_fcw_, 0);
        if ((fcw >= 1 && fcw <= 12) || is_visual_fcw_active()) mask |= (1u << 5);
        if (parse_dv_int(dv_addw_, 0) == 2 && read_dv_truth(dv_addw_en_) != 0) mask |= (1u << 6);
        if (parse_dv_int(dv_ddaw_, 0) == 1 && read_dv_truth(dv_ddaw_en_) != 0) mask |= (1u << 7);
        return mask;
    }

    void restore_voice_native() noexcept {
        if (!voice_hold_detached_) return;
        voice_hold_detached_ = false;
        if (voice_btn_ && dv_equals_or_zero(dv_msg_display_, "None")) {
            if (QObject* handler = lookup_voice_control_handler()) {
                QObject::connect(voice_btn_, QT4_SIGNAL(held()), handler, QT4_SLOT(voiceButtonHeld()), Qt::UniqueConnection);
            }
        }
    }

    GpsSample sample_gps() const noexcept {
        GpsSample g{};
        if (read_dv_truth(dv_geo_valid_) != 1) return g;
        const double ts_s = parse_dv_double(dv_geo_ts_, -1.0);
        if (!std::isfinite(ts_s) || ts_s <= 0.0 || ts_s > 4294967295.0) return g;
        const double lat = parse_dv_double(dv_geo_lat_, 999.0);
        const double lon = parse_dv_double(dv_geo_lon_, 999.0);
        if (!std::isfinite(lat) || !std::isfinite(lon) || std::fabs(lat) > 90.0 || std::fabs(lon) > 180.0 ||
            (lat == 0.0 && lon == 0.0)) {
            return g;
        }
        const double alt = parse_dv_double(dv_geo_elv_, -99999.0);
        const double hdop = parse_dv_double(dv_geo_hdop_, -1.0);
        const double sats = parse_dv_double(dv_geo_sats_, -1.0);
        const double spd = parse_dv_double(dv_geo_spd_, -1.0);
        const double hdg = parse_dv_double(dv_geo_hdg_, -1.0);
        const int true_hdg = read_dv_truth(dv_geo_true_hdg_);
        // Re-check timestamp & valid fix to avoid torn reads across updates.
        if (parse_dv_double(dv_geo_ts_, -1.0) != ts_s || read_dv_truth(dv_geo_valid_) != 1) return g;

        g.valid = true;
        g.utc_ms = static_cast<uint64_t>(ts_s * 1000.0 + 0.5);
        g.lat = lat;
        g.lon = lon;
        if (std::isfinite(alt) && alt >= -1000.0 && alt <= 20000.0) {
            g.has_alt = true;
            g.alt_m = alt;
        }
        if (std::isfinite(hdop) && hdop > 0.0 && hdop < 100.0) {
            g.has_hdop = true;
            g.hdop = hdop;
        }
        if (std::isfinite(sats) && sats >= 1.0 && sats <= 99.0) {
            g.sats = int(sats + 0.5);
        }
        if (std::isfinite(spd) && spd >= 0.0 && spd <= 500.0) {
            g.has_speed = true;
            g.speed_mps = spd;
            if (spd >= 0.5 && true_hdg == 1 && std::isfinite(hdg) && hdg >= 0.0 && hdg < 360.0) {
                g.has_course = true;
                g.course_deg = hdg;
            }
        }
        return g;
    }

    bool detect_ui_popup(DisplayView* root) const noexcept {
        if (read_dv_truth(dv_hvac_popup_) == 1 ||
            read_dv_truth(dv_controls_drawer_) == 1 ||
            read_dv_truth(dv_assistant_open_) == 1 ||
            read_dv_truth(dv_car_assist_open_) == 1 ||
            read_dv_truth(dv_voice_cmd_open_) == 1 ||
            read_dv_truth(dv_bug_report_) == 1 ||
            read_dv_truth(dv_ponr_popup_) == 1 ||
            read_dv_truth(dv_mirrors_popup_) == 1 ||
            read_dv_truth(dv_seats_popup_) == 1 ||
            read_dv_truth(dv_ambient_popup_) == 1) {
            return true;
        }
        if (dv_voice_rec_state_) {
            char vr[32]{};
            if (read_dv_cstr(dv_voice_rec_state_, vr, sizeof(vr)) &&
                std::strcmp(vr, "Inactive") != 0 && std::strcmp(vr, "0") != 0 && std::strcmp(vr, "None") != 0) {
                return true;
            }
        }
        if (is_center_controls_panel_open(theCenterDisplay)) return true;
        if (is_subview_visible(root, "M3HVACPopup") ||
            is_subview_visible(root, "HVACPopup") ||
            is_subview_visible(root, "ControlsPopup") ||
            is_subview_visible(root, "VoiceRecCard") ||
            is_subview_visible(root, "WakeWordCard")) {
            return true;
        }
        return false;
    }

    void sync_tick() noexcept {
        if (!view_) return;
        DisplayView* root = theCenterDisplay ? static_cast<DisplayView*>(theCenterDisplay) : view_->parentView();

        const char* gear = read_gear_str(reads_[kGear]);
        const double raw_speed = parse_dv_double(reads_[kSpeed], -1.0) * 1.609344;
        const int speed_kph = raw_speed > 0.0 ? int(raw_speed + 0.5) : 0;
        const double raw_soc = parse_dv_double(reads_[kSoc], -1.0);
        // An unreadable signal is reported as null, never as a plausible default.
        char speed_txt[16] = "null";
        char soc_txt[16] = "null";
        if (raw_speed >= 0.0) std::snprintf(speed_txt, sizeof(speed_txt), "%d", speed_kph);
        if (raw_soc >= 0.0) std::snprintf(soc_txt, sizeof(soc_txt), "%d", raw_soc > 100.0 ? 100 : int(raw_soc + 0.5));
        int display = read_display(reads_[kDisplay]);
        const int64_t now_s = monotonic_sec();
        if (display == 1) {
            screen_off_since_s_ = 0;
        } else if (display == 0) {
            if (screen_off_since_s_ == 0) {
                screen_off_since_s_ = now_s;
            }
        } else if (screen_off_since_s_ > 0) {
            // Preserve screen-off state across deep sleep `<invalid>` transitions.
            display = 0;
        }
        const int64_t off_secs = screen_off_since_s_ > 0 ? now_s - screen_off_since_s_ : 0;

        // Driving safety Z-order: hide immediately on Reverse or CameraPopup; stay below BlindSpotOverlayView
        const bool cam_popup = (find_subview(root, "CameraPopup") && find_subview(root, "CameraPopup")->isVisible(nullptr)) ||
                               (find_subview(root, "CameraPopupV2") && find_subview(root, "CameraPopupV2")->isVisible(nullptr));
        if (std::strcmp(gear, "reverse") == 0 || cam_popup) {
            if (!hidden_for_safety_) {
                view_->resignTouchFocus();
                view_->touchCanceled(0);
                view_->show(false);
                hidden_for_safety_ = true;
            }
        } else {
            if (hidden_for_safety_) {
                view_->setFrame(frame_of(now_.car));
                view_->show(true);
                hidden_for_safety_ = false;
            }
            if (root && read_dv_truth(reads_[kBlindSpot]) == 1) {
                if (DisplayView* bs = find_subview(root, "BlindSpotOverlayView")) {
                    view_->lower(bs);
                }
            }
        }

        const GpsSample gps = sample_gps();
        const bool ui_popup = detect_ui_popup(root);
        const uint32_t driver_alert_mask = detect_driver_alert_mask();
        const bool driver_alert = driver_alert_mask != 0;
        sync_prompt_volume();

        const double raw_lat = (gps.valid ? gps.lat : parse_dv_double(reads_[kLatitude], 0.0)) * 1000000.0;
        const double raw_lon = (gps.valid ? gps.lon : parse_dv_double(reads_[kLongitude], 0.0)) * 1000000.0;
        const long long lat_e6 = static_cast<long long>(raw_lat >= 0.0 ? (raw_lat + 0.5) : (raw_lat - 0.5));
        const long long lon_e6 = static_cast<long long>(raw_lon >= 0.0 ? (raw_lon + 0.5) : (raw_lon - 0.5));

        // Body actions need a readable speed of exactly 0; a missing speed signal keeps them locked.
        last_parked_zero_ = (std::strcmp(gear, "park") == 0 && raw_speed >= 0.0 && speed_kph == 0);

        char gps_json[320] = "null";
        if (gps.valid) {
            char alt_s[24] = "null", hdop_s[24] = "null", sats_s[16] = "null", spd_s[24] = "null", hdg_s[24] = "null";
            if (gps.has_alt) std::snprintf(alt_s, sizeof(alt_s), "%.1f", gps.alt_m);
            if (gps.has_hdop) std::snprintf(hdop_s, sizeof(hdop_s), "%.2f", gps.hdop);
            if (gps.sats > 0) std::snprintf(sats_s, sizeof(sats_s), "%d", gps.sats);
            if (gps.has_speed) std::snprintf(spd_s, sizeof(spd_s), "%.3f", gps.speed_mps);
            if (gps.has_course) std::snprintf(hdg_s, sizeof(hdg_s), "%.1f", gps.course_deg);
            std::snprintf(
                gps_json, sizeof(gps_json),
                "{\"utc_ms\":%llu,\"lat\":%.7f,\"lon\":%.7f,\"alt_m\":%s,\"hdop\":%s,\"sats\":%s,\"speed_mps\":%s,\"course_deg\":%s}",
                static_cast<unsigned long long>(gps.utc_ms), gps.lat, gps.lon,
                alt_s, hdop_s, sats_s, spd_s, hdg_s
            );
        }

        char line[1024]{};
        int n = std::snprintf(
            line, sizeof(line),
            "{\"type\":\"telemetry\",\"gear\":\"%s\",\"speed_kph\":%s,\"battery_soc_percent\":%s,"
            "\"day_mode\":%s,\"display_on\":%s,\"display_off_seconds\":%lld,"
            "\"vin\":\"%s\",\"lat_e6\":%lld,\"lon_e6\":%lld,\"ui_popup\":%s,\"driver_alert\":%s,\"driver_alert_mask\":%u,\"gps\":%s}\n",
            gear, speed_txt, soc_txt, json_truth(read_dv_truth(reads_[kDayMode])), json_truth(display),
            static_cast<long long>(off_secs),
            vin_, lat_e6, lon_e6, ui_popup ? "true" : "false", driver_alert ? "true" : "false",
            static_cast<unsigned>(driver_alert_mask), gps_json
        );
        if (n > 0 && size_t(n) < sizeof(line)) {
            send_line(line, size_t(n));
        }
    }

    void send_steering_key(const char* key) noexcept {
        char line[128]{};
        int n = std::snprintf(line, sizeof(line), "{\"type\":\"steering_key\",\"key\":\"%s\"}\n", key);
        if (n > 0) send_line(line, size_t(n));
    }

    void drain_daemon_commands() noexcept {
        if (sock_fd_ < 0) return;
        char chunk[2048]{};
        while (sock_fd_ >= 0) {
            ssize_t n = ::recv(sock_fd_, chunk, sizeof(chunk), MSG_DONTWAIT);
            if (n == 0) {
                // Daemon restarted or closed connection -> close cleanly so next tick reconnects
                close_sock();
                rx_len_ = 0;
                rx_overflow_ = false;
                return;
            }
            if (n < 0) {
                if (errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR) {
                    close_sock();
                    rx_len_ = 0;
                    rx_overflow_ = false;
                }
                return;
            }
            for (ssize_t i = 0; i < n; ++i) {
                if (chunk[i] == '\n') {
                    if (!rx_overflow_) {
                        rx_line_[rx_len_] = '\0';
                        handle_command_line(rx_line_);
                    }
                    rx_len_ = 0;
                    rx_overflow_ = false;
                } else if (!rx_overflow_) {
                    if (rx_len_ + 1 < sizeof(rx_line_)) {
                        rx_line_[rx_len_++] = chunk[i];
                    } else {
                        rx_overflow_ = true;
                    }
                }
            }
        }
    }

    void handle_command_line(const char* json) noexcept {
        char cmd[32]{};
        if (!extract_json_str(json, "cmd", cmd, sizeof(cmd))) return;

        if (std::strcmp(cmd, "table") == 0) {
            // Names can change under way. The window and the buttons keep what they started with.
            // A table given up after crashes stays out; a later one may be the repair.
            const unsigned waiting = waiting_table_version();
            Chosen next;
            if ((std::strcmp(now_.source, "fallback") != 0 || waiting != waiting_) && choose_car(true, next)) {
                now_ = next;
                waiting_ = waiting;
                bind_vehicle_signals();
            }
            send_hello();
        } else if (std::strcmp(cmd, "voice_capture") == 0) {
            bool active = false;
            if (extract_json_bool(json, "active", active)) {
                voice_capture_active_ = active;
                if (!active) restore_voice_native();
            }
        } else if (std::strcmp(cmd, "wheel_state") == 0) {
            bool vc = false;
            if (extract_json_bool(json, "voice_capture", vc)) {
                voice_capture_active_ = vc;
                if (!vc) restore_voice_native();
            }
            char phone[24]{};
            if (extract_json_str(json, "phone_state", phone, sizeof(phone))) {
                PhoneCallState next = PhoneCallState::None;
                if (std::strcmp(phone, "ringing") == 0) next = PhoneCallState::Ringing;
                else if (std::strcmp(phone, "active") == 0) next = PhoneCallState::Active;
                if (next != phone_state_) {
                    phone_state_ = next;
                    call_hold_armed_[0] = call_hold_armed_[1] = false;
                }
            }
            bool prompt = false;
            if (extract_json_bool(json, "prompt_playing", prompt)) {
                prompt_playing_ = prompt;
                sync_prompt_volume();
            }
        } else if (std::strcmp(cmd, "set_dv") == 0) {
            char key[96]{};
            char val[128]{};
            if (!extract_json_str(json, "key", key, sizeof(key)) ||
                !extract_json_str(json, "value", val, sizeof(val))) {
                return;
            }
            const WritableSignal* sig = find_writable_signal(key);
            if (is_tier0_forbidden_dv(key) || !sig) {
                send_dv_nack("", "not_writable");
                return;
            }
            if (sig->requires_park && !last_parked_zero_) {
                send_dv_nack(sig->key, "interlock_not_parked");
                return;
            }
            DataValue* dv = lookup_dv(key);
            if (!dv) {
                send_dv_nack(sig->key, "dv_not_found");
                return;
            }
            // `prev` is what the daemon restores later, so it is only reported when read back faithfully.
            auto is_usable_dv_str = [](const char* s) noexcept -> bool {
                return s[0] != '\0' &&
                       std::strcmp(s, "<invalid>") != 0 &&
                       std::strcmp(s, "@invalid") != 0 &&
                       std::strcmp(s, "<redacted>") != 0;
            };
            char prev_raw[128]{};
            char prev[128]{};
            const bool prev_known = read_dv_cstr(dv, prev_raw, sizeof(prev_raw)) &&
                                    is_usable_dv_str(prev_raw) &&
                                    copy_json_safe(prev_raw, prev, sizeof(prev));
            QVariant qv(QString::fromUtf8(val));
            dv->setValue(qv, true);
            // Read back what the car holds now, so "done" is only claimed when it is.
            char now_raw[128]{};
            char now[128]{};
            const bool now_known = read_dv_cstr(dv, now_raw, sizeof(now_raw)) &&
                                   is_usable_dv_str(now_raw) &&
                                   copy_json_safe(now_raw, now, sizeof(now));
            char ack[480]{};
            int len = std::snprintf(ack, sizeof(ack),
                "{\"type\":\"dv_ack\",\"ok\":true,\"key\":\"%s\",\"prev\":\"%s\",\"prev_known\":%s,\"now\":\"%s\",\"now_known\":%s}\n",
                sig->key, prev_known ? prev : "", prev_known ? "true" : "false",
                now_known ? now : "", now_known ? "true" : "false");
            if (len > 0 && size_t(len) < sizeof(ack)) send_line(ack, size_t(len));
        } else if (std::strcmp(cmd, "body_action") == 0) {
            char action[64]{};
            if (!extract_json_str(json, "action", action, sizeof(action))) return;
            // Echoed back so the daemon can match this answer to its request.
            char raw_id[40]{};
            char id[40]{};
            if (extract_json_str(json, "id", raw_id, sizeof(raw_id)) && !copy_json_safe(raw_id, id, sizeof(id))) id[0] = '\0';
            // The daemon has checked it too. This is the last place that can.
            if (action_requires_park(action) && !last_parked_zero_) {
                send_body_ack(id, false, action, "interlock_not_parked");
                return;
            }
            size_t a = 0;
            while (a < kActionCount && std::strcmp(kActions[a], action) != 0) ++a;
            DataValue* dv = a < kActionCount ? acts_[a] : nullptr;
            if (!dv) {
                send_body_ack(id, false, action, "signal_unavailable");
                return;
            }
            if (done_[a]) {
                char said[64]{};
                const int is = read_dv_cstr(done_[a], said, sizeof(said)) ? detail::says(said, now_.car.done_value[a]) : -1;
                if (is != 0) {
                    send_body_ack(id, is > 0, action, is > 0 ? "" : "state_unknown", is > 0);
                    return;
                }
            }
            QVariant qv(QString::fromUtf8(now_.car.act_value[a]));
            dv->setValue(qv, true);
            send_body_ack(id, true, action, "");
        } else if (std::strcmp(cmd, "ui_tweak") == 0) {
            char view_name[64]{};
            bool hidden = false;
            if (!extract_json_str(json, "view", view_name, sizeof(view_name)) ||
                !extract_json_bool(json, "hidden", hidden)) {
                return;
            }
            apply_ui_tweak(view_name, hidden);
        } else if (std::strcmp(cmd, "ui_tweak_reset") == 0) {
            restore_all_ui_tweaks();
        } else if (std::strcmp(cmd, "hook_state") == 0) {
            bool geo = false;
            bool ota_ui = false;
            const bool has_geo = extract_json_bool(json, "service_geofence", geo);
            const bool has_ota = extract_json_bool(json, "ota_ui_suppress", ota_ui);
            if (has_geo) hooks_.sync_geofence(geo);
            if (has_ota) hooks_.sync_ota_ui(ota_ui, is_flashing_busy());
        }
    }

    static bool contains_icase(const char* hay, const char* needle) noexcept {
        if (!hay || !needle || !needle[0]) return false;
        for (size_t i = 0; hay[i]; ++i) {
            size_t j = 0;
            while (needle[j] && hay[i + j]) {
                char a = hay[i + j];
                char b = needle[j];
                if (a >= 'A' && a <= 'Z') a = char(a - 'A' + 'a');
                if (b >= 'A' && b <= 'Z') b = char(b - 'A' + 'a');
                if (a != b) break;
                ++j;
            }
            if (!needle[j]) return true;
        }
        return false;
    }

    // Hardcoded driving-safety blacklist: speedometer, PRND gear rail, telltales, alerts, AP takeover,
    // backup/blind-spot cameras, and EvuiOS's own host container can NEVER be hidden or altered.
    static bool is_protected_ui_view(const char* name) noexcept {
        if (!name || !detail::is_word(name, 63)) return true;
        static const char* const kProtected[] = {
            "speed", "gear", "drivestate", "prnd", "telltale", "alert", "warning",
            "takeover", "camera", "blindspot", "reverse", "autopilot", "airbag",
            "brake", "fcw", "evuioshub"
        };
        for (const char* bad : kProtected) {
            if (contains_icase(name, bad)) return true;
        }
        return false;
    }

    DisplayView* lookup_tweakable_view(const char* name) noexcept {
        if (!name || !name[0] || is_protected_ui_view(name) || !theCenterDisplay) return nullptr;
        DisplayView* target = theCenterDisplay->getSubViewByUIMarkupName(QString::fromUtf8(name), true);
        if (!target || target == view_ || target == static_cast<DisplayView*>(theCenterDisplay)) return nullptr;
        return target;
    }

    void apply_ui_tweak(const char* name, bool hidden) noexcept {
        if (is_protected_ui_view(name) || !theCenterDisplay) return;
        for (auto& slot : saved_ui_views_) {
            if (slot.active && std::strcmp(slot.name, name) == 0) {
                if (DisplayView* live = lookup_tweakable_view(slot.name)) {
                    live->show(hidden ? false : slot.orig_visible);
                }
                if (!hidden) {
                    slot.active = false;
                    slot.name[0] = '\0';
                }
                return;
            }
        }
        if (!hidden) return;
        DisplayView* target = lookup_tweakable_view(name);
        if (!target) return;
        for (auto& slot : saved_ui_views_) {
            if (!slot.active) {
                std::strncpy(slot.name, name, sizeof(slot.name) - 1);
                slot.name[sizeof(slot.name) - 1] = '\0';
                slot.orig_visible = target->isVisible(nullptr);
                slot.active = true;
                target->show(false);
                return;
            }
        }
    }

    void restore_all_ui_tweaks() noexcept {
        for (auto& slot : saved_ui_views_) {
            if (slot.active) {
                if (DisplayView* live = lookup_tweakable_view(slot.name)) {
                    live->show(slot.orig_visible);
                }
                slot.active = false;
                slot.name[0] = '\0';
            }
        }
    }

    // What works on this car, so that nobody is asked about something that cannot be done.
    void send_hello() noexcept {
        char line[1024]{};
        size_t n = size_t(std::snprintf(line, sizeof(line), "{\"type\":\"hello\",\"table\":%u,\"source\":\"%s\",\"frame\":[%d,%d,%d,%d],\"missing\":[",
                                        now_.car.version, now_.source, now_.car.frame[0], now_.car.frame[1], now_.car.frame[2], now_.car.frame[3]));
        const char* comma = "";
        for (size_t r = 0; r < kReadCount; ++r) {
            if (reads_[r]) continue;
            n += size_t(std::snprintf(line + n, sizeof(line) - n, "%s\"%s\"", comma, kReadNames[r]));
            comma = ",";
        }
        if (!has_wheel_) {
            n += size_t(std::snprintf(line + n, sizeof(line) - n, "%s\"wheel\"", comma));
            comma = ",";
        }
        for (const auto& sig : kWritableSignals) {
            if (lookup_dv(sig.key)) continue;
            n += size_t(std::snprintf(line + n, sizeof(line) - n, "%s\"%s\"", comma, sig.key));
            comma = ",";
        }
        n += size_t(std::snprintf(line + n, sizeof(line) - n, "],\"actions\":["));
        comma = "";
        for (size_t a = 0; a < kActionCount; ++a) {
            if (!acts_[a]) continue;
            n += size_t(std::snprintf(line + n, sizeof(line) - n, "%s\"%s\"", comma, kActions[a]));
            comma = ",";
        }
        n += size_t(std::snprintf(line + n, sizeof(line) - n, "]}\n"));
        send_line(line, n);
    }

    // `done`: it was so already.
    void send_body_ack(const char* id, bool ok, const char* action, const char* reason, bool done = false) noexcept {
        char safe_action[64]{};
        if (!copy_json_safe(action, safe_action, sizeof(safe_action))) safe_action[0] = '\0';
        char line[256]{};
        int len = std::snprintf(line, sizeof(line),
            "{\"type\":\"body_ack\",\"id\":\"%s\",\"ok\":%s,\"done\":%s,\"action\":\"%s\",\"reason\":\"%s\"}\n",
            id, ok ? "true" : "false", done ? "true" : "false", safe_action, reason);
        if (len > 0 && size_t(len) < sizeof(line)) send_line(line, size_t(len));
    }

    void send_dv_nack(const char* key, const char* reason) noexcept {
        char line[224]{};
        int len = std::snprintf(line, sizeof(line),
            "{\"type\":\"dv_ack\",\"ok\":false,\"key\":\"%s\",\"reason\":\"%s\"}\n", key, reason);
        if (len > 0 && size_t(len) < sizeof(line)) send_line(line, size_t(len));
    }

    bool ensure_sock() noexcept {
        if (sock_fd_ >= 0) return true;
        int fd = ::socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
        if (fd < 0) return false;
        sockaddr_un addr{};
        addr.sun_family = AF_UNIX;
        std::strncpy(addr.sun_path, kVehicleBridgeSock, sizeof(addr.sun_path) - 1);
        if (::connect(fd, reinterpret_cast<const sockaddr*>(&addr), sizeof(addr)) != 0) {
            ::close(fd);
            return false;
        }
        sock_fd_ = fd;
        rx_len_ = 0;
        rx_overflow_ = false;
        send_hello();
        return sock_fd_ >= 0;
    }

    void close_sock() noexcept {
        if (sock_fd_ >= 0) {
            ::close(sock_fd_);
            sock_fd_ = -1;
        }
        voice_capture_active_ = false;
        phone_state_ = PhoneCallState::None;
        call_hold_armed_[0] = call_hold_armed_[1] = false;
        prompt_playing_ = false;
        restore_all_ui_tweaks();
        restore_prompt_volume();
        restore_voice_native();
    }

    void send_line(const char* buf, size_t len) noexcept {
        if (!ensure_sock()) return;
        ssize_t n = ::send(sock_fd_, buf, len, MSG_NOSIGNAL | MSG_DONTWAIT);
        if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR)) {
            return;
        }
        if (n != ssize_t(len)) {
            close_sock();
        }
    }

    ExternalInteractiveView* view_ = nullptr;
    Chosen now_;
    unsigned waiting_ = 0;
    int64_t started_s_ = 0;
    bool steady_ = false;
    DataValue* reads_[kReadCount]{};
    DataValue* acts_[kActionCount]{};
    DataValue* done_[kActionCount]{};
    DataValue* dv_geo_valid_ = nullptr;
    DataValue* dv_geo_ts_ = nullptr;
    DataValue* dv_geo_lat_ = nullptr;
    DataValue* dv_geo_lon_ = nullptr;
    DataValue* dv_geo_elv_ = nullptr;
    DataValue* dv_geo_hdop_ = nullptr;
    DataValue* dv_geo_sats_ = nullptr;
    DataValue* dv_geo_spd_ = nullptr;
    DataValue* dv_geo_hdg_ = nullptr;
    DataValue* dv_geo_true_hdg_ = nullptr;
    DataValue* dv_stw_mode_ = nullptr;
    DataValue* dv_msg_display_ = nullptr;
    DataValue* dv_hvac_popup_ = nullptr;
    DataValue* dv_controls_drawer_ = nullptr;
    DataValue* dv_assistant_open_ = nullptr;
    DataValue* dv_car_assist_open_ = nullptr;
    DataValue* dv_voice_cmd_open_ = nullptr;
    DataValue* dv_voice_rec_state_ = nullptr;
    DataValue* dv_bug_report_ = nullptr;
    DataValue* dv_ponr_popup_ = nullptr;
    DataValue* dv_mirrors_popup_ = nullptr;
    DataValue* dv_seats_popup_ = nullptr;
    DataValue* dv_ambient_popup_ = nullptr;
    DataValue* dv_audio_vol_ = nullptr;
    DataValue* dv_nav_vol_ = nullptr;
    DataValue* dv_mute_audio_ = nullptr;
    DataValue* dv_mute_nav_ = nullptr;
    DataValue* dv_fcw_ = nullptr;
    DataValue* dv_addw_ = nullptr;
    DataValue* dv_ddaw_ = nullptr;
    DataValue* dv_addw_en_ = nullptr;
    DataValue* dv_ddaw_en_ = nullptr;
    DataValue* dv_hands_on_ = nullptr;
    DataValue* dv_park_assist_ = nullptr;
    DataValue* dv_park_ap_ = nullptr;
    DataValue* dv_alert_img_ = nullptr;
    DataValue* dv_ap_takeover_ = nullptr;
    DataValue* dv_center_takeover_ = nullptr;
    DataValue* dv_sw_installing_ = nullptr;
    DataValue* dv_sw_gw_installing_ = nullptr;
    QtCarHookController hooks_;
    uint32_t tick_count_ = 0;
    QObject* voice_btn_ = nullptr;
    bool voice_capture_active_ = false;
    bool voice_hold_detached_ = false;
    PhoneCallState phone_state_ = PhoneCallState::None;
    bool call_hold_armed_[2]{};
    bool prompt_playing_ = false;
    bool prompt_volume_selected_ = false;
    bool has_saved_volume_target_ = false;
    StwVolumeTarget saved_volume_target_{};
    bool has_wheel_ = false;

    struct SavedUiView {
        char name[64]{};
        bool orig_visible = true;
        bool active = false;
    };
    SavedUiView saved_ui_views_[16]{};

    char vin_[32]{};
    char rx_line_[8192]{};
    size_t rx_len_ = 0;
    bool rx_overflow_ = false;
    int timer_id_ = 0;
    int sock_fd_ = -1;
    int64_t screen_off_since_s_ = 0;
    bool hidden_for_safety_ = false;
    bool last_parked_zero_ = false;
};

const QMetaObject EvuiOsBridgeAgent::staticMetaObject = {
    {&QObject::staticMetaObject, kHubMetaStrings, kHubMetaData, nullptr}
};

} // namespace

extern "C" __attribute__((visibility("default"))) DisplayView* LoadPlugin(void* host_ctx, DisplayView* parent) {
    (void)host_ctx;
    LoadGuard guard;
    const unsigned waiting = waiting_table_version();
    const int unfinished = guard.unfinished(waiting);
    if (unfinished >= kTriesAtAll) {
        std::fputs("[EvuiOS-QtCar] The interface kept stopping early; not loading until the car computer restarts.\n", stderr);
        return nullptr;
    }
    // An updated table needs the guard: without it, a mistake could never be left behind.
    Chosen chosen;
    if (!choose_car(unfinished >= 0 && unfinished < kTriesWithUpdate, chosen)) {
        std::fputs("[EvuiOS-QtCar] This build of the car's interface is not in the car table; not loading.\n", stderr);
        return nullptr;
    }

    DisplayView* target_parent = parent;
    if (!target_parent && theCenterDisplay) {
        target_parent = find_subview(theCenterDisplay, "popups");
        if (!target_parent) target_parent = static_cast<DisplayView*>(theCenterDisplay);
    }
    if (!target_parent) return nullptr;

    if (!guard.note(unfinished + 1, waiting) && std::strcmp(chosen.source, "update") == 0) return nullptr;
    void* mem = ::operator new(chosen.car.view_size, std::nothrow);
    if (!mem) return nullptr;
    auto* view = new (mem) ExternalInteractiveView(target_parent, QString::fromUtf8("EvuiOSHub"), true);
    view->setViewName(QString::fromUtf8("EvuiOSHubView"));
    view->setFrame(frame_of(chosen.car));

    new (std::nothrow) EvuiOsBridgeAgent(view, chosen, waiting);
    std::fputs("[EvuiOS-QtCar] EvuiOSHubView native Dock container & vehicle signal bridge ready.\n", stderr);
    return view;
}

extern "C" __attribute__((visibility("default"))) int evuios_qtcar_register_apps_dir(const char* apps_dir) {
    Chosen chosen;
    if (!apps_dir || !theAppManager || !choose_car(false, chosen)) return -1;
    theAppManager->discoverApps(QString::fromUtf8(apps_dir), true);
    return 0;
}

#endif // defined(__linux__)
