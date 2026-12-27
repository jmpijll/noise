// No browser registration, push network or real account. Run the shipping
// service worker and its page client against one synthetic installation.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import { setImmediate as tick } from 'node:timers/promises';
import { clearPhoneSubscription } from '../src/browser/offline.mjs';
import { phonePush, supportsPhonePush } from '../src/browser/push.mjs';

const worker = readFileSync(new URL('../src/browser/sw.js', import.meta.url), 'utf8');
const pin = 'a'.repeat(64), origin = 'https://noise.example';
const receipt = 'r'.repeat(43);
const key = n => Buffer.alloc(65, n).toString('base64url');

function devices(t) {
  const win = new EventTarget(), sw = new EventTarget(), doc = new EventTarget();
  doc.hasFocus = () => true;
  const location = { origin, hash: '' };
  const handlers = {}, notifications = [], opened = [], pages = [], calls = [];
  const host = { key: key(4), binding: null, valid: true, notice: { kind: 'dm', sender: 'River', place: 'Garden', channel: 3 } };
  const browser = { permission: 'default', prompts: 0, subscriptions: 0, sub: null, saved: null, focused: 0 };
  const profile = { p: pin + ':11', sessions: ['one'], generation: 'first' };
  const owner = { p: profile.p, generation: profile.generation, session: 'one' };
  const request = async (type, fields = {}) => {
    let lifetime;
    handlers[type]({ ...fields, waitUntil(task) { lifetime = task; } });
    await lifetime;
  };
  const reg = {
    scope: origin + '/client/',
    active: { postMessage: (data, ports) => request('message', { data, ports, source: page }) },
    pushManager: {
      getSubscription: async () => browser.sub,
      subscribe: async options => {
        assert.equal(options.userVisibleOnly, true);
        if (browser.permission === 'default') {
          browser.prompts++;
          browser.permission = browser.answer ?? 'granted';
        }
        if (browser.permission === 'denied') throw new DOMException('Denied', 'NotAllowedError');
        if (browser.sub) return browser.sub;
        const id = ++browser.subscriptions;
        const sub = {
          options, toJSON: () => ({ endpoint: 'https://fake.invalid/' + id, keys: { auth: 'synthetic', p256dh: 'public' } }),
          unsubscribe: async () => { if (browser.sub === sub) browser.sub = null; return true; },
        };
        return browser.sub = sub;
      },
    },
    async getNotifications({ tag } = {}) {
      return notifications.filter(n => !tag || n.tag === tag).map(n => ({ data: n.data, close() { n.closed = true; } }));
    },
    async showNotification(title, options) { notifications.push({ title, ...options }); },
  };
  const page = {
    url: reg.scope, focused: true, visibilityState: 'visible',
    async focus() { browser.focused++; },
    postMessage(data, ports = []) {
      sw.dispatchEvent(Object.assign(new Event('message'), { data, ports, source: reg.active }));
    },
  };
  sw.ready = Promise.resolve(reg);
  sw.getRegistration = async () => reg;
  const indexedDB = {
    open(db) {
      assert.equal(db, 'noise-offline-v1');
      if (browser.storageFailed) throw Error('unavailable');
      const open = { result: { close() {}, transaction() {
        let pending = 0;
        const tx = { objectStore(name) { return {
          put(value, key) {
            assert.equal(name, 'settings');
            assert.equal(key, 'phone-push');
            browser.saved = value;
          },
          get() {
            const req = { result: name === 'profiles' ? profile : browser.saved };
            pending++;
            queueMicrotask(() => { req.onsuccess(); if (!--pending) tx.oncomplete(); });
            return req;
          },
        }; } };
        return tx;
      } } };
      queueMicrotask(() => open.onsuccess());
      return open;
    },
  };
  const self = {
    NOISE_SHELL: { version: '1234567890abcdef', files: [], hashes: {} }, registration: reg, location,
    clients: { matchAll: async () => pages, openWindow: async path => opened.push(path) },
    addEventListener(type, cb) { handlers[type] = cb; },
  };
  async function fetch(url, options) {
    assert.equal(url, '/api/v1/request');
    assert.equal(options.redirect, 'error');
    assert.equal(options.cache, 'no-store');
    assert.equal(options.credentials, 'omit');
    assert.equal(options.headers['X-Noise-Server-Pin'], pin);
    const body = JSON.parse(options.body);
    assert.deepEqual(body, { request: { area: 'push', command: { op: 'check', binding: host.binding, receipt } } });
    host.lookups = (host.lookups || 0) + 1;
    await host.lookup?.();
    if (host.offline) throw Error();
    return { ok: true, json: async () => ({ ok: true, result: host.valid ? host.notice : null }) };
  }
  vm.runInNewContext(worker, { self, URL, fetch, indexedDB, MessageChannel, AbortController, setTimeout, clearTimeout, crypto, btoa, TextEncoder });
  let pending = Promise.resolve();
  const locks = { request(name, options, fn) {
    assert.equal(name, 'noise-phone-push');
    const task = pending.then(() => (fn ?? options)());
    pending = task.catch(() => {});
    return task;
  } };
  const nav = { standalone: true, userAgent: 'iPhone', serviceWorker: sw, locks };
  const globals = {
    navigator: nav, window: win, document: doc, location, isSecureContext: true,
    PushManager: class {}, ServiceWorkerRegistration: class { showNotification() {} },
    Notification: {
      get permission() { return browser.permission; },
      requestPermission() { throw Error('subscribe must be the gesture'); },
    },
  };
  for (const [k, value] of Object.entries(globals)) {
    const old = Object.getOwnPropertyDescriptor(globalThis, k);
    Object.defineProperty(globalThis, k, { value, configurable: true });
    t.after(() => old ? Object.defineProperty(globalThis, k, old) : delete globalThis[k]);
  }
  let revision = 0;
  const store = {
    pin,
    clearPhoneSubscription,
    async phonePushRecord(update, expected) {
      if (browser.storageFailed) throw Error('push_storage');
      if (browser.retired) throw Error('push_session_ended');
      if (expected !== undefined && expected !== revision) throw Error('push_changed');
      if (update?.cue) {
        const cues = update.cue(browser.saved.cues ?? []);
        if (cues) browser.saved.cues = cues;
        return;
      }
      if (update !== undefined) {
        revision++;
        browser.saved = update ? { ...owner, ...update } : null;
      }
      return { revision, binding: browser.saved?.binding, fingerprint: browser.saved?.fingerprint };
    },
    async host(area, command) {
      assert.equal(area, 'push');
      calls.push(command);
      if (command.op === 'state') {
        await host.state?.();
        const consent = !!host.binding && command.binding === host.binding && host.valid;
        const registered = consent && !host.gone;
        return { public_key: host.key, consent, registered, current: registered && host.lastKey === host.key };
      }
      if (command.op === 'subscribe') {
        if (host.unsupported) throw Error('invalid_input:push_unsupported');
        if (command.previous) assert.equal(command.previous, host.binding);
        host.gone = false;
        assert.equal(command.public_key, host.key);
        host.lastKey = host.key;
        host.binding = command.previous ?? command.enrollment ?? Buffer.alloc(32, calls.length).toString('base64url');
        if (host.loseReply) throw Error('reply_lost');
        return { binding: host.binding };
      }
      if (command.op === 'unsubscribe') {
        if (command.binding) assert.equal(command.binding, host.binding);
        if (host.unsubscribeFailed) throw Error('offline');
        host.binding = null;
        return { enabled: false };
      }
      assert.equal(command.op, 'activity');
    },
  };
  const client = phonePush(store);
  t.after(() => client.dispose());
  const enable = async () => {
    assert.equal((await client.renew()).supported, true);
    assert.equal((await client.on()).enabled, true);
  };
  const packet = extra => ({ binding: host.binding, receipt, ...extra });
  const push = extra => request('push', { data: { json: () => packet(extra) } });
  const tap = data => request('notificationclick', { notification: { data, close() {} } });
  return { win, client, store, profile, reg, enable, request, push, packet, tap, browser, nav, location, calls, host, notifications, opened, pages, page };
}

test('push needs an installed phone app or capable Android browser and a public server key', async t => {
  const { win, nav, host, client, browser } = devices(t);
  nav.standalone = false;
  assert.equal(supportsPhonePush(), false);
  nav.userAgent = 'Android';
  assert.equal(supportsPhonePush(), true);
  nav.standalone = true;
  assert.equal(supportsPhonePush(), true);
  win.__noiseDesktop = {};
  assert.equal(supportsPhonePush(), false);
  delete win.__noiseDesktop;
  host.key = null;
  assert.equal((await client.state()).supported, false);
  await client.on();
  assert.equal(browser.prompts, 0);
});

test('only a direct on action prompts, denial leaves no registration, off clears both sides', async t => {
  const { client, browser, host } = devices(t);
  await client.state();
  await client.renew();
  assert.equal(browser.prompts, 0);
  browser.answer = 'denied';
  const action = client.on();
  assert.equal(browser.prompts, 1);
  assert.equal((await action).enabled, false);
  assert.equal(browser.subscriptions, 0);
  browser.permission = 'granted';
  const tapped = client.on();
  assert.equal(browser.subscriptions, 1, 'subscribe starts before the first await');
  await tapped;
  assert.equal((await client.state()).enabled, true);
  assert.deepEqual(Object.keys(browser.saved).sort(), ['binding', 'fingerprint', 'generation', 'p', 'session']);
  assert.equal((await client.off()).enabled, false);
  assert.equal(host.binding, null);
  assert.equal(browser.saved, null);
  assert.equal(browser.sub, null);
  assert.equal((await client.renew()).enabled, false);
});

test('rotation in an open app and a changed signing key after restart renew only a live opt-in', async t => {
  const { browser, client, enable, host, request, pages, page } = devices(t);
  await enable();
  pages.push(page);
  const first = host.binding;
  browser.sub = null;
  await request('pushsubscriptionchange');
  await client.state();
  assert.equal(host.binding, first);
  assert.equal(browser.subscriptions, 2);
  assert.equal((await client.state()).enabled, true);
  host.key = key(9);
  assert.equal((await client.renew()).enabled, true);
  assert.equal(browser.subscriptions, 3);
  assert.equal(browser.prompts, 1);
  host.valid = false;
  browser.sub = null;
  assert.equal((await client.renew()).enabled, false);
  assert.equal(browser.subscriptions, 3);
});

test('the page keeps its cue even if push is lost, and visible pushes use silent tags', async t => {
  const { win, host, notifications, enable, push, pages, page } = devices(t);
  const cue = detail => win.dispatchEvent(new CustomEvent('noise:notify', { cancelable: true, detail }));
  assert.equal(cue({ dm: true }), true);
  await enable();
  pages.push(page);
  assert.equal(cue({ dm: true }), true);
  assert.equal(cue({ kind: 'invite' }), true);
  assert.equal(cue({ kind: 'mention' }), true);
  assert.equal(cue({ kind: 'message' }), true);
  for (const kind of ['dm', 'mention', 'invite']) {
    host.notice.kind = kind;
    await push({ sender: 'private', body: 'private' });
  }
  assert.ok(notifications.every(n => n.silent));
  assert.equal(notifications.length, 3);
  assert.equal(notifications[0].title, 'Garden');
  assert.equal(notifications[1].body, 'River mentioned you in Garden');
  assert.equal(notifications[2].body, 'River invites you to Garden');
  assert.equal(JSON.stringify(notifications).includes('private'), false);
  assert.equal(notifications[0].tag, notifications[1].tag);
  assert.notEqual(notifications[2].tag, notifications[0].tag);
  pages.pop();
  await push();
  assert.equal(notifications[3].silent, false);
});

test('one sound per message on a hidden phone, whichever delivery arrives first', async t => {
  const { host, notifications, enable, push, pages, page, client, browser } = devices(t);
  await enable();
  pages.push({ ...page, focused: false, visibilityState: 'hidden' });
  let sounds = 0;
  const play = () => !!++sounds;
  host.notice.seq = 5;
  await client.messageCue(3, 5, play);
  assert.equal(sounds, 1, 'a page cue does not depend on push delivery');
  await push();
  assert.equal(notifications.at(-1).silent, true);
  assert.deepEqual({ ...notifications.at(-1).data }, { binding: host.binding, receipt });
  host.notice.seq = 6;
  await push();
  assert.equal(notifications.at(-1).silent, false);
  await client.messageCue(3, 6, play);
  assert.equal(sounds, 1);
  await client.messageCue(4, 6, play);
  assert.equal(sounds, 2, 'sequence numbers belong to a channel');
  host.notice.seq = 7;
  await client.messageCue(3, 7, () => false);
  await push();
  assert.equal(notifications.at(-1).silent, false, 'a declined cue cannot silence a push');
  browser.storageFailed = true;
  await client.messageCue(3, 8, play);
  assert.equal(sounds, 3);
});

test('every malformed, offline, revoked or locally signed-out push becomes one neutral alert', async t => {
  const { notifications, browser, enable, win, host, request, push } = devices(t);
  await enable();
  await request('push');
  await request('push', { data: { json() { throw Error(); } } });
  host.notice.channel = 'https://other.invalid';
  await push();
  host.notice.channel = 3;
  host.notice.kind = 'arbitrary';
  await push();
  host.notice.kind = 'dm';
  await push({ binding: 'x'.repeat(43) });
  host.valid = false;
  await push();
  host.valid = true;
  host.offline = true;
  await push();
  host.offline = false;
  browser.saved = null;
  win.dispatchEvent(new Event('noise:session-cleared'));
  await tick();
  await push();
  assert.equal(notifications.length, 8);
  for (const item of notifications) {
    assert.equal(item.title, 'Noise');
    assert.equal(item.data, undefined);
    assert.equal(item.body.includes('River'), false);
  }
});

test('a tap opens a local channel link or focuses its page, never an invite or external URL', async t => {
  const { notifications, enable, push, tap, opened, browser, pages, page, location, host } = devices(t);
  await enable();
  Object.assign(host.notice, { kind: 'invite', channel: 2 });
  await push();
  assert.deepEqual({ ...notifications[0].data }, { binding: host.binding, receipt });
  await tap(notifications[0].data);
  await tap({ channel: 'https://evil.invalid' });
  const wrong = { ...page, postMessage(data, ports) {
    assert.equal(data.type, 'noise-push-match');
    ports[0].postMessage('other');
  }, focus() { throw Error('wrong login'); } };
  pages.push(wrong, ...Array(8).fill({ ...wrong, postMessage() {} }), page);
  const started = Date.now();
  await tap(notifications[0].data);
  assert.ok(Date.now() - started < 1000, 'unrelated tabs cannot delay a match');
  assert.equal(browser.focused, 1);
  assert.equal(location.hash, '#c=2');
  pages.length = 0;
  host.valid = false;
  await tap(notifications[0].data);
  assert.deepEqual(opened, ['/client/#c=2', '/client/', '/client/']);
});

test('a failed focus opens just one window and never hands the route to the old page', async t => {
  const { enable, tap, packet, pages, page, location, opened } = devices(t);
  await enable();
  const messages = [];
  pages.push({
    ...page,
    postMessage(data, ports) { messages.push(data.type); page.postMessage(data, ports); },
    async focus() { messages.push('focus'); throw Error('closed'); },
  });
  await tap(packet());
  assert.deepEqual(messages, ['noise-push-match', 'focus']);
  assert.equal(location.hash, '');
  assert.deepEqual(opened, ['/client/#c=3']);
});

test('a late reply after sign-out, a different owner or failed storage never shows names', async t => {
  const { browser, host, enable, push, profile, notifications, tap, opened } = devices(t);
  await enable();
  await push();
  const old = notifications[0].data;
  host.lookup = () => { browser.saved = null; };
  await push();
  await tap(old);
  assert.deepEqual(opened, ['/client/']);
  assert.equal(notifications.at(-1).data, undefined);
  host.lookup = null;
  await enable();
  browser.storageFailed = true;
  await push();
  browser.storageFailed = false;
  profile.sessions = ['two'];
  await push();
  assert.ok(notifications.slice(1).every(n => !n.data && !n.body.includes('River')));
});

test('a sign-out during display closes only the old notification, even if the tag was reused', async t => {
  const { browser, reg, enable, push, notifications } = devices(t);
  await enable();
  const show = reg.showNotification;
  reg.showNotification = async (title, options) => {
    browser.saved = null;
    await show(title, options);
    await show(title, { ...options, data: { ...options.data, receipt: 'x'.repeat(43) } });
  };
  await push();
  assert.equal(notifications.length, 2);
  assert.equal(notifications[0].closed, true);
  assert.ok(!notifications[1].closed);
});

test('a dead address renews with prior consent, even if a browser rotation won the race', async t => {
  const { client, host, browser, enable, reg } = devices(t);
  await enable();
  host.gone = true;
  await client.renew();
  assert.equal(browser.subscriptions, 2);
  assert.equal(host.gone, false);
  host.gone = true;
  const options = browser.sub.options;
  browser.sub = null;
  const replacement = await reg.pushManager.subscribe(options);
  await client.renew();
  assert.equal(browser.sub, replacement);
  assert.equal(browser.subscriptions, 3);
  assert.equal(browser.prompts, 1);
});

test('a login restored without consent cannot re-enroll the closed phone until explicit Enable', async t => {
  const { client, store, host, browser, enable, calls } = devices(t);
  await enable();
  client.dispose();
  // The backup restores a revoked login, but its phone rows were cleared.
  host.binding = null;
  assert.ok(browser.saved && browser.sub);
  const reopened = phonePush(store);
  t.after(() => reopened.dispose());
  assert.equal((await reopened.renew()).enabled, false);
  assert.equal(browser.saved, null);
  assert.equal(browser.sub, null);
  assert.equal(calls.filter(c => c.op === 'subscribe').length, 1);
  assert.equal((await reopened.on()).enabled, true);
  assert.equal(calls.at(-1).previous, null);
});

test('a lost first Enable reply is recoverable on retry or reopen with a new endpoint', async t => {
  const { client, store, host, browser, calls } = devices(t);
  await client.state();
  host.loseReply = true;
  await assert.rejects(client.on(), /reply_lost/);
  const first = host.binding;
  assert.match(first, /^[\w-]{43}$/);
  assert.equal(browser.saved?.binding, first);
  assert.equal(browser.sub, null);
  await assert.rejects(client.on(), /reply_lost/);
  const attempts = calls.filter(c => c.op === 'subscribe');
  assert.deepEqual(attempts.map(c => c.enrollment), [first, first]);
  assert.notEqual(attempts[0].endpoint, attempts[1].endpoint);
  client.dispose();
  host.loseReply = false;
  const reopened = phonePush(store);
  t.after(() => reopened.dispose());
  assert.equal((await reopened.renew()).enabled, true);
  assert.equal(calls.at(-1).previous, first);
  assert.equal(browser.prompts, 1);
  await reopened.off();
  assert.equal(host.binding, null);
});

test('a failed local save after renewal keeps consent and retries the same subscription', async t => {
  const { client, store, host, browser, enable, calls } = devices(t);
  await enable();
  const previous = host.binding, old = browser.saved.fingerprint;
  const record = store.phonePushRecord;
  store.phonePushRecord = async (update, revision) => {
    if (update?.fingerprint) throw Error('push_storage');
    return record(update, revision);
  };
  host.gone = true;
  await assert.rejects(client.renew(), /push_storage/);
  assert.equal(host.binding, previous);
  assert.ok(!calls.some(c => c.op === 'unsubscribe'));
  assert.equal(browser.saved.fingerprint, old);
  const replacement = browser.sub;
  store.phonePushRecord = record;
  assert.equal((await client.renew()).enabled, true);
  assert.equal(browser.sub, replacement);
  assert.equal(host.binding, previous);
  assert.notEqual(browser.saved.fingerprint, old);
  assert.equal(browser.prompts, 1);
});

test('ending a controller during renewal is not an opt-out by its still-current owner', async t => {
  const { client, store, host, browser, enable } = devices(t);
  await enable();
  const previous = host.binding, send = store.host;
  host.gone = true;
  store.host = async (area, command) => {
    const reply = await send(area, command);
    if (command.op === 'subscribe') client.dispose();
    return reply;
  };
  await assert.rejects(client.renew(), /push_session_ended/);
  assert.equal(host.binding, previous);
  store.host = send;
  const reopened = phonePush(store);
  t.after(() => reopened.dispose());
  assert.equal((await reopened.renew()).enabled, true);
  assert.equal(browser.prompts, 1);
});

test('a retired owner still cancels a renewal accepted during the switch', async t => {
  const { client, store, host, browser, enable } = devices(t);
  await enable();
  const send = store.host;
  host.gone = true;
  store.host = async (area, command) => {
    const reply = await send(area, command);
    if (command.op === 'subscribe') browser.retired = true;
    return reply;
  };
  await assert.rejects(client.renew(), /push_session_ended/);
  assert.equal(host.binding, null);
  assert.equal(browser.sub, null);
});

test('a committed renewal with a lost reply recovers on reopening without a prompt', async t => {
  const { client, store, host, browser, enable, calls } = devices(t);
  await enable();
  const previous = host.binding;
  host.gone = host.loseReply = true;
  await assert.rejects(client.renew(), /reply_lost/);
  assert.equal(host.gone, false);
  assert.equal(browser.saved.binding, previous);
  client.dispose();
  host.loseReply = false;
  const reopened = phonePush(store);
  t.after(() => reopened.dispose());
  assert.equal((await reopened.renew()).enabled, true);
  assert.deepEqual(calls.filter(c => c.op === 'subscribe').map(c => c.previous), [null, previous, previous]);
  assert.equal(browser.prompts, 1);
});

test('off clears every reachable part after expiry, missing storage or a failed server call', async t => {
  const { client, host, browser, enable, push, notifications } = devices(t);
  await enable();
  await push();
  host.gone = true;
  browser.saved = null;
  await client.off();
  assert.equal(browser.sub, null);
  assert.equal(host.binding, null);
  assert.ok(notifications[0].closed);
  await enable();
  host.unsubscribeFailed = true;
  await assert.rejects(client.off(), /offline/);
  assert.equal(browser.saved, null);
  assert.equal(browser.sub, null);
  host.unsubscribeFailed = false;
  await enable();
  browser.storageFailed = true;
  await assert.rejects(client.off(), /push_storage/);
  assert.equal(host.binding, null);
  assert.equal(browser.sub, null);
  browser.storageFailed = false;
  await push();
  assert.equal(notifications.at(-1).data, undefined);
});

test('retrying failed cleanup leaves the next explicit Enable ready', async t => {
  const { client, host, browser, enable } = devices(t);
  await enable();
  host.unsubscribeFailed = true;
  await assert.rejects(client.off(), /offline/);
  host.unsubscribeFailed = false;
  assert.equal((await client.off()).enabled, false);
  assert.equal(browser.saved, null);
  const next = client.on();
  assert.ok(browser.sub);
  assert.equal((await next).enabled, true);
});

test('a late Enable removes an address created after another tab checked for it during Off', async t => {
  const { client, store, browser, host, calls } = devices(t);
  const other = phonePush(store);
  t.after(() => other.dispose());
  await client.state();
  let release, checked;
  const inspected = new Promise(resolve => { checked = resolve; });
  store.clearPhoneSubscription = async reg => {
    await clearPhoneSubscription(reg);
    checked();
    await new Promise(resolve => { release = resolve; });
  };
  const off = other.off();
  await inspected;
  const late = client.on();
  assert.ok(browser.sub);
  release();
  await off;
  await assert.rejects(late, /push_changed/);
  assert.equal(browser.sub, null);
  assert.equal(browser.saved, null);
  assert.equal(host.binding, null);
  assert.ok(!calls.some(c => c.op === 'subscribe'));
});

test('a second simultaneous Enable leaves the address already adopted by the first tab', async t => {
  const { client, store, browser } = devices(t);
  const other = phonePush(store);
  t.after(() => other.dispose());
  await Promise.all([client.state(), other.state()]);
  const first = client.on();
  const stale = other.on();
  assert.equal((await first).enabled, true);
  await assert.rejects(stale, /push_changed/);
  assert.ok(browser.sub);
  assert.equal((await client.state()).enabled, true);
});

test('concurrent windows cannot overwrite an opt-out or a newer registration', async t => {
  const { client, store, host, browser, enable, calls } = devices(t);
  await enable();
  const other = phonePush(store);
  t.after(() => other.dispose());
  host.gone = true;
  const results = await Promise.allSettled([client.renew(), other.renew()]);
  assert.ok(results.some(r => r.status === 'fulfilled'));
  assert.equal(calls.filter(c => c.op === 'subscribe').length, 2);
  assert.equal(browser.saved.binding, host.binding);
  await other.off();
  assert.equal((await client.renew()).enabled, false);
});

test('an unsupported path is distinguishable, and a slow tap has a single deadline', async t => {
  const { client, host, browser, enable, push, notifications, tap, pages, page, opened } = devices(t);
  await client.state();
  host.unsupported = true;
  await assert.rejects(client.on(), /push_unsupported/);
  assert.equal(browser.sub, null);
  host.unsupported = false;
  await enable();
  await push();
  host.lookup = () => new Promise(() => {});
  pages.push(...Array(10).fill({ ...page, postMessage() {} }));
  const deadline = Date.now() + 2300;
  await tap(notifications[0].data);
  assert.ok(Date.now() < deadline);
  assert.deepEqual(opened, ['/client/']);
});

test('off invalidates a startup read without waiting on the server', async t => {
  const { client, host, browser, enable } = devices(t);
  await enable();
  let release, enter;
  const entered = new Promise(resolve => { enter = resolve; });
  host.state = () => new Promise(resolve => { release = resolve; enter(); });
  const slow = client.renew();
  await entered;
  await client.off();
  assert.equal(browser.saved, null);
  assert.equal(browser.sub, null);
  release();
  await assert.rejects(slow, /push_changed/);
  assert.equal(host.binding, null);
});
