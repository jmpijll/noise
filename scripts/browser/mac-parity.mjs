// Page-side parity on the same local server. No native key, keychain,
// notification or update service. Keep the 15 s body timeout real.
// node scripts/browser/mac-parity.mjs [--binary path] [--only timeouts,bridges,holds]
import assert from 'node:assert/strict';
import { parseArgs } from 'node:util';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { launchBrowser } from './cdp.mjs';
import { poller, click } from './util.mjs';

const { values } = parseArgs({ options: { binary: { type: 'string' }, only: { type: 'string' } } });
const only = (values.only ?? 'timeouts,bridges,holds').split(',');
for (const name of only) assert.ok(['timeouts', 'bridges', 'holds'].includes(name), 'Unknown section ' + name);
installCleanup();
const { waitFor } = poller(100, 44000);
let page;
const read = code => page.evaluate(code);
const until = (label, expr) => waitFor(page, label, expr);
const press = selector => click(page, selector);

function fixture(mode) {
  if (location.pathname !== '/client/') return;
  window.q = selector => document.querySelector(selector);
  window.state = { unread: [], order: [], delay: mode === 'saved' ? 'whoami' : null };
  const reportUnread = value => state.unread.push(value);
  if (mode === 'mac') {
    window.noiseMac = {
      features: ['servers', 'noiseId', 'updateHint', 'voiceKey'],
      async request(method, value) {
        if (method === 'reportUnread') reportUnread(value);
        if (method === 'signedIn' || method === 'sessionExpired') state.order.push(method);
        if (method === 'voiceKey') state.order.push(value.ptt ? 'press' : 'release');
        if (method === 'servers') return [];
        if (method === 'getHotkey') return { key: '', modifiers: [], global: false };
        if (method === 'notificationState') return { enabled: false, offered: true };
        if (method === 'checkUpdate' || method === 'updateHint') return null;
        return true;
      },
    };
    window.__noiseDesktop = {
      async loadSession() { return null; },
      async clearSession() { state.order.push('clearSession'); return true; },
      async saveSession(session) {
        const ok = session.token && session.pin?.length === 64 && Number.isSafeInteger(session.memberId) &&
          session.expiresAt > Date.now() && session.expiresAt <= Date.now() + 7 * 86400000 + 1000;
        state.order.push(ok ? 'saved' : 'invalid');
        return true;
      },
      async getIdentityStatus() { return { available: true, bound: false, origin: location.origin }; },
      async signIdentityBind(opts) {
        state.deferred = opts.deferCommit === true;
        throw Error('Cancelled');
      },
      async signDmRoute() { throw Error('Cancelled'); },
      async commitIdentityBinding() { throw Error('Unexpected commit'); },
      async clearIdentityBinding() { return true; },
    };
  }
  if (mode === 'windows') window.__noiseDesktop = {
    reportUnread, getState: async () => ({ servers: [], openServers: [], prefs: {} }),
    loadSession: async () => null,
    async saveSession(session) { state.saved = session; return true; },
    async discardExpiredSession(token) {
      state.order.push(token && token === state.saved?.token ? 'discard' : 'wrong token');
      return true;
    },
    async clearSession() { state.order.push('clear'); return true; },
    reportGameOverlay() {}, voiceKey() {}, nativeWatchCodecs: async () => [],
  };
  const original = window.fetch;
  window.fetch = async (url, init) => {
    if (url === '/api/v1/request' && typeof init?.body === 'string') {
      const { request } = JSON.parse(init.body);
      const op = request?.command?.op;
      if (state.lock && op === 'list_channels') return Response.json({ ok: false, error: 'unauthenticated' });
      if (op && state.delay === op) {
        state.delay = null;
        if (!state.stallBody) throw new DOMException('Deadline reached', 'TimeoutError');
        state.started = performance.now();
        return new Response(new ReadableStream({ start(c) {
          init.signal.addEventListener('abort', () => {
            state.duration = performance.now() - state.started;
            c.error(new DOMException('Body aborted', 'AbortError'));
          }, { once: true });
        } }));
      }
    }
    return original(url, init);
  };
}

async function start(mode, width = 1100, height = 800) {
  page = await launchBrowser({ label: 'mac-page', headless: true, disableGpu: true, startupTimeoutMs: 55000 });
  await page.send('Emulation.setFocusEmulationEnabled', { enabled: true });
  await page.send('Emulation.setDeviceMetricsOverride', { width, height, mobile: false, deviceScaleFactor: 1 });
  await page.send('Page.addScriptToEvaluateOnNewDocument', { source: '(' + fixture + ')(' + JSON.stringify(mode) + ')' });
  await page.navigate(mode === 'saved' ? h.signInUrl() : h.origin + '/client/');
  await until('login', "!!window.state && !!q('#login') && !q('#submit-login').disabled");
}
async function stop() {
  const b = page;
  page = null;
  assert.ok((await b.close()).profileRemoved);
  assert.deepEqual(b.pageErrors, []);
}
async function login() {
  await read(`q('#username').value = 'jamie'; q('#password').value = ${JSON.stringify(h.password)}; q('#login').requestSubmit()`);
}
const connected = "!!q('#feed .post') && !q('#panes').hidden";
const h = await startDevUi({ port: 0, seed: 'demo', sessionFile: false, binary: values.binary || process.env.NOISE_TEST_SERVER_BINARY, log: () => {} });

async function timeouts() {
  await start('browser');
  await read("state.delay = 'sign_in'; state.stallBody = true");
  await login();
  await until('body timeout', "!!state.duration && !q('#submit-login').disabled");
  assert.ok(await read('state.duration >= 14900'));
  assert.match(await read("q('#login-status').textContent"), /took too long/);
  assert.equal(await read("q('#submit-login').textContent"), 'Try again');
  await press('#submit-login');
  await until('password retry', connected);
  await read("state.lock = true; dispatchEvent(new Event('noise:refresh'))");
  await until('locked', "!q('#session-banner').hidden");
  await press('#session-signin');
  await until('reauth', "q('#reauth').open");
  await read(`state.lock = false; state.stallBody = false; state.delay = 'sign_in';
    q('#reauth-password').value = ${JSON.stringify(h.password)}; q('#reauth-form').requestSubmit()`);
  await until('reauth retry', "q('#reauth-status').textContent.includes('took too long') && q('#reauth-submit').textContent === 'Try again'");
  await press('#reauth-submit');
  await until('signed back in', connected + " && !q('#reauth').open && !q('#message').disabled");
  await stop();
  await start('saved');
  await until('saved login retry', "q('#saved-retry').checkVisibility() && q('#login-status').textContent.includes('took too long')");
  await press('#saved-retry');
  await until('rechecked original session', connected);
  await stop();
  console.log('PASS 15 second response body deadline, manual, locked and saved login retries');
}

async function bridges() {
  const reports = [];
  for (const mode of ['windows', 'mac']) {
    await start(mode);
    await login();
    await until(mode + ' session', connected);
    await until('unread DMs and mentions', 'state.unread.at(-1)?.dms === 1 && state.unread.at(-1)?.mentions === 2');
    // Read the synchronous bridge report in the same task as the event.
    // A real server refresh may publish another unread count at any time.
    const [seeded, injected] = await read(`(() => {
      const current = state.unread.at(-1);
      dispatchEvent(new CustomEvent('noise:unread', { detail: { dms: 3, mentions: 5, unread: true } }));
      return [current, state.unread.at(-1)];
    })()`);
    reports.push(seeded);
    assert.deepEqual(injected, { dms: 3, mentions: 5, unread: true });
    if (mode === 'mac') {
      await until('signed in report', "state.order.includes('signedIn')");
      assert.deepEqual(await read('state.order'), ['saved', 'signedIn']);
      await press('#open-settings');
      await press('[data-page="profile"]');
      await until('identity link', "!!q('#noise-id-card button') && q('#noise-id-card').checkVisibility()");
      assert.doesNotMatch(await read("q('#noise-id-card').innerText"), /Windows|PC|Back up|Restore/);
      await press('#noise-id-card button');
      await until('deferred link', 'state.deferred === true');
      await press('[data-page="media"]');
      await press('#more-voice');
      await press('[aria-controls="sd-sa"]');
      await until('Mac source audio help', "q('#sd-sa').checkVisibility()");
      assert.match(await read("q('#sd-sa').textContent"), /windows and games.*Screens start without audio/);
    } else {
      await read("state.lock = true; dispatchEvent(new Event('noise:refresh'))");
      await until('Windows session locked', "!q('#session-banner').hidden");
      assert.deepEqual(await read('state.order'), ['discard']);
    }
    await stop();
  }
  assert.deepEqual(reports[0], { dms: 1, mentions: 2, unread: true });
  assert.deepEqual(reports[0], reports[1]);
  console.log('PASS matching Windows and Mac unread reports', reports[0], 'and saved Mac account before signing');
}

async function holds() {
  for (const end of ['sessionExpired', 'clearSession']) {
    await start('mac');
    await login();
    await until('Mac session', connected + " && state.order.includes('signedIn')");
    await read(`window.key = type => document.body.dispatchEvent(new KeyboardEvent(type, {
      key: 'v', code: 'KeyV', bubbles: true, cancelable: true
    }));
    document.body.dataset.voiceElsewhere = 'true';
    state.order.length = 0;
    key('keydown')`);
    if (end === 'sessionExpired') {
      await read("delete document.body.dataset.voiceElsewhere; state.lock = true; dispatchEvent(new Event('noise:refresh'))");
      await until('session locked', "!q('#session-banner').hidden");
    } else {
      assert.deepEqual(await read("dispatchEvent(new Event('pagehide')); state.order"), ['press', 'release']);
      await read("key('keyup'); dispatchEvent(new Event('pageshow')); state.order.length = 0; key('keydown'); q('#logout').click()");
      await until('signed out', "q('#panes').hidden");
    }
    assert.deepEqual(await read("key('keyup'); state.order"), ['press', 'release', end]);
    await stop();
  }
  console.log('PASS cross-server talk released once before lock, sign-out and on pagehide');
}

try {
  if (only.includes('timeouts')) await timeouts();
  if (only.includes('bridges')) await bridges();
  if (only.includes('holds')) await holds();
} finally {
  try { if (page) await stop(); } finally { await h.close(); }
}
