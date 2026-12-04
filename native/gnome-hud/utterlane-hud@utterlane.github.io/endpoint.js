// SPDX-License-Identifier: Apache-2.0
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import {NAME, normalizeProfile, publisherTrusted} from './protocol.js';
import {call} from './wire.js';

const BROKER = 'org.freedesktop.DBus';
const BROKER_PATH = '/org/freedesktop/DBus';
const MAX_PUBLISHER_BYTES = 256 * 1024 * 1024;
const DIGEST_CHUNK_BYTES = 128 * 1024;

export function extensionProfile(directory) {
    try {
        const [ok, bytes] = directory.get_child('profile.json').load_contents(null);
        return ok ? normalizeProfile(JSON.parse(new TextDecoder().decode(bytes))) : null;
    } catch {
        return null;
    }
}

function readExecutable(file, cancel) {
    return new Promise((resolve, reject) => {
        file.read_async(GLib.PRIORITY_LOW, cancel, (source, result) => {
            try {
                resolve(source.read_finish(result));
            } catch (error) {
                reject(error);
            }
        });
    });
}

function readChunk(stream, cancel) {
    return new Promise((resolve, reject) => {
        stream.read_bytes_async(DIGEST_CHUNK_BYTES, GLib.PRIORITY_LOW, cancel, (source, result) => {
            try {
                resolve(source.read_bytes_finish(result).get_data());
            } catch (error) {
                reject(error);
            }
        });
    });
}

async function executableDigest(pid, cancel) {
    const stream = await readExecutable(Gio.File.new_for_path(`/proc/${pid}/exe`), cancel);
    try {
        const checksum = GLib.Checksum.new(GLib.ChecksumType.SHA256);
        let total = 0;
        // The Shell UI thread never loads the whole executable or waits on synchronous reads.
        while (true) {
            const chunk = await readChunk(stream, cancel);
            if (!chunk?.length)
                return total ? checksum.get_string() : null;
            total += chunk.length;
            if (total > MAX_PUBLISHER_BYTES)
                return null;
            checksum.update(chunk);
        }
    } finally {
        stream.close(null);
    }
}

export function verifyPublisher(bus, owner, profile, cancel) {
    const query = (method, name, reply) => call(bus, BROKER, BROKER_PATH, BROKER, method,
        new GLib.Variant('(s)', [name]), reply, cancel);
    return publisherTrusted(profile, owner, async (name) => {
        const [data] = await query('GetConnectionCredentials', name ?? bus.get_unique_name(), '(a{sv})');
        return {uid: data.UnixUserID?.deepUnpack(), pid: data.ProcessID?.deepUnpack()};
    }, pid => executableDigest(pid, cancel), async () => (await query('GetNameOwner', NAME, '(s)'))[0]);
}
