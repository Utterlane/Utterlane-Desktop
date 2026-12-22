// SPDX-License-Identifier: Apache-2.0
export const IFACE = 'io.github.lrq3000.Utterlane.Hud1';
export const NAME = IFACE;
export const FIXTURE_NAME = 'io.github.lrq3000.Utterlane.HudPrototype';
export const PATH = '/io/github/lrq3000/Utterlane/Hud';
export const MAJOR = 1;
export const MINOR = 0;
export const MAX_COLUMNS = 192;
export const CAPABILITY = 'gnome-shell-hud';
export const FIXTURE_CAPABILITY = 'gnome-synthetic-fixture';
export const HOVER_DELAY_MS = 115;
export const HOLD_DELAY_MS = 1000;
export const SCALES = [50, 55, 60, 70, 80, 90, 100, 120, 150, 175, 200, 250, 300];

export const XML = `<node><interface name="${IFACE}">
  <method name="Open"><arg direction="in" type="u"/><arg direction="in" type="u"/><arg direction="in" type="as"/><arg direction="out" type="s"/><arg direction="out" type="a{sv}"/></method>
  <method name="Read"><arg direction="in" type="s"/><arg direction="in" type="t"/><arg direction="in" type="t"/><arg direction="out" type="a{sv}"/><arg direction="out" type="a{sv}"/></method>
  <method name="ReportView"><arg direction="in" type="s"/><arg direction="in" type="b"/><arg direction="in" type="u"/><arg direction="in" type="b"/><arg direction="in" type="b"/><arg direction="in" type="s"/><arg direction="in" type="t"/></method>
  <method name="Command"><arg direction="in" type="s"/><arg direction="in" type="t"/><arg direction="in" type="t"/><arg direction="in" type="s"/><arg direction="in" type="a{sv}"/><arg direction="out" type="s"/></method>
  <method name="Close"><arg direction="in" type="s"/></method>
  <signal name="Changed"><arg type="s"/></signal>
</interface></node>`;

export const STATE_TYPES = {
    instance: 's', revision: 't', epoch: 't', take: 't', generation: 't', mode: 's',
    visible: 'b', collapse: 'b', theme: 's', scale: 'u', capture: 's', status: 's',
    elapsed: 'u', caption: 's', speaker: 's', warning: 's', recognition: 's', progressKind: 's',
    fraction: 'd', eta: 'u', keyboardWanted: 'b', keyboardSerial: 't', cancelArmed: 'b', raise: 't',
    progressTitle: 's', progressReason: 's', replay: 'b', progressStyle: 's',
};
export const FRAME_TYPES = {
    generation: 't', sequence: 't', meterSequence: 't', levels: 'ad', reveal: 'd', stripePhase: 'd',
};
export const ARG_TYPES = {action: 's', step: 'i', serial: 't', index: 'i'};
export const LIVE_MODES = ['Dictation', 'Notes', 'Meeting', 'Lecture', 'Agentic'];
export const LECTURE_SWITCH_REASON = 'Stop recording first to switch to Lecture. Lecture uses computer playback audio and cannot switch live without cutting capture.';
export const LECTURE_CAPTURE_SWITCH_REASON = 'Stop this Lecture recording before changing capture mode.';
export function switchBlockReason(current, target, capturing) {
    if (!capturing)
        return null;
    if (current === 'Lecture')
        return LECTURE_CAPTURE_SWITCH_REASON;
    return target === 'Lecture' ? LECTURE_SWITCH_REASON : null;
}
export const isCounter = value => Number.isSafeInteger(value) && value >= 0;
const unit = value => Number.isFinite(value) && value >= 0 && value <= 1;
const text = (value, limit) => typeof value === 'string' && value.length <= limit;

export class Presentation {
    constructor() {
        this.clear();
    }

    clear() {
        this.state = null;
        this.frame = null;
        this.lastFrame = 0;
    }

    acceptState(next) {
        if (!text(next.instance, 64) || !next.instance ||
            ![next.revision, next.epoch, next.generation, next.elapsed, next.keyboardSerial].every(isCounter) ||
            (next.take !== undefined && !isCounter(next.take)) ||
            !['unavailable', 'idle', 'starting', 'recording', 'stop_tail'].includes(next.capture) ||
            !['unavailable', 'estimating', 'measured', 'finishing', 'stale'].includes(next.progressKind) ||
            !['light', 'dark'].includes(next.theme) || !SCALES.includes(next.scale) ||
            ![next.visible, next.collapse, next.keyboardWanted, next.cancelArmed ?? false].every(value => typeof value === 'boolean') ||
            (next.raise !== undefined && !isCounter(next.raise)) ||
            !text(next.mode, 32) || !text(next.status, 160) ||
            (next.recognition !== undefined && !text(next.recognition, 32)) ||
            (next.progressTitle !== undefined && !text(next.progressTitle, 32)) ||
            (next.progressReason !== undefined && !text(next.progressReason, 160)) ||
            (next.replay !== undefined && typeof next.replay !== 'boolean') ||
            (next.progressStyle !== undefined && !['barber_pole', 'simplified'].includes(next.progressStyle)) ||
            !['caption', 'speaker', 'warning'].every(key => next[key] === undefined || text(next[key], 512)) ||
            (next.fraction !== undefined && !unit(next.fraction)) ||
            (next.eta !== undefined && !isCounter(next.eta)))
            return false;
        const current = this.state;
        if (current && (next.instance !== current.instance || next.revision <= current.revision ||
            next.epoch < current.epoch || next.generation < current.generation ||
            next.keyboardSerial < current.keyboardSerial || (next.raise ?? 0) < (current.raise ?? 0)))
            return false;
        if (next.generation !== current?.generation || !next.visible)
            this.frame = null;
        this.state = next;
        return true;
    }

    acceptFrame(next) {
        if (!this.state?.visible || next.generation !== this.state.generation || !isCounter(next.sequence) ||
            next.sequence <= this.lastFrame || !isCounter(next.meterSequence) ||
            !Array.isArray(next.levels) || next.levels.length > MAX_COLUMNS || !next.levels.every(unit) ||
            !unit(next.reveal) || !unit(next.stripePhase))
            return false;
        this.lastFrame = next.sequence;
        this.frame = next;
        return true;
    }
}

export function scaleStep(scale, step) {
    const index = SCALES.indexOf(scale);
    return SCALES[Math.max(0, Math.min(SCALES.length - 1, index + step))];
}

export function dotRelease(elapsedMs, inside, moved) {
    return elapsedMs < HOLD_DELAY_MS && inside && !moved;
}

export function normalizeProfile(value) {
    if (value?.fixture === true && value.publisherSha256 === undefined)
        return {fixture: true};
    if (value?.fixture === undefined && typeof value?.publisherSha256 === 'string' &&
        /^[a-f0-9]{64}$/.test(value.publisherSha256))
        return {publisherSha256: value.publisherSha256};
    return null;
}

// All credential and digest inputs come from the local broker and /proc, never from Open.
export async function publisherTrusted(profile, owner, credentials, executableDigest, nameOwner) {
    if (!profile.publisherSha256 || !owner.startsWith(':'))
        return false;
    const app = await credentials(owner);
    const client = await credentials(null);
    if (!Number.isInteger(app.uid) || app.uid < 0 || app.uid !== client.uid ||
        !Number.isInteger(app.pid) || app.pid <= 0 ||
        await executableDigest(app.pid) !== profile.publisherSha256)
        return false;
    const current = await credentials(owner);
    return current.pid === app.pid && current.uid === app.uid && await nameOwner() === owner;
}

export function localUnixBus(address) {
    return typeof address === 'string' && !address.includes(';') &&
        (address.startsWith('unix:path=/') || address.startsWith('unix:abstract='));
}
