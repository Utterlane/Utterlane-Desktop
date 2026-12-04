// SPDX-License-Identifier: Apache-2.0
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {registerHooks} from 'node:module';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';

const installed = process.argv[2];
const entry = pathToFileURL(join(installed, 'extension.js')).href;
const hudEntry = pathToFileURL(join(installed, 'hud.js')).href;
const trace = [];
let currentPeer;
let failPeer = false;
let failHud = false;
const profile = JSON.parse(readFileSync(join(installed, 'profile.json'), 'utf8'));
const timers = new Map();
let elapsed = 0;
let nextTimer = 0;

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
    Clutter: {EVENT_PROPAGATE: false, KEY_Left: 1, KEY_Right: 2, KEY_Up: 3, KEY_Down: 4},
    GLib: {
        PRIORITY_DEFAULT: 0,
        SOURCE_REMOVE: false,
        timeout_add(_priority, delay, callback) {
            timers.set(++nextTimer, {at: elapsed + delay, callback});
            return nextTimer;
        },
        Source: {remove: id => timers.delete(id)},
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
const target = {panel: {visible: false}, root: {visible: true}, scaleMenu: {hide() {}}, report() {}};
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
hover(false);
hover(true);
advance(229);
hover(false);
advance(230);
assert.equal(target.hovered, false, 'leaving before 115 ms cancels the pending reveal');
assert.equal(timers.size, 0);

const actor = () => ({hide() {}, show() {}, set_scale() {}, set_position() {}, set_size() {}});
const layout = Object.assign(Object.create(Hud.prototype), {
    state: {visible: true, mode: 'Dictation', scale: 300, theme: 'dark', caption: 'caption', speaker: 'speaker', warning: 'warning'},
    reveal: 1, monitor: 0,
    sizes: {compact: {w: 400, h: 40}, lecture: {w: 540, h: 40}},
    root: actor(), panel: actor(), dot: actor(), dotGlyph: actor(), grip: actor(), record: actor(),
    keyboardButton: actor(), meter: actor(), status: actor(), actions: Array.from({length: 4}, actor),
    detail: actor(), caption: actor(), speaker: actor(), warning: actor(), scaleMenu: actor(), edges: new Map(),
    enterKeyboard() {}, report() {},
});
globalThis.display = {get_monitor_in_fullscreen: () => false};
layout.layout();
assert.ok(layout.box.x >= -400 && layout.box.x + layout.box.w <= 0);
assert.ok(layout.box.y >= 0 && layout.box.y + layout.box.h <= 190.0001);
assert.deepEqual(layout.sizes.compact, {w: 400, h: 40}, 'fitting the work area must not overwrite preferred dimensions');
delete globalThis.display;
hooks.deregister();
console.log('Packaged entry point: disabled on import; enable, disable, repeated calls, stale callbacks, reload, and unavailable components passed. HUD: 115 ms hover and constrained layout passed.');
