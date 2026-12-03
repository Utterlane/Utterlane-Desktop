// SPDX-License-Identifier: Apache-2.0
export const NAME = 'io.github.lrq3000.Utterlane.HudPrototype';
export const IFACE = 'io.github.lrq3000.Utterlane.Hud1';
export const PATH = '/io/github/lrq3000/Utterlane/Hud';
export const MAJOR = 1;
export const MINOR = 0;
export const MAX_COLUMNS = 192;
export const CAPABILITY = 'gnome-synthetic-fixture';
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
    elapsed: 'u', caption: 's', speaker: 's', warning: 's', progressKind: 's',
    fraction: 'd', eta: 'u', keyboardWanted: 'b', keyboardSerial: 't',
};
export const FRAME_TYPES = {
    generation: 't', sequence: 't', meterSequence: 't', levels: 'ad', reveal: 'd', stripePhase: 'd',
};
export const ARG_TYPES = {action: 's', step: 'i', serial: 't'};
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
            !['unavailable', 'estimating', 'measured', 'finishing'].includes(next.progressKind) ||
            !['light', 'dark'].includes(next.theme) || !SCALES.includes(next.scale) ||
            ![next.visible, next.collapse, next.keyboardWanted].every(value => typeof value === 'boolean') ||
            !text(next.mode, 32) || !text(next.status, 160) ||
            !['caption', 'speaker', 'warning'].every(key => next[key] === undefined || text(next[key], 512)) ||
            (next.fraction !== undefined && !unit(next.fraction)) ||
            (next.eta !== undefined && !isCounter(next.eta)))
            return false;
        const current = this.state;
        if (current && (next.instance !== current.instance || next.revision <= current.revision ||
            next.epoch < current.epoch || next.generation < current.generation ||
            next.keyboardSerial < current.keyboardSerial))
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
    return elapsedMs < 1000 && inside && !moved;
}

export function localUnixBus(address) {
    return typeof address === 'string' && !address.includes(';') &&
        (address.startsWith('unix:path=/') || address.startsWith('unix:abstract='));
}
