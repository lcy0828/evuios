#pragma once
// EvuiOS native QtCar bridge.
// Minimal Qt 4.8.7 (`libQtCore.so.4.8.7`) and Tesla `QtCar` (`2026.26.200.11`) ABI declarations
// verified directly against the vehicle's `.dynsym` exports.

#include <cstddef>
#include <cstdint>

extern "C" void _Z5qFreePv(void* ptr);

class QEvent;
class QTimerEvent;
class QChildEvent;
class QObjectData;

namespace Qt {
enum ConnectionType {
    AutoConnection = 0,
    DirectConnection = 1,
    QueuedConnection = 2,
    UniqueConnection = 0x80
};
} // namespace Qt

class QByteArray {
public:
    struct Data {
        volatile int ref;
        int alloc;
        int size;
        char* data;
        char array[1];
    };

    QByteArray() noexcept : d(&shared_null) { __sync_fetch_and_add(&d->ref, 1); }
    QByteArray(const QByteArray&) = delete;
    QByteArray& operator=(const QByteArray&) = delete;
    ~QByteArray() {
        if (d && __sync_sub_and_fetch(&d->ref, 1) == 0) {
            _Z5qFreePv(d);
        }
    }
    const char* constData() const noexcept { return d ? d->data : ""; }

private:
    static Data shared_null;
    Data* d;
};

class QString {
public:
    struct Data {
        volatile int ref;
        int alloc;
        int size;
        uint16_t* data;
        uint16_t flags;
        uint16_t array[1];
    };

    static QString fromUtf8(const char* str, int size = -1);
    QByteArray toUtf8() const;

    QString(const QString& other) noexcept : d(other.d) {
        if (d) __sync_fetch_and_add(&d->ref, 1);
    }
    QString& operator=(const QString&) = delete;
    ~QString() {
        if (d && __sync_sub_and_fetch(&d->ref, 1) == 0) {
            free(d);
        }
    }

private:
    static void free(Data* d);
    Data* d;
};

// Qt 4.8.7 x86_64 QVariant (passed by `const QVariant&`; 32-byte aligned storage safely covers 16-byte Private)
class QVariant {
public:
    explicit QVariant(const QString& val);
    explicit QVariant(bool val);
    explicit QVariant(int val);
    QVariant(const QVariant&) = delete;
    QVariant& operator=(const QVariant&) = delete;
    ~QVariant();

private:
    alignas(8) uint8_t opaque_[32];
};

class QRect {
public:
    constexpr QRect() noexcept : x1(0), y1(0), x2(-1), y2(-1) {}
    constexpr QRect(int left, int top, int width, int height) noexcept
        : x1(left), y1(top), x2(left + width - 1), y2(top + height - 1) {}
    int x1;
    int y1;
    int x2;
    int y2;
};

struct QMetaObject {
    enum Call {
        InvokeMetaMethod = 0,
        ReadProperty = 1,
        WriteProperty = 2,
        ResetProperty = 3
    };
    int indexOfSignal(const char* signal) const;
    struct {
        const QMetaObject* superdata;
        const char* stringdata;
        const unsigned int* data;
        const void* extradata;
    } d;
};

class QObject {
public:
    explicit QObject(QObject* parent = nullptr);
    virtual const QMetaObject* metaObject() const;
    virtual void* qt_metacast(const char* clname);
    virtual int qt_metacall(QMetaObject::Call call, int id, void** argv);
    virtual ~QObject();

    virtual bool event(QEvent* e);
    virtual bool eventFilter(QObject* watched, QEvent* e);

    int startTimer(int interval);
    void killTimer(int id);

    static bool connect(const QObject* sender,
                        const char* signal,
                        const QObject* receiver,
                        const char* member,
                        Qt::ConnectionType type = Qt::AutoConnection);

    static bool disconnect(const QObject* sender,
                           const char* signal,
                           const QObject* receiver,
                           const char* member);

    static const QMetaObject staticMetaObject;

protected:
    virtual void timerEvent(QTimerEvent* e);
    virtual void childEvent(QChildEvent* e);
    virtual void customEvent(QEvent* e);
    virtual void connectNotify(const char* signal);
    virtual void disconnectNotify(const char* signal);
    QObjectData* d_ptr;
};

class DataValue : public QObject {
public:
    bool isValid() const;
    QString toString() const;
    void setValue(const QVariant& value, bool force = false);
};

class DisplayView : public QObject {
public:
    void setViewName(const QString& name);
    void setFrame(QRect rect);
    void show(bool visible);
    bool isVisible(DisplayView* ancestor = nullptr);
    void lower(DisplayView* belowPeer);
    void resignTouchFocus();
    void touchCanceled(int touchId);
    DisplayView* parentView();
    DisplayView* getSubViewByUIMarkupName(const QString& name, bool recursive);
};

class ExternalInteractiveView : public DisplayView {
public:
    ExternalInteractiveView(DisplayView* parent, const QString& windowTitle, bool interactive);
};

class VehicleUtils {
public:
    static bool isGearReverse();
    static bool inDrivingGear(bool includeReverse);
};

class SteeringWheelControlsManager : public QObject {
public:
    static SteeringWheelControlsManager* instance();
};

class CenterDisplay : public DisplayView {};

class AppManager : public QObject {
public:
    void discoverApps(const QString& appsDir, bool reload);
};

extern CenterDisplay* theCenterDisplay;
extern AppManager* theAppManager;
