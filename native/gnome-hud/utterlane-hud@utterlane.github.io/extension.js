// SPDX-License-Identifier: Apache-2.0
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import {extensionProfile} from './endpoint.js';
import {Hud} from './hud.js';
import {Peer} from './peer.js';

export default class UtterlaneHud extends Extension {
    enable() {
        if (this.runtime)
            return;
        const runtime = {};
        this.runtime = runtime;
        try {
            const profile = extensionProfile(this.dir);
            if (!profile)
                return;
            runtime.hud = new Hud();
            runtime.peer = new Peer((state, frame) => {
                if (this.runtime === runtime)
                    runtime.hud.present(state, frame);
            }, profile);
            runtime.hud.peer = runtime.peer;
        } catch {
            // A missing bus or unsupported actor leaves no surface and does not activate a service.
            this.disable();
        }
    }

    disable() {
        const runtime = this.runtime;
        this.runtime = null;
        try {
            runtime?.peer?.destroy();
        } finally {
            runtime?.hud?.destroy();
        }
    }
}
