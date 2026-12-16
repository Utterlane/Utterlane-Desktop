// SPDX-License-Identifier: Apache-2.0
// Native synthetic-only publisher. This executable is never installed with the HUD.
#include "wire.h"

#include <QCoreApplication>
#include <QDBusConnection>
#include <QDBusConnectionInterface>
#include <QDBusMessage>
#include <QDBusVirtualObject>
#include <QProcess>
#include <QRandomGenerator>
#include <QTimer>
#include <fcntl.h>
#include <sys/socket.h>
#include <unistd.h>

namespace {
class Fixture : public QDBusVirtualObject {
public:
    explicit Fixture(QDBusConnection bus) : bus_(std::move(bus)) {
        state_ = {{"instance", "synthetic-w7"}, {"revision", qulonglong(1)}, {"generation", qulonglong(1)},
                  {"epoch", qulonglong(1)}, {"mode", "Dictation"}, {"visible", true}, {"collapse", true},
                  {"theme", "light"}, {"scale", uint(100)}, {"capture", "idle"}, {"status", "Synthetic fixture · Ready"},
                  {"elapsed", uint(0)}, {"progressKind", "unavailable"}, {"keyboardWanted", false},
                  {"keyboardSerial", qulonglong(0)}, {"cancelArmed", false}};
    }

    bool checkWire() const {
        auto stopped = state_;
        stopped.insert("progressKind", "measured");
        const auto snapshot = wire::snapshot(stopped);
        if (!snapshot)
            return false;
        const auto progress = snapshot->value("progress").toMap();
        auto stale = stopped;
        stale.insert("progressKind", "stale");
        stale.insert("fraction", 0.5);
        stale.insert("eta", uint(4));
        const auto staleSnapshot = wire::snapshot(stale);
        const auto staleProgress = staleSnapshot ? staleSnapshot->value("progress").toMap() : QVariantMap{};
        return progress.value("etaLabel").toString() == "Time unavailable" && !progress.contains("fraction") &&
               staleSnapshot && staleSnapshot->value("progressKind").toString() == "stale" &&
               staleProgress.value("etaLabel").toString() == "Estimate unavailable" &&
               staleProgress.contains("fraction") && !staleProgress.contains("eta") && !staleSnapshot->contains("eta");
    }

    bool launch(const QString &binary) {
        int pair[2];
        if (socketpair(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0, pair) != 0)
            return false;
        fd_ = pair[0];
        for (int i = 0; i < 8; ++i)
            challenge_ += QByteArray::number(QRandomGenerator::system()->generate(), 16).rightJustified(8, '0');
        const auto hello = bus_.baseService().toLatin1() + ' ' + challenge_;
        if (send(fd_, hello.constData(), hello.size(), MSG_NOSIGNAL) != hello.size()) {
            close(pair[1]);
            return false;
        }
        child_.setProgram(binary);
        child_.setProcessChannelMode(QProcess::ForwardedChannels);
        child_.setChildProcessModifier([descriptor = pair[1], other = pair[0]] {
            if (descriptor != 3 && dup2(descriptor, 3) < 0)
                _exit(126);
            if (descriptor == 3 && fcntl(3, F_SETFD, 0) < 0)
                _exit(126);
            if (other != 3)
                close(other);
            if (descriptor != 3)
                close(descriptor);
        });
        connect(&child_, &QProcess::finished, this, [](int code, QProcess::ExitStatus status) {
            QCoreApplication::exit(status == QProcess::NormalExit ? code : 1);
        });
        child_.start();
        const bool started = child_.waitForStarted(1500);
        close(pair[1]);
        return started;
    }

    ~Fixture() override {
        if (fd_ >= 0)
            close(fd_);
        if (child_.state() != QProcess::NotRunning && !child_.waitForFinished(1800)) {
            child_.kill();
            child_.waitForFinished(500);
        }
    }

    QString introspect(const QString &) const override {
        return QStringLiteral(R"(<interface name="io.github.lrq3000.Utterlane.Hud1">
  <method name="Open"><arg direction="in" type="u"/><arg direction="in" type="u"/><arg direction="in" type="as"/><arg direction="out" type="s"/><arg direction="out" type="a{sv}"/></method>
  <method name="Read"><arg direction="in" type="s"/><arg direction="in" type="t"/><arg direction="in" type="t"/><arg direction="out" type="a{sv}"/><arg direction="out" type="a{sv}"/></method>
  <method name="ReportView"><arg direction="in" type="s"/><arg direction="in" type="b"/><arg direction="in" type="u"/><arg direction="in" type="b"/><arg direction="in" type="b"/><arg direction="in" type="s"/><arg direction="in" type="t"/></method>
  <method name="Command"><arg direction="in" type="s"/><arg direction="in" type="t"/><arg direction="in" type="t"/><arg direction="in" type="s"/><arg direction="in" type="a{sv}"/><arg direction="out" type="s"/></method>
  <method name="Close"><arg direction="in" type="s"/></method>
  <signal name="Changed"><arg type="s"/></signal>
</interface>)");
    }

    bool handleMessage(const QDBusMessage &call, const QDBusConnection &connection) override {
        if (call.interface() != wire::interface)
            return false;
        const auto args = call.arguments();
        const auto method = call.member();
        const auto reply = [&](const QVariantList &results = {}) { return connection.send(call.createReply(results)); };
        const auto refused = [&] {
            return connection.send(call.createErrorReply(QDBusError::AccessDenied, "Synthetic renderer unavailable"));
        };
        if (!authorize(call.service()))
            return refused();
        if (method == "Open" && call.signature() == "uuas" && token_.isEmpty() &&
            args[0].toUInt() == 1 && args[1].toUInt() == 0 && args[2].toStringList() == wire::capabilities) {
            token_ = "synthetic-w7-" + QString::number(QRandomGenerator::system()->generate64(), 16);
            return reply({token_, state_});
        }
        if (args.isEmpty() || token_.isEmpty() || args[0].toString() != token_)
            return refused();
        if (method == "Read" && call.signature() == "stt") {
            const auto snapshot = args[1].toULongLong() < state_.value("revision").toULongLong() ? state_ : QVariantMap{};
            const auto output = args[2].toULongLong() < sequence_ ? frame_ : QVariantMap{};
            pending_ = false;
            confirmed_ = true;
            return reply({snapshot, output});
        }
        if (method == "ReportView" && call.signature() == "sbubbst") {
            if (args[6].toULongLong() != state_.value("keyboardSerial").toULongLong())
                return reply();
            if (args[2].toUInt() > 4096 ||
                !QStringList{"inactive", "pending", "focused", "unavailable"}.contains(args[5].toString()))
                return refused();
            confirmed_ = true;
            mapped_ = args[1].toBool();
            hovered_ = mapped_ && (args[3].toBool() || args[4].toBool());
            updateFrame();
            return reply();
        }
        if (method == "Command" && call.signature() == "sttsa{sv}" && confirmed_) {
            const auto id = args[1].toULongLong();
            if (id <= highRequest_)
                return reply({QString("stale")});
            highRequest_ = id;
            return reply({dispatch(args[2].toULongLong(), args[3].toString(), qdbus_cast<QVariantMap>(args[4]))});
        }
        if (method == "Close" && call.signature() == "s") {
            token_.clear();
            frame_.clear();
            return reply();
        }
        return refused();
    }

private:
    bool authorize(const QString &sender) {
        if (!owner_.isEmpty())
            return sender == owner_ && child_.state() == QProcess::Running;
        char buffer[320];
        const auto count = recv(fd_, buffer, sizeof(buffer), MSG_TRUNC | MSG_DONTWAIT);
        if (count <= 0 || count >= qsizetype(sizeof(buffer)))
            return false;
        const auto fields = QByteArray(buffer, count).split(' ');
        if (fields.size() != 2 || fields[1] != challenge_)
            return false;
        const auto proposed = QString::fromLatin1(fields[0]);
        auto *broker = bus_.interface();
        const auto pid = broker->servicePid(proposed);
        const auto uid = broker->serviceUid(proposed);
        if (!pid.isValid() || !uid.isValid() || pid.value() != child_.processId() || uid.value() != getuid())
            return false;
        owner_ = proposed;
        challenge_.clear();
        return sender == owner_;
    }

    void update(const QVariantMap &changes) {
        for (auto iter = changes.cbegin(); iter != changes.cend(); ++iter)
            state_.insert(iter.key(), iter.value());
        state_.insert("revision", state_.value("revision").toULongLong() + 1);
        updateFrame();
        notify();
    }

    void notify() {
        if (!pending_ && !token_.isEmpty()) {
            auto change = QDBusMessage::createTargetedSignal(owner_, wire::path, wire::interface, "Changed");
            change.setArguments({token_});
            pending_ = bus_.send(change);
        }
    }

    void updateFrame() {
        if (!mapped_ || !state_.value("visible").toBool()) {
            frame_.clear();
            return;
        }
        const auto stage = state_.value("capture").toString();
        const bool active = stage == "recording" || stage == "stop_tail";
        const double reveal = active || hovered_ || state_.value("keyboardWanted").toBool() ||
                              state_.value("progressKind").toString() != "unavailable" ? 1.0 : 0.0;
        if (frame_.value("generation") == state_.value("generation") &&
            frame_.value("reveal").toDouble() == reveal && active == lastActive_)
            return;
        lastActive_ = active;
        // A QVariantList would be 'av'; encode an explicit array of doubles for the shared 'ad' field.
        QDBusArgument samples;
        samples.beginArray(QMetaType::fromType<double>());
        if (active) {
            for (double sample : {0.10, 0.20, 0.55, 0.32, 0.09, 0.74, 0.81, 0.16})
                samples << sample;
        }
        samples.endArray();
        frame_ = {{"generation", state_.value("generation")}, {"sequence", ++sequence_},
                  {"meterSequence", sequence_}, {"levels", QVariant::fromValue(samples)},
                  {"reveal", reveal}, {"stripePhase", 0.25}};
        notify();
    }

    QString dispatch(qulonglong epoch, const QString &opcode, const QVariantMap &args) {
        const auto serial = state_.value("keyboardSerial").toULongLong();
        const auto action = args.value("action").toString();
        if (opcode == "KeyboardControl" && action == "leave") {
            if (!wire::has<qulonglong>(args, "serial") || args.value("serial").toULongLong() != serial)
                return "stale";
            update({{"keyboardWanted", false}, {"keyboardSerial", serial + 1}});
            return "accepted";
        }
        if (opcode == "CancelRecordingDisarm") {
            if (state_.value("cancelArmed").toBool()) {
                update({{"cancelArmed", false}, {"warning", QString()}});
            }
            return "accepted";
        }
        if (epoch != state_.value("epoch").toULongLong() || !state_.value("visible").toBool())
            return "stale";
        const auto stage = state_.value("capture").toString();
        if (opcode == "CancelRecording"
            && (stage == "starting" || stage == "recording" || stage == "stop_tail")) {
            if (!state_.value("cancelArmed").toBool()) {
                update({{"cancelArmed", true}, {"warning", QStringLiteral("Click again to cancel recording within 2 s")}});
            } else {
                update({{"cancelArmed", false}, {"warning", QString()}, {"capture", "idle"},
                        {"epoch", epoch + 1}, {"status", "Synthetic fixture · Cancelled"}, {"progressKind", "unavailable"}});
            }
            return "accepted";
        } else if (opcode == "Mode" && wire::has<int>(args, "index")) {
            static const QStringList modes{"Dictation", "Notes", "Meeting", "Lecture", "Agentic"};
            const int index = args.value("index").toInt();
            if (index < 0 || index >= modes.size())
                return "unavailable";
            const bool capturing = stage == "starting" || stage == "recording" || stage == "stop_tail";
            const auto current = state_.value("mode").toString();
            if (capturing && (current == "Lecture" || modes[index] == "Lecture"))
                return "unavailable";
            update({{"mode", modes[index]}});
            return "accepted";
        } else if (opcode == "Record" && stage == "idle") {
            state_.remove("eta");
            state_.remove("fraction");
            update({{"capture", "recording"}, {"epoch", epoch + 1}, {"generation", state_.value("generation").toULongLong() + 1},
                    {"status", "Synthetic fixture · Recording"}, {"caption", "Synthetic input. No microphone is connected."},
                    {"progressKind", "unavailable"}, {"elapsed", uint(3)}, {"cancelArmed", false}});
        } else if (opcode == "Stop" && (stage == "recording" || stage == "stop_tail")) {
            if (stage == "stop_tail")
                return "accepted";
            update({{"capture", "stop_tail"}});
            QTimer::singleShot(500, this, [this, epoch] {
                if (state_.value("epoch").toULongLong() != epoch)
                    return;
                update({{"capture", "idle"}, {"epoch", epoch + 1}, {"progressKind", "measured"},
                        {"status", "Synthetic fixture · Transcribing"}, {"fraction", 0.47}, {"eta", uint(3)}});
            });
            QTimer::singleShot(3500, this, [this, epoch] {
                if (state_.value("epoch").toULongLong() != epoch + 1)
                    return;
                state_.remove("eta");
                update({{"progressKind", "finishing"}, {"fraction", 1.0}});
            });
            QTimer::singleShot(4100, this, [this, epoch] {
                if (state_.value("epoch").toULongLong() != epoch + 1)
                    return;
                state_.remove("fraction");
                update({{"progressKind", "unavailable"}, {"status", "Synthetic fixture · Result ready"}});
            });
        } else if (opcode == "KeyboardControl" && action == "enter") {
            update({{"keyboardWanted", true}, {"keyboardSerial", serial + 1}});
        } else if (opcode == "StepScale" && wire::has<int>(args, "step") &&
                   (args.value("step").toInt() == -1 || args.value("step").toInt() == 1)) {
            const auto index = wire::scales.indexOf(state_.value("scale").toUInt());
            const auto next = qBound(qsizetype(0), index + args.value("step").toInt(), wire::scales.size() - 1);
            update({{"scale", wire::scales[next]}});
        } else if (opcode == "Hide") {
            update({{"visible", false}, {"keyboardWanted", false}, {"keyboardSerial", serial + 1}});
        } else {
            return "unavailable"; // Workspace and shortcut authority must come from the real Desktop publisher.
        }
        return "accepted";
    }

    QDBusConnection bus_;
    QProcess child_;
    QByteArray challenge_;
    int fd_ = -1;
    QString owner_, token_;
    QVariantMap state_, frame_;
    qulonglong sequence_ = 0, highRequest_ = 0;
    bool pending_ = false, mapped_ = false, hovered_ = false, lastActive_ = false, confirmed_ = false;
};
}

int main(int argc, char **argv) {
    QCoreApplication app(argc, argv);
    if (app.arguments() == QStringList{app.arguments().first(), "--check-wire"})
        return Fixture(QDBusConnection("wire-only")).checkWire() ? 0 : 1;
    const auto address = qgetenv("DBUS_SESSION_BUS_ADDRESS");
    if (app.arguments().size() != 2 || address.contains(';') ||
        !(address.startsWith("unix:path=/") || address.startsWith("unix:abstract="))) {
        qCritical("Usage on a local session bus: utterlane-kde-hud-fixture /path/to/installed/utterlane-kde-hud");
        return 2;
    }
    auto bus = QDBusConnection::sessionBus();
    Fixture fixture(bus);
    if (!bus.isConnected() || !bus.registerVirtualObject(wire::path, &fixture) || !fixture.launch(app.arguments().at(1))) {
        qCritical("W7 fixture: could not start the synthetic publisher and installed host");
        return 1;
    }
    return app.exec();
}
