// SPDX-License-Identifier: Apache-2.0
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import {ARG_TYPES, CAPABILITY, FIXTURE_CAPABILITY, FIXTURE_NAME, FRAME_TYPES, IFACE, MAJOR, MINOR, NAME, PATH,
    Presentation, STATE_TYPES} from './protocol.js';
import {verifyPublisher} from './endpoint.js';
import {call, pack, sessionBus, unpack} from './wire.js';

export class Peer {
    constructor(render, profile) {
        this.render = render;
        this.profile = profile;
        this.bus = sessionBus();
        this.model = new Presentation();
        this.watch = Gio.bus_watch_name_on_connection(this.bus, profile.fixture ? FIXTURE_NAME : NAME,
            Gio.BusNameWatcherFlags.NONE,
            (_bus, _name, owner) => this.attach(owner), () => this.detach());
    }

    detach() {
        const peer = this.peer;
        this.peer = null;
        if (peer) {
            peer.cancel.cancel();
            if (peer.signal)
                this.bus.signal_unsubscribe(peer.signal);
            // The former well-known owner can still be connected under its unique name.
            if (peer.session)
                this.send(peer, 'Close', '(s)', [peer.session], '()', null).catch(() => {});
        }
        this.model.clear();
        this.render(null, null);
    }

    destroy() {
        Gio.bus_unwatch_name(this.watch);
        this.watch = 0;
        this.detach();
    }

    send(peer, method, signature, args, reply, cancellable = peer.cancel) {
        return call(this.bus, peer.owner, PATH, IFACE, method, new GLib.Variant(signature, args), reply, cancellable);
    }

    async attach(owner) {
        if (!this.watch)
            return;
        this.detach();
        const peer = {owner, cancel: new Gio.Cancellable(), dirty: true, request: 0};
        this.peer = peer;
        try {
            if (!this.profile.fixture && !await verifyPublisher(this.bus, owner, this.profile, peer.cancel))
                throw new Error('Unverified Utterlane publisher.');
            if (this.peer !== peer)
                return;
            peer.signal = this.bus.signal_subscribe(owner, IFACE, 'Changed', PATH, null, Gio.DBusSignalFlags.NONE,
                (_bus, _sender, _path, _iface, _signal, args) => {
                    if (peer.session && args.deepUnpack()[0] !== peer.session)
                        return;
                    peer.dirty = true;
                    this.read(peer);
                });
            // Opening is bounded but not cancelled: a reply arriving after disable must still detach its token.
            const capability = this.profile.fixture ? FIXTURE_CAPABILITY : CAPABILITY;
            const [session, initial] = await this.send(peer, 'Open', '(uuas)', [MAJOR, MINOR, [capability]], '(sa{sv})', null);
            if (this.peer !== peer) {
                await this.send(peer, 'Close', '(s)', [session], '()', null);
                return;
            }
            peer.session = session;
            if (!session || session.length > 64 || !this.model.acceptState(unpack(initial, STATE_TYPES)))
                throw new Error('Invalid HUD negotiation.');
            this.render(this.model.state, null);
            this.read(peer);
        } catch {
            if (this.peer === peer)
                this.detach();
        }
    }

    async read(peer) {
        if (this.peer !== peer || !peer.session || peer.reading)
            return;
        peer.reading = true;
        try {
            while (this.peer === peer && peer.dirty) {
                peer.dirty = false;
                const [state, frame] = await this.send(peer, 'Read', '(stt)',
                    [peer.session, this.model.state.revision, this.model.lastFrame], '(a{sv}a{sv})');
                if (this.peer !== peer)
                    return;
                if (Object.keys(state).length && !this.model.acceptState(unpack(state, STATE_TYPES)))
                    throw new Error('Invalid HUD snapshot.');
                if (Object.keys(frame).length && !this.model.acceptFrame(unpack(frame, FRAME_TYPES)))
                    throw new Error('Invalid HUD frame.');
                this.render(this.model.state, this.model.frame);
            }
        } catch {
            if (this.peer === peer)
                this.detach();
        } finally {
            peer.reading = false;
        }
    }

    async command(epoch, opcode, args = {}) {
        const peer = this.peer;
        if (!peer?.session)
            return 'unavailable';
        try {
            const [result] = await this.send(peer, 'Command', '(sttsa{sv})',
                [peer.session, ++peer.request, epoch, opcode, pack(args, ARG_TYPES)], '(s)');
            return this.peer === peer ? result : 'unavailable';
        } catch {
            return 'unavailable';
        }
    }

    report(mapped, width, hover, hold, keyboard, serial) {
        const peer = this.peer;
        if (!peer?.session)
            return;
        const view = [mapped, width, hover, hold, keyboard, serial];
        if (String(view) === String(peer.view))
            return;
        peer.view = view;
        // Keep only the newest geometry/focus report during a slow call.
        if (!peer.reporting)
            this.flushView(peer);
    }

    async flushView(peer) {
        peer.reporting = true;
        try {
            let sent;
            while (this.peer === peer && sent !== peer.view) {
                sent = peer.view;
                await this.send(peer, 'ReportView', '(sbubbst)', [peer.session, ...sent], '()');
            }
        } catch {
            if (this.peer === peer)
                this.detach();
        } finally {
            peer.reporting = false;
        }
    }
}
