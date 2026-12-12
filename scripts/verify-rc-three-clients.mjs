// Three independent copies of the shipping web client in a disposable Windows guest.
// All capture is generated locally. No user login, profile, desktop or microphone.
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import path from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { launchBrowser } from './browser/cdp.mjs';
import { recoveryHost, until } from './browser/recovery-host.mjs';

assert.equal(process.env.NOISE_TEST_DISPOSABLE_GUEST, '1');
const host = await recoveryHost(path.resolve(process.argv[2]));
const clients = [];
const room = '.live-room[data-room-name="recovery-room"] ';
const all = fn => Promise.all(clients.map(fn));
const check = (client, condition, label) => until(label, () => client.evaluate(condition), 25000);
async function click(client, selector) {
  const expr = 'document.querySelector(' + JSON.stringify(selector) + ')';
  await check(client, expr + ' && !' + expr + '.disabled', selector);
  await client.evaluate(expr + '.click()');
}

// Runs only in the temporary browser profiles. The real call, publication,
// subscription, stats and rendering logic all come from the host binary.
function synthetic(index, large) {
  localStorage.setItem('noise.web.media.v1', JSON.stringify({
    nativeGpu: false, fps: 30, bitrate: 2, resolution: 720, audio: false, codec: 'auto',
  }));
  const peers = [];
  let mic = 0, screen = 0;
  const PC = RTCPeerConnection;
  window.RTCPeerConnection = class extends PC {
    constructor(...args) { super(...args); peers.push(this); }
  };
  Object.defineProperty(navigator.mediaDevices, 'enumerateDevices', {
    value: async () => [{ kind: 'audioinput', label: 'Synthetic', deviceId: 'virtual' }],
  });
  Object.defineProperty(navigator.mediaDevices, 'getUserMedia', { value: async options => {
    if (!options.audio || options.video || ++mic !== 1) throw Error('Unexpected capture');
    const ctx = new AudioContext();
    const src = ctx.createOscillator();
    src.frequency.value = 370 + index * 100;
    const dest = ctx.createMediaStreamDestination();
    src.connect(dest);
    src.start();
    await ctx.resume();
    return dest.stream;
  }});
  Object.defineProperty(navigator.mediaDevices, 'getDisplayMedia', { value: async () => {
    if (++screen !== 1) throw Error('Unexpected second share');
    const c = document.createElement('canvas');
    c.width = large ? 1280 : 640; c.height = large ? 720 : 360;
    const g = c.getContext('2d');
    if (large) g.scale(2, 2);
    let t = 0;
    const draw = () => {
      g.fillStyle = ['#d51e23', '#20d122', '#2a23da'][index];
      g.fillRect(0, 0, 640, 360);
      g.fillStyle = '#fff';
      g.fillRect(100 + (t++ * 11) % 500, 60, 25, 240);
    };
    draw();
    const stream = c.captureStream(30);
    const interval = setInterval(() => stream.active ? draw() : clearInterval(interval), 1000 / 30);
    return stream;
  }});
  const inbound = async () => {
    const rows = [];
    for (const [i, pc] of peers.entries()) {
      if (pc.connectionState !== 'connected') continue;
      for (const r of (await pc.getStats()).values()) {
        if (r.type === 'inbound-rtp' && r.packetsReceived > 0) rows.push({
          id: i + '/' + r.id, kind: r.kind, packets: r.packetsReceived,
          energy: r.totalAudioEnergy, frames: r.framesDecoded, lost: r.packetsLost,
        });
      }
    }
    return rows;
  };
  const tiles = () => [...document.querySelectorAll('.media-tile video:not(.share-offer-preview)')].filter(v => v.videoWidth && !v.paused);
  window.debugSix = async () => ({ mic, screen, tiles: tiles().length,
    visible: [...document.querySelectorAll('video')].map(v=>[v.className, v.videoWidth, v.paused]),
    stats: await inbound(), states: peers.map(p => p.connectionState) });
  window.readySix = async () => {
    const rows = await inbound();
    return tiles().length === 2 && rows.filter(r => r.frames > 8).length === 2 &&
      rows.filter(r => r.energy > 0.0001).length === 2;
  };
  window.startSix = async () => {
    const first = await inbound();
    const start = performance.now();
    const monitors = tiles().map(v => {
      const strip = document.createElement('canvas');
      strip.width = strip.height = 1;
      const ctx = strip.getContext('2d', { willReadFrequently: true });
      const read = () => {
        ctx.drawImage(v, 20, 20, 1, 1, 0, 0, 1, 1);
        const rgb = [...ctx.getImageData(0, 0, 1, 1).data].slice(0, 3);
        return rgb.indexOf(Math.max(...rgb));
      };
      let previous = start, max = 0, count = 0;
      const color = read();
      let token;
      const observe = () => {
        const now = performance.now();
        max = Math.max(max, now - previous);
        previous = now;
        count++;
        token = v.requestVideoFrameCallback(observe);
      };
      token = v.requestVideoFrameCallback(observe);
      return end => {
        v.cancelVideoFrameCallback(token);
        return { color, correct: v.isConnected && read() === color, count,
          gapMs: Math.ceil(Math.max(max, end - previous)), width: v.videoWidth, height: v.videoHeight };
      };
    });
    window.stopSix = async () => {
      const end = performance.now();
      const videos = monitors.map(stop => stop(end));
      const last = await inbound();
      const deltas = first.map(a => {
        const b = last.find(r => r.id === a.id);
        if (!b) return { kind: a.kind, replaced: true };
        return { kind: a.kind, packets: b.packets - a.packets, lost: b.lost - a.lost,
          active: a.kind === 'audio' ? b.energy > a.energy : b.frames > a.frames };
      });
      return { mic, screen, videos, deltas, ms: Math.round(end - start) };
    };
    return true;
  };
}

try {
  const users = [['testguest', 'test-password-918']];
  for (let i = 1; i < 3; i++) {
    const secret = randomBytes(32).toString('base64url');
    const account = (session, op, options) => host.api(session, 'account', { op, ...options });
    const { invite } = await account(host.owner, 'create_invite', { expires_at: Math.floor(Date.now()/1000) + 3600 });
    await account(null, 'join', { invite, join_secret: secret, display_name: 'fixture' + i });
    const username = 'fixture' + i;
    const password = randomBytes(16).toString('hex');
    await account(secret, 'upgrade', { username, password });
    users.push([username, password]);
  }
  for (const [i, [username, password]] of users.entries()) {
    const client = await launchBrowser({ label: 'triad-' + i, browser: 'edge', disableGpu: true });
    clients.push(client);
    await client.navigate(host.client);
    await client.evaluate('(' + synthetic.toString() + ')(' + i + ',' + process.argv.includes('--720p') + ')');
    await client.evaluate("document.querySelector('#username').value=" + JSON.stringify(username) +
      "; document.querySelector('#password').value=" + JSON.stringify(password) + "; document.querySelector('#login').requestSubmit()");
    await click(client, room + '[data-action=join-voice]');
    await click(client, '.join-options > :first-child');
    await click(client, '.join-actions button:last-child');
    await check(client, "document.querySelector('.media-call')?.textContent.includes('Voice connected')", 'voice connected');
    console.log('Joined synthetic voice', i);
  }
  for (const client of clients) {
    await click(client, room + '[data-action=share-screen]');
    await click(client, '.stream-sheet[open] .submit');
    await check(client, 'document.querySelector(' + JSON.stringify(room + '[data-action=share-screen]') +
      ")?.title.includes('Sharing picture')", 'share start');
  }
  console.log('Three shares live');
  await all(async client => {
    const watch = room + '.media-source [data-action=watch-stream]';
    for (let i = 0; i < 2; i++) {
      await click(client, watch + '[aria-pressed=false]:enabled');
      await check(client, 'document.querySelectorAll(' + JSON.stringify(watch + '[aria-pressed=true]') + ').length===' + (i + 1), 'watch ' + i);
    }
    await check(client, 'readySix()', 'two moving videos and two audible voices');
  });
  await all(client => client.evaluate('startSix()'));
  await sleep(6000);
  // Only HTTP control traffic is interrupted. Established WebRTC should
  // continue independently. Check the actual outage and recovery.
  await host.stopProxy();
  await assert.rejects(fetch(host.client, { signal: AbortSignal.timeout(1500) }));
  await sleep(3500);
  await host.resumeProxy();
  assert.equal((await fetch(host.client)).status, 200);
  await sleep(10000);
  const reports = await all(client => client.evaluate('stopSix()'));
  console.log(JSON.stringify(reports));
  for (const [i, r] of reports.entries()) {
    assert.equal(r.mic, 1);
    assert.equal(r.screen, 1);
    assert.deepEqual(r.videos.map(v => v.color).sort(), [0, 1, 2].filter(j => j !== i));
    for (const kind of ['audio', 'video']) assert.equal(r.deltas.filter(d => d.kind === kind).length, 2);
    assert.ok(r.deltas.every(d => d.active && d.packets > 10 * r.ms / 1000));
    const width = process.argv.includes('--720p') ? 1280 : 640;
    assert.ok(r.videos.every(v => v.width === width && v.height === width * 9 / 16), 'requested dimensions');
    assert.ok(r.videos.every(v => v.correct && v.count >= 15 * r.ms / 1000 && v.gapMs <= 250));
  }
  console.log('PASS three real clients retained six video and six voice legs across a proxy interruption');
} catch (error) {
  console.log('Media state', JSON.stringify(await all(client => client.evaluate('window.debugSix?.()'))));
  throw error;
} finally {
  await Promise.allSettled(clients.map(client => client.close()));
  await host.dispose();
}
