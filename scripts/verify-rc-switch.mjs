// Real Windows WebView2, two local Noise servers, one independent Edge
// watcher. The WebView2 publisher uses the browser sharing path (synthetic
// canvas only). No screen picker, native encoder, microphone or real account.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { launchBrowser } from './browser/cdp.mjs';
import { recoveryHost, until } from './browser/recovery-host.mjs';

assert.equal(process.platform, 'win32');
assert.equal(process.env.NOISE_TEST_DISPOSABLE_GUEST, '1', 'Run only in a disposable Windows guest');
const exe = path.resolve(process.argv[2]);
const binary = path.join(path.dirname(exe), 'noise-server.exe');
const profile = await fs.mkdtemp(path.join(os.tmpdir(), 'noise-switch-'));

// Served by the test proxy only. Report phase names, never page contents.
async function drive(source, other) {
  const desktop = window.__noiseDesktop;
  if (!desktop) return;
  const report = async name => (await fetch('/fixture/' + name)).json();
  const wait = async (label, test) => {
    await report(label);
    for (let i = 0; i < 180; i++) {
      if (await test()) return;
      await new Promise(resolve => setTimeout(resolve, 150));
    }
    throw Error(label);
  };
  const el = selector => document.querySelector(selector);
  try {
    localStorage.setItem('noise.web.media.v1', JSON.stringify({
      nativeGpu: false, fps: 30, bitrate: 2, resolution: 720, audio: false, codec: 'auto',
    }));
    let stream, painter, requests = 0;
    Object.defineProperty(navigator.mediaDevices, 'getUserMedia', {
      value: async () => { throw Error('No devices in this test'); },
    });
    Object.defineProperty(navigator.mediaDevices, 'getDisplayMedia', { value: async () => {
      if (!source || ++requests !== 1) throw Error('Unexpected capture');
      const canvas = document.createElement('canvas');
      canvas.width = 640;
      canvas.height = 360;
      const ctx = canvas.getContext('2d');
      let tick = 0;
      const draw = () => {
        ctx.fillStyle = '#226';
        ctx.fillRect(0, 0, canvas.width, canvas.height);
        ctx.fillStyle = '#f90';
        ctx.fillRect(++tick * 9 % 600, 0, 40, canvas.height);
      };
      draw();
      stream = canvas.captureStream(25);
      painter = setInterval(draw, 40);
      return stream;
    }});
    await wait('login', () => document.readyState === 'complete' && el('#login'));
    el('#username').value = 'testguest';
    el('#password').value = 'test-password-918';
    el('#login').requestSubmit();
    await wait('synced', () => el('#menu-refresh')?.dataset.synced && !el('#panes').hidden);
    const shown = async () => (await desktop.getState()).openServers.find(s => s.shown)?.url;
    if (!source) {
      await wait('visible', async () => await shown() === location.href);
      await wait('watching-other-server', async () => (await report('poll')).watched);
      await desktop.openServer(other);
      return;
    }
    const button = '.live-room[data-room-name="recovery-room"] [data-action=share-screen]';
    await wait('share', () => el(button) && !el(button).disabled);
    el(button).click();
    await wait('sheet', () => el('.stream-sheet[open] .submit'));
    el('.stream-sheet .submit').click();
    await wait('live', () => el(button)?.title.includes('Sharing picture'));
    await wait('awaiting-viewer', async () => (await report('poll')).ready);
    await desktop.openServer(other);
    await wait('away', async () => await shown() === other);
    await wait('returning', async () => await shown() === location.href);
    if (requests !== 1 || stream.getVideoTracks()[0].readyState !== 'live') throw Error('Lost share');
    await wait('back-on-source', async () => (await report('poll')).returned);
    el(button).click();
    await wait('stopping', () => stream.getTracks().every(t => t.readyState === 'ended'));
    clearInterval(painter);
    await report('done');
  } catch {
    await report('failure');
  }
}

let a, b, watcher, child, failure;
const phases = { a: [], b: [] };
const status = { ready: false, watched: false, returned: false };
const driver = name => ({
  script: () => '(' + drive.toString() + ')(' + (name === 'a') + ',' +
    JSON.stringify(name === 'a' ? b.client : a.client) + ');',
  report: phase => {
    if (phase !== 'poll') {
      if (phase === 'failure') failure = Error(name + ' stopped during ' + phases[name].at(-1));
      phases[name].push(phase);
    }
    return status;
  },
});
const wait = (label, test) => until(label, () => {
  if (failure) throw failure;
  assert.equal(child?.exitCode ?? null, null, 'Windows client exited unexpectedly');
  return test();
}, 20000);

try {
  a = await recoveryHost(binary, driver('a'));
  b = await recoveryHost(binary, driver('b'));
  const viewer = randomBytes(32).toString('base64url');
  const account = (s, op, opts) => a.api(s, 'account', { op, ...opts });
  const { invite } = await account(a.owner, 'create_invite', { expires_at: Math.floor(Date.now()/1000) + 3600 });
  await account(null, 'join', { invite, join_secret: viewer, display_name: 'fixture-watcher' });
  await account(viewer, 'upgrade', { username: 'testviewer', password: 'test-password-708' });
  watcher = await launchBrowser({ label: 'switch-watcher', browser: 'edge', disableGpu: true });
  const js = code => watcher.evaluate(code);
  await watcher.navigate(a.client);
  await js("document.querySelector('#username').value='testviewer'; document.querySelector('#password').value='test-password-708'; document.querySelector('#login').requestSubmit()");
  await wait('viewer sync', () => js("!!document.querySelector('#menu-refresh')?.dataset.synced"));
  await fs.mkdir(path.join(profile, 'Noise'));
  const config = path.join(profile, 'Noise', 'desktop.json');
  // Start as an upgraded client would, with no command-line save and no
  // backup. The old profile must remain byte-identical until the first edit.
  const before = JSON.stringify({
    prefs: { duckPercent: 20 },
    servers: [a, b].map((h, i) => ({ url: h.client, name: 'Test ' + i, lastUsed: 1 })),
    lastServer: a.client,
  });
  await fs.writeFile(config, before);
  child = spawn(exe, [], { windowsHide: true, stdio: 'ignore', env: { ...process.env, LOCALAPPDATA: profile } });
  await once(child, 'spawn');
  await wait('sharing from A', () => phases.a.includes('awaiting-viewer'));
  assert.equal(await fs.readFile(config + '.bak', 'utf8'), before, 'first launch must seed the original profile');
  assert.equal(await fs.readFile(config, 'utf8'), before, 'opening last server must not normalize the profile');
  console.log('PASS profile and first-launch backup preserved before switching');
  await js("window.dispatchEvent(new Event('noise:refresh'))");
  await wait('watch control', () => js("!!document.querySelector('.live-room[data-room-name=recovery-room] [data-action=watch-stream]')"));
  await js("document.querySelector('.live-room[data-room-name=recovery-room] [data-action=watch-stream]').click()");
  const frames = () => js("Math.max(0,...Array.from(document.querySelectorAll('video'),v=>v.videoWidth && !v.paused ? v.getVideoPlaybackQuality().totalVideoFrames - v.getVideoPlaybackQuality().droppedVideoFrames : 0))");
  await wait('moving picture before switch', async () => await frames() >= 10);
  await js("("+(() => {
    const v = [...document.querySelectorAll('video')].find(v => v.videoWidth && !v.paused);
    window.pictureTimes = [];
    function presented(now) {
      window.pictureTimes.push(now);
      v.requestVideoFrameCallback(presented);
    }
    v.requestVideoFrameCallback(presented);
  }).toString()+")()");
  await wait('first presented frame', () => js('pictureTimes.length>0'));
  // B is down when opened. WebView2 must retry only B, keeping A alive.
  await b.halt();
  status.ready = true;
  await wait('real 502 loading B', () => b.pageFailures > 0);
  await b.start();
  await wait('B signed in and active while A is hidden', () => phases.b.includes('watching-other-server') && phases.a.includes('returning'));
  console.log('recovered B after HTTP 502 responses', b.pageFailures);
  const videoCount = async server => (await server.api(server.owner, 'presence', { channel: server.channel_id }))
    .tracks.filter(t => t.kind === 'video').length;
  assert.equal(await videoCount(a), 1);
  assert.equal(await videoCount(b), 0);
  const begin = await frames();
  assert.ok(begin > 0);
  const started = Date.now();
  // Both the sending page and the observer lose HTTP while their WebRTC
  // media still has a route to the host. The owner is in a hidden WebView.
  await a.stopProxy();
  await wait('picture advances during proxy outage', async () => Date.now() - started >= 3500 && await frames() >= begin + 10);
  const outage = await frames();
  await a.resumeProxy();
  const resumed = Date.now();
  await wait('picture advances after proxy restart', async () => Date.now() - resumed >= 4500 && await frames() >= outage + 10);
  const hidden = await frames();
  console.log('watcher frames while publisher on B', hidden - begin, 'in', Date.now() - started, 'ms');
  status.watched = true;
  await wait('A visible and same share still live', () => phases.a.includes('back-on-source'));
  await wait('moving picture on return', async () => await frames() > hidden + 5);
  const gaps = await js("pictureTimes.slice(1).map((t,i)=>t-pictureTimes[i])");
  const longest = Math.round(Math.max(...gaps));
  console.log('watcher rVFC intervals, max ms', gaps.length, longest);
  assert.ok(gaps.length > 10 && longest <= 250, 'callback gap exceeded 250 ms');
  status.returned = true;
  await wait('share fully stopped', () => phases.a.includes('done'));
  const cfg = JSON.parse(await fs.readFile(config, 'utf8'));
  assert.deepEqual(cfg.servers.map(s => s.url).sort(), [a.client, b.client].sort());
  for (const events of [phases.a, phases.b]) assert.equal(events.filter(s => s === 'login').length, 1);
  await wait('video track released', async () => await videoCount(a) === 0);
  assert.equal(await videoCount(b), 0);
  console.log('PASS Windows A -> B -> A, one capture, proxy restart, remote playback and explicit stop');
} finally {
  console.log(phases);
  if (child?.pid && child.exitCode === null) {
    const exited = once(child, 'exit');
    child.kill();
    await exited;
  }
  await watcher?.close();
  await Promise.all([a?.dispose(), b?.dispose()]);
  await fs.rm(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
}
