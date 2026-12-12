import assert from 'node:assert/strict';
import test from 'node:test';
import vm from 'node:vm';
import { desktopBridgeSource, desktopConformanceSource } from './dev-fixture-settings.mjs';

for (const options of [{}, { duckingAvailable: false }, { legacy: true }]) {
  test('bridge conformance ' + JSON.stringify(options), async () => {
    const values = new Map();
    const context = vm.createContext({ window: {}, localStorage: {
      getItem: key => values.get(key) ?? null, setItem: (key, value) => values.set(key, value),
    } });
    const install = () => vm.runInContext(desktopBridgeSource(options), context);
    install();
    assert.deepEqual(Array.from(await vm.runInContext(desktopConformanceSource, context)), []);
    if (options.legacy || options.duckingAvailable === false) return;
    const bridge = context.window.__noiseDesktop;
    await bridge.setPrefs({duckPercent: 50});
    bridge.setRemoteSpeech(true);
    const volumes = () => Array.from(context.window.__audioSessions, session => session.volume);
    assert.deepEqual(volumes(), [0.4, 1, 0.5]);
    const mixer = context.window.__fixtureMixer;
    const music = context.window.__audioSessions[0];
    const game = { kind: 'app', base: 0.4, muted: true };
    const otherEndpoint = { kind: 'app', base: 0.9, endpoint: 'headphones' };
    mixer.add(game);
    mixer.add(otherEndpoint);
    mixer.userVolume(music, 0.6);
    assert.deepEqual(volumes(), [0.3, 1, 0.5, 0.2, 0.9]);
    assert.equal(game.muted, true);
    bridge.setRemoteSpeech(false);
    assert.deepEqual(volumes(), [0.6, 1, 0.5, 0.4, 0.9]);
    bridge.setRemoteSpeech(true);
    mixer.changeEndpoint('headphones');
    assert.deepEqual(volumes(), [0.6, 1, 0.5, 0.4, 0.45]);
    assert.equal(otherEndpoint.volume, 0.45);
    await bridge.setPrefs({duckPercent: 0});
    assert.equal(otherEndpoint.volume, 0.9);
    await bridge.setPrefs({duckPercent: 50});
    assert.equal(otherEndpoint.volume, 0.45);
    mixer.detach();
    assert.equal(otherEndpoint.volume, 0.9);
    install();
    assert.equal((await context.window.__noiseDesktop.getState()).duckPercent, 50);
    assert.deepEqual(volumes(), [0.8, 1, 0.5]);
  });
}
