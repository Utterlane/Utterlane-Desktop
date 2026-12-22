// SPDX-License-Identifier: Apache-2.0
import QtQuick
import QtQuick.Controls
import "view-state.js" as HudState

FocusScope {
    id: hud
    required property Item workArea
    property var snapshot: null
    property var frame: null
    property bool keyboardFocused: false // Actual focus reported by the host, never inferred from a click.
    property real centerX: workArea.width / 2
    property real centerY: workArea.height / 2
    property real preferredBarWidth: snapshot?.mode === "Lecture" ? 540 : 400
    property real preferredBarHeight: 40
    property real gestureScale: 1
    property bool modeMenuKeyboard: false

    signal command(string opcode, string epoch, var args)
    signal viewChanged(real meterWidth, bool hovered, bool gestureHold)
    signal geometryCommitted(real logicalWidth, real logicalHeight)

    readonly property real scaleFactor: (snapshot?.scalePercent ?? 100) / 100
    readonly property real unit: Math.max(0, Math.min(scaleFactor, workArea.width / 260, workArea.height / 100))
    readonly property real barWidth: Math.min(preferredBarWidth * unit, workArea.width)
    readonly property real barHeight: Math.min(preferredBarHeight * unit, workArea.height)
    readonly property real dotSize: 44 * unit
    readonly property bool captureActive: ["starting", "recording", "stop_tail"].includes(snapshot?.capture)
    readonly property bool capturing: captureActive
    readonly property bool cancelVisible: captureActive
    readonly property string modeBlockReason: {
        const current = snapshot?.mode ?? "Dictation";
        return HudState.switchBlockReason(current, "Lecture", capturing)
            ?? HudState.switchBlockReason(current, current, capturing) ?? "";
    }
    function modeBlocked(target) {
        return HudState.switchBlockReason(snapshot?.mode ?? "Dictation", target, capturing);
    }
    function modeTitle(target) {
        if (target === "Lecture" && capturing)
            return qsTr("Lecture — stop first");
        return target;
    }
    function openModeMenu(fromKeyboard) {
        if (!enabledControls || finishing || !snapshot)
            return;
        if (scaleMenu.opened)
            scaleMenu.close();
        modeMenuKeyboard = fromKeyboard && keyboardFocused;
        if (!modeMenu.opened)
            modeMenu.open();
    }
    readonly property var progress: snapshot?.progress ?? null
    readonly property bool finishing: !captureActive && progress !== null
    readonly property var intent: HudState.captureIntent(snapshot)
    readonly property real reveal: frame?.reveal ?? (captureActive || finishing || snapshot?.collapseIdle === false ? 1 : 0)
    readonly property bool expanded: reveal > 0
    readonly property bool enabledControls: reveal === 1
    readonly property bool narrow: barWidth < 365 * unit
    readonly property bool dark: snapshot?.theme === "dark"
    readonly property color paper: dark ? "#182438" : "#ffffff"
    readonly property color ink: dark ? "#e9effc" : "#15263f"
    readonly property color outline: dark ? "#8393aa" : "#748198"
    readonly property color accent: dark ? "#a4c7ff" : "#155ecc"
    readonly property real paintedBarHeight: dotSize + (barHeight - dotSize) * reveal
    readonly property real inputRadius: expanded ? 18 * unit : dotSize / 2
    readonly property rect menuRect: {
        if (!scaleMenu.opened || !scaleMenu.contentItem)
            return Qt.rect(0, 0, 0, 0);
        const content = scaleMenu.contentItem;
        const origin = content.mapToItem(null, -scaleMenu.leftPadding, -scaleMenu.topPadding);
        return Qt.rect(origin.x, origin.y, scaleMenu.width, scaleMenu.height);
    }
    readonly property real fitX: HudState.clamp(centerX, barWidth / 2, workArea.width - barWidth / 2)
    readonly property real fitY: HudState.clamp(centerY, Math.max(dotSize, barHeight) / 2,
                                               workArea.height - Math.max(dotSize, barHeight) / 2)
    readonly property bool outputAbove: fitY + paintedBarHeight / 2 + extra.height * reveal > workArea.height
                                       && fitY > workArea.height / 2
    readonly property real outputRoom: outputAbove ? fitY - paintedBarHeight / 2
                                                   : workArea.height - fitY - paintedBarHeight / 2
    readonly property real outputHeight: Math.min(extra.height * reveal, Math.max(0, outputRoom))
    readonly property real barTop: outputAbove ? outputHeight : 0

    visible: snapshot?.visible === true && unit > 0
    width: dotSize + (barWidth - dotSize) * reveal
    height: paintedBarHeight + outputHeight
    x: HudState.clamp(fitX - width / 2, 0, workArea.width - width)
    y: fitY - paintedBarHeight / 2 - barTop
    clip: true

    function send(opcode, args) {
        if (visible)
            command(opcode, snapshot.captureEpoch, args ?? {});
    }

    function report() {
        if (!gesture || !meter || !scaleMenu || !hoverDelay)
            return;
        const pendingDot = gesture.action === "dot" && !gesture.heldDot;
        viewChanged(visible && expanded ? Math.max(0, meter.width) : 0,
                    visible && gesture.containsMouse && !pendingDot && !hoverDelay.running,
                    visible && ((gesture.pressed && !pendingDot) || scaleMenu.opened || modeMenu.opened));
    }

    function fittedBar() {
        return { x: fitX - barWidth / 2, y: fitY - barHeight / 2, width: barWidth, height: barHeight };
    }

    function place(bar, resized) {
        if (resized) {
            preferredBarWidth = bar.width / gestureScale;
            preferredBarHeight = bar.height / gestureScale;
        }
        centerX = bar.x + bar.width / 2;
        centerY = bar.y + bar.height / 2;
    }

    function changeGeometry(bar, edge, dx, dy) {
        const bounds = { x: 0, y: 0, width: workArea.width, height: workArea.height };
        if (edge === "move") {
            return { x: HudState.clamp(bar.x + dx, 0, bounds.width - bar.width),
                     y: HudState.clamp(bar.y + dy, 0, bounds.height - bar.height),
                     width: bar.width, height: bar.height };
        }
        return HudState.resizeBar(bar, bounds, edge, dx, dy,
                                  Math.min(260 * gestureScale, bounds.width),
                                  Math.min(40 * gestureScale, bounds.height));
    }

    function edgeAt(px, py) {
        if (!enabledControls)
            return "";
        const corner = 10 * unit;
        const edge = 6 * unit;
        const vertical = py < corner ? "n" : py >= height - corner ? "s" : "";
        const horizontal = px < corner ? "w" : px >= width - corner ? "e" : "";
        if (vertical && horizontal)
            return vertical + horizontal;
        if (py < edge || py >= height - edge)
            return vertical;
        return px < edge || px >= width - edge ? horizontal : "";
    }

    onVisibleChanged: {
        if (!visible && gesture && scaleMenu && hoverDelay) {
            gesture.cancelGesture();
            scaleMenu.close();
            if (modeMenu.opened)
                modeMenu.close();
            hoverDelay.stop();
        }
        report();
    }
    onUnitChanged: if (gesture) gesture.cancelGesture()
    onExpandedChanged: report()
    onKeyboardFocusedChanged: {
        if (keyboardFocused && enabledControls)
            grip.forceActiveFocus(Qt.TabFocusReason);
        else if (!keyboardFocused)
            hud.focus = false;
        report();
    }
    onEnabledControlsChanged: {
        if (enabledControls && keyboardFocused)
            grip.forceActiveFocus(Qt.TabFocusReason);
    }
    Keys.onEscapePressed: event => {
        if (modeMenu.opened) {
            modeMenu.close();
            event.accepted = true;
        } else if (scaleMenu.opened) {
            scaleMenu.close();
            event.accepted = true;
        } else if (keyboardFocused) {
            send("KeyboardControl", { intent: "leave" });
            event.accepted = true;
        }
    }

    // This is a fixed preview layout. The host applies the native input region to the resulting surface.
    Rectangle {
        anchors.fill: parent
        opacity: hud.reveal
        radius: 18 * hud.unit
        color: hud.paper
        border.color: hud.outline
        visible: hud.expanded
    }

    Rectangle {
        width: 16 * hud.unit
        height: width
        x: (hud.width - width) / 2
        y: hud.barTop + (hud.paintedBarHeight - height) / 2
        radius: width / 2
        opacity: 1 - hud.reveal
        visible: opacity > 0
        color: hud.intent?.opcode === "Record" ? "#238763" : hud.outline
        border.color: hud.paper
        Accessible.role: Accessible.Button
        Accessible.name: qsTr("Expand floating controls")
        Accessible.onPressAction: hud.viewChanged(0, true, false)
    }

    component HudButton: Button {
        property string actionLabel: text
        property color labelColor: hud.ink
        property bool destructive: false
        property bool armedStyle: false
        focusPolicy: hud.keyboardFocused ? Qt.TabFocus : Qt.NoFocus
        enabled: hud.enabledControls
        font.pixelSize: Math.max(1, 12 * hud.unit)
        leftPadding: 4 * hud.unit
        rightPadding: leftPadding
        height: 26 * hud.unit
        Accessible.name: actionLabel
        ToolTip.visible: hovered
        ToolTip.text: actionLabel
        background: Rectangle {
            color: parent.armedStyle
                ? (hud.dark ? "#4a2424" : "#fdecea")
                : parent.hovered && parent.destructive
                    ? (hud.dark ? "#4a2424" : "#fdecea")
                    : parent.down ? (hud.dark ? "#233954" : "#eaf1ff") : hud.paper
            border.color: parent.visualFocus
                ? hud.accent
                : parent.armedStyle ? (hud.dark ? "#f2b8b5" : "#b3261e") : hud.outline
            border.width: parent.visualFocus ? 3 : 1
            radius: 5 * hud.unit
        }
        contentItem: Text {
            text: parent.text
            color: parent.labelColor
            font: parent.font
            horizontalAlignment: Text.AlignHCenter
            verticalAlignment: Text.AlignVCenter
        }
    }

    Item {
        id: bar
        x: (hud.width - width) / 2
        y: hud.barTop + (hud.paintedBarHeight - height) / 2
        width: hud.barWidth
        height: Math.min(hud.barHeight, hud.paintedBarHeight)
        visible: hud.expanded
        opacity: hud.reveal

        Row {
            id: left
            anchors.left: parent.left
            anchors.leftMargin: 8 * hud.unit
            anchors.verticalCenter: parent.verticalCenter
            spacing: 4 * hud.unit

            HudButton {
                id: grip
                text: "↔"
                width: 26 * hud.unit
                actionLabel: qsTr("Move")
                Accessible.description: qsTr("Arrow keys move; Shift plus arrow keys resize")
                function arrow(key, modifiers) {
                    if (!hud.keyboardFocused)
                        return;
                    const resize = (modifiers & Qt.ShiftModifier) !== 0;
                    const horizontal = key === Qt.Key_Left || key === Qt.Key_Right;
                    const delta = (key === Qt.Key_Left || key === Qt.Key_Up ? -12 : 12) * hud.unit;
                    hud.gestureScale = hud.unit;
                    hud.place(hud.changeGeometry(hud.fittedBar(), resize ? (horizontal ? "e" : "s") : "move",
                                                 horizontal ? delta : 0, horizontal ? 0 : delta), resize);
                    if (resize)
                        hud.geometryCommitted(hud.preferredBarWidth, hud.preferredBarHeight);
                }
                Keys.onLeftPressed: event => arrow(event.key, event.modifiers)
                Keys.onRightPressed: event => arrow(event.key, event.modifiers)
                Keys.onUpPressed: event => arrow(event.key, event.modifiers)
                Keys.onDownPressed: event => arrow(event.key, event.modifiers)
                Keys.onPressed: event => {
                    if (event.key === Qt.Key_Menu ||
                        (event.key === Qt.Key_F10 && (event.modifiers & Qt.ShiftModifier))) {
                        if (modeMenu.opened)
                            modeMenu.close();
                        scaleMenu.open();
                        event.accepted = true;
                    }
                }
            }
            HudButton {
                id: keyboardControl
                width: 26 * hud.unit
                actionLabel: qsTr("Keyboard control")
                onClicked: hud.send("KeyboardControl", { intent: hud.keyboardFocused ? "leave" : "enter" })
                // The approved 24-unit, 1.65-stroke keyboard glyph at the shared 16-unit optical size.
                // The accessible name and tooltip stay textual on the button itself.
                Canvas {
                    anchors.centerIn: parent
                    width: 16 * hud.unit
                    height: width
                    property bool dark: hud.dark
                    Accessible.ignored: true
                    onDarkChanged: requestPaint()
                    onVisibleChanged: if (visible) requestPaint()
                    onWidthChanged: requestPaint()
                    onPaint: {
                        const ctx = getContext("2d");
                        ctx.clearRect(0, 0, width, height);
                        if (width <= 0)
                            return;
                        ctx.save();
                        ctx.scale(width / 24, width / 24);
                        ctx.strokeStyle = hud.ink;
                        ctx.lineWidth = 1.65;
                        ctx.lineCap = "round";
                        ctx.lineJoin = "round";
                        ctx.beginPath();
                        ctx.moveTo(4, 6);
                        ctx.lineTo(20, 6);
                        ctx.quadraticCurveTo(22, 6, 22, 8);
                        ctx.lineTo(22, 17);
                        ctx.quadraticCurveTo(22, 19, 20, 19);
                        ctx.lineTo(4, 19);
                        ctx.quadraticCurveTo(2, 19, 2, 17);
                        ctx.lineTo(2, 8);
                        ctx.quadraticCurveTo(2, 6, 4, 6);
                        ctx.moveTo(5, 10);
                        ctx.lineTo(6, 10);
                        ctx.moveTo(9, 10);
                        ctx.lineTo(10, 10);
                        ctx.moveTo(13, 10);
                        ctx.lineTo(14, 10);
                        ctx.moveTo(17, 10);
                        ctx.lineTo(18, 10);
                        ctx.moveTo(21, 10);
                        ctx.lineTo(22, 10);
                        ctx.moveTo(6, 14);
                        ctx.lineTo(7, 14);
                        ctx.moveTo(10, 14);
                        ctx.lineTo(17, 14);
                        ctx.stroke();
                        ctx.restore();
                    }
                }
            }
            HudButton {
                property var pressIntent: null
                text: hud.captureActive ? "■" : "●"
                width: 26 * hud.unit
                actionLabel: hud.captureActive ? qsTr("Stop") : qsTr("Record")
                labelColor: hud.captureActive
                    ? (hud.dark ? "#f2b8b5" : "#b3261e")
                    : (hud.dark ? "#f4cc75" : "#a9750b")
                enabled: hud.enabledControls && hud.intent !== null
                onPressed: pressIntent = hud.intent
                onCanceled: pressIntent = null
                onClicked: {
                    if (pressIntent)
                        hud.command(pressIntent.opcode, pressIntent.epoch, {});
                    pressIntent = null;
                }
            }
        }

        Item {
            id: meter
            anchors.left: left.right
            anchors.leftMargin: 4 * hud.unit
            anchors.right: tools.left
            anchors.rightMargin: 4 * hud.unit
            anchors.verticalCenter: parent.verticalCenter
            height: 26 * hud.unit
            clip: true
            visible: width > 0
            onWidthChanged: hud.report()

            Canvas {
                id: paint
                anchors.fill: parent
                Accessible.ignored: true
                readonly property var drawFrame: hud.frame
                readonly property var progress: hud.finishing ? hud.progress : null
                readonly property bool active: hud.captureActive
                readonly property bool dark: hud.dark
                onDrawFrameChanged: requestPaint()
                onProgressChanged: requestPaint()
                onActiveChanged: requestPaint()
                onDarkChanged: requestPaint()
                onAvailableChanged: if (available) requestPaint()
                onWidthChanged: requestPaint()
                onHeightChanged: requestPaint()
                onPaint: {
                    const ctx = getContext("2d");
                    ctx.clearRect(0, 0, width, height);
                    if (width <= 0 || height <= 0)
                        return;
                    if (progress) {
                        ctx.fillStyle = dark ? "#233954" : "#eaf1ff";
                        ctx.fillRect(0, 0, width, height);
                        const fraction = progress.fraction ?? 0;
                        const fill = width * fraction;
                        const top = progress.reason ? height - 6 * hud.unit : 0;
                        const simplified = progress.style === "simplified";
                        ctx.fillStyle = progress.replay ? (dark ? "#D0B7FF" : "#7750BC") : (dark ? "#3459b4" : "#a4c7ff");
                        ctx.fillRect(0, top, fill, height - top);
                        if (!simplified && fraction > 0 && fraction < 1) {
                            ctx.save();
                            ctx.beginPath();
                            ctx.rect(0, top, fill, height - top);
                            ctx.clip();
                            ctx.strokeStyle = progress.replay ? "rgba(255,255,255,0.16)" : (dark ? "#4165bc" : "#b9d4ff");
                            ctx.lineWidth = 3 * hud.unit;
                            ctx.beginPath();
                            const pitch = 9 * hud.unit;
                            const phase = (progress.stale === true ? 0 : (drawFrame?.stripePhase ?? 0)) * pitch;
                            for (let x = phase - pitch; x < fill + height; x += pitch) {
                                ctx.moveTo(x, 0);
                                ctx.lineTo(x - height, height);
                            }
                            ctx.stroke();
                            ctx.restore();
                        }
                    } else if (active) {
                        const gradient = ctx.createLinearGradient(0, 0, width, 0);
                        gradient.addColorStop(0, dark ? "#6542aa" : "#7750bc");
                        gradient.addColorStop(0.5, dark ? "#3459b4" : "#365ecd");
                        gradient.addColorStop(1, dark ? "#086fac" : "#067bc9");
                        ctx.fillStyle = gradient;
                        ctx.fillRect(0, 0, width, height);
                        const levels = drawFrame?.levels ?? [];
                        const pitch = width / levels.length;
                        ctx.strokeStyle = "white";
                        ctx.lineWidth = Math.min(2 * hud.unit, pitch * 0.75);
                        ctx.lineCap = "round";
                        ctx.beginPath();
                        for (let i = 0; i < levels.length; ++i) {
                            const x = (i + 0.5) * pitch;
                            const amplitude = height * (0.03 + 0.4 * levels[i]);
                            ctx.moveTo(x, height / 2 - amplitude);
                            ctx.lineTo(x, height / 2 + amplitude);
                        }
                        ctx.stroke();
                    }
                }
            }

            Rectangle {
                anchors.fill: parent
                visible: modeLabel.activeFocus
                color: "transparent"
                border.color: hud.accent
                border.width: Math.max(1, 3 * hud.unit)
                radius: 4 * hud.unit
            }

            Text {
                id: modeLabel
                anchors.fill: parent
                verticalAlignment: Text.AlignVCenter
                horizontalAlignment: Text.AlignHCenter
                elide: Text.ElideRight
                activeFocusOnTab: hud.keyboardFocused && hud.enabledControls && !hud.finishing
                font.pixelSize: Math.max(1, 11 * hud.unit)
                color: hud.captureActive ? "white" : hud.ink
                style: hud.captureActive ? Text.Outline : Text.Normal
                styleColor: "#25354e"
                text: hud.finishing ? hud.progress.title ?? qsTr("Transcribing")
                      : [hud.snapshot?.mode ?? "", hud.snapshot?.elapsedLabel ?? ""].filter(Boolean).join(" · ")
                Keys.onPressed: event => {
                    if (event.key !== Qt.Key_Return && event.key !== Qt.Key_Enter && event.key !== Qt.Key_Space)
                        return;
                    if (!hud.enabledControls || hud.finishing) {
                        event.accepted = true;
                        return;
                    }
                    hud.openModeMenu(true);
                    event.accepted = true;
                }
                Accessible.role: Accessible.Button
                Accessible.name: qsTr("Recording mode: %1").arg(hud.snapshot?.mode ?? "")
                Accessible.onPressAction: hud.openModeMenu(hud.keyboardFocused)
                TapHandler {
                    enabled: hud.enabledControls && !hud.finishing
                    acceptedButtons: Qt.LeftButton
                    onTapped: hud.openModeMenu(false)
                }
            }
            ProgressBar {
                anchors.fill: parent
                visible: hud.finishing && hud.progress.fraction != null
                value: hud.progress?.fraction ?? 0
                Accessible.name: qsTr("Transcription progress")
                background: Item {}
                contentItem: Item {}
            }
        }

        Row {
            id: tools
            anchors.right: parent.right
            anchors.rightMargin: 8 * hud.unit
            anchors.verticalCenter: parent.verticalCenter
            spacing: 4 * hud.unit
            HudButton {
                visible: hud.cancelVisible && !hud.narrow
                text: "🗑"; width: 26 * hud.unit
                actionLabel: qsTr("Cancel recording")
                destructive: true
                armedStyle: hud.snapshot?.cancelArmed === true
                labelColor: (destructive && hovered) || armedStyle
                    ? (hud.dark ? "#f2b8b5" : "#b3261e")
                    : hud.ink
                onClicked: hud.send("CancelRecording")
                onHoveredChanged: if (!hovered && hud.snapshot?.cancelArmed)
                    hud.send("CancelRecordingDisarm")
            }
            HudButton {
                visible: !hud.narrow; text: "≡"; width: 26 * hud.unit
                actionLabel: qsTr("Recents"); onClicked: hud.send("Recents")
            }
            HudButton {
                visible: !hud.narrow; text: "⚙"; width: 26 * hud.unit
                actionLabel: qsTr("Settings"); onClicked: hud.send("Settings")
            }
            HudButton {
                visible: !hud.narrow; text: "▣"; width: 26 * hud.unit
                actionLabel: qsTr("Show main window"); onClicked: hud.send("Restore")
            }
            HudButton {
                text: "×"; width: 26 * hud.unit
                actionLabel: qsTr("Hide controls — recording continues"); onClicked: hud.send("Hide")
            }
        }
    }

    Item {
        id: outputClip
        x: (hud.width - width) / 2
        y: hud.outputAbove ? 0 : hud.barTop + hud.paintedBarHeight
        width: hud.barWidth
        height: hud.outputHeight
        visible: hud.expanded && height > 0
        opacity: hud.reveal
        clip: true

        Column {
            id: extra
            width: parent.width - 20 * hud.unit
            x: 10 * hud.unit
            bottomPadding: 6 * hud.unit
            spacing: 3 * hud.unit

            component Line: Text {
                width: parent.width
                visible: text.length > 0
                font.pixelSize: Math.max(1, 12 * hud.unit)
                textFormat: Text.PlainText
                color: hud.ink
                wrapMode: Text.Wrap
                elide: Text.ElideRight
                maximumLineCount: 2
            }
            Line {
                text: {
                    if (!hud.finishing)
                        return "";
                    const eta = hud.progress.etaLabel ?? (hud.progress.stale === true
                        ? qsTr("Estimate unavailable") : qsTr("Time unavailable"));
                    const fraction = hud.progress.fraction;
                    if (fraction == null)
                        return eta;
                    const percent = fraction === 1 ? 100 : Math.min(99, Math.round(100 * fraction));
                    return `${percent}% · ${eta}`;
                }
            }
            Line { text: hud.finishing ? hud.progress.reason ?? "" : "" }
            Line { text: hud.snapshot?.caption ?? ""; font.pixelSize: Math.max(1, (hud.snapshot?.mode === "Lecture" ? 18 : 15) * hud.unit) }
            Line { text: hud.snapshot?.speaker ?? "" }
            Line {
                text: hud.snapshot?.status
                      ?? (hud.snapshot?.capture === "starting" ? qsTr("Starting…")
                          : hud.captureActive ? qsTr("Recording") : "")
            }
            Line { text: hud.snapshot?.warning ?? ""; color: hud.dark ? "#ffbf7a" : "#8a4b0b" }
            Row {
                visible: hud.narrow
                spacing: 4 * hud.unit
                HudButton {
                    visible: hud.cancelVisible
                    text: qsTr("Cancel"); actionLabel: qsTr("Cancel recording")
                    destructive: true
                    armedStyle: hud.snapshot?.cancelArmed === true
                    labelColor: (destructive && hovered) || armedStyle
                        ? (hud.dark ? "#f2b8b5" : "#b3261e")
                        : hud.ink
                    onClicked: hud.send("CancelRecording")
                    onHoveredChanged: if (!hovered && hud.snapshot?.cancelArmed)
                        hud.send("CancelRecordingDisarm")
                }
                HudButton { text: qsTr("Recents"); onClicked: hud.send("Recents") }
                HudButton { text: qsTr("Settings"); onClicked: hud.send("Settings") }
                HudButton { text: qsTr("Restore"); onClicked: hud.send("Restore") }
            }
        }
    }

    Menu {
        id: scaleMenu
        popupType: Popup.Item
        focus: hud.keyboardFocused
        x: grip.mapToItem(hud, 0, 0).x
        y: grip.mapToItem(hud, 0, grip.height).y
        onOpened: hud.report()
        onClosed: hud.report()
        MenuItem {
            text: qsTr("+ font size")
            enabled: hud.scaleFactor < 3
            onTriggered: hud.send("StepScale", { delta: 1 })
        }
        MenuItem {
            text: qsTr("- font size")
            enabled: hud.scaleFactor > 0.5
            onTriggered: hud.send("StepScale", { delta: -1 })
        }
    }

    Menu {
        id: modeMenu
        popupType: Popup.Item
        focus: hud.keyboardFocused
        x: meter.mapToItem(hud, 0, 0).x
        y: meter.mapToItem(hud, 0, meter.height).y
        onOpened: {
            if (scaleMenu.opened)
                scaleMenu.close();
            hud.report();
        }
        onClosed: {
            if (hud.modeMenuKeyboard && hud.keyboardFocused && hud.visible)
                modeLabel.forceActiveFocus(Qt.TabFocusReason);
            hud.modeMenuKeyboard = false;
            hud.report();
        }
        MenuItem {
            text: qsTr("Dictation")
            enabled: hud.modeBlocked("Dictation") === null
            onTriggered: hud.command("Mode", hud.snapshot.captureEpoch, { index: 0 })
        }
        MenuItem {
            text: qsTr("Notes")
            enabled: hud.modeBlocked("Notes") === null
            onTriggered: hud.command("Mode", hud.snapshot.captureEpoch, { index: 1 })
        }
        MenuItem {
            text: qsTr("Meeting")
            enabled: hud.modeBlocked("Meeting") === null
            onTriggered: hud.command("Mode", hud.snapshot.captureEpoch, { index: 2 })
        }
        MenuItem {
            text: hud.modeTitle("Lecture")
            enabled: hud.modeBlocked("Lecture") === null
            onTriggered: hud.command("Mode", hud.snapshot.captureEpoch, { index: 3 })
        }
        MenuItem {
            text: qsTr("Agentic")
            enabled: hud.modeBlocked("Agentic") === null
            onTriggered: hud.command("Mode", hud.snapshot.captureEpoch, { index: 4 })
        }
        MenuItem {
            text: hud.modeBlockReason
            visible: hud.modeBlockReason.length > 0
            enabled: false
        }
    }

    Timer {
        id: hoverDelay
        interval: 115
        onTriggered: hud.report()
    }

    // Keep this item mounted as the window changes size; the gesture stores work-area coordinates,
    // not coordinates that drift with the moving HUD. During a press Qt Quick retains the grab.
    MouseArea {
        id: gesture
        anchors.fill: parent
        acceptedButtons: Qt.LeftButton | Qt.RightButton
        hoverEnabled: true
        preventStealing: true
        property string action: ""
        property point origin
        property rect dotBounds
        property var originalBar: null
        property size originalPreferredSize
        property var dotIntent: null
        property double pressedAt: 0
        property real maxDistance: 0
        property bool heldDot: false
        property bool resized: false
        readonly property string edge: hud.edgeAt(mouseX, mouseY)
        cursorShape: {
            switch (edge) {
            case "n": case "s": return Qt.SizeVerCursor;
            case "e": case "w": return Qt.SizeHorCursor;
            case "nw": case "se": return Qt.SizeFDiagCursor;
            case "ne": case "sw": return Qt.SizeBDiagCursor;
            default: return hud.expanded ? Qt.ArrowCursor : Qt.OpenHandCursor;
            }
        }

        function reset() {
            action = "";
            dotIntent = null;
            heldDot = false;
            resized = false;
        }

        function cancelGesture() {
            if (resized) {
                hud.preferredBarWidth = originalPreferredSize.width;
                hud.preferredBarHeight = originalPreferredSize.height;
            }
            reset();
        }

        onEntered: {
            if (!hud.expanded)
                hoverDelay.restart();
            else
                hud.report();
        }
        onExited: {
            hoverDelay.stop();
            if (hud.snapshot?.cancelArmed)
                hud.send("CancelRecordingDisarm");
            hud.report();
        }
        onPressed: mouse => {
            const point = grip.mapFromItem(gesture, mouse.x, mouse.y);
            const onGrip = hud.enabledControls && grip.contains(point);
            if (mouse.button === Qt.RightButton) {
                mouse.accepted = onGrip;
                if (onGrip) {
                    if (modeMenu.opened)
                        modeMenu.close();
                    scaleMenu.popup();
                }
                return;
            }
            const resize = hud.edgeAt(mouse.x, mouse.y);
            action = !hud.expanded ? "dot" : resize || (onGrip ? "move" : "");
            if (!action) {
                mouse.accepted = false;
                return;
            }
            hoverDelay.stop();
            hud.gestureScale = hud.unit;
            origin = mapToItem(hud.workArea, mouse.x, mouse.y);
            originalBar = hud.fittedBar();
            originalPreferredSize = Qt.size(hud.preferredBarWidth, hud.preferredBarHeight);
            const dotOrigin = mapToItem(hud.workArea, 0, 0);
            dotBounds = Qt.rect(dotOrigin.x, dotOrigin.y, width, height);
            dotIntent = action === "dot" ? hud.intent : null;
            pressedAt = Date.now();
            maxDistance = 0;
            hud.report();
        }
        pressAndHoldInterval: 1000
        onPressAndHold: {
            if (action === "dot") {
                heldDot = true;
                hud.report();
            }
        }
        onPositionChanged: mouse => {
            if (!pressed || !action)
                return;
            const here = mapToItem(hud.workArea, mouse.x, mouse.y);
            const dx = here.x - origin.x;
            const dy = here.y - origin.y;
            maxDistance = Math.max(maxDistance, Math.hypot(dx, dy) / hud.gestureScale);
            if (maxDistance < 8 || (action === "dot" && !heldDot))
                return;
            const moving = action === "dot" || action === "move";
            hud.place(hud.changeGeometry(originalBar, moving ? "move" : action, dx, dy), !moving);
            resized = !moving;
        }
        onReleased: mouse => {
            if (action === "dot") {
                const here = mapToItem(hud.workArea, mouse.x, mouse.y);
                const inside = Math.hypot(here.x - dotBounds.x - dotBounds.width / 2,
                                          here.y - dotBounds.y - dotBounds.height / 2) < dotBounds.width / 2;
                const distance = Math.max(maxDistance, Math.hypot(here.x - origin.x, here.y - origin.y) / hud.gestureScale);
                const intent = HudState.dotRelease(dotIntent, Date.now() - pressedAt, distance, inside, heldDot);
                if (intent && hud.visible)
                    hud.command(intent.opcode, intent.epoch, {});
            }
            if (resized)
                hud.geometryCommitted(hud.preferredBarWidth, hud.preferredBarHeight);
            reset();
            hud.report();
        }
        onCanceled: {
            cancelGesture();
            hud.report();
        }
    }

    Connections {
        target: hud.workArea
        function onWidthChanged() { gesture.cancelGesture(); }
        function onHeightChanged() { gesture.cancelGesture(); }
    }
}
