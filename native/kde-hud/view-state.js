// SPDX-License-Identifier: Apache-2.0
// The Qt bridge decodes exact D-Bus types first; these guards protect presentation ordering.
function emptyView() {
    return { snapshot: null, frame: null, frameSequence: "0" };
}

function isCounter(value) {
    return typeof value === "string" && /^(0|[1-9][0-9]{0,19})$/.test(value)
        && (value.length < 20 || value <= "18446744073709551615");
}

function newer(value, previous) {
    return isCounter(value)
        && (value.length > previous.length || (value.length === previous.length && value > previous));
}

function fraction(value) {
    return Number.isFinite(value) && value >= 0 && value <= 1;
}

function applyRead(view, snapshot, frame) {
    let current = view.snapshot;
    let painted = view.frame;
    let sequence = view.frameSequence;
    if (snapshot && newer(snapshot.revision, current ? current.revision : "0")) {
        if (!current || current.generation !== snapshot.generation || !snapshot.visible)
            painted = null;
        current = snapshot;
    }

    if (frame && current && frame.generation === current.generation
        && newer(frame.sequence, sequence) && fraction(frame.reveal) && fraction(frame.stripePhase)) {
        // Qt can expose a QVariantList as a sequence, rather than a JavaScript Array.
        const samples = frame.levels;
        const count = samples && typeof samples === "object" ? samples.length : -1;
        if (Number.isInteger(count) && count >= 0 && count <= 512) {
            const levels = Array.from(samples);
            if (levels.length === count && levels.every(fraction)) {
                sequence = frame.sequence;
                if (current.visible) {
                    painted = { generation: frame.generation, sequence, meterSequence: frame.meterSequence,
                                levels, reveal: frame.reveal, stripePhase: frame.stripePhase };
                }
            }
        }
    }
    return { snapshot: current, frame: painted, frameSequence: sequence };
}

function switchBlockReason(current, target, capturing) {
    if (!capturing)
        return null;
    if (current === "Lecture")
        return "Stop this Lecture recording before changing capture mode.";
    if (target === "Lecture")
        return "Stop recording first to switch to Lecture. Lecture uses computer playback audio and cannot switch live without cutting capture.";
    return null;
}

function captureIntent(snapshot) {
    if (!snapshot || !snapshot.visible || !isCounter(snapshot.captureEpoch))
        return null;
    if (snapshot.capture === "idle")
        return { opcode: "Record", epoch: snapshot.captureEpoch };
    if (snapshot.capture === "recording" || snapshot.capture === "stop_tail")
        return { opcode: "Stop", epoch: snapshot.captureEpoch };
    return null;
}

function dotRelease(intent, heldMs, maxDistance, inside, revealed) {
    if (intent && intent.opcode === "Record" && heldMs < 1000 && maxDistance < 8 && inside && !revealed)
        return intent;
    return null;
}

function clamp(value, lower, upper) {
    return Math.max(lower, Math.min(upper, value));
}

function resizeBar(bar, bounds, edge, dx, dy, minWidth, minHeight) {
    // The press records fitted bounds. Changing output invalidates the press rather than shifting its origin.
    let left = bar.x;
    let top = bar.y;
    let right = left + bar.width;
    let bottom = top + bar.height;
    if (edge.includes("w"))
        left = clamp(left + dx, bounds.x, right - minWidth);
    if (edge.includes("e"))
        right = clamp(right + dx, left + minWidth, bounds.x + bounds.width);
    if (edge.includes("n"))
        top = clamp(top + dy, bounds.y, bottom - minHeight);
    if (edge.includes("s"))
        bottom = clamp(bottom + dy, top + minHeight, bounds.y + bounds.height);
    return { x: left, y: top, width: right - left, height: bottom - top };
}

// Qt Quick imports the functions above directly; Node exercises the same file without Qt.
if (typeof module !== "undefined")
    module.exports = { emptyView, applyRead, captureIntent, dotRelease, clamp, resizeBar, switchBlockReason };
