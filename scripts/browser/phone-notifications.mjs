// Signed-in page, real IndexedDB and trusted taps. Supply only a local push
// manager and API doubles. No system notification, prompt or external push.
import assert from 'node:assert/strict';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { launchBrowser } from './cdp.mjs';
import { poller, click, wait } from './util.mjs';

installCleanup();
const { waitFor } = poller(100, 36000);
let page;
const read = script => page.evaluate(script);
const until = (name, script) => waitFor(page, name, script);
const press = selector => click(page, selector);
const offer = '.stream-toast[data-kind="phone-notify"]';
const row = '[data-row="phone-notify"]';
const ready = `!q('${row}').hidden && !q('#notif-phone').disabled && !q('#notif-phone').hidden`;
const checked = '(' + ready + ") && q('#notif-phone').checked";

function mock({ installed, supported, blocked, desktop }) {
  if (location.pathname !== '/client/') return;
  if (desktop === 'Windows') window.__noiseDesktop = {
    platform: 'windows', getState: async () => ({ servers: [], openServers: [], prefs: {} }),
    reportUnread() {}, reportGameOverlay() {}, voiceKey() {}, nativeWatchCodecs: async () => [],
    saveSession: async () => true, loadSession: async () => null,
  };
  if (desktop === 'Mac') {
    window.noiseMac = { features: [], request: async m => m === 'notificationState' ? { enabled: false, offered: true } : true };
    window.__noiseDesktop = { loadSession: async () => null, saveSession: async () => true };
  }
  window.q = selector => document.querySelector(selector);
  window.test = {
    permission: blocked ? 'denied' : 'default', grants: true, supported,
    asked: [], activity: [], calls: [], binding: null, sub: null, closed: 0, microphone: 0,
  };
  Object.defineProperty(navigator, 'standalone', { value: installed });
  Object.defineProperty(window, 'Notification', { value: class {
    static get permission() { return test.permission; }
    static requestPermission() { throw Error('unexpected permission request'); }
  } });
  navigator.mediaDevices.getUserMedia = async () => {
    test.microphone++;
    throw new DOMException('Denied', 'NotAllowedError');
  };
  const reg = {
    scope: new URL('/client/', location.origin).href, active: { postMessage() {} },
    getNotifications: async () => [{ close: () => test.closed++ }],
    pushManager: {
      getSubscription: async () => test.sub,
      async subscribe(options) {
        test.asked.push(!!window.event?.isTrusted);
        if (!test.grants) {
          test.permission = 'denied';
          throw new DOMException('Denied', 'NotAllowedError');
        }
        test.permission = 'granted';
        return test.sub = {
          options, toJSON: () => ({ endpoint: 'https://fake.invalid', keys: { auth: 'test', p256dh: 'test' } }),
          unsubscribe: async () => { test.sub = null; return true; },
        };
      },
    },
  };
  Object.defineProperty(navigator.serviceWorker, 'ready', { value: Promise.resolve(reg) });
  Object.defineProperty(navigator.serviceWorker, 'getRegistration', { value: async () => reg });
  test.tap = channel => navigator.serviceWorker.dispatchEvent(Object.assign(new Event('message'), {
    source: reg.active, data: { type: 'noise-push-open', channel, binding: test.binding },
  }));
  test.network = on => {
    Object.defineProperty(navigator, 'onLine', { value: on, configurable: true });
    dispatchEvent(new Event(on ? 'online' : 'offline'));
  };
  const send = window.fetch;
  window.fetch = async (url, init) => {
    if (typeof init?.body === 'string' && String(url).endsWith('/api/v1/request')) {
      const { request } = JSON.parse(init.body);
      const cmd = request?.command;
      if (request?.area === 'push') {
        test.calls.push(cmd.op);
        if (!navigator.onLine || test.down) throw TypeError('offline');
        if (test.refuse && cmd.op === 'subscribe') return Response.json({ ok: false, error: test.refuse });
        let result = {};
        if (cmd.op === 'state') {
          const registered = !!test.binding && cmd.binding === test.binding;
          result = { public_key: test.supported ? btoa('x'.repeat(65)).replace(/=+$/, '') : null,
            registered, current: registered, consent: registered };
        }
        if (cmd.op === 'subscribe') result.binding = test.binding = 'b'.repeat(43);
        if (cmd.op === 'unsubscribe') test.binding = null;
        if (cmd.op === 'activity') test.activity.push(cmd.active);
        return Response.json({ ok: true, result });
      }
      if (!navigator.onLine) throw TypeError('offline');
      if (test.lock && cmd?.op === 'list_channels') return Response.json({ ok: false, error: 'unauthenticated' });
    }
    return send(url, init);
  };
}

async function start({ ios = false, installed = true, supported = true, blocked = false, desktop = false } = {}) {
  page = await launchBrowser({ label: 'phone-settings', disableGpu: true, headless: true, startupTimeoutMs: 55000 });
  await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
  await page.send('Emulation.setDeviceMetricsOverride', {
    width: desktop ? 1200 : 390, height: 844, deviceScaleFactor: 1, mobile: !desktop,
  });
  if (!desktop) {
    await page.send('Emulation.setUserAgentOverride', ios
      ? { platform: 'iPhone', userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Version/18.0 Mobile/15E148 Safari/604.1' }
      : { platform: 'Linux armv8l', userAgent: 'Mozilla/5.0 (Linux; Android 15; Pixel) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/141.0.0.0 Mobile Safari/537.36' });
    await page.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  }
  await page.send('Page.addScriptToEvaluateOnNewDocument', { source: '(' + mock + ')(' + JSON.stringify({ installed, supported, blocked, desktop }) + ')' });
  await page.navigate(h.signInUrl());
  await until('signed in', "!!q('#feed .post') && !!q('.voice-channel')");
  assert.equal(await read(`!!q('${offer}') || test.asked.length > 0`), false);
}
async function stop() {
  const b = page;
  page = null;
  assert.ok((await b.close()).profileRemoved);
  assert.deepEqual(b.pageErrors, []);
}
async function settings() {
  await press('#nav-toggle');
  await press('#open-settings');
  await until('settings', "q('#settings-editor').open");
  await press('[data-page="notif"]');
  await until('notifications', "q('#prefs-sounds')?.checkVisibility()");
}
async function tap(selector) {
  const { x, y } = await read(`(() => {
    const target = q('${selector}');
    target.scrollIntoView({ block: 'center', behavior: 'instant' });
    const r = target.getBoundingClientRect();
    return { x: r.x + r.width / 2, y: r.y + r.height / 2 };
  })()`);
  for (const type of ['mousePressed', 'mouseReleased'])
    await page.send('Input.dispatchMouseEvent', { type, x, y, button: 'left', clickCount: 1 });
}
async function compose(text) {
  await read(`q('#message').value = ${JSON.stringify(text)}; q('#message').dispatchEvent(new Event('input', { bubbles: true }))`);
}
async function sendMessage(text) {
  await compose(text);
  await until('send ready', "!q('#send').disabled");
  await press('#send');
  await until('message accepted', `q('#feed').textContent.includes(${JSON.stringify(text)}) && !q('#message').value`);
}

const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false,
  binary: process.env.NOISE_TEST_SERVER_BINARY, log: () => {} });

async function controls() {
  await start();
  await until('prepared at sign-in', ready);
  await sendMessage('A clear sky');
  await until('offer after first message', `!!q('${offer}')`);
  assert.equal(await read('test.asked.length'), 0);
  await tap(offer + ' .btn-accent');
  await until('enabled in offer', `test.binding && !q('${offer}')`);
  assert.deepEqual(await read('test.asked'), [true]);
  await settings();
  await until('enabled in settings', checked);
  console.log('PASS sent message, trusted Enable and enabled state');
  await read('test.down = true; dispatchEvent(new Event("focus"))');
  await until('temporary outage', "!q('#notif-phone-retry').hidden && q('#notif-phone').checked");
  await read('test.down = false');
  await press('#notif-phone-retry');
  await until('rechecked', checked + " && q('#notif-phone-retry').hidden");
  await read('test.network(false)');
  assert.ok(await read("q('#notif-phone').checked && q('#notif-phone').disabled"));
  await read('test.network(true)');
  await until('connected', checked);
  console.log('PASS last known state, offline and retry');
  await compose('Preserve this draft');
  await read(`test.tap(${h.channels.lounge})`);
  await until('room', `!q('#settings-editor').open && q('#channel-name').textContent === 'Lounge' && !location.hash`);
  assert.equal(await read("test.microphone || !!q('[data-action=leave-voice]')"), false);
  const dm = await h.api('jules', 'account', { op: 'open_dm', member_id: h.members.jamie.member_id });
  await h.api('jules', 'history', { op: 'send_message', channel_id: dm.channel_id,
    client_message_id: 'phone-test', body: 'Coming to the Lounge?', upload_ids: [] });
  await read(`test.tap(${dm.channel_id})`);
  await until('new direct message', "q('#channel-name').textContent === 'Jules' && q('#feed').textContent.includes('Coming to the Lounge?')");
  await read(`test.tap(${h.channels.general})`);
  await until('restored draft', "q('#channel-name').textContent === 'general' && q('#message').value === 'Preserve this draft'");
  console.log('PASS room, new DM and return to existing draft');
  await compose('');
  await settings();
  await until('enabled before off', checked);
  await read('test.down = true');
  await tap('#notif-phone');
  await until('off needs retry', "!test.sub && test.binding && !q('#notif-phone-retry').hidden && q('#notif-phone').checked");
  await read('test.down = false');
  await tap('#notif-phone-retry');
  await until('off clears both', ready + " && !q('#notif-phone').checked && !test.binding && !test.sub");
  await tap('#notif-phone');
  await until('manual on', checked);
  assert.deepEqual(await read('test.asked'), [true, true]);
  await read("test.network(false); q('#server-disconnect').click()");
  await until('retired locally', "!test.sub && test.closed && q('#panes').hidden");
  console.log('PASS interrupted disable, retry and offline sign-out from the server menu');
  await stop();
}

async function availability() {
  await start({ installed: false });
  await until('Android browser', ready);
  await sendMessage('After the rain');
  await until('Android offer', `!!q('${offer}')`);
  await tap(offer + ' button:not(.btn-accent)');
  await until('dismissed', `!q('${offer}')`);
  await page.navigate(h.origin + '/client/');
  await until('ready again', ready + " && !!q('#feed .post')");
  await sendMessage('Moon rise');
  await wait(350);
  assert.ok(await read(`!q('${offer}') && !test.asked.length`));
  console.log('PASS Android browser, Not now survives reload');
  await settings();
  await until('ready after settings', ready);
  await read('test.grants = false');
  await tap('#notif-phone');
  await until('Android blocked', "q('#notif-phone').disabled && q('#notif-phone-state').textContent.includes('site settings')");
  assert.deepEqual(await read('test.asked'), [true]);
  await read("test.permission = 'granted'; test.grants = true; dispatchEvent(new Event('focus'))");
  await until('returned from settings', ready + " && !q('#notif-phone-state').textContent");
  assert.ok(await read('!test.sub && !test.binding'));
  await read("test.refuse = 'conflict:push_limit'");
  await tap('#notif-phone');
  await until('limit', "q('#notif-phone-state').textContent.includes('another phone') && !q('#notif-phone-retry').hidden");
  await read("test.refuse = 'invalid_input:push_unsupported'");
  await tap('#notif-phone-retry');
  await until('unsupported response', `q('${row}').hidden`);
  console.log('PASS blocked, return, limit and unsupported response');
  await stop();

  await start({ ios: true, blocked: true });
  await settings();
  await until('iPhone blocked', "q('#notif-phone').disabled && q('#notif-phone-state').textContent.includes('Settings › Notifications')");
  assert.equal(await read("q('#notif-phone').checked"), false);
  await stop();
  for (const options of [{ ios: true, installed: false }, { supported: false }]) {
    await start(options);
    await settings();
    if (options.ios) assert.ok(await read(`!q('[data-page="desktop"]').hidden && !q('#install-card').hidden && !test.calls.includes('state')`));
    else await until('server capability read', "test.calls.includes('state')");
    assert.ok(await read(`q('${row}').hidden && q('[data-row="desktop-notify"]').hidden`));
    await press('#settings-close');
    await sendMessage('Quiet evening');
    await wait(350);
    assert.ok(await read(`!q('${offer}') && !test.asked.length`));
    await stop();
  }
  console.log('PASS iPhone blocked, Safari tab, server without push');
}

async function navigation() {
  await start({ ios: true });
  await until('iPhone prepared', ready);
  await page.navigate('about:blank');
  await page.navigate(h.origin + '/client/#c=' + h.channels.lounge);
  await until('cold room', `q('#channel-name').textContent === 'Lounge' && !location.hash`);
  assert.ok(await read("!test.microphone && !q('.join-prompt')?.checkVisibility() && document.body.dataset.call !== 'on'"));
  console.log('PASS cold start opens the voice room without joining');
  await press(`#voice-room-${h.channels.lounge} [data-action=join-voice]`);
  await until('join choice', "!!q('.join-prompt [data-action=listen-only]')");
  await press('.join-prompt [data-action=listen-only]');
  await until('listen only', "document.body.dataset.call === 'on'");
  assert.ok(await read(`!test.microphone && !q('${offer}')`));
  await press('[data-action=leave-voice]');
  await until('finished call', `document.body.dataset.call !== 'on' && !!q('${offer}')`);
  await tap(offer + ' button:not(.btn-accent)');
  console.log('PASS first finished call qualifies, joining does not');
  await read("test.lock = true; dispatchEvent(new Event('noise:refresh'))");
  await until('locked', "q('#session-banner')?.hidden === false");
  await press('#session-signin');
  await until('reauthentication', "q('#reauth').open");
  await read(`location.hash = '#c=${h.channels.general}'`);
  await until('held tap', "!location.hash && q('#channel-name').textContent === 'Lounge' && q('#reauth').open");
  await read(`test.lock = false; q('#reauth-password').value = ${JSON.stringify(h.password)}; q('#reauth-form').requestSubmit()`);
  await until('sign-in restores requested target', ready + " && !q('#reauth').open && q('#channel-name').textContent === 'general' && !q('#message').disabled");
  console.log('PASS locked tap waits for same-account password sign-in');
  await stop();
}

async function activity() {
  for (const desktop of ['browser', 'Windows', 'Mac']) {
    await start({ desktop });
    assert.ok(await read(`q('${row}').hidden && !test.calls.length`));
    await read("dispatchEvent(new Event('pointerdown'))");
    assert.deepEqual(await read('test.activity'), []);
    await tap('#channel-name');
    await until('trusted desktop input', 'test.activity[0] === true');
    await read("dispatchEvent(new Event('blur'))");
    await until('end activity', 'test.activity.includes(false)');
    assert.deepEqual(await read('test.activity'), [true, false]);
    assert.deepEqual(await read('test.calls'), ['activity', 'activity']);
    console.log('PASS activity only on ' + desktop);
    await stop();
  }
}

try {
  const cases = { activity, availability, navigation, controls };
  const names = process.argv.slice(2);
  for (const name of names.length ? names : Object.keys(cases)) await cases[name]();
} finally {
  try { if (page) await stop(); } finally { await h.close(); }
}
