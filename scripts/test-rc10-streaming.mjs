// Pure Node regression tests. No browser process, devices, relay or network.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { RoomMedia } from '../src/browser/room-media.mjs';
import { ScreenShare } from '../src/browser/screen-share.mjs';
import { sendMetrics, senderConstraintText } from '../src/browser/streaming.mjs';
import { publishStills } from '../src/browser/voice-preview.mjs';

function publisher(t, maintainFps = true) {
  let tick;
  t.mock.method(globalThis, 'setInterval', fn => { tick = fn; });
  let timestamp = 0, framesEncoded = 0, frames = 0;
  const updates = [];
  let params = { encodings:[{maxFramerate:60, maxBitrate:14e6, scaleResolutionDownBy:1}] };
  const sender = {
    track: Object.freeze({kind:'video', contentHint:'motion'}),
    getParameters: () => structuredClone(params),
    setParameters: async next => {
      params = next;
      updates.push(next);
    },
  };
  const pc = {getSenders: () => [sender]};
  const active = {peer:{pc}, codec:'h264', options:{fps:60, resolution:1080, maintainFps}};
  const share = Object.assign(Object.create(ScreenShare.prototype), {active, draw() {}});
  share.watchQuality(active);
  const sample = async (encoded, {input = 60, height = 1080, limit = 'none', sourceHeight = 1080} = {}) => {
    timestamp += 1000;
    framesEncoded += encoded;
    frames += input;
    pc.getStats = async () => new Map([
      ['video', {id:'video', type:'outbound-rtp', kind:'video', mediaSourceId:'source',
        frameHeight:height, frameWidth:Math.round(height * 16 / 9), qualityLimitationReason:limit,
        timestamp, framesEncoded, bytesSent:timestamp * 450, targetBitrate:3.6e6}],
      ['source', {id:'source', type:'media-source', kind:'video', height:sourceHeight, frames, timestamp}],
    ]);
    await tick();
  };
  return {sample, active, updates};
}

test('1080p60 H264 with sustained 23 fps takes one motion step and waits for real recovery', async t => {
  const {sample, active, updates} = publisher(t);
  await sample(60);
  for (let i = 0; i < 3; i++) await sample(23, {limit:'bandwidth'});
  assert.equal(updates.length, 0);
  await sample(23, {limit:'bandwidth'});
  assert.equal(active.metrics.fps, 23);
  assert.equal(active.metrics.mbps, 3.6);
  assert.equal(active.limit, 'bandwidth');
  assert.match(active.diagnostics, /Browser capture 60 fps · Encoded 23 fps/);
  assert.deepEqual(updates, [{encodings:[{maxFramerate:60, maxBitrate:14e6, scaleResolutionDownBy:1.5}],
    degradationPreference:'maintain-resolution'}]);
  // Quiet menus, a sticky limit, then a short unthrottled spell.
  for (let i = 0; i < 12; i++) await sample(1, {input:1, height:720});
  for (let i = 0; i < 14; i++) await sample(60, {limit:'bandwidth', height:720});
  for (let i = 0; i < 9; i++) await sample(60, {height:720});
  assert.equal(updates.length, 1);
  await sample(60, {height:720});
  assert.equal(updates[1].encodings[0].scaleResolutionDownBy, 1);
  assert.equal(updates[1].degradationPreference, 'maintain-framerate');
});

test('automatic size oscillations on a moving, constant-size source settle at the lower size', async t => {
  const {sample, updates} = publisher(t);
  for (const height of [1080, 720, 1080, 720]) await sample(55, {height});
  assert.equal(updates.length, 1);
  assert.equal(updates[0].encodings[0].scaleResolutionDownBy, 1.5);
  for (let i = 0; i < 60; i++) await sample(23, {height:720});
  assert.equal(updates.length, 1, 'moderate pressure should never shrink below 720p');
});

test('a steady browser reduction is left alone and an application reduction can recover on a slower source', async t => {
  const {sample, updates} = publisher(t);
  for (const height of [1080, 960, 840, 720]) await sample(60, {height});
  assert.equal(updates.length, 0);
  for (let i = 0; i < 4; i++) await sample(23);
  assert.equal(updates[0].encodings[0].scaleResolutionDownBy, 1.5);
  for (let i = 0; i < 29; i++) await sample(30, {input:30, height:720});
  assert.equal(updates.length, 1);
  await sample(30, {input:30, height:720});
  assert.equal(updates[1].encodings[0].scaleResolutionDownBy, 1);
});

test('capture paths and concrete server limits remain distinguishable in detailed stats', () => {
  const browser = {stream:{}, metrics:{codec:'h264', fps:23}, limit:'bandwidth'};
  assert.match(sendMetrics(browser, true), /^H264 · 23 fps · Browser capture$/);
  assert.match(sendMetrics({nativeReady:true}, true), /Native capture/);
  assert.equal(senderConstraintText(browser), 'Bandwidth is limiting quality');
  browser.allocation = {limiting_reason:'server_upload'};
  assert.equal(senderConstraintText(browser), 'Server upload budget is limiting quality');
});

test('naturally slow sources, window resizes, brief dips and settings changes do not trigger scaling', async t => {
  const {sample, active, updates} = publisher(t);
  for (let i = 0; i < 10; i++) await sample(23, {input:23});
  for (const height of [1080, 720, 1080, 720, 1080]) await sample(55, {height, sourceHeight:height});
  for (let i = 0; i < 3; i++) await sample(23);
  active.fps4kGen = 1;
  for (let i = 0; i < 3; i++) await sample(23);
  await sample(60);
  assert.deepEqual(updates, []);
});

test('turning frame-rate priority off leaves the user’s requested resolution alone', async t => {
  const {sample, updates} = publisher(t, false);
  for (let i = 0; i < 20; i++) await sample(23, {limit:'cpu'});
  assert.deepEqual(updates, []);
});

class Element extends EventTarget {
  constructor(tag) {
    super();
    this.tag = tag;
    this.children = [];
    this.dataset = {};
    this.classList = {toggle() {}};
  }
  append(...nodes) {
    for (const n of nodes) {
      n.parent = this;
      this.children.push(n);
    }
  }
  replaceChildren(...nodes) { this.children = []; this.append(...nodes); }
  after(node) { this.parent.append(node); }
  remove() { this.parent.children = this.parent.children.filter(c => c !== this); }
  setAttribute(name, val) { this[name] = val; }
  removeAttribute(name) { delete this[name]; }
  pause() { this.paused = true; }
  querySelector(selector) {
    for (const child of this.children) {
      if (child.tag === selector || child.className?.split(' ').some(c => '.' + c === selector)) return child;
      const nested = child.querySelector(selector);
      if (nested) return nested;
    }
    return null;
  }
}

function room(t, observe = true) {
  let notify;
  const globals = {
    window:new EventTarget(),
    document:Object.assign(new EventTarget(), {
      createElement: tag => new Element(tag), getElementById: () => null, hasFocus: () => false,
    }),
    localStorage:{ getItem: () => null },
    MutationObserver:class { observe() {} disconnect() {} },
    IntersectionObserver: observe ? class {
      constructor(fn) { notify = fn; }
      observe() {}
      disconnect() {}
    } : undefined,
    MediaStream:class {
      constructor(tracks) { this.tracks = tracks; }
      getVideoTracks() { return this.tracks.filter(t => t.kind === 'video'); }
    },
  };
  for (const [key, val] of Object.entries(globals)) {
    const old = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, {value:val, configurable:true});
    t.after(() => old ? Object.defineProperty(globalThis, key, old) : delete globalThis[key]);
  }
  const store = {cancel:new AbortController(), host:t.mock.fn()};
  const media = new RoomMedia(store, 7, new Element('main'));
  media.selectedRoom = 3;
  media.memberBadge = () => new Element('b');
  const track = Object.freeze({kind:'video', readyState:'live', enabled:true});
  const active = {channel:3, live:true, stream:new MediaStream([track, {kind:'audio'}])};
  media.screenShare = {active};
  return {media, active, track, intersect:ratio => notify([{intersectionRatio:ratio}])};
}

test('local sender follows actual focus, visibility, fullscreen, source and stage without touching publication', t => {
  const {media, active, track, intersect} = room(t);
  media.drawSender(active);
  const tile = media.senderTile, video = tile.querySelector('video');
  const paused = tile.querySelector('.sender-preview-paused');
  assert.ok(!video.srcObject);
  intersect(1);
  assert.deepEqual(video.srcObject.tracks, [track]);
  const initial = video.srcObject;
  media.drawSender(active);
  assert.equal(video.srcObject, initial, 'a stats refresh must not restart preview');
  assert.ok(video.muted && video.disableRemotePlayback && paused.hidden);
  window.dispatchEvent(new Event('blur'));
  assert.ok(!paused.hidden && video.paused && video.srcObject === null);
  document.hidden = true;
  window.dispatchEvent(new Event('focus'));
  assert.equal(video.srcObject, null);
  document.hidden = false;
  document.dispatchEvent(new Event('visibilitychange'));
  assert.equal(video.srcObject.tracks[0], track);
  document.fullscreenElement = {contains:() => false};
  document.dispatchEvent(new Event('fullscreenchange'));
  assert.equal(video.srcObject, null);
  document.fullscreenElement = null;
  document.dispatchEvent(new Event('fullscreenchange'));
  assert.equal(video.srcObject.tracks[0], track);
  intersect(0);
  assert.equal(video.srcObject, null);
  const replacement = Object.freeze({kind:'video'});
  active.stream = new MediaStream([replacement]);
  intersect(1);
  assert.equal(video.srcObject.tracks[0], replacement);
  media.drawSender(null);
  intersect(1);
  assert.equal(video.srcObject, null);
  assert.equal(media.store.host.mock.callCount(), 0);
});

test('native sender removes its local frame while hidden and resumes without an observer or initial focus', t => {
  const {media, active} = room(t, false);
  delete active.stream;
  active.previewFrame = 'https://picker.noise.invalid/preview.html';
  media.drawSender(active);
  const frame = () => media.senderTile.querySelector('iframe');
  assert.equal(frame().src, active.previewFrame);
  window.dispatchEvent(new Event('blur'));
  assert.equal(frame(), null);
  window.dispatchEvent(new Event('focus'));
  assert.equal(frame().src, active.previewFrame);
  media.selectedRoom = null;
  media.syncSenderPreview();
  assert.equal(frame(), null);
  assert.equal(media.store.host.mock.callCount(), 0);
});

test('only the desktop bundle can provide a native preview frame', async t => {
  room(t, false);
  window.__noiseDesktop = {startNativeShare:async () => ({shareId:8})};
  const local = 'https://picker.noise.invalid/preview.html';
  for (const previewFrame of [local, 'https://room.example/preview.html', local + '?source=room']) {
    const share = Object.assign(Object.create(ScreenShare.prototype), {
      preferences:{nativeGpu:true}, nativeAvailable:true, caps:{previewFrame},
      store:{host:async () => ({tracks:[]})}, getNativeCredentials:() => ({}), draw() {},
    });
    await share.start(3, {preset:'Auto', fps:60, bitrate:15});
    assert.equal(share.active.nativeId, 8);
    assert.equal(share.active.previewFrame, previewFrame === local ? local : undefined);
  }
});

test('own Watch and room stills never request a loopback, mixed rooms explicitly exclude self', async t => {
  const {media} = room(t);
  const own = {kind:'video', member_id:7, track:10, generation:1};
  const other = {...own, member_id:8, track:11};
  const channel = {channel:3, tracks:[own], preview:{stills:[own, other]}};
  media.rooms.set(3, channel);
  media.paintStills = () => {};
  assert.equal(await media.startWatching(3, own), false);
  assert.equal(await media.watch(3, own), false);
  assert.deepEqual(media.playableVideos(3), []);
  media.syncStills(channel, [own]);
  assert.equal(media.store.host.mock.callCount(), 0);
  media.syncStills(channel, [own, other]);
  media.stopStills();
  assert.deepEqual(media.store.host.mock.calls[0].arguments[1], {op:'stills',channel:3,exclude_self:true});
});

test('opt-in room stills release their separate video before upload', async t => {
  const {track} = room(t);
  const jpg = readFileSync(new URL('../tests/fixtures/stills/baseline.jpg', import.meta.url)).toString('base64');
  const video = Object.assign(new Element('video'), {
    videoWidth:1920, videoHeight:1080,
    play() { this.onloadeddata(); return Promise.resolve(); },
  });
  document.createElement = tag => tag === 'video' ? video : {
    getContext: () => ({drawImage() {}, fillRect() {}}),
    toDataURL: () => 'data:image/jpeg;base64,' + jpg,
  };
  const send = t.mock.fn(() => video.srcObject);
  const stop = publishStills(track, send);
  await new Promise(resolve => setImmediate(resolve));
  stop();
  assert.equal(send.mock.callCount(), 1);
  assert.equal(send.mock.calls[0].result, null);
  assert.ok(video.paused);
});
