// SPDX-License-Identifier: Apache-2.0
import {MAX_COLUMNS, isCounter, scaleStep} from './utterlane-hud@utterlane.github.io/protocol.js';

export const OPEN_CONFIRM_MS = 3000;

export class FixturePeer {
    constructor(sender, session, openedAt, revision = 0) {
        this.sender = sender;
        this.session = session;
        this.revision = revision;
        this.sequence = 0;
        this.pending = false;
        this.expiresAt = openedAt + OPEN_CONFIRM_MS;
        this.confirmed = false;
    }

    accepts(sender, token, at) {
        return this.sender === sender && this.session === token && (this.confirmed || at < this.expiresAt);
    }

    confirm() {
        this.confirmed = true;
    }
}

// Synthetic authority for the probe. Its scripted samples and easing are not the hud-core clock or a performance oracle.
export class FixtureState {
    constructor(instance = 'fixture', theme = 'light', mode = 'Dictation') {
        this.state = {
            instance, revision: 1, epoch: 1, generation: 1, mode, theme, scale: 100,
            visible: true, collapse: true, capture: 'idle', status: 'Synthetic fixture · Ready',
            elapsed: 0, progressKind: 'unavailable', progressStyle: 'barber_pole',
            keyboardWanted: false, keyboardSerial: 0,
        };
        this.resetView();
        this.frameSequence = 0;
        this.meterSequence = 0;
        this.reveal = 0;
        this.lastFrameAt = -Infinity;
    }

    resetView() {
        this.view = {mapped: false, width: 0, hover: false, hold: false, keyboard: 'inactive', serial: 0};
        this.highestRequest = 0;
        this.replies = new Map();
        this.frame = null;
        if (this.state.keyboardWanted)
            this.update({keyboardWanted: false, keyboardSerial: this.state.keyboardSerial + 1});
    }

    update(fields) {
        this.state = {...this.state, ...fields, revision: this.state.revision + 1};
    }

    report(view) {
        if (!Number.isInteger(view.width) || view.width < 0 || view.width > 4096 ||
            !['inactive', 'pending', 'focused', 'unavailable'].includes(view.keyboard) ||
            view.serial !== this.state.keyboardSerial ||
            (view.keyboard === 'focused' && !(view.mapped && this.state.keyboardWanted)))
            return false;
        this.view = view;
        if (!view.mapped)
            this.frame = null;
        return true;
    }

    read(revision, sequence) {
        return {
            state: this.state.revision > revision ? this.state : null,
            frame: this.frame?.sequence > sequence ? this.frame : null,
        };
    }

    command(id, epoch, opcode, args, now) {
        if (this.replies.has(id))
            return this.replies.get(id);
        if (!isCounter(id) || id <= this.highestRequest)
            return 'stale';
        this.highestRequest = id;
        const leave = opcode === 'KeyboardControl' && args.action === 'leave';
        // A release applies to a focus request, which can outlive a capture transition.
        const current = leave ? args.serial === this.state.keyboardSerial : epoch === this.state.epoch;
        const result = current ? this.dispatch(opcode, args, now) : 'stale';
        this.replies.set(id, result);
        if (this.replies.size > 64)
            this.replies.delete(this.replies.keys().next().value);
        return result;
    }

    dispatch(opcode, args, now) {
        const state = this.state;
        if (opcode === 'Record' && state.capture === 'idle') {
            this.started = now;
            this.tailEnds = null;
            this.finalizing = null;
            this.meterSequence = 0;
            this.frame = null;
            this.update({
                capture: 'recording', epoch: state.epoch + 1, generation: state.generation + 1,
                take: state.epoch + 1, elapsed: 0, status: 'Synthetic fixture · Recording',
                caption: undefined, fraction: undefined, eta: undefined, progressKind: 'unavailable',
            });
        } else if (opcode === 'Stop' && state.capture === 'recording') {
            this.tailEnds = now + 500;
            this.update({capture: 'stop_tail', status: 'Synthetic fixture · Recording last audio'});
        } else if (opcode === 'Stop' && state.capture === 'stop_tail') {
            return 'accepted';
        } else if (opcode === 'Hide') {
            this.frame = null;
            this.update({visible: false, keyboardWanted: false, keyboardSerial: state.keyboardSerial + 1});
        } else if (opcode === 'StepScale' && [-1, 1].includes(args.step)) {
            this.update({scale: scaleStep(state.scale, args.step)});
        } else if (opcode === 'KeyboardControl' && ['enter', 'leave'].includes(args.action) &&
            (args.action === 'leave' || (state.visible && this.view.mapped))) {
            this.update({keyboardWanted: args.action === 'enter', keyboardSerial: state.keyboardSerial + 1});
        } else {
            // The synthetic publisher has no real workspace, settings or History.
            return 'unavailable';
        }
        return 'accepted';
    }

    advance(now) {
        let state = this.state;
        if (state.capture === 'stop_tail' && now >= this.tailEnds) {
            this.finalizing = this.tailEnds;
            this.update({
                capture: 'idle', epoch: state.epoch + 1, take: undefined, fraction: 0.25, eta: 3,
                progressKind: 'measured', status: 'Synthetic fixture · Transcribing',
            });
        }
        state = this.state;
        const recording = state.capture === 'recording' || state.capture === 'stop_tail';
        if (recording) {
            const elapsed = Math.floor((now - this.started) / 1000);
            if (elapsed !== state.elapsed)
                this.update({elapsed, caption: elapsed % 2 ? 'Synthetic caption: one two three.' : 'Synthetic caption: four five six.'});
        } else if (this.finalizing !== null && this.finalizing !== undefined) {
            const age = now - this.finalizing;
            // The chosen fixture pass loses its reusable prefix after 600 ms.
            const fraction = age < 600 ? 0.25 : Math.min(1, Math.floor((age - 600) / 200) / 12);
            if (age >= 3600) {
                this.finalizing = null;
                this.update({
                    status: 'Synthetic fixture · Result ready', progressKind: 'unavailable',
                    fraction: undefined, eta: undefined,
                });
            } else if (fraction !== this.state.fraction) {
                this.update({
                    fraction, progressKind: fraction === 1 ? 'finishing' : 'measured',
                    eta: fraction === 1 ? undefined : Math.ceil((3600 - age) / 1000),
                });
            }
        }
        this.advanceFrame(now, recording);
    }

    advanceFrame(now, recording) {
        if (!this.state.visible || !this.view.mapped || now - this.lastFrameAt < 1000 / 60)
            return;
        const finishing = this.state.progressKind !== 'unavailable';
        const expanded = !this.state.collapse || recording || finishing || this.view.hover ||
            this.view.hold || this.state.keyboardWanted;
        const reveal = Math.max(0, Math.min(1, this.reveal + (expanded ? 0.125 : -0.125)));
        const stripes = this.state.progressStyle !== 'simplified'
            && this.state.progressKind !== 'stale'
            && (this.state.fraction ?? 0) > 0 && (this.state.fraction ?? 0) < 1;
        if (!recording && !stripes && this.frame && reveal === this.reveal)
            return;

        const age = recording ? now - this.started : 0;
        // Script one late 100 ms batch. Render-ready columns are generated only on this fixture side.
        const batchClock = age >= 400 && age < 480 ? 399 : age;
        const newest = Math.floor(batchClock / 100) * 4;
        const count = recording ? Math.min(MAX_COLUMNS, Math.floor(this.view.width / 3)) : 0;
        const phase = Math.min(age / 25, newest);
        const levels = Array.from({length: count}, (_, i) => 0.12 + 0.82 * Math.abs(Math.sin(i * 0.43 + phase * 0.19)));
        this.lastFrameAt = now;
        this.reveal = reveal;
        this.meterSequence = Math.max(this.meterSequence, newest);
        this.frame = {
            generation: this.state.generation, sequence: ++this.frameSequence, meterSequence: this.meterSequence,
            levels, reveal, stripePhase: stripes ? (now % 240) / 240 : 0,
        };
    }
}
