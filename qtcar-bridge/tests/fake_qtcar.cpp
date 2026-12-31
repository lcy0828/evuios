// A stand-in for the car's interface: just enough of Qt and QtCar to load the real plugin, with the build numbers of
// the real one, and a stand-in for the daemon that checks what the plugin says and does. See run.sh.
//
// Built three times: as the three libraries (-DLIB=1..3) and as the program.

#include "../qt4_abi.hpp"

#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <map>
#include <new>
#include <string>
#include <vector>

#define EXPORT __attribute__((visibility("default")))

// Shared by the libraries and the program, all of them C++ and built together.
struct Signal {
    std::string value;
    bool valid = true;
    bool notifies = false;
    int written = 0;
};
struct Shown {
    QRect frame;
    bool visible = true;
    int lowered = 0;
};
struct Link {
    const QObject* from;
    std::string signal;
    const QObject* to;
    std::string slot;
};

#if LIB == 1  // ------------------------------------------------------------- libQtCore.so.4

EXPORT std::map<const QObject*, int> timers;
EXPORT std::vector<Link> links;
EXPORT int disconnect_calls = 0;

extern "C" EXPORT void _Z5qFreePv(void* p) { std::free(p); }

EXPORT QByteArray::Data QByteArray::shared_null = {{1}, 0, 0, QByteArray::shared_null.array, {0}};

// Text is kept as bytes: the plugin only ever passes it on. The two functions that return an object are written the way
// the compiler calls them, because these declarations cannot be copied.
extern "C" EXPORT void* _ZN7QString8fromUtf8EPKci(void* out, const char* s, int) {
    const size_t n = std::strlen(s);
    auto* d = static_cast<QString::Data*>(std::malloc(sizeof(QString::Data) + n + 2));
    d->ref = 1;
    d->size = int(n);
    d->data = d->array;
    std::memcpy(d->array, s, n + 1);
    std::memcpy(out, &d, sizeof(d));
    return out;
}
EXPORT void QString::free(Data* d) { std::free(d); }
extern "C" EXPORT void* _ZNK7QString6toUtf8Ev(void* out, const QString* self) {
    const QString::Data* from;
    std::memcpy(&from, self, sizeof(from));
    const size_t n = size_t(from->size);
    auto* b = static_cast<QByteArray::Data*>(std::malloc(sizeof(QByteArray::Data) + n + 1));
    b->ref = 1;
    b->size = int(n);
    b->data = b->array;
    std::memcpy(b->array, from->data, n + 1);
    std::memcpy(out, &b, sizeof(b));
    return out;
}

EXPORT QVariant::QVariant(const QString& s) {
    const QByteArray b = s.toUtf8();
    char* copy = ::strdup(b.constData());
    std::memcpy(opaque_, &copy, sizeof(copy));
}
EXPORT QVariant::~QVariant() {
    char* copy;
    std::memcpy(&copy, opaque_, sizeof(copy));
    std::free(copy);
}

static const char kNames[] = "QObject";
EXPORT const QMetaObject QObject::staticMetaObject = {{nullptr, kNames, nullptr, nullptr}};
EXPORT QObject::QObject(QObject*) : d_ptr(nullptr) {}
EXPORT QObject::~QObject() {}
EXPORT const QMetaObject* QObject::metaObject() const { return &staticMetaObject; }
EXPORT void* QObject::qt_metacast(const char*) { return nullptr; }
EXPORT int QObject::qt_metacall(QMetaObject::Call, int id, void**) { return id; }
EXPORT bool QObject::event(QEvent*) { return false; }
EXPORT bool QObject::eventFilter(QObject*, QEvent*) { return false; }
EXPORT void QObject::timerEvent(QTimerEvent*) {}
EXPORT void QObject::childEvent(QChildEvent*) {}
EXPORT void QObject::customEvent(QEvent*) {}
EXPORT void QObject::connectNotify(const char*) {}
EXPORT void QObject::disconnectNotify(const char*) {}
EXPORT int QObject::startTimer(int) { return timers[this] = 1; }
EXPORT void QObject::killTimer(int) { timers.erase(this); }
EXPORT bool QObject::connect(const QObject* a, const char* s, const QObject* b, const char* m, Qt::ConnectionType) {
    links.push_back({a, s, b, m});
    return true;
}
EXPORT bool QObject::disconnect(const QObject* a, const char* s, const QObject* b, const char* m) {
    ++disconnect_calls;
    for (auto it = links.begin(); it != links.end(); ++it) {
        if (it->from == a && (!s || it->signal == s) && (!b || it->to == b) && (!m || it->slot == m)) {
            links.erase(it);
            return true;
        }
    }
    return false;
}
// Objects with signals say so through `extradata` (NUL-free comma-separated list).
EXPORT int QMetaObject::indexOfSignal(const char* s) const {
    if (!d.extradata || !s) return -1;
    const char* list = static_cast<const char*>(d.extradata);
    const size_t slen = std::strlen(s);
    while (*list) {
        const char* comma = std::strchr(list, ',');
        const size_t len = comma ? size_t(comma - list) : std::strlen(list);
        if (len == slen && std::strncmp(list, s, len) == 0) return 0;
        list = comma ? comma + 1 : list + len;
    }
    return -1;
}

#elif LIB == 2  // ---------------------------------------------------------- libQtCarUIFramework.so

EXPORT std::map<const DataValue*, Signal> signals_of;
EXPORT std::map<const DisplayView*, Shown> views;
EXPORT std::map<std::string, DisplayView*> named;

EXPORT bool DataValue::isValid() const { return signals_of[this].valid; }
EXPORT QString DataValue::toString() const { return QString::fromUtf8(signals_of[this].value.c_str()); }
EXPORT void DataValue::setValue(const QVariant& v, bool) {
    const char* s;
    std::memcpy(&s, &v, sizeof(s));
    signals_of[this].value = s;
    ++signals_of[this].written;
}

EXPORT void DisplayView::setViewName(const QString&) {}
EXPORT void DisplayView::setFrame(QRect r) { views[this].frame = r; }
EXPORT void DisplayView::show(bool on) { views[this].visible = on; }
EXPORT bool DisplayView::isVisible(DisplayView*) { return views[this].visible; }
EXPORT void DisplayView::lower(DisplayView*) { ++views[this].lowered; }
EXPORT void DisplayView::resignTouchFocus() {}
EXPORT void DisplayView::touchCanceled(int) {}
EXPORT DisplayView* DisplayView::parentView() { return nullptr; }
EXPORT DisplayView* DisplayView::getSubViewByUIMarkupName(const QString& name, bool) {
    const auto at = named.find(name.toUtf8().constData());
    return at == named.end() ? nullptr : at->second;
}
EXPORT ExternalInteractiveView::ExternalInteractiveView(DisplayView*, const QString&, bool) {}

#elif LIB == 3  // ---------------------------------------------------------- libQtCarGUI.so

EXPORT bool in_reverse = false;
EXPORT SteeringWheelControlsManager* wheel = nullptr;
EXPORT CenterDisplay* theCenterDisplay = nullptr;
EXPORT AppManager* theAppManager = nullptr;
EXPORT bool VehicleUtils::isGearReverse() { return in_reverse; }
EXPORT bool VehicleUtils::inDrivingGear(bool) { return false; }
EXPORT SteeringWheelControlsManager* SteeringWheelControlsManager::instance() { return wheel; }
EXPORT void AppManager::discoverApps(const QString&, bool) {}

// Exported with default visibility and called across PLT/GOT inside libQtCarGUI.so so the
// real x86_64 RELRO + BIND_NOW ELF GOT/PLT hook path in `qtcar_hooks.hpp` is exercised live!
EXPORT int fake_sw_rescan_calls = 0;
extern "C" {
EXPORT bool _ZN12VehicleUtils35isServiceModeAllowedOutsideGeofenceEv() { return false; }
EXPORT void* _ZN21SoftwareUpdateManager8instanceEv() {
    static int dummy = 1;
    return &dummy;
}
EXPORT void _ZN21SoftwareUpdateManager27checkForStagedIndicatorFileEv(void*) {
    ++fake_sw_rescan_calls;
}
EXPORT int _ZN21SoftwareUpdateManager21checkSentinelFileNameENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE(
    void*, std::string folder) {
    return folder == "fw" ? 1 : 2;
}
EXPORT bool _ZNK26VersionInfoAndReleaseNotes34shouldRequestCurrentServiceFirmareEv(const void*) {
    return true;
}
// Thin callers inside libQtCarGUI.so that invoke the symbols above through their PLT/GOT entries.
EXPORT bool fake_gui_call_geofence() {
    return _ZN12VehicleUtils35isServiceModeAllowedOutsideGeofenceEv();
}
EXPORT int fake_gui_call_check_sentinel(const char* folder) {
    return _ZN21SoftwareUpdateManager21checkSentinelFileNameENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE(
        _ZN21SoftwareUpdateManager8instanceEv(), std::string(folder));
}
EXPORT bool fake_gui_call_should_request_fw() {
    return _ZNK26VersionInfoAndReleaseNotes34shouldRequestCurrentServiceFirmareEv(nullptr);
}
}

#else  // ------------------------------------------------------------------- the program

#include <dlfcn.h>
#include <fcntl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

#include "../car_table.gen.hpp"
#include "../car_table.hpp"

extern std::map<const QObject*, int> timers;
extern std::vector<Link> links;
extern int disconnect_calls;
extern std::map<const DataValue*, Signal> signals_of;
extern std::map<const DisplayView*, Shown> views;
extern std::map<std::string, DisplayView*> named;
extern bool in_reverse;
extern SteeringWheelControlsManager* wheel;
extern int fake_sw_rescan_calls;
extern "C" bool fake_gui_call_geofence();
extern "C" int fake_gui_call_check_sentinel(const char* folder);
extern "C" bool fake_gui_call_should_request_fw();

static int failures = 0;
#define CHECK(what, ok)                                                     \
    do {                                                                    \
        const bool passed_ = (ok);                                           \
        std::printf("%s %s\n", passed_ ? "  ok  " : "FAILED", what);          \
        failures += !passed_;                                                 \
    } while (0)

// The signals of the car, found by name like in the real one.
extern "C" {
EXPORT DataValue VAPI_shiftState, VAPI_vehicleSpeed, VAPI_usableBatteryLevel, LOC_estimatedLat, LOC_estimatedLon, GUI_dayMode, CD_displayState,
    GUI_blindspotCameraShowing, GUI_windowRequest, GUI_rearTrunkRequest, VAPI_doorState, GUI_chargePortDoorRequest, GUI_lockRequest, GUI_otaBlocked,
    VAPI_frontTrunkLatch, GUI_renamedTrunk, VAPI_newGear,
    LOC_geoValidFix, LOC_geoTimestamp, LOC_geoLat, LOC_geoLon, LOC_geoElv, LOC_geoHDOP, LOC_geoSatellitesInUse, LOC_geoSpd, LOC_geoHdg, LOC_geoUsingTrueHeading,
    GUI_hvacPopupActive, GUI_steeringWheelControlsMode, GUI_messageDisplayState,
    GUI_audioVolume, GUI_navAudioVolume, GUI_muteAudioRequest, GUI_muteNavVolume,
    DAS_longCollisionWarning, APP_ADDWSystemStatus, APP_DDAWSystemStatus,
    GUI_driverDistractionWarningEnabled, GUI_driverDrowsinessWarningEnabled,
    GUI_softwareUpdateInProgress, GUI_softwareUpdateGatewayInProgress;
EXPORT void VAPI_notASignal() {}
EXPORT QObject* _ZN19VoiceControlHandler8instanceEv() {
    static QObject handler;
    return &handler;
}
EXPORT int volume_mode_changed_calls = 0;
EXPORT int update_volume_source_calls = 0;
EXPORT void _ZN28SteeringWheelControlsManager24volumeControlModeChangedEv(SteeringWheelControlsManager*) {
    ++volume_mode_changed_calls;
}
EXPORT void _ZN28SteeringWheelControlsManager18updateVolumeSourceEv(SteeringWheelControlsManager*) {
    ++update_volume_source_calls;
}
}

static const char* const kTable = "/opt/games/usr/evuios/car-table";
static const char* const kGuard = "/tmp/evuios-hub.0";

class Button : public QObject {
public:
    const QMetaObject* metaObject() const override {
        static const QMetaObject m = {{nullptr, "Button", nullptr, "pressed(),released(),held(),releasedAfterHold(),releasedAfterDoublePress()"}};
        return &m;
    }
};

struct Daemon {
    int listener = -1, fd = -1;
    std::string buf;
    void listen_on(const char* path) {
        ::unlink(path);
        listener = ::socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK, 0);
        sockaddr_un a{};
        a.sun_family = AF_UNIX;
        std::strcpy(a.sun_path, path);
        if (::bind(listener, reinterpret_cast<sockaddr*>(&a), sizeof(a)) != 0 || ::listen(listener, 4) != 0) std::abort();
    }
    // Everything said so far, newest last.
    std::vector<std::string> hear() {
        if (fd < 0) fd = ::accept4(listener, nullptr, nullptr, SOCK_NONBLOCK);
        char b[4096];
        for (ssize_t n; fd >= 0 && (n = ::read(fd, b, sizeof(b))) > 0;) buf.append(b, size_t(n));
        std::vector<std::string> out;
        for (size_t at; (at = buf.find('\n')) != std::string::npos; buf.erase(0, at + 1)) out.push_back(buf.substr(0, at));
        return out;
    }
    void say(const std::string& s) { (void)!::write(fd, (s + "\n").data(), s.size() + 1); }
};

struct Host : QObject {
    static void tick() {
        const auto copy = timers;
        for (const auto& t : copy) static_cast<Host*>(const_cast<QObject*>(t.first))->timerEvent(nullptr);
    }
};

using LoadPlugin = DisplayView* (*)(void*, DisplayView*);

static LoadPlugin load(const char* so) {
    void* h = ::dlopen(so, RTLD_NOW);
    if (!h) {
        std::printf("FAILED %s\n", ::dlerror());
        std::exit(1);
    }
    return reinterpret_cast<LoadPlugin>(::dlsym(h, "LoadPlugin"));
}

static void put(const char* path, const std::string& text, mode_t mode) {
    ::unlink(path);
    const int fd = ::open(path, O_WRONLY | O_CREAT | O_TRUNC, 0600);
    (void)!::write(fd, text.data(), text.size());
    ::fchmod(fd, mode);
    ::close(fd);
}

static std::string change(std::string t, const std::string& a, const std::string& b) {
    const size_t at = t.find(a);
    if (at == std::string::npos) {
        std::printf("FAILED no '%s' in the table\n", a.c_str());
        std::exit(1);
    }
    return t.replace(at, a.size(), b);
}

static std::string last(const std::vector<std::string>& all, const char* type) {
    std::string out;
    for (const auto& l : all) {
        if (l.find(std::string("\"type\":\"") + type + "\"") != std::string::npos) out = l;
    }
    return out;
}
static bool has(const std::string& s, const char* part) { return s.find(part) != std::string::npos; }

// Loads the plugin in a fresh process that ends without warning, as in a crash. Returns the source of its table.
static std::string start_and_crash(const char* so) {
    ::fflush(nullptr);
    Daemon d;
    d.listen_on("/run/evuios/vehicle.sock");
    const pid_t child = ::fork();
    if (child == 0) {
        DisplayView parent;
        ::_exit(load(so)(nullptr, &parent) ? 0 : 7);
    }
    int st = 0;
    ::waitpid(child, &st, 0);
    if (WIFEXITED(st) && WEXITSTATUS(st) == 7) return "none";
    const std::string h = last(d.hear(), "hello");
    ::close(d.listener);
    if (d.fd >= 0) ::close(d.fd);
    for (const char* s : {"builtin", "update", "fallback"}) {
        if (has(h, (std::string("\"source\":\"") + s + "\"").c_str())) return s;
    }
    return "silent";
}

static void tables() {
    using namespace evuios::qtcar;
    const std::string good = kBuiltinCarTable;
    HostBuildIds ids;
    const size_t at = good.find("\ncar ") + 5;
    std::memcpy(ids.gui, &good[at], 40);
    std::memcpy(ids.framework, &good[at + 41], 40);
    std::memcpy(ids.qt, &good[at + 82], 40);
    CarProfile p;
    CHECK("自带的表能读", find_car(good.c_str(), ids, p) && p.view_size == 0x968 && p.wheel[2] == 0x168 && p.wheel[3] == 0x308 && p.volume_target == 0x68 && p.volume_source == 0x90);
    HostBuildIds other = ids;
    other.qt[0] = other.qt[0] == '0' ? '1' : '0';
    CHECK("别的车机系统不会用错", !find_car(good.c_str(), other, p));
    const std::vector<std::pair<std::string, std::string>> bad = {
        {"end\n", ""},
        {"evuios-car-table 1", "evuios-car-table 2"},
        {" 2408 ", " 8 "},
        {" 2408 ", " 99999999999999999999 "},
        {" 2408 ", " -8 "},
        {" 1920 ", " 9000 "},
        {"wheel 152", "wheel 153"},
        {"VAPI_shiftState", "system"},
        {"VAPI_shiftState", "VAPI_authToken"},
        {"VAPI_shiftState", "VAPI_" + std::string(80, 'x')},
        {"read gear VAPI_shiftState\n", ""},
        {"GUI_frontTrunkRequest", "DAS_steeringControl"},
        {"GUI_frontTrunkRequest", "VAPI_shiftState"},
        {"GUI_frontTrunkRequest", "VAPI_vehicleSpeed"},
        {"GUI_frontTrunkRequest", "VAPI_doorState"},
        {"GUI_frontTrunkRequest Pressed", "GUI_frontTrunkRequest P\"ressed"},
        {" VAPI_doorState &32", " VAPI_doorState"},
        {" VAPI_doorState &32", " VAPI_doorState &0"},
        {" VAPI_doorState &32", " VAPI_doorState &99999999999"},
        {" VAPI_doorState &32", " system 32"},
        {"read speed", "read speed a b c d e f g h i j k"},
    };
    for (const auto& [a, b] : bad) {
        const std::string t = change(good, a, b);
        CHECK(("不接受：" + a.substr(0, a.find('\n')) + " → " + b.substr(0, 40)).c_str(), !find_car(t.c_str(), ids, p));
    }
    const std::string later = change(good, "end\n", "tomorrow 1 2 3\nact open_roof VAPI_roof Open\nend\n");
    CHECK("以后新增的内容会跳过", find_car(later.c_str(), ids, p));
    // Every way of cutting or damaging it: must not crash, and must never be half used.
    unsigned seed = 1, taken = 0;
    for (size_t n = 0; n < good.size(); ++n) taken += find_car(good.substr(0, n).c_str(), ids, p);
    CHECK("截断的表一律不用", taken == 0);
    for (int i = 0; i < 200000; ++i) {
        std::string t = good;
        for (int k = 0; k < 3; ++k) {
            seed = seed * 1103515245 + 12345;
            t[(seed >> 8) % t.size()] = char(1 + (seed >> 20) % 255);
        }
        find_car(t.c_str(), ids, p);
    }
    CHECK("20 万份乱改的表没有崩溃", true);
}

int main(int argc, char** argv) {
    const char* so = argv[1];
    using evuios::qtcar::kBuiltinCarTable;
    ::setvbuf(stdout, nullptr, _IOLBF, 0);
    for (const char* d : {"/run/evuios", "/opt/games", "/opt/games/usr", "/opt/games/usr/evuios"}) ::mkdir(d, 0755);
    // With a second argument: just be the car for so many seconds, for a real daemon.
    const int seconds = argc > 2 ? std::atoi(argv[2]) : 0;
    if (!seconds) {
        ::unlink(kTable);
        ::unlink(kGuard);
        std::puts("读表");
        tables();
    }

    auto set = [](DataValue& v, const char* s) { signals_of[&v].value = s; };
    set(VAPI_shiftState, "P");
    set(VAPI_vehicleSpeed, "0");
    set(VAPI_usableBatteryLevel, "71.6");
    set(LOC_estimatedLat, "31.230416");
    set(LOC_estimatedLon, "121.473701");
    set(LOC_geoValidFix, "true");
    set(LOC_geoTimestamp, "1798397450");
    set(LOC_geoLat, "31.230416");
    set(LOC_geoLon, "121.473701");
    set(LOC_geoElv, "12.5");
    set(LOC_geoHDOP, "0.80");
    set(LOC_geoSatellitesInUse, "8");
    set(LOC_geoSpd, "10.0");
    set(LOC_geoHdg, "180.5");
    set(LOC_geoUsingTrueHeading, "true");
    set(GUI_hvacPopupActive, "false");
    set(GUI_steeringWheelControlsMode, "Normal");
    set(GUI_messageDisplayState, "None");
    set(GUI_audioVolume, "5.0");
    set(GUI_navAudioVolume, "7.0");
    set(GUI_muteAudioRequest, "false");
    set(GUI_muteNavVolume, "false");
    set(DAS_longCollisionWarning, "0");
    set(APP_ADDWSystemStatus, "0");
    set(APP_DDAWSystemStatus, "0");
    set(GUI_driverDistractionWarningEnabled, "true");
    set(GUI_driverDrowsinessWarningEnabled, "true");
    set(GUI_dayMode, "true");
    set(CD_displayState, "3");
    set(VAPI_doorState, "0");
    set(VAPI_frontTrunkLatch, "false");
    set(GUI_rearTrunkRequest, "None");
    set(GUI_blindspotCameraShowing, "false");
    set(GUI_otaBlocked, "false");
    set(VAPI_newGear, "D");
    static char wheel_memory[0x400]{};
    struct FakeVolTarget { DataValue* level; DataValue* mute; double step, minv, maxv; int source; };
    FakeVolTarget init_vol{&GUI_audioVolume, &GUI_muteAudioRequest, 0.5, 0.0, 11.0, 0};
    std::memcpy(wheel_memory + 0x68, &init_vol, sizeof(init_vol));
    for (size_t off : {0x98, 0x100, 0x168, 0x308}) new (wheel_memory + off) Button();
    QObject* voice_btn_obj = reinterpret_cast<QObject*>(wheel_memory + 0x308);
    QObject::connect(voice_btn_obj, "2held()", _ZN19VoiceControlHandler8instanceEv(), "1voiceButtonHeld()");
    wheel = reinterpret_cast<SteeringWheelControlsManager*>(wheel_memory);
    DisplayView parent, popup;
    named["CameraPopup"] = &popup;
    views[&popup].visible = false;

    if (seconds) {
        if (!load(so)(nullptr, &parent)) return 1;
        for (int i = 0; i < seconds * 4; ++i, ::usleep(250000)) Host::tick();
        return 0;
    }

    std::puts("反复崩溃");
    const std::string mine = kBuiltinCarTable;
    const std::string newer = change(change(mine, "evuios-car-table 1 3", "evuios-car-table 1 5"), "GUI_frontTrunkRequest", "GUI_renamedTrunk");
    put(kTable, newer, 0644);
    CHECK("新表先被采用", start_and_crash(so) == "update" && start_and_crash(so) == "update");
    CHECK("两次没撑住就退回自带的表", start_and_crash(so) == "fallback" && start_and_crash(so) == "fallback" && start_and_crash(so) == "fallback");
    CHECK("还是不行就不再加载", start_and_crash(so) == "none" && start_and_crash(so) == "none");
    put(kTable, change(newer, "1 5", "1 6"), 0644);
    CHECK("修正后的表会重新尝试", start_and_crash(so) == "update");
    ::unlink(kGuard);
    put(kTable, newer, 0666);
    CHECK("别人能改的表不用", start_and_crash(so) == "builtin");
    ::unlink(kGuard);
    put(kTable, newer, 0644);
    if (::chown(kTable, 1000, 1000) == 0) CHECK("不是 root 写的表不用", start_and_crash(so) == "builtin");
    ::unlink(kGuard);
    ::unlink(kTable);
    CHECK("别人放的符号链接不会被跟随", ::symlink("/etc/passwd", kGuard) == 0 && start_and_crash(so) == "builtin");
    ::unlink(kGuard);

    std::puts("日常工作");
    Daemon d;
    d.listen_on("/run/evuios/vehicle.sock");
    DisplayView* view = load(so)(nullptr, &parent);
    CHECK("能加载", view != nullptr);
    if (!view) return 1;
    CHECK("画面位置来自表", views[view].frame.y1 == 60 && views[view].frame.x2 == 1919);
    auto said = d.hear();
    std::string h = last(said, "hello");
    CHECK("第一句话说明自己用哪份表", !said.empty() && said[0] == h && has(h, "\"table\":3,\"source\":\"builtin\",\"frame\":[0,60,1920,1040],\"missing\":[]"));
    CHECK("这台车没有前备箱信号，不列出来", has(h, "\"open_rear_trunk\"") && !has(h, "open_frunk"));
    const std::string t = last(said, "telemetry");
    CHECK("车况读对了", has(t, "\"gear\":\"park\",\"speed_kph\":0,\"battery_soc_percent\":72,\"day_mode\":true,\"display_on\":true") && has(t, "\"lat_e6\":31230416") && has(t, "\"ui_popup\":false") && has(t, "\"gps\":{\"utc_ms\":1798397450000") && has(t, "\"course_deg\":180.5"));

    set(GUI_hvacPopupActive, "true");
    Host::tick();
    CHECK("空调弹窗状态上报", has(last(d.hear(), "telemetry"), "\"ui_popup\":true"));
    set(GUI_hvacPopupActive, "false");
    set(DAS_longCollisionWarning, "2");
    Host::tick();
    CHECK("前碰告警状态与掩码上报", has(last(d.hear(), "telemetry"), "\"driver_alert\":true,\"driver_alert_mask\":32"));
    set(DAS_longCollisionWarning, "0");
    set(APP_ADDWSystemStatus, "2");
    Host::tick();
    CHECK("分心告警状态与掩码上报", has(last(d.hear(), "telemetry"), "\"driver_alert\":true,\"driver_alert_mask\":64"));
    set(APP_ADDWSystemStatus, "0");
    Host::tick();

    // Live x86_64 RELRO + BIND_NOW ELF GOT/PLT hooks: Service Mode geofence bypass + deep OTA UI suppression
    CHECK("服务模式地理围栏默认生效", !fake_gui_call_geofence());
    CHECK("OTA 暂存与软件页检查默认生效", fake_gui_call_check_sentinel("fw") == 1 && fake_gui_call_check_sentinel("map") == 2 && fake_gui_call_should_request_fw());
    set(GUI_softwareUpdateInProgress, "false");
    set(GUI_softwareUpdateGatewayInProgress, "false");
    const int rescans_before = fake_sw_rescan_calls;
    d.say("{\"cmd\":\"hook_state\",\"service_geofence\":true,\"ota_ui_suppress\":true}");
    Host::tick();
    CHECK("服务模式地理围栏 GOT 挂钩解除成功", fake_gui_call_geofence());
    CHECK("OTA 暂存过滤保留地图且拦截软件页自动检查", fake_gui_call_check_sentinel("fw") == 0 && fake_gui_call_check_sentinel("map") == 2 && !fake_gui_call_should_request_fw() && fake_sw_rescan_calls > rescans_before);
    // Active flashing MUST disable OTA UI suppression automatically!
    set(GUI_softwareUpdateInProgress, "true");
    d.say("{\"cmd\":\"hook_state\",\"ota_ui_suppress\":true}");
    Host::tick();
    CHECK("正在刷写时自动撤销 OTA UI 屏蔽", fake_gui_call_check_sentinel("fw") == 1 && fake_gui_call_should_request_fw());
    set(GUI_softwareUpdateInProgress, "false");
    d.say("{\"cmd\":\"hook_state\",\"service_geofence\":false,\"ota_ui_suppress\":false}");
    Host::tick();
    CHECK("关闭后无痕恢复原厂 GOT 槽位", !fake_gui_call_geofence() && fake_gui_call_check_sentinel("fw") == 1 && fake_gui_call_should_request_fw());

    auto ask = [&](const std::string& c, const char* type) {
        d.say(c);
        Host::tick();
        Host::tick();
        return last(d.hear(), type);
    };
    std::string a = ask("{\"action\":\"open_rear_trunk\",\"cmd\":\"body_action\",\"id\":\"c1\"}", "body_ack");
    CHECK("停稳时能开后备箱", has(a, "\"id\":\"c1\",\"ok\":true,\"done\":false") && signals_of[&GUI_rearTrunkRequest].value == "Pressed");
    set(VAPI_doorState, "35");
    a = ask("{\"action\":\"open_rear_trunk\",\"cmd\":\"body_action\",\"id\":\"c7\"}", "body_ack");
    CHECK("已经开着就不再按，不然会关上", has(a, "\"ok\":true,\"done\":true") && signals_of[&GUI_rearTrunkRequest].written == 1);
    signals_of[&VAPI_doorState].valid = false;
    a = ask("{\"action\":\"open_rear_trunk\",\"cmd\":\"body_action\",\"id\":\"c8\"}", "body_ack");
    CHECK("不知道开没开时也不按", has(a, "\"ok\":false") && has(a, "state_unknown") && signals_of[&GUI_rearTrunkRequest].written == 1);
    a = ask("{\"action\":\"open_frunk\",\"cmd\":\"body_action\",\"id\":\"c2\"}", "body_ack");
    CHECK("没有信号的动作如实回答", has(a, "\"ok\":false") && has(a, "signal_unavailable"));
    a = ask("{\"action\":\"open_roof\",\"cmd\":\"body_action\",\"id\":\"c3\"}", "body_ack");
    CHECK("不认识的动作不执行", has(a, "\"ok\":false"));
    a = ask("{\"cmd\":\"set_dv\",\"key\":\"GUI_otaBlocked\",\"value\":\"true\"}", "dv_ack");
    CHECK("改设置并读回", has(a, "\"ok\":true") && has(a, "\"prev\":\"false\",\"prev_known\":true,\"now\":\"true\""));
    a = ask("{\"cmd\":\"set_dv\",\"key\":\"GUI_lockRequest\",\"value\":\"Unlock\"}", "dv_ack");
    CHECK("清单以外的信号不能写", has(a, "not_writable") && signals_of[&GUI_lockRequest].written == 0);

    set(VAPI_vehicleSpeed, "62.1");
    set(CD_displayState, "0");
    Host::tick();
    h = last(d.hear(), "telemetry");
    CHECK("车速从英里换算过来，屏幕灭了说得出来", has(h, "\"speed_kph\":100") && has(h, "\"display_on\":false"));
    set(CD_displayState, "3");
    set(VAPI_vehicleSpeed, "3");
    Host::tick();
    a = ask("{\"action\":\"unlock_doors\",\"cmd\":\"body_action\",\"id\":\"c4\"}", "body_ack");
    CHECK("P 挡但在动，不执行", has(a, "interlock_not_parked") && signals_of[&GUI_lockRequest].written == 0);
    signals_of[&VAPI_vehicleSpeed].valid = false;
    Host::tick();
    a = ask("{\"action\":\"unlock_doors\",\"cmd\":\"body_action\",\"id\":\"c5\"}", "body_ack");
    CHECK("读不到车速，不执行", has(a, "interlock_not_parked"));
    signals_of[&VAPI_vehicleSpeed].valid = true;
    set(VAPI_vehicleSpeed, "0");
    in_reverse = true;
    Host::tick();
    CHECK("倒车时立刻隐藏", !views[view].visible);
    in_reverse = false;
    Host::tick();
    CHECK("倒完车恢复", views[view].visible);

    const QObject* agent = timers.begin()->first;
    for (const auto& l : links) {
        if (l.signal == "2released()" && l.slot == "1onStwNext()") {
            int slot = 1;
            const_cast<QObject*>(l.to)->qt_metacall(QMetaObject::InvokeMetaMethod, slot, nullptr);
        }
    }
    CHECK("方向盘按键接上了", agent && has(last(d.hear(), "steering_key"), "\"next\""));

    // Voice long press: when voice_capture is enabled, pressed detaches native held(), held emits voice_long, released reattaches.
    d.say("{\"cmd\":\"voice_capture\",\"active\":true}");
    Host::tick();
    int before_disc = disconnect_calls;
    const_cast<QObject*>(agent)->qt_metacall(QMetaObject::InvokeMetaMethod, 4, nullptr); // onStwVoicePressed
    const_cast<QObject*>(agent)->qt_metacall(QMetaObject::InvokeMetaMethod, 5, nullptr); // onStwVoiceHeld
    const_cast<QObject*>(agent)->qt_metacall(QMetaObject::InvokeMetaMethod, 6, nullptr); // onStwVoiceReleased
    CHECK("语音键长按转发并恢复原厂连接", disconnect_calls > before_disc && has(last(d.hear(), "steering_key"), "\"voice_long\""));

    // Call state + nav prompt independent scroll-wheel volume
    d.say("{\"cmd\":\"wheel_state\",\"voice_capture\":false,\"phone_state\":\"ringing\",\"prompt_playing\":true}");
    Host::tick();
    FakeVolTarget cur_vol{};
    std::memcpy(&cur_vol, wheel_memory + 0x68, sizeof(cur_vol));
    CHECK("导航播报切换滚轮到导航音量", cur_vol.level == &GUI_navAudioVolume && cur_vol.source == 1 && volume_mode_changed_calls > 0);
    const_cast<QObject*>(agent)->qt_metacall(QMetaObject::InvokeMetaMethod, 7, nullptr); // onStwTopPressed
    const_cast<QObject*>(agent)->qt_metacall(QMetaObject::InvokeMetaMethod, 8, nullptr); // onStwTopHeld
    CHECK("来电长按上键接听", has(last(d.hear(), "steering_key"), "\"call_accept\""));

    d.say("{\"cmd\":\"wheel_state\",\"voice_capture\":false,\"phone_state\":\"active\",\"prompt_playing\":false}");
    Host::tick();
    CHECK("导航播报结束恢复原厂音量源", update_volume_source_calls > 0);
    const_cast<QObject*>(agent)->qt_metacall(QMetaObject::InvokeMetaMethod, 9, nullptr);  // onStwBottomPressed
    const_cast<QObject*>(agent)->qt_metacall(QMetaObject::InvokeMetaMethod, 10, nullptr); // onStwBottomHeld
    CHECK("通话中长按下键挂断", has(last(d.hear(), "steering_key"), "\"call_reject\""));
    d.say("{\"cmd\":\"wheel_state\",\"voice_capture\":false,\"phone_state\":\"none\",\"prompt_playing\":false}");
    Host::tick();

    std::puts("行驶中换表");
    put(kTable, newer, 0644);
    h = ask("{\"cmd\":\"table\"}", "hello");
    CHECK("不用重启就换上新表", has(h, "\"table\":5,\"source\":\"update\"") && has(h, "open_frunk"));
    a = ask("{\"action\":\"open_frunk\",\"cmd\":\"body_action\",\"id\":\"c6\"}", "body_ack");
    CHECK("改了名的信号能用了", has(a, "\"ok\":true") && signals_of[&GUI_renamedTrunk].value == "Pressed");
    set(VAPI_vehicleSpeed, "3");
    Host::tick();
    a = ask("{\"action\":\"close_windows\",\"cmd\":\"body_action\",\"id\":\"c9\"}", "body_ack");
    CHECK("车窗不用停稳", has(a, "\"id\":\"c9\",\"ok\":true") && signals_of[&GUI_windowRequest].value == "12032");
    set(VAPI_vehicleSpeed, "0");
    put(kTable, change(change(newer, "1 5", "1 7"), "GUI_renamedTrunk", "VAPI_notASignal"), 0644);
    h = ask("{\"cmd\":\"table\"}", "hello");
    CHECK("指到函数上的名字当作没有", has(h, "\"table\":7") && !has(h, "open_frunk"));
    put(kTable, change(change(newer, "1 5", "1 8"), "VAPI_shiftState", "VAPI_newGear"), 0644);
    d.say("{\"cmd\":\"table\"}");
    Host::tick();
    Host::tick();
    CHECK("挡位也按新名字读", has(last(d.hear(), "telemetry"), "\"gear\":\"drive\""));
    put(kTable, "evuios-car-table 1 9\nhalf", 0644);
    h = ask("{\"cmd\":\"table\"}", "hello");
    CHECK("坏表等于没有，回到自带的", has(h, "\"table\":3,\"source\":\"builtin\""));

    ::close(d.fd);
    d.fd = -1;
    Host::tick();
    Host::tick();
    Host::tick();
    CHECK("守护进程重启后重新自报", has(last(d.hear(), "hello"), "\"table\":3"));

    std::printf("\n%d 项没有通过\n", failures);
    return failures != 0;
}
#endif
