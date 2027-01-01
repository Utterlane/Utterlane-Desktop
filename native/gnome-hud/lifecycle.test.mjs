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
        KEY_Tab: 5, KEY_ISO_Left_Tab: 6, KEY_Escape: 7, KEY_F10: 8, KEY_Menu: 9, KEY_Return: 10, KEY_space: 11,
        ModifierType: {SHIFT_MASK: 1},
        EventType: {BUTTON_RELEASE: 1, MOTION: 2, TOUCH_UPDATE: 3, TOUCH_END: 4, TOUCH_CANCEL: 5, KEY_PRESS: 6,
            BUTTON_PRESS: 7, KEY_RELEASE: 8},
        PickMode: {REACTIVE: 1},
        FixedLayout: class {},
    },
    GLib: {
        PRIORITY_DEFAULT: 0,
        SOURCE_REMOVE: false,
        SOURCE_CONTINUE: true,
        get_monotonic_time: () => elapsed * 1000,
        Variant: class { constructor(_signature, value) { this.value = value; } },
        timeout_add(_priority, delay, callback) {
            timers.set(++nextTimer, {at: elapsed + delay, delay, callback});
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
    for (const [id, timer] of [...timers]) {
        if (timer.at <= elapsed) {
            if (timer.callback() === true && timers.has(id))
                timer.at = elapsed + timer.delay;
            else
                timers.delete(id);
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
        disconnect() {}
        contains(actor) { return actor === this || Boolean(actor?.parent && this.contains(actor.parent)); }
        grab_key_focus() {
            assert.ok(this.visible && this.reactive && this.can_focus, 'keyboard traversal must not target an inert or hidden control');
            global.stage.set_key_focus(this);
        }
        hide() { this.visible = false; }
        show() { this.visible = true; }
        destroy() { this.hide(); }
        get_parent() { return this.parent; }
        get_child() { return this.child; }
        set_label(label) { this.label = label; }
        set_scale(x, y) { this.scaleX = x; this.scaleY = y; }
        set_position(x, y) { this.x = x; this.y = y; }
        set_size(w, h) { this.width = w; this.height = h; }
        get_transformed_position() {
            if (!this.parent)
                return [this.x, this.y];
            const [x, y] = this.parent.get_transformed_position();
            return [x + this.x, y + this.y];
        }
        get_transformed_size() { return [this.width, this.height]; }
        set_text(text) { this.text = text; }
        queue_repaint() { this.repaints = (this.repaints ?? 0) + 1; }
        set_clip_to_allocation() {}
    }
    for (const type of ['Widget', 'Button', 'DrawingArea', 'Label', 'BoxLayout'])
        Stub[type] = Actor;
    Stub.EllipsizeMode = {NONE: 0};
    for (const source of [Main.layoutManager, Main.sessionMode, Main.overview]) {
        source.connect = () => 1;
        source.disconnect = () => {};
    }
    Main.layoutManager.addChrome = () => {};
    Main.layoutManager.removeChrome = () => {};
    Main.layoutManager.primaryIndex = 0;
    globalThis.display = {connect() {}, disconnect() {}, get_monitor_in_fullscreen: () => false};
    let focus = null;
    let focusChanged;
    let captured = null;
    globalThis.stage = {
        connect(signal, callback) {
            if (signal === 'notify::key-focus')
                focusChanged = callback;
            if (signal === 'captured-event')
                captured = callback;
            return signal;
        },
        disconnect(signal) { if (signal === 'captured-event') captured = null; },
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
    let currentEvent = null;
    Clutter.get_current_event = () => currentEvent;
    const withEvent = (event, action) => {
        const previous = currentEvent;
        currentEvent = event;
        try {
            return action();
        } finally {
            currentEvent = previous;
        }
    };
    const stockClick = (actor, event = null) =>
        withEvent(event, () => actor.handlers.get('clicked')?.(actor, 1));
    let pressedKey = null;
    const dispatch = (key, modifiers = 0, type = Clutter.EventType.KEY_PRESS) => {
        const event = {type: () => type, get_key_symbol: () => key, get_state: () => modifiers};
        const chain = [];
        for (let actor = focus; actor; actor = actor.parent) {
            // The installed Clutter dispatcher omits nonreactive ancestors.
            if (actor.reactive)
                chain.push(actor);
        }
        return withEvent(event, () => {
            if (chain.slice().reverse().some(actor => actor.handlers.get('captured-event')?.(actor, event)))
                return true;
            // St.Button activates on a matching Return/Space release while it still owns focus.
            if ([Clutter.KEY_Return, Clutter.KEY_space].includes(key) && focus?.handlers.has('clicked')) {
                if (type === Clutter.EventType.KEY_PRESS)
                    pressedKey = {actor: focus, key};
                else if (type === Clutter.EventType.KEY_RELEASE && pressedKey?.actor === focus && pressedKey.key === key) {
                    pressedKey = null;
                    stockClick(focus, event);
                }
                return true;
            }
            return chain.some(actor => actor.handlers.get('key-press-event')?.(actor, event));
        });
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

    // The installed renderer handles the real grip signals; only the Shell actors, clock and publisher are substituted.
    const originalMonitors = Main.layoutManager.monitors;
    Main.layoutManager.monitors = [{x: -400, y: 0, width: 1000, height: 700}];
    const moving = new Hud();
    const reports = [];
    commands.length = 0;
    moving.peer = {
        report(...args) { reports.push(args); },
        async command(...call) { commands.push(call); },
    };
    const state = {visible: true, mode: 'Dictation', scale: 100, theme: 'light', capture: 'idle',
        elapsed: 0, epoch: 12, status: 'Ready', progressKind: 'unavailable', keyboardWanted: false};
    moving.present(state, {reveal: 1});
    const editor = new Actor();
    global.stage.set_key_focus(editor);
    const center = actor => {
        const [x, y] = actor.get_transformed_position();
        return [x + actor.width / 2, y + actor.height / 2];
    };
    let pickedHud = moving;
    global.stage.get_actor_at_pos = (_mode, x, y) => pickedHud.panel.children.find(actor => {
        if (!actor.visible || !actor.reactive)
            return false;
        const [left, top] = actor.get_transformed_position();
        return x >= left && x < left + actor.width && y >= top && y < top + actor.height;
    }) ?? null;
    let pointer = center(moving.grip);
    let pointerQueries = 0;
    globalThis.get_pointer = () => { pointerQueries++; return [...pointer, 0]; };
    const deliver = (actor, type, button = 1, device = 'mouse A') => {
        const event = {type: () => type, get_button: () => button, get_source_device: () => device,
            get_coords: () => pointer};
        return captured?.(global.stage, event) ||
            actor.handlers.get(type === Clutter.EventType.BUTTON_PRESS ? 'button-press-event' : 'button-release-event')?.(actor, event);
    };
    const down = (actor, button, device) => deliver(actor, Clutter.EventType.BUTTON_PRESS, button, device);
    const up = (actor, button, device) => deliver(actor, Clutter.EventType.BUTTON_RELEASE, button, device);
    const tick = () => advance(elapsed + 40);
    const original = {...moving.box};
    down(moving.grip);
    const cancel = moving.panel.children.find(actor => actor.label === 'Cancel');
    assert.equal(cancel?.visible, true, 'primary grip press exposes a visible Cancel action without waiting for release');
    assert.equal(reports.at(-1)[3], true, 'preview holds the expanded panel through the existing publisher report');
    assert.deepEqual(moving.box, original);
    assert.equal(moving.anchor, undefined, 'pickup does not commit an anchor');
    assert.equal(captured, null, 'placement does not install an owning stage gesture');
    moving.present(state, {reveal: 0.8});
    assert.equal(moving.panel.visible, true, 'an in-flight collapse frame cannot hide Place or Cancel');
    assert.deepEqual(moving.box, original);
    moving.present(state, {reveal: 1});
    for (const order of [['mouse A', 'mouse B'], ['mouse B', 'mouse A']]) {
        // A second physical button transition may be suppressed by Mutter. Start each
        // order with a new pickup, and give the renderer only the modeled deliveries.
        for (const device of order)
            up(moving.grip, 1, device);
        assert.equal(cancel.visible, true, 'no delivered release order places or cancels the preview');
        assert.equal(moving.anchor, undefined);
        pointer = center(cancel);
        down(moving.grip);
        assert.equal(cancel.visible, true, 'a press physically over Cancel must not Place when delivery stays on the grip');
        assert.equal(moving.anchor, undefined, 'implicit targeting cannot commit a preview');
        pointer = center(moving.grip);
        down(cancel);
        assert.equal(cancel.visible, true, 'Cancel ignores press delivery retained from another position');
        pointer = center(cancel);
        down(cancel);
        assert.equal(cancel.visible, false);
        pointer = center(moving.grip);
        down(moving.grip);
    }
    up(moving.grip, 3);
    pointer = [590, 1];
    tick();
    assert.equal(moving.box.x, 200, 'preview follows outside the grip and clamps to the right edge');
    assert.equal(moving.box.y, 0, 'preview clamps to the upper work-area edge');
    assert.equal(moving.anchor, undefined, 'motion does not save the preview');
    assert.equal(focus, editor, 'pointer placement leaves an external focus owner alone');
    const preview = {...moving.box};
    pointer = center(cancel);
    tick();
    assert.deepEqual(moving.box, preview, 'Cancel is reachable without the clamped panel moving away');
    down(cancel);
    assert.deepEqual(moving.box, original, 'Cancel restores the original position');
    assert.equal(cancel.visible, false);
    assert.equal(reports.at(-1)[3], false, 'Cancel clears the publisher hold');
    const afterCancel = pointerQueries;
    tick();
    assert.equal(pointerQueries, afterCancel, 'Cancel stops sampling');
    assert.equal(reports.at(-1)[2], false, 'restoring the HUD away from the pointer leaves it eligible for collapse');
    moving.present(state, {reveal: 0});
    const crossing = {get_related: () => null};
    moving.dot.handlers.get('enter-event')(moving.dot, crossing);
    const entered = elapsed;
    advance(entered + 114);
    assert.equal(reports.at(-1)[2], false);
    advance(entered + 115);
    assert.equal(reports.at(-1)[2], true, 'hover reopens after placement with the original 115 ms delay');
    assert.deepEqual(commands, [], 'hover does not Record');
    moving.present(state, {reveal: 1});

    pointer = center(moving.grip);
    down(moving.grip);
    pointer = [590, 1];
    tick();
    pointer = center(moving.grip);
    tick();
    assert.deepEqual(moving.box, preview, 'Place stays under a reachable hit target at the clamp');
    up(moving.grip, 1, 'mouse B');
    assert.equal(moving.anchor, undefined, 'a lone release on Place cannot commit');
    down(moving.grip, 1, 'mouse B');
    assert.equal(cancel.visible, false);
    assert.deepEqual(moving.anchor, {x: 400, y: 20}, 'fresh Place commits the displayed clamped anchor');
    up(moving.grip, 1, 'mouse A');
    up(moving.grip, 1, 'mouse B');
    assert.deepEqual(moving.box, preview);
    assert.equal(reports.at(-1)[3], false);
    assert.deepEqual(commands, [], 'pick up, place and cancel are local geometry and never Record');
    assert.equal(timers.size, 0, 'placing leaves no pointer sampler running');

    const prepareInterruption = () => {
        const committed = {...moving.box};
        pointer = center(moving.grip);
        down(moving.grip);
        pointer = [-399, 680];
        tick();
        assert.notDeepEqual(moving.box, committed);
        assert.equal(cancel.visible, true);
    };
    for (const hidden of [{...state, visible: false}, null]) {
        prepareInterruption();
        moving.present(hidden, null);
        up(moving.grip);
        assert.equal(moving.root.visible, false);
        assert.equal(cancel.visible, false);
        assert.equal(timers.size, 0);
        moving.present(state, {reveal: 1});
        assert.deepEqual(moving.box, preview, 'Hide or detach discards only the speculative move');
    }
    moving.sizes.compact.w = 260;
    moving.present({...state}, {reveal: 1});
    const narrowCommitted = {...moving.box};
    pointer = center(moving.grip);
    down(moving.grip);
    pointer = [0, 300];
    tick();
    const narrowPreview = {...moving.box};
    const hide = moving.actions.at(-1);
    const [hideX, hideY] = center(hide);
    for (let y = narrowPreview.y + 20; y <= hideY; y++) {
        pointer = [hideX, y];
        tick();
        assert.deepEqual(moving.box, narrowPreview, 'the narrow HUD must park on approach to its lower Hide control');
    }
    hide.handlers.get('clicked')();
    assert.deepEqual(moving.box, narrowCommitted, 'the visible Hide action cancels without waiting for publisher reply');
    assert.deepEqual(commands, [[12, 'Hide', {}]]);
    moving.sizes.compact.w = 400;
    moving.present(state, {reveal: 1});
    Main.layoutManager.monitors.push({x: 600, y: 0, width: 900, height: 700});
    globalThis.display.get_monitor_in_fullscreen = index => index === 1;
    pointer = center(moving.grip);
    down(moving.grip);
    pointer = [800, 300];
    tick();
    moving.present(state, {reveal: 1});
    assert.equal(moving.root.visible, true, 'a fullscreen preview target cannot hide the HUD on its ordinary committed monitor');
    assert.deepEqual(moving.box, preview);
    assert.equal(cancel.visible, false);
    assert.equal(timers.size, 0);
    globalThis.display.get_monitor_in_fullscreen = () => false;

    moving.present({...state, capture: 'recording', epoch: 13}, {reveal: 1});
    pointer = center(moving.grip);
    down(moving.grip);
    pointer = center(moving.record);
    tick();
    assert.deepEqual(commands, [[12, 'Hide', {}]], 'placement leaves an active take alone');
    down(moving.record);
    up(moving.record);
    assert.deepEqual(commands, [[12, 'Hide', {}], [13, 'Stop', {}]], 'the separate Stop command still works during placement');
    pointer = center(cancel);
    down(cancel);
    moving.present(state, {reveal: 1});
    const east = moving.edges.get('e');
    pointer = center(east);
    down(east);
    pointer = [pointer[0] - 60, pointer[1]];
    captured(global.stage, {type: () => Clutter.EventType.MOTION,
        get_source_device: () => 'mouse A', get_coords: () => pointer});
    up(east);
    assert.equal(moving.box.w, 340, 'ordinary edge resize remains available after placement');
    assert.deepEqual(commands, [[12, 'Hide', {}], [13, 'Stop', {}]]);

    prepareInterruption();
    moving.destroy();
    assert.equal(timers.size, 0, 'disable removes the active placement sampler');
    assert.deepEqual(moving.anchor, {x: 370, y: 20});
    assert.equal(focus, editor);

    // Exercise ordinary St activation and the explicit HUD visit independently of pointer confirmation.
    const accessible = new Hud();
    pickedHud = accessible;
    const request = {...state, keyboardWanted: true, keyboardSerial: 31};
    commands.length = 0;
    accessible.peer = {report() {}, async command(...call) { commands.push(call); }};
    accessible.present(state, {reveal: 1});
    const startAccessiblePreview = (x, y) => {
        pointer = center(accessible.grip);
        down(accessible.grip);
        pointer = [x, y];
        tick();
        return {...accessible.box};
    };
    const keyedPosition = startAccessiblePreview(590, 1);
    assert.equal(focus, editor, 'pointer pickup does not take focus even when the controls can be activated by keyboard');
    stockClick(accessible.keyboardButton);
    assert.deepEqual(commands.splice(0), [[12, 'KeyboardControl', {action: 'enter'}]]);
    accessible.present(request, {reveal: 1});
    assert.equal(focus, accessible.keyboardButton);
    const back = () => dispatch(Clutter.KEY_ISO_Left_Tab);
    const tab = () => dispatch(Clutter.KEY_Tab);
    const releaseKey = key => dispatch(key, 0, Clutter.EventType.KEY_RELEASE);
    back();
    if (focus !== accessible.grip)
        back();
    assert.equal(focus, accessible.grip);
    dispatch(Clutter.KEY_Return);
    for (const device of ['mouse B', 'mouse A']) {
        up(accessible.grip, 1, device);
        stockClick(accessible.grip, {type: () => Clutter.EventType.BUTTON_RELEASE, get_source_device: () => device});
        assert.equal(accessible.anchor, undefined, 'stock pointer clicked cannot Place even during an intentional key activation');
    }
    releaseKey(Clutter.KEY_Return);
    assert.equal(accessible.grip.label, '↕', 'normal Return activation places the focused preview');
    assert.deepEqual(accessible.box, keyedPosition);
    assert.deepEqual(accessible.anchor, {x: 400, y: 20});
    assert.equal(accessible.keyboard, 'focused');
    stockClick(accessible.grip, {type: () => Clutter.EventType.BUTTON_RELEASE});
    assert.equal(accessible.scaleMenu.visible, false, 'a late Place release does not open the normal grip menu');
    tab();
    assert.equal(focus, accessible.keyboardButton, 'hidden Cancel is skipped immediately after placing');
    back();
    assert.equal(focus, accessible.grip);
    startAccessiblePreview(-399, 680);
    const cancelControl = accessible.panel.children.find(actor => actor.label === 'Cancel');
    tab();
    assert.equal(focus, cancelControl, 'forward traversal reaches the visible Cancel');
    tab();
    assert.equal(focus, accessible.keyboardButton);
    accessible.present({...request, capture: 'requesting'}, {reveal: 1});
    tab();
    assert.equal(focus, accessible.modeButton, 'the focusable recording mode control stays in the tab order');
    tab();
    assert.equal(focus, accessible.actions[0], 'the inert Record control is skipped without leaving the visit');
    back();
    assert.equal(focus, accessible.modeButton);
    back();
    assert.equal(focus, accessible.keyboardButton);
    back();
    assert.equal(focus, cancelControl, 'reverse traversal reaches the visible Cancel');
    stockClick(cancelControl, {type: () => Clutter.EventType.BUTTON_RELEASE});
    assert.equal(cancelControl.visible, true, 'a pointer release cannot replace deliberate Cancel activation');
    dispatch(Clutter.KEY_space);
    releaseKey(Clutter.KEY_space);
    assert.deepEqual(accessible.box, keyedPosition, 'normal Space on Cancel restores the committed position');
    assert.equal(focus, accessible.grip, 'Cancel returns focus within the already active visit before disappearing');
    assert.equal(accessible.keyboard, 'focused');
    startAccessiblePreview(-399, 680);
    tab();
    assert.equal(focus, cancelControl);
    accessible.present(request, {reveal: 0.8});
    dispatch(Clutter.KEY_Escape);
    assert.deepEqual(accessible.box, keyedPosition, 'first Escape cancels the preview despite an in-flight collapse frame');
    assert.equal(focus, accessible.grip);
    assert.deepEqual(commands, [], 'cancelling while focused never requests an editor retarget or keyboard leave');
    dispatch(Clutter.KEY_Escape);
    assert.equal(focus, null, 'second Escape releases HUD focus instead of assigning the editor explicitly');
    assert.deepEqual(commands.splice(0), [[12, 'KeyboardControl', {action: 'leave', serial: 31}]]);
    accessible.present(state, {reveal: 1});
    global.stage.set_key_focus(editor);
    const assistivePosition = startAccessiblePreview(-399, 680);
    stockClick(accessible.grip);
    assert.deepEqual(accessible.box, assistivePosition, 'direct activation of the visible St button places the preview');
    assert.equal(timers.size, 0, 'successful assistive activation ends placement');
    assert.equal(focus, editor, 'direct activation does not move the editor focus');
    assert.deepEqual(commands, []);
    accessible.destroy();

    {
        const controls = new Hud();
        const calls = [];
        const reports = [];
        controls.peer = {
            report(...args) { reports.push(args); },
            async command(...call) { calls.push(call); },
        };
        const base = {
            visible: true, epoch: 12, revision: 1, mode: 'Dictation', scale: 100, theme: 'light',
            capture: 'recording', status: 'Recording', elapsed: 5, progressKind: 'unavailable',
            keyboardWanted: false, keyboardSerial: 0, cancelArmed: false,
        };
        controls.present(base, {reveal: 1});
        assert.equal(controls.cancel.visible, true);
        assert.equal(controls.cancel.reactive, true);
        assert.equal(controls.cancel.accessible_name, 'Cancel recording');
        assert.equal(controls.actions.at(-1).accessible_name, 'Hide controls — recording continues');
        assert.equal(controls.record.style_class.includes('utterlane-recording'), true);
        assert.equal(controls.record.accessible_name, 'Stop recording');
        stockClick(controls.cancel);
        assert.deepEqual(calls.splice(0), [[12, 'CancelRecording', {}]]);
        // Armed state is announced by the publisher and leaving the control disarms it.
        controls.present({...base, revision: 2, cancelArmed: true, warning: 'Click again to cancel recording within 2 s'}, {reveal: 1});
        assert.equal(controls.cancel.style_class.includes('utterlane-cancel-armed'), true);
        controls.cancel.handlers.get('leave-event')();
        assert.deepEqual(calls.splice(0), [[12, 'CancelRecordingDisarm', {}]]);
        controls.present({...base, revision: 3}, {reveal: 1});
        // The mode label opens the same live list and disables Lecture with a reason.
        controls.toggleModes();
        assert.equal(controls.modeMenu.visible, true);
        assert.equal(reports.at(-1)[3], true, 'an open mode menu holds the HUD through the publisher report');
        const lecture = controls.modeButtons[3];
        assert.equal(lecture.reactive, false);
        assert.equal(lecture.label, 'Lecture — stop first');
        assert.match(lecture.accessible_name, /Stop recording first/);
        assert.equal(controls.modeReason.visible, true);
        controls.hover(false, {get_related: () => null});
        assert.equal(controls.modeMenu.visible, false, 'leaving the HUD closes a pointer-opened mode menu');
        controls.toggleModes();
        assert.equal(controls.modeMenu.visible, true);
        stockClick(controls.modeButtons[1]);
        assert.deepEqual(calls.splice(0), [[12, 'Mode', {index: 1}]]);
        assert.equal(controls.modeMenu.visible, false);
        assert.equal(reports.at(-1)[3], false, 'closing the mode menu releases the hold');
        // Opening and closing the mode menu through the grip relayouts both ways, so its
        // reserved output row never survives a hidden menu.
        const closedHeight = controls.box.h;
        controls.toggleModes();
        assert.ok(controls.box.h > closedHeight, 'opening the mode menu reserves a row');
        controls.toggleScale();
        assert.equal(controls.modeMenu.visible, false);
        assert.equal(controls.scaleMenu.visible, true);
        assert.equal(controls.box.h, closedHeight, 'closing the mode menu with the grip relayouts the HUD');
        controls.toggleScale();
        assert.equal(controls.scaleMenu.visible, false);
        // The drawn Cancel glyph follows theme and armed ink and clears stale hover on hide.
        const cancelGlyph = controls.cancel.get_child();
        assert.ok(cancelGlyph, 'Cancel uses a painted icon');
        cancelGlyph.repaints = 0;
        controls.present({...base, revision: 10, theme: 'dark', cancelArmed: true}, {reveal: 1});
        assert.ok(cancelGlyph.repaints > 0, 'a theme or armed transition repaints the Cancel glyph');
        const settled = cancelGlyph.repaints;
        controls.present({...base, revision: 11, theme: 'dark', cancelArmed: true}, {reveal: 1});
        assert.equal(cancelGlyph.repaints, settled, 'unrelated state updates do not repaint the Cancel glyph');
        controls.present({...base, revision: 12, theme: 'dark', cancelArmed: false}, {reveal: 1});
        assert.ok(cancelGlyph.repaints > settled, 'disarming repaints the Cancel glyph');
        controls.cancelHovered = true;
        const beforeHide = cancelGlyph.repaints;
        controls.present({...base, revision: 13, visible: false, theme: 'dark'}, null);
        assert.equal(controls.cancelHovered, false, 'hiding the HUD clears Cancel hover state');
        assert.ok(cancelGlyph.repaints > beforeHide, 'hiding repaints the Cancel glyph without its hover tint');
        // Keyboard visit: Tab reaches the mode button, Return/Space opens the list, focus
        // stays within the list and returns to the mode button when it closes.
        const keyboardState = {...base, revision: 14, keyboardWanted: true, keyboardSerial: 41};
        controls.present(keyboardState, {reveal: 1});
        assert.equal(controls.keyboard, 'focused');
        assert.equal(focus, controls.keyboardButton);
        tab();
        assert.equal(focus, controls.record);
        tab();
        assert.equal(focus, controls.modeButton, 'Tab reaches the focusable mode button');
        assert.equal(controls.modeButton.can_focus, true);
        dispatch(Clutter.KEY_Return);
        releaseKey(Clutter.KEY_Return);
        assert.equal(controls.modeMenu.visible, true, 'Return activates the mode button');
        assert.equal(reports.at(-1)[3], true);
        tab();
        assert.equal(focus, controls.modeButtons[0]);
        tab();
        assert.equal(focus, controls.modeButtons[1]);
        tab();
        assert.equal(focus, controls.modeButtons[2]);
        tab();
        assert.equal(focus, controls.modeButtons[4], 'the disabled Lecture entry is skipped in keyboard traversal');
        dispatch(Clutter.KEY_Escape);
        assert.equal(controls.modeMenu.visible, false);
        assert.equal(focus, controls.modeButton, 'closing the mode menu returns focus to its trigger');
        assert.equal(controls.keyboard, 'focused', 'closing the menu keeps the keyboard visit alive');
        dispatch(Clutter.KEY_space);
        releaseKey(Clutter.KEY_space);
        assert.equal(controls.modeMenu.visible, true, 'Space activates the mode button');
        tab();
        tab();
        assert.equal(focus, controls.modeButtons[1]);
        const modeCalls = calls.length;
        dispatch(Clutter.KEY_Return);
        releaseKey(Clutter.KEY_Return);
        assert.equal(controls.modeMenu.visible, false);
        assert.equal(focus, controls.modeButton, 'selecting a mode returns focus to the trigger');
        assert.deepEqual(calls.slice(modeCalls), [[12, 'Mode', {index: 1}]]);
        assert.equal(controls.keyboard, 'focused');
        // Idle uses the amber token and hides Cancel; the collapsed dot keeps its own CSS token.
        controls.present({...base, revision: 15, capture: 'idle', mode: 'Meeting'}, {reveal: 1});
        assert.equal(controls.cancel.visible, false);
        assert.equal(controls.record.style_class.includes('utterlane-recording'), false);
        assert.equal(controls.record.style_class.includes('utterlane-record'), true);
        // Opening (starting) exposes the normal Stop action and the real service status,
        // without recording colors, elapsed timer, waveform or active-recording styling.
        controls.present({...base, revision: 16, capture: 'starting', mode: 'Dictation',
            status: 'Opening sources; awaiting first saved audio block', elapsed: 0}, {reveal: 1});
        assert.equal(controls.record.label, '■');
        assert.equal(controls.record.accessible_name, 'Stop recording');
        assert.equal(controls.record.tooltip_text, 'Stop recording');
        assert.equal(controls.record.reactive, true);
        assert.equal(controls.record.style_class.includes('utterlane-recording'), false);
        assert.equal(controls.status.text, 'Dictation');
        assert.equal(controls.detail.text, 'Opening sources; awaiting first saved audio block');
        assert.equal(controls.cancel.visible, true);
        calls.splice(0);
        stockClick(controls.record);
        assert.deepEqual(calls.splice(0), [[12, 'Stop', {}]]);
        controls.present({...base, revision: 17, capture: 'starting', mode: 'Lecture',
            status: 'Opening Lecture sources · no audio or captions retained', elapsed: 0}, {reveal: 1});
        assert.equal(controls.record.accessible_name, 'Stop recording');
        assert.equal(controls.record.reactive, true);
        assert.equal(controls.status.text, 'Lecture');
        assert.equal(controls.detail.text, 'Opening Lecture sources · no audio or captions retained');
        assert.equal(controls.modeButtons[0].reactive, false, 'opening keeps live mode protection');
        stockClick(controls.record);
        assert.deepEqual(calls.splice(0), [[12, 'Stop', {}]]);
        // The collapsed dot exposes the same dynamic action name as the opcode it sends.
        for (const [capture, expectedOpcode, expectedName] of [
            ['idle', 'Record', 'Start recording'],
            ['starting', 'Stop', 'Stop recording'],
            ['recording', 'Stop', 'Stop recording'],
        ]) {
            controls.present({...base, revision: 18, capture, status: capture === 'idle' ? 'Ready' : 'Opening',
                elapsed: 0}, {reveal: 0});
            assert.equal(controls.dot.accessible_name, expectedName, `${capture}: collapsed dot accessible name`);
            calls.splice(0);
            const [x, y] = controls.dot.get_transformed_position();
            const [w, h] = controls.dot.get_transformed_size();
            const point = [x + w / 2, y + h / 2];
            const device = 'dot pointer';
            const press = controls.dot.handlers.get('button-press-event');
            assert.equal(press(controls.dot, {get_button: () => 1, get_coords: () => point,
                get_source_device: () => device}), Clutter.EVENT_STOP);
            assert.equal(controls.press.opcode, expectedOpcode, `${capture}: collapsed dot opcode`);
            assert.equal(controls.gesture({
                type: () => Clutter.EventType.BUTTON_RELEASE,
                get_coords: () => point, get_button: () => 1, get_source_device: () => device,
            }), Clutter.EVENT_STOP);
            assert.deepEqual(calls.splice(0), [[12, expectedOpcode, {}]],
                `${capture}: collapsed dot sends its advertised action`);
        }
        controls.destroy();
    }

    Main.layoutManager.monitors = originalMonitors;
    delete globalThis.get_pointer;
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
    visible: false, text: '', x: 0, y: 0, width: 0, height: 0,
    hide() { this.visible = false; },
    show() { this.visible = true; },
    set_scale() {}, set_position(x, y) { this.x = x; this.y = y; },
    set_size(w, h) { this.width = w; this.height = h; },
    set_text(text) { this.text = text; }, set_label(label) { this.label = label; },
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
    cancel: actor(), modeButton: actor(), modeMenu: actor(), modeButtons: [], modeReason: actor(),
    cancelActive: false, capturing: false,
    detail: actor(), progressReason: actor(), caption: actor(), speaker: actor(), warning: actor(),
    scaleMenu: actor(), edges: new Map(), ownsFocus: () => false, report() {},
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
const reason = 'Reprocessing audio: live segments could not be joined reliably.';
layout.present({...layout.state, capture: 'idle', progressKind: 'measured', fraction: 0.5, eta: 12,
    progressTitle: 'Reprocessing audio', progressReason: reason, replay: true, status: 'Working'}, null);
assert.equal(layout.status.text, 'Reprocessing audio');
assert.equal(layout.detail.text, '50% · ≈ 12s left');
assert.equal(layout.progressReason.text, reason);
assert.equal(layout.progressReason.visible, true);
assert.equal(layout.modeButton.y, 7, 'replay reason keeps the mode label in a separate status row inside the control bar');
assert.ok(layout.progressReason.y > layout.modeButton.y, 'reason wraps below the control row rather than overlapping the bar');
layout.present({...layout.state, capture: 'idle', progressKind: 'stale', fraction: 0.5,
    eta: undefined, progressTitle: 'Transcribing', progressReason: undefined, replay: false,
    status: 'Working'}, null);
assert.equal(layout.status.text, 'Transcribing');
assert.ok(layout.detail.text.startsWith('50%'), layout.detail.text);
assert.ok(layout.detail.text.includes('Estimate unavailable'), layout.detail.text);
delete globalThis.top_window_group;
delete globalThis.display;
hooks.deregister();
console.log('Packaged lifecycle, 115 ms hover versus one-second hold, pointer and keyboard placement, constrained layout, and publisher name-loss cleanup passed.');
