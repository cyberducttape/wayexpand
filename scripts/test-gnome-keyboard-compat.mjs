import assert from 'node:assert/strict';
import {
    activateSource,
    activeSource,
    inputSourceManager,
    keyboardLayoutSettings,
} from '../gnome-extension/wayexpand-window-tracker@cyberducttape.github.io/keyboard-compat.js';

assert.equal(inputSourceManager({}), null);
assert.equal(activeSource({}), null);
assert.equal(keyboardLayoutSettings(null), null);
assert.equal(keyboardLayoutSettings({_settings: {keyboardOptions: 'invalid'}}), null);

let active = {type: 'xkb', id: 'us'};
let reloads = 0;
const manager = {
    get currentSource() { return active; },
    _settings: {keyboardModel: 'pc105', keyboardOptions: ['grp:alt_shift_toggle']},
    reload() { reloads++; },
    inputSources: {
        de: {type: 'xkb', id: 'de', activate() { active = this; }},
    },
};
const keyboard = {getInputSourceManager: () => manager};
assert.equal(activeSource(keyboard).id, 'us');
assert.deepEqual(keyboardLayoutSettings(manager), {
    model: 'pc105', options: ['grp:alt_shift_toggle'],
});
assert.deepEqual(activateSource(keyboard, 'xkb', 'de'), {
    source: manager.inputSources.de,
});
assert.equal(reloads, 0, 'keep a live manager when the target source is already registered');

const refreshableSources = {};
const refreshable = {
    currentSource: active,
    _ibusReady: true,
    _ibusManager: {_ready: true, _currentEngineName: 'wayexpand'},
    reload() { reloads++; },
    inputSources: refreshableSources,
};
const refreshableKeyboard = {getInputSourceManager: () => refreshable};
assert.equal(activateSource(refreshableKeyboard, 'ibus', 'wayexpand').error, 'source-pending');
assert.equal(reloads, 1, 'refresh only once while GNOME asynchronously registers the IBus source');
refreshableSources.ibus = {
    type: 'ibus', id: 'wayexpand', activate() { refreshable.currentSource = this; },
};
assert.deepEqual(activateSource(refreshableKeyboard, 'ibus', 'wayexpand', false), {
    source: refreshableSources.ibus,
});
assert.equal(reloads, 1, 'reload only to discover a source missing from the live manager');
const intermittentSources = {};
let intermittentReloads = 0;
const intermittent = {
    currentSource: active,
    _ibusReady: true,
    _ibusManager: {_ready: true, _currentEngineName: 'wayexpand'},
    reload() {
        intermittentReloads++;
        if (intermittentReloads === 2) {
            intermittentSources.ibus = {
                type: 'ibus', id: 'wayexpand', activate() { intermittent.currentSource = this; },
            };
        }
    },
    inputSources: intermittentSources,
};
const intermittentKeyboard = {getInputSourceManager: () => intermittent};
assert.equal(activateSource(intermittentKeyboard, 'ibus', 'wayexpand', true).error, 'source-pending');
assert.deepEqual(activateSource(intermittentKeyboard, 'ibus', 'wayexpand', true), {
    source: intermittentSources.ibus,
});
assert.equal(intermittentReloads, 2, 'refresh can discover a source registered after a layout change');
assert.equal(activateSource(keyboard, 'xkb', 'missing').error, 'source-pending');

let ibusSource = {type: 'ibus', id: 'wayexpand', activate() { active = this; }};
const ibusManager = {_ready: true, _currentEngineName: 'xkb:us::eng'};
const liveIbusManager = {
    get currentSource() { return active; },
    _ibusReady: true,
    _ibusManager: ibusManager,
    reload() {},
    inputSources: {wayexpand: ibusSource},
};
const liveIbusKeyboard = {getInputSourceManager: () => liveIbusManager};
assert.equal(
    activateSource(liveIbusKeyboard, 'ibus', 'wayexpand', false).error,
    'engine-pending',
    'an optimistic currentSource is not proof that IBus accepted activation',
);
ibusManager._currentEngineName = 'wayexpand';
assert.deepEqual(activateSource(liveIbusKeyboard, 'ibus', 'wayexpand', false), {
    source: ibusSource,
});
ibusManager._ready = false;
assert.equal(
    activateSource(liveIbusKeyboard, 'ibus', 'wayexpand', false).error,
    'ibus-not-ready',
    'a disconnected IBus manager cannot report an active route',
);
ibusManager._ready = true;
liveIbusManager._disableIBus = true;
assert.equal(
    activateSource(liveIbusKeyboard, 'ibus', 'wayexpand', false).error,
    'ibus-disabled-by-content-purpose',
    'GNOME password-field privacy mode must not be mistaken for route failure or success',
);

const unsupported = {getInputSourceManager: () => ({currentSource: active})};
assert.equal(activateSource(unsupported, 'xkb', 'de').error, 'unsupported-manager');

// UserSwitchCounter: counts the user's switches (interactive activations)
// but not GNOME's reload (non-interactive) nor WayExpand's own activations,
// and follows the manager when a reload replaces its source objects.
{
    class Emitter {
        constructor() { this._handlers = new Map(); this._next = 1; }
        connect(name, handler) {
            const id = this._next++;
            this._handlers.set(id, [name, handler]);
            return id;
        }
        disconnect(id) { this._handlers.delete(id); }
        emit(name, ...args) {
            for (const [signal, handler] of [...this._handlers.values()]) {
                if (signal === name)
                    handler(this, ...args);
            }
        }
        get handlerCount() { return this._handlers.size; }
    }
    class Source extends Emitter {
        constructor(type, id) { super(); this.type = type; this.id = id; }
        activate(interactive) {
            this.emit('activate', !!interactive);
            switchManager.current = this;
            switchManager._ibusManager._currentEngineName = this.id;
        }
    }
    const makeSources = () => ({
        us: new Source('xkb', 'us'),
        wayexpand: new Source('ibus', 'wayexpand'),
    });
    const switchManager = new Emitter();
    switchManager.inputSources = makeSources();
    switchManager.current = switchManager.inputSources.us;
    switchManager._ibusReady = true;
    switchManager._ibusManager = {_ready: true, _currentEngineName: 'xkb:us::eng'};
    Object.defineProperty(switchManager, 'currentSource', {get() { return this.current; }});
    switchManager.reload = () => {
        switchManager.inputSources = makeSources();
        switchManager.emit('sources-changed');
        // Shell re-activates its most recent source, not interactively.
        switchManager.inputSources.us.activate(false);
    };
    const switchKeyboard = {getInputSourceManager: () => switchManager};

    const { UserSwitchCounter, mayRetryActivation, switchBaseline } = await import(
        '../gnome-extension/wayexpand-window-tracker@cyberducttape.github.io/keyboard-compat.js');
    assert.equal(new UserSwitchCounter({}, 'none').available, false, 'no manager, no counting');
    const counter = new UserSwitchCounter(switchKeyboard, 'ext-1');
    assert.equal(counter.available, true);
    assert.equal(counter.count, 0);

    // WayExpand's own activation is not the user's.
    activateSource(switchKeyboard, 'ibus', 'wayexpand', false,
        action => counter.whileSelf(action));
    assert.equal(switchManager.currentSource.id, 'wayexpand');
    assert.equal(counter.count, 0, 'own activation is not counted');

    // GNOME's reload goes back to the previous source non-interactively.
    switchManager.reload();
    assert.equal(switchManager.currentSource.id, 'us');
    assert.equal(counter.count, 0, 'a reload is not a user switch');

    // The user switching (keybinding or panel menu) is counted, on the
    // source objects the reload created.
    switchManager.inputSources.wayexpand.activate(true);
    switchManager.inputSources.us.activate(true);
    assert.equal(counter.count, 2, 'user switches are counted after a reload');

    // The extension's retry rule: a baseline is taken at the request, and
    // any user switch since (or lost coverage) stops further attempts.
    const baseline = switchBaseline(counter);
    assert.notEqual(baseline, null);
    assert.equal(mayRetryActivation(counter, baseline), true, 'nothing happened: retry');
    switchManager.reload();
    assert.equal(mayRetryActivation(counter, baseline), true, "GNOME's reload: retry");
    switchManager.inputSources.wayexpand.activate(true);
    assert.equal(mayRetryActivation(counter, baseline), false, 'the user switched: stop');
    assert.equal(mayRetryActivation(counter, null), false, 'no baseline: never retry');
    // WE-1210-31: a counter of another extension instance (disabled and
    // enabled again) can show the same number; it must not match.
    const sameCount = {instance: 'ext-0', count: counter.count};
    assert.equal(mayRetryActivation(counter, sameCount), false,
        'a count from another extension instance never matches');
    const reloaded = new UserSwitchCounter(switchKeyboard, 'ext-reloaded');
    assert.equal(mayRetryActivation(reloaded, switchBaseline(counter)), false,
        'an activation spanning an extension reload is refused');
    reloaded.stop();
    assert.equal(switchBaseline(new UserSwitchCounter({}, 'none')), null);

    // A reload whose sources cannot all be watched makes the counter
    // unavailable and bumps the count, so a comparison across the gap fails.
    const beforeGap = counter.count;
    const realMakeSources = makeSources;
    switchManager.inputSources = {
        ...realMakeSources(),
        broken: {type: 'xkb', id: 'broken', activate() {}},  // no connect()
    };
    switchManager.emit('sources-changed');
    assert.equal(counter.available, false, 'an unwatchable source means no coverage');
    assert.notEqual(counter.count, beforeGap, 'losing coverage changes the count');

    // A source whose registration throws counts as unwatched too.
    const throwing = new Source('xkb', 'throws');
    throwing.connect = () => { throw new Error('no such signal'); };
    switchManager.inputSources = {...realMakeSources(), throwing};
    switchManager.emit('sources-changed');
    assert.equal(counter.available, false, 'a failed registration means no coverage');

    // Full coverage again after a clean reload.
    switchManager.reload();
    assert.equal(counter.available, true, 'coverage returns after a clean reload');

    // A replaced manager is detected: the old one is dropped, the new one
    // watched, and the count changes across the replacement.
    const beforeReplace = counter.count;
    const oldManager = switchManager;
    const replacement = new Emitter();
    replacement.inputSources = {us: new Source('xkb', 'us')};
    replacement.current = replacement.inputSources.us;
    Object.defineProperty(replacement, 'currentSource', {get() { return this.current; }});
    let currentManager = oldManager;
    const replaceableKeyboard = {getInputSourceManager: () => currentManager};
    const followed = new UserSwitchCounter(replaceableKeyboard, 'ext-2');
    assert.equal(followed.available, true);
    const startCount = followed.count;
    currentManager = replacement;
    assert.equal(followed.available, true, 'the new manager is watched');
    assert.notEqual(followed.count, startCount, 'a replaced manager changes the count');
    assert.equal(oldManager.handlerCount, 1, 'only the first counter still watches the old manager');
    followed.stop();
    assert.equal(replacement.handlerCount, 0);
    assert.equal(counter.count, beforeReplace, 'the other counter was not affected');

    counter.stop();
    assert.equal(switchManager.handlerCount, 0, 'stop disconnects from the manager');
    assert.equal(switchManager.inputSources.us.handlerCount, 0, 'and from its sources');
    const stopped = counter.count;
    switchManager.inputSources.us.activate(true);
    assert.equal(counter.count, stopped, 'a stopped counter stays put');
}

{
    // WE-1211-07: Shell enforces the caller's absolute deadline before
    // every attempt, so a call its main loop handles late, or a retry that
    // comes due late, activates nothing.
    const { activationStep, switchBaseline: baselineOf } = await import(
        '../gnome-extension/wayexpand-window-tracker@cyberducttape.github.io/keyboard-compat.js');
    const counter = {available: true, instanceId: 'ext', count: 3};
    const baseline = baselineOf(counter);
    const step = (nowUs, checkSwitches = false, deadlineUs = 1_000_000) =>
        activationStep({deadlineUs, nowUs, checkSwitches, counter, baseline});
    assert.equal(step(400_000), 'attempt', 'in time: the first attempt runs');
    // The main loop was blocked and handled the call 1.2 s after it was
    // sent, past the deadline: refused before activating anything.
    assert.equal(step(1_200_000), 'expired', 'a late-handled call activates nothing');
    assert.equal(step(1_000_000), 'expired', 'the deadline itself is too late');
    // A retry that comes due after the deadline stops, even with no switch.
    assert.equal(step(1_050_000, true), 'expired', 'a late retry stops');
    // The deadline is checked before the switch count.
    counter.count = 4;
    assert.equal(step(1_050_000, true), 'expired');
    assert.equal(step(500_000, true), 'user-switched');
    assert.equal(step(500_000, false), 'attempt', 'switches checked only when asked');
    // A caller without a deadline (the plain method) is not limited.
    assert.equal(step(9_000_000_000, false, null), 'attempt');
}

console.log('GNOME keyboard compatibility checks passed');
