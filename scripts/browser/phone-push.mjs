// Real page, worker messaging, IndexedDB and trusted input. No OS prompt,
// subscription or push network. The browser only sees a synthetic local app.
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmdirSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { launchBrowser } from './cdp.mjs';

const read = file => readFileSync(new URL('../../src/browser/' + file, import.meta.url), 'utf8');
// Inject only a local event source and a notification sink into the test
// worker. The real worker performs the ownership read and pinned lookup.
const probe = `
  Object.defineProperty(self.registration, 'pushManager', { value: {
    getSubscription: async () => self.pseudoSubscription && { toJSON: () => self.pseudoSubscription },
  } });
  self.registration.showNotification = async (title, options) => { self.lastNotice = { title, ...options }; };
  const windowsForTest = noiseWindows;
  noiseWindows = () => self.testHidden ? [] : windowsForTest();
  self.addEventListener('message', event => {
    if (event.data?.type !== 'test-push') return;
    self.pseudoSubscription = event.data.subscription;
    self.testHidden = event.data.hidden;
    event.waitUntil(showPush({ data: { json: () => event.data.packet } }).then(() => event.ports[0].postMessage(self.lastNotice)));
  });
`;
const files = new Map([
  ['/client/', '<!DOCTYPE html><title>Phone test</title>'],
  ['/client/sw.js', 'self.NOISE_SHELL={version:"0123456789abcdef",files:[],hashes:{}};\n' + read('sw.js') + probe],
  ['/offline.mjs', read('offline.mjs')],
  ['/client/push.mjs', read('push.mjs')], ['/client/mac-settings.mjs', read('mac-settings.mjs')],
]);
let verified = 0;
const server = createServer(async (req, res) => {
  if (req.url === '/api/v1/request') {
    let body = '';
    for await (const part of req) body += part;
    const message = JSON.parse(body);
    assert.equal(message.session, undefined);
    assert.equal(req.headers['x-noise-server-pin'], 'a'.repeat(64));
    assert.equal(message.request.command.op, 'check');
    verified++;
    return res.end(JSON.stringify({ ok: true, result: { sender: 'River', place: 'Garden', kind: 'dm', channel: 3, seq: verified } }));
  }
  if (!files.has(req.url)) return res.writeHead(404).end();
  res.setHeader('content-type', req.url === '/client/' ? 'text/html' : 'text/javascript');
  res.end(files.get(req.url));
});
const profileRoot = mkdtempSync(join(tmpdir(), 'noise-push-test-'));
let browser;
try {
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  browser = await launchBrowser({ label: 'phone-push', headless: true, profileRoot });
  await browser.navigate('http://127.0.0.1:' + server.address().port + '/client/');
  const result = await browser.evaluate(`(async () => {
    Object.defineProperty(navigator, 'userAgent', { value: 'Android' });
    Object.defineProperty(navigator, 'standalone', { value: true });
    Object.defineProperty(window, 'Notification', { value: { permission: 'granted', requestPermission() { throw Error('unexpected permission'); } } });
    await navigator.serviceWorker.register('/client/sw.js');
    const reg = await navigator.serviceWorker.ready;
    let sub = null, binding = null, closed = 0;
    Object.defineProperty(reg, 'getNotifications', { value: async () => [{ close: () => closed++ }] });
    Object.defineProperty(navigator.serviceWorker, 'getRegistration', { value: async () => reg });
    const manager = {
      async getSubscription() { return sub; },
      async subscribe(options) {
        return sub = {
          options, toJSON: () => ({ endpoint: 'https://fake.invalid', keys: { auth: 'test', p256dh: 'test' } }),
          unsubscribe: async () => { sub = null; return true; },
        };
      },
    };
    Object.defineProperty(reg, 'pushManager', { value: manager });
    Object.defineProperty(navigator.serviceWorker, 'ready', { value: Promise.resolve(reg) });
    const { phonePush } = await import('./push.mjs');
    const { NoiseOffline } = await import('../offline.mjs');
    const pin = 'a'.repeat(64);
    window.fetch = async (url, opts) => {
      const { session, request } = JSON.parse(opts.body);
      if (request.command.op === 'sign_out') throw TypeError('offline');
      if (request.command.op !== 'whoami') throw Error('unexpected host operation');
      return Response.json({ ok: true, result: { server_pin: pin, member_id: session === 'second' ? 12 : 11 } });
    };
    window.simulate = async (hidden = false) => {
      const { port1, port2 } = new MessageChannel();
      const reply = new Promise(resolve => { port1.onmessage = event => resolve(event.data); });
      reg.active.postMessage({ type: 'test-push', hidden, subscription: sub?.toJSON(), packet: { binding, receipt: 'r'.repeat(43) } }, [port2]);
      return reply;
    };
    window.activity = [];
    window.openStore = async (token = 'first') => {
      const store = await NoiseOffline.open(token, { autoSync: false, serverPin: pin });
      store.host = async (area, command) => {
        if (command.op === 'state') {
          const registered = !!binding && command.binding === binding;
          return { public_key: btoa('x'.repeat(65)).replace(/=+$/, ''), consent: registered, registered, current: registered };
        }
        if (command.op === 'subscribe') return { binding: binding = command.previous ?? command.enrollment };
        if (command.op === 'unsubscribe') binding = null;
        if (command.op === 'activity') activity.push(command.active);
        return {};
      };
      return store;
    };
    window.phonePush = phonePush;
    window.store = await openStore();
    window.client = phonePush(store);
    window.cleanup = () => ({ closed, unsubscribed: !sub });
    const start = await client.state();
    const on = await client.on();
    const saved = await client.state();
    const off = await client.off();
    const after = await client.renew();
    return [start.supported, start.enabled, on.enabled, saved.enabled, off.enabled, after.enabled, sub === null];
  })()`);
  assert.deepEqual(result, [true, false, true, true, false, false, true]);
  await browser.send('Emulation.setFocusEmulationEnabled', { enabled: true });
  for (const type of ['keyDown', 'keyUp', 'keyDown', 'keyUp']) {
    await browser.send('Input.dispatchKeyEvent', { type, key: 'a', code: 'KeyA' });
  }
  assert.deepEqual(await browser.evaluate('activity'), [true]);
  await browser.evaluate("window.dispatchEvent(new Event('blur'))");
  assert.deepEqual(await browser.evaluate('activity'), [true, false]);
  const retirement = await browser.evaluate(`(async () => {
    async function whileLocked(change) {
      const before = cleanup().closed;
      const result = await navigator.locks.request('noise-phone-push', async () => {
        const value = await change();
        if (cleanup().closed === before || cleanup().unsubscribed) throw Error('retirement waited for lock');
        return value;
      });
      // Wait behind the queued unsubscribe after the simulated prompt ends.
      await navigator.locks.request('noise-phone-push', () => {});
      return result;
    }
    await client.state();
    await client.on();
    const named = await simulate();
    let sounds = 0;
    const play = () => !!++sounds;
    await client.messageCue(3, 2, play);
    if (!(await simulate(true)).silent) throw Error('worker repeated the page cue');
    if ((await simulate(true)).silent) throw Error('new message lost its sound');
    await client.messageCue(3, 3, play);
    if (sounds !== 1) throw Error('page repeated the worker cue');
    client.dispose();
    store.close();
    const reopened = await openStore();
    const pending = phonePush(reopened);
    let release, entered;
    const inspecting = new Promise(resolve => { entered = resolve; });
    reopened.host = () => new Promise(resolve => { release = resolve; entered(); });
    const slow = pending.renew().catch(error => error.message);
    await inspecting;
    const before = cleanup().closed;
    await reopened.pauseSignOut();
    const { remoteRevoked } = await whileLocked(() => reopened.confirmSignOut());
    const retired = cleanup();
    const delayed = await simulate();
    release({});
    await slow;
    pending.dispose();
    // Sign in with an unrelated login. The old server binding is still
    // valid and browser permission is still granted.
    const other = await openStore('second');
    const alerts = phonePush(other);
    const inherited = await alerts.renew();
    await alerts.on();
    const second = await simulate();
    const beforeSwitch = cleanup().closed;
    // A verified account change retires even with no controller running.
    alerts.dispose();
    await other.write(async t => {
      const row = await other.profile(t);
      row.view.list = { channels: [] };
      t.profiles.put(row);
    });
    other.close();
    const next = await whileLocked(() => openStore('third'));
    const switched = cleanup();
    const after = await simulate();
    const current = phonePush(next);
    const nextState = await current.renew();
    await current.on();
    current.dispose();
    next.close();
    const { NoiseOffline } = await import('../offline.mjs');
    const cached = await NoiseOffline.openCached('second', 'a'.repeat(64));
    const offline = await simulate();
    cached.close();
    return [named.title, remoteRevoked, retired.closed > before, retired.unsubscribed, delayed.body,
      inherited.enabled, second.title, switched.closed > beforeSwitch, switched.unsubscribed, after.body, nextState.enabled,
      cleanup().unsubscribed, offline.body];
  })()`);
  const neutral = 'Open Noise to check your notifications.';
  assert.deepEqual(retirement, ['Garden', false, true, true, neutral, false, 'Garden', true, true, neutral, false, true, neutral]);
  assert.equal(verified, 4);
  console.log('PASS worker, IndexedDB, trusted activity, locked offline sign-out and controller-free account switch');
} finally {
  server.close();
  if (browser) assert.equal((await browser.close()).profileRemoved, true);
  rmdirSync(profileRoot);
}
