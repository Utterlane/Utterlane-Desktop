// SPDX-License-Identifier: Apache-2.0
import Clutter from 'gi://Clutter';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import St from 'gi://St';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {dotRelease, HOLD_DELAY_MS, HOVER_DELAY_MS, LIVE_MODES, switchBlockReason} from './protocol.js';

const dotSize = 44;
const edgeWidth = 6;
const placementSampleMs = 16;
const placementControls = {x: 8, y: 7, placeWidth: 54, cancelWidth: 62, height: 26};
const arrows = new Map([
    [Clutter.KEY_Left, [-12, 0]], [Clutter.KEY_Right, [12, 0]],
    [Clutter.KEY_Up, [0, -12]], [Clutter.KEY_Down, [0, 12]],
]);
const clamp = (n, low, high) => Math.min(high, Math.max(low, n));
const clock = () => GLib.get_monotonic_time() / 1000;
const live = state => ['recording', 'stop_tail'].includes(state.capture);
const hasTake = state => ['starting', 'recording', 'stop_tail'].includes(state.capture);
const within = (box, x, y) => x >= box.x && x <= box.x + box.w && y >= box.y && y <= box.y + box.h;

// St emits the same clicked button number for pointer and keyboard activation. Its
// input-driven click is synchronous; direct activation has no current Clutter event.
function nonPointerClick() {
    const event = Clutter.get_current_event();
    return !event || event.type() === Clutter.EventType.KEY_RELEASE;
}

export class Hud {
    constructor() {
        this.reveal = 0;
        this.monitor = Main.layoutManager.primaryIndex;
        this.sizes = {compact: {w: 400, h: 40}, lecture: {w: 540, h: 40}};
        this.keyboard = 'inactive';
        this.raiseSerial = 0;
        this.raisePending = false;
        this.root = new St.Widget({visible: false, layout_manager: new Clutter.FixedLayout(), clip_to_allocation: true});
        this.dot = new St.Widget({layout_manager: new Clutter.FixedLayout(), reactive: true, accessible_name: 'Start recording'});
        this.dotGlyph = new St.Widget({style_class: 'utterlane-dot'});
        this.dot.add_child(this.dotGlyph);
        this.panel = new St.Widget({layout_manager: new Clutter.FixedLayout(), reactive: true});
        this.root.add_child(this.dot);
        this.root.add_child(this.panel);

        this.grip = this.button(this.panel, '↕', 'Move floating controls', () => {
            if (!this.root.visible || !this.panel.visible || !this.grip.reactive || !nonPointerClick())
                return;
            if (this.placement)
                this.commitPlacement();
            else
                this.toggleScale();
        });
        // Icon-only keyboard control between the move grip and Record. Its accessible name stays
        // textual; the glyph is drawn rather than shipped as a theme-dependent icon.
        this.keyboardButton = this.iconButton(this.panel, 'Keyboard control',
            () => this.state.keyboardWanted ? this.requestKeyboardLeave() : this.send('KeyboardControl', {action: 'enter'}));
        this.record = this.button(this.panel, '●', 'Start recording', () => this.recordAction(this.state.epoch));
        this.record.style_class = 'utterlane-button utterlane-record';
        this.record.tooltip_text = 'Start recording';
        this.actions = [
            this.button(this.panel, '☷', 'Recent transcripts', () => this.send('Recents')),
            this.button(this.panel, '⚙', 'Settings', () => this.send('Settings')),
            this.button(this.panel, '□', 'Show main window', () => this.send('Restore')),
            this.button(this.panel, '×', 'Hide controls — recording continues', () => {
                this.cancelPlacement();
                this.send('Hide');
            }),
        ];
        for (const action of this.actions)
            action.tooltip_text = action.accessible_name;
        this.cancel = this.iconButton(this.panel, 'Cancel recording', () => {
            if (this.cancel.visible && this.cancel.reactive && this.state)
                this.send('CancelRecording');
        }, this.paintTrash);
        this.cancel.tooltip_text = 'Cancel recording';
        this.cancel.hide();
        this.cancel.reactive = false;
        this.cancel.connect('enter-event', () => {
            this.cancelHovered = true;
            this.cancel.get_child()?.queue_repaint();
        });
        this.cancel.connect('leave-event', () => {
            this.cancelHovered = false;
            this.cancel.get_child()?.queue_repaint();
            if (this.state?.cancelArmed)
                this.send('CancelRecordingDisarm');
        });
        this.cancelActive = false;
        this.meter = new St.DrawingArea({style_class: 'utterlane-meter'});
        this.meter.connect('repaint', area => this.paintMeter(area));
        this.panel.add_child(this.meter);
        this.status = new St.Label({style_class: 'utterlane-status utterlane-meter-label'});
        this.modeButton = new St.Button({child: this.status, style_class: 'utterlane-mode-button',
            reactive: true, can_focus: true, accessible_name: 'Recording mode'});
        this.modeButton.connect('clicked', () => this.toggleModes());
        this.modeMenu = new St.BoxLayout({vertical: true, style_class: 'utterlane-mode-menu', visible: false});
        this.modeRow = new St.BoxLayout({style_class: 'utterlane-mode-row'});
        this.modeMenu.add_child(this.modeRow);
        this.modeButtons = LIVE_MODES.map((mode, index) => {
            const button = this.button(this.modeRow, mode, mode, () => {
                if (!switchBlockReason(this.state?.mode, mode, this.cancelActive)) {
                    this.closeModes();
                    this.send('Mode', {index});
                }
            });
            button.tooltip_text = mode;
            return button;
        });
        this.modeReason = new St.Label({style_class: 'utterlane-warning utterlane-mode-reason'});
        this.modeMenu.add_child(this.modeReason);
        this.panel.add_child(this.modeMenu);
        this.detail = new St.Label({style_class: 'utterlane-status'});
        this.progressReason = new St.Label({style_class: 'utterlane-status'});
        this.progressReason.clutter_text.set_line_wrap(true);
        this.progressReason.clutter_text.set_ellipsize(Pango.EllipsizeMode.NONE);
        this.caption = new St.Label({style_class: 'utterlane-caption'});
        this.caption.clutter_text.set_line_wrap(true);
        this.caption.clutter_text.set_ellipsize(Pango.EllipsizeMode.NONE);
        this.caption.set_clip_to_allocation(true);
        this.speaker = new St.Label({style_class: 'utterlane-caption'});
        this.warning = new St.Label({style_class: 'utterlane-warning'});
        for (const actor of [this.modeButton, this.detail, this.progressReason, this.caption, this.speaker, this.warning])
            this.panel.add_child(actor);

        this.edges = new Map();
        for (const edge of ['n', 'e', 's', 'w', 'ne', 'nw', 'se', 'sw']) {
            const handle = new St.Widget({reactive: true, style_class: 'utterlane-edge'});
            this.panel.add_child(handle);
            this.edges.set(edge, handle);
            this.bindPress(handle, edge);
        }
        this.scaleMenu = new St.BoxLayout({style_class: 'utterlane-scale-menu', visible: false});
        this.panel.add_child(this.scaleMenu);
        this.button(this.scaleMenu, '− font size', 'Decrease HUD scale', () => this.send('StepScale', {step: -1}));
        this.button(this.scaleMenu, '+ font size', 'Increase HUD scale', () => this.send('StepScale', {step: 1}));
        this.placementCancel = this.button(this.panel, 'Cancel', 'Cancel moving floating controls', () => {
            if (this.placementCancel.visible && this.placementCancel.reactive && nonPointerClick())
                this.cancelPlacement();
        });
        this.placementCancel.hide();

        this.bindPress(this.dot, 'dot');
        this.bindPress(this.record, 'record');
        // Consume a fresh primary down on these two actors. St.Button's release-based click is
        // unsuitable here: Mutter can discard the physical owner's release before Clutter sees it.
        this.grip.connect('button-press-event', (actor, event) => {
            const button = event.get_button();
            if (button !== 1 && button !== 3)
                return Clutter.EVENT_PROPAGATE;
            if (!this.isPicked(actor, event))
                return Clutter.EVENT_STOP;
            if (button === 1)
                return this.pressGrip(event);
            this.toggleScale();
            return Clutter.EVENT_STOP;
        });
        this.placementCancel.connect('button-press-event', (actor, event) => {
            if (event.get_button() !== 1)
                return Clutter.EVENT_PROPAGATE;
            if (this.placement && this.isPicked(actor, event))
                this.cancelPlacement();
            return Clutter.EVENT_STOP;
        });
        // Mutter delivers crossings to reactive actors; the outer layout is not a pointer target.
        for (const actor of [this.dot, this.panel]) {
            actor.connect('enter-event', (_, event) => this.hover(true, event));
            actor.connect('leave-event', (_, event) => this.hover(false, event));
        }
        // The nonreactive root is omitted from Clutter's event chain. Route deliberate keyboard presses through the reactive panel before button handlers.
        this.panel.connect('captured-event', (_, event) => event.type() === Clutter.EventType.KEY_PRESS ?
            this.key(event) : Clutter.EVENT_PROPAGATE);
        this.signals = [];
        const listeners = [
            [Main.layoutManager, 'monitors-changed', () => this.monitorChanged()],
            [Main.sessionMode, 'updated', () => this.layout()],
            [Main.overview, 'showing', () => this.layout()],
            [Main.overview, 'hidden', () => this.layout()],
            [global.display, 'in-fullscreen-changed', () => this.layout()],
            [global.stage, 'notify::key-focus', () => this.focusChanged()],
        ];
        try {
            for (const [actor, signal, callback] of listeners)
                this.signals.push([actor, actor.connect(signal, callback)]);
            Main.layoutManager.addChrome(this.root, {affectsStruts: false});
        } catch (error) {
            for (const [actor, id] of this.signals)
                actor.disconnect(id);
            this.root.destroy();
            throw error;
        }
    }

    button(parent, label, name, action) {
        const button = new St.Button({label, accessible_name: name, reactive: true, can_focus: true,
            style_class: 'utterlane-button'});
        button.connect('clicked', () => action());
        parent.add_child(button);
        return button;
    }

    // A labelled St.Button cannot also hold a painted child, so the icon-only controls use an empty
    // button with a 16-unit drawing area and keep their accessible name and tooltip textually.
    iconButton(parent, name, action, paint = this.paintKeyboard) {
        const glyph = new St.DrawingArea({width: 16, height: 16});
        glyph.connect('repaint', area => paint.call(this, area));
        const button = new St.Button({child: glyph, accessible_name: name, reactive: true, can_focus: true,
            style_class: 'utterlane-button'});
        button.connect('clicked', () => action());
        parent.add_child(button);
        return button;
    }

    paintTrash(area) {
        const [width, height] = area.get_surface_size();
        const ctx = area.get_context();
        try {
            ctx.save();
            const scale = Math.min(width, height) / 24;
            ctx.translate((width - 24 * scale) / 2, (height - 24 * scale) / 2);
            ctx.scale(scale, scale);
            ctx.setLineWidth(1.65);
            ctx.setLineCap(1);
            ctx.setLineJoin(1);
            const dark = this.state?.theme === 'dark';
            const destructive = this.state?.cancelArmed || this.cancelHovered;
            ctx.setSourceRGBA(...(destructive
                ? (dark ? [0.95, 0.72, 0.71, 1] : [0.70, 0.15, 0.12, 1])
                : (dark ? [0.914, 0.937, 0.988, 1] : [0.082, 0.149, 0.247, 1])));
            ctx.newPath();
            ctx.moveTo(4, 7);
            ctx.lineTo(20, 7);
            ctx.moveTo(9, 7);
            ctx.lineTo(9, 4);
            ctx.lineTo(15, 4);
            ctx.lineTo(15, 7);
            ctx.moveTo(6, 7);
            ctx.lineTo(7, 20);
            ctx.lineTo(17, 20);
            ctx.lineTo(18, 7);
            ctx.moveTo(10, 11);
            ctx.lineTo(10, 16);
            ctx.moveTo(14, 11);
            ctx.lineTo(14, 16);
            ctx.stroke();
            ctx.restore();
        } finally {
            ctx.$dispose();
        }
    }

    // The approved 24-unit, 1.65-stroke keyboard glyph, drawn at the shared 16-unit optical size.
    paintKeyboard(area) {
        const [width, height] = area.get_surface_size();
        const ctx = area.get_context();
        try {
            // The Cairo context persists between repaint signals, so restore its transform after drawing.
            ctx.save();
            const scale = Math.min(width, height) / 24;
            ctx.translate((width - 24 * scale) / 2, (height - 24 * scale) / 2);
            ctx.scale(scale, scale);
            ctx.setLineWidth(1.65);
            // Cairo's ROUND cap and join values, passed numerically so the extension imports no
            // additional GI module inside the Shell process.
            ctx.setLineCap(1);
            ctx.setLineJoin(1);
            ctx.setSourceRGBA(...(this.state?.theme === 'dark' ? [0.914, 0.937, 0.988, 1] : [0.082, 0.149, 0.247, 1]));
            ctx.newPath();
            ctx.moveTo(4, 6);
            ctx.lineTo(20, 6);
            ctx.arc(20, 8, 2, -Math.PI / 2, 0);
            ctx.lineTo(22, 17);
            ctx.arc(20, 17, 2, 0, Math.PI / 2);
            ctx.lineTo(4, 19);
            ctx.arc(4, 17, 2, Math.PI / 2, Math.PI);
            ctx.lineTo(2, 8);
            ctx.arc(4, 8, 2, Math.PI, 1.5 * Math.PI);
            for (const x of [5, 9, 13, 17, 21]) {
                ctx.moveTo(x, 10);
                ctx.lineTo(x + 1, 10);
            }
            ctx.moveTo(6, 14);
            ctx.lineTo(7, 14);
            ctx.moveTo(10, 14);
            ctx.lineTo(17, 14);
            ctx.stroke();
            ctx.restore();
        } finally {
            ctx.$dispose();
        }
    }

    destroy() {
        this.present(null, null);
        for (const [actor, id] of this.signals)
            actor.disconnect(id);
        Main.layoutManager.removeChrome(this.root);
        this.root.destroy();
    }

    present(state, frame) {
        const old = this.state;
        const oldFrame = this.frame;
        this.state = state;
        this.frame = frame;
        if (!state?.visible) {
            this.cancelPlacement(false);
            if (this.keyboard === 'focused') {
                this.focusBeforeHiding(this.modeMenu, this.modeButton);
                this.focusBeforeHiding(this.scaleMenu, this.grip);
            }
            this.scaleMenu.hide();
            this.modeMenu.hide();
            this.modeMenu.visible = false;
            this.cancelHovered = false;
            this.cancel?.get_child()?.queue_repaint();
            this.hover(false);
            this.cancelPress();
            this.leaveKeyboard();
            this.root.hide();
            this.report();
            if (!state) {
                for (const actor of [this.caption, this.speaker, this.warning, this.status, this.detail, this.progressReason])
                    actor.set_text('');
                this.attemptedSerial = null;
                this.reveal = 0;
                this.raiseSerial = 0;
                this.raisePending = false;
            }
            return;
        }
        const raised = state.raise ?? 0;
        if (raised > this.raiseSerial) {
            this.raiseSerial = raised;
            this.raisePending = true;
        }
        if (state !== old) {
            const recording = live(state);
            const stopAvailable = hasTake(state);
            const finishing = state.progressKind !== 'unavailable';
            const elapsed = state.elapsed < 60 ? `${state.elapsed}s` :
                `${Math.floor(state.elapsed / 60)}min ${state.elapsed % 60}s`;
            const actionName = stopAvailable ? 'Stop recording' : 'Start recording';
            this.cancelActive = stopAvailable;
            this.capturing = stopAvailable;
            this.record.set_label(stopAvailable ? '■' : '●');
            this.record.accessible_name = actionName;
            this.record.tooltip_text = actionName;
            this.dot.accessible_name = actionName;
            // Opening exposes Stop without claiming the active recording palette/timer.
            this.record.style_class = recording
                ? 'utterlane-button utterlane-record utterlane-recording'
                : 'utterlane-button utterlane-record';
            this.record.reactive = stopAvailable || state.capture === 'idle';
            const percent = state.fraction === undefined ? '' :
                `${state.fraction === 1 ? 100 : Math.min(99, Math.round(100 * state.fraction))}%`;
            this.status.set_text(finishing ? (state.progressTitle ?? 'Transcribing') :
                `${state.mode}${recording ? ` · ${elapsed}` : ''}`);
            const eta = ({finishing: 'Finishing…', estimating: 'Estimating…',
                stale: 'Estimate unavailable',
                measured: state.eta === undefined ? 'Time unavailable' : `≈ ${state.eta}s left`})[state.progressKind];
            this.detail.set_text(finishing ? [percent, eta].filter(Boolean).join(' · ') : state.status);
            this.progressReason.set_text(state.progressReason ?? '');
            this.caption.set_text(state.caption ?? '');
            this.speaker.set_text(state.speaker ?? '');
            this.warning.set_text(state.warning ?? '');
            this.cancel.style_class = state.cancelArmed
                ? 'utterlane-button utterlane-cancel utterlane-cancel-armed'
                : 'utterlane-button utterlane-cancel';
            this.updateModes();
            // Visible speech text is plain label text, never Pango markup.
            if (!state.keyboardWanted)
                this.leaveKeyboard();
        }
        const reveal = frame?.reveal ?? this.reveal;
        const layoutChanged = state !== old || reveal !== this.reveal;
        this.reveal = reveal;
        if (layoutChanged && reveal < 1 && this.keyboard !== 'focused' && this.modeMenu?.visible) {
            this.modeMenu.visible = false;
            this.modeMenu.hide();
        }
        if (layoutChanged)
            this.layout();
        if (frame !== oldFrame || state !== old)
            this.meter.queue_repaint();
        // The keyboard and Cancel glyphs are painted with theme and armed ink; re-render them
        // whenever those inputs change so the Cairo drawing cannot lag behind the CSS chrome.
        if (state?.theme !== old?.theme)
            this.keyboardButton.get_child()?.queue_repaint();
        if (state?.theme !== old?.theme || state?.cancelArmed !== old?.cancelArmed)
            this.cancel?.get_child()?.queue_repaint();
    }

    place(actor, x, y, w, h) {
        actor.set_position(x, y);
        actor.set_size(Math.max(0, w), Math.max(0, h));
    }

    monitorChanged() {
        this.cancelPlacement(false);
        this.cancelPress();
        this.monitor = Main.layoutManager.primaryIndex;
        this.anchor = null;
        this.layout();
    }

    layout() {
        if (!this.state?.visible)
            return;
        let monitor = this.placement?.monitor ?? this.monitor;
        if (monitor !== this.monitor && (!Main.layoutManager.monitors[monitor] ||
            global.display.get_monitor_in_fullscreen(monitor))) {
            // An unavailable preview destination must not unmap the committed HUD.
            this.cancelPlacement(false);
            this.hover(false);
            monitor = this.monitor;
        }
        if (Main.sessionMode.isLocked || Main.overview.visible || !Main.layoutManager.monitors[monitor] ||
            global.display.get_monitor_in_fullscreen(monitor)) {
            this.cancelPlacement(false);
            this.root.hide();
            this.scaleMenu.hide();
            this.modeMenu?.hide();
            this.hover(false);
            this.cancelPress();
            if (this.state.keyboardWanted && (this.keyboard !== 'inactive' || this.attemptedSerial !== this.state.keyboardSerial)) {
                this.attemptedSerial = this.state.keyboardSerial;
                this.requestKeyboardLeave();
            }
            this.leaveKeyboard();
            this.report();
            return;
        }
        const area = Main.layoutManager.getWorkAreaForMonitor(monitor);
        this.area = area;
        const wasVisible = this.root.visible;
        const size = this.sizes[this.state.mode === 'Lecture' ? 'lecture' : 'compact'];
        const menuExtra = this.modeMenu?.visible ? 22 : 0;
        const outputRows = [[this.progressReason, this.state.progressReason, 38], [this.caption, this.state.caption, 40],
            [this.speaker, this.state.speaker, 22], [this.warning, this.state.warning, 35]];
        this.outputHeight = outputRows.reduce((total, [, value, height]) => total + (value ? height : 0),
            30 + menuExtra);
        const scale = Math.min(this.state.scale / 100, area.width / 260, area.height / (40 + this.outputHeight));
        this.scale = scale;
        const wide = Math.min(size.w, area.width / scale);
        const row = Math.min(size.h, area.height / scale - this.outputHeight);
        const panelHeight = row + this.outputHeight;
        const placing = Boolean(this.placement);
        // An already-sent collapse frame can arrive before the publisher sees the hold or
        // keyboard report. Ending placement must not unmap controls in a focused visit.
        const reveal = placing || this.keyboard === 'focused' ? 1 : this.reveal;
        const width = dotSize + (wide - dotSize) * reveal;
        const height = dotSize + (panelHeight - dotSize) * reveal;
        const anchor = this.placement?.anchor ?? this.anchor ?? {x: area.x + area.width / 2, y: area.y + area.height - 96};
        const centerInset = dotSize / 2 + (row / 2 - dotSize / 2) * reveal;
        const displayedWidth = Math.min(area.width, width * scale);
        const displayedHeight = Math.min(area.height, height * scale);
        const x = clamp(anchor.x - displayedWidth / 2, area.x, area.x + area.width - displayedWidth);
        const y = clamp(anchor.y - centerInset * scale, area.y, area.y + area.height - displayedHeight);
        this.box = {x, y, w: displayedWidth, h: displayedHeight, centerY: y + centerInset * scale};
        const collapsed = reveal === 0;
        this.root.style_class = `utterlane-hud utterlane-${this.state.theme}${collapsed ? ' utterlane-collapsed' : ''}`;
        this.root.set_scale(scale, scale);
        this.place(this.root, x, y, width, height);
        const expanded = reveal >= 1;
        this.dot.visible = !expanded;
        const target = Math.min(dotSize, width, height);
        this.place(this.dot, (width - target) / 2, centerInset - target / 2, target, target);
        this.place(this.dotGlyph, (target - 16) / 2, (target - 16) / 2, 16, 16);
        this.panel.visible = expanded;
        this.place(this.panel, 0, 0, width, height);
        const {x: gripX, y: gripY, placeWidth, cancelWidth, height: gripHeight} = placementControls;
        const controlsShift = placing ? placeWidth + cancelWidth - 27 : 0;
        this.place(this.grip, gripX, gripY, placing ? placeWidth : 27, gripHeight);
        if (placing)
            this.place(this.placementCancel, gripX + placeWidth, gripY, cancelWidth, gripHeight);
        this.place(this.keyboardButton, 37 + controlsShift, 7, 27, 26);
        this.place(this.record, 66 + controlsShift, 7, 28, 26);
        const singleRow = width >= 400;
        const showCancel = Boolean(this.cancelActive) && expanded;
        this.cancel.visible = showCancel;
        this.cancel.reactive = showCancel;
        this.cancel.can_focus = showCancel;
        const toolCount = this.actions.length + (showCancel ? 1 : 0);
        // The keyboard control no longer reserves a labelled slot beside the waveform, so the meter
        // runs from the capture controls to the utility icons, which share the bar only when wide.
        const meterRight = singleRow ? width - 8 - toolCount * 28 - 4 : width - 8;
        const meterWidth = Math.max(1, Math.floor(meterRight - 98 - controlsShift));
        this.place(this.meter, 98 + controlsShift, 7, meterWidth, 26);
        this.place(this.modeButton, 103 + controlsShift, this.state.progressReason ? 7 : 10, meterWidth - 10, 20);
        const utilityLeft = width - 8 - toolCount * 28;
        const utilityTop = singleRow ? 8 : row + 1;
        let toolIndex = 0;
        if (showCancel)
            this.place(this.cancel, utilityLeft + toolIndex++ * 28, utilityTop, 26, 24);
        this.actions.forEach(action => this.place(action, utilityLeft + toolIndex++ * 28, utilityTop, 26, 24));
        if (placing) {
            // Park across the control row and, on narrow panels, down to the utility
            // buttons. Otherwise the preview would chase the pointer away from Hide.
            const parkY = y + gripY * scale;
            this.placement.parking = [
                {x: x + gripX * scale, y: parkY, w: displayedWidth - gripX * scale, h: gripHeight * scale},
            ];
            if (!singleRow) {
                this.placement.parking.push({x: x + utilityLeft * scale, y: parkY,
                    w: displayedWidth - utilityLeft * scale, h: (utilityTop + 24 - gripY) * scale});
            }
        }
        this.detail.visible = !this.modeMenu?.visible;
        this.place(this.detail, 12, row + 2 + menuExtra, width - (singleRow ? 24 : 131), 22);
        if (this.modeMenu?.visible)
            this.place(this.modeMenu, 8, row + 1, Math.max(1, width - 16), 48);
        let next = row + 30 + menuExtra;
        for (const [actor, value, h] of outputRows) {
            actor.visible = Boolean(value);
            this.place(actor, 12, next, width - 24, h);
            if (value)
                next += h;
        }
        for (const [edge, actor] of this.edges) {
            const east = edge.includes('e');
            const west = edge.includes('w');
            const south = edge.includes('s');
            const north = edge.includes('n');
            this.place(actor, east ? width - edgeWidth : west ? 0 : edgeWidth,
                south ? height - edgeWidth : north ? 0 : edgeWidth,
                east || west ? edgeWidth : width - 2 * edgeWidth,
                north || south ? edgeWidth : height - 2 * edgeWidth);
        }
        this.place(this.scaleMenu, 8, row, Math.min(196, width - 16), 28);
        this.meterWidth = meterWidth;
        this.root.show();
        // Match addChrome's popup boundary when raising above other ordinary chrome.
        if (!wasVisible || this.raisePending) {
            const parent = this.root.get_parent();
            const popups = global.top_window_group;
            if (parent && popups?.get_parent() === parent)
                parent.set_child_below_sibling(this.root, popups);
            this.raisePending = false;
        }
        this.enterKeyboard(expanded);
        this.report();
    }

    paintMeter(area) {
        const [width, height] = area.get_surface_size();
        const ctx = area.get_context();
        try {
            const frame = this.frame;
            if (!frame || !this.state)
                return;
            const fraction = this.state.fraction;
            if (fraction !== undefined) {
                const top = this.state.progressReason ? height - 6 : 0;
                const simplified = this.state.progressStyle === 'simplified';
                if (this.state.replay) {
                    const violet = this.state.theme === 'dark' ? [208, 183, 255] : [119, 80, 188];
                    ctx.setSourceRGBA(...violet.map(channel => channel / 255), 1);
                } else {
                    ctx.setSourceRGBA(0.24, 0.58, 0.98, 0.70);
                }
                ctx.rectangle(0, top, width * fraction, height - top);
                ctx.fill();
                if (!simplified && fraction > 0 && fraction < 1) {
                    ctx.rectangle(0, top, width * fraction, height - top);
                    ctx.clip();
                    ctx.setSourceRGBA(1, 1, 1, 0.22);
                    ctx.setLineWidth(4);
                    const phase = this.state.progressKind === 'stale' ? 0 : frame.stripePhase;
                    for (let x = -height + phase * 14; x < width; x += 14) {
                        ctx.moveTo(x, height);
                        ctx.lineTo(x + height, 0);
                    }
                    ctx.stroke();
                }
            } else if (frame.levels.length) {
                ctx.setSourceRGBA(1, 1, 1, 0.56);
                ctx.setLineWidth(1.5);
                frame.levels.forEach((level, index) => {
                    const x = (index + 0.5) * width / frame.levels.length;
                    ctx.moveTo(x, height / 2 - level * height * 0.37);
                    ctx.lineTo(x, height / 2 + level * height * 0.37);
                });
                ctx.stroke();
            }
        } finally {
            ctx.$dispose();
        }
    }

    report() {
        const mapped = this.root.visible && Boolean(this.state?.visible);
        this.peer?.report(mapped, mapped && this.panel.visible ? this.meterWidth : 0,
            this.hovered === true, this.press?.held === true || this.scaleMenu.visible
                || Boolean(this.modeMenu?.visible) || Boolean(this.placement),
            this.keyboard, this.state?.keyboardSerial ?? 0);
    }

    async send(opcode, args = {}, epoch = this.state?.epoch) {
        if (epoch === undefined)
            return;
        const state = this.state;
        const result = await this.peer?.command(epoch, opcode, args);
        if (this.state === state && result === 'unavailable' && ['Recents', 'Settings', 'Restore'].includes(opcode))
            this.detail.set_text('Requires the Utterlane workspace');
    }

    recordAction(epoch) {
        if (this.state)
            this.send(hasTake(this.state) ? 'Stop' : 'Record', {}, epoch);
    }

    cancelHoverTimer() {
        if (this.hoverTimer)
            GLib.Source.remove(this.hoverTimer);
        this.hoverTimer = 0;
    }

    hover(inside, event) {
        const related = event?.get_related();
        if (!inside && related && this.root.contains(related))
            return Clutter.EVENT_PROPAGATE;
        if (inside && (this.hovered || this.hoverTimer))
            return Clutter.EVENT_PROPAGATE;
        this.cancelHoverTimer();
        this.hovered = inside && this.panel.visible;
        if (inside && !this.hovered && this.root.visible && !this.press) {
            this.hoverTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, HOVER_DELAY_MS, () => {
                this.hoverTimer = 0;
                this.hovered = true;
                this.report();
                return GLib.SOURCE_REMOVE;
            });
        }
        if (!inside && this.keyboard !== 'focused') {
            this.scaleMenu.hide();
            if (this.modeMenu?.visible) {
                this.modeMenu.visible = false;
                this.modeMenu.hide();
            }
        }
        if (!inside) {
            this.cancelHovered = false;
            this.cancel?.get_child()?.queue_repaint();
        }
        if (!inside && this.state?.cancelArmed)
            this.send('CancelRecordingDisarm');
        this.report();
        return Clutter.EVENT_PROPAGATE;
    }

    bindPress(actor, target) {
        actor.connect('button-press-event', (_, event) => event.get_button() === 1 ?
            this.beginPress(target, event, false) : Clutter.EVENT_PROPAGATE);
        actor.connect('touch-event', (_, event) => event.type() === Clutter.EventType.TOUCH_BEGIN ?
            this.beginPress(target, event, true) : Clutter.EVENT_PROPAGATE);
    }

    beginPress(target, event, touch) {
        if (this.press || !this.state || !this.root.visible || (this.placement && target !== 'record'))
            return Clutter.EVENT_PROPAGATE;
        this.cancelHoverTimer();
        const [x, y] = event.get_coords();
        const hit = target === 'dot' ? this.dot : this.record;
        const [left, top] = hit.get_transformed_position();
        const [w, h] = hit.get_transformed_size();
        this.press = {
            target, touch, device: event.get_source_device(), sequence: touch ? event.get_event_sequence() : null,
            x, y, since: clock(), epoch: this.state.epoch, opcode: hasTake(this.state) ? 'Stop' : 'Record',
            start: {...this.box}, content: this.outputHeight, hit: {x: left, y: top, w, h},
            moved: false, held: target !== 'dot',
        };
        this.captureId = global.stage.connect('captured-event', (_, next) => this.gesture(next));
        if (target === 'dot') {
            this.holdTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, HOLD_DELAY_MS, () => {
                this.holdTimer = 0;
                this.press.held = true;
                this.report();
                return GLib.SOURCE_REMOVE;
            });
        }
        this.report();
        return Clutter.EVENT_STOP;
    }

    gesture(event) {
        const press = this.press;
        if (!press)
            return Clutter.EVENT_PROPAGATE;
        const t = event.type();
        const touch = [Clutter.EventType.TOUCH_UPDATE, Clutter.EventType.TOUCH_END, Clutter.EventType.TOUCH_CANCEL].includes(t);
        if (touch !== press.touch || event.get_source_device() !== press.device ||
            (touch && event.get_event_sequence() !== press.sequence))
            return Clutter.EVENT_PROPAGATE;
        const [x, y] = event.get_coords();
        if (t === Clutter.EventType.BUTTON_RELEASE && event.get_button() !== 1)
            return Clutter.EVENT_PROPAGATE;
        if ([Clutter.EventType.BUTTON_RELEASE, Clutter.EventType.TOUCH_END, Clutter.EventType.TOUCH_CANCEL].includes(t)) {
            const inside = within(press.hit, x, y);
            const elapsed = clock() - press.since;
            this.cancelPress();
            if (t !== Clutter.EventType.TOUCH_CANCEL) {
                if (press.target === 'dot' && dotRelease(elapsed, inside, press.moved))
                    this.send(press.opcode, {}, press.epoch);
                else if (press.target === 'record' && inside && !press.moved)
                    this.send(press.opcode, {}, press.epoch);
            }
            return Clutter.EVENT_STOP;
        }
        if (t !== Clutter.EventType.MOTION && t !== Clutter.EventType.TOUCH_UPDATE)
            return Clutter.EVENT_PROPAGATE;
        const dx = x - press.x;
        const dy = y - press.y;
        press.moved ||= Math.hypot(dx, dy) >= 3;
        if (press.moved && press.held && press.target !== 'record')
            this.adjust(press.start, press.target, dx, dy, x, y);
        return Clutter.EVENT_STOP;
    }

    cancelPress() {
        if (this.holdTimer)
            GLib.Source.remove(this.holdTimer);
        if (this.captureId)
            global.stage.disconnect(this.captureId);
        this.holdTimer = this.captureId = 0;
        this.press = null;
        this.report();
    }

    isPicked(actor, event) {
        // A second held button can retain the original event target. Only accept this
        // action if its actor is still under the press, including Shell popup stacking.
        const picked = global.stage.get_actor_at_pos(Clutter.PickMode.REACTIVE, ...event.get_coords());
        return picked !== null && actor.contains(picked);
    }

    pressGrip(event) {
        if (!this.state?.visible || !this.root.visible || !this.panel.visible || this.press)
            return Clutter.EVENT_STOP;
        if (this.placement) {
            this.commitPlacement();
            return Clutter.EVENT_STOP;
        }
        this.cancelHoverTimer();
        this.scaleMenu.hide();
        const [x, y] = event.get_coords();
        this.placement = {start: this.box, x, y, lastX: x, lastY: y, monitor: this.monitor, anchor: this.anchor};
        this.grip.set_label('Place');
        this.grip.accessible_name = 'Place floating controls';
        this.placementCancel.show();
        // Wayland motion over other clients need not reach Clutter's stage. Sample only during
        // this explicit preview and use coordinates only, never aggregate button state.
        this.placementSource = GLib.timeout_add(GLib.PRIORITY_DEFAULT, placementSampleMs, () => {
            this.previewPointer();
            return this.placement ? GLib.SOURCE_CONTINUE : GLib.SOURCE_REMOVE;
        });
        this.layout();
        return Clutter.EVENT_STOP;
    }

    commitPlacement() {
        if (this.press)
            return;
        // Save what the user sees, including the clamp, rather than an off-screen pointer target.
        this.monitor = this.placement.monitor;
        this.anchor = {x: this.box.x + this.box.w / 2, y: this.box.centerY};
        this.cancelPlacement();
    }

    previewPointer() {
        if (this.press)
            return;
        const preview = this.placement;
        const [x, y] = global.get_pointer();
        if (x === preview.lastX && y === preview.lastY)
            return;
        preview.lastX = x;
        preview.lastY = y;
        if (preview.parking.some(box => within(box, x, y)))
            return;
        preview.monitor = this.monitorAt(x, y, preview.monitor);
        preview.anchor = this.moveAnchor(preview.start, x - preview.x, y - preview.y);
        this.layout();
    }

    cancelPlacement(relayout = true) {
        if (!this.placement)
            return;
        GLib.Source.remove(this.placementSource);
        this.placement = null;
        this.placementSource = 0;
        this.grip.set_label('↕');
        this.grip.accessible_name = 'Move floating controls';
        if (this.keyboard === 'focused')
            this.focusGripBeforeHiding(this.placementCancel);
        this.placementCancel.hide();
        if (relayout) {
            this.layout();
            const [x, y] = global.get_pointer();
            if (!within(this.box, x, y))
                this.hover(false);
        }
    }

    monitorAt(x, y, fallback) {
        const monitor = Main.layoutManager.monitors.findIndex(m =>
            within({x: m.x, y: m.y, w: m.width, h: m.height}, x, y));
        return monitor >= 0 ? monitor : fallback;
    }

    moveAnchor(start, dx, dy) {
        return {x: start.x + start.w / 2 + dx, y: start.centerY + dy};
    }

    adjust(start, edge, dx, dy, x, y) {
        const size = this.sizes[this.state.mode === 'Lecture' ? 'lecture' : 'compact'];
        const s = this.scale;
        if (edge === 'move' || edge === 'dot') {
            this.monitor = this.monitorAt(x, y, this.monitor);
            this.anchor = this.moveAnchor(start, dx, dy);
        } else {
            const west = edge.includes('w');
            const north = edge.includes('n');
            const maxW = west ? start.x + start.w - this.area.x : this.area.x + this.area.width - start.x;
            const maxH = north ? start.y + start.h - this.area.y : this.area.y + this.area.height - start.y;
            const content = this.press?.content ?? this.outputHeight;
            const w = clamp(start.w + (west ? -dx : edge.includes('e') ? dx : 0), 260 * s, maxW);
            const h = clamp(start.h + (north ? -dy : edge.includes('s') ? dy : 0), (40 + content) * s, maxH);
            if (west || edge.includes('e'))
                size.w = w / s;
            if (north || edge.includes('s'))
                size.h = h / s - content;
            const left = west ? start.x + start.w - w : start.x;
            const top = north ? start.y + start.h - h : start.y;
            this.anchor = {x: left + w / 2, y: top + size.h * s / 2};
        }
        this.layout();
    }

    toggleScale() {
        if (this.modeMenu?.visible) {
            this.focusBeforeHiding(this.modeMenu, this.modeButton);
            this.modeMenu.visible = false;
            this.modeMenu.hide();
        }
        this.scaleMenu.visible = !this.scaleMenu.visible;
        this.layout();
        this.report();
    }

    updateModes() {
        const current = this.state?.mode ?? 'Dictation';
        const capturing = Boolean(this.capturing);
        for (const [index, button] of this.modeButtons.entries()) {
            const target = LIVE_MODES[index];
            const blocked = switchBlockReason(current, target, capturing);
            const title = target === 'Lecture' && capturing ? 'Lecture — stop first' : target;
            button.set_label(title);
            button.reactive = blocked === null;
            button.can_focus = blocked === null;
            button.accessible_name = blocked ? `${target} — ${blocked}` : target;
        }
        this.modeButton.accessible_name = `Recording mode: ${current}`;
        const reason = switchBlockReason(current, 'Lecture', capturing)
            ?? switchBlockReason(current, current, capturing);
        this.modeReason.set_text(reason ?? '');
        this.modeReason.visible = Boolean(reason);
    }

    toggleModes() {
        if (!this.state?.visible)
            return;
        if (this.scaleMenu.visible) {
            this.focusGripBeforeHiding?.(this.scaleMenu);
            this.scaleMenu.hide();
        }
        this.modeMenu.visible = !this.modeMenu.visible;
        if (!this.modeMenu.visible)
            this.modeMenu.hide();
        this.updateModes();
        this.layout();
        this.report();
    }

    closeModes() {
        if (!this.modeMenu?.visible)
            return;
        if (this.keyboard === 'focused')
            this.focusBeforeHiding(this.modeMenu, this.modeButton);
        this.modeMenu.visible = false;
        this.modeMenu.hide();
        this.layout();
        this.report();
    }

    ownsFocus() {
        const focus = global.stage.get_key_focus();
        return focus !== null && this.panel.contains(focus);
    }

    focusBeforeHiding(actor, target) {
        const focus = global.stage.get_key_focus();
        // Unmapping the focused control would otherwise end the entire keyboard visit.
        if (focus && actor?.contains(focus))
            target.grab_key_focus();
    }

    focusGripBeforeHiding(actor) {
        this.focusBeforeHiding(actor, this.grip);
    }

    enterKeyboard(expanded) {
        const state = this.state;
        if (!state.keyboardWanted || this.attemptedSerial === state.keyboardSerial)
            return;
        this.keyboard = 'pending';
        if (!expanded)
            return;
        this.attemptedSerial = state.keyboardSerial;
        this.keyboardButton.grab_key_focus();
        this.keyboard = this.ownsFocus() ? 'focused' : 'unavailable';
        this.report();
    }

    leaveKeyboard() {
        this.keyboard = 'inactive';
        if (this.ownsFocus())
            global.stage.set_key_focus(null);
    }

    requestKeyboardLeave() {
        if (this.state)
            this.send('KeyboardControl', {action: 'leave', serial: this.state.keyboardSerial});
    }

    focusChanged() {
        if (this.keyboard === 'focused' && !this.ownsFocus()) {
            this.keyboard = 'inactive';
            this.report();
            this.requestKeyboardLeave();
        }
    }

    key(event) {
        if (this.keyboard !== 'focused')
            return Clutter.EVENT_PROPAGATE;
        const key = event.get_key_symbol();
        const shifting = Boolean(event.get_state() & Clutter.ModifierType.SHIFT_MASK);
        if (key === Clutter.KEY_Tab || key === Clutter.KEY_ISO_Left_Tab) {
            let controls = [this.grip, this.placementCancel, this.keyboardButton, this.record,
                this.modeButton, this.cancel, ...this.actions];
            if (this.scaleMenu.visible)
                controls.push(...this.scaleMenu.get_children());
            if (this.modeMenu.visible)
                controls = [this.modeButton, ...this.modeButtons];
            const order = controls.filter(actor => actor.visible && actor.reactive && actor.can_focus);
            const index = order.indexOf(global.stage.get_key_focus());
            const direction = shifting || key === Clutter.KEY_ISO_Left_Tab ? -1 : 1;
            const next = index === -1 ? (direction === 1 ? 0 : order.length - 1) :
                (index + direction + order.length) % order.length;
            order[next]?.grab_key_focus();
            return Clutter.EVENT_STOP;
        }
        if (key === Clutter.KEY_Escape) {
            if (this.modeMenu.visible) {
                this.closeModes();
            } else if (this.scaleMenu.visible) {
                this.focusGripBeforeHiding(this.scaleMenu);
                this.toggleScale();
            } else if (this.placement) {
                this.cancelPlacement();
            } else {
                this.leaveKeyboard();
                this.report();
                this.requestKeyboardLeave();
            }
            return Clutter.EVENT_STOP;
        }
        if (global.stage.get_key_focus() !== this.grip)
            return Clutter.EVENT_PROPAGATE;
        if (key === Clutter.KEY_Menu || (shifting && key === Clutter.KEY_F10)) {
            this.toggleScale();
            return Clutter.EVENT_STOP;
        }
        if (arrows.has(key)) {
            const [dx, dy] = arrows.get(key);
            this.cancelPlacement();
            this.adjust(this.box, shifting ? (dx ? 'e' : 's') : 'move', dx, dy, NaN, NaN);
            return Clutter.EVENT_STOP;
        }
        return Clutter.EVENT_PROPAGATE;
    }
}
