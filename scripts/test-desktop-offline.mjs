// C09. Emulate only the native resource handler and protected session bridge.
// The host, browser client, IndexedDB, reconnect and outbox are the real ones.
// NOISE_TEST_SERVER_BINARY points to noise-server. No desktop app is launched.
// With --mac the page sees the Mac bridge: its own retry event brings the
// page back (the 20 s page timer is off) and it refuses the build hint.
import assert from 'node:assert/strict';
import { mkdtemp, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { assetMap, startDevUi } from './dev-ui.mjs';
import { launchBrowser } from './browser/cdp.mjs';
import { poller, retryingApi } from './browser/util.mjs';

const {waitFor} = poller(150, 60000);
const mac = process.argv.includes('--mac');
const tmp = await mkdtemp(path.join(os.tmpdir(), 'noise-cold-start-'));
process.env.TMP = process.env.TEMP = process.env.TMPDIR = tmp;
let host, browser;
try {
  host = await startDevUi({port: 0, seed: 'empty', sessionFile: false, serviceWorker: true, log() {}});
  const api = retryingApi(host);
  const {token} = Object.values(host.members)[0];
  const session = {token, pin: host.pin};
  // The Mac restores a sign-in only with its member and deadline.
  if (mac) Object.assign(session, {memberId: (await api(token, 'account', {op: 'whoami'})).member_id, expiresAt: Date.now() + 86400000});
  const page = host.origin + '/client/';
  const shell = await host.shellBuild();
  const {map} = assetMap();
  const files = new Map(shell.files.map(key => [
    key === '/client/' ? page : page + 'v/' + shell.version + key,
    {body: shell.bodies.get(key).toString('base64'), type: map.get(key).mime},
  ]));
  browser = await launchBrowser({label: 'desktop-offline', profileRoot: host.profiles, disableGpu: true, startupTimeoutMs: 60000});
  const refusePin = `(() => {
    const original = window.fetch;
    window.fetch = (url, init) => url === '/api/v1/request' && JSON.parse(init.body).request.command.op === 'whoami'
      ? Promise.resolve(Response.json({ok: false, error: 'server_identity_changed'}, {status: 409}))
      : original(url, init);
  })()`;
  const script = async (saved, refuse = false) => (await browser.send('Page.addScriptToEvaluateOnNewDocument', {
    source: `window.__noiseDesktop = {
      platform: $PLATFORM,
      loadSession: async () => ($SESSION),
      saveSession: async () => true,
      clearSession: async () => { window.cleared = true; return true; },
      discardExpiredSession: async token => {
        window.retired = token === (await window.__noiseDesktop.loadSession()).token;
        return window.retired;
      },
      cacheOfflineClient: build => { window.prepared = build; if ($MAC) return Promise.reject(Error('Inactive server')); },
    };
    window.refusals = 0;
    window.addEventListener('unhandledrejection', () => { window.refusals++; });
    if ($MAC) {
      window.noiseMac = { features: ['servers', 'offlineClient'], request: async method =>
        method === 'servers' ? [] : method === 'getHotkey' ? { key: '', modifiers: [], global: false }
          : method === 'notificationState' ? { enabled: false, offered: true }
            : ['checkUpdate', 'updateHint'].includes(method) ? null : true };
      const interval = window.setInterval;
      window.setInterval = (run, ms, ...args) => ms === 20000 ? 0 : interval(run, ms, ...args);
    }
    window.sends = 0;
    const fetchImpl = window.fetch;
    window.fetch = (...args) => {
      if (window.countSends && args[0] === '/api/v1/request' &&
          JSON.parse(args[1].body).request.command.op === 'send_message') window.sends++;
      return fetchImpl(...args);
    };
    ${refuse ? refusePin : ''}`.replace('$SESSION', JSON.stringify(saved))
      .replace('$PLATFORM', mac ? "'macos'" : "'windows'").replaceAll('$MAC', String(mac)),
  })).identifier;
  const comeBack = mac ? `window.dispatchEvent(new CustomEvent('noise-mac', {detail: {type: 'retryConnection'}}))`
    : `window.dispatchEvent(new Event('online'))`;
  const normal = await script(session);
  const until = (label, expr) => waitFor(browser, label, expr);
  const send = body => browser.evaluate(`document.getElementById('message').value = $BODY;
      document.getElementById('compose-form').requestSubmit()`.replace('$BODY', JSON.stringify(body)));
  await browser.send('Network.enable');
  await browser.send('Network.setCacheDisabled', {cacheDisabled: true});
  await browser.navigate(page, 60000);
  await until('protected sign-in', "!document.querySelector('#panes').hidden && !document.querySelector('#message').disabled && document.querySelector('#menu-refresh').dataset.synced");
  await send('Saved channel message');
  await until('saved post', `[...document.querySelectorAll('#feed .post:not(.is-pending) .post-text')].some(p => p.textContent === 'Saved channel message')`);
  host.worker.offline = true;
  await send('Waiting offline');
  await until('waiting outgoing message', `document.querySelector('#feed .post.is-pending')?.textContent.includes('Waiting offline')`);
  console.log('Seeded saved history and one waiting message');
  await browser.evaluate('sessionStorage.clear()');
  await browser.navigate('about:blank');
  await browser.send('Network.clearBrowserCache');
  const errors = [];
  let pages = 0;
  browser.ws.addEventListener('message', event => {
    const message = JSON.parse(String(event.data));
    if (message.method !== 'Fetch.requestPaused' || message.sessionId !== browser.sessionId) return;
    const { requestId, request } = message.params;
    const entry = request.method === 'GET' && files.get(request.url);
    if (!entry || (request.url === page && !host.worker.offline)) {
      browser.send('Fetch.continueRequest', {requestId}).catch(e => errors.push(e));
      return;
    }
    const responseHeaders = [
      {name: 'Content-Type', value: entry.type},
      {name: 'Cache-Control', value: 'no-store'},
      {name: 'X-Content-Type-Options', value: 'nosniff'},
    ];
    if (request.url === page) {
      pages++;
      responseHeaders.push({name: 'Content-Security-Policy', value: shell.csp});
    }
    browser.send('Fetch.fulfillRequest', {requestId, responseCode: 200, responseHeaders, body: entry.body})
      .catch(e => errors.push(e));
  });
  await browser.send('Fetch.enable', {patterns: [{urlPattern: page + '*'}]});
  await browser.navigate(page, 60000);
  await until('cold start in offline mode', "!document.getElementById('offline-banner').hidden");
  await until('cached messages', `document.getElementById('feed').textContent.includes('Saved channel message') &&
      document.querySelector('#feed .post.is-pending')?.textContent.includes('Waiting offline')`);
  assert.equal(pages, 1);
  assert.equal(await browser.evaluate('!!(window.retired || window.cleared)'), false, 'an outage keeps the sign-in');
  assert.equal(await browser.evaluate('!!navigator.serviceWorker.controller'), false);
  assert.equal(await browser.evaluate(`(async () => {
    const { NoiseOffline } = await import('/client/v/$BUILD/offline.mjs');
    const {token} = await window.__noiseDesktop.loadSession();
    return !!await NoiseOffline.openCached(token, 'f'.repeat(64));
  })()`.replace('$BUILD', shell.version)), false);
  console.log('Opened a fresh document from the old static set with no host or service worker');
  host.bumpShell();
  const next = await host.shellBuild();
  assert.notEqual(shell.version, next.version);
  await browser.evaluate(`window.countSends = true; document.getElementById('message').value = 'Unsent draft';
    document.getElementById('message').dispatchEvent(new Event('input',{bubbles:true}))`);
  host.worker.offline = false;
  await browser.evaluate(comeBack);
  await until('automatic reconnect and send', `document.getElementById('offline-banner').hidden &&
      !document.querySelector('#feed .post.is-pending') && document.getElementById('feed').textContent.includes('Waiting offline')`);
  // The Mac retry above must restore the session and deliver the message on
  // its own. Now trigger the separate build check instead of racing its 60 s poll.
  if (mac) await browser.evaluate("window.dispatchEvent(new Event('online'))");
  await until('new client offered', 'window.prepared === ' + JSON.stringify(next.version));
  await browser.evaluate(comeBack);
  assert.equal(await browser.evaluate('window.refusals'), 0);
  assert.equal(await browser.evaluate('window.sends'), 1);
  assert.equal(await browser.evaluate("document.getElementById('message').value"), 'Unsent draft');
  assert.equal(await browser.evaluate(`document.querySelector('meta[name="noise-build"]').content`), shell.version);
  const {messages} = await api(token, 'history', {op:'sync', channel_id:1, after_seq:0});
  assert.equal(messages.filter(m => m.body === 'Waiting offline').length, 1);
  console.log('Reconnected without reloading, retained the draft and delivered the queued message once');
  // Three saved tokens for this profile. A pin refusal must retire only the
  // one that was checked, leaving the others available for their own checks.
  await browser.evaluate(`(async () => {
    const {NoiseOffline} = await import('/client/v/$BUILD/offline.mjs');
    const {token, pin} = await window.__noiseDesktop.loadSession();
    const cached = await NoiseOffline.openCached(token, pin);
    await cached.activate('startup-test');
    await cached.activate('reconnect-test');
    cached.close();
  })()`.replace('$BUILD', shell.version));
  const cached = () => browser.evaluate(`(async () => {
    const {NoiseOffline} = await import('/client/v/$BUILD/offline.mjs');
    const {token, pin} = await window.__noiseDesktop.loadSession();
    const copy = await NoiseOffline.openCached(token, pin);
    copy?.close();
    return !!copy;
  })()`.replace('$BUILD', shell.version));
  await browser.evaluate('sessionStorage.clear()');
  await browser.navigate('about:blank');
  await browser.send('Page.removeScriptToEvaluateOnNewDocument', {identifier: normal});
  const startup = await script({...session, token: 'startup-test'}, true);
  await browser.navigate(page, 60000);
  await until('pin refusal at startup', '!!document.getElementById("login-status")?.textContent && !document.getElementById("submit-login").disabled');
  assert.equal(await browser.evaluate('window.retired && !window.cleared'), true, 'retire only the refused native sign-in');
  assert.equal(await cached(), false, 'a stale copy of the refused startup token cannot reopen history');
  await browser.navigate('about:blank');
  await browser.send('Page.removeScriptToEvaluateOnNewDocument', {identifier: startup});
  const reconnect = await script({...session, token: 'reconnect-test'});
  host.worker.offline = true;
  await browser.navigate(page, 60000);
  await until('offline before a pin refusal', "!document.getElementById('offline-banner').hidden");
  await browser.evaluate(refusePin + ';' + comeBack);
  await until('wrong pin closes saved history', 'window.retired && document.getElementById("panes").hidden');
  assert.equal(await browser.evaluate('!!window.cleared'), false);
  assert.equal(await cached(), false, 'a stale copy of the refused reconnect token cannot reopen history');
  assert.equal(await browser.evaluate("document.body.innerText.includes('Saved channel message')"), false);
  console.log('Confirmed pin refusals at startup and reconnect retired only the refused sign-in');
  await browser.navigate('about:blank');
  await browser.send('Page.removeScriptToEvaluateOnNewDocument', {identifier: reconnect});
  await script({...session, expiresAt: Date.now() - 1000});
  await browser.navigate(page, 60000);
  await until('expired saved session discarded', 'window.retired && document.getElementById("panes").hidden');
  assert.equal(await cached(), true, 'the other token on that profile was not revoked by a pin refusal');
  assert.equal(await browser.evaluate("document.body.innerText.includes('Saved channel message')"), false);
  assert.equal(await browser.evaluate(`(async () => {
    const {NoiseOffline} = await import('/client/v/$BUILD/offline.mjs');
    const {token, pin} = await window.__noiseDesktop.loadSession();
    const locked = await NoiseOffline.refusedAtStart(token, pin, 'unauthenticated');
    if (!locked?.gateError()) throw Error('No locked profile');
    locked.close();
    return !!await NoiseOffline.openCached(token, pin);
  })()`.replace('$BUILD', shell.version)), false);
  assert.deepEqual(errors, []);
  console.log('Expired and locked sessions could not reopen saved messages');
} finally {
  try { await browser?.close(); } finally {
    await host?.close();
    await rm(tmp, {recursive: true, force: true, maxRetries: 6, retryDelay: 300});
  }
}
