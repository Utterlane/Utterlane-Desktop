// SPDX-License-Identifier: Apache-2.0
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {registerHooks} from 'node:module';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';

const installed = process.argv[2];
const entry = pathToFileURL(join(installed, 'extension.js')).href;
const hudEntry = pathToFileURL(join(installed, 'hud.js')).href;
const peerEntry = pathToFileURL(join(installed, 'peer.js')).href;
const trace = [];
let currentPeer;
let failPeer = false;
let failHud = false;
const profile = JSON.parse(readFileSync(join(installed, 'profile.json'), 'utf8'));
const timers = new Map();
let elapsed = 0;
let nextTimer = 0;
const busCalls = [];
let watcher;

// Substitute only native boundaries. Import and run enable()/disable() from the installed ZIP.
globalThis.gnomeHudTest = {
    Extension: class {},
    Hud: class {
        constructor() {
            if (failHud)
                throw Error('Shell actor unavailable');
            trace.push('hud created');
        }
        present(state) { trace.push(`present ${state}`); }
        destroy() { trace.push('hud destroyed'); }
    },
    Peer: class {
        constructor(render, options) {
            if (failPeer)
                throw Error('Session bus unavailable');
            assert.deepEqual(options, {fixture: true});
            trace.push('peer created');
            this.render = render;
            currentPeer = this;
        }
        destroy() {
            trace.push('peer destroyed');
            this.render('cleanup callback');
        }
    },
    extensionProfile() { return profile; },
    Clutter: {
        EVENT_PROPAGATE: false, EVENT_STOP: true, KEY_Left: 1, KEY_Right: 2, KEY_Up: 3, KEY_Down: 4,
        KEY_Tab: 5, KEY_ISO_Left_Tab: 6, KEY_Escape: 7, KEY_F10: 8, KEY_Menu: 9, ModifierType: {SHIFT_MASK: 1},
        EventType: {BUTTON_RELEASE: 1, MOTION: 2, TOUCH_UPDATE: 3, TOUCH_END: 4, TOUCH_CANCEL: 5, KEY_PRESS: 6},
        FixedLayout: class {},
    },
    GLib: {
        PRIORITY_DEFAULT: 0,
        SOURCE_REMOVE: false,
        get_monotonic_time: () => elapsed * 1000,
        Variant: class { constructor(_signature, value) { this.value = value; } },
        timeout_add(_priority, delay, callback) {
            timers.set(++nextTimer, {at: elapsed + delay, callback});
            return nextTimer;
        },
        Source: {remove: id => timers.delete(id)},
    },
    Gio: {
        Cancellable: class { cancel() {} },
        BusNameWatcherFlags: {NONE: 0},
        DBusSignalFlags: {NONE: 0},
        bus_watch_name_on_connection(_bus, _name, _flags, appeared, vanished) {
            watcher = {appeared, vanished};
            return 1;
        },
        bus_unwatch_name() {},
    },
    Transport: {
        sessionBus: () => ({signal_subscribe: () => 1, signal_unsubscribe() {}}),
        unpack: value => value,
        pack: value => value,
        async call(_bus, owner, _path, _iface, method, input) {
            busCalls.push([method, owner, input.value]);
            if (method === 'Open')
                return ['fixture-token', {
                    instance: 'fixture', revision: 1, epoch: 1, generation: 1, mode: 'Dictation', theme: 'light', scale: 100,
                    visible: true, collapse: true, capture: 'idle', status: 'Ready',
                    elapsed: 0, progressKind: 'unavailable', keyboardWanted: false, keyboardSerial: 0,
                }];
            return method === 'Read' ? [{}, {}] : [];
        },
    },
    Main: {
        layoutManager: {
            monitors: [{x: -400, y: 0, width: 400, height: 190}],
            getWorkAreaForMonitor() { return this.monitors[0]; },
        },
        sessionMode: {isLocked: false},
        overview: {visible: false},
    },
    Stub: {},
};

const substitutes = new Map([
    ['resource:///org/gnome/shell/extensions/extension.js', 'Extension'],
    ['./hud.js', 'Hud'],
    ['./peer.js', 'Peer'],
    ['./endpoint.js', 'extensionProfile'],
]);
const hooks = registerHooks({
    resolve(specifier, context, next) {
        if (context.parentURL === entry && substitutes.has(specifier)) {
            const name = substitutes.get(specifier);
            return {url: `data:text/javascript,export const ${name} = globalThis.gnomeHudTest.${name}`, shortCircuit: true};
        }
        if (context.parentURL === hudEntry) {
            if (specifier === 'resource:///org/gnome/shell/ui/main.js')
                return {url: 'data:text/javascript,export const {layoutManager, sessionMode, overview} = globalThis.gnomeHudTest.Main', shortCircuit: true};
            const name = new Map([['gi://Clutter', 'Clutter'], ['gi://GLib', 'GLib'], ['gi://Pango', 'Stub'],
                ['gi://St', 'Stub']]).get(specifier);
            if (name)
                return {url: `data:text/javascript,export default globalThis.gnomeHudTest.${name}`, shortCircuit: true};
        }
        if (context.parentURL === peerEntry) {
            if (specifier === './wire.js')
                return {url: 'data:text/javascript,export const {sessionBus, unpack, pack, call} = globalThis.gnomeHudTest.Transport', shortCircuit: true};
            if (specifier === './endpoint.js')
                return {url: 'data:text/javascript,export const verifyPublisher = () => { throw Error() }', shortCircuit: true};
            if (specifier === 'gi://Gio' || specifier === 'gi://GLib')
                return {url: `data:text/javascript,export default globalThis.gnomeHudTest.${specifier.slice(5)}`, shortCircuit: true};
        }
        return next(specifier, context);
    },
});
const {default: UtterlaneHud} = await import(entry);
const extension = new UtterlaneHud();
assert.deepEqual(trace, [], 'installing or importing must not enable the extension');

extension.enable();
extension.enable();
const old = currentPeer;
old.render('synthetic caption');
extension.disable();
extension.disable();
old.render('late callback');
assert.deepEqual(trace.splice(0), ['hud created', 'peer created', 'present synthetic caption', 'peer destroyed', 'hud destroyed']);

extension.enable();
old.render('old callback after reload');
currentPeer.render('new synthetic caption');
extension.disable();
assert.deepEqual(trace.splice(0), ['hud created', 'peer created', 'present new synthetic caption', 'peer destroyed', 'hud destroyed']);

failPeer = true;
extension.enable();
extension.disable();
assert.deepEqual(trace.splice(0), ['hud created', 'hud destroyed']);

failPeer = false;
failHud = true;
assert.doesNotThrow(() => extension.enable());
extension.disable();
assert.deepEqual(trace.splice(0), []);

const {Hud} = await import(hudEntry);
const paths = [];
const cairoContext = {
    save() {}, translate() {}, scale() {}, setLineWidth() {}, setLineCap() {}, setLineJoin() {},
    setSourceRGBA() {}, newPath() {}, moveTo() {}, lineTo() {}, arc() {}, restore() {}, $dispose() {},
    stroke() { paths.push('keyboard outline and keys'); },
};
Hud.prototype.paintKeyboard.call({state: {theme: 'dark'}}, {
    get_surface_size: () => [16, 16],
    get_context: () => cairoContext,
});
assert.deepEqual(paths, ['keyboard outline and keys'], 'the Shell Cairo context can paint the keyboard glyph');
const target = Object.assign(Object.create(Hud.prototype),
    {panel: {visible: false}, root: {visible: true}, scaleMenu: {hide() {}}, report() {}});
const hover = Hud.prototype.hover.bind(target);
function advance(time) {
    elapsed = time;
    for (const [id, timer] of timers) {
        if (timer.at <= elapsed) {
            timers.delete(id);
            timer.callback();
        }
    }
}
hover(true);
advance(114);
assert.equal(target.hovered, false);
advance(115);
assert.equal(target.hovered, true);
hover(true);
assert.equal(target.hovered, true, 'another picked actor cannot restart the 115 ms delay during reveal');
hover(false);
hover(true);
advance(229);
hover(false);
advance(230);
assert.equal(target.hovered, false, 'leaving before 115 ms cancels the pending reveal');
assert.equal(timers.size, 0);

const dot = {get_transformed_position: () => [0, 0], get_transformed_size: () => [44, 44]};
const pressTarget = Object.assign(Object.create(Hud.prototype), target, {
    dot, box: {x: 0, y: 0, w: 44, h: 44}, state: {capture: 'idle', epoch: 1},
});
globalThis.stage = {connect: () => 1, disconnect() {}};
pressTarget.hover(true);
advance(300);
pressTarget.beginPress('dot', {get_coords: () => [22, 22], get_source_device: () => 'mouse'}, false);
advance(345);
assert.equal(pressTarget.hovered, false, 'an active press must cancel the pending hover reveal');
pressTarget.hover(true);
advance(460);
assert.equal(pressTarget.hovered, false, 'pointer re-entry cannot trigger hover during the hold');
advance(1299);
assert.equal(pressTarget.press.held, false);
advance(1300);
assert.equal(pressTarget.press.held, true);
const release = {
    type: () => globalThis.gnomeHudTest.Clutter.EventType.BUTTON_RELEASE,
    get_coords: () => [22, 22],
    get_button: () => 1,
    get_source_device: () => 'mouse',
};
assert.equal(pressTarget.gesture({...release, get_source_device: () => 'other mouse'}), false);
assert.ok(pressTarget.press, 'another physical pointer cannot finish the held gesture');
assert.equal(pressTarget.gesture(release), true);
assert.equal(pressTarget.press, null, 'the initiating pointer completes the hold without recording');
delete globalThis.stage;

{
    const {Clutter, Main, Stub} = globalThis.gnomeHudTest;
    class Actor {
        constructor(properties = {}) {
            Object.assign(this, {reactive: false, visible: true}, properties);
            this.handlers = new Map();
            this.children = [];
            this.clutter_text = {set_line_wrap() {}, set_ellipsize() {}};
        }
        add_child(child) { this.children.push(child); child.parent = this; }
        get_children() { return this.children; }
        get visible() { return this.shown; }
        set visible(value) {
            this.shown = value;
            // Clutter clears stage focus when its actor is unmapped with the menu.
            if (!value && this.contains(global.stage.get_key_focus()))
                global.stage.set_key_focus(null);
        }
        connect(signal, callback) { this.handlers.set(signal, callback); }
        contains(actor) { return actor === this || Boolean(actor?.parent && this.contains(actor.parent)); }
        grab_key_focus() { global.stage.set_key_focus(this); }
        hide() { this.visible = false; }
        set_clip_to_allocation() {}
    }
    for (const type of ['Widget', 'Button', 'DrawingArea', 'Label', 'BoxLayout'])
        Stub[type] = Actor;
    Stub.EllipsizeMode = {NONE: 0};
    for (const source of [Main.layoutManager, Main.sessionMode, Main.overview])
        source.connect = () => 1;
    Main.layoutManager.addChrome = () => {};
    globalThis.display = {connect() {}};
    let focus = null;
    let focusChanged;
    globalThis.stage = {
        connect(signal, callback) {
            if (signal === 'notify::key-focus')
                focusChanged = callback;
        },
        get_key_focus: () => focus,
        set_key_focus(actor) {
            focus = actor;
            focusChanged?.();
        },
    };
    const hud = new Hud();
    const commands = [];
    hud.state = {epoch: 11, keyboardWanted: true, keyboardSerial: 23, visible: true};
    hud.peer = {report() {}, async command(...call) { commands.push(call); }};
    const dispatch = (key, modifiers = 0, type = Clutter.EventType.KEY_PRESS) => {
        const event = {type: () => type, get_key_symbol: () => key, get_state: () => modifiers};
        const chain = [];
        for (let actor = focus; actor; actor = actor.parent) {
            // The installed Clutter dispatcher omits nonreactive ancestors.
            if (actor.reactive)
                chain.push(actor);
        }
        return chain.slice().reverse().some(actor => actor.handlers.get('captured-event')?.(actor, event)) ||
            chain.some(actor => actor.handlers.get('key-press-event')?.(actor, event));
    };
    hud.keyboardButton.grab_key_focus();
    assert.equal(dispatch(Clutter.KEY_Tab), false, 'passive keys propagate');
    hud.enterKeyboard(true);
    assert.equal(dispatch(Clutter.KEY_Tab, 0, Clutter.EventType.MOTION), false, 'pointer events bypass keyboard handling');
    assert.equal(dispatch(Clutter.KEY_Tab), true, 'Tab traverses from the focused keyboard button on the live actor chain');
    assert.equal(focus, hud.record);
    assert.equal(dispatch(Clutter.KEY_ISO_Left_Tab), true);
    assert.equal(focus, hud.keyboardButton);
    assert.equal(dispatch(Clutter.KEY_Tab, Clutter.ModifierType.SHIFT_MASK), true);
    assert.equal(focus, hud.grip);
    assert.equal(dispatch(Clutter.KEY_F10, Clutter.ModifierType.SHIFT_MASK), true);
    assert.equal(hud.scaleMenu.visible, true);
    assert.equal(dispatch(Clutter.KEY_ISO_Left_Tab), true);
    assert.equal(focus.accessible_name, 'Increase HUD scale');
    assert.equal(dispatch(Clutter.KEY_Escape), true, 'the first Escape dismisses the scale menu');
    assert.equal(hud.scaleMenu.visible, false);
    assert.equal(hud.keyboard, 'focused', 'dismissing a focused scale menu keeps the keyboard visit active');
    assert.equal(focus, hud.grip);
    assert.deepEqual(commands, []);
    assert.equal(dispatch(Clutter.KEY_Tab), true, 'navigation still reaches ordinary HUD controls after dismissal');
    assert.equal(focus, hud.keyboardButton);
    assert.equal(dispatch(Clutter.KEY_Escape), true, 'Escape leaves an explicit keyboard visit from another control');
    assert.equal(focus, null);
    assert.equal(hud.keyboard, 'inactive');
    assert.deepEqual(commands, [[11, 'KeyboardControl', {action: 'leave', serial: 23}]]);
    delete globalThis.stage;
    delete globalThis.display;
}

const {Peer} = await import(peerEntry);
const views = [];
const peer = new Peer(state => views.push(state?.instance ?? null), {fixture: true});
await watcher.appeared(null, null, ':1.30');
assert.equal(views.at(-1), 'fixture');
watcher.vanished();
assert.equal(views.at(-1), null);
assert.deepEqual(busCalls.at(-1), ['Close', ':1.30', ['fixture-token']],
    'name loss must retire the old token even if its unique connection is still alive');
peer.destroy();
assert.equal(busCalls.filter(([method]) => method === 'Close').length, 1);

const actor = () => ({
    visible: false,
    hide() { this.visible = false; },
    show() { this.visible = true; },
    set_scale() {}, set_position() {}, set_size() {}, set_text() {}, set_label() {},
    queue_repaint() {}, get_child() { return null; },
});
const hudRoot = actor();
const otherChrome = actor();
const popupGroup = actor();
const modalGroup = actor();
const chromeChildren = [hudRoot, otherChrome, popupGroup, modalGroup];
function reorder(child, sibling, offset) {
    const index = chromeChildren.indexOf(child);
    assert.notEqual(index, -1, 'reorder an existing child');
    chromeChildren.splice(index, 1);
    const destination = sibling === null ? chromeChildren.length : chromeChildren.indexOf(sibling) + offset;
    chromeChildren.splice(destination, 0, child);
}
const chrome = {
    set_child_above_sibling: (child, sibling) => reorder(child, sibling, 1),
    set_child_below_sibling: (child, sibling) => reorder(child, sibling, 0),
};
hudRoot.get_parent = () => chrome;
popupGroup.get_parent = () => chrome;
const layout = Object.assign(Object.create(Hud.prototype), {
    state: null,
    reveal: 1, monitor: 0, raiseSerial: 0, raisePending: false,
    sizes: {compact: {w: 400, h: 40}, lecture: {w: 540, h: 40}},
    root: hudRoot, panel: actor(), dot: actor(), dotGlyph: actor(), grip: actor(), record: actor(),
    keyboardButton: actor(), meter: actor(), status: actor(), actions: Array.from({length: 4}, actor),
    detail: actor(), caption: actor(), speaker: actor(), warning: actor(), scaleMenu: actor(), edges: new Map(),
    ownsFocus: () => false, report() {},
});
globalThis.display = {get_monitor_in_fullscreen: () => false};
globalThis.top_window_group = popupGroup;
layout.present({visible: true, mode: 'Dictation', scale: 300, theme: 'dark', caption: 'caption', speaker: 'speaker', warning: 'warning'}, null);
assert.equal(hudRoot.visible, true);
assert.deepEqual(chromeChildren, [otherChrome, hudRoot, popupGroup, modalGroup],
    'first show raises the same actor without covering popups or modal dialogs');
assert.ok(layout.box.x >= -400 && layout.box.x + layout.box.w <= 0);
assert.ok(layout.box.y >= 0 && layout.box.y + layout.box.h <= 190.0001);
assert.deepEqual(layout.sizes.compact, {w: 400, h: 40}, 'fitting the work area must not overwrite preferred dimensions');
chrome.set_child_below_sibling(otherChrome, popupGroup);
layout.present({...layout.state, status: 'Ready'}, null);
assert.deepEqual(chromeChildren, [hudRoot, otherChrome, popupGroup, modalGroup], 'ordinary updates do not restack the HUD');
layout.present({...layout.state, raise: 1}, null);
assert.deepEqual(chromeChildren, [otherChrome, hudRoot, popupGroup, modalGroup], 'explicit Show raises within ordinary chrome');
chrome.set_child_below_sibling(otherChrome, popupGroup);
layout.present({...layout.state, status: 'Updated'}, null);
assert.deepEqual(chromeChildren, [hudRoot, otherChrome, popupGroup, modalGroup], 'one raise request is consumed once');
popupGroup.get_parent = () => null;
layout.present({...layout.state, raise: 2}, null);
assert.deepEqual(chromeChildren, [hudRoot, otherChrome, popupGroup, modalGroup], 'without a shared popup boundary, keep the current order');
delete globalThis.top_window_group;
delete globalThis.display;
hooks.deregister();
console.log('Packaged lifecycle, 115 ms hover versus one-second hold, constrained layout, and publisher name-loss cleanup passed.');
