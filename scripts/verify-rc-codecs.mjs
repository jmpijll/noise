// In a disposable Windows VM pass Noise.exe. For headless software Edge,
// pass noise-server.exe --web. Both modes use only synthetic media and
// a disposable local Rust host. Web mode simulates one transient probe failure.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { recoveryHost, until } from './browser/recovery-host.mjs';

const web = process.argv.includes('--web');
if (!web) {
  assert.equal(process.platform, 'win32');
  assert.equal(process.env.NOISE_TEST_DISPOSABLE_GUEST, '1');
}
const exe = path.resolve(process.argv[2]);
const profile = web ? null : await fs.mkdtemp(path.join(os.tmpdir(), 'noise-codecs-'));

async function exercise(web) {
  const notify = name => fetch('/fixture/' + name);
  const check = (v, name) => { if (!v) throw Error(name); };
  let phase = 'init';
  const wait = async (label, test) => {
    phase = label;
    for (let i = 0; i < 160; i++) {
      if (await test()) return;
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    throw Error(label);
  };
  const el = selector => document.querySelector(selector);
  const click = async selector => {
    await wait('control', () => el(selector) && !el(selector).disabled);
    el(selector).click();
  };
  let audio;
  const paints = [];
  try {
    const bridge = window.__noiseDesktop;
    check(web ? !bridge : !!bridge, 'bridge');
    const state = await bridge?.getState();
    check(!state?.streaming?.codecs?.length, 'software-guest-required');
    const expectedReason = state?.nativeShareAvailable ? 'probe_failed' : 'helper_missing';
    const reports = [];
    const original = window.fetch;
    window.fetch = async (url, opts) => {
      const response = await original(url, opts);
      if (typeof opts?.body === 'string' && opts.body.includes('"report_decoders"')) {
        const command = JSON.parse(opts.body)?.request?.command;
        if (command?.op === 'report_decoders' && (await response.clone().json()).ok)
          reports.push(command);
      }
      return response;
    };
    localStorage.setItem('noise.web.media.v1', JSON.stringify({
      nativeGpu: true, fps: 30, bitrate: 4, resolution: 720, audio: false, codec: 'h264',
    }));
    Object.defineProperty(navigator.mediaDevices, 'getUserMedia', {
      value: async () => { throw Error('No microphone'); },
    });
    const captures = [];
    Object.defineProperty(navigator.mediaDevices, 'getDisplayMedia', { value: async () => {
      const canvas = document.createElement('canvas');
      canvas.width = captures.length ? 960 : 640;
      canvas.height = captures.length ? 540 : 360;
      const ctx = canvas.getContext('2d');
      let n = 0;
      const draw = () => {
        ctx.fillStyle = '#224';
        ctx.fillRect(0, 0, canvas.width, canvas.height);
        ctx.fillStyle = '#fc4';
        ctx.fillRect(++n * 7 % canvas.width, 0, 50, canvas.height);
      };
      draw();
      paints.push(setInterval(draw, 33));
      const stream = canvas.captureStream(30);
      if (captures.length) {
        audio = new AudioContext();
        const dest = audio.createMediaStreamDestination();
        const oscillator = audio.createOscillator();
        oscillator.connect(dest);
        oscillator.start();
        await audio.resume();
        stream.addTrack(dest.stream.getAudioTracks()[0]);
      }
      captures.push(stream);
      return stream;
    }});
    await wait('login', () => document.readyState === 'complete' && el('#login'));
    const app = el('script[src$="/app.mjs"]').src;
    const { ScreenShare } = await import(new URL('./screen-share.mjs', app).href);
    if (web) {
      const { RoomMedia } = await import(new URL('./room-media.mjs', app).href);
      const probe = RoomMedia.prototype.decoderInfo;
      let first = true;
      RoomMedia.prototype.decoderInfo = function(codec, format) {
        if (first && codec === 'h264') { first = false; return null; }
        if (codec === 'h264') void notify('retry-h264');
        return probe.call(this,codec,format);
      };
    }
    let share;
    const begin = ScreenShare.prototype.begin;
    ScreenShare.prototype.begin = function (...args) { share = this; return begin.apply(this, args); };
    el('#username').value = 'testguest';
    el('#password').value = 'test-password-918';
    el('#login').requestSubmit();
    await wait('sync', () => el('#menu-refresh')?.dataset.synced);
    await click('.live-room [data-action=join-voice][aria-label^="recovery-room"]');
    await click('.join-options > :nth-child(2)');
    await click('.join-actions button:last-child');
    await wait('reports', () => reports.length);
    if (web) {
      check(reports[0].reports.find(r=>r.codec==='h264')?.state === 'unknown','initial-unknown');
      await notify('first-unknown');
      await wait('reprobe', () => reports.length > 1);
      check(['hardware','software'].includes(reports[1].reports.find(r=>r.codec==='h264')?.state), 'reprobe-state');
    }
    const states = Object.fromEntries(reports.at(-1).reports.map(r => [r.codec, r.state]));
    for (const codec of ['h264','h265']) {
      const rtp = RTCRtpReceiver.getCapabilities('video').codecs.some(c => c.mimeType.toLowerCase() === 'video/' + codec);
      check(['hardware','software','unknown','unsupported'].includes(states[codec]), 'enum');
      await notify(codec + '-' + Number(rtp) + '-' + states[codec]);
      check(rtp || states[codec] === 'unsupported', 'missing-rtp');
    }
    await notify('reported');
    if (!web) await click('.live-room[data-room-name="recovery-room"] [data-action=share-screen]');
    await click('.stream-sheet[open] .submit');
    check(share, 'share-instance');
    await wait('live', () => share?.active?.peer?.pc?.connectionState === 'connected');
    const active = share.active;
    if (web) check(active.browserReason == null, 'web-path');
    else {
      await notify('fallback-' + active.browserReason);
      check(active.browserReason === expectedReason && active.captureNotice, 'fallback');
    }
    check(active.codec === 'h264', 'codec');
    const pc = active.peer.pc;
    const video = pc.getSenders().find(s => s.track?.kind === 'video');
    const change = async (mode, patch) => {
      phase = mode;
      const opts = {...active.options, ...patch};
      await share.change(active, opts, mode);
      check(active.options === opts && share.active === active && active.peer.pc === pc, 'same-publication');
      await notify(mode);
    };
    await change('quality', {fps: 60, bitrate: 5, preset: 'Custom', maintainFps:false});
    const params = video.getParameters().encodings[0];
    check(params.maxFramerate === 60 && params.maxBitrate === 5000000, 'quality-parameters');
    check(video.track.contentHint === 'detail' &&
      video.getParameters().degradationPreference === 'maintain-resolution', 'resolution-priority');
    await change('quality', {maintainFps:true});
    check(video.track.contentHint === 'motion' &&
      video.getParameters().degradationPreference === 'maintain-framerate', 'motion-priority');
    await change('source', {audioMode: 'source'});
    check(captures.length === 2 && video.track === captures[1].getVideoTracks()[0] &&
      captures[0].getVideoTracks()[0].readyState === 'ended', 'source-track');
    const sound = captures[1].getAudioTracks()[0];
    check(sound.enabled && active.audioSender?.track === sound, 'sound-track');
    await change('audio', {audioMode: 'off'});
    check(!sound.enabled, 'sound-off');
    await change('audio', {audioMode: 'source'});
    check(sound.enabled && captures.length === 2, 'sound-back');
    await wait('new-picture', async () => [...(await pc.getStats()).values()].some(r =>
      r.type === 'outbound-rtp' && r.kind === 'video' && r.frameHeight === 540 && r.framesEncoded > 10));
    await notify('updated');
    await wait('confirmed', async () => (await (await notify('poll')).json()).confirmed);
    share.stop();
    await wait('stopped', () => captures.every(s => s.getTracks().every(t => t.readyState === 'ended')));
    await notify('done');
  } catch (e) {
    await notify('failed-' + phase + '-' + (/^[a-z-]{1,28}$/.test(e.message) ? e.message : 'unexpected'));
  } finally {
    paints.forEach(clearInterval);
    await audio?.close();
  }
}

let host, child, page, confirmed = false;
const phases = [];
try {
  host = await recoveryHost(web ? exe : path.join(path.dirname(exe), 'noise-server.exe'), {
    script: () => '(' + exercise.toString() + ')(' + web + ')',
    report: value => {
      if (value !== 'poll' && /^[a-z0-9_-]{1,72}$/.test(value)) phases.push(value);
      return {confirmed};
    },
  });
  if (web) {
    const { launchBrowser } = await import('./browser/cdp.mjs');
    page = await launchBrowser({label:'codecs',disableGpu:!process.env.NOISE_TEST_DXGI_LUID,headless:true});
    await page.navigate(host.client);
  } else {
    await fs.mkdir(path.join(profile, 'Noise'));
    await fs.writeFile(path.join(profile, 'Noise', 'desktop.json'), JSON.stringify({
      servers: [{url:host.client, name:'Fixture', lastUsed:1}], lastServer:host.client,
    }));
    child = spawn(exe, [], {windowsHide:true, stdio:'ignore', env:{...process.env, LOCALAPPDATA:profile}});
    await once(child, 'spawn');
  }
  const wait = (phase, check = () => phases.includes(phase)) => until(phase, () => {
    if (child) assert.equal(child.exitCode, null, 'Client exited');
    assert.ok(!phases.some(p => p.startsWith('failed-')), 'Fixture failed');
    return check();
  }, 35000);
  const snapshot = () => host.api(host.owner, 'streaming', {op:'preview', channel:host.channel_id,
    requested_kbps:4000, codec:'h264', width:1280, height:720, fps:30});
  if (web) {
    await wait('first-unknown');
    assert.deepEqual((await snapshot()).decoder_states.h264,['unknown']);
  }
  await wait('reported');
  const preview = await snapshot();
  for (const codec of ['h264','h265']) {
    const state = phases.find(s => s.startsWith(codec + '-')).split('-').at(-1);
    assert.deepEqual(preview.decoder_states[codec], [state]);
  }
  console.log('PASS decoder report matches the host preview');
  if (web) await page.evaluate(`document.querySelector('.live-room[data-room-name="recovery-room"] [data-action=share-screen]').click()`);
  await wait('updated');
  const tracks = async () => (await host.api(host.owner, 'presence', {channel:host.channel_id})).tracks;
  const video = (await tracks()).filter(t => t.kind === 'video');
  assert.equal(video.length, 1);
  assert.equal(video[0].codec, 'h264');
  assert.ok(video[0].game_audio_track);
  confirmed = true;
  await wait('done');
  await wait('released', async () => !(await tracks()).some(t => t.kind === 'video' || t.audio_kind === 'game'));
  console.log('PASS H.264 publication, live quality, source, sound off/on and release');
} finally {
  console.log(phases);
  if (child?.pid && child.exitCode === null) {
    const exited = once(child, 'exit');
    child.kill();
    await exited;
  }
  await page?.close();
  await host?.dispose();
  if (profile) await fs.rm(profile, {recursive:true, force:true, maxRetries:10, retryDelay:200});
}
