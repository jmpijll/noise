// Test hooks stay test-only (work package 4). A page that sets
// `window.__noiseTest = { periodicRefresh: false }` before it loads still gets
// the 20 s full refresh from a production host's embedded client; only a host
// started with NOISE_WEB_TEST_HOOKS=1 (as test-web-rooms does) turns it off.
// Both hosts run the same binary, by default the release build:
//
//   cargo build --release --locked --bin noise-server
//   node scripts/browser/test-hooks.mjs [--binary path]
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const binaryArg = process.argv.indexOf('--binary');
const binary = binaryArg > 0 ? process.argv[binaryArg + 1]
  : path.join(ROOT, 'target', 'release', 'noise-server' + (process.platform === 'win32' ? '.exe' : ''));
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const MARK = `document.querySelector('meta[name="noise-test-hooks"][content="on"]')`;
// Set before any page script runs, as the harnesses do. Counts the full
// refresh's member directory reads (the heartbeat alone sends none).
const PRELOAD = `window.__noiseTest = { periodicRefresh: false };
window.__directoryReads = 0;
const fetched = window.fetch;
window.fetch = function (resource, init) {
  if (typeof init?.body === 'string' && init.body.includes('"op":"list_members"')) window.__directoryReads++;
  return fetched.apply(this, arguments);
};`;

async function until(label, fn, ms = 20000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    try { if (await fn()) return; } catch {}
    await wait(150);
  }
  throw Error('Timed out waiting for ' + label);
}

installCleanup();
const hosts = [];
const browsers = [];
let failed = 0;
const check = (name, ok, detail = '') => {
  console.log((ok ? 'ok   ' : 'FAIL ') + name + (detail ? ' (' + detail + ')' : ''));
  if (!ok) failed++;
};

// One host and one page; returns what the page did over one timer period.
async function observe(testHooks) {
  const h = await startDevUi({ port: 0, seed: 'empty', voice: false, sessionFile: false, binary, testHooks, log: () => {} });
  hosts.push(h);
  const b = await launchBrowser({ label: 'test-hooks-' + (testHooks ? 'on' : 'off'), disableGpu: true });
  browsers.push(b);
  // The host's own embedded page, not the dev-ui proxy's copy from src.
  const base = h.hostBase;
  await b.navigate(base + '/health');
  const { token } = h.members.jamie;
  await b.evaluate(`localStorage.setItem('noise.web.guest.v1', ${JSON.stringify(JSON.stringify({ token, pin: h.pin, digest: 'test-hooks' }))});
    sessionStorage.setItem('noise.web.session.v1', ${JSON.stringify(JSON.stringify({ token, pin: h.pin }))}); void 0`);
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: PRELOAD });
  const loaded = Date.now();
  await b.navigate(base + '/client/');
  await until('signed in', () => b.evaluate("!document.querySelector('#panes').hidden"));
  // Let the first load's refreshes settle, then watch past the 20 s tick.
  await wait(Math.max(0, loaded + 6000 - Date.now()));
  const before = await b.evaluate('window.__directoryReads');
  await wait(Math.max(0, loaded + 24000 - Date.now()));
  return {
    switchSet: await b.evaluate('window.__noiseTest?.periodicRefresh === false'),
    marked: await b.evaluate('!!' + MARK),
    ticks: (await b.evaluate('window.__directoryReads')) - before,
  };
}

try {
  console.log('binary: ' + path.relative(ROOT, path.resolve(binary)));
  // Each host is reported on its own, so one that fails to start does not hide the other.
  const [production, test] = await Promise.allSettled([observe(false), observe(true)]);
  if (production.status === 'rejected') check('production host', false, production.reason.message);
  else {
    const p = production.value;
    check('the production page set the switch before loading', p.switchSet);
    check('the production host serves its page without the test-hooks mark', !p.marked);
    check('the production page ignores the switch: the 20 s full refresh runs', p.ticks >= 1, p.ticks + ' directory reads');
  }
  if (test.status === 'rejected') check('test-hooks host', false, test.reason.message);
  else {
    const t = test.value;
    check('the test page set the switch before loading', t.switchSet);
    check('a host with NOISE_WEB_TEST_HOOKS=1 serves the mark', t.marked);
    check('that page honours the switch: no full refresh in 18 s', t.ticks === 0, t.ticks + ' directory reads');
  }
} catch (e) {
  check('run', false, e.message);
} finally {
  await Promise.all(browsers.map((b) => b.close().catch(() => {})));
  await Promise.all(hosts.map((h) => h.close().catch(() => {})));
}
console.log(failed ? failed + ' failed' : 'all passed');
process.exitCode = failed ? 1 : 0;
