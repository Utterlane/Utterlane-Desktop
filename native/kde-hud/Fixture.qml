// SPDX-License-Identifier: Apache-2.0
import QtQuick
import QtQuick.Controls
import "view-state.js" as HudState

ApplicationWindow {
    id: fixture
    title: "Utterlane W7 — synthetic QML rehearsal"
    width: 900
    height: 560
    visible: true

    readonly property var cases: [
        { name: "Idle dot", capture: "idle", mode: "Dictation" },
        { name: "Loading during capture", take: "1", mode: "Dictation", capture: "recording",
          status: "Recording · Loading speech model", elapsedLabel: "3s", levels: [0.2, 0.3, 0.28, 0.58, 0.35, 0.15] },
        { name: "Current caption", take: "1", mode: "Dictation", capture: "recording",
          caption: "Synthetic preview: the final word matters.", elapsedLabel: "30s",
          levels: [0.05, 0.18, 0.32, 0.54, 0.72, 0.48, 0.16, 0.22, 0.65, 0.23, 0.61, 0.13] },
        { name: "Stop tail", take: "1", mode: "Dictation", capture: "stop_tail",
          caption: "Synthetic preview: the final word matters.", elapsedLabel: "31s", levels: [0.32, 0.54, 0.12, 0.05] },
        { name: "Unknown progress", take: "1", mode: "Dictation", capture: "idle",
          caption: "Synthetic preview: the final word matters.", progress: { etaState: "unavailable", etaLabel: "Time unavailable" } },
        { name: "Measured progress", take: "1", mode: "Dictation", capture: "idle",
          caption: "Synthetic preview: the final word matters.", progress: { fraction: 0.47, etaSeconds: 8, etaLabel: "≈ 8s left" } },
        { name: "Stale estimate", take: "1", mode: "Dictation", capture: "idle",
          caption: "Synthetic preview: the final word matters.", progress: { fraction: 0.47, stale: true, etaState: "stale", etaLabel: "Estimate unavailable" } },
        { name: "Full-source reset", take: "1", mode: "Dictation", capture: "idle",
          caption: "Synthetic preview: the final word matters.", progress: { fraction: 0, etaState: "estimating", etaLabel: "Estimating…" } },
        { name: "Full progress", take: "1", mode: "Dictation", capture: "idle",
          caption: "Synthetic result: the final word matters.", progress: { fraction: 1, etaState: "finishing", etaLabel: "Finishing…" } },
        { name: "New take replaces finishing", take: "2", mode: "Lecture", capture: "recording",
          caption: "Synthetic lecture caption. Earlier processing cannot replace this new presentation.",
          speaker: "Synthetic speaker excerpt", warning: "Synthetic low-input warning", elapsedLabel: "1min 30s",
          levels: [0.68, 0.5, 0.15, 0.14, 0.39, 0.61, 0.42, 0.17, 0.83, 0.43] },
        { name: "New take Stop tail", take: "2", mode: "Lecture", capture: "stop_tail",
          caption: "Synthetic lecture caption.", elapsedLabel: "1min 31s", levels: [0.32, 0.19, 0.11, 0.05] }
    ]

    readonly property var scales: [50, 55, 60, 70, 80, 90, 100, 120, 150, 175, 200, 250, 300]
    property int step: 0
    property int revision: 0
    property int sequence: 0
    property int epoch: 1
    property int generation: 1
    property int instance: 1
    property int scaleIndex: 6
    property bool darkTheme: false
    property bool enabledComponent: true
    property bool wantedVisible: true
    property bool fixtureKeyboard: false
    property bool collapseIdle: true
    property real reveal: 0
    property real stripePhase: 0
    property string lastAction: "Ready · no app, native focus or IPC connected"
    property var preview: HudState.emptyView()
    property var sizes: ({})

    function publish() {
        if (!enabledComponent)
            return;
        const row = cases[step];
        const snapshot = Object.assign({}, row, {
            instance: String(instance), revision: String(++revision), generation: String(generation),
            captureEpoch: String(epoch), visible: wantedVisible, collapseIdle: collapseIdle,
            theme: darkTheme ? "dark" : "light", scalePercent: scales[scaleIndex],
            keyboardDesired: fixtureKeyboard, keyboardSerial: "0", recognition: row.progress ? "transcribing" : "fixture"
        });
        preview = HudState.applyRead(preview, snapshot, null);
        publishFrame();
    }

    function publishFrame() {
        if (!enabledComponent || !wantedVisible)
            return;
        const next = ++sequence;
        preview = HudState.applyRead(preview, null, {
            generation: String(generation), sequence: String(next), meterSequence: String(next * 4),
            levels: cases[step].levels ?? [], reveal: reveal, stripePhase: stripePhase
        });
    }

    function selectStep(index) {
        if (index === step)
            return;
        const old = cases[step];
        const next = cases[index];
        step = index;
        if (old.take !== next.take || old.capture !== next.capture)
            ++epoch;
        if (old.take !== next.take)
            ++generation;
        reveal = index === 0 && collapseIdle && !fixtureKeyboard ? 0 : 1;
        const size = sizes[next.mode];
        hud.preferredBarWidth = size?.width ?? (next.mode === "Lecture" ? 540 : 400);
        hud.preferredBarHeight = size?.height ?? 40;
        publish();
    }

    function reconnect(enable) {
        fixtureKeyboard = false;
        enabledComponent = enable;
        wantedVisible = enable;
        preview = HudState.emptyView();
        revision = 0;
        sequence = 0;
        ++instance;
        ++generation;
        lastAction = enable ? "Fresh fixture session" : "Floating controls unavailable · workspace remains open";
        if (enable)
            publish();
    }

    function setHudVisible(show) {
        fixtureKeyboard = false;
        wantedVisible = show;
        ++generation;
        publish();
    }

    function command(opcode, pressedEpoch, args) {
        if (!enabledComponent || !wantedVisible || pressedEpoch !== String(epoch)) {
            lastAction = opcode + " · stale or unavailable";
            return;
        }
        lastAction = opcode + " · fixture dispatch";
        switch (opcode) {
        case "Record": selectStep(step >= 4 ? 8 : 1); break;
        case "Stop":
            if (cases[step].capture === "recording")
                selectStep(cases[step].take === "2" ? 9 : 3);
            break;
        case "KeyboardControl":
            fixtureKeyboard = args.intent === "enter";
            if (fixtureKeyboard)
                reveal = 1;
            publish();
            break;
        case "Hide": setHudVisible(false); break;
        case "StepScale":
            scaleIndex = HudState.clamp(scaleIndex + args.delta, 0, scales.length - 1);
            publish();
            break;
        case "Recents":
        case "Settings":
        case "Restore":
            fixtureKeyboard = false;
            publish();
            break;
        }
    }

    Component.onCompleted: publish()

    Flow {
        id: controls
        anchors { top: parent.top; left: parent.left; right: parent.right; margins: 8 }
        spacing: 6
        Button { text: "Next state"; onClicked: fixture.selectStep((fixture.step + 1) % fixture.cases.length) }
        Button { text: "Theme"; onClicked: { fixture.darkTheme = !fixture.darkTheme; fixture.publish(); } }
        Button {
            text: fixture.collapseIdle ? "Collapse on" : "Collapse off"
            onClicked: {
                fixture.collapseIdle = !fixture.collapseIdle;
                if (fixture.step === 0)
                    fixture.reveal = !fixture.collapseIdle || fixture.fixtureKeyboard ? 1 : 0;
                fixture.publish();
            }
        }
        Button {
            text: "Scale " + fixture.scales[fixture.scaleIndex] + "%"
            onClicked: { fixture.scaleIndex = (fixture.scaleIndex + 1) % fixture.scales.length; fixture.publish(); }
        }
        Button {
            text: fixture.enabledComponent ? "Disable" : "Enable"
            onClicked: fixture.reconnect(!fixture.enabledComponent)
        }
        Button { text: "Reload"; enabled: fixture.enabledComponent; onClicked: fixture.reconnect(true) }
        Button {
            text: "Show HUD"
            enabled: fixture.enabledComponent && !fixture.wantedVisible
            onClicked: fixture.setHudVisible(true)
        }
        Button {
            text: "Frame step"
            onClicked: {
                if (fixture.step === 0 && fixture.collapseIdle && !fixture.fixtureKeyboard)
                    fixture.reveal = fixture.reveal >= 1 ? 0 : Math.min(1, fixture.reveal + 0.25);
                fixture.stripePhase = (fixture.stripePhase + 0.25) % 1;
                fixture.publishFrame();
            }
        }
    }

    Label {
        id: observation
        anchors { top: controls.bottom; left: parent.left; right: parent.right; margins: 8 }
        text: fixture.cases[fixture.step].name + " · " + fixture.lastAction
        wrapMode: Text.Wrap
    }

    Rectangle {
        id: canvas
        anchors { top: observation.bottom; left: parent.left; right: parent.right; bottom: parent.bottom; margins: 8 }
        color: fixture.darkTheme ? "#0e1727" : "#f1f5fb"
        clip: true
        HudView {
            id: hud
            workArea: canvas
            snapshot: fixture.preview.snapshot
            frame: fixture.preview.frame
            keyboardFocused: fixture.fixtureKeyboard && visible
            onCommand: (opcode, epoch, args) => fixture.command(opcode, epoch, args)
            onViewChanged: (meterWidth, hovered, gestureHold) => {
                if (!visible || !hovered && !gestureHold || fixture.reveal !== 0)
                    return;
                fixture.reveal = 1;
                fixture.publishFrame();
            }
            onGeometryCommitted: (logicalWidth, logicalHeight) => {
                fixture.sizes[fixture.cases[fixture.step].mode] = { width: logicalWidth, height: logicalHeight };
            }
        }
        Label {
            anchors { bottom: parent.bottom; left: parent.left; margins: 8 }
            color: fixture.darkTheme ? "#e9effc" : "#15263f"
            text: "Local layout rehearsal · Keyboard control is simulated · no speech input"
        }
    }
}
