// SPDX-License-Identifier: Apache-2.0
#include "wire.h"

#include <LayerShellQt/Shell>
#include <LayerShellQt/Window>
#include <QDBusConnection>
#include <QDBusMessage>
#include <QDBusPendingCallWatcher>
#include <QDBusPendingReply>
#include <QDBusReply>
#include <QDBusServiceWatcher>
#include <QDir>
#include <QEvent>
#include <QFile>
#include <QFileInfo>
#include <QFileSystemWatcher>
#include <QGuiApplication>
#include <QPainterPath>
#include <QPlatformSurfaceEvent>
#include <QPolygonF>
#include <QQuickItem>
#include <QQuickView>
#include <QScreen>
#include <QSettings>
#include <QSocketNotifier>
#include <QSurfaceFormat>
#include <QTimer>
#include <QtGui/qguiapplication_platform.h>
#include <wayland-client.h>
#include <fcntl.h>
#include <poll.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>
#include <algorithm>
#include <cstring>

namespace {
const QString broker = "org.freedesktop.DBus";
const QString locker = "org.freedesktop.ScreenSaver";
constexpr int bootstrapFd = 3;
constexpr int busTimeoutMs = 1500;
constexpr int outputRemoved = 75;
constexpr int screenLocked = 76;

struct Bootstrap {
    QString owner;
    QByteArray challenge;
    uint pid;
};

std::optional<Bootstrap> handshake() {
    struct ucred peer {};
    socklen_t size = sizeof(peer);
    int type = 0;
    socklen_t typeSize = sizeof(type);
    if (getsockopt(bootstrapFd, SOL_SOCKET, SO_PEERCRED, &peer, &size) != 0 ||
        getsockopt(bootstrapFd, SOL_SOCKET, SO_TYPE, &type, &typeSize) != 0 || type != SOCK_SEQPACKET ||
        peer.uid != getuid() || peer.pid != getppid() || peer.pid <= 1)
        return std::nullopt;
    pollfd input{bootstrapFd, POLLIN, 0};
    if (poll(&input, 1, busTimeoutMs) != 1 || input.revents != POLLIN)
        return std::nullopt;
    char buffer[320];
    const auto count = recv(bootstrapFd, buffer, sizeof(buffer), MSG_TRUNC | MSG_DONTWAIT);
    if (count <= 0 || count >= qsizetype(sizeof(buffer)))
        return std::nullopt;
    const auto fields = QByteArray(buffer, count).split(' ');
    static const QRegularExpression uniqueName(QStringLiteral("\\A:[0-9]+\\.[0-9]+\\z"));
    static const QRegularExpression nonce(QStringLiteral("\\A[0-9a-f]{64}\\z"));
    if (fields.size() != 2 || !uniqueName.match(QString::fromLatin1(fields[0])).hasMatch() ||
        !nonce.match(QString::fromLatin1(fields[1])).hasMatch())
        return std::nullopt;
    return Bootstrap{QString::fromLatin1(fields[0]), fields[1], uint(peer.pid)};
}

QByteArray admission(const QString &path) {
    // A replacement symlink or FIFO is a revoke, never a GUI-thread wait.
    const int fd = open(QFile::encodeName(path).constData(), O_RDONLY | O_CLOEXEC | O_NOFOLLOW | O_NONBLOCK);
    if (fd < 0)
        return {};
    struct stat status {};
    char data[33];
    const auto length = fstat(fd, &status) == 0 && S_ISREG(status.st_mode) &&
                        status.st_uid == getuid() && status.st_size == 32 ? ::read(fd, data, sizeof(data)) : -1;
    close(fd);
    if (length != 32)
        return {};
    const QByteArray bytes(data, length);
    static const QRegularExpression token(QStringLiteral("\\A[0-9a-f]{32}\\z"));
    return token.match(QString::fromLatin1(bytes)).hasMatch() ? bytes : QByteArray{};
}

QDBusMessage message(const QString &owner, const QString &path, const QString &interface,
                     const QString &method, const QVariantList &args) {
    auto call = QDBusMessage::createMethodCall(owner, path, interface, method);
    call.setAutoStartService(false);
    call.setArguments(args);
    return call;
}

bool matchesParent(const QDBusConnection &bus, const Bootstrap &parent) {
    const auto credentials = [&](const QString &method) {
        return QDBusReply<uint>(bus.call(message(broker, "/org/freedesktop/DBus", broker,
                                               method, {parent.owner}), QDBus::Block, busTimeoutMs));
    };
    const auto pid = credentials("GetConnectionUnixProcessID");
    const auto uid = credentials("GetConnectionUnixUser");
    return pid.isValid() && uid.isValid() && pid.value() == parent.pid && uid.value() == getuid();
}

uint32_t layerShellVersion(QGuiApplication &app, const QByteArray &expectedCompositor) {
#if QT_CONFIG(wayland)
    const auto *native = app.nativeInterface<QNativeInterface::QWaylandApplication>();
    auto *display = native ? native->display() : nullptr;
    if (!display)
        return 0;
    // The real launcher supplies the credentials from Iced's live Wayland socket. The synthetic fixture deliberately has no app display to match.
    if (!expectedCompositor.isEmpty()) {
        struct ucred peer {};
        socklen_t size = sizeof(peer);
        if (getsockopt(wl_display_get_fd(display), SOL_SOCKET, SO_PEERCRED, &peer, &size) != 0 ||
            expectedCompositor != QByteArray::number(peer.pid) + ':' + QByteArray::number(peer.uid))
            return 0;
    }
    uint32_t version = 0;
    auto *queue = wl_display_create_queue(display);
    if (!queue)
        return 0;
    auto *registry = wl_display_get_registry(display);
    wl_proxy_set_queue(reinterpret_cast<wl_proxy *>(registry), queue);
    const wl_registry_listener listener{
        [](void *user, wl_registry *, uint32_t, const char *name, uint32_t advertised) {
            if (std::strcmp(name, "zwlr_layer_shell_v1") == 0)
                *static_cast<uint32_t *>(user) = advertised;
        },
        [](void *, wl_registry *, uint32_t) {},
    };
    wl_registry_add_listener(registry, &listener, &version);
    if (wl_display_roundtrip_queue(display, queue) < 0)
        version = 0;
    wl_registry_destroy(registry);
    wl_event_queue_destroy(queue);
    return version;
#else
    Q_UNUSED(app);
    Q_UNUSED(expectedCompositor);
    return 0;
#endif
}

class Host : public QObject {
    Q_OBJECT
    Q_PROPERTY(QRect workArea READ workArea NOTIFY workAreaChanged)
    Q_PROPERTY(bool keyboardFocused READ keyboardFocused NOTIFY keyboardFocusChanged)

public:
    Host(QDBusConnection bus, const Bootstrap &parent, const QString &directory,
         QByteArray generation, bool onDemand)
        : bus_(std::move(bus)), owner_(parent.owner), directory_(directory),
          marker_(directory + "/enabled"), admission_(std::move(generation)), onDemand_(onDemand),
          lifeline_(bootstrapFd, QSocketNotifier::Read),
          owners_(owner_, bus_, QDBusServiceWatcher::WatchForOwnerChange),
          sizes_(QDir(directory).absoluteFilePath("../kde-hud-sizes.ini"), QSettings::IniFormat) {
        owners_.addWatchedService(locker);
        view_.setResizeMode(QQuickView::SizeRootObjectToView);
        view_.setFlags(Qt::FramelessWindowHint);
        view_.setColor(Qt::transparent);
        QSurfaceFormat format = view_.format();
        format.setAlphaBufferSize(8);
        view_.setFormat(format);
        view_.installEventFilter(this);
        connect(&view_, &QWindow::activeChanged, this, &Host::focusChanged);
        connect(&view_, &QWindow::screenChanged, this, [this](QScreen *screen) { updateScreen(screen); });
        connect(qGuiApp, &QGuiApplication::screenRemoved, this, [this](QScreen *screen) {
            if (screen == output_)
                shutdown(outputRemoved); // Recreate the layer role on the replacement output through a fresh Open.
        });
        connect(&lifeline_, &QSocketNotifier::activated, this, [this] { shutdown(0); });
        connect(&owners_, &QDBusServiceWatcher::serviceOwnerChanged, this,
                [this](const QString &, const QString &, const QString &) { shutdown(0); });
        connect(&files_, &QFileSystemWatcher::fileChanged, this, &Host::checkAdmission);
        connect(&files_, &QFileSystemWatcher::directoryChanged, this, &Host::checkAdmission);
        focusTimeout_.setSingleShot(true);
        focusTimeout_.setInterval(500);
        connect(&focusTimeout_, &QTimer::timeout, this, [this] { releaseKeyboard("unavailable"); });
        mapTimeout_.setSingleShot(true);
        mapTimeout_.setInterval(busTimeoutMs);
        connect(&mapTimeout_, &QTimer::timeout, this, [this] {
            if (view_.isVisible() && !view_.isExposed())
                shutdown(1);
        });
    }

    int start(const QStringList &capabilities) {
        if (!files_.addPath(marker_) || !files_.addPath(directory_) ||
            !files_.addPath(QFileInfo(directory_).absolutePath()) || admission(marker_) != admission_)
            return 1;
        if (!bus_.connect(owner_, wire::path, wire::interface, "Changed", this, SLOT(changed(QString))) ||
            !bus_.connect(locker, "/ScreenSaver", locker, "ActiveChanged", this, SLOT(lockChanged(bool))))
            return 1;
        const QDBusReply<bool> locked(bus_.call(message(locker, "/ScreenSaver", locker, "GetActive", {}),
                                               QDBus::Block, busTimeoutMs));
        if (!locked.isValid() || !qGuiApp->primaryScreen())
            return 1;
        if (locked.value())
            return screenLocked;

        view_.setScreen(qGuiApp->primaryScreen());
        updateScreen(view_.screen());
        layer_ = LayerShellQt::Window::get(&view_);
        if (!layer_)
            return 1;
        layer_->setLayer(LayerShellQt::Window::LayerTop);
        const auto anchors = LayerShellQt::Window::Anchors{LayerShellQt::Window::AnchorTop}
            | LayerShellQt::Window::AnchorBottom | LayerShellQt::Window::AnchorLeft | LayerShellQt::Window::AnchorRight;
        layer_->setAnchors(anchors);
        layer_->setExclusiveZone(0);
        layer_->setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityNone);
        view_.setInitialProperties({{"host", QVariant::fromValue(static_cast<QObject *>(this))}});
        view_.setSource(QUrl("qrc:/utterlane-hud/Surface.qml"));
        if (view_.status() != QQuickView::Ready)
            return 1;

        auto *watch = new QDBusPendingCallWatcher(bus_.asyncCall(
            request("Open", {uint(1), uint(0), capabilities}), busTimeoutMs), this);
        connect(watch, &QDBusPendingCallWatcher::finished, this, [this, watch] {
            const QDBusPendingReply<QString, QVariantMap> reply = *watch;
            watch->deleteLater();
            if (closing_)
                return;
            if (reply.isError() || !wire::opaque(reply.argumentAt<0>()) || reply.argumentAt<1>().isEmpty()) {
                shutdown(1);
                return;
            }
            token_ = reply.argumentAt<0>();
            if (!apply(reply.argumentAt<1>(), {}))
                return;
            queryNeeded_ = true;
            read(); // Confirms Open even if no frame or view has been mapped.
            queueReport();
        });
        return 0;
    }

    QRect workArea() const { return area_; }
    bool keyboardFocused() const { return keyboard_ == "focused"; }

    Q_INVOKABLE QSizeF barSize(const QString &mode) const {
        const QSizeF fallback(mode == "Lecture" ? 540 : 400, 40);
        const auto size = sizes_.value(geometryKey(mode), fallback).toSizeF();
        return validSize(size) ? size : fallback;
    }

    Q_INVOKABLE void saveBarSize(const QString &mode, double width, double height) {
        const QSizeF size(width, height);
        if (!closing_ && validSize(size))
            sizes_.setValue(geometryKey(mode), size);
    }

    Q_INVOKABLE void updateMask(const QRectF &hud, double radius, const QRectF &menu) {
        if (closing_)
            return;
        QRegion input;
        if (!hud.isEmpty()) {
            QPainterPath shape;
            shape.addRoundedRect(hud, radius, radius);
            input = QRegion(shape.toFillPolygon().toPolygon()).united(QRegion(menu.toAlignedRect()));
        }
        if (input.isEmpty()) {
            releaseKeyboard("inactive");
            mapTimeout_.stop();
            view_.hide(); // Empty QWindow masks need not mean an empty Wayland input region.
        } else {
            view_.setMask(input);
            if (!view_.isVisible()) {
                view_.show();
                mapTimeout_.start();
            }
        }
        queueReport();
    }

    Q_INVOKABLE void reportView(double width, bool hover, bool hold) {
        width_ = uint(std::clamp(std::isfinite(width) ? width : 0.0, 0.0, 4096.0));
        hover_ = hover;
        hold_ = hold;
        queueReport();
    }

    Q_INVOKABLE void command(const QString &opcode, const QString &epochText, const QVariantMap &args) {
        bool parsed = false;
        const auto epoch = epochText.toULongLong(&parsed);
        if (closing_ || token_.isEmpty() || !view_.isExposed() || !parsed || admission(marker_) != admission_) {
            checkAdmission();
            return;
        }
        QVariantMap typed;
        if (opcode == "KeyboardControl") {
            const auto action = args.value("intent").toString();
            if (action != "enter" && action != "leave")
                return;
            if (action == "leave")
                releaseKeyboard("inactive", true);
            typed = {{"action", action}};
            if (action == "leave")
                typed.insert("serial", serial_);
        } else if (opcode == "StepScale") {
            const int step = args.value("delta").toInt();
            if (step != 1 && step != -1)
                return;
            typed = {{"step", step}};
        } else if (opcode == "Mode") {
            if (!args.contains("index"))
                return;
            bool ok = false;
            const double raw = args.value("index").toDouble(&ok);
            const int index = static_cast<int>(raw);
            if (!ok || raw != index || index < 0 || index > 4)
                return;
            typed = {{"index", index}};
        } else if (!QStringList{"Record", "Stop", "CancelRecording", "CancelRecordingDisarm",
                                "Recents", "Settings", "Restore", "Hide"}.contains(opcode)) {
            return;
        }
        const bool handoff = opcode == "Recents" || opcode == "Settings" || opcode == "Restore" || opcode == "Hide";
        const auto returnFocusForVisit = handoff && keyboardFocused() && view_.isActive()
            ? std::optional{focusedSerial_} : std::nullopt;
        if (handoff) {
            releaseKeyboard("inactive");
            // A capture change may reject the handoff's epoch. Leaving the current keyboard serial must still succeed.
            if (keyboardWanted_ && !sendCommand("KeyboardControl", epoch, {{"action", "leave"}, {"serial", serial_}}))
                return;
        }
        sendCommand(opcode, epoch, typed, returnFocusForVisit);
    }

private:
    bool sendCommand(const QString &opcode, qulonglong epoch, const QVariantMap &typed,
                     std::optional<qulonglong> returnFocusForVisit = std::nullopt) {
        // Avoid unbounded calls on a dead or stalled app. If delivery is uncertain never replay a command.
        if (outstanding_ >= 16) {
            shutdown(1);
            return false;
        }
        ++outstanding_;
        auto *watch = new QDBusPendingCallWatcher(bus_.asyncCall(
            request("Command", {token_, ++requestId_, epoch, opcode, typed}), busTimeoutMs), this);
        connect(watch, &QDBusPendingCallWatcher::finished, this, [this, watch, returnFocusForVisit] {
            const QDBusPendingReply<QString> reply = *watch;
            watch->deleteLater();
            --outstanding_;
            if (closing_)
                return;
            if (reply.isError() || !QStringList{"accepted", "stale", "unavailable"}.contains(reply.value())) {
                shutdown(1);
            } else if (returnFocusForVisit == focusedSerial_ && reply.value() != "accepted" &&
                       keyboard_ == "inactive" && view_.isVisible() && view_.isActive()) {
                // A late reply cannot release a newer keyboard visit. None alone may leave this visit active.
                checkAdmission();
                if (!closing_)
                    remapPassiveSurface();
            }
        });
        return true;
    }

signals:
    void workAreaChanged();
    void keyboardFocusChanged();

private slots:
    void changed(const QString &token) {
        if (closing_ || (!token_.isEmpty() && token != token_))
            return;
        queryNeeded_ = true;
        read();
    }

    void lockChanged(bool locked) {
        if (locked)
            shutdown(screenLocked); // Do not keep private captions or input hooks across lock.
    }

private:
    bool eventFilter(QObject *watched, QEvent *event) override {
        if (watched != &view_ || closing_)
            return QObject::eventFilter(watched, event);
        if (event->type() == QEvent::Close) {
            shutdown(0);
            return true;
        }
        if (event->type() == QEvent::PlatformSurface && view_.isVisible() &&
            static_cast<QPlatformSurfaceEvent *>(event)->surfaceEventType() == QPlatformSurfaceEvent::SurfaceAboutToBeDestroyed) {
            // Avoid reentering QWindow::destroy from the platform's own destruction event.
            QTimer::singleShot(0, this, [this] { shutdown(0); });
        }
        if (event->type() == QEvent::Expose) {
            if (view_.isExposed())
                mapTimeout_.stop();
            else if (view_.isVisible() && !mapTimeout_.isActive())
                mapTimeout_.start();
            queueReport();
        }
        return QObject::eventFilter(watched, event);
    }

    static bool validSize(QSizeF value) {
        return value.width() >= 260 && value.width() <= 8192 &&
               value.height() >= 40 && value.height() <= 8192;
    }

    static QString geometryKey(const QString &mode) {
        static const QStringList modes{"Dictation", "Notes", "Meeting", "Lecture", "Agentic"};
        return QString("bar/%1").arg(modes.contains(mode) ? mode : "Dictation");
    }

    void checkAdmission() {
        if (admission(marker_) != admission_)
            shutdown(0);
    }

    void updateScreen(QScreen *screen) {
        if (!screen)
            return;
        if (output_ != screen) {
            if (output_)
                disconnect(output_, nullptr, this, nullptr);
            output_ = screen;
            connect(screen, &QScreen::geometryChanged, this, [this, screen] { updateScreen(screen); });
            connect(screen, &QScreen::availableGeometryChanged, this, [this, screen] { updateScreen(screen); });
        }
        area_ = screen->availableGeometry().intersected(screen->geometry()).translated(-screen->geometry().topLeft());
        if (!view_.isVisible())
            view_.resize(screen->geometry().size());
        emit workAreaChanged();
    }

    QDBusMessage request(const QString &method, const QVariantList &args) const {
        return message(owner_, wire::path, wire::interface, method, args);
    }

    void read() {
        if (closing_ || token_.isEmpty() || reading_ || !queryNeeded_)
            return;
        queryNeeded_ = false;
        reading_ = true;
        const bool resyncReport = reportNeedsRead_;
        auto *watch = new QDBusPendingCallWatcher(bus_.asyncCall(
            request("Read", {token_, revision_, frameSequence_}), busTimeoutMs), this);
        connect(watch, &QDBusPendingCallWatcher::finished, this, [this, watch, resyncReport] {
            const QDBusPendingReply<QVariantMap, QVariantMap> reply = *watch;
            watch->deleteLater();
            reading_ = false;
            if (closing_)
                return;
            if (reply.isError()) {
                shutdown(1);
                return;
            }
            if (apply(reply.argumentAt<0>(), reply.argumentAt<1>())) {
                if (resyncReport) {
                    reportNeedsRead_ = false;
                    queueReport();
                }
                read();
            }
        });
    }

    bool apply(const QVariantMap &state, const QVariantMap &frame) {
        QVariant current;
        QVariant painted;
        if (!state.isEmpty()) {
            const auto decoded = wire::snapshot(state);
            const auto revision = state.value("revision").toULongLong();
            const auto generation = state.value("generation").toULongLong();
            const auto epoch = state.value("epoch").toULongLong();
            const auto serial = state.value("keyboardSerial").toULongLong();
            const auto instance = state.value("instance").toString();
            if (!decoded || (!instance_.isEmpty() && instance != instance_) ||
                revision <= revision_ || generation < generation_ || epoch < epoch_ || serial < serial_) {
                shutdown(1);
                return false;
            }
            const bool wanted = state.value("keyboardWanted").toBool();
            const bool visible = state.value("visible").toBool();
            const bool newKeyboardRequest = serial != serial_ || wanted != keyboardWanted_;
            instance_ = instance;
            revision_ = revision;
            generation_ = generation;
            epoch_ = epoch;
            serial_ = serial;
            keyboardWanted_ = wanted;
            if (!visible || !wanted || newKeyboardRequest)
                releaseKeyboard("inactive", visible && !wanted);
            current = *decoded;
            if (visible && wanted && newKeyboardRequest) {
                if (onDemand_) {
                    keyboard_ = "pending";
                    setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityOnDemand);
                    focusTimeout_.start();
                } else {
                    keyboard_ = "unavailable";
                }
                queueReport();
            }
        }
        if (!frame.isEmpty()) {
            const auto decoded = wire::frame(frame);
            const auto sequence = frame.value("sequence").toULongLong();
            if (!decoded) {
                shutdown(1);
                return false;
            }
            if (sequence > frameSequence_) {
                frameSequence_ = sequence; // Acknowledge even a superseded generation.
                if (frame.value("generation").toULongLong() == generation_)
                    painted = *decoded;
            }
        }
        if ((current.isValid() || painted.isValid()) &&
            !QMetaObject::invokeMethod(view_.rootObject(), "updateView", Q_ARG(QVariant, current), Q_ARG(QVariant, painted))) {
            shutdown(1);
            return false;
        }
        return true;
    }

    void queueReport() {
        if (closing_ || token_.isEmpty() || reportScheduled_)
            return;
        reportScheduled_ = true;
        QTimer::singleShot(0, this, [this] {
            reportScheduled_ = false;
            report();
        });
    }

    void report() {
        if (closing_ || reporting_ || reportNeedsRead_ || token_.isEmpty())
            return;
        const bool mapped = view_.isVisible() && view_.isExposed();
        const QVariantList next{token_, mapped, mapped ? width_ : 0u,
                                mapped && hover_, mapped && hold_, keyboard_, serial_};
        if (next == lastReport_)
            return;
        reporting_ = true;
        auto *watch = new QDBusPendingCallWatcher(bus_.asyncCall(request("ReportView", next), busTimeoutMs), this);
        connect(watch, &QDBusPendingCallWatcher::finished, this, [this, watch, next] {
            const QDBusPendingReply<> reply = *watch;
            watch->deleteLater();
            reporting_ = false;
            if (reply.isError()) {
                // A newer serial can race delivery. Read fresh state before one bounded retry.
                if (reportRetries_++ > 0) {
                    shutdown(1);
                    return;
                }
                reportNeedsRead_ = true;
                queryNeeded_ = true;
                read();
                return;
            }
            lastReport_ = next;
            reportRetries_ = 0;
            queueReport();
        });
    }

    void focusChanged() {
        if (keyboard_ == "pending" && view_.isActive() && view_.isExposed()) {
            focusTimeout_.stop();
            focusedSerial_ = serial_;
            keyboard_ = "focused";
            emit keyboardFocusChanged();
            queueReport();
        } else if (keyboardFocused() && !view_.isActive()) {
            command("KeyboardControl", QString::number(epoch_), {{"intent", "leave"}});
            releaseKeyboard("inactive");
        } else if (view_.isActive() && !keyboardFocused() && keyboard_ != "pending") {
            shutdown(1); // Unexpected passive/late activation is not a usable floating surface.
        }
    }

    void setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivity interactivity) {
        if (!layer_ || layer_->keyboardInteractivity() == interactivity)
            return;
        layer_->setKeyboardInteractivity(interactivity);
        // Layer-shell applies keyboard interactivity at the next surface commit, even while the HUD is idle.
        view_.update();
    }

    void releaseKeyboard(const QString &state, bool keepVisible = false) {
        const bool wasFocused = keyboardFocused();
        const bool remap = keepVisible && wasFocused && view_.isActive();
        keyboard_ = state;
        focusTimeout_.stop();
        setKeyboardInteractivity(LayerShellQt::Window::KeyboardInteractivityNone);
        if (remap)
            remapPassiveSurface();
        if (wasFocused)
            emit keyboardFocusChanged();
        queueReport();
    }

    void remapPassiveSurface() {
        // Some compositors retain seat focus after a commit with None. Unmap before showing the passive surface again.
        view_.hide();
        view_.show();
        mapTimeout_.start();
    }

    void shutdown(int code) {
        if (closing_)
            return;
        closing_ = true;
        lifeline_.setEnabled(false);
        releaseKeyboard("inactive");
        view_.hide();
        if (view_.rootObject())
            QMetaObject::invokeMethod(view_.rootObject(), "clearView");
        if (!token_.isEmpty())
            bus_.call(request("Close", {token_}), QDBus::NoBlock);
        token_.clear();
        QCoreApplication::exit(code);
    }

    QDBusConnection bus_;
    const QString owner_, directory_, marker_;
    const QByteArray admission_;
    const bool onDemand_;
    QSocketNotifier lifeline_;
    QDBusServiceWatcher owners_;
    QFileSystemWatcher files_;
    mutable QSettings sizes_;
    QQuickView view_;
    LayerShellQt::Window *layer_ = nullptr;
    QScreen *output_ = nullptr;
    QTimer focusTimeout_, mapTimeout_;
    QRect area_;
    QString token_, instance_, keyboard_ = "inactive";
    QVariantList lastReport_;
    qulonglong revision_ = 0, generation_ = 0, epoch_ = 0, serial_ = 0, focusedSerial_ = 0;
    qulonglong frameSequence_ = 0, requestId_ = 0;
    uint width_ = 0, outstanding_ = 0, reportRetries_ = 0;
    bool hover_ = false, hold_ = false, keyboardWanted_ = false, closing_ = false, queryNeeded_ = false;
    bool reading_ = false, reporting_ = false, reportScheduled_ = false, reportNeedsRead_ = false;
};
}

int main(int argc, char **argv) {
    const auto parent = handshake();
    const auto address = qgetenv("DBUS_SESSION_BUS_ADDRESS");
    if (!parent || fcntl(bootstrapFd, F_SETFD, FD_CLOEXEC) < 0 ||
        address.contains(';') || !(address.startsWith("unix:path=/") || address.startsWith("unix:abstract="))) {
        qCritical("W7: an authorized local app launcher is required");
        return 1;
    }
    LayerShellQt::Shell::useLayerShell();
    QGuiApplication app(argc, argv);
    app.setQuitOnLastWindowClosed(false);
    const QString directory = QCoreApplication::applicationDirPath();
    const QByteArray generation = admission(directory + "/enabled");
    const auto expectedCompositor = qgetenv("UTTERLANE_HUD_COMPOSITOR");
    const uint32_t protocol = app.platformName() == "wayland" ? layerShellVersion(app, expectedCompositor) : 0;
    const auto bus = QDBusConnection::sessionBus();
    if (generation.isEmpty() || !protocol || !bus.isConnected() || !matchesParent(bus, *parent)) {
        qCritical("W7: component disabled or native surface / app identity unavailable");
        return 1;
    }
    const auto response = bus.baseService().toLatin1() + ' ' + parent->challenge;
    if (send(bootstrapFd, response.constData(), response.size(), MSG_NOSIGNAL | MSG_DONTWAIT) != response.size()) {
        qCritical("W7: app launcher disconnected");
        return 1;
    }
    Host host(bus, *parent, directory, generation, protocol >= 4);
    auto capabilities = wire::capabilities;
    if (!expectedCompositor.isEmpty())
        capabilities.append("kde-verified-wayland-peer");
    if (const int code = host.start(capabilities); code != 0) {
        qCritical("W7: QML, screen-lock capability or session setup unavailable");
        return code;
    }
    return app.exec();
}

#include "host.moc"
