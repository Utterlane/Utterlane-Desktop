// SPDX-License-Identifier: Apache-2.0
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import {FixturePeer, FixtureState, OPEN_CONFIRM_MS} from './fixture-state.js';
import {ARG_TYPES, FIXTURE_CAPABILITY, FIXTURE_NAME, FRAME_TYPES, IFACE, MAJOR, MINOR, PATH, STATE_TYPES, XML, isCounter}
    from './utterlane-hud@utterlane.github.io/protocol.js';
import {pack, sessionBus, unpack} from './utterlane-hud@utterlane.github.io/wire.js';

const SHELL = 'org.gnome.Shell';
const BROKER = 'org.freedesktop.DBus';
const now = () => GLib.get_monotonic_time() / 1000;
const loop = new GLib.MainLoop(null, false);
const bus = sessionBus();
const app = new FixtureState(GLib.uuid_string_random(), ARGV.includes('--dark') ? 'dark' : 'light',
    ARGV.includes('--lecture') ? 'Lecture' : 'Dictation');
let peer;
let confirmTimer = 0;
let timer = 0;
let exitCode = 0;

function broker(method, name, replyType) {
    return bus.call_sync(BROKER, '/org/freedesktop/DBus', BROKER, method, new GLib.Variant('(s)', [name]),
        new GLib.VariantType(replyType), Gio.DBusCallFlags.NO_AUTO_START, 1000, null).deepUnpack()[0];
}

function isShell(sender) {
    try {
        if (broker('GetNameOwner', SHELL, '(s)') !== sender)
            return false;
        const [shell, fixture] = [sender, bus.get_unique_name()]
            .map(owner => broker('GetConnectionCredentials', owner, '(a{sv})'));
        const uid = shell.UnixUserID?.deepUnpack();
        return uid !== undefined && uid === fixture.UnixUserID?.deepUnpack() && shell.ProcessID?.deepUnpack() > 0;
    } catch {
        return false;
    }
}

function revoke() {
    clearConfirmationTimer();
    peer = null;
    app.resetView();
}

function clearConfirmationTimer() {
    if (confirmTimer)
        GLib.Source.remove(confirmTimer);
    confirmTimer = 0;
}

function confirmPeer() {
    peer.confirm();
    clearConfirmationTimer();
}

function changed() {
    if (!peer?.confirmed || peer.pending ||
        (app.state.revision <= peer.revision && !(app.frame?.sequence > peer.sequence)))
        return;
    peer.pending = true;
    bus.emit_signal(peer.sender, PATH, IFACE, 'Changed', new GLib.Variant('(s)', [peer.session]));
}

function needsTick() {
    if (['recording', 'stop_tail'].includes(app.state.capture) || app.finalizing != null)
        return true;
    if (!app.state.visible || !app.view.mapped)
        return false;
    const expanded = !app.state.collapse || app.view.hover || app.view.hold || app.state.keyboardWanted;
    return !app.frame || app.reveal !== Number(expanded);
}

function schedule() {
    changed();
    if (!timer && needsTick()) {
        timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 17, () => {
            app.advance(now());
            changed();
            if (needsTick())
                return GLib.SOURCE_CONTINUE;
            timer = 0;
            return GLib.SOURCE_REMOVE;
        });
    }
}

function respond(invocation, signature, values) {
    invocation.return_value(new GLib.Variant(signature, values));
}

function bound(invocation, token) {
    if (peer?.accepts(invocation.get_sender(), token, now()))
        return true;
    invocation.return_dbus_error(`${IFACE}.Unavailable`, 'No authorized fixture session.');
    return false;
}

const object = Gio.DBusExportedObject.wrapJSObject(XML, {
    OpenAsync([major, minor, capabilities], invocation) {
        const sender = invocation.get_sender();
        if (major !== MAJOR || minor !== MINOR || !capabilities.includes(FIXTURE_CAPABILITY) || !isShell(sender)) {
            invocation.return_dbus_error(`${IFACE}.Unavailable`, 'No compatible Shell fixture peer.');
            return;
        }
        revoke();
        peer = new FixturePeer(sender, GLib.uuid_string_random(), now(), app.state.revision);
        confirmTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, OPEN_CONFIRM_MS, () => {
            confirmTimer = 0;
            revoke();
            return GLib.SOURCE_REMOVE;
        });
        respond(invocation, '(sa{sv})', [peer.session, pack(app.state, STATE_TYPES)]);
    },
    ReadAsync([token, revision, sequence], invocation) {
        if (!bound(invocation, token))
            return;
        if (![revision, sequence].every(isCounter) || revision > app.state.revision || sequence > app.frameSequence) {
            invocation.return_dbus_error(`${IFACE}.Unavailable`, 'Invalid HUD cursor.');
            return;
        }
        confirmPeer();
        const delta = app.read(revision, sequence);
        peer.revision = delta.state?.revision ?? revision;
        peer.sequence = delta.frame?.sequence ?? sequence;
        peer.pending = false;
        respond(invocation, '(a{sv}a{sv})', [pack(delta.state ?? {}, STATE_TYPES), pack(delta.frame ?? {}, FRAME_TYPES)]);
    },
    ReportViewAsync([token, mapped, width, hover, hold, keyboard, serial], invocation) {
        if (!bound(invocation, token))
            return;
        if (app.report({mapped, width, hover, hold, keyboard, serial}))
            confirmPeer();
        respond(invocation, '()', []);
        schedule();
    },
    CommandAsync([token, id, epoch, opcode, args], invocation) {
        if (!bound(invocation, token))
            return;
        if (!peer.confirmed) {
            respond(invocation, '(s)', ['unavailable']);
            return;
        }
        const result = app.command(id, epoch, opcode, unpack(args, ARG_TYPES), now());
        respond(invocation, '(s)', [result]);
        schedule();
    },
    CloseAsync([token], invocation) {
        if (!bound(invocation, token))
            return;
        revoke();
        respond(invocation, '()', []);
    },
});

object.export(bus, PATH);
const shellWatch = Gio.bus_watch_name_on_connection(bus, SHELL, Gio.BusNameWatcherFlags.NONE,
    (_bus, _name, owner) => {
        if (peer && peer.sender !== owner)
            revoke();
    }, () => revoke());
const ownerId = Gio.bus_own_name_on_connection(bus, FIXTURE_NAME, Gio.BusNameOwnerFlags.DO_NOT_QUEUE,
    () => print(`Synthetic HUD fixture ready (PID ${new Gio.Credentials().get_unix_pid()}).`),
    () => {
        printerr('Could not retain the synthetic HUD fixture bus name.');
        exitCode = 1;
        loop.quit();
    });

// Only the explicit fixture operator can use these controls. They do not register or simulate keyboard input.
const controls = [
    GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, 1, () => { // SIGHUP: simulate workspace Show HUD.
        app.update({visible: true});
        schedule();
        return GLib.SOURCE_CONTINUE;
    }),
    GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, 10, () => { // SIGUSR1 on the proposed Linux x86_64 host.
        if (peer && app.state.visible && app.view.mapped) {
            app.update({keyboardWanted: true, keyboardSerial: app.state.keyboardSerial + 1});
            schedule();
        }
        return GLib.SOURCE_CONTINUE;
    }),
    GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, 2, () => {
        loop.quit();
        return GLib.SOURCE_CONTINUE;
    }),
    GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, 15, () => {
        loop.quit();
        return GLib.SOURCE_CONTINUE;
    }),
];

loop.run();
for (const source of controls)
    GLib.Source.remove(source);
clearConfirmationTimer();
if (timer)
    GLib.Source.remove(timer);
Gio.bus_unwatch_name(shellWatch);
Gio.bus_unown_name(ownerId);
object.unexport();
if (exitCode)
    throw new Error('Synthetic fixture stopped without the bus name.');
