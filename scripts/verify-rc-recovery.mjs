// Disposable local host only. Exercise the shipped app, service worker, WebRTC
// microphone and the stopped-host backup/restore procedure across real outages.
// node scripts/verify-rc-recovery.mjs path/to/noise-server.exe [--remove-member]
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { setTimeout as sleep } from 'node:timers/promises';
import { launchBrowser } from './browser/cdp.mjs';
import { recoveryHost, until } from './browser/recovery-host.mjs';

assert.equal(process.env.NOISE_TEST_DISPOSABLE_GUEST, '1', 'Run only in a disposable Windows guest');
let edge, listener;
// Keep page-side routines self-contained. No fixture variables are captured.
const pageCode = code => typeof code === 'function' ? '(' + code.toString() + ')()' : code;
const evaluate = code => edge.evaluate(pageCode(code));
const wait = (label, expr, ms) => until(label, () => evaluate(expr).catch(e => {
  if (!/context|navigated|closed/i.test(e.message)) throw e;
  return false;
}), ms);
const online = "!document.querySelector('#panes')?.hidden && document.querySelector('#menu-refresh')?.dataset.synced && !document.querySelector('#message')?.disabled";
const saved = "document.querySelector('#feed')?.textContent.includes('Before checkpoint')";
const send = body => evaluate("document.querySelector('#message').value=" + JSON.stringify(body) +
  "; document.querySelector('#compose-form').requestSubmit()");
async function dropModule() {
  return evaluate(async () => {
    const name = 'noise-shell-' + document.querySelector('meta[name=noise-build]').content;
    const cache = await caches.open(name);
    const req = (await cache.keys()).find(r => r.url.endsWith('/app.mjs'));
    if (!req || !await cache.delete(req)) throw Error('Missing cached module');
    return req.url;
  });
}
const restored = async url => {
  await wait('signed-in page and history restored', online + ' && ' + saved, 25000);
  await wait('verified shell repaired', "caches.match(" + JSON.stringify(url) + ").then(Boolean)");
  assert.equal(await evaluate("sessionStorage.getItem('noise.sw.retryAttempt')"), null);
};
const host = await recoveryHost(process.argv[2]);
const { api, guest, client, start, halt, health, run, state, root, archive } = host;
try {
  edge = await launchBrowser({ label: 'recovery', browser: 'edge', disableGpu: true });
  await edge.navigate(client);
  await wait('sign in', "!!document.querySelector('#login')");
  await evaluate("document.querySelector('#username').value='testguest'; document.querySelector('#password').value='test-password-918'; document.querySelector('#login').requestSubmit()");
  await wait('first sync', online);
  const channel_id = await evaluate("Number(document.querySelector('#channels [aria-current=page]').dataset.id)");
  const count = async body => (await api(guest, 'history', { op: 'sync', channel_id, after_seq: 0 }))
    .messages.filter(m => m.body === body).length;
  await send('Before checkpoint');
  await until('first committed message', async () => await count('Before checkpoint') === 1);
  await wait('active worker', '!!navigator.serviceWorker.controller');
  const build = await evaluate("document.querySelector('meta[name=noise-build]').content");
  console.log('PASS signed in, healthy through loopback proxy, active worker', build);
  await halt();
  assert.equal(await health(), 502);
  const skip = ['host.lock', 'admin.port', 'launcher.lock', 'host.log', '.pre-restore-*', '.restore-*', '.health-probe*', 'client/.restore-write-probe-*'];
  execFileSync('tar', ['-czf', archive, ...skip.flatMap(x => ['--exclude', 'state/' + x]), '-C', root, 'state'], { windowsHide: true });
  run('restore', state, archive, '--check');
  await edge.navigate(client);
  await wait('history from offline shell', saved);
  assert.equal(await evaluate("document.querySelector('meta[name=noise-build]').content"), build);
  console.log('PASS stopped-host backup check, complete shell and local history during 502');
  const moduleUrl = await dropModule();
  await edge.navigate(client);
  await wait('retry page for HTTP 502', "document.querySelector('#offline-note')?.textContent.includes('502')");
  await start();
  await restored(moduleUrl);
  console.log('PASS automatic 502 recovery, session, history and module cache');
  await host.stopProxy();
  await dropModule();
  await edge.navigate(client);
  await wait('offline fallback during proxy shutdown', "!!document.querySelector('#offline-retry')");
  await host.resumeProxy();
  await restored(moduleUrl);
  console.log('PASS real proxy restart, automatic recovery and cache refill');
  // A 200 response may also be interrupted before even the first script
  // has arrived. An evicted shell must not strand the page on partial HTML.
  const before = host.cuts;
  host.interruptResponse('/client/');
  await dropModule();
  await edge.navigate(client);
  await wait('retry page for interrupted document', "!!document.querySelector('#offline-retry')", 5500);
  assert.ok(host.cuts > before, 'failed to exercise document interruption');
  host.interruptResponse(null);
  await restored(moduleUrl);
  console.log('PASS interrupted document returns retry page and restores the session');
  const beforeShort = host.cuts;
  host.truncateHtml(true);
  await dropModule();
  await edge.navigate(client);
  await wait('retry page for clean EOF on a partial shell', "!!document.querySelector('#offline-retry')", 5500);
  assert.ok(host.cuts > beforeShort, 'failed to exercise short HTML response');
  host.truncateHtml(false);
  await restored(moduleUrl);
  console.log('PASS short HTTP 200 shell returns retry page and restores the session');
  await send('After checkpoint');
  await until('second committed message', async () => await count('After checkpoint') === 1);
  // A transfer can fail *after* fetch() has resolved (proxy disconnected
  // mid-body). That doesn't mean the release was removed from the server.
  await evaluate("window.gone=0; navigator.serviceWorker.addEventListener('message', e=>{ if(e.data?.type==='build-gone') window.gone++; })");
  const beforeModule = host.cuts;
  host.interruptResponse('/app.mjs');
  await dropModule();
  const rejected = await evaluate("fetch(" + JSON.stringify(moduleUrl) + ", {cache:'no-store'}).then(r=>r.arrayBuffer()).then(()=>false,()=>true)");
  await sleep(300);
  host.interruptResponse(null);
  assert.ok(host.cuts > beforeModule && rejected, 'failed to exercise body interruption');
  assert.equal(await evaluate('window.gone'), 0, 'Body interruption reported as a deleted release');
  assert.ok(await evaluate("fetch(" + JSON.stringify(moduleUrl) + ").then(r=>r.ok)"));
  await wait('cache repaired after body interruption', "caches.match(" + JSON.stringify(moduleUrl) + ").then(Boolean)");
  console.log('PASS interrupted module transfer retries without a false build-gone notice');
  // A real Noise voice publisher and ICE connection, but only generated
  // Web Audio. Keep track references so we can detect a silent mic restart.
  await evaluate(() => {
    window.synthetic = { mics: [], audio: [], peers: [], screens: [] };
    Object.defineProperty(navigator.mediaDevices, 'getDisplayMedia', { value: async () => {
      const canvas = document.createElement('canvas');
      canvas.width = 640;
      canvas.height = 360;
      const ctx = canvas.getContext('2d');
      const stream = canvas.captureStream(25);
      const [track] = stream.getVideoTracks();
      synthetic.screens.push(track);
      let frame = 0;
      const timer = setInterval(() => {
        if (track.readyState === 'ended') return clearInterval(timer);
        ctx.fillStyle = '#226';
        ctx.fillRect(0, 0, canvas.width, canvas.height);
        ctx.fillStyle = '#f90';
        ctx.fillRect(++frame * 9 % 600, 0, 40, canvas.height);
      }, 40);
      return stream;
    }});
    const PC = RTCPeerConnection;
    window.RTCPeerConnection = class extends PC {
      constructor(...args) { super(...args); synthetic.peers.push(this); }
    };
    Object.defineProperty(navigator.mediaDevices, 'getUserMedia', { value: async constraints => {
      if (!constraints.audio || constraints.video) throw Error('Expected only a synthetic microphone');
      const ctx = new AudioContext();
      const tone = ctx.createOscillator();
      tone.frequency.value = 370;
      const out = ctx.createMediaStreamDestination();
      tone.connect(out);
      tone.start();
      await ctx.resume();
      synthetic.audio.push(ctx);
      synthetic.mics.push(out.stream.getAudioTracks()[0]);
      return out.stream;
    }});
    Object.defineProperty(navigator.mediaDevices, 'enumerateDevices', { value: async () => [
      { kind: 'audioinput', label: 'Synthetic microphone', deviceId: 'synthetic-mic' },
    ]});
  });
  const click = async selector => {
    const target = "document.querySelector(" + JSON.stringify(selector) + ")";
    await wait('control ' + selector, target + ' && !' + target + '.disabled');
    await evaluate(target + '.click()');
  };
  await evaluate("synthetic.publisher = () => synthetic.peers.find(pc=>pc.connectionState==='connected' && pc.getSenders().some(s=>s.track?.kind==='audio'))");
  const connected = "document.querySelector('.media-call')?.textContent.includes('Voice connected') && !!synthetic.publisher()";
  const muted = "document.querySelector('[data-action=dock-mute]')?.getAttribute('aria-pressed')==='true' && synthetic.publisher()?.getSenders().some(s=>s.track?.kind==='audio' && !s.track.enabled)";
  await click('.live-room [data-action=join-voice][aria-label^="recovery-room"]');
  await click('.join-options > :first-child');
  await click('.join-actions button:last-child');
  await wait('synthetic voice connected', connected);
  const sending = async () => {
    const pc = synthetic.publisher();
    if (!pc?.getSenders().some(s => s.track?.kind === 'audio' && s.track.enabled)) return false;
    return [...(await pc.getStats()).values()].some(r =>
      r.type === 'outbound-rtp' && r.kind === 'audio' && r.packetsSent > 10);
  };
  await wait('real outbound RTP packets', sending);
  // A second independent profile verifies actual received energy, not just
  // a publisher flag. It never requests capture. All browser output is muted.
  const listenerKey = randomBytes(32).toString('base64url');
  const { invite } = await api(host.owner, 'account', { op: 'create_invite', expires_at: Math.floor(Date.now()/1000) + 3600 });
  await api(null, 'account', { op: 'join', invite, join_secret: listenerKey, display_name: 'fixture-listener' });
  await api(listenerKey, 'account', { op: 'upgrade', username: 'testlistener', password: 'test-password-930' });
  listener = await launchBrowser({ label: 'recovery-listener', browser: 'edge', disableGpu: true });
  await listener.navigate(client);
  const remote = code => listener.evaluate(pageCode(code));
  await remote(() => {
    window.receivers = [];
    const PC = RTCPeerConnection;
    window.RTCPeerConnection = class extends PC {
      constructor(...args) { super(...args); receivers.push(this); }
    };
    window.remoteAudio = async () => {
      let energy = 0, packets = 0;
      for (const p of receivers) {
        if (p.connectionState !== 'connected') continue;
        for (const r of (await p.getStats()).values()) {
          if (r.type !== 'inbound-rtp' || r.kind !== 'audio') continue;
          energy += r.totalAudioEnergy || 0;
          packets += r.packetsReceived || 0;
        }
      }
      return { energy, packets };
    };
    document.querySelector('#username').value = 'testlistener';
    document.querySelector('#password').value = 'test-password-930';
    document.querySelector('#login').requestSubmit();
  });
  const roomButton = '.live-room[data-room-name=recovery-room] [data-action=join-voice]';
  await until('listener room', () => remote("!!document.querySelector('" + roomButton + ":enabled')"));
  await remote("document.querySelector('" + roomButton + "').click()");
  await until('listener prompt', () => remote("!!document.querySelector('.join-options')"));
  await remote("document.querySelector('.join-options > :nth-child(2)').click(); document.querySelector('[data-action=listen-only]').click()");
  const hearsTone = () => until('listener receives generated audio', async () => {
    const {energy, packets} = await remote('remoteAudio()');
    return energy > 0.0001 && packets >= 10;
  }, 25000);
  await hearsTone();
  console.log('PASS independent listener received generated voice audio');
  await click('[data-action=dock-mute]');
  await wait('mute active', muted);
  await evaluate("synthetic.originalPeer = synthetic.publisher(); void 0");
  await edge.send('Network.enable');
  const network = async offline => {
    await edge.send('Network.emulateNetworkConditions', {
      offline, latency: 0, downloadThroughput: -1, uploadThroughput: -1,
    });
    await wait('network event', 'navigator.onLine === ' + !offline);
  };
  await network(true);
  await sleep(1100);
  assert.ok(await evaluate("synthetic.mics.length===1 && synthetic.mics[0].readyState==='live' && " + muted));
  await network(false);
  await wait('brief outage recovery', connected + ' && ' + muted);
  await sleep(1200);
  assert.equal(await evaluate('synthetic.mics.length'), 1);
  assert.ok(await evaluate("synthetic.originalPeer===synthetic.publisher()"), 'Healthy publisher was replaced on brief interruption');
  console.log('PASS real voice RTP, 1.1 s offline retained mute and original synthetic mic');
  // A real process restart loses every RTC publication while navigator.onLine
  // stays true. Require the new process to see a fresh track and the browser
  // to establish a new transport, without asking for a second microphone.
  const voiceCount = async () => (await api(host.owner, 'presence', { channel: host.channel_id }))
    .tracks.filter(t => t.kind === 'audio').length;
  assert.equal(await voiceCount(), 1);
  const remoteMuted = async () => {
    const { tracks, voice_preview } = await api(host.owner, 'presence', { channel: host.channel_id });
    const publisher = tracks.find(t => t.kind === 'audio');
    return publisher && voice_preview?.members?.find(m => m.member_id === publisher.member_id)?.muted;
  };
  await until('mute visible to the room before restart', remoteMuted, 6000);
  await evaluate("synthetic.beforeRestart = synthetic.peers.slice(); synthetic.beats=[]; window.addEventListener('noise:host-reachability',e=>synthetic.beats.push([e.detail.reachable,Date.now()]))");
  await wait('connected soundboard before restart', () => {
    synthetic.oldBoard = synthetic.peers.find(p => p.connectionState === 'connected' && p.getTransceivers().length === 15);
    return !!synthetic.oldBoard;
  });
  await remote("receivers.length=0; void 0");
  await halt();
  assert.equal(await health(), 502);
  await sleep(3500);
  await start();
  const restart = Date.now();
  await until('voice publication on restarted host', async () => await voiceCount() === 1, 35000);
  console.log('reachability changes relative to healthy response (ms)', (await evaluate("synthetic.beats")).map(([up,t])=>[up,t-restart]));
  await wait('fresh connected voice publisher', () => {
    const pc = synthetic.publisher();
    return !!pc && !synthetic.beforeRestart.includes(pc);
  });
  assert.ok(await evaluate(muted + " && synthetic.mics.length===1 && synthetic.mics[0].readyState==='live'"));
  const publishMs = Date.now() - restart;
  console.log('PASS muted call re-established after host restart, ms from health to fresh connected publisher', publishMs);
  // A local restart should recover before the 9-10 s stale-ICE timeout.
  assert.ok(publishMs < 5000, 'Waited for ICE failure despite a reachable host');
  await until('mute visible to the room after restart', remoteMuted, 6000);
  await until('fresh muted RTP at listener', async () => (await remote('remoteAudio()')).packets >= 10, 5000);
  assert.ok((await remote('remoteAudio()')).energy < 0.0001, 'Unexpected audio while muted');
  console.log('PASS room mute status and silence at the independent receiver');
  const unmute = Date.now();
  await click('[data-action=dock-mute]');
  await wait('unmuted RTP on the replacement transport', sending);
  await hearsTone();
  console.log('PASS remote audio after restart and explicit unmute, ms from health / unmute', Date.now() - restart, Date.now() - unmute);
  await until('unmute visible to the room', async () => (await remoteMuted()) === false, 6000);
  await wait('replaced soundboard on confirmed mic loss', () =>
    synthetic.oldBoard.connectionState === 'closed' &&
    synthetic.peers.some(p => p.connectionState === 'connected' && p.getTransceivers().length === 15 &&
      !synthetic.beforeRestart.includes(p)), 5000);
  console.log('PASS publisher replaced stale 15-track soundboard transport after host restart');
  await listener.close();
  listener = null;
  await click('[data-action=dock-mute]');
  await wait('mute restored on replacement transport', muted);
  const share = '.live-room[data-room-name=recovery-room] [data-action=share-screen]';
  const startScreen = async n => {
    await click(share);
    await click('.stream-sheet[open] .submit');
    await wait('sharing generated video', "document.querySelector('" + share + "')?.title.includes('Sharing picture')");
    await until('video on host', async () => (await api(host.owner, 'presence', { channel: host.channel_id }))
      .tracks.some(t => t.kind === 'video'));
    assert.equal(await evaluate('synthetic.screens.length'), n);
    assert.ok(await evaluate("synthetic.screens.at(-1).readyState==='live' && " + muted));
  };
  await startScreen(1);
  await network(true);
  await wait('old mic closed after grace', "synthetic.mics[0].readyState==='ended'", 10000);
  await wait('old screen closed after grace', "synthetic.screens[0].readyState==='ended'");
  assert.ok(await evaluate("document.querySelector('" + share + "')?.disabled"), 'Share enabled while offline');
  assert.ok(!await evaluate("!!document.querySelector('[data-action=rejoin-muted]')"));
  await network(false);
  await wait('validated muted rejoin', "!!document.querySelector('[data-action=rejoin-muted]')");
  assert.equal(await evaluate('synthetic.mics.length'), 1);
  await click('[data-action=rejoin-muted]');
  await wait('explicit muted reconnect', connected + ' && ' + muted);
  assert.equal(await evaluate('synthetic.mics.length'), 2);
  assert.ok(await evaluate("synthetic.screens.length===1 && synthetic.screens[0].readyState==='ended'"));
  console.log('PASS extended offline stops microphone and screen, explicit muted rejoin leaves screen off');
  await startScreen(2);
  const removed = process.argv.includes('--remove-member');
  if (removed) {
    // Drop membership on the real host while this page cannot receive
    // events. It must not restore the old session on network recovery.
    const { tracks } = await api(host.owner, 'presence', { channel: host.channel_id });
    const publisher = tracks.find(t => t.kind === 'video');
    assert.ok(publisher);
    await network(true);
    await api(host.owner, 'account', { op: 'kick_member', member_id: publisher.member_id });
    await sleep(1100);
    await network(false);
    await wait('removed member returned to sign-in', "!document.querySelector('#entry').hidden && document.querySelector('#panes').hidden", 20000);
    assert.ok(!await evaluate("!!document.querySelector('.rejoin-card')"));
    assert.deepEqual(await evaluate('[synthetic.mics.length, synthetic.screens.length]'), [2, 2]);
  } else {
    // Simulate an expired membership while the transport is still healthy.
    // The account check and the independent WebRTC sender deliberately differ.
    await evaluate(() => {
      window.afterLock = 0;
      const realFetch = window.fetch;
      window.fetch = async (input, opts) => {
        if (input !== '/api/v1/request') return realFetch(input, opts);
        if (!document.querySelector('#session-banner').hidden) window.afterLock++;
        return Response.json({ ok: false, error: 'unauthenticated' });
      };
      window.dispatchEvent(new Event('noise:refresh'));
    });
    await wait('signed-out notice', "!document.querySelector('#session-banner').hidden");
    await sleep(1200);
    assert.equal(await evaluate("window.afterLock"), 0);
  }
  assert.ok(await evaluate("synthetic.mics.every(t=>t.readyState==='ended')"), 'Locked client still holds the microphone');
  assert.ok(await evaluate("synthetic.screens.every(t=>t.readyState==='ended')"), 'Locked client still shares video');
  assert.ok(await evaluate("synthetic.peers.every(pc=>pc.connectionState==='closed')"), 'Locked client still holds media peers');
  console.log(removed
    ? 'PASS membership removed offline, no mic, share, peers or rejoin prompt after recovery'
    : 'PASS expired membership releases mic, screens and peers without further API calls');
  await edge.close();
  edge = null;
  await halt();
  run('restore', state, archive, '--check');
  assert.match(run('restore', state, archive), /Restored/);
  assert.match(run('restore', state, archive), /already restored/);
  await start();
  assert.equal(await count('Before checkpoint'), 1);
  assert.equal(await count('After checkpoint'), 0);
  console.log('PASS restored host healthy, original membership and pre-checkpoint history only');
} finally {
  try { await Promise.all([edge?.close(), listener?.close()]); } finally { await host.dispose(); }
}
