// SPDX-License-Identifier: Apache-2.0
#pragma once

#include <QDBusArgument>
#include <QMetaType>
#include <QObject>
#include <QRegularExpression>
#include <QStringList>
#include <QVariant>
#include <cmath>
#include <optional>

namespace wire {
inline const QString interface = QStringLiteral("io.github.lrq3000.Utterlane.Hud1");
inline const QString path = QStringLiteral("/io/github/lrq3000/Utterlane/Hud");
inline const QStringList capabilities{QStringLiteral("render-ready-frames"), QStringLiteral("typed-commands"),
                                      QStringLiteral("kde-plasma-layer-shell")};
inline const QList<uint> scales{50, 55, 60, 70, 80, 90, 100, 120, 150, 175, 200, 250, 300};

inline bool opaque(const QString &value) {
    static const QRegularExpression safe(QStringLiteral("\\A[A-Za-z0-9._:-]{1,128}\\z"));
    return safe.match(value).hasMatch();
}

template<typename T>
bool has(const QVariantMap &map, const QString &key) {
    return map.value(key).metaType() == QMetaType::fromType<T>();
}

inline bool normalized(double value) { return std::isfinite(value) && value >= 0 && value <= 1; }

inline bool text(const QVariantMap &map, const QString &key, qsizetype limit, bool optional = false) {
    return (optional && !map.contains(key)) ||
           (has<QString>(map, key) && map.value(key).toString().size() <= limit);
}

inline QString time(uint seconds) {
    if (seconds >= 86400)
        return QObject::tr("%1d %2h").arg(seconds / 86400).arg(seconds / 3600 % 24);
    if (seconds >= 3600)
        return QObject::tr("%1h %2min").arg(seconds / 3600).arg(seconds / 60 % 60);
    if (seconds >= 60)
        return QObject::tr("%1min %2s").arg(seconds / 60).arg(seconds % 60);
    return QObject::tr("%1s").arg(seconds);
}

inline std::optional<QVariantMap> snapshot(const QVariantMap &map) {
    for (const QString &key : {"revision", "epoch", "generation", "keyboardSerial"}) {
        if (!has<qulonglong>(map, key))
            return std::nullopt;
    }
    for (const QString &key : {"visible", "collapse", "keyboardWanted"}) {
        if (!has<bool>(map, key))
            return std::nullopt;
    }
    if (map.contains("cancelArmed") && !has<bool>(map, "cancelArmed"))
        return std::nullopt;
    const auto instance = map.value("instance").toString();
    const auto capture = map.value("capture").toString();
    const auto theme = map.value("theme").toString();
    const auto kind = map.value("progressKind").toString();
    const auto elapsed = map.value("elapsed").toUInt();
    const auto scale = map.value("scale").toUInt();
    const QString progressStyle = map.contains("progressStyle")
        ? map.value("progressStyle").toString() : QStringLiteral("barber_pole");
    if ((map.contains("progressStyle") &&
         (!has<QString>(map, "progressStyle") || !text(map, "progressStyle", 16))) ||
        (progressStyle != "barber_pole" && progressStyle != "simplified"))
        return std::nullopt;
    const auto progress = map.value("fraction").toDouble();
    if (map.size() > 33 || !has<QString>(map, "instance") || !opaque(instance) ||
        !text(map, "capture", 16) || !QStringList{"unavailable", "idle", "starting", "recording", "stop_tail"}.contains(capture) ||
        !text(map, "theme", 5) || (theme != "light" && theme != "dark") ||
        !text(map, "progressKind", 16) || !QStringList{"unavailable", "estimating", "measured", "finishing", "stale"}.contains(kind) ||
        !has<uint>(map, "elapsed") || !has<uint>(map, "scale") || !scales.contains(scale) ||
        !text(map, "mode", 32) || !text(map, "status", 160) || !text(map, "recognition", 32, true) ||
        !text(map, "caption", 512, true) || !text(map, "speaker", 512, true) || !text(map, "warning", 512, true) ||
        !text(map, "progressTitle", 32, true) || !text(map, "progressReason", 160, true) ||
        (map.contains("replay") && !has<bool>(map, "replay")) ||
        (map.contains("take") && !has<qulonglong>(map, "take")) ||
        (map.contains("eta") && !has<uint>(map, "eta")) ||
        (map.contains("fraction") && (!has<double>(map, "fraction") || !normalized(progress))) ||
        map.value("revision").toULongLong() == 0)
        return std::nullopt;

    QVariantMap result{{"instance", instance}, {"capture", capture}, {"theme", theme},
                       {"revision", map.value("revision").toString()}, {"generation", map.value("generation").toString()},
                       {"captureEpoch", map.value("epoch").toString()}, {"keyboardSerial", map.value("keyboardSerial").toString()},
                       {"keyboardDesired", map.value("keyboardWanted")}, {"visible", map.value("visible")},
                       {"collapseIdle", map.value("collapse")}, {"scalePercent", scale},
                       {"cancelArmed", map.value("cancelArmed", false).toBool()}};
    for (const QString &key : {"mode", "status", "caption", "speaker", "warning"}) {
        if (map.contains(key))
            result.insert(key, map.value(key));
    }
    if (capture == "recording" || capture == "stop_tail")
        result.insert("elapsedLabel", time(elapsed));
    if (kind != "unavailable" || map.value("recognition").toString() == "transcribing") {
        QVariantMap bar;
        if (map.contains("progressTitle"))
            bar.insert("title", map.value("progressTitle"));
        if (map.contains("progressReason"))
            bar.insert("reason", map.value("progressReason"));
        bar.insert("replay", map.value("replay").toBool());
        bar.insert("style", progressStyle);
        if (kind == "finishing") {
            bar.insert("fraction", 1.0);
            bar.insert("etaLabel", QObject::tr("Finishing…"));
        } else if (kind == "stale") {
            if (map.contains("fraction"))
                bar.insert("fraction", progress);
            bar.insert("stale", true);
            bar.insert("etaLabel", QObject::tr("Estimate unavailable"));
        } else {
            if (map.contains("fraction"))
                bar.insert("fraction", progress);
            if (map.contains("eta"))
                bar.insert("etaLabel", QObject::tr("≈ %1 left").arg(time(map.value("eta").toUInt())));
            else
                bar.insert("etaLabel", kind == "estimating" ? QObject::tr("Estimating…") : QObject::tr("Time unavailable"));
        }
        result.insert("progress", bar);
    }
    return result;
}

inline std::optional<QVariantMap> frame(const QVariantMap &map) {
    for (const QString &key : {"generation", "sequence", "meterSequence"}) {
        if (!has<qulonglong>(map, key))
            return std::nullopt;
    }
    const auto reveal = map.value("reveal").toDouble();
    const auto stripe = map.value("stripePhase").toDouble();
    if (map.size() > 10 || !has<double>(map, "reveal") || !normalized(reveal) ||
        !has<double>(map, "stripePhase") || !normalized(stripe) ||
        map.value("sequence").toULongLong() == 0)
        return std::nullopt;
    const QVariant payload = map.value("levels");
    QVariantList levels;
    if (payload.metaType() == QMetaType::fromType<QDBusArgument>()) {
        const auto array = payload.value<QDBusArgument>();
        if (array.currentSignature() != "ad")
            return std::nullopt;
        array.beginArray();
        while (!array.atEnd() && levels.size() < 193) {
            double level;
            array >> level;
            levels.append(level);
        }
        array.endArray();
    } else if (payload.metaType() == QMetaType::fromType<QList<double>>()) {
        const auto samples = payload.value<QList<double>>();
        for (const double level : samples)
            levels.append(level);
    } else {
        return std::nullopt;
    }
    if (levels.size() > 192)
        return std::nullopt;
    for (const auto &level : levels) {
        if (!normalized(level.toDouble()))
            return std::nullopt;
    }
    return QVariantMap{{"generation", map.value("generation").toString()},
                       {"sequence", map.value("sequence").toString()},
                       {"meterSequence", map.value("meterSequence").toString()},
                       {"levels", levels}, {"reveal", reveal}, {"stripePhase", stripe}};
}
}
