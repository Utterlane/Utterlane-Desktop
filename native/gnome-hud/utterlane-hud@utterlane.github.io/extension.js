// SPDX-License-Identifier: Apache-2.0
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import {Hud} from './hud.js';
import {Peer} from './peer.js';

export default class UtterlaneHud extends Extension {
    enable() {
        this.hud = new Hud();
        try {
            this.peer = new Peer((state, frame) => this.hud?.present(state, frame));
            this.hud.peer = this.peer;
        } catch {
            // A missing or unsuitable bus leaves no surface. Do not activate a service or log payloads.
            this.hud.destroy();
            this.hud = null;
        }
    }

    disable() {
        this.peer?.destroy();
        this.peer = null;
        this.hud?.destroy();
        this.hud = null;
    }
}
