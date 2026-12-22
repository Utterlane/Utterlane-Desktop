// SPDX-License-Identifier: Apache-2.0
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';
import * as fixture from './fixture-state.js';
import {Presentation, scaleStep, dotRelease, localUnixBus, normalizeProfile, publisherTrusted, XML,
    LIVE_MODES, switchBlockReason}
    from './utterlane-hud@utterlane.github.io/protocol.js';

const {FixtureState} = fixture;
const view = {mapped: true, width: 120, hover: false, hold: false, keyboard: 'inactive', serial: 0};
const frame = {generation: 1, sequence: 1, meterSequence: 4, levels: [0.1, 0.6], reveal: 0.5, stripePhase: 0};

test('the paired renderer and Rust publisher use identical D-Bus introspection', () => {
    const source = readFileSync(new URL('../../crates/platform-actions/src/gnome_hud/wire.rs', import.meta.url), 'utf8');
    const publisherXml = source.match(/const XML: &CStr = c"(<node>.*?<\/node>)";/s)?.[1];
    assert.ok(publisherXml);
    const normalized = value => value.replaceAll("'", '"').replace(/\s+/g, ' ').trim();
    assert.equal(normalized(publisherXml), normalized(XML));
});

test('a late Stop cannot stop the next take and a replay does not extend the tail', () => {
    const app = new FixtureState();
    assert.equal(app.command(1, 1, 'Record', {}, 0), 'accepted');
    assert.equal(app.command(2, 2, 'Stop', {}, 1000), 'accepted');
    assert.equal(app.command(2, 2, 'Stop', {}, 1300), 'accepted');
    app.advance(1500);
    assert.equal(app.state.capture, 'idle');
    assert.equal(app.state.progressKind, 'measured');
    assert.equal(app.command(3, 3, 'Record', {}, 1501), 'accepted');
    assert.equal(app.command(4, 2, 'Stop', {}, 1502), 'stale');
    assert.equal(app.state.capture, 'recording');
    assert.equal(app.state.progressKind, 'unavailable');
    app.advance(8000);
    assert.equal(app.state.capture, 'recording');
});

test('a slow renderer consumes only the latest state/frame and hiding suppresses frames', () => {
    const app = new FixtureState();
    app.report(view);
    app.command(1, 1, 'Record', {}, 0);
    app.advance(100);
    const first = app.read(0, 0);
    app.advance(200);
    app.advance(500);
    const latest = app.read(first.state.revision, first.frame.sequence);
    assert.equal(latest.state, null);
    assert.ok(latest.frame.sequence > first.frame.sequence + 1);
    assert.ok(latest.frame.meterSequence > first.frame.meterSequence);
    app.report({...view, mapped: false});
    app.advance(501);
    app.advance(900);
    assert.deepEqual(app.read(first.state.revision, latest.frame.sequence), {state: null, frame: null});
});

test('switching to a full decode clears the previously displayed progress', () => {
    const app = new FixtureState();
    app.command(1, 1, 'Record', {}, 0);
    app.command(2, 2, 'Stop', {}, 1000);
    app.advance(1500);
    assert.equal(app.state.fraction, 0.25);
    app.advance(2099);
    assert.equal(app.state.fraction, 0.25);
    app.advance(2100);
    assert.equal(app.state.fraction, 0);
    assert.equal(app.state.eta, 3);
    app.advance(4500);
    assert.equal(app.state.progressKind, 'finishing');
});

test('a new replay snapshot carries reason, color role, reset and ETA in one revision', () => {
    const app = new FixtureState();
    const model = new Presentation();
    app.command(1, 1, 'Record', {}, 0);
    app.command(2, 2, 'Stop', {}, 1000);
    app.advance(1500);
    assert.ok(model.acceptState(app.state));
    const replay = {
        ...app.state, revision: app.state.revision + 1, fraction: 0, eta: 11,
        progressTitle: 'Reprocessing audio', replay: true,
        progressReason: 'Reprocessing audio: live segments could not be joined reliably.',
    };
    assert.equal(model.acceptState({...replay, replay: 'true'}), false);
    assert.ok(model.acceptState(replay));
    assert.equal(model.acceptState(app.state), false);
    assert.deepEqual(model.state, replay);
    assert.ok(model.acceptState({
        ...app.state, revision: replay.revision + 1, fraction: undefined, eta: undefined,
        progressKind: 'unavailable',
    }));
    assert.equal(model.state.progressReason, undefined);
});

test('the renderer accepts an explicit stale estimate kind and rejects unknown kinds', () => {
    const app = new FixtureState();
    const model = new Presentation();
    assert.ok(model.acceptState({...app.state, revision: app.state.revision + 1,
        progressKind: 'stale', fraction: 0.4}));
    assert.equal(model.acceptState({...app.state, revision: app.state.revision + 2,
        progressKind: 'unknown-estimate'}), false);
});

test('the renderer rejects stale, future, malformed and cross-instance presentation', () => {
    const app = new FixtureState();
    const model = new Presentation();
    assert.ok(model.acceptState(app.state));
    assert.ok(model.acceptFrame(frame));
    assert.equal(model.acceptFrame({...frame, sequence: 2, levels: [NaN]}), false);
    assert.equal(model.acceptFrame({...frame, sequence: 2, generation: 2}), false);
    assert.equal(model.acceptState({...app.state, revision: 2, instance: 'another'}), false);
    app.command(1, 1, 'Record', {}, 0);
    assert.ok(model.acceptState(app.state));
    assert.equal(model.frame, null);
    assert.equal(model.acceptFrame({...frame, sequence: 3}), false);
    assert.ok(model.acceptFrame({...frame, sequence: 4, generation: 2}));
    assert.equal(model.acceptFrame({...frame, sequence: 4, generation: 2}), false);
    model.clear();
    assert.equal(model.state, null);
    assert.equal(model.frame, null);
});

test('keyboard responses cannot acknowledge an older request or a hidden HUD', () => {
    const app = new FixtureState();
    app.report(view);
    assert.equal(app.command(1, 1, 'KeyboardControl', {action: 'enter'}, 0), 'accepted');
    const serial = app.state.keyboardSerial;
    assert.equal(app.report({...view, keyboard: 'focused', serial: serial - 1}), false);
    assert.equal(app.report({...view, keyboard: 'focused', serial}), true);
    assert.equal(app.command(2, 1, 'Hide', {}, 0), 'accepted');
    assert.equal(app.state.keyboardWanted, false);
    assert.equal(app.report({...view, mapped: false, keyboard: 'focused', serial}), false);
    assert.equal(app.command(3, 1, 'KeyboardControl', {action: 'enter'}, 0), 'unavailable');
});

test('a keyboard release survives a capture transition but cannot release a newer request', () => {
    const app = new FixtureState();
    app.report(view);
    app.command(1, 1, 'KeyboardControl', {action: 'enter'}, 0);
    const first = app.state.keyboardSerial;
    app.command(2, 1, 'Record', {}, 1);
    assert.equal(app.command(3, 1, 'KeyboardControl', {action: 'leave', serial: first}, 2), 'accepted');
    assert.equal(app.state.keyboardWanted, false);
    app.command(4, 2, 'KeyboardControl', {action: 'enter'}, 3);
    assert.equal(app.command(5, 1, 'KeyboardControl', {action: 'leave', serial: first}, 4), 'stale');
    assert.equal(app.state.keyboardWanted, true);
});

test('an unacknowledged Open expires despite the unchanged Shell owner', () => {
    assert.equal(typeof fixture.FixturePeer, 'function', 'fixture requires an expiring provisional session');
    const lostOpen = new fixture.FixturePeer(':1.4', 'lost', 50);
    assert.equal(lostOpen.accepts(':1.4', 'lost', 3049), true);
    assert.equal(lostOpen.accepts(':1.4', 'lost', 3050), false);
    const attached = new fixture.FixturePeer(':1.4', 'attached', 5000);
    assert.equal(attached.accepts(':1.9', 'attached', 5001), false);
    assert.equal(attached.accepts(':1.4', 'lost', 5001), false);
    assert.equal(attached.accepts(':1.4', 'attached', 5001), true);
    attached.confirm();
    assert.equal(attached.accepts(':1.4', 'attached', 10000), true);
});

test('a short inside tap records; an outside release, a hold or a drag never records', () => {
    assert.equal(dotRelease(999, true, false), true);
    assert.equal(dotRelease(1000, true, false), false);
    assert.equal(dotRelease(20, false, false), false);
    assert.equal(dotRelease(20, true, true), false);
});

test('live mode policy blocks Lecture during capture and accepts cancelArmed booleans', () => {
    assert.deepEqual(LIVE_MODES, ['Dictation', 'Notes', 'Meeting', 'Lecture', 'Agentic']);
    assert.equal(switchBlockReason('Meeting', 'Notes', true), null);
    assert.match(switchBlockReason('Meeting', 'Lecture', true), /Stop recording first/);
    assert.match(switchBlockReason('Meeting', 'Lecture', true), /computer playback/);
    assert.equal(switchBlockReason('Meeting', 'Lecture', false), null);
    assert.match(switchBlockReason('Lecture', 'Notes', true), /Stop this Lecture recording/);
    const fixtureState = () => ({...new FixtureState().state, progressKind: 'unavailable'});
    const accepted = new Presentation();
    assert.equal(accepted.acceptState({...fixtureState(), cancelArmed: true}), true);
    assert.equal(accepted.state.cancelArmed, true);
    const rejected = new Presentation();
    assert.equal(rejected.acceptState({...fixtureState(), cancelArmed: 'yes'}), false);
});

test('scale steps use the shared discrete settings range and saturate', () => {
    assert.equal(scaleStep(100, 1), 120);
    assert.equal(scaleStep(100, -1), 90);
    assert.equal(scaleStep(300, 1), 300);
    assert.equal(scaleStep(50, -1), 50);
});

test('the fixture accepts only one local Unix transport', () => {
    assert.equal(localUnixBus('unix:path=/run/user/1000/bus'), true);
    assert.equal(localUnixBus('unix:abstract=/tmp/private'), true);
    assert.equal(localUnixBus('unix:path=/tmp/bus;tcp:host=localhost'), false);
    assert.equal(localUnixBus('tcp:host=localhost'), false);
    assert.equal(localUnixBus('autolaunch:'), false);
    assert.equal(localUnixBus(undefined), false);
});

test('real and synthetic publishers are explicitly paired to separate profiles', () => {
    const digest = 'ab'.repeat(32);
    assert.deepEqual(normalizeProfile({fixture: true}), {fixture: true});
    assert.deepEqual(normalizeProfile({publisherSha256: digest}), {publisherSha256: digest});
    for (const profile of [null, {}, {fixture: false}, {publisherSha256: 'bad'}, {fixture: true, publisherSha256: digest}])
        assert.equal(normalizeProfile(profile), null);
});

test('production admission rejects a same-UID lookalike or a replaced owner', async () => {
    const digest = 'ab'.repeat(32);
    const profile = {publisherSha256: digest};
    const owner = ':1.30';
    const credentials = async name => name === owner ? {uid: 1000, pid: 42} : {uid: 1000, pid: 43};
    const executable = async pid => pid === 42 ? digest : null;
    assert.equal(await publisherTrusted(profile, owner, credentials, executable, async () => owner), true);
    assert.equal(await publisherTrusted(profile, owner, credentials, async () => 'ff'.repeat(32), async () => owner), false);
    assert.equal(await publisherTrusted(profile, owner, credentials, executable, async () => ':1.31'), false);
    let queries = 0;
    const changedCredentials = async name => name === owner ?
        {uid: 1000, pid: ++queries === 1 ? 42 : 99} : {uid: 1000, pid: 43};
    assert.equal(await publisherTrusted(profile, owner, changedCredentials, executable, async () => owner), false);
    const noCredentials = async () => ({});
    assert.equal(await publisherTrusted(profile, owner, noCredentials, executable, async () => owner), false);
});

test('progress style defaults to barber pole and accepts simplified without unknown values', () => {
    const app = new FixtureState();
    const model = new Presentation();
    const base = app.state;
    const legacy = {...base};
    delete legacy.progressStyle;
    assert.ok(model.acceptState(legacy));
    assert.equal(model.state.progressStyle, undefined, 'older publishers omit the style and render Barber pole');
    assert.ok(model.acceptState({...base, revision: base.revision + 1}));
    assert.equal(model.state.progressStyle, 'barber_pole');
    assert.ok(model.acceptState({...base, revision: base.revision + 2, progressStyle: 'simplified'}));
    assert.equal(model.state.progressStyle, 'simplified');
    assert.equal(model.acceptState({...base, revision: base.revision + 3, progressStyle: 'striped'}), false);
});

test('GNOME HUD skips stripes and stale stripe scheduling for simplified style', () => {
    const source = readFileSync(new URL('./utterlane-hud@utterlane.github.io/hud.js', import.meta.url), 'utf8');
    assert.ok(source.includes("this.state.progressStyle === 'simplified'"));
    assert.ok(source.includes('!simplified && fraction > 0 && fraction < 1'));
    const fixture = readFileSync(new URL('./fixture-state.js', import.meta.url), 'utf8');
    assert.ok(fixture.includes("this.state.progressStyle !== 'simplified'"));
});
