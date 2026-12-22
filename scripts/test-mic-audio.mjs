// W146/W155/W156/W162 exercise the production processors and local WASM model,
// with deterministic blocks instead of permissions, devices or a running call.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';
import { createOfflineVoiceNs, exportMapFor } from '../src/browser/voice-ns.mjs';
import { connectMicOutput, createMicAudio, matchMicTake } from '../src/browser/mic-audio.mjs';

const processors = {};
const rate = 48000;
const asset = name => readFileSync(new URL('../assets/voice-ns/' + name, import.meta.url));
const wasmBytes = asset('fastenhancer-tiny-scalar.wasm');
const weightBytes = asset('fastenhancer-tiny.bin');
const frames = 5 * rate;
runInNewContext(readFileSync(new URL('../src/browser/voice-ns-worklet.js', import.meta.url), 'utf8'), {
  sampleRate: rate,
  registerProcessor(name, ctor) { processors[name] = ctor; },
  AudioWorkletProcessor: class {
    messages = [];
    port = { postMessage: value => this.messages.push(value) };
  },
  performance: { now: () => 1 },
  Float32Array,
});

function quantum(node, input) {
  const block = new Float32Array(input.length);
  assert.equal(node.process([[input]], [[block]]), true);
  return block;
}

function tester() {
  const node = new processors['noise-private-test']();
  node.onMessage({ type: 'init', wasmBytes, weightBytes, exportMap: exportMapFor(false), bypass: true });
  assert.equal(node.messages.pop().type, 'ready');
  return node;
}

const record = node => node.onMessage({ type: 'record', id: 1, dry: new Float32Array(frames), wet: new Float32Array(frames) });

test('only explicit Record captures, both paths contain the same five seconds and no surrounding audio', async () => {
  const node = tester();
  const noise = new Float32Array(128).fill(0.7);
  for (let i = 0; i < 10; i++) quantum(node, noise);
  assert.equal(node.messages.length, 0);
  record(node);
  const clip = Float32Array.from({ length: frames }, (_, i) =>
    0.26 * Math.sin(i / 47) * (1 + Math.cos(i / 527)) + 0.03 * Math.cos(i / 2));
  for (let i = 0; i < frames; i += 128) quantum(node, clip.subarray(i, i + 128));
  // Compensate for exactly one model hop and three quanta of framing.
  for (let i = 0; i < 7; i++) quantum(node, noise);
  assert.equal(node.messages.length, 1);
  const take = node.messages.pop();
  assert.equal(take.type, 'take');
  assert.equal(node.take, null);
  assert.deepEqual(take.dry, clip);
  const model = await createOfflineVoiceNs(wasmBytes, weightBytes, false);
  const padded = new Float32Array(frames + model.hop);
  padded.set(clip);
  const expected = model.process(padded).slice(model.hop);
  model.destroy();
  assert.ok(expected.some(x => x !== 0));
  assert.deepEqual(take.wet, expected);
  node.onMessage({ type: 'destroy' });
});

test('abort, stop and auto-bypass cannot produce a partial or fake comparison', () => {
  const node = tester();
  record(node);
  const signal = new Float32Array(128).fill(0.1);
  quantum(node, signal);
  node.onMessage({type:'clear'});
  assert.equal(node.take, null);
  record(node);
  node.autoBypass = true;
  quantum(node, signal);
  assert.equal(node.take, null);
  assert.equal(node.messages.pop().type, 'unavailable');
  assert.equal(node.messages.length, 0);
  node.onMessage({type:'destroy'});
  assert.equal(node.process([], []), false);
});

test('matching preserves headroom, equalises active windows, and flags very quiet takes without boost', () => {
  const dry = Float32Array.from({ length: frames }, (_, i) =>
    0.25 * Math.sin(i / 47) * (1 + Math.cos(i / 5000)));
  const wet = dry.map(v => v / 2);
  const expected = wet.slice();
  assert.equal(matchMicTake(dry,wet).quiet, false);
  assert.deepEqual(wet, expected);
  assert.deepEqual(dry,wet);
  dry.set(expected);
  wet.set(expected.map(v => v / 8));
  assert.equal(matchMicTake(dry,wet).quiet, false);
  assert.deepEqual(dry, expected.map(v => v / 2));
  dry.fill(0.125);
  wet.fill(0.02);
  assert.equal(matchMicTake(dry,wet).quiet, false);
  assert.ok(dry.every(v => v === 0.125));
  dry.fill(0.001);
  wet.fill(0.0005);
  assert.equal(matchMicTake(dry,wet).quiet, true);
  assert.equal(dry[0], wet[0] * 2);
  wet.fill(0);
  assert.equal(matchMicTake(dry,wet).quiet, true);
  assert.ok(dry.every(x => x > 0));
  // The cleaned peak becomes very quiet only *after* matching.
  dry.fill(0.001);
  dry.fill(0.005, 0, 960);
  dry.fill(0.01, 960, 1920);
  wet.fill(0.006);
  assert.equal(matchMicTake(dry,wet).quiet, true);
  assert.ok(wet[0] < 0.004);
});

test('dry metering skips the wet guard, sanitises invalid samples and reports real peaks even after failure', () => {
  const node = tester();
  node.wetGuard.apply = () => assert.fail('inactive wet guard');
  const invalid = new Float32Array(128).fill(0.125);
  invalid.set([NaN, Infinity, -Infinity]);
  const out = quantum(node, invalid);
  assert.deepEqual([...out.slice(0,4)], [0,0,0,0.125]);
  assert.deepEqual(node.messages, []);
  const loud = new Float32Array(128).fill(1.5);
  quantum(node, loud);
  node.bypass = false;
  node.ready = false;
  for (let i = 1; i < 375; i++) quantum(node, loud);
  assert.deepEqual(node.messages, ['peak']);
  assert.ok(quantum(node, loud).every(v => v <= 0.961));
  assert.deepEqual(node.messages, ['peak', 'peak']);
  node.onMessage({type:'destroy'});
});

test('peak guard limits samples, releases smoothly, reports only to tester and coalesces repeated events', () => {
  for (const report of [false, true]) {
    const node = new processors['noise-mic-limit']({ processorOptions: { report } });
    const good = new Float32Array(128).fill(0.8);
    assert.deepEqual(quantum(node, good),good);
    assert.equal(node.messages.length, 0);
    const loud = good.slice();
    loud[64] = -1.5;
    loud[113] = 2;
    for (let i = 0; i < 30; i++) {
      const out = quantum(node, loud);
      assert.ok(out.every(v => Math.abs(v) <= 0.961));
      assert.ok(out[64] < 0 && out[113] > 0);
    }
    assert.deepEqual(node.messages, report ? ['peak'] : []);
    const recovery = quantum(node, good);
    assert.ok(recovery[0] < recovery[127]);
    for (let i = 0; i < 375; i++) quantum(node, good);
    assert.ok(quantum(node, good)[0] > 0.799);
    assert.deepEqual(node.messages, report ? ['peak'] : []);
  }
});

test('playback uses a shared start, switches in place and releases all buffers on close', async t => {
  const sources = [];
  class Node {
    connect(dest) { return this.dest = dest; }
    disconnect() { this.dest = null; }
  }
  class Worklet extends Node {
    addEventListener() {}
    removeEventListener() {}
    port = {
      addEventListener: (_, listener) => { this.ready = listener; },
      removeEventListener() {},
      postMessage: msg => {
        if (msg.type === 'init') this.ready({data: {type: 'ready', hop:512}});
        if (msg.type === 'record' && !this.suspended) this.port.onmessage({data: {...msg, type: 'take'}});
        if (msg.type === 'clear') this.cleared = true;
      },
    };
  }
  const context = {
    currentTime: 3, sampleRate: rate, audioWorklet: { async addModule() {} },
    createGain() {
      const gain = new Node();
      gain.gain = { setTargetAtTime(value, when) { Object.assign(this,{ value, when }); } };
      return gain;
    },
    createBuffer() { return {copyToChannel() {}}; },
    createBufferSource() {
      const src = new Node();
      src.start = when => { src.when = when; };
      src.stop = () => { src.stopped = true; };
      sources.push(src);
      return src;
    },
  };
  t.mock.method(globalThis, 'fetch', async () => ({ ok: true, arrayBuffer() { return new ArrayBuffer(4); } }));
  const globals = { AudioWorkletNode: Worklet, BaseAudioContext: class { get audioWorklet() {} } };
  for (const [name, value] of Object.entries(globals)) {
    const saved = Object.getOwnPropertyDescriptor(globalThis, name);
    globalThis[name] = value;
    t.after(() => saved ? Object.defineProperty(globalThis, name, saved) : delete globalThis[name]);
  }
  const input = new Node();
  const audio = await createMicAudio(context, input);
  assert.ok(audio.canRecord);
  const destination = new Node();
  input.dest.suspended = true;
  let expire;
  const clock = t.mock.method(globalThis, 'setTimeout', fn => { expire = fn; });
  const stalled = audio.record();
  clock.mock.restore();
  expire();
  await assert.rejects(stalled, /stopped/);
  assert.ok(input.dest.cleared);
  assert.ok(audio.canRecord);
  input.dest.suspended = false;
  await audio.record();
  assert.equal(sources.length, 0);
  assert.notEqual(input.dest, destination);
  audio.play({strong:true, destination});
  assert.equal(sources.length, 2);
  assert.equal(sources[0].when, sources[1].when);
  assert.deepEqual(sources.map(node => node.dest.gain.value), [0,1]);
  context.currentTime = 5;
  audio.setStrong(false);
  assert.equal(sources.length, 2);
  assert.deepEqual(sources.map(node => node.dest.gain.value), [1,0]);
  assert.deepEqual(sources.map(node => node.dest.gain.when), [5,5]);
  audio.destroy();
  assert.ok(sources.every(node => node.stopped && !node.dest));
  assert.throws(() => audio.play({strong:true, destination}), /No microphone recording/);
  assert.equal(input.dest, null);

  const failed = await createMicAudio(context, input);
  const failedProcessor = input.dest;
  const processorError = failedProcessor.onprocessorerror;
  processorError();
  const fallback = input.dest;
  processorError();
  assert.equal(input.dest, fallback);
  assert.equal(failed.canRecord, false);
  assert.notEqual(input.dest, failedProcessor);
  assert.equal(input.dest.dest, failed.output);
  await assert.rejects(failed.record(), /unavailable/);
  failed.destroy();

  const meterOnly = await createMicAudio({ ...context, sampleRate:44100 }, input);
  assert.equal(meterOnly.canRecord, false);
  await assert.rejects(meterOnly.record(), /unavailable/);
  meterOnly.destroy();

  const forced = await createMicAudio(context, input, { strong:true, suppressionForced:true });
  assert.equal(forced.canRecord, false);
  assert.ok(input.dest instanceof Worklet);
  await assert.rejects(forced.record(), /unavailable/);
  forced.destroy();

  const gate = new Node();
  await connectMicOutput(context, gate, destination);
  assert.ok(gate.dest instanceof Worklet);
  assert.equal(gate.dest.dest, destination);
  const onError = gate.dest.onprocessorerror;
  gate.disconnect = () => { throw Error('Already disconnected'); };
  onError();
  const replacement = gate.dest;
  onError();
  assert.equal(gate.dest, replacement);
  assert.ok(!(gate.dest instanceof Worklet));
  assert.equal(gate.dest.dest, destination);
});
