// SPDX-License-Identifier: Apache-2.0
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import {localUnixBus} from './protocol.js';

export function sessionBus() {
    if (!localUnixBus(GLib.getenv('DBUS_SESSION_BUS_ADDRESS')))
        throw new Error('The HUD probe requires an explicit local Unix session bus.');
    return Gio.bus_get_sync(Gio.BusType.SESSION, null);
}

export function pack(fields, types) {
    return Object.fromEntries(Object.keys(types)
        .filter(key => fields[key] !== undefined)
        .map(key => [key, new GLib.Variant(types[key], fields[key])]));
}

export function unpack(dict, types) {
    return Object.fromEntries(Object.keys(types)
        .filter(key => dict[key]?.get_type_string() === types[key])
        .map(key => [key, dict[key].deepUnpack()]));
}

export function call(bus, owner, path, iface, method, input, output, cancellable = null) {
    return new Promise((resolve, reject) => {
        bus.call(owner, path, iface, method, input, new GLib.VariantType(output),
            Gio.DBusCallFlags.NO_AUTO_START, 1500, cancellable, (connection, result) => {
                try {
                    resolve(connection.call_finish(result).deepUnpack());
                } catch (error) {
                    reject(error);
                }
            });
    });
}
