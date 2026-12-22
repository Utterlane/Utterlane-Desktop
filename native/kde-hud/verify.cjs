// SPDX-License-Identifier: Apache-2.0
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { resolve } = require("node:path");
const { test } = require("node:test");
const hud = require("./view-state.js");

const idle = { revision: "9007199254740992", generation: "7", captureEpoch: "12",
    capture: "idle", visible: true };
const recording = { revision: "9007199254740993", generation: "8", captureEpoch: "13",
    capture: "recording", visible: true };
const frame = { generation: "7", sequence: "10", meterSequence: "80", levels: [0.2, 0.6],
    reveal: 0.5, stripePhase: 0.25 };

test("a replacement snapshot clears the old frame before accepting matching frames", () => {
    const state = hud.applyRead(hud.emptyView(), idle, frame);
    assert.equal(state.frame.sequence, "10");
    const next = hud.applyRead(state, recording, { ...frame, sequence: "11" });
    assert.equal(next.snapshot.capture, "recording");
    assert.equal(next.frame, null);
    assert.equal(hud.applyRead(next, null, { ...frame, generation: "8", sequence: "12" })
        .frame.sequence, "12");
});

test("out-of-order and hidden replies do not resurrect old presentation", () => {
    const state = hud.applyRead(hud.emptyView(), recording, { ...frame, generation: "8" });
    const delayed = hud.applyRead(state, idle, { ...frame, generation: "8", sequence: "9" });
    assert.equal(delayed.snapshot.revision, "9007199254740993");
    assert.equal(delayed.frame.sequence, "10");
    const hidden = hud.applyRead(delayed, { ...recording, revision: "9007199254740994",
        visible: false }, { ...frame, generation: "8", sequence: "11" });
    assert.equal(hidden.frame, null);
    const reopened = hud.applyRead(hidden, { ...recording, revision: "9007199254740995" }, null);
    assert.equal(hud.applyRead(reopened, null, { ...frame, generation: "8" }).frame, null);
    assert.deepEqual(hud.emptyView(), { snapshot: null, frame: null, frameSequence: "0" });
});

test("invalid frames cannot paint and valid normalized values survive unchanged", () => {
    const state = hud.applyRead(hud.emptyView(), idle, null);
    assert.equal(hud.applyRead(state, null, { ...frame, levels: [NaN] }).frame, null);
    assert.equal(hud.applyRead(state, null, { ...frame, reveal: 1.1 }).frame, null);
    assert.equal(hud.applyRead(state, null, { ...frame, levels: Array(513).fill(0) }).frame, null);
    assert.deepEqual(hud.applyRead(state, null, frame).frame.levels, [0.2, 0.6]);
});

test("the Qt sequence shape is normalized before painting", () => {
    const state = hud.applyRead(hud.emptyView(), idle, null);
    const levels = { 0: 0.2, 1: 0.6, length: 2 };
    assert.deepEqual(hud.applyRead(state, null, { ...frame, levels }).frame.levels, [0.2, 0.6]);
    assert.equal(hud.applyRead(state, null, { ...frame, levels: { length: 513 } }).frame, null);
});

test("presses have a fixed intent and an epoch even across Stop tail", () => {
    assert.deepEqual(hud.captureIntent(idle), { opcode: "Record", epoch: "12" });
    assert.deepEqual(hud.captureIntent(recording), { opcode: "Stop", epoch: "13" });
    assert.deepEqual(hud.captureIntent({ ...recording, capture: "stop_tail" }),
        { opcode: "Stop", epoch: "13" });
    assert.equal(hud.captureIntent({ ...recording, capture: "unavailable" }), null);
    assert.equal(hud.captureIntent({ ...idle, visible: false }), null);
});

test("only an in-bounds short release can dispatch the original idle-dot press", () => {
    const press = hud.captureIntent(idle);
    assert.equal(hud.dotRelease(press, 999, 7, true, false), press);
    assert.equal(hud.dotRelease(press, 1000, 0, true, false), null);
    assert.equal(hud.dotRelease(press, 10, 8, true, false), null);
    assert.equal(hud.dotRelease(press, 10, 0, false, false), null);
    assert.equal(hud.dotRelease(press, 10, 0, true, true), null);
    assert.equal(hud.dotRelease(hud.captureIntent(recording), 10, 0, true, false), null);
});

test("live mode policy keeps non-Lecture modes switchable and blocks Lecture during capture", () => {
    assert.equal(hud.switchBlockReason("Meeting", "Notes", true), null);
    assert.match(hud.switchBlockReason("Meeting", "Lecture", true), /Stop recording first/);
    assert.match(hud.switchBlockReason("Meeting", "Lecture", true), /computer playback/);
    assert.equal(hud.switchBlockReason("Meeting", "Lecture", false), null);
    assert.match(hud.switchBlockReason("Lecture", "Dictation", true), /Stop this Lecture recording/);
});

test("all eight handles hold their opposite edges inside a negative-origin work area", () => {
    const bar = { x: -340, y: 30, width: 280, height: 50 };
    const bounds = { x: -400, y: 0, width: 400, height: 120 };
    const expected = {
        n: [-340, 40, 280, 40], ne: [-340, 40, 295, 40], e: [-340, 30, 295, 50],
        se: [-340, 30, 295, 65], s: [-340, 30, 280, 65], sw: [-325, 30, 265, 65],
        w: [-325, 30, 265, 50], nw: [-325, 40, 265, 40],
    };
    for (const [edge, box] of Object.entries(expected)) {
        assert.deepEqual(hud.resizeBar(bar, bounds, edge, 15, 15, 260, 40),
            { x: box[0], y: box[1], width: box[2], height: box[3] }, edge);
    }
    assert.deepEqual(hud.resizeBar(bar, bounds, "se", 500, 500, 260, 40),
        { x: -340, y: 30, width: 340, height: 90 });
});

test("the wire and QML admit the explicit stale estimate state and stop its stripe phase", () => {
    const wire = readFileSync(resolve(__dirname, "wire.h"), "utf8");
    const qml = readFileSync(resolve(__dirname, "HudView.qml"), "utf8");
    assert.ok(wire.includes('"unavailable", "estimating", "measured", "finishing", "stale"'));
    assert.ok(wire.includes('QObject::tr("Estimate unavailable")'));
    assert.ok(wire.includes('} else if (kind == "stale") {'));
    assert.ok(wire.includes('if (map.contains("fraction"))\n                bar.insert("fraction", progress);\n            bar.insert("stale", true);'));
    assert.ok(wire.indexOf('} else if (kind == "stale") {') > wire.indexOf('if (kind == "finishing") {'));
    assert.ok(qml.includes("progress.stale"));
    assert.ok(qml.includes('qsTr("Estimate unavailable")'));
});

test("the HUD mode control is keyboard reachable and Cancel follows hover and armed styling", () => {
    const qml = readFileSync(resolve(__dirname, "HudView.qml"), "utf8");
    const fixture = readFileSync(resolve(__dirname, "fixture-peer.cpp"), "utf8");
    assert.ok(qml.includes("activeFocusOnTab: hud.keyboardFocused && hud.enabledControls && !hud.finishing"));
    assert.ok(qml.includes("Keys.onPressed: event => {"));
    assert.ok(qml.includes("hud.openModeMenu(true)"));
    assert.ok(qml.includes("modeLabel.forceActiveFocus(Qt.TabFocusReason)"));
    assert.ok(qml.includes("labelColor: (destructive && hovered) || armedStyle"));
    assert.ok(fixture.includes('stage == "stop_tail"'), "the KDE fixture accepts Cancel during the stop tail");
});

test("progress style defaults to Barber pole and Simplified skips stripes", () => {
    const wire = readFileSync(resolve(__dirname, "wire.h"), "utf8");
    const qml = readFileSync(resolve(__dirname, "HudView.qml"), "utf8");
    assert.ok(wire.includes('QStringLiteral("barber_pole")'));
    assert.ok(wire.includes('progressStyle != "simplified"'));
    assert.ok(wire.includes('bar.insert("style", progressStyle)'));
    assert.ok(qml.includes('progress.style === "simplified"'));
    assert.ok(qml.includes("if (!simplified && fraction > 0 && fraction < 1)"));
});
