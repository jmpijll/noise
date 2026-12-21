// Phone (iPhone PWA) voice: receive gain where element volume is fixed,
// a limiter above 100 %, the receive context after an interruption, the
// page's audio session and no microphone reopened from the background.
// Synthetic Web Audio and media stubs: no device audio or capture.
//
// Run: node --test scripts/test-phone-voice.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import { RoomMedia, audioSessionType, elementVolumeFixed } from '../src/browser/room-media.mjs';

const param = (value = 0) => ({ value, targets: [], setTargetAtTime(v) { this.value = v; this.targets.push(v); } });

class FakeNode {
  constructor(kind, ctx) { this.kind = kind; this.ctx = ctx; this.outputs = []; ctx.nodes.push(this); }
  connect(next) { this.outputs.push(next); return next; }
  disconnect() { this.outputs = []; }
}

class FakeContext {
  constructor() {
    this.state = FakeContext.initialState;
    this.currentTime = 0;
    this.nodes = [];
    this.listeners = [];
    this.resumes = 0;
    this.allowResume = FakeContext.allowResume;
    FakeContext.made.push(this);
  }
  addEventListener(type, fn) { if (type === 'statechange') this.listeners.push(fn); }
  setState(state) { this.state = state; for (const fn of this.listeners) fn(); }
  resume() {
    this.resumes++;
    if (!this.allowResume) return Promise.reject(Object.assign(Error('gesture'), { name: 'NotAllowedError' }));
    this.setState('running');
    return Promise.resolve();
  }
  close() { this.state = 'closed'; return Promise.resolve(); }
  createMediaStreamSource(stream) { const n = new FakeNode('source', this); n.stream = stream; return n; }
  createGain() { const n = new FakeNode('gain', this); n.gain = param(1); return n; }
  createDynamicsCompressor() {
    const n = new FakeNode('limiter', this);
    for (const k of ['threshold', 'knee', 'ratio', 'attack', 'release']) n[k] = param();
    return n;
  }
  createAnalyser() { const n = new FakeNode('analyser', this); n.fftSize = 0; return n; }
  createMediaStreamDestination() { const n = new FakeNode('dest', this); n.stream = { dest: true }; return n; }
}
FakeContext.made = [];
FakeContext.initialState = 'running';
FakeContext.allowResume = true;

function audioEl(fixedVolume = false, dataset = {}) {
  let volume = 1;
  return {
    tagName: 'AUDIO', dataset, muted: false, paused: true, srcObject: null, plays: 0, isConnected: true,
    get volume() { return volume; },
    set volume(v) { if (!fixedVolume) volume = v; },
    play() { this.plays++; this.paused = false; return Promise.resolve(); },
    pause() { this.paused = true; },
    remove() { this.isConnected = false; },
    setSinkId() { return Promise.resolve(); },
  };
}

function setup(t, { fixedVolume = false, hidden = false, session = true } = {}) {
  const saved = {};
  for (const key of ['document', 'navigator', 'AudioContext', 'MediaStream']) saved[key] = Object.getOwnPropertyDescriptor(globalThis, key);
  t.after(() => {
    for (const [key, desc] of Object.entries(saved)) {
      if (desc) Object.defineProperty(globalThis, key, desc); else delete globalThis[key];
    }
  });
  const doc = { hidden, createElement: () => audioEl(fixedVolume) };
  const audioSession = session ? { type: 'auto', history: [] } : undefined;
  if (audioSession) {
    let type = 'auto';
    Object.defineProperty(audioSession, 'type', { get: () => type, set: (v) => { type = v; audioSession.history.push(v); }, enumerable: true });
  }
  const deviceListeners = [];
  const nav = {
    audioSession,
    mediaDevices: { addEventListener: (_t, fn) => deviceListeners.push(fn), removeEventListener() {} },
  };
  for (const [key, value] of Object.entries({ document: doc, navigator: nav, AudioContext: FakeContext, MediaStream: class { constructor(tracks) { this.tracks = tracks; } } }))
    Object.defineProperty(globalThis, key, { value, configurable: true, writable: true });
  FakeContext.made.length = 0;
  FakeContext.initialState = 'running';
  FakeContext.allowResume = true;

  const media = Object.create(RoomMedia.prototype);
  const outputs = [];
  Object.assign(media, {
    memberPipes: new Map(), blocked: new Set(), boostCtx: null, voiceVolume: 1, soundboardVolume: 1,
    userVolumes: new Map(), outputId: '', game: null, call: null,
    life: new AbortController(),
    playButton: { hidden: true },
    outputs: {
      append: (...els) => outputs.push(...els),
      querySelectorAll: () => outputs.filter((el) => el.isConnected),
    },
  });
  return { media, doc, audioSession, outputs };
}

const flush = () => new Promise((resolve) => setImmediate(resolve));

test('element volume probe: fixed on WebKit phones, settable elsewhere', () => {
  assert.equal(elementVolumeFixed({ createElement: () => audioEl(true) }), true);
  assert.equal(elementVolumeFixed({ createElement: () => audioEl(false) }), false);
  assert.equal(elementVolumeFixed({ createElement: () => { throw Error('no DOM'); } }), false);
});

test('where element volume is fixed, every level other than 100 % uses a gain node', async (t) => {
  const { media } = setup(t, { fixedVolume: true });
  const quiet = audioEl(true, { memberId: '4' });
  const pipe = { rawTrack: { kind: 'audio' } };
  media.memberPipes.set(quiet, pipe);
  assert.equal(media.applyGain(quiet, pipe, 0.5), true);
  assert.equal(pipe.gainNode.gain.value, 0.5);
  assert.equal(quiet.srcObject.dest, true, 'plays the processed stream');
  // Later changes move the same gain node.
  media.applyGain(quiet, pipe, 0);
  assert.equal(pipe.gainNode.gain.value, 0);
  media.applyGain(quiet, pipe, 2);
  assert.equal(pipe.gainNode.gain.value, 2);
  // At exactly 100 % no pipe is needed.
  const plain = audioEl(true, { memberId: '5' });
  const plainPipe = { rawTrack: { kind: 'audio' } };
  assert.equal(media.applyGain(plain, plainPipe, 1), false);
  assert.equal(plainPipe.gainNode, undefined);
  await flush();
});

test('desktop browsers keep element volume below 100 % and boost above it', async (t) => {
  const { media } = setup(t, { fixedVolume: false });
  const el = audioEl(false, { memberId: '4' });
  const pipe = { rawTrack: { kind: 'audio' } };
  assert.equal(media.applyGain(el, pipe, 0.5), false);
  assert.equal(el.volume, 0.5);
  assert.equal(pipe.gainNode, undefined);
  assert.equal(media.applyGain(el, pipe, 2), true);
  assert.equal(el.volume, 1);
  assert.equal(pipe.gainNode.gain.value, 2);
  await flush();
});

test('boost: source → gain → limiter just under full scale → output', async (t) => {
  const { media } = setup(t);
  const el = audioEl(false, { memberId: '4' });
  const pipe = { rawTrack: { kind: 'audio' } };
  media.memberPipes.set(el, pipe);
  media.applyGain(el, pipe, 2);
  const ctx = FakeContext.made[0];
  assert.equal(FakeContext.made.length, 1);
  assert.deepEqual(pipe.source.outputs.map((n) => n.kind), ['gain']);
  assert.deepEqual(pipe.gainNode.outputs.map((n) => n.kind), ['limiter']);
  assert.deepEqual(pipe.limiter.outputs.map((n) => n.kind), ['dest']);
  assert.equal(pipe.limiter.threshold.value, -1);
  assert.equal(pipe.limiter.ratio.value, 20);
  // A second member shares the same receive context.
  const other = audioEl(false, { memberId: '6' });
  const otherPipe = { rawTrack: { kind: 'audio' } };
  media.applyGain(other, otherPipe, 1.5);
  assert.equal(otherPipe.ctx, ctx);
  media.cleanupAudioPipe(el);
  assert.deepEqual(pipe.limiter.outputs, []);
  await flush();
});

test('an interrupted receive context shows Enable playback, and resumes on return', async (t) => {
  const { media, doc } = setup(t);
  const el = audioEl(false, { memberId: '4' });
  const pipe = { rawTrack: { kind: 'audio' } };
  media.memberPipes.set(el, pipe);
  media.applyGain(el, pipe, 2);
  await flush();
  const ctx = pipe.ctx;
  assert.equal(media.blocked.size, 0);
  assert.equal(media.playButton.hidden, true);

  // A phone call, Siri or the lock screen interrupts the context.
  doc.hidden = true;
  ctx.allowResume = false;
  ctx.setState('interrupted');
  assert.equal(media.blocked.has(el), true);
  assert.equal(media.playButton.hidden, false);
  // Still in the background: nothing is resumed or replayed.
  media.resumePlayback();
  assert.equal(ctx.resumes, 1, 'only the creation resume');

  // Visible again, resume refused without a gesture: still blocked.
  doc.hidden = false;
  media.resumePlayback();
  await flush();
  assert.equal(ctx.resumes, 2);
  assert.equal(media.blocked.has(el), true);
  assert.equal(media.playButton.hidden, false);

  // The resume succeeds (interruption over, or the Enable playback tap).
  ctx.allowResume = true;
  media.resumePlayback();
  await flush();
  assert.equal(ctx.state, 'running');
  assert.equal(media.blocked.has(el), false);
  assert.equal(media.playButton.hidden, true);
});

test('outputs WebKit paused play again when the page returns', async (t) => {
  const { media, outputs, doc } = setup(t);
  const el = audioEl(false, { memberId: '4' });
  el.srcObject = { id: 's' };
  el.paused = true;
  outputs.push(el);
  doc.hidden = true;
  media.resumePlayback();
  assert.equal(el.plays, 0);
  doc.hidden = false;
  media.resumePlayback();
  assert.equal(el.plays, 1);
  // A detached or blocked output is left to the Enable playback button.
  const held = audioEl(false, { memberId: '6' });
  held.srcObject = { id: 't' };
  outputs.push(held);
  media.blocked.add(held);
  el.paused = true;
  media.resumePlayback();
  assert.equal(held.plays, 0);
  await flush();
});

test('audio session: play and record only while this page holds a microphone', (t) => {
  assert.equal(audioSessionType(null), 'auto');
  assert.equal(audioSessionType({ listening: true, stream: null }), 'auto');
  assert.equal(audioSessionType({ listening: false, stream: null }), 'auto');
  assert.equal(audioSessionType({ listening: false, stream: {} }), 'play-and-record');
  assert.equal(audioSessionType({ listening: true, stream: {} }), 'auto');
  const { media, audioSession } = setup(t);
  media.call = { listening: false, stream: {} };
  media.syncAudioSession();
  assert.equal(audioSession.type, 'play-and-record');
  media.syncAudioSession();
  assert.deepEqual(audioSession.history, ['play-and-record'], 'no redundant writes');
  media.call = null;
  media.syncAudioSession();
  assert.equal(audioSession.type, 'auto');
});

test('audio session absent (not WebKit): no error', (t) => {
  const { media } = setup(t, { session: false });
  media.call = { listening: false, stream: {} };
  assert.doesNotThrow(() => media.syncAudioSession());
});

function lostMic(media, autoFallback) {
  const captures = [];
  const listens = [];
  media.preferences = { autoFallback };
  media.capture = (call) => captures.push(call);
  media.listen = (call, issue) => listens.push(issue);
  media.finishActivation = () => {};
  media.detachSpeakingProbe = () => {};
  media.setNet = () => {};
  const track = { label: 'Mic', stop() {}, getSettings: () => ({}) };
  const stream = { getAudioTracks: () => [track], getTracks: () => [track] };
  const call = {
    stream, mic: { value: 'x' }, net: '', publishGen: 0,
    publisher: { close() {} }, sendTrack: { stop() {} },
    transmit: { close: () => Promise.resolve() },
  };
  media.call = call;
  media.monitorMic(call, stream);
  track.onended();
  return { captures, listens, call };
}

test('a microphone lost in the background is never reopened by itself', (t) => {
  const { media, audioSession } = setup(t, { hidden: true });
  audioSession.type = 'play-and-record';
  const { captures, listens, call } = lostMic(media, true);
  assert.deepEqual(listens, ['unplug']);
  assert.equal(captures.length, 0);
  assert.equal(call.stream, null);
  assert.equal(audioSession.type, 'auto', 'session returns to playback default');
});

test('a microphone lost while visible stays off even after a legacy fallback opt-in', (t) => {
  const { media } = setup(t, { hidden: false });
  const { captures, call } = lostMic(media, true);
  assert.equal(captures.length, 0);
  assert.equal(call.mic.value, 'x');
  const off = setup(t, { hidden: false });
  assert.equal(lostMic(off.media, false).captures.length, 0);
});

test('a context created held keeps Enable playback until a tap resumes it', async (t) => {
  const { media } = setup(t, { fixedVolume: true });
  // iPhone: the receive context starts suspended and resumes only from a gesture.
  FakeContext.initialState = 'suspended';
  FakeContext.allowResume = false;
  const el = audioEl(true, { memberId: '4' });
  const pipe = { rawTrack: { kind: 'audio' } };
  media.memberPipes.set(el, pipe);
  media.applyGain(el, pipe, 0.5);
  const ctx = pipe.ctx;
  await flush();
  assert.equal(ctx.state, 'suspended');
  assert.equal(el.paused, false, 'the element itself plays');
  assert.equal(media.blocked.has(el), true, 'its output is silent: still blocked');
  assert.equal(media.playButton.hidden, false, 'Enable playback stays offered');

  // A tap that the browser refuses: the button stays.
  media.enablePlayback();
  await flush();
  assert.equal(ctx.resumes, 2);
  assert.equal(media.blocked.has(el), true);
  assert.equal(media.playButton.hidden, false);

  // An interruption mid-call, then the element resolving play while held.
  ctx.allowResume = true;
  media.enablePlayback();
  await flush();
  assert.equal(ctx.state, 'running');
  assert.equal(media.blocked.has(el), false);
  assert.equal(media.playButton.hidden, true);
  ctx.allowResume = false;
  ctx.setState('interrupted');
  media.play(el);
  await flush();
  assert.equal(media.blocked.has(el), true, 'play() never hides the button over a held context');
  assert.equal(media.playButton.hidden, false);
});

test('plain outputs without a receive context still clear blocked on play', async (t) => {
  const { media } = setup(t);
  const el = audioEl(false, { memberId: '4' });
  el.srcObject = { id: 's' };
  media.blocked.add(el);
  media.play(el);
  await flush();
  assert.equal(media.blocked.has(el), false);
  assert.equal(media.playButton.hidden, true);
});

test('stream audio volume and ducking use the gain path only where element volume is fixed', async (t) => {
  for (const fixedVolume of [true, false]) {
    const { media } = setup(t, { fixedVolume });
    media.gameVolume = 0.8;
    media.preferences = { streamDuck: 50 };
    media.call = {};
    media.paintSpeaker = () => {};
    media.rememberVoice = (key, value) => { media.preferences[key] = value; };
    const audio = audioEl(fixedVolume, { source: 'game' });
    media.game = { view: { volume: null }, audio };
    media.attach(audio, { kind: 'audio' });
    const pipe = media.memberPipes.get(audio);
    if (fixedVolume) {
      assert.equal(pipe.gainNode.gain.value, 0.8);
      media.duckStream(true);
      assert.equal(pipe.gainNode.gain.value, 0.4, 'ducked through the gain node');
      media.speechAt = -Infinity;
      media.duckStream(false);
      assert.equal(pipe.gainNode.gain.value, 0.8);
      media.setStreamDuck(0);
      media.duckStream(true);
      assert.equal(pipe.gainNode.gain.value, 0.8, 'no duck when Off');
    } else {
      assert.equal(pipe, undefined, 'desktop: no pipe for stream audio');
      assert.equal(audio.volume, 0.8);
      media.duckStream(true);
      assert.equal(audio.volume, 0.4);
    }
    await flush();
  }
});

test('Click for sound on a stream resumes a held receive context too', async (t) => {
  const { media } = setup(t, { fixedVolume: true });
  FakeContext.initialState = 'suspended';
  FakeContext.allowResume = false;
  media.gameVolume = 0.5;
  media.paintSpeaker = () => {};
  const audio = audioEl(true, { source: 'game' });
  media.game = { view: { volume: null }, audio };
  media.attach(audio, { kind: 'audio' });
  await flush();
  const ctx = media.memberPipes.get(audio).ctx;
  assert.equal(media.blocked.has(audio), true);
  assert.equal(media.playButton.hidden, true, 'stream sound is offered on its picture, not Enable playback');
  ctx.allowResume = true;
  media.enablePlayback(audio);
  await flush();
  assert.equal(ctx.state, 'running');
  assert.equal(media.blocked.has(audio), false);
});
