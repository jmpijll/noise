// A call and the device's sleep outside the Mac app (W192, W194), sounds on
// the chosen output without AudioContext.setSinkId, and the output chooser.
// Synthetic devices and clock. No hardware capture, no server.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { launchBrowser } from './cdp.mjs';

const server = createServer(async (req, res) => {
  if (req.url === '/') {
    res.setHeader('content-type', 'text/html');
    res.end('<!doctype html><meta charset="utf-8">' +
      ['tokens', 'client', 'live', 'room-media', 'streaming'].map(s => '<link rel="stylesheet" href="/' + s + '.css">').join('') + '<body><main></main>');
    return;
  }
  if (/^\/[a-z0-9-]+\.(mjs|js|css)$/.test(req.url)) {
    res.setHeader('content-type', req.url.endsWith('.css') ? 'text/css' : 'text/javascript');
    try { res.end(await readFile(new URL('../../src/browser' + req.url, import.meta.url))); return; } catch {}
  }
  res.writeHead(404).end();
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
let browser;
try {
  browser = await launchBrowser({ label: 'call-sleep', disableGpu: true });
  await browser.navigate('http://127.0.0.1:' + server.address().port);
  const js = code => browser.evaluate(code);
  await js(`Promise.all([import('/room-media.mjs'), import('/call-sleep.mjs'), import('/extras.mjs')]).then(([a, b, c]) => {
    Object.assign(window, { RoomMedia: a.RoomMedia, installCallSleep: b.installCallSleep, playChime: c.playChime });
  })`);
  await js(`
    const noop = () => {}, get = s => document.querySelector(s);
    const pause = () => new Promise(resolve => setTimeout(resolve, 20));
    const realNow = Date.now;
    let ahead = 0;
    Date.now = () => realNow.call(Date) + ahead;
    const lifecycle = async type => { dispatchEvent(new CustomEvent('noise-desktop-lifecycle', { detail: { type } })); await pause(); };
    const slept = async ms => { ahead += ms; dispatchEvent(new Event('focus')); await pause(); };
    const captures = [], md = navigator.mediaDevices;
    md.enumerateDevices = async () => [{ kind:'audiooutput', deviceId:'default', groupId:'a', label:'Default - Speakers' }];
    md.getUserMedia = async () => { captures.push(1); throw Error('no capture in this test'); };
    const account = { cancel: new AbortController(), host: async (area, { op }) => ({
      whoami: { member_id: 1 }, list_channels: { channels: [{ channel_id: 7, name: 'Lounge', kind: 'voice', accessible: true }] },
      my_permissions: { channels: { 7: ['view_channels', 'connect_voice'] } },
    })[op] };
    const m = new RoomMedia(account, 1, get('main'));
    m.rooms.set(7, { channel: 7, name: 'Lounge', members: new Map(), tracks: [], occupants: [] });
    Object.assign(m, { cue: noop, redraw: noop, drawStage: noop, drawCall: noop, paintControls: noop, syncMics: noop,
      connectedSound: noop, serverMuted: () => false });
    let verified = 'ok';
    installCallSleep(m, { valid: () => true, remoteVoice: () => null, verifyVoice: async () => verified });
    const start = (extra = {}) => m.call = { channel: 7, name: 'Lounge', connected: true, joinedOnce: true, publisherUp: true,
      net: '', mic: { value: '' }, settled: { done: noop }, life: new AbortController(), listeners: new Map(), ...extra };
    const offer = () => get('[data-kind=device-wake]');
  `);

  // Noise for Windows names the sleep. A call that did not survive ends and
  // offers a rejoin without the microphone.
  assert.deepEqual(await js(`start(); verified = 'partial'; lifecycle('sleep')
    .then(() => [m.callSleep.sleeping(m.call), !!offer()]).then(async before => { await lifecycle('wake'); return [...before, !!m.call]; })`),
  [true, false, false]);
  assert.match(await js('offer().textContent'), /Lounge.*DismissRejoin muted/);
  await js(`offer().querySelector('button:last-child').click(); pause()`);
  assert.deepEqual(await js('[m.call.listening, m.call.muted, captures.length, !!offer()]'), [true, true, 0, false]);
  // Locking the PC changes nothing (W192).
  assert.equal(await js(`{ const call = m.call; lifecycle('lock').then(() => lifecycle('unlock')).then(() => m.call === call && !offer()) }`), true);
  await js('m.endCall()');

  // Windows may report only the wake. The long gap before it was a sleep all
  // the same; without a gap nothing was missed. An unlock may come first.
  assert.deepEqual(await js(`{ verified = 'partial'; const call = start(); lifecycle('wake').then(() => m.call === call && !offer()) }`), true, 'no gap, no sleep');
  for (const first of ['wake', 'unlock']) {
    assert.deepEqual(await js(`{ m.call || start(); ahead += 300000; lifecycle('${first}').then(() => [!!m.call, !!offer()]) }`), [false, true], first + ' after a long gap');
    await js(`offer().querySelector('button').click()`);
  }

  // A browser only sees its clock jump.
  assert.equal(await js(`verified = 'ok'; start({ net: 'retry' }); slept(5000).then(() => !!m.call && !offer())`), true, 'a short stall keeps the call');
  assert.deepEqual(await js(`slept(300000).then(() => [!!m.call, !!offer()])`), [false, true], 'a long gap ends a lost call');
  await js(`m.networkOffline = true; m.callSleep.update()`);
  assert.equal(await js('!!offer()'), false, 'offline, there is nothing to rejoin yet');
  await js(`m.networkOffline = false; m.callSleep.update()`);
  assert.equal(await js('!!offer()'), true);
  await js(`offer().querySelector('button').click()`);

  // The call still looks connected after waking, then its connection drops.
  assert.deepEqual(await js(`{ const call = start(); slept(300000).then(() => [m.call === call, !!offer()]) }`), [true, false]);
  assert.deepEqual(await js(`{ const again = m.callSleep.reopensMic(m.call); pause().then(() => [again, !!m.call, !!offer()]) }`), [true, false, true]);
  await js(`offer().querySelector('button').click()`);
  // Muted, or without a sleep before it, the call reconnects as it was.
  assert.equal(await js(`start({ muted: true }); slept(300000).then(() => m.callSleep.reopensMic(m.call))`), false);
  assert.equal(await js(`m.callSleep.reset(); start(); m.callSleep.reopensMic(m.call)`), false);

  // Firefox: an output appears in the list once its own chooser gave it.
  assert.deepEqual(await js(`{
    const outputs = [];
    m.setOutput = async id => { outputs.push(id); m.outputId = id; };
    const before = m.deviceControl(m.call, true).querySelectorAll('button').length;
    md.selectAudioOutput = async () => ({ kind: 'audiooutput', deviceId: 'usb', label: 'USB headphones' });
    const control = m.deviceControl(m.call, true);
    document.body.append(control);
    control.querySelector('button').click();
    pause().then(() => [before, control.querySelector('button').textContent, outputs, control.querySelector('select').selectedOptions[0].textContent]);
  }`), [0, 'Choose another speaker', ['usb'], 'USB headphones']);

  // Without AudioContext.setSinkId, sounds play through an element.
  assert.deepEqual(await js(`{
    const sinks = [];
    delete AudioContext.prototype.setSinkId;
    HTMLMediaElement.prototype.setSinkId = async function (id) { sinks.push(id); };
    playChime('mute', true, 'usb').then(() => playChime('unmute', true, '')).then(() => sinks);
  }`), ['usb']);
  assert.deepEqual(browser.pageErrors, []);
  console.log('Sleep, wake, clock gap, muted rejoin, output chooser and sound routing passed.');
} finally {
  await browser?.close();
  server.close();
}
