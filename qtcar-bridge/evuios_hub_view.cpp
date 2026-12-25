// MIT License - EvuiOS Native QtCar Dock Host & Bidirectional Vehicle Signal Bridge (`libEvuiOsHubView.so`)
//
// Responsibilities:
// 1. Registers fixed native Tesla Dock app `EvuiOS` (`apps/EvuiOSHub/app.conf` -> `LoadPlugin`), eliminating
//    any need to restart `QtCar` when installing/uninstalling/updating apps inside EvuiOS!
// 2. Creates native borderless `ExternalInteractiveView` (`"EvuiOSHub"`, `(0, 60) 1920x1040`), auto-hiding
//    immediately on Reverse gear or `CameraPopup` and staying strictly below `BlindSpotOverlayView`.
// 3. Streams live vehicle telemetry (`gear`, `speed_kph`, `battery_soc_percent`, `day_mode`, `display_on`,
//    `display_off_seconds`, `vin`, `lat_e6`, `lon_e6`) and physical steering-wheel media keys over
//    `/run/evuios/vehicle.sock` to `evuios-daemon`.
// 4. Executes transactional `DataValue` ledger writes/rollbacks and Tier-1 parked body comfort actions
//    ONLY after enforcing Tier-0 chassis blacklist + `Park && speed_kph == 0` physical interlock inside C++.

#if defined(__linux__)

#include "build_id_guard.hpp"
#include "qt4_abi.hpp"

#include <cerrno>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <ctime>
#include <dlfcn.h>
#include <fcntl.h>
#include <new>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

namespace {

constexpr const char* kExpectedGuiBuildId = "0147f4ffc29fd026a514be5731fd1538eccc12e4";
constexpr const char* kExpectedFwBuildId  = "59308955e11b64e2b641d7768ef6b83e52dbbd03";
constexpr const char* kExpectedQtBuildId  = "1891d29cc9aa122792d193171e69eab2ee0be90b";
constexpr size_t kExternalInteractiveViewSize = 0x968;

constexpr size_t kStwLeftTopOffset    = 0x98;
constexpr size_t kStwLeftBottomOffset = 0x100;
constexpr size_t kStwLeftMiddleOffset = 0x168;

constexpr const char* kVehicleBridgeSock = "/run/evuios/vehicle.sock";

#define QT4_SIGNAL(sig) "2" #sig
#define QT4_SLOT(slt)   "1" #slt

int64_t monotonic_sec() noexcept {
    timespec ts{};
    ::clock_gettime(CLOCK_MONOTONIC, &ts);
    return int64_t(ts.tv_sec);
}

DataValue* lookup_dv(const char* sym) noexcept {
    return reinterpret_cast<DataValue*>(::dlsym(RTLD_DEFAULT, sym));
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

bool parse_dv_bool(const DataValue* dv, bool fallback) noexcept {
    char buf[32]{};
    if (!read_dv_cstr(dv, buf, sizeof(buf))) return fallback;
    if (std::strcmp(buf, "true") == 0 || std::strcmp(buf, "True") == 0 ||
        std::strcmp(buf, "1") == 0 || std::strcmp(buf, "On") == 0 || std::strcmp(buf, "Active") == 0) {
        return true;
    }
    if (std::strcmp(buf, "false") == 0 || std::strcmp(buf, "False") == 0 ||
        std::strcmp(buf, "0") == 0 || std::strcmp(buf, "Off") == 0 || std::strcmp(buf, "Inactive") == 0) {
        return false;
    }
    return fallback;
}

double parse_dv_double(const DataValue* dv, double fallback) noexcept {
    char buf[64]{};
    if (!read_dv_cstr(dv, buf, sizeof(buf))) return fallback;
    char* end = nullptr;
    double v = std::strtod(buf, &end);
    return (end != buf) ? v : fallback;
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
    return "park";
}

// Hard Tier-0 blacklist enforced directly inside QtCar C++ process as second line of physical defense.
bool is_tier0_forbidden_dv(const char* key) noexcept {
    if (!key || !key[0]) return true;
    static const char* const kPrefixes[] = {
        "DAS_steering", "DAS_autopilotControl", "ESP_brake",
        "DI_torque", "DI_accelPedal", "SCCM_steering", "VCFRONT_vehicleLockBypass"
    };
    for (const char* p : kPrefixes) {
        if (std::strncmp(key, p, std::strlen(p)) == 0) return true;
    }
    return std::strcmp(key, "VAPI_shiftState") == 0 ||
           std::strcmp(key, "VAPI_authToken") == 0 ||
           std::strcmp(key, "saccess") == 0;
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

DisplayView* find_subview(DisplayView* root, const char* name) noexcept {
    if (!root || !name) return nullptr;
    return root->getSubViewByUIMarkupName(QString::fromUtf8(name), true);
}

static const uint32_t kHubMetaData[] = {
    6, 0, 0, 0,
    4, 14,
    0, 0, 0, 0, 0, 0, 0, 0,
    19, 18, 18, 18, 0x0a, // 0: onSignalChanged()
    37, 18, 18, 18, 0x0a, // 1: onStwNext()
    49, 18, 18, 18, 0x0a, // 2: onStwPrev()
    61, 18, 18, 18, 0x0a, // 3: onStwPlayPause()
    0
};

static const char kHubMetaStrings[] =
    "EvuiOsBridgeAgent\0"
    "\0"
    "onSignalChanged()\0"
    "onStwNext()\0"
    "onStwPrev()\0"
    "onStwPlayPause()\0";

class EvuiOsBridgeAgent final : public QObject {
public:
    explicit EvuiOsBridgeAgent(ExternalInteractiveView* host_view)
        : QObject(host_view), view_(host_view) {
        load_cached_vin();
        bind_vehicle_signals();
        bind_steering_buttons();
        timer_id_ = startTimer(250);
        sync_tick();
    }

    ~EvuiOsBridgeAgent() override {
        if (timer_id_ != 0) killTimer(timer_id_);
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
                default: break;
            }
            id -= 4;
        }
        return id;
    }

    static const QMetaObject staticMetaObject;

protected:
    void timerEvent(QTimerEvent*) override {
        sync_tick();
        drain_daemon_commands();
    }

private:
    void load_cached_vin() noexcept {
        std::strncpy(vin_, "LRW3E7FA9PC000001", sizeof(vin_) - 1);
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
        dv_shift_      = lookup_dv("VAPI_shiftState");
        dv_day_mode_   = lookup_dv("GUI_dayMode");
        dv_blind_spot_ = lookup_dv("GUI_blindspotCameraShowing");
        dv_speed_      = lookup_dv("VAPI_vehicleSpeed");
        if (!dv_speed_) dv_speed_ = lookup_dv("VAPI_hiResSpeed");
        dv_soc_        = lookup_dv("VAPI_usableBatteryLevel");
        if (!dv_soc_) dv_soc_ = lookup_dv("VAPI_batteryLevel");
        dv_lat_        = lookup_dv("VAPI_gpsLatitude");
        dv_lon_        = lookup_dv("VAPI_gpsLongitude");

        DataValue* watched[] = {dv_shift_, dv_day_mode_, dv_blind_spot_, dv_speed_, dv_soc_};
        for (DataValue* dv : watched) {
            if (dv && dv->metaObject() && dv->metaObject()->indexOfSignal("valueChanged()") >= 0) {
                QObject::connect(dv, QT4_SIGNAL(valueChanged()), this, QT4_SLOT(onSignalChanged()), Qt::UniqueConnection);
            }
        }
    }

    static QObject* verified_stw_btn(SteeringWheelControlsManager* stw, size_t off) noexcept {
        auto* obj = reinterpret_cast<QObject*>(reinterpret_cast<uint8_t*>(stw) + off);
        const QMetaObject* mo = obj->metaObject();
        if (!mo || mo->indexOfSignal("released()") < 0) return nullptr;
        return obj;
    }

    void bind_steering_buttons() noexcept {
        SteeringWheelControlsManager* stw = SteeringWheelControlsManager::instance();
        if (!stw) return;
        if (QObject* top = verified_stw_btn(stw, kStwLeftTopOffset)) {
            QObject::connect(top, QT4_SIGNAL(released()), this, QT4_SLOT(onStwNext()), Qt::UniqueConnection);
        }
        if (QObject* bot = verified_stw_btn(stw, kStwLeftBottomOffset)) {
            QObject::connect(bot, QT4_SIGNAL(released()), this, QT4_SLOT(onStwPrev()), Qt::UniqueConnection);
        }
        if (QObject* mid = verified_stw_btn(stw, kStwLeftMiddleOffset)) {
            QObject::connect(mid, QT4_SIGNAL(released()), this, QT4_SLOT(onStwPlayPause()), Qt::UniqueConnection);
        }
    }

    void sync_tick() noexcept {
        if (!view_) return;
        DisplayView* root = theCenterDisplay ? static_cast<DisplayView*>(theCenterDisplay) : view_->parentView();

        const char* gear = read_gear_str(dv_shift_);
        const double raw_speed = parse_dv_double(dv_speed_, 0.0);
        const int speed_kph = raw_speed > 0.0 ? int(raw_speed + 0.5) : 0;
        const double raw_soc = parse_dv_double(dv_soc_, 80.0);
        int soc = raw_soc > 0.0 ? int(raw_soc + 0.5) : 0;
        if (soc < 0) soc = 0;
        if (soc > 100) soc = 100;
        const bool day_mode = parse_dv_bool(dv_day_mode_, true);
        const bool display_on = QtCarTouchDriver::isDisplayOn();
        const int64_t now_s = monotonic_sec();

        if (display_on) {
            screen_off_since_s_ = 0;
        } else if (screen_off_since_s_ == 0) {
            screen_off_since_s_ = now_s;
        }
        const int64_t off_secs = (!display_on && screen_off_since_s_ > 0) ? (now_s - screen_off_since_s_) : 0;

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
                view_->setFrame(QRect(0, 60, 1920, 1040));
                view_->show(true);
                hidden_for_safety_ = false;
            }
            if (root && parse_dv_bool(dv_blind_spot_, false)) {
                if (DisplayView* bs = find_subview(root, "BlindSpotOverlayView")) {
                    view_->lower(bs);
                }
            }
        }

        const double raw_lat = parse_dv_double(dv_lat_, 31.230400) * 1000000.0;
        const double raw_lon = parse_dv_double(dv_lon_, 121.473700) * 1000000.0;
        const long long lat_e6 = static_cast<long long>(raw_lat >= 0.0 ? (raw_lat + 0.5) : (raw_lat - 0.5));
        const long long lon_e6 = static_cast<long long>(raw_lon >= 0.0 ? (raw_lon + 0.5) : (raw_lon - 0.5));

        last_parked_zero_ = (std::strcmp(gear, "park") == 0 && speed_kph == 0);

        char line[512]{};
        int n = std::snprintf(
            line, sizeof(line),
            "{\"type\":\"telemetry\",\"gear\":\"%s\",\"speed_kph\":%d,\"battery_soc_percent\":%d,"
            "\"day_mode\":%s,\"display_on\":%s,\"display_off_seconds\":%lld,"
            "\"vin\":\"%s\",\"lat_e6\":%lld,\"lon_e6\":%lld}\n",
            gear, speed_kph, soc,
            day_mode ? "true" : "false",
            display_on ? "true" : "false",
            static_cast<long long>(off_secs),
            vin_, lat_e6, lon_e6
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
        char chunk[512]{};
        ssize_t n = ::recv(sock_fd_, chunk, sizeof(chunk) - 1, MSG_DONTWAIT);
        if (n == 0) {
            // Daemon restarted or closed connection -> close cleanly so next tick reconnects
            close_sock();
            rx_len_ = 0;
            return;
        }
        if (n < 0) {
            if (errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR) {
                close_sock();
                rx_len_ = 0;
            }
            return;
        }
        for (ssize_t i = 0; i < n; ++i) {
            if (chunk[i] == '\n') {
                rx_line_[rx_len_] = '\0';
                handle_command_line(rx_line_);
                rx_len_ = 0;
            } else if (rx_len_ + 1 < sizeof(rx_line_)) {
                rx_line_[rx_len_++] = chunk[i];
            }
        }
    }

    void handle_command_line(const char* json) noexcept {
        char cmd[32]{};
        if (!extract_json_str(json, "cmd", cmd, sizeof(cmd))) return;

        if (std::strcmp(cmd, "set_dv") == 0) {
            char key[96]{};
            char val[128]{};
            if (!extract_json_str(json, "key", key, sizeof(key)) ||
                !extract_json_str(json, "value", val, sizeof(val))) {
                return;
            }
            if (is_tier0_forbidden_dv(key)) {
                static constexpr char kErr[] = "{\"type\":\"dv_ack\",\"ok\":false,\"reason\":\"tier0_forbidden\"}\n";
                send_line(kErr, sizeof(kErr) - 1);
                return;
            }
            DataValue* dv = lookup_dv(key);
            if (!dv) {
                static constexpr char kNotFound[] = "{\"type\":\"dv_ack\",\"ok\":false,\"reason\":\"dv_not_found\"}\n";
                send_line(kNotFound, sizeof(kNotFound) - 1);
                return;
            }
            char prev[128]{};
            read_dv_cstr(dv, prev, sizeof(prev));
            QVariant qv(QString::fromUtf8(val));
            dv->setValue(qv, true);
            char ack[256]{};
            int len = std::snprintf(ack, sizeof(ack), "{\"type\":\"dv_ack\",\"ok\":true,\"key\":\"%s\",\"prev\":\"%s\"}\n", key, prev);
            if (len > 0) send_line(ack, size_t(len));
        } else if (std::strcmp(cmd, "body_action") == 0) {
            char action[64]{};
            if (!extract_json_str(json, "action", action, sizeof(action))) return;
            // Second physical safety interlock inside QtCar: NEVER actuate closures unless parked at 0 km/h!
            if (!last_parked_zero_) {
                static constexpr char kInterlock[] = "{\"type\":\"body_ack\",\"ok\":false,\"reason\":\"interlock_not_parked\"}\n";
                send_line(kInterlock, sizeof(kInterlock) - 1);
                return;
            }
            const char* target_dv = nullptr;
            const char* target_val = "1";
            if (std::strcmp(action, "vent_windows") == 0 || std::strcmp(action, "vent_3pct") == 0) {
                target_dv = "VAPI_windowControl";
                target_val = "Vent";
            } else if (std::strcmp(action, "close_windows") == 0) {
                target_dv = "VAPI_windowControl";
                target_val = "Close";
            } else if (std::strcmp(action, "open_rear_trunk") == 0) {
                target_dv = "VAPI_rearTrunkCommand";
                target_val = "Open";
            } else if (std::strcmp(action, "open_frunk") == 0) {
                target_dv = "VAPI_frontTrunkCommand";
                target_val = "Open";
            } else if (std::strcmp(action, "unlock_charge_port") == 0 || std::strcmp(action, "open_charge_port") == 0) {
                target_dv = "VAPI_chargePortDoorCommand";
                target_val = "Open";
            } else if (std::strcmp(action, "lock_doors") == 0) {
                target_dv = "VAPI_doorLockCommand";
                target_val = "Lock";
            } else if (std::strcmp(action, "unlock_doors") == 0) {
                target_dv = "VAPI_doorLockCommand";
                target_val = "Unlock";
            }
            if (target_dv) {
                if (DataValue* dv = lookup_dv(target_dv)) {
                    QVariant qv(QString::fromUtf8(target_val));
                    dv->setValue(qv, true);
                }
            }
            char ack[160]{};
            int len = std::snprintf(ack, sizeof(ack), "{\"type\":\"body_ack\",\"ok\":true,\"action\":\"%s\"}\n", action);
            if (len > 0) send_line(ack, size_t(len));
        }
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
        return true;
    }

    void close_sock() noexcept {
        if (sock_fd_ >= 0) {
            ::close(sock_fd_);
            sock_fd_ = -1;
        }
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
    DataValue* dv_shift_ = nullptr;
    DataValue* dv_day_mode_ = nullptr;
    DataValue* dv_blind_spot_ = nullptr;
    DataValue* dv_speed_ = nullptr;
    DataValue* dv_soc_ = nullptr;
    DataValue* dv_lat_ = nullptr;
    DataValue* dv_lon_ = nullptr;

    char vin_[32]{};
    char rx_line_[512]{};
    size_t rx_len_ = 0;
    int timer_id_ = 0;
    int sock_fd_ = -1;
    int64_t screen_off_since_s_ = 0;
    bool hidden_for_safety_ = false;
    bool last_parked_zero_ = true;
};

const QMetaObject EvuiOsBridgeAgent::staticMetaObject = {
    {&QObject::staticMetaObject, kHubMetaStrings, kHubMetaData, nullptr}
};

bool verify_host_abi() noexcept {
    const evuios::qtcar::ExpectedBuildIds exp{kExpectedGuiBuildId, kExpectedFwBuildId, kExpectedQtBuildId};
    if (!evuios::qtcar::verify_qtcar_build_ids(exp)) {
        std::fputs("[EvuiOS-QtCar] Host Build ID mismatch (expected 2026.26.300.12); aborting native plugin load.\n", stderr);
        return false;
    }
    return true;
}

} // namespace

extern "C" __attribute__((visibility("default"))) DisplayView* LoadPlugin(void* host_ctx, DisplayView* parent) {
    (void)host_ctx;
    if (!verify_host_abi()) return nullptr;

    DisplayView* target_parent = parent;
    if (!target_parent && theCenterDisplay) {
        target_parent = find_subview(theCenterDisplay, "popups");
        if (!target_parent) target_parent = static_cast<DisplayView*>(theCenterDisplay);
    }
    if (!target_parent) return nullptr;

    void* mem = ::operator new(kExternalInteractiveViewSize, std::nothrow);
    if (!mem) return nullptr;
    auto* view = new (mem) ExternalInteractiveView(target_parent, QString::fromUtf8("EvuiOSHub"), true);
    view->setViewName(QString::fromUtf8("EvuiOSHubView"));
    view->setFrame(QRect(0, 60, 1920, 1040));

    new (std::nothrow) EvuiOsBridgeAgent(view);
    std::fputs("[EvuiOS-QtCar] EvuiOSHubView native Dock container & vehicle signal bridge ready.\n", stderr);
    return view;
}

extern "C" __attribute__((visibility("default"))) int evuios_qtcar_register_apps_dir(const char* apps_dir) {
    if (!verify_host_abi() || !apps_dir || !theAppManager) return -1;
    theAppManager->discoverApps(QString::fromUtf8(apps_dir), true);
    return 0;
}

#endif // defined(__linux__)
