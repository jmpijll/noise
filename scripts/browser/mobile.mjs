// Phone and web app check (UX work package 13): Chromium's mobile emulation
// (390 × 844 touch, also turned sideways and zoomed) against the dev-ui
// harness, with the voice members live and the service worker on. Each
// section opens its own headless browser, so one can fail without hiding
// the others (--keep-going runs them all and reports every failure).
//
//   - Web app: manifest and icons, installable, the worker controlling
//     /client/; Cache Storage holds Noise's shell and nothing else of
//     Noise's (owner decision 11), while another app's cache on the origin
//     survives install, activation, updates, sign-out and a session lock;
//     `/client/?` is refused as the host refuses it.
//   - Drawers and 44 px targets; the call pill, the header chip on a shorter
//     visual viewport (also zoomed in), + unfolding the composer's chips.
//   - The call screen: controls 52 × 48 at thumb height, the stream 16:9 on
//     top; two streams each with their own buttons in portrait, one filling
//     the screen sideways with a switch; each stream's own game volume; the
//     volume panel inside the screen; the media session; the viewer bar.
//   - Watch from a chat: Stop watching, or the stream ending, returns there
//     (phone and desktop).
//   - Updates: two tabs, two builds: a tab keeps its build until it reloads.
//   - Losing the shell: a release deployed while an evicted shell is stored
//     again (at several points of the load), an old tab's files lost after a
//     newer build took over (one file, the whole cache, with the worker
//     restarted), and offline after a loss: never two builds in one page,
//     never a page without a way out (the page's inline Reload notice, or
//     the worker's offline page).
//   - The installed app offline: the manifest Chrome reads from the shell,
//     its icons at the build's address (PNGs, from the cache), installable;
//     against dev-ui and against the real host (behind a switchable TCP
//     relay), whose manifest bytes dev-ui's rewrite matches.
//   - Retiring the worker (dev-ui without --sw, Noise for Windows) takes
//     effect on the first load, without loops.
//   - Desktop sizes (1440 × 900, 820 × 560) show none of the phone parts.
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/mobile.mjs [--binary path] [--keep-going] [--only name,name] [--deploy-at 8,8r]
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import net from 'node:net';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, startVoiceBot, installCleanup, assetMap, rewriteManifest, confirmBotShare } from '../dev-ui.mjs';
import { q, poller, click, wait } from './util.mjs';

const arg = (name) => { const i = process.argv.indexOf(name); return i > 0 ? process.argv[i + 1] : undefined; };
const keepGoing = process.argv.includes('--keep-going');
const only = arg('--only')?.split(',');

const { until, waitFor } = poller(150);
const visible = (b, sel) => b.evaluate(`!!${q(sel)}?.checkVisibility()`);
const rect = (b, sel) => b.evaluate(`(() => { const r = ${q(sel)}?.getBoundingClientRect(); return r && { top: r.top, bottom: r.bottom, left: r.left, right: r.right, width: r.width, height: r.height }; })()`);
// `screen` ([width, height], the whole screen) when the page sees less of it
// (the on-screen keyboard open); it also gives the orientation.
async function device(b, width, height, mobile, screen = [width, height]) {
  const sideways = screen[0] > screen[1];
  await b.send('Emulation.setDeviceMetricsOverride', {
    width, height, deviceScaleFactor: mobile ? 3 : 1, mobile, screenWidth: screen[0], screenHeight: screen[1],
    screenOrientation: { type: sideways ? 'landscapePrimary' : 'portraitPrimary', angle: sideways ? 90 : 0 },
  });
  await b.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
  await waitFor(b, `${width} × ${height}`, `location.protocol === 'about:' || (innerWidth === ${width} && innerHeight === ${height})`);
}
// Visible interactive elements under `roots` smaller than 44 × 44 (own box
// or the --tap ::after hit box around it), as app-shell.mjs measures them.
const tinyTargets = (b, roots) => b.evaluate(`[...document.querySelectorAll(${JSON.stringify(roots)})].flatMap(root =>
  [...root.querySelectorAll('button, a[href], input, select, textarea, summary, [role="button"], [role="menuitem"], [tabindex]:not([tabindex="-1"])')])
  .filter(el => el.checkVisibility() && !el.closest('[inert]'))
  .map(el => {
    const r = el.getBoundingClientRect();
    const hit = getComputedStyle(el, '::after');
    const pad = hit.content !== 'none' && hit.position === 'absolute' ? { w: parseFloat(hit.width) || 0, h: parseFloat(hit.height) || 0 } : { w: 0, h: 0 };
    return { el, w: Math.max(r.width, pad.w), h: Math.max(r.height, pad.h) };
  })
  .filter(({ w, h }) => w < 43.5 || h < 43.5)
  .map(({ el, w, h }) => (el.id || el.getAttribute('aria-label') || el.textContent.trim().slice(0, 24) || el.className || el.tagName) + ' ' + Math.round(w) + 'x' + Math.round(h))`);

// ------------------------------------------------------ Cache Storage
// As the page sees it: { cache name: [path + query] }, the query's `?` kept.
const cacheStorage = (b) => b.evaluate(`(async () => {
  const out = {};
  for (const name of await caches.keys()) {
    const cache = await caches.open(name);
    out[name] = (await cache.keys()).map((r) => { const u = new URL(r.url); return (u.origin === location.origin ? '' : u.origin) + r.url.slice(u.origin.length); });
  }
  return out;
})()`);
// The shell the host's worker names: { version, files } from its first line.
const shellOf = (b) => b.evaluate(`fetch('/client/sw.js', { cache: 'no-store' }).then((r) => r.text()).then((t) => JSON.parse(/^self\\.NOISE_SHELL = (.*);$/m.exec(t)[1]))`);
// Offline (after the shell is stored): Chrome reads the app's manifest from
// the shell, at this build's address; every icon in it is at that address
// and loads as a PNG; the app is still installable (no installability
// errors). The install identity (id, start_url, scope) stays /client/.
async function manifestFromShell(b, version, label) {
  const at = `/client/v/${version}/`;
  const m = await b.send('Page.getAppManifest');
  assert.deepEqual(m.errors, [], label + ': the manifest parses');
  assert.ok(new URL(m.url).pathname.startsWith(at), label + ': the manifest at the build’s address, not ' + m.url);
  const parsed = JSON.parse(m.data);
  assert.deepEqual([parsed.id, parsed.start_url, parsed.scope], ['/client/', '/client/', '/client/'], label + ': install identity');
  const icons = await b.evaluate(`Promise.all(${JSON.stringify(parsed.icons.map((i) => i.src))}.map(async (src) => {
    const url = new URL(src, ${JSON.stringify(m.url)});
    const r = await fetch(url);
    const head = [...new Uint8Array(await r.clone().arrayBuffer()).slice(0, 8)].join();
    const bmp = await createImageBitmap(await r.blob());
    return { src, path: url.pathname, status: r.status, type: r.headers.get('content-type'), png: head === '137,80,78,71,13,10,26,10', size: bmp.width + 'x' + bmp.height };
  }))`);
  assert.equal(icons.length, 3, label + ': three icons');
  for (const i of icons) {
    assert.ok(i.src.startsWith(at), label + ': icon at the build’s address: ' + i.src);
    assert.deepEqual([i.status, i.type, i.png], [200, 'image/png', true], label + ': ' + i.src + ' loads offline as a PNG');
  }
  assert.deepEqual((await b.send('Page.getInstallabilityErrors')).installabilityErrors, [], label + ': installable');
  return icons.map((i) => i.size);
}
// The page's build, as the host named it (src/web/assets.rs BUILD_META).
const PAGE_BUILD = "document.querySelector('meta[name=\"noise-build\"]')?.content";
// The controlling worker's version and the build of this page.
const controllerVersion = (b) => b.evaluate(`new Promise((resolve) => {
  const c = navigator.serviceWorker.controller;
  if (!c) return resolve(null);
  const ch = new MessageChannel();
  ch.port1.onmessage = (e) => resolve({ version: e.data.version, page: ${PAGE_BUILD} });
  c.postMessage({ type: 'version' }, [ch.port2]);
  setTimeout(() => resolve('no answer'), 5000);
})`);
// After Reload on the update banner (window.beforeUpdate set before it):
// the reloaded page names `version`.
async function reloadedOn(b, label, version) {
  let seen = null;
  try {
    await until(label, async () => {
      if (await b.evaluate('window.beforeUpdate === true').catch(() => true)) return false;
      seen = await controllerVersion(b);
      return seen?.page === version;
    }, 90000);
  } catch (e) {
    // A null "saw" alone does not tell a page that never reloaded from one
    // without a worker: say what the tab shows.
    const state = await b.evaluate(`navigator.serviceWorker.getRegistration('/client/').then((r) => ({ reloaded: window.beforeUpdate !== true, page: ${PAGE_BUILD}, controller: navigator.serviceWorker.controller?.state ?? null, installing: r?.installing?.state ?? null, waiting: r?.waiting?.state ?? null, active: r?.active?.state ?? null, banner: document.querySelector('#update-banner')?.checkVisibility() ? document.querySelector('#update-banner').textContent.trim() : null }))`).then(JSON.stringify, (x) => 'no answer: ' + x.message);
    throw Error(e.message + ' (want ' + version + ', saw ' + JSON.stringify(seen) + '; the tab: ' + state + ')');
  }
}
// A shell file's address in a build (src/web/assets.rs BUILD_PREFIX).
const address = (version, path) => (path === '/client/' ? path : '/client/v/' + version + path);
// A shell file as this page loads it: its build's address, as resolved from
// the page's own app.mjs (so the same check runs on a page of any design).
const ownFile = (file) => `new URL(${JSON.stringify(file)}, document.querySelector('script[type=module][src$="/app.mjs"]').src.replace(/\\/client\\/app\\.mjs$/, '/')).href`;
// The dev-ui build that answered a client file for this page.
const buildSeen = (b, file = '/client/app.mjs') => b.evaluate(`fetch(${ownFile(file.slice(1))}).then((r) => r.headers.get('x-noise-dev-build'))`);
// Everything private goes through the host's one API path (src/web/config.rs
// API_PATH: messages, events, attachments, media signalling).
const PRIVATE = /^\/api\/|^\/health|^\/__dev|^blob:|^https?:|[?#]/;
const NOISE = 'noise-shell-';
// An earlier worker's page → build map: losing it must not matter.
const MAP = NOISE + 'clients';
// Another app on the same origin: its cache is not Noise's to touch.
const FOREIGN = { name: 'other-app-v1', path: '/other-app/state.json', body: '{"theirs":true}' };
const plantForeign = (b) => b.evaluate(`caches.open(${JSON.stringify(FOREIGN.name)}).then((c) => c.put(${JSON.stringify(FOREIGN.path)}, new Response(${JSON.stringify(FOREIGN.body)}))).then(() => true)`);
async function assertForeign(b, label) {
  const body = await b.evaluate(`caches.match(${JSON.stringify(FOREIGN.path)}, { cacheName: ${JSON.stringify(FOREIGN.name)} }).then((r) => r ? r.text() : null)`);
  assert.equal(body, FOREIGN.body, label + ': another app’s cache is left alone');
}
// Noise's caches: the current build's (every shell file at its build's
// address, nothing else) and builds still used by open pages (`keep`).
async function assertShellOnly(b, label, shell, keep = []) {
  const stored = await cacheStorage(b);
  const builds = Object.keys(stored).filter((n) => n.startsWith(NOISE)).sort();
  assert.deepEqual(builds, [NOISE + shell.version, ...keep.map((v) => NOISE + v)].sort(), label + ': Noise keeps the current build' + (keep.length ? ' and those still open' : ''));
  const files = new Set(shell.files.map((p) => address(shell.version, p)));
  const entries = stored[NOISE + shell.version];
  assert.deepEqual(entries.filter((p) => !files.has(p) || PRIVATE.test(p)), [], label + ': only shell files');
  assert.deepEqual(shell.files.filter((p) => PRIVATE.test(p) || !p.startsWith('/')), [], label + ': the shell names no API path');
  assert.equal(entries.length, files.size, label + ': the whole shell');
}

const FAKE_MIC = `Object.defineProperty(navigator.mediaDevices,'getUserMedia',{value:async()=>{
  const c=new AudioContext(),o=c.createOscillator(),g=c.createGain(),d=c.createMediaStreamDestination();
  g.gain.value=0;o.connect(g);g.connect(d);o.start();return d.stream;}});`;
// Records the media session the page sets (handlers the browser accepted).
const MEDIA_SESSION_PROBE = `(() => {
  const ms = navigator.mediaSession;
  if (!ms) return;
  window.__msHandlers = {};
  const real = ms.setActionHandler.bind(ms);
  ms.setActionHandler = (action, fn) => { real(action, fn); window.__msHandlers[action] = fn; };
})();`;
// Event logs the checks wait on: each sweep the worker answers (pwa.mjs
// dispatches noise:shell-swept) and each state of each worker this page's
// registrations install.
const PROBES = `window.__sweeps = [];
addEventListener('noise:shell-swept', (e) => window.__sweeps.push(e.detail));
window.__installs = [];
(() => {
  const sw = navigator.serviceWorker;
  if (!sw) return;
  const follow = (w) => { if (!w) return; window.__installs.push(w.state); w.addEventListener('statechange', () => window.__installs.push(w.state)); };
  const real = sw.register.bind(sw);
  sw.register = (...args) => real(...args).then((reg) => {
    if (!reg.__followed) { reg.__followed = true; follow(reg.installing); reg.addEventListener('updatefound', () => follow(reg.installing)); }
    return reg;
  });
})();`;
const BRIDGE = `window.__noiseDesktop = new Proxy({ platform: 'windows' }, { get: (t, k) => k in t ? t[k] : () => new Promise(() => {}) });`;
const SIGNED_IN = "!document.querySelector('#panes').hidden && document.querySelector('#feed').textContent.includes('joining after Mara')";

installCleanup();
const h = await startDevUi({
  port: 0, seed: 'demo', voice: true, serviceWorker: true, sessionFile: false,
  binary: arg('--binary'), log: () => {},
});
const browsers = new Set();
// A fresh headless browser (its own profile, so the worker installs anew).
// The host admits 16 browser media sessions, and holds those of a closed
// page until its 30 s idle timeout: the voice members use up to 7 and a
// section up to 5, so a section that calls or watches (`media`) first waits
// out the sessions of the last one that did.
let mediaFreeAt = 0;
async function open(label, { width = 390, height = 844, mobile = true, before, media = false } = {}) {
  if (media) await wait(Math.max(0, mediaFreeAt - Date.now()));
  const b = await launchBrowser({ label: 'mobile-' + label, disableGpu: true });
  b.media = media;
  browsers.add(b);
  await b.send('Page.enable');
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: FAKE_MIC + MEDIA_SESSION_PROBE + PROBES });
  // rc.11: go-live rows show only with Stream activity in chat on.
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: "try { localStorage.setItem('noise.chat.stream-activity.v1', 'on'); } catch {}" });
  await device(b, width, height, mobile);
  // Something stored on the origin before Noise's worker exists.
  if (before) {
    await b.navigate(h.origin + '/health');
    await before(b);
  }
  await b.navigate(h.signInUrl('jamie'), 30000);
  await waitFor(b, 'signed in', SIGNED_IN, 30000);
  return b;
}
// Unloading first hangs up the page's media connections (pagehide).
async function closeBrowser(b) {
  browsers.delete(b);
  await b.navigate('about:blank', 5000).catch(() => {});
  await b.close().catch(() => {});
  if (b.media) mediaFreeAt = Date.now() + 32000;
}
// Main-frame navigations of a page, counted from the protocol's events.
function countNavigations(b) {
  const counter = { n: 0 };
  b.ws.addEventListener('message', (event) => {
    let msg;
    try { msg = JSON.parse(typeof event.data === 'string' ? event.data : Buffer.from(event.data).toString('utf8')); } catch { return; }
    if (msg.method === 'Page.frameNavigated' && msg.sessionId === b.sessionId && !msg.params.frame.parentId) counter.n++;
  });
  return counter;
}
// The document this page shows came from the network, not a worker.
const fromNetwork = "!navigator.serviceWorker.controller && performance.getEntriesByType('navigation')[0]?.workerStart === 0";
// No Noise worker (scope /client/) and no Noise cache; other apps' stay.
const noWorker = "navigator.serviceWorker.getRegistrations().then(async (r) => !r.some((x) => new URL(x.scope).pathname === '/client/') && !(await caches.keys()).some((n) => n.startsWith('noise-shell-')))";
// Another app's service worker on the origin (dev-ui serves its script).
const OTHER_SCOPE = '/__dev/other/';
// Registered from that app's own page (/health's CSP allows no worker).
const plantOtherWorker = async (b) => {
  await b.navigate(h.origin + OTHER_SCOPE);
  return b.evaluate(`navigator.serviceWorker.register('${OTHER_SCOPE}sw.js', { scope: '${OTHER_SCOPE}' })
  .then((r) => new Promise((resolve) => { const w = r.installing || r.waiting || r.active; if (w.state === 'activated') resolve(true); else w.addEventListener('statechange', () => w.state === 'activated' && resolve(true)); }))`);
};
const otherWorkerKept = (b) => b.evaluate(`navigator.serviceWorker.getRegistrations().then((r) => r.some((x) => new URL(x.scope).pathname === '${OTHER_SCOPE}' && x.active))`);
// A real tap (touch input, so the page has user activation: fullscreen).
async function tapEl(b, expr) {
  const r = await b.evaluate(`(() => { const r = (${expr})?.getBoundingClientRect(); return r && { left: r.left, top: r.top, width: r.width, height: r.height }; })()`);
  if (!r) throw Error('missing ' + expr);
  const point = { x: r.left + r.width / 2, y: r.top + r.height / 2 };
  await b.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [point] });
  await b.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
}
const tap = (b, sel) => tapEl(b, q(sel));
// Signs in again after a sign-out or lock (the link's session is gone).
async function passwordSignIn(b) {
  await waitFor(b, 'sign-in screen or the locked banner', `${q('#login')}.checkVisibility() || ${q('#session-signin')}.checkVisibility()`);
  if (await visible(b, '#session-signin')) {
    await click(b, '#session-signin');
    await click(b, '#reauth-switch');
  }
  // The form is up before the page has finished reading its old session; a
  // submit in that moment is ignored, as a press on the disabled button is.
  await waitFor(b, 'sign-in screen ready', `${q('#login')}.checkVisibility() && !!${q('#login')}.onsubmit && !${q('#submit-login')}.disabled`);
  await b.evaluate(`${q('#username')}.value = 'jamie'; ${q('#password')}.value = ${JSON.stringify(h.password)}; ${q('#login')}.requestSubmit()`);
  await waitFor(b, 'signed in again', SIGNED_IN, 30000);
}
// A step that opens media connections (joining, watching). The test host
// admits 16 browser media sessions and frees a hung-up one only after its
// idle timeout, while the voice members hang up and connect again as people
// come and go: when the page says the host is at that limit (the product's
// answer), the step waits and is taken again, up to six times. So does a
// connection whose ICE gathering ran past its 8 s (the page says "Media
// network discovery timed out."; a loaded test machine), noted the same way.
const BUSY = "[...document.querySelectorAll('.media-notice')].some((n) => n.textContent.includes('media connection limit') || n.textContent.includes('Media network discovery timed out'))";
async function mediaStep(b, label, act, cond, ms = 40000) {
  for (let attempt = 1; ; attempt++) {
    await b.evaluate("document.querySelectorAll('.media-notice').forEach((n) => { n.textContent = ''; })");
    await act();
    let busy = false;
    await until(label, async () => (await b.evaluate(cond)) || (busy = await b.evaluate(BUSY)), ms);
    if (!busy) return;
    const why = await b.evaluate("[...document.querySelectorAll('.media-notice')].map((n) => n.textContent).join(' ').includes('discovery') ? 'media network discovery timed out' : 'the host was at its media connection limit'");
    if (attempt === 6) throw Error(label + ': ' + why + ', six times');
    console.log(`      note: ${label}: ${why}, trying again`);
    await wait(why.includes('connection limit') ? 32000 : 6000);
  }
}
// Joining asks once on a fresh device (W238); later joins connect at once.
const joinLounge = (b) => mediaStep(b, 'in the call', async () => {
  await click(b, `#voice-room-${h.channels.lounge} [data-action=join-voice]`);
  const confirm = "document.querySelector('.join-prompt [data-action=confirm-voice]')";
  await until('the join prompt or call', () => b.evaluate(`!!${confirm} || document.body.dataset.call === 'on'`), 10000);
  await b.evaluate(`${confirm}?.click()`);
}, "document.body.dataset.call === 'on'", 30000);
const OFFER = '.voice-stage .share-offer [data-action=watch-stream]';
// A named stream's Watch on the room's stage (another may be offered too).
const offerOf = (name) => `[...document.querySelectorAll('.voice-stage .share-offer')].find((o) => o.textContent.includes(${JSON.stringify(name)}))?.querySelector('[data-action=watch-stream]')`;
// Pressing it, each try from where it is offered: a watch the busy host
// refused leaves a tile with no picture, which is stopped so the room
// offers that stream again.
const watchNamed = (b, name) => async () => {
  await b.evaluate("[...document.querySelectorAll('#room-media .media-tile')].filter((f) => !(f.querySelector('video')?.videoWidth > 0)).forEach((f) => f.querySelector('.stream-stop')?.click())");
  await waitFor(b, name + '’s Watch offered', `!!(${offerOf(name)})?.checkVisibility()`, 40000);
  // The roster can redraw between a settled hit test and pointer release.
  // Stop pressing as soon as the click creates a tile or reports a refusal.
  await until(name + '’s Watch accepted', async () => {
    const accepted = `!!(${tileOf(name)}) || ${BUSY}`;
    if (await b.evaluate(accepted)) return true;
    if (await b.evaluate(`!!(${offerOf(name)})?.checkVisibility()`)) {
      await press(b, { expr: offerOf(name) }, name + '’s Watch');
    }
    return b.evaluate(accepted);
  }, 40000);
};
const openGeneral = async (b) => {
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  await waitFor(b, '#general', `document.body.dataset.channelKind === 'text' && ${q('#channel-name')}.textContent === 'general'`);
};
// Each visible stream tile (on screen: upright with two streams the pager
// shows one page) with its visible buttons, in page coordinates.
const tileLayout = (b) => b.evaluate(`[...document.querySelectorAll('#room-media .media-tile')].filter((f) => { const r = f.getBoundingClientRect(); return f.checkVisibility() && r.right > 1 && r.left < innerWidth - 1; }).map((f) => {
  const box = (el) => { const r = el.getBoundingClientRect(); return { left: r.left, top: r.top, right: r.right, bottom: r.bottom }; };
  return { name: f.querySelector('.stream-stop').getAttribute('aria-label'), tile: box(f),
    buttons: [...f.querySelectorAll('.stream-picture button')].filter((x) => x.checkVisibility()).map((x) => ({ label: x.getAttribute('aria-label'), chip: x.classList.contains('spec-pill'), ...box(x) })) };
})`);
// Upright with two streams: the pager on page `i` (its scroll, as a swipe
// leaves it), once the app has laid out at the window's width (it follows
// the visual viewport a frame after a resize).
const PAGER_BOX = "document.querySelector('#room-media .voice-stage:not([hidden]) .media-tiles')";
async function showPage(b, i) {
  await b.evaluate(`(() => { const box = ${PAGER_BOX}; box.scrollTo({ left: ${i} * box.clientWidth, behavior: 'instant' }); })()`);
  try {
    await waitFor(b, 'the pager on page ' + (i + 1), `${PAGER_BOX}?.dataset.page === '${i}' && parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--app-w')) === innerWidth && ${PAGER_BOX}.getBoundingClientRect().width > innerWidth - 4 && Math.abs(${PAGER_BOX}.scrollLeft - ${i} * ${PAGER_BOX}.clientWidth) < 1 && document.body.dataset.streamPager === 'true'`);
  } catch (e) {
    throw Error(e.message + ' ' + await b.evaluate(`JSON.stringify({ page: ${PAGER_BOX}?.dataset.page, box: ${PAGER_BOX}?.getBoundingClientRect().width, client: ${PAGER_BOX}?.clientWidth, left: ${PAGER_BOX}?.scrollLeft, inner: innerWidth, appW: getComputedStyle(document.documentElement).getPropertyValue('--app-w'), pager: document.body.dataset.streamPager || null })`));
  }
}
const overlap = (a, b) => Math.max(0, Math.min(a.right, b.right) - Math.max(a.left, b.left)) * Math.max(0, Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top));
function assertOwnButtons(layout, view, label) {
  const all = layout.flatMap((t) => t.buttons);
  for (const t of layout) {
    assert.ok(t.buttons.length >= 3, label + ': ' + t.name + ' has its buttons');
    for (const x of t.buttons) {
      // The quality chip is a 44 px target whose glass sits 8 px down
      // (WP7: the target overhangs the picture's top by 2 px).
      assert.ok(x.left >= t.tile.left - 1 && x.right <= t.tile.right + 1 && x.top >= t.tile.top - (x.chip ? 2.5 : 1) && x.bottom <= t.tile.bottom + 1, label + ': ' + x.label + ' inside its tile');
      assert.ok(x.left >= -1 && x.top >= -1 && x.right <= view.width + 1 && x.bottom <= view.height + 1, label + ': ' + x.label + ' on screen');
    }
  }
  for (let i = 0; i < all.length; i++)
    for (let j = i + 1; j < all.length; j++)
      assert.equal(overlap(all[i], all[j]), 0, label + ': ' + all[i].label + ' and ' + all[j].label + ' overlap');
}
// The layout once it settles (a turned phone lays out again): the last
// failure if it never does.
async function ownButtons(b, view, label) {
  let error;
  for (const end = Date.now() + 5000; Date.now() < end; await wait(200)) {
    const layout = await tileLayout(b);
    try { assertOwnButtons(layout, view, label); return layout; } catch (e) { error = e; }
  }
  throw error;
}
// An element inside the part of the page on screen (the visual viewport).
const insideJs = (sel) => `(() => {
  const r = ${q(sel)}.getBoundingClientRect(), v = visualViewport;
  return r.left >= v.offsetLeft - 1 && r.top >= v.offsetTop - 1 && r.right <= v.offsetLeft + v.width + 1 && r.bottom <= v.offsetTop + v.height + 1;
})()`;
const inViewport = (b, sel) => b.evaluate(insideJs(sel));
// A stream's volume: WP7's slider in its picture, shown by the picture's
// volume button (merge ruling: no separate popover).
const VOL = '#room-media .media-tile.show-volume .stream-volume';
const closeVolume = (b) => b.evaluate("document.querySelectorAll('#room-media .media-tile.show-volume .stream-vol-btn').forEach((x) => x.click())");
const setStreamVolume = (b, value) => b.evaluate(`(() => { const r = ${q(VOL + ' input[type=range]')}; r.value = ${JSON.stringify(String(value))}; r.dispatchEvent(new Event('input', { bubbles: true })); })()`);
// Which stream's game audio plays, at what level (a failure names the state).
const gameState = (b) => b.evaluate(`JSON.stringify({
  audio: [...document.querySelectorAll('audio[data-source=game]')].map((a) => Math.round(a.volume * 100) + (a.srcObject ? '' : ' (no track yet)')),
  listen: [...document.querySelectorAll('#room-media .stream-speaker')].map((x) => x.getAttribute('aria-pressed')),
  panel: !!${q(VOL)}?.checkVisibility(),
  notice: document.querySelector('.media-notice')?.textContent,
})`);
// Listen to a stream's game audio from its volume panel (opened from
// `speaker` if it closed): the one game audio at `level` %. A listen the
// test host refuses at its media session limit is taken again (mediaStep).
async function listenAt(b, label, speaker, level) {
  try {
    await mediaStep(b, label, async () => {
      if (!(await b.evaluate(`!!${q(VOL)}?.checkVisibility()`))) await click(b, speaker);
      // Moving WP7's slider already plays the stream's game audio.
      if (await b.evaluate(`${q(VOL + ' .stream-speaker')}?.getAttribute('aria-pressed') !== 'true'`)) await click(b, VOL + ' .stream-speaker');
    }, `(() => { const a = [...document.querySelectorAll('audio[data-source=game]')]; return a.length === 1 && Math.round(a[0].volume * 100) === ${level}; })()`, 20000);
  } catch (e) {
    throw Error(e.message + ' ' + await gameState(b));
  }
}
const voiceVolumes = (b) => b.evaluate("[...document.querySelectorAll('audio')].filter((a) => a.dataset.source !== 'game').map((a) => a.volume)");

let theo = null, theoRoom = null; // a second streamer, started for the sections that need one
async function theoLive(room = h.channels.lounge) {
  if (theo && theoRoom !== room) await theoGone();
  if (!theo) {
    theo = await startVoiceBot(h, 'theo', { room });
    theoRoom = room;
  }
  if (await theo.evaluate(`!!${q('#voice-room-' + theoRoom + ' [data-action=share-screen]')}?.title.includes('Sharing picture')`)) return;
  try {
    await theoShare(true);
  } catch (e) {
    // Still refused after a minute (his earlier share's sessions held on
    // the host): Theo leaves, and once the host has freed his sessions he
    // comes back and shares again, once.
    if (!/^Theo live:/.test(e.message)) throw e;
    console.log('      note: Theo live: refused for a minute, Theo starts again');
    await theoGone();
    await wait(Math.max(0, mediaFreeAt - Date.now()));
    theo = await startVoiceBot(h, 'theo', { room });
    theoRoom = room;
    await theoShare(true);
  }
}
// After the last section that needs him: leave voice cleanly so the host
// releases his voice lease before he joins another room, then close.
async function theoGone() {
  if (!theo) return;
  const bot = theo;
  const room = theoRoom;
  theo = null;
  theoRoom = null;
  h.bots.splice(h.bots.indexOf(bot), 1);
  await bot.evaluate("document.querySelector('.dock-leave, [data-action=dock-leave], [data-action=leave-voice]')?.click()").catch(() => {});
  if (room != null) {
    await until('Theo left voice', async () => {
      const p = await h.api('theo', 'presence', { channel: room }).catch(() => null);
      return !p?.voice_members?.includes(h.members.theo.member_id);
    }, 10000).catch(() => {});
  }
  await bot.navigate('about:blank', 5000).catch(() => {});
  await bot.close().catch(() => {});
  mediaFreeAt = Date.now() + 32000;
}
// Theo starts or stops sharing with his room's share button.
// Theo starts or stops sharing. A share the busy test host refuses at its
// media session limit (server_busy), or whose ICE gathering timed out, is
// tried again after a pause, for up to a minute.
async function theoShare(on) {
  const room = `#voice-room-${theoRoom}`;
  const refused = `${q(room)}?.textContent.includes('server_busy') || ${BUSY}`;
  for (let attempt = 1; ; attempt++) {
    await until('Theo’s share button', () => theo.evaluate(`!!${q(room + ' [data-action=share-screen]')} && !${q(room + ' [data-action=share-screen]')}.disabled`));
    await theo.evaluate(`${q(room + ' [data-action=share-screen]')}.click(); document.querySelector('.sharing-menu:popover-open .danger')?.click()`);
    // Starting opens WP8's share sheet once the source is picked: confirm it.
    if (on) await confirmBotShare(theo);
    let busy = false;
    try {
      await until('Theo ' + (on ? 'live' : 'off'), async () => (await theo.evaluate(`${on ? '' : '!'}${q(room + ' [data-action=share-screen]')}?.title.includes('Sharing picture')`)) || (on && (busy = await theo.evaluate(refused))), 30000);
    } catch (e) {
      throw Error(e.message + ' ' + await theo.evaluate(`JSON.stringify({ room: ${q(room)}?.textContent.slice(0, 300), notice: [...document.querySelectorAll('.media-notice')].map((n) => n.textContent) })`));
    }
    if (!busy) return;
    const why = await theo.evaluate(`[...document.querySelectorAll('.media-notice')].map((n) => n.textContent).join(' ').includes('discovery') ? 'media network discovery timed out' : 'the host was at its media connection limit'`);
    // Up to a minute: the host frees a hung-up session after its idle timeout (about 30 s).
    if (attempt === 10) throw Error('Theo live: ' + why + ', ten times ' + await theo.evaluate(`JSON.stringify({ room: ${q(room)}?.textContent.slice(0, 200), notice: [...document.querySelectorAll('.media-notice')].map((n) => n.textContent) })`));
    console.log('      note: Theo live: ' + why + ', trying again');
    await wait(why.includes('connection limit') ? 32000 : 6000);
  }
}

// What a failed section's page showed, for the log.
const snapshot = (b) => b.evaluate(`JSON.stringify({
  url: location.pathname, layout: document.body.dataset.layout, call: document.body.dataset.call, kind: document.body.dataset.channelKind,
  notice: document.querySelector('.media-notice')?.textContent,
  videos: [...document.querySelectorAll('#room-media video')].map((v) => v.videoWidth + 'x' + v.videoHeight + ' ' + (v.getVideoPlaybackQuality?.().totalVideoFrames ?? '')),
  tiles: [...document.querySelectorAll('#room-media .media-tile')].map((f) => f.querySelector('.stream-stop')?.getAttribute('aria-label')),
})`).then((text) => text + ' pageErrors=' + JSON.stringify(b.pageErrors.slice(-3)));

// ------------------------------------------------------------- sections
const SECTIONS = [];
const section = (name, run) => SECTIONS.push({ name, run });

section('web-app', async () => {
  const b = await open('web-app', { before: plantForeign });
  assert.equal(await b.evaluate('document.body.dataset.layout'), 'phone');
  assert.equal(await b.evaluate("matchMedia('(pointer: coarse)').matches"), true, 'touch emulation');
  const manifest = await b.send('Page.getAppManifest');
  assert.deepEqual(manifest.errors, [], 'manifest parses');
  const parsed = JSON.parse(manifest.data);
  assert.equal(parsed.display, 'standalone');
  assert.equal(parsed.start_url, '/client/');
  assert.equal(parsed.scope, '/client/');
  assert.match(parsed.theme_color, /^#[0-9a-f]{6}$/);
  assert.match(parsed.background_color, /^#[0-9a-f]{6}$/);
  const icons = await b.evaluate(`Promise.all(${JSON.stringify(parsed.icons)}.map(async (i) => {
    const r = await fetch(i.src, { cache: 'no-store' });
    const bmp = await createImageBitmap(await r.blob());
    return { src: i.src, purpose: i.purpose || 'any', sizes: i.sizes, type: r.headers.get('content-type'), real: bmp.width + 'x' + bmp.height };
  }))`);
  for (const i of icons) {
    assert.equal(i.type, 'image/png', i.src);
    assert.equal(i.real, i.sizes, i.src + ' is the size it declares');
  }
  assert.deepEqual(icons.map((i) => i.sizes + ' ' + i.purpose).sort(), ['192x192 any', '512x512 any', '512x512 maskable']);
  const head = await b.evaluate(`({
    touchIcon: ${q('link[rel=apple-touch-icon]')}?.href,
    capable: ${q('meta[name=apple-mobile-web-app-capable]')}?.content,
    bar: ${q('meta[name=apple-mobile-web-app-status-bar-style]')}?.content,
    viewport: ${q('meta[name=viewport]')}.content,
  })`);
  assert.equal(head.capable, 'yes');
  assert.equal(head.bar, 'default', 'let iOS place and colour the Home Screen status bar');
  assert.match(head.viewport, /viewport-fit=cover/);
  assert.match(head.viewport, /interactive-widget=resizes-content/);
  assert.equal(await b.evaluate(`fetch(${JSON.stringify(head.touchIcon)}).then((r) => r.blob()).then(createImageBitmap).then((i) => i.width + 'x' + i.height)`), '180x180');
  await waitFor(b, 'the worker controls the page', '!!navigator.serviceWorker.controller', 30000);
  const reg = await b.evaluate("navigator.serviceWorker.getRegistration('/client/').then((r) => ({ scope: r.scope, script: r.active.scriptURL, via: r.updateViaCache }))");
  assert.equal(reg.scope, h.origin + '/client/');
  assert.equal(reg.script, h.origin + '/client/sw.js');
  assert.equal(reg.via, 'none', 'the worker script is never taken from the HTTP cache');
  assert.deepEqual((await b.send('Page.getInstallabilityErrors')).installabilityErrors, [], 'installable');

  const shell = await shellOf(b);
  assert.equal((await controllerVersion(b)).version, shell.version);
  assert.ok(shell.files.includes('/client/') && shell.files.includes('/client/app.mjs') && !shell.files.includes('/client/sw.js'));
  await assertShellOnly(b, 'installed', shell);
  await assertForeign(b, 'after install and activation');
  // A reload is answered by the worker, from the shell.
  await b.navigate(h.origin + '/client/');
  await waitFor(b, 'signed in from the shell', SIGNED_IN, 30000);
  assert.ok(await b.evaluate("performance.getEntriesByType('navigation')[0].workerStart > 0"), 'the reload came through the worker');
  // An empty query is refused as the host refuses it, not answered from the shell.
  const status = await b.evaluate("Promise.all(['/client/?', '/client/app.mjs?', '/client/'].map((u) => fetch(u).then((r) => r.status)))");
  assert.deepEqual(status, [400, 400, 200], '/client/? and /client/app.mjs? get the host’s 400');
  await assertShellOnly(b, 'after a reload', shell);
  await assertForeign(b, 'after a reload');
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return `manifest, icons, iOS meta, installable, worker controls /client/; Cache Storage: the shell only (${shell.files.length} files), another app’s cache kept; /client/? refused (400)`;
});

// End the drag at rest. A tap during inertial scrolling stops the fling.
async function swipePane(b, selector, direction) {
  const { left, top, width, height } = await rect(b, selector);
  for (let i = 0; i <= 8; i++) {
    const point = { x: left + width * .55, y: top + height * (.5 + direction * (i - 4) / 16) };
    await b.send('Input.dispatchTouchEvent', { type: i ? 'touchMove' : 'touchStart', touchPoints: [point] });
    await wait(22);
  }
  await wait(160);
  await b.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  await wait(300);
}

// iPhone Safari can shrink innerHeight *and* pan the visual viewport by
// the keyboard height. The document's layout size remains unchanged.
async function checkWebKitPan(b) {
  const views = await b.evaluate(`(async () => {
    const vv = visualViewport, root = document.documentElement;
    const w = root.clientWidth, h = root.clientHeight;
    const saved = ['innerWidth', 'innerHeight'].map(name => Object.getOwnPropertyDescriptor(window, name));
    const frame = async (x, y, scale) => {
      const width = Math.round(w / scale), height = scale === 1 ? h - y : Math.round(h / scale);
      for (const [obj, values] of [[window, { innerWidth: width, innerHeight: height }],
        [vv, { width, height, offsetLeft: x, offsetTop: y, scale }]]) {
        for (const [name, value] of Object.entries(values)) Object.defineProperty(obj, name, { configurable: true, value });
      }
      vv.dispatchEvent(new Event('resize'));
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      const r = document.querySelector('.workspace').getBoundingClientRect();
      return [r.left, r.top, r.width - width, r.height - height];
    };
    try {
      return [await frame(0, 330, 1), await frame(100, 240, 2.2), await frame(0, 0, 1)];
    } finally {
      ['innerWidth', 'innerHeight'].forEach((name, i) => Object.defineProperty(window, name, saved[i]));
      for (const name of ['width', 'height', 'offsetLeft', 'offsetTop', 'scale']) delete vv[name];
      vv.dispatchEvent(new Event('resize'));
    }
  })()`);
  assert.deepEqual(views, [[0, 330, 0, 0], [100, 240, 0, 0], [0, 0, 0, 0]], 'WebKit keyboard, pinch and reset');
}

async function checkZoomedLandscape(b) {
  await b.send('Emulation.setSafeAreaInsetsOverride', { insets: { left: 62, right: 62, bottom: 20 } });
  await device(b, 874, 292, true, [874, 402]);
  // The simulator reported a visual height including the browser toolbar
  // after rotating at 2.16x. Only ~135 CSS pixels were actually visible.
  const view = await b.evaluate(`(async () => {
    const vv = visualViewport;
    const values = { width: 405, height: 186, offsetLeft: 30, offsetTop: 106, scale: 2.1587 };
    try {
      for (const [name, value] of Object.entries(values)) Object.defineProperty(vv, name, { configurable: true, value });
      vv.dispatchEvent(new Event('resize'));
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      const box = id => document.querySelector(id).getBoundingClientRect();
      const send = box('#send');
      return { bottom: send.bottom - vv.offsetTop, width: send.width, history: box('#feed').height };
    } finally {
      for (const name of Object.keys(values)) delete vv[name];
      vv.dispatchEvent(new Event('resize'));
    }
  })()`);
  assert.ok(view.bottom <= 135 && view.width >= 44 && view.history >= 20, 'landscape at 2.16× ' + JSON.stringify(view));
  await b.send('Emulation.setSafeAreaInsetsOverride', { insets: { top: 0, left: 0, right: 0, bottom: 0 } });
  await device(b, 390, 844, true);
}

// On iPhone rotation the new safe areas can apply to the old workspace
// width. WebKit adjusts scrollTop before the feed's ResizeObserver runs.
async function checkRotationAnchor(b) {
  // Sign-in can finish before the demo's avatars and fonts have settled.
  await b.evaluate('Promise.all([document.fonts.ready, ...Array.from(document.querySelectorAll("#feed img"), i => i.decode().catch(() => {}))]).then(() => true)');
  await waitFor(b, 'scrollable chat', "document.querySelector('#feed').scrollHeight > document.querySelector('#feed').clientHeight + 80");
  const reflow = () => b.evaluate(`(async () => {
    const feed = document.querySelector('#feed');
    const settle = () => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    feed.style.width = 'calc(100% - 124px)';
    feed.scrollTop += 30;
    feed.dispatchEvent(new Event('scroll'));
    await settle();
    const gap = feed.scrollHeight - feed.clientHeight - feed.scrollTop;
    feed.style.removeProperty('width');
    await settle();
    return gap;
  })()`);
  const end = "(() => {const f = document.querySelector('#feed'); return f.scrollHeight - f.clientHeight - f.scrollTop})()";
  await waitFor(b, 'chat following the latest message', end + ' <= 1');
  const pinned = await reflow();
  // Only actual reader input releases an anchored position. A programmatic
  // scroll during reflow can be treated as the browser adjusting the viewport.
  await swipePane(b, '#feed', 1);
  await waitFor(b, 'reader scrolled back before rotation', end + ' > 78');
  const positions = { pinned, reading: await reflow() };
  await b.evaluate("document.querySelector('#feed').scrollTop = document.querySelector('#feed').scrollHeight");
  await waitFor(b, 'back at the latest message', end + ' <= 1');
  assert.ok(positions.pinned <= 1 && positions.reading > 48, 'rotation preserves the reader’s position ' + JSON.stringify(positions));
}

async function checkInstalledChat(b) {
  await b.send('Emulation.setSafeAreaInsetsOverride', { insets: { top: 0, bottom: 34 } });
  // A 16 Pro Max in standalone mode has 894 drawable points below the
  // status bar. Both the chat and the composer must fit inside that area.
  for (const [width, height] of [[440, 894], [390, 797]]) {
    await device(b, width, height, true, [width, height + (width === 440 ? 62 : 47)]);
    await waitFor(b, 'standalone drawable area', "document.querySelector('.workspace').getBoundingClientRect().height === " + height);
    const form = await rect(b, '#compose-form');
    assert.ok(form.height <= 60 && Math.abs(height - form.bottom - 34) <= 1, 'one row and one home indicator ' + JSON.stringify(form));
    let right = form.left;
    for (const id of ['#attach', '#message', '#emoji-btn', '#gif-btn', '#send']) {
      const box = await rect(b, id);
      assert.ok(box.width >= 44 && box.height >= 44 && box.left >= right && box.right <= form.right &&
        box.top >= form.top && box.bottom <= form.bottom, 'separate touch target ' + id + ' ' + JSON.stringify(box));
      right = box.right;
    }
    assert.ok((await rect(b, '#message')).width >= 170);
  }
  await b.evaluate("document.body.dataset.theme = 'paper'; document.body.dataset.tone = 'light'");
  const surfaces = await b.evaluate(`['body', '.workspace', '#channel-head', '.conversation'].map(s => getComputedStyle(document.querySelector(s)).backgroundColor)`);
  assert.ok(surfaces.every(c => c === 'rgb(247, 243, 234)'), 'continuous Paper surface ' + surfaces);
  await b.send('Emulation.setSafeAreaInsetsOverride', { insets: { top: 0, bottom: 0 } });
  await device(b, 390, 844, true);
}

// Same touch sequence against a browser tab and an iOS-style home-screen
// launch. CDP's setPageScaleFactor bypasses gesture handling entirely.
section('home-screen', async () => {
  for (const installed of [false, true]) {
    const b = await open('home-screen-' + installed, {
      before: async (tab) => {
        await tab.send('Page.addScriptToEvaluateOnNewDocument', {
          source: 'Object.defineProperty(navigator, "standalone", { value: ' + installed + ' })',
        });
      },
    });
    if (!installed) {
      await checkRotationAnchor(b);
      await checkWebKitPan(b);
      await checkZoomedLandscape(b);
    } else await checkInstalledChat(b);
    for (let i = 0; i <= 10; i++) {
      const touchPoints = [-1, 1].map((sign, id) => ({ id, x: 195 + sign * (34 + 10 * i), y: 310 }));
      await b.send('Input.dispatchTouchEvent', { type: i ? 'touchMove' : 'touchStart', touchPoints });
      await wait(25);
    }
    await b.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await wait(300);
    const scale = await b.evaluate('visualViewport.scale');
    assert.ok(installed ? scale === 1 : scale > 1.1, 'pinch scale ' + scale + ' installed=' + installed);
    assert.equal(await b.evaluate("document.dispatchEvent(new Event('gesturestart', { cancelable: true }))"),
      !installed, 'only a home-screen launch should cancel WebKit page gestures');
    if (!installed) {
      await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 2.2 });
      await waitFor(b, 'narrow toolbar', "document.querySelector('#compose-more').checkVisibility() && Math.abs(visualViewport.scale - 2.2) < .01");
      for (const id of ['#attach', '#compose-more', '#send']) {
        assert.ok(await visible(b, id) && await inViewport(b, id), 'collapsed toolbar at 2.2× ' + id);
      }
      await click(b, '#compose-more');
      for (const id of ['#attach', '#emoji-btn', '#gif-btn', '#send']) {
        assert.ok(await visible(b, id) && await inViewport(b, id), 'expanded toolbar at 2.2× ' + id);
      }
    } else {
      await b.evaluate('document.querySelector("#feed").scrollTop = 0');
      await swipePane(b, '#feed', 1);
      assert.deepEqual(await b.evaluate('[scrollX, scrollY, visualViewport.offsetTop, document.querySelector("#feed").scrollTop]'),
        [0, 0, 0, 0], 'pulling past the chat boundary leaves the page anchored');
      await swipePane(b, '#feed', -1);
      assert.ok(await b.evaluate('document.querySelector("#feed").scrollTop > 10'), 'the feed itself still scrolls');
      await tap(b, '#message');
      await device(b, 390, 480, true, [390, 844]);
      await waitFor(b, 'keyboard inset', 'document.body.hasAttribute("data-keyboard-inset")');
      const field = await rect(b, '#message');
      const send = await rect(b, '#send');
      assert.ok(field.width > 180 && field.right <= send.left && send.top < field.bottom &&
        send.bottom <= 480, 'Send and message fit side by side above the keyboard');
      await tap(b, '#compose-more');
      assert.ok(await visible(b, '#emoji-btn'), 'expanded toolbar stays accessible');
      assert.equal(await b.evaluate('document.activeElement.id'), 'message');
      await b.evaluate('document.activeElement.blur()');
      await b.send('Emulation.setSafeAreaInsetsOverride', { insets: { top: 62, bottom: 34 } });
      await device(b, 402, 812, true, [402, 874]);
      await waitFor(b, 'standalone within the drawable area', "document.querySelector('.workspace').getBoundingClientRect().bottom === 812");
      // iOS refocuses the field after backgrounding without a touch.
      await b.evaluate(`(() => {
        document.querySelector('#message').focus();
        Object.defineProperty(visualViewport, 'height', { configurable: true, value: 478 });
        Object.defineProperty(visualViewport, 'offsetTop', { configurable: true, value: 334 });
        visualViewport.dispatchEvent(new Event('resize'));
      })()`);
      await waitFor(b, 'resumed keyboard', 'document.body.hasAttribute("data-keyboard-inset")');
      const resumed = await rect(b, '#send');
      assert.ok(resumed.bottom > 790 && resumed.bottom <= 812, 'no second home indicator above keyboard');
      await b.evaluate(`(() => {
        delete visualViewport.height;
        delete visualViewport.offsetTop;
        document.activeElement.blur();
        visualViewport.dispatchEvent(new Event('resize'));
      })()`);
      await waitFor(b, 'standalone after dismissal', "!document.body.hasAttribute('data-keyboard-inset') && document.querySelector('.workspace').getBoundingClientRect().bottom === 812");
      assert.ok((await rect(b, '#send')).bottom <= 812, 'Send remains above the clipped screen edge');
      await b.send('Emulation.setSafeAreaInsetsOverride', { insets: { top: 0, bottom: 34 } });
      await b.evaluate(`(() => {
        document.querySelector('#message').focus();
        Object.defineProperty(visualViewport, 'height', { configurable: true, value: 416 });
        visualViewport.dispatchEvent(new Event('resize'));
      })()`);
      await waitFor(b, 'solid status bar keyboard without a page pan', 'document.body.hasAttribute("data-keyboard-inset")');
      assert.ok((await rect(b, '#send')).bottom <= 416, 'unpanned keyboard keeps Send visible');
      await b.evaluate(`(() => {
        delete visualViewport.height;
        document.activeElement.blur();
        visualViewport.dispatchEvent(new Event('resize'));
      })()`);
      await device(b, 402, 700, true, [402, 874]);
      await waitFor(b, 'a shorter window is respected', "document.querySelector('.workspace').getBoundingClientRect().bottom === 700");
    }
    await closeBrowser(b);
  }
  return 'two-finger zoom in a tab only, home-screen typing and toolbar expansion';
});

// Exercise actual touch scrolling. Programmatic scrollTop changes would
// miss first-swipe failures and scroll chaining into the document.
section('phone-insets', async () => {
  const b = await open('phone-insets');
  // Representative CSS viewport and reserved edge sizes, in pixels.
  for (const [w, h, top, side, bottom] of [
    [375,667,0,0,0], [390,844,47,0,34], [430,932,59,0,34],
    [360,800,30,0,48], [412,915,32,0,24], [844,390,0,47,21], [932,430,0,59,21],
  ]) {
    const label = w + 'x' + h;
    await b.send('Emulation.setSafeAreaInsetsOverride', { insets: { top, left:side, right:side, bottom } });
    await device(b, w, h, true);
    await wait(300);
    const safe = async (selector) => {
      const r = await rect(b, selector);
      assert.ok(r.width >= 44 && r.height >= 44 && r.top >= top && r.bottom <= h - bottom &&
        r.left >= side && r.right <= w - side, label + ' ' + selector + ' ' + JSON.stringify(r));
      assert.ok(await b.evaluate(`${q(selector)}.contains(document.elementFromPoint(${r.left + r.width / 2}, ${r.top + r.height / 2}))`), label + ' hit ' + selector);
    };
    await safe('#nav-toggle');
    await safe('#compose-form .send');
    if (w === 390) {
      // Focusing a field alone shouldn't move Send under the home indicator.
      await tap(b, '#message');
      await wait(250);
      await safe('#compose-form .send');
      await device(b, w, h - 300, true, [w, h]);
      await waitFor(b, 'software keyboard inset', 'document.body.hasAttribute("data-keyboard-inset")');
      const send = await rect(b, '#compose-form .send');
      assert.ok(send.bottom <= h - 300 && send.bottom > h - 300 - bottom, 'composer sits above the keyboard');
      await device(b, w, h, true);
      await b.evaluate('document.activeElement.blur()');
      await wait(250);
      await safe('#compose-form .send');
    }
    await b.evaluate('document.querySelector("#feed").scrollTop = 100000');
    await wait(150);
    const start = await b.evaluate('document.querySelector("#feed").scrollTop');
    assert.ok(start > 20, label + ' has scrollable history');
    await swipePane(b, '#feed', 1);
    assert.ok(await b.evaluate('document.querySelector("#feed").scrollTop') < start - 10, label + ' first swipe moves chat');
    await swipePane(b, '#feed', 1);
    await safe('#nav-toggle');
    await tap(b, '#nav-toggle');
    await waitFor(b, 'drawer', "document.body.dataset.navOpen === 'true'");
    await wait(200);
    await safe('#open-settings');
    await tap(b, '#open-settings');
    await waitFor(b, 'settings', q('#settings-editor') + '.open');
    await click(b, '[data-page=appearance]');
    await wait(250);
    await safe('#settings-close');
    await b.evaluate('document.querySelector("[data-settings=appearance]").scrollTop = 0');
    await swipePane(b, '[data-settings=appearance]', -1);
    assert.ok(await b.evaluate('document.querySelector("[data-settings=appearance]").scrollTop') > 10, label + ' settings scroll');
    await safe('#settings-close');
    assert.deepEqual(await b.evaluate('[scrollX, scrollY, document.scrollingElement.scrollHeight]'), [0,0,h], label + ' document stays put');
    await tap(b, '#settings-close');
    await waitFor(b, label + ' settings dismissed', '!' + q('#settings-editor') + '.open', 3000);
    if (await visible(b, '#drawer-scrim')) await click(b, '#drawer-scrim');
    await wait(200);
  }
  await closeBrowser(b);
  return '7 touch layouts with cutouts, gesture bars and navigation buttons, chat and settings scroll, close hit targets';
});

section('drawers', async () => {
  const b = await open('drawers');
  assert.deepEqual(await tinyTargets(b, '.workspace'), [], 'phone chat screen targets under 44 px');
  await click(b, '#nav-toggle');
  await waitFor(b, 'channel drawer', `document.body.dataset.navOpen === 'true' && ${q('#navigation')}.checkVisibility() && ${q('.server-rail')}.checkVisibility() && ${q('#rail-dms')}.checkVisibility()`);
  assert.deepEqual(await tinyTargets(b, '.server-rail, #navigation'), [], 'channel drawer targets under 44 px');
  // As the mockup's mdrawer at 390 (Sol's ninth-round repro: it reached
  // 328 with square corners): rail and list 322 px wide in all, the outer
  // corners rounded 18 px, the inner ones square.
  const drawer = await b.evaluate(`(() => {
    const n = ${q('#navigation')}, r = n.getBoundingClientRect(), rail = ${q('.server-rail')}.getBoundingClientRect(), s = getComputedStyle(n);
    return { left: rail.left, right: r.right, radius: [s.borderTopLeftRadius, s.borderTopRightRadius, s.borderBottomRightRadius, s.borderBottomLeftRadius] };
  })()`);
  assert.deepEqual([drawer.left, Math.round(drawer.right)], [0, 322], 'the channel drawer from 0 to 322 at 390, as the mockup’s ' + JSON.stringify(drawer));
  assert.deepEqual(drawer.radius, ['0px', '18px', '18px', '0px'], 'the channel drawer’s outer corners rounded 18 px ' + JSON.stringify(drawer));
  await click(b, '#drawer-scrim');
  await waitFor(b, 'channel drawer closed', `!${q('#navigation')}.checkVisibility()`);
  // Members is under More on a phone (the header's action is Invite).
  await press(b, '#head-more', 'More');
  await waitFor(b, 'More menu', `${q('#head-menu')}.matches(':popover-open')`);
  await press(b, { expr: "[...document.querySelectorAll('#head-menu button')].find((x) => x.textContent === 'Members')" }, 'More: Members');
  await waitFor(b, 'members drawer', `${q('#people')}.checkVisibility()`);
  assert.deepEqual(await tinyTargets(b, '#people'), [], 'members drawer targets under 44 px');
  await click(b, '#people-scrim');
  await waitFor(b, 'members drawer closed', `!${q('#people')}.checkVisibility()`);
  await closeBrowser(b);
  return 'channel drawer (server rail, DM entry; 0–322 at 390, outer corners 18 px) and members drawer; every target at least 44 × 44';
});

section('call', async () => {
  const b = await open('call', { media: true });
  assert.equal(await visible(b, '#call-pill'), false, 'no pill without a call');
  await joinLounge(b);
  // Joining opens the call screen; back to #general with the chevron.
  await waitFor(b, 'call screen', "document.body.dataset.callHere === 'true'");
  await click(b, '#call-back');
  await waitFor(b, 'pill above the composer', `document.body.dataset.channelKind === 'text' && ${q('#call-pill')}.checkVisibility()`);
  assert.ok((await rect(b, '#call-pill')).bottom <= (await rect(b, '#compose-form')).top + 1, 'the pill sits above the composer');
  for (const id of ['#call-pill-mute', '#call-pill-leave']) {
    const r = await rect(b, id);
    assert.ok(r.width >= 44 && r.height >= 44, id + ' is 44 × 44');
  }
  assert.match(await b.evaluate(q('#call-pill-open') + '.textContent'), /Lounge.*people/s);
  assert.equal(await visible(b, '#voice-dock'), false, 'the voice panel waits on the call screen');
  const smallTargets = await tinyTargets(b, '.workspace');
  assert.deepEqual(smallTargets, [], 'chat during a call: targets under 44 px ' + JSON.stringify(smallTargets));
  await click(b, '#call-pill-mute');
  await waitFor(b, 'muted from the pill', `${q('#call-pill-mute')}.getAttribute('aria-pressed') === 'true' && ${q('[data-action=mute-mic]')}.getAttribute('aria-pressed') === 'true'`);
  await click(b, '#call-pill-mute');
  await waitFor(b, 'unmuted from the pill', `${q('#call-pill-mute')}.getAttribute('aria-pressed') === 'false'`);
  // In a microphone call, the full-strength pill offers the combined action.
  await b.evaluate(`document.getElementById('me-deafen').click()`);
  const pillMic = q('#call-pill-mute');
  await waitFor(b, 'deafened pill', `${pillMic}.getAttribute('aria-label') === 'Undeafen and unmute' && ${pillMic}.getAttribute('aria-pressed') === 'true' && !${pillMic}.disabled && getComputedStyle(${pillMic}).opacity === '1'`);
  await click(b, '#call-pill-mute');
  await waitFor(b, 'undeafened pill', `!${pillMic}.disabled && ${pillMic}.getAttribute('aria-pressed') === 'false' && ${q('#me-deafen')}.getAttribute('aria-pressed') === 'false'`);

  // The keyboard: a shorter visual viewport while typing.
  // A tap on the composer (a touch brings the on-screen keyboard).
  await press(b, '#message', 'the composer');
  await b.evaluate(`(() => { const m = ${q('#message')}; m.value = 'on my way, 2 min'; m.dispatchEvent(new Event('input', { bubbles: true })); })()`);
  await device(b, 390, 508, true);
  await waitFor(b, 'keyboard open: the chip', `document.body.dataset.keyboard === 'open' && ${q('#call-chip')}.checkVisibility() && !${q('#call-pill')}.checkVisibility()`);
  const chip = await rect(b, '#call-chip');
  assert.ok(chip.height >= 44 && chip.top < 80, 'the chip is in the header, 44 px high');
  await waitFor(b, 'keyboard open: the composer on it', `(() => { const r = ${q('#compose-form')}.getBoundingClientRect(); return r.bottom <= 508 + 1 && r.top > 300; })()`, 5000).catch(() => {});
  const composeOpen = await rect(b, '#compose-form');
  assert.ok(composeOpen.bottom <= 508 + 1 && composeOpen.top > 300, 'the composer sits on the keyboard ' + JSON.stringify(composeOpen));
  assert.equal(await b.evaluate('document.activeElement?.id'), 'message', 'typing keeps focus');
  assert.equal(await visible(b, '#compose-more'), true, 'emoji and GIF fold into More');
  assert.equal(await visible(b, '#attach'), true, 'Attach stays visible');
  assert.equal(await visible(b, '#gif-btn'), false, 'GIF folds');
  // Zoomed in while typing: still the keyboard, still folded, Send in view.
  await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 1.2 });
  await waitFor(b, 'zoomed in', 'visualViewport.scale > 1.15');
  await waitFor(b, 'zoomed: the composer inside the visible part', `document.body.dataset.keyboard === 'open' && ${q('#call-chip')}.checkVisibility() && !${q('#call-pill')}.checkVisibility() && ${q('#attach')}.checkVisibility() && !${q('#gif-btn')}.checkVisibility() && (() => {
    const r = ${q('#send')}.getBoundingClientRect(), v = visualViewport;
    return r.right <= v.offsetLeft + v.width + 1 && r.bottom <= v.offsetTop + v.height + 1 && r.left >= v.offsetLeft - 1 && r.top >= v.offsetTop - 1;
  })()`);
  assert.equal(await b.evaluate('document.activeElement?.id'), 'message', 'zooming keeps focus');
  await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 1 });
  await waitFor(b, 'zoom back', 'visualViewport.scale < 1.05');
  await click(b, '#compose-more');
  await waitFor(b, 'chips unfolded', `${q('#compose-form')}.dataset.unfold === 'true' && ${q('#attach')}.checkVisibility() && ${q('#emoji-btn')}.checkVisibility() && ${q('#gif-btn')}.checkVisibility()`);
  assert.equal(await b.evaluate('document.activeElement?.id'), 'message', 'More keeps focus in the text field');
  assert.deepEqual(await tinyTargets(b, '.workspace'), [], 'keyboard open: targets under 44 px');
  // Tapping the chip closes the keyboard and opens the call screen.
  await click(b, '#call-chip');
  await waitFor(b, 'chip opens the call', "document.body.dataset.callHere === 'true' && document.activeElement?.id !== 'message'");
  await device(b, 390, 844, true);
  await waitFor(b, 'keyboard closed, the app full height again', "document.body.dataset.keyboard !== 'open' && document.querySelector('.workspace').getBoundingClientRect().height === 844");

  // The call screen.
  await waitFor(b, 'call controls', `${q('.call-dock')}.checkVisibility() && ${q('.call-dock [data-action=dock-leave]')}.checkVisibility()`);
  const controls = await b.evaluate(`[...document.querySelectorAll('.call-dock button')].filter((x) => x.checkVisibility()).map((x) => {
    const r = x.getBoundingClientRect();
    return { action: x.dataset.action, w: Math.round(r.width), h: Math.round(r.height), bottom: r.bottom, bg: getComputedStyle(x).backgroundColor };
  })`);
  const red = await b.evaluate(`(() => { const s = document.createElement('i'); s.style.color = 'var(--red)'; document.body.append(s); const c = getComputedStyle(s).color; s.remove(); return c; })()`);
  for (const c of controls.filter((c) => ['dock-mute', 'dock-deafen', 'dock-leave', 'dock-soundboard', 'dock-settings'].includes(c.action))) {
    assert.ok(c.w >= 52 && c.h >= 48, c.action + ' is 52 × 48 (' + c.w + ' × ' + c.h + ')');
    assert.ok(c.bottom > 844 * 0.8, c.action + ' at thumb height ' + JSON.stringify(c));
  }
  assert.equal(controls.find((c) => c.action === 'dock-leave').bg, red, 'Leave is red');
  // The dock's gear (Voice settings) opens the voice controls on a phone
  // (merge ruling: no device carets there) and, tapped again, closes them.
  const panelOpen = `${q('.voice-popover')}.matches(':popover-open')`;
  await press(b, '.call-dock [data-action=dock-settings]', 'Voice settings');
  await waitFor(b, 'the voice controls open', panelOpen);
  await press(b, '.call-dock [data-action=dock-settings]', 'Voice settings again');
  try { await waitFor(b, 'the voice controls closed by their button', '!' + panelOpen); } catch (e) { throw Error(e.message + ' ' + await b.evaluate(`JSON.stringify({ n: document.querySelectorAll('.voice-popover').length, open: [...document.querySelectorAll('.voice-popover')].map((p) => p.matches(':popover-open')), from: document.querySelector('.voice-popover').shownFrom?.dataset.action, gear: document.querySelectorAll('.call-dock [data-action=dock-settings]').length, exp: document.querySelector('.call-dock [data-action=dock-settings]').getAttribute('aria-expanded'), active: document.activeElement?.className })`)); }
  await wait(500);
  assert.equal(await b.evaluate(panelOpen), false, 'the voice controls stay closed');
  await waitFor(b, 'Mara’s stream offer', `!!${q(OFFER)}`, 40000);
  await mediaStep(b, 'stream playing', () => click(b, OFFER), "[...document.querySelectorAll('#room-media .media-tile video')].some((v) => v.videoWidth > 0 && v.getVideoPlaybackQuality().totalVideoFrames > 5)");
  const tile = await rect(b, '#room-media .media-tile');
  assert.ok(Math.abs(tile.width / tile.height - 16 / 9) < 0.05, 'the stream is 16:9 (' + tile.width + ' × ' + tile.height + ')');
  assert.ok(tile.width >= 380 && tile.top < 140, 'the stream fills the width at the top');
  assert.ok((await rect(b, '.voice-stage .voice-participants')).top >= tile.bottom - 1, 'people below the stream');
  await waitFor(b, 'room chat below', `${q('#voice-chat-toggle')}?.getAttribute('aria-pressed') === 'true' && ${q('#compose-form')}.checkVisibility()`);
  assert.ok((await rect(b, '#compose-form')).top >= tile.bottom, 'chat below the stream');
  assert.deepEqual(await tinyTargets(b, '.workspace'), [], 'call screen targets under 44 px');
  await device(b, 320, 568, true);
  await waitFor(b, 'short portrait stream tools', "document.querySelector('#compose-form').dataset.toolRow === 'grouped'");
  const fieldBefore = await rect(b, '#message');
  const attachBefore = await rect(b, '#attach');
  assert.ok(attachBefore.width >= 44 && attachBefore.height >= 44 && await inViewport(b, '#attach'));
  await b.evaluate(`window.filePresses = 0; ${q('#attach-files')}.addEventListener('click', e => { e.preventDefault(); filePresses++; }, { once: true })`);
  await tap(b, '#attach');
  await waitFor(b, 'one tap opens the room file input', 'filePresses === 1');
  await tap(b, '#compose-more');
  await waitFor(b, 'floating tools', "document.querySelector('#compose-more').getAttribute('aria-expanded') === 'true'");
  assert.deepEqual(await rect(b, '#message'), fieldBefore, 'W94: opening More leaves the draft in place');
  assert.deepEqual(await rect(b, '#attach'), attachBefore, 'Attach stays put');
  for (const id of ['#emoji-btn', '#gif-btn']) {
    const r = await rect(b, id);
    assert.ok(r.height >= 44 && r.width >= 44 && r.bottom <= fieldBefore.top && await inViewport(b, id), 'W94: ' + id);
  }
  await tap(b, '#compose-more');
  assert.equal(await visible(b, '#gif-btn'), false, 'W94: a second tap closes the tools');
  assert.deepEqual(await rect(b, '#attach'), attachBefore, 'Attach still works with More closed');
  await device(b, 390, 844, true);
  await waitFor(b, 'normal portrait toolbar', "!document.querySelector('#compose-form').dataset.toolRow");
  await waitFor(b, 'stream speaker', `${q('#room-media .stream-vol-btn')}.checkVisibility()`, 20000);
  const voiceBefore = await voiceVolumes(b);
  await click(b, '#room-media .stream-vol-btn');
  await waitFor(b, 'stream volume', `!!${q(VOL)}?.checkVisibility()`);
  assert.ok(await inViewport(b, VOL), 'the volume panel on screen');
  await setStreamVolume(b, 35);
  assert.equal(await b.evaluate(q('#room-media .stream-vol-slider') + '.value'), '35', 'sets the stream’s game volume');
  assert.deepEqual(await voiceVolumes(b), voiceBefore, 'voices keep their volume');
  assert.deepEqual(await tinyTargets(b, VOL), [], 'stream volume targets under 44 px');
  await closeVolume(b);
  await click(b, '#room-media .stream-stop');
  await waitFor(b, 'stream closed', `!${q('#room-media .media-tile video')}`);
  assert.equal(await b.evaluate('document.body.dataset.call'), 'on', 'Stop watching keeps the call');
  assert.equal(await b.evaluate('document.body.dataset.channelKind'), 'voice', 'in the call, Stop watching stays on its stage');

  // The media session.
  const session = await b.evaluate(`({ title: navigator.mediaSession.metadata?.title, artist: navigator.mediaSession.metadata?.artist,
    handlers: Object.keys(window.__msHandlers || {}).sort() })`);
  assert.equal(session.title, 'Lounge');
  assert.equal(session.artist, 'After Hours');
  assert.deepEqual(session.handlers.filter((a) => ['hangup', 'togglemicrophone'].includes(a)), ['hangup', 'togglemicrophone']);
  await b.evaluate("window.__msHandlers.togglemicrophone({ action: 'togglemicrophone' })");
  await waitFor(b, 'muted from the lock screen', `${q('[data-action=mute-mic]')}.getAttribute('aria-pressed') === 'true'`);
  await b.evaluate("window.__msHandlers.togglemicrophone({ action: 'togglemicrophone' })");
  await waitFor(b, 'unmuted from the lock screen', `${q('[data-action=mute-mic]')}.getAttribute('aria-pressed') === 'false'`);
  await b.evaluate("window.__msHandlers.hangup({ action: 'hangup' })");
  await waitFor(b, 'left from the lock screen', "document.body.dataset.call === 'none' && !navigator.mediaSession.metadata");

  // Watching without being in the call.
  await waitFor(b, 'the Lounge, not in the call', `document.body.dataset.channelKind === 'voice' && !!${q('.voice-stage .share-offer [data-action=watch-stream]')}`, 30000);
  await mediaStep(b, 'Join voice… and Stop watching', () => click(b, OFFER), `${q('.viewer-bar')}.checkVisibility() && !${q('#voice-dock')}.checkVisibility() && ${q('#room-media .media-tile video')}?.videoWidth > 0`);
  assert.deepEqual(await tinyTargets(b, '.viewer-bar'), [], 'viewer bar targets under 44 px');
  assert.ok((await rect(b, '.viewer-bar')).bottom > 844 * 0.9, 'the viewer bar at thumb height');
  await click(b, '.viewer-bar [data-action=stop-watching]');
  await waitFor(b, 'stream closed from the viewer bar', `!${q('#room-media .media-tile video')} && !${q('.viewer-bar')}.checkVisibility()`);
  assert.equal(await b.evaluate('document.body.dataset.call'), 'none', 'Stop watching joins nothing');
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return 'pill (44 px mute and leave); keyboard: chip, composer on it, folded chips, also zoomed 1.2×; call screen 52 × 48 controls, the voice controls opened and closed by their button (taps), 16:9 stream on top, volume panel on screen; media session; viewer bar';
});

section('two-streams', async () => {
  await theoLive();
  const b = await open('two-streams', { media: true });
  await joinLounge(b);
  await waitFor(b, 'two stream offers', "document.querySelectorAll('.voice-stage .share-offer [data-action=watch-stream]').length === 2", 40000);
  // Each try starts where Watch is offered: a watch the busy host refused
  // leaves a tile without a picture, which is stopped so the room offers
  // that stream again.
  const watchOffered = async () => {
    await b.evaluate("[...document.querySelectorAll('#room-media .media-tile')].filter((f) => !(f.querySelector('video')?.videoWidth > 0)).forEach((f) => f.querySelector('.stream-stop')?.click())");
    await waitFor(b, 'a Watch offered', `!!${q(OFFER)}?.checkVisibility()`, 40000);
    await click(b, OFFER);
  };
  for (let i = 0; i < 2; i++) {
    await mediaStep(b, 'watching ' + (i + 1), watchOffered, `[...document.querySelectorAll('#room-media .media-tile video')].filter((v) => v.videoWidth > 0).length === ${i + 1}`);
  }
  // With NOISE_MOBILE_SHOTS=<dir>, the WP13 two-stream screenshots (headless).
  const shot = async (name) => {
    if (!process.env.NOISE_MOBILE_SHOTS) return;
    await wait(800);
    const { data } = await b.send('Page.captureScreenshot', { format: 'png' });
    fs.writeFileSync(process.env.NOISE_MOBILE_SHOTS + '/' + name + '.png', Buffer.from(data, 'base64'));
  };
  await shot('two-streams-phone');
  await waitFor(b, 'both playing', "[...document.querySelectorAll('#room-media .media-tile video')].filter((v) => v.videoWidth > 0).length === 2", 40000);
  await waitFor(b, 'both speakers', "[...document.querySelectorAll('#room-media .stream-vol-btn')].filter((x) => x.checkVisibility()).length === 2", 20000);
  // Portrait: the pager, one stream per page, each its own tile and buttons.
  const names = [];
  for (const i of [0, 1]) {
    await showPage(b, i);
    const page = await ownButtons(b, { width: 390, height: 844 }, 'portrait, page ' + (i + 1));
    assert.equal(page.length, 1, 'portrait, page ' + (i + 1) + ': one stream on screen');
    names.push(page[0].name);
  }
  assert.notEqual(names[0], names[1], 'portrait: a page for each stream');
  // Each stream's own game volume: 30 on one, 80 on the other; voices untouched.
  const voiceBefore = await voiceVolumes(b);
  const prefsBefore = await b.evaluate("localStorage.getItem('noise.web.media.v1')");
  const tileSel = (i) => `#room-media .media-tile:nth-child(${i + 1})`;
  for (const [i, level] of [[0, 30], [1, 80]]) {
    await showPage(b, i);
    await click(b, tileSel(i) + ' .stream-vol-btn');
    await waitFor(b, 'volume panel ' + i, `!!${q(VOL)}?.checkVisibility()`);
    assert.ok(await inViewport(b, VOL), 'portrait: the volume panel on screen');
    await setStreamVolume(b, level);
    await listenAt(b, `stream ${i} game audio at ${level} %`, tileSel(i) + ' .stream-vol-btn', level);
    await closeVolume(b);
  }
  assert.deepEqual(await b.evaluate(`[0, 1].map((i) => document.querySelector('#room-media .media-tile:nth-child(' + (i + 1) + ') .stream-vol-slider').value)`), ['30', '80'], 'each stream keeps its own level');
  // Back to the first: its own level again.
  await showPage(b, 0);
  await click(b, tileSel(0) + ' .stream-vol-btn');
  await waitFor(b, 'volume panel of the first', `!!${q(VOL)}?.checkVisibility()`);
  await listenAt(b, 'the first stream’s game audio at 30 %', tileSel(0) + ' .stream-vol-btn', 30);
  await closeVolume(b);
  assert.deepEqual(await voiceVolumes(b), voiceBefore, 'voices keep their volume');
  assert.equal(await b.evaluate("localStorage.getItem('noise.web.media.v1')"), prefsBefore, 'the game volume setting is unchanged');

  // Upright, the fill button with two streams watched (a real tap: element
  // fullscreen needs one): one stream fills the screen and the switch shows
  // the other; fullscreen, if granted, holds both tiles.
  const shownTiles = "[...document.querySelectorAll('#room-media .media-tile')].filter((f) => f.checkVisibility())";
  await tap(b, tileSel(0) + ' [data-stream-action=full]');
  await waitFor(b, 'upright fill: one stream and the switch', `document.body.dataset.streamFill === 'true' && ${shownTiles}.length === 1 && ${shownTiles}[0].querySelector('.tile-next').checkVisibility()`);
  const full = await b.evaluate(`({ native: !!document.fullscreenElement, both: [...document.querySelectorAll('#room-media .media-tile')].every((f) => !document.fullscreenElement || document.fullscreenElement.contains(f)) })`);
  assert.ok(full.both, 'fullscreen holds both streams, not one tile');
  const upright = await ownButtons(b, { width: 390, height: 844 }, 'upright fill');
  await tapEl(b, `${shownTiles}[0].querySelector('.tile-next')`);
  await waitFor(b, 'upright fill: the other stream', `${shownTiles}.length === 1 && ${shownTiles}[0].querySelector('.stream-stop').getAttribute('aria-label') !== ${JSON.stringify(upright[0].name)}`);
  await tapEl(b, `${shownTiles}[0].querySelector('[data-stream-action=full]')`);
  await waitFor(b, 'both tiles after fill', `document.body.dataset.streamFill !== 'true' && !document.fullscreenElement && ${shownTiles}.length === 2`);

  // The volume panel inside the part of the page on screen (the visual
  // viewport), next to its speaker: turned with it open, and zoomed 2×
  // (upright and sideways). Zoomed in at the page's corner, the speaker is
  // off screen and the panel closes (Sol's fourth repro: sideways, the
  // speaker at 742,338 and the visible part ending at 422,195); zoomed in
  // around the speaker (a pinch), it stays, inside the visible part.
  await device(b, 844, 390, true);
  await waitFor(b, 'sideways fill', `document.body.dataset.streamFill === 'true' && ${shownTiles}.length === 1`);
  await shot('two-streams-landscape');
  const sidewaysName = (await tileLayout(b))[0].name;
  await device(b, 390, 844, true);
  await waitFor(b, 'upright again', `document.body.dataset.streamFill !== 'true' && ${shownTiles}.length === 2`);
  // The pager on the page of the stream that filled the screen.
  await until('upright again: the pager on ' + sidewaysName, async () => (await tileLayout(b)).map((t) => t.name).join() === sidewaysName, 10000);
  const speaker = `[...document.querySelectorAll('#room-media .media-tile')].find((f) => f.querySelector('.stream-stop').getAttribute('aria-label') === ${JSON.stringify(sidewaysName)}).querySelector('.stream-vol-btn')`;
  const speakerShown = `(() => {
    const r = (${speaker}).getBoundingClientRect(), v = visualViewport, x = r.left + r.width / 2, y = r.top + r.height / 2;
    return x >= v.offsetLeft && x <= v.offsetLeft + v.width && y >= v.offsetTop && y <= v.offsetTop + v.height;
  })()`;
  const panelOpen = `!!${q(VOL)}?.checkVisibility()`;
  const panelInside = `${panelOpen} && ${insideJs(VOL)} && ${insideJs(VOL + ' input[type=range]')}`;
  const openPanel = async (label) => {
    if (!(await b.evaluate(panelOpen))) await b.evaluate(`(${speaker}).click()`);
    try { await waitFor(b, label + ': the panel inside the screen', panelInside); } catch (e) {
      throw Error(e.message + ' ' + await where() + ' ' + await b.evaluate(`JSON.stringify({ open: ${panelOpen}, panel: (() => { const r = ${q(VOL)}.getBoundingClientRect(); return [r.left, r.top, r.right, r.bottom].map(Math.round); })(), size: [innerWidth, innerHeight], layout: document.body.dataset.layout, fill: document.body.dataset.streamFill || null })`));
    }
  };
  const where = () => b.evaluate(`JSON.stringify({ speaker: (() => { const r = (${speaker}).getBoundingClientRect(); return [Math.round(r.left + r.width / 2), Math.round(r.top + r.height / 2)]; })(), visible: [visualViewport.offsetLeft, visualViewport.offsetTop, visualViewport.offsetLeft + visualViewport.width, visualViewport.offsetTop + visualViewport.height].map(Math.round), scale: visualViewport.scale })`);
  const zoomed = [];
  await openPanel('upright');
  for (const [w, hgt, how] of [[844, 390, 'sideways'], [390, 844, 'upright']]) {
    await device(b, w, hgt, true);
    // The turn settled (sideways one stream fills the screen, upright both
    // show) before the speaker is tapped, as a person sees it.
    await waitFor(b, how + ': settled', how === 'sideways'
      ? `document.body.dataset.streamFill === 'true' && ${shownTiles}.length === 1`
      : `document.body.dataset.streamFill !== 'true' && ${shownTiles}.length === 2`);
    await openPanel(how);
    if (how === 'sideways') await shot('two-streams-landscape-volume');
    // At the page's corner.
    await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 2 });
    await waitFor(b, how + ', zoomed 2×', 'visualViewport.scale > 1.9');
    // On a phone the app follows the visual viewport: whether the speaker
    // is on screen is read once the app has laid out in the zoomed view.
    await waitFor(b, how + ', zoomed 2×: the app in the view', "Math.abs(parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--app-w')) - visualViewport.width) < 1.5");
    await b.evaluate('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
    await wait(300);
    const shown = await b.evaluate(speakerShown);
    if (how === 'sideways') assert.equal(shown, false, how + ', zoomed 2×: the speaker off screen ' + await where());
    // WP7's slider is part of the picture (merge ruling): with the speaker
    // off screen it is off screen with it (WP13's floating panel closed).
    if (shown) await waitFor(b, how + ', zoomed 2×: the panel inside the visible part ' + await where(), panelInside, 5000);
    zoomed.push(how + ' ' + (shown ? 'kept' : 'off screen with its picture'));
    await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 1 });
    await waitFor(b, how + ', zoom back', 'visualViewport.scale < 1.05');
    // Around the speaker.
    await openPanel(how + ', zoomed back');
    const at = await b.evaluate(`(() => { const r = (${speaker}).getBoundingClientRect(); return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) }; })()`);
    await b.send('Input.synthesizePinchGesture', { x: at.x, y: at.y, scaleFactor: 2, gestureSourceType: 'mouse' }, { timeoutMs: 20000 });
    await waitFor(b, how + ', pinched 2× around the speaker: the panel inside the visible part ' + await where(), `visualViewport.scale > 1.5 && ${speakerShown} && ${panelInside}`);
    await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 1 });
    await b.send('Emulation.resetPageScaleFactor').catch(() => {});
    await waitFor(b, how + ', zoom back after the pinch', 'visualViewport.scale < 1.05');
    await openPanel(how + ', after the pinch');
  }
  await closeVolume(b);

  // Sideways: one stream fills the screen, a switch shows the other.
  await device(b, 844, 390, true);
  await waitFor(b, 'one stream fills the screen', "document.body.dataset.streamFill === 'true' && [...document.querySelectorAll('#room-media .media-tile')].filter((f) => f.checkVisibility()).length === 1");
  const first = await ownButtons(b, { width: 844, height: 390 }, 'landscape');
  assert.deepEqual([first[0].tile.left, first[0].tile.top, first[0].tile.right, first[0].tile.bottom].map(Math.round), [0, 0, 844, 390], 'it fills the screen');
  assert.ok(first[0].buttons.some((x) => /^Show /.test(x.label)), 'a switch to the other stream');
  await b.evaluate("[...document.querySelectorAll('#room-media .stream-vol-btn')].find((x) => x.checkVisibility()).click()");
  await waitFor(b, 'landscape volume panel', `!!${q(VOL)}?.checkVisibility()`);
  assert.ok(await inViewport(b, VOL), 'landscape: the volume panel on screen');
  assert.ok(await inViewport(b, VOL + ' input[type=range]'), 'landscape: the slider on screen');
  await closeVolume(b);
  await b.evaluate("[...document.querySelectorAll('#room-media .tile-next')].find((x) => x.checkVisibility()).click()");
  await waitFor(b, 'the other stream fills the screen', `(() => { const shown = [...document.querySelectorAll('#room-media .media-tile')].filter((f) => f.checkVisibility()); return shown.length === 1 && shown[0].querySelector('.stream-stop').getAttribute('aria-label') !== ${JSON.stringify(first[0].name)}; })()`);
  await ownButtons(b, { width: 844, height: 390 }, 'landscape, switched');
  // Upright again: both tiles.
  await device(b, 390, 844, true);
  await waitFor(b, 'both tiles again', "document.body.dataset.streamFill !== 'true' && [...document.querySelectorAll('#room-media .media-tile')].filter((f) => f.checkVisibility()).length === 2");
  await ownButtons(b, { width: 390, height: 844 }, 'portrait again');
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return 'two streams: own tile and buttons in portrait; the fill button (' + (full.native ? 'element fullscreen' : 'window fill') + ') keeps both and the switch; sideways one fills the screen with a switch; volume panel inside the visible part turned and zoomed 2× around its speaker, off screen with its picture when zoomed away from it (' + zoomed.join(', ') + '); game volume per stream (30 / 80), voices and the setting untouched';
});

section('watch-from-chat', async () => {
  await theoLive();
  const b = await open('watch-from-chat', { media: true });
  const row = (member) => `#feed .ev[data-room="${h.channels.lounge}"][data-member="${h.members[member].member_id}"] .ev-watch`;
  const watchMara = async () => {
    await openGeneral(b);
    await waitFor(b, 'Mara’s Watch in #general', `!!${q(row('mara'))}?.checkVisibility()`, 30000);
    // Busy: back to #general for the next try (Watch is pressed there).
    let first = true;
    await mediaStep(b, 'watching Mara', async () => {
      if (!first) await openGeneral(b);
      first = false;
      await waitFor(b, 'Mara’s Watch in #general', `!!${q(row('mara'))}?.checkVisibility()`, 30000);
      await click(b, row('mara'));
    }, `[...document.querySelectorAll('#room-media .media-tile')].some((f) => f.querySelector('.stream-stop')?.getAttribute('aria-label').includes('Mara') && f.querySelector('video')?.videoWidth > 0)`);
  };
  const tileOf = (name) => `[...document.querySelectorAll('#room-media .media-tile')].find((f) => f.querySelector('.stream-stop')?.getAttribute('aria-label').includes(${JSON.stringify(name)}))`;
  const onGeneral = `document.body.dataset.channelKind === 'text' && ${q('#channel-name')}.textContent === 'general'`;
  // Two streams in one session: Mara from #general, Theo added from the
  // Lounge; stopping Mara keeps the stage and Theo playing on it; stopping
  // Theo, the last, returns to where Theo was watched from: the Lounge,
  // offering to join (merge ruling: WP7's return is each stream's own
  // origin; WP13 went back to the first one's, #general).
  const sessionOfTwo = async (how) => {
    await watchMara();
    await waitFor(b, how + ': watching Mara in the Lounge', `document.body.dataset.channelKind === 'voice' && !!(${tileOf('Mara')})?.querySelector('video')`, 30000);
    const addTheo = `document.querySelector('.voice-stage .share-offer [data-action=watch-stream]') || document.querySelector('#voice-room-${h.channels.lounge} .media-source[data-member-id="${h.members.theo.member_id}"] [data-action=watch-stream]')`;
    await waitFor(b, how + ': Theo’s Watch in the Lounge', `!!(${addTheo})`, 30000);
    await mediaStep(b, how + ': watching both', () => b.evaluate(`(${addTheo}).click()`), `(${tileOf('Theo')})?.querySelector('video')?.videoWidth > 0 && document.querySelectorAll('#room-media .media-tile video').length === 2`);
    await b.evaluate(`(${tileOf('Mara')}).querySelector('.stream-stop').click()`);
    assert.equal(await b.evaluate(`!(${tileOf('Mara')}) && document.body.dataset.channelKind`), 'voice', how + ': stopping one of two keeps the stage');
    // Theo keeps playing, on screen.
    const frames = await b.evaluate(`(${tileOf('Theo')}).querySelector('video').getVideoPlaybackQuality().totalVideoFrames`);
    await waitFor(b, how + ': Theo still playing on the stage', `document.body.dataset.channelKind === 'voice' && (${tileOf('Theo')}).checkVisibility() && (${tileOf('Theo')}).querySelector('video').getVideoPlaybackQuality().totalVideoFrames > ${frames + 10}`, 20000);
    await b.evaluate(`(${tileOf('Theo')}).querySelector('.stream-stop').click()`);
    await waitFor(b, how + ': the last stopped stays on the Lounge (where it was watched from), offering to join', `document.body.dataset.channelKind === 'voice' && ${q('#channel-name')}.textContent === 'Lounge' && !${q('#room-media .media-tile')} && !!(${q('[data-action=show-join]')} || ${q('.join-prompt')})`);
  };
  await sessionOfTwo('phone');
  // Watch Mara from #general, then Stop watching: back to #general.
  await watchMara();
  await waitFor(b, 'watching in the Lounge', `document.body.dataset.channelKind === 'voice' && !!${q('#room-media .media-tile video')} && ${q('.viewer-bar')}.checkVisibility()`, 30000);
  await click(b, '.viewer-bar [data-action=stop-watching]');
  await waitFor(b, 'Stop watching returns to #general', `document.body.dataset.channelKind === 'text' && ${q('#channel-name')}.textContent === 'general'`);
  assert.equal(await b.evaluate('document.body.dataset.call'), 'none', 'no call joined');
  // Watch Theo from #general (/watch), then his stream ends: back to #general.
  let typed = false;
  await mediaStep(b, 'watching Theo', async () => {
    if (typed) await openGeneral(b);
    typed = true;
    await b.evaluate(`(() => { const m = ${q('#message')}; m.value = '/watch theo'; m.dispatchEvent(new Event('input', { bubbles: true })); ${q('#compose-form')}.requestSubmit(); })()`);
  }, `document.body.dataset.channelKind === 'voice' && [...document.querySelectorAll('#room-media .media-tile')].some((f) => f.querySelector('.stream-stop')?.getAttribute('aria-label').includes('Theo') && f.querySelector('video')?.videoWidth > 0)`);
  await theoShare(false);
  await waitFor(b, 'the stream ending returns to #general', `document.body.dataset.channelKind === 'text' && ${q('#channel-name')}.textContent === 'general'`, 30000);
  await theoShare(true);
  // In the stream's own call, Stop watching stays on the call's stage.
  await joinLounge(b);
  await watchMara();
  await waitFor(b, 'watching in the call', `document.body.dataset.channelKind === 'voice' && !!${q('#room-media .media-tile video')}`, 30000);
  await click(b, '#room-media .stream-stop');
  await waitFor(b, 'stream closed', `!${q('#room-media .media-tile video')}`);
  assert.equal(await b.evaluate('document.body.dataset.channelKind'), 'voice', 'in that room’s call: its stage stays');
  await click(b, '.call-dock [data-action=dock-leave]');
  await waitFor(b, 'left', "document.body.dataset.call === 'none'");
  // Desktop: the same rules.
  await device(b, 1440, 900, false);
  await sessionOfTwo('desktop');
  await watchMara();
  await waitFor(b, 'desktop: watching', `document.body.dataset.channelKind === 'voice' && !!${q('#room-media .media-tile video')}`, 30000);
  await click(b, '#room-media .stream-stop');
  await waitFor(b, 'desktop: back to #general', `document.body.dataset.channelKind === 'text' && ${q('#channel-name')}.textContent === 'general'`);
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  await theoGone();
  return 'Watch from #general: Stop watching and the stream ending return to #general (phone and desktop); with two streams only the last one does, the other keeps playing on the stage; in the room’s call the stage stays';
});

// ------------------------------------------------------ streams in two rooms
const tileOf = (name) => `[...document.querySelectorAll('#room-media .media-tile')].find((f) => f.querySelector('.stream-stop')?.getAttribute('aria-label').includes(${JSON.stringify(name)}))`;
// A member's LIVE tag in the room's occupant list (it presses the room's
// Watch or Stop watching).
const sidebarTag = (room, member) => `#voice-room-${h.channels[room]} .occupant-live-tag[data-member-id="${h.members[member].member_id}"]`;
// Stop watching sits 12 px in from the picture's corner. On a picture 420 px
// wide or narrower it is a 44 px icon in the corner, 8 px in, so six targets
// fit (O3): the label is hidden there, so its name is checked too.
function assertStop(stop, inset, label, say) {
  const px = stop.picture <= 420 ? 8 : 12;
  assert.ok(Math.abs(inset.left - px) <= 0.5 && Math.abs(inset.bottom - px) <= 0.5, label + ': Stop watching ' + px + ' px from the picture’s left and bottom ' + say);
  assert.ok(stop.w >= 44 && stop.h >= 44 && /^Stop watching /.test(stop.name), label + ': Stop watching keeps its 44 px target and its name ' + say);
}
const STOP_FACTS = (tile) => `((t) => { const s = t.querySelector('.stream-stop'), r = s.getBoundingClientRect(); return { picture: t.querySelector('.stream-picture').getBoundingClientRect().width, w: r.width, h: r.height, name: s.getAttribute('aria-label') || s.textContent.trim() }; })(${tile})`;

// A stream's picture against the safe-area insets (CDP
// Emulation.setSafeAreaInsetsOverride): every control and pill on it inside
// them, and Stop watching 12 px in from the picture's left and bottom (the
// mockup's .ov.bl), counted from the inset where the picture reaches under
// it. `filled`: the stream fills the screen (data-fill, data-stream-fill).
async function assertInsets(b, name, insets, label, filled) {
  const got = await b.evaluate(`(() => {
    const tile = ${tileOf(name)}, v = tile.querySelector('video').getBoundingClientRect();
    const out = [...tile.querySelectorAll('.stream-picture :is(.ov.tl, .ov.tr) > *, .stream-picture .ov.br > button')].filter((x) => x.checkVisibility()).map((x) => {
      const r = x.getBoundingClientRect();
      return { what: x.getAttribute('aria-label') || x.className, r: [r.left, r.top, r.right, r.bottom].map(Math.round) };
    });
    const bad = out.filter(({ r }) => r[0] < ${insets.left} || r[1] < ${insets.top} || r[2] > innerWidth - ${insets.right} || r[3] > innerHeight - ${insets.bottom});
    const s = tile.querySelector('.stream-stop').getBoundingClientRect();
    const fs = document.fullscreenElement;
    return { count: out.length, bad, size: [innerWidth, innerHeight],
      stop: { left: Math.round((s.left - Math.max(v.left, ${insets.left})) * 10) / 10, bottom: Math.round((Math.min(v.bottom, innerHeight - ${insets.bottom}) - s.bottom) * 10) / 10 },
      facts: ${STOP_FACTS('tile')},
      fill: tile.dataset.fill === 'true' && document.body.dataset.streamFill === 'true', fullscreen: fs ? (fs === tile ? 'the tile' : fs.className) : null };
  })()`);
  const say = label + ' ' + JSON.stringify(insets) + ' ' + JSON.stringify(got);
  assert.equal(got.fill, filled, label + ': ' + (filled ? 'marked filling the screen (data-fill)' : 'not filling the screen') + ' ' + say);
  assert.ok(got.count >= 5, label + ': the picture’s controls and pills (' + got.count + ')');
  assert.deepEqual(got.bad, [], label + ': every control and pill inside the safe-area insets ' + say);
  assertStop(got.facts, got.stop, label + ' (in from the picture or the inset)', say);
  return got;
}
const playing = (name) => `(${tileOf(name)})?.querySelector('video')?.videoWidth > 0 && (${tileOf(name)}).checkVisibility()`;
const inRoom = (name) => `document.body.dataset.channelKind === 'voice' && ${q('#channel-name')}.textContent === ${JSON.stringify(name)}`;
const ON_GENERAL = `document.body.dataset.channelKind === 'text' && ${q('#channel-name')}.textContent === 'general'`;
// What a person does: the element (a selector, or { expr }) scrolled into
// view and settled, then a tap (touch emulation) or a mouse click at its
// centre, which must land on it (not on something covering it).
async function press(b, sel, label = sel) {
  const expr = typeof sel === 'string' ? q(sel) : sel.expr;
  let last = null;
  await until(label + ' settled on screen', async () => {
    const r = await b.evaluate(`(() => {
      const el = ${expr};
      if (!el?.checkVisibility() || el.disabled) return null;
      el.scrollIntoView({ block: 'nearest', inline: 'nearest' });
      const r = el.getBoundingClientRect(), x = r.left + r.width / 2, y = r.top + r.height / 2;
      const hit = document.elementFromPoint(x, y);
      return hit && (hit === el || el.contains(hit)) ? [Math.round(x), Math.round(y)].join() : null;
    })()`);
    const ok = r && r === last;
    last = r;
    return ok;
  }, 20000).catch(async (e) => { throw Error(e.message + ' ' + await b.evaluate(`(() => { const el = ${expr}; if (!el) return 'missing'; const r = el.getBoundingClientRect(), hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2); return JSON.stringify({ visible: el.checkVisibility(), disabled: el.disabled, at: [r.left, r.top, r.right, r.bottom].map(Math.round), hit: hit && (hit.localName + '.' + String(hit.className).split(' ').join('.') + (hit.dataset.action ? '[' + hit.dataset.action + ']' : '')), size: [innerWidth, innerHeight] }); })()`)); });
  const [x, y] = last.split(',').map(Number);
  if (await b.evaluate("matchMedia('(pointer: coarse)').matches")) {
    await b.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y }] });
    await b.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  } else {
    await b.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
    await b.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 });
    await b.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 });
  }
}
// The sidebar as a person reaches it: on a phone, from the call screen Back
// to chat first (the screen has no drawer button), then the channel drawer
// opened with its button, then the control in it.
async function fromSidebar(b, sel, label) {
  if (await b.evaluate("document.body.dataset.layout === 'phone' && document.body.dataset.navOpen !== 'true'")) {
    if (await b.evaluate(`!${q('#nav-toggle')}.checkVisibility()`)) {
      await press(b, '#call-back', 'Back to chat');
      await waitFor(b, 'back in the chat', `document.body.dataset.channelKind === 'text' && ${q('#nav-toggle')}.checkVisibility()`);
    }
    await press(b, '#nav-toggle', 'the channel drawer button');
    await waitFor(b, 'the channel drawer open', "document.body.dataset.navOpen === 'true'");
  }
  // Watching folds the channel list into the rail on a desktop (rc.3, W14):
  // Show channels brings it back.
  if (await b.evaluate("document.body.dataset.navFolded === 'true'")) {
    await press(b, '#nav-toggle', 'Show channels');
    await waitFor(b, 'the channel list shown', `document.body.dataset.navFolded === 'false' && ${q('#navigation')}.checkVisibility()`);
  }
  await press(b, sel, label);
}
// A member's go-live row in #general: its Watch (also shows a stream
// already watched).
const chatWatch = (room, member) => `[...document.querySelectorAll('#feed .ev[data-room="${h.channels[room]}"][data-member="${h.members[member].member_id}"] .ev-watch')].find((x) => x.checkVisibility())`;
// Watch Mara from #general's go-live row (taken again after a busy host).
async function watchMaraFromGeneral(b, label) {
  const row = `#feed .ev[data-room="${h.channels.lounge}"][data-member="${h.members.mara.member_id}"] .ev-watch`;
  let first = true;
  await mediaStep(b, label + ': watching Mara from #general', async () => {
    await openGeneral(b);
    if (!first) await wait(500);
    first = false;
    await waitFor(b, 'Mara’s Watch in #general', `!!${q(row)}?.checkVisibility()`, 30000);
    await press(b, row, 'Mara’s Watch');
  }, `${inRoom('Lounge')} && ${playing('Mara')}`);
}

// Sol's fifth-round repro: streams in two rooms, the phone turned sideways.
// Mara watched from #general, Back to chat, Theo watched from the drawer
// (Squad up); sideways Theo fills the screen with a switch to Mara, which
// opens the Lounge with Mara filling it, and back. Also upright with the
// fill button, in element fullscreen and filling the window.
section('cross-room-switch', async () => {
  await theoLive(h.channels.squad);
  const b = await open('cross-room-switch', { media: true });
  const filling = (name) => `document.body.dataset.streamFill === 'true' && (${tileOf(name)})?.dataset.fill === 'true' && (${tileOf(name)}).checkVisibility()`;
  const switchTo = (from, to) => `(${tileOf(from)})?.querySelector('.tile-next:not([hidden])')?.getAttribute('aria-label') === ${JSON.stringify('Show ' + to + '’s stream')}`;
  const steps = [];
  // Across and back: the switch opens the other room, the screen stays filled.
  const across = async (how, from, fromRoom, to, toRoom, still = 'true') => {
    await waitFor(b, `${how}: ${from} fills the screen with a switch to ${to}`, `${inRoom(fromRoom)} && ${filling(from)} && ${switchTo(from, to)}`, 20000);
    await press(b, '#room-media .media-tile[data-fill="true"] .tile-next',`${how}: the switch to ${to}`);
    await waitFor(b, `${how}: ${to} fills the screen in ${toRoom}`, `${inRoom(toRoom)} && ${filling(to)} && ${playing(to)} && ${switchTo(to, from)} && ${still}`, 20000);
    steps.push(`${how}: ${from} → ${to}`);
  };
  await watchMaraFromGeneral(b, 'phone');
  await press(b, '#call-back', 'Back to chat');
  await waitFor(b, 'back in #general', ON_GENERAL);
  await mediaStep(b, 'Theo watched from the drawer', () => fromSidebar(b, sidebarTag('squad', 'theo'), 'Theo’s LIVE tag'), `${inRoom('Squad up')} && ${playing('Theo')}`);
  // Sideways (the exact repro).
  await device(b, 844, 390, true);
  await across('sideways', 'Theo', 'Squad up', 'Mara', 'Lounge');
  await across('sideways', 'Mara', 'Lounge', 'Theo', 'Squad up');
  // Upright: both streams still watched, the stage on Squad up.
  await device(b, 390, 844, true);
  await waitFor(b, 'upright: Theo’s tile, no fill', `${inRoom('Squad up')} && document.body.dataset.streamFill !== 'true' && ${playing('Theo')}`, 20000);
  // The fill button in element fullscreen (a real tap grants it).
  await press(b, `#room-media .media-tile:not([hidden]) [data-stream-action=full]`, 'Theo’s fill button');
  await waitFor(b, 'fullscreen', '!!document.fullscreenElement', 20000);
  const fullscreen = "!!document.fullscreenElement && document.fullscreenElement.contains(document.querySelector('#room-media .media-tile[data-fill=\"true\"]'))";
  await across('fullscreen', 'Theo', 'Squad up', 'Mara', 'Lounge', fullscreen);
  await across('fullscreen', 'Mara', 'Lounge', 'Theo', 'Squad up', fullscreen);
  await press(b, '#room-media .media-tile[data-fill="true"] [data-stream-action=full]', 'leave fullscreen');
  await waitFor(b, 'fullscreen left', "!document.fullscreenElement && document.body.dataset.streamFill !== 'true'", 20000);
  // The fill button without element fullscreen: the stream fills the window.
  await b.evaluate("Object.defineProperty(Element.prototype, 'requestFullscreen', { value: undefined, configurable: true }); 0");
  await press(b, `#room-media .media-tile:not([hidden]) [data-stream-action=full]`, 'Theo’s fill button (window)');
  await across('window fill', 'Theo', 'Squad up', 'Mara', 'Lounge', '!document.fullscreenElement');
  await press(b, '#room-media .media-tile[data-fill="true"] [data-stream-action=full]', 'unfill');
  await waitFor(b, 'the window fill ended', "document.body.dataset.streamFill !== 'true'", 20000);
  // Both still watched: Mara stopped on the stage shows Theo in Squad up;
  // stopping him, the last, returns to #general.
  const stopShown = (name) => press(b, { expr: `(${tileOf(name)})?.querySelector('.stream-stop')` }, name + '’s Stop watching');
  await stopShown('Mara');
  await waitFor(b, 'Theo shown in Squad up', `${inRoom('Squad up')} && ${playing('Theo')}`, 20000);
  await stopShown('Theo');
  await waitFor(b, 'both stopped, back in #general', `${ON_GENERAL} && !document.querySelector('#room-media .media-tile video')`, 20000);
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return 'streams in two rooms: ' + steps.join('; ') + '; the switch opens the other stream’s room and keeps the screen filled';
});

// Sol's sixth-round repro: the stream filling the screen ends. Mara watched
// from #general, Back to chat, Theo from the drawer (Squad up), upright;
// Theo's fill button, then Theo stops sharing: Mara is shown in the Lounge
// still filling the screen (her video the whole 390 × 844, not a 16:9 tile),
// in element fullscreen and filling the window. Stopping her, the last,
// ends the fill (and fullscreen) and returns to #general.
section('fill-ends', async () => {
  await theoLive(h.channels.squad);
  const b = await open('fill-ends', { media: true });
  const fills = (name) => `document.body.dataset.streamFill === 'true' && (${tileOf(name)})?.dataset.fill === 'true' && (() => {
    const v = (${tileOf(name)}).querySelector('video').getBoundingClientRect();
    return v.left <= 1 && v.top <= 1 && v.width >= innerWidth - 1 && v.height >= innerHeight - 1;
  })()`;
  const videoSize = (name) => b.evaluate(`(() => { const v = (${tileOf(name)})?.querySelector('video')?.getBoundingClientRect(); return v ? Math.round(v.width) + ' × ' + Math.round(v.height) : 'no video'; })() + ' in ' + innerWidth + ' × ' + innerHeight + (document.fullscreenElement ? ', fullscreen' : '')`);
  const done = [];
  for (const mode of ['fullscreen', 'window']) {
    const inMode = mode === 'fullscreen' ? '!!document.fullscreenElement' : '!document.fullscreenElement';
    await watchMaraFromGeneral(b, mode);
    await press(b, '#call-back', 'Back to chat');
    await waitFor(b, mode + ': back in #general', ON_GENERAL);
    await mediaStep(b, mode + ': Theo watched from the drawer', () => fromSidebar(b, sidebarTag('squad', 'theo'), 'Theo’s LIVE tag'), `${inRoom('Squad up')} && ${playing('Theo')}`);
    // Without element fullscreen (as iPhone Safari), the fill button fills the window.
    if (mode === 'window') await b.evaluate("Object.defineProperty(Element.prototype, 'requestFullscreen', { value: undefined, configurable: true }); 0");
    await press(b, { expr: `(${tileOf('Theo')})?.querySelector('[data-stream-action=full]')` }, mode + ': Theo’s fill button');
    await waitFor(b, mode + ': Theo fills the screen', `${inMode} && ${fills('Theo')}`, 20000);
    await theoShare(false);
    try {
      await waitFor(b, mode + ': Theo stopped sharing, Mara fills the screen in the Lounge', `${inRoom('Lounge')} && !(${tileOf('Theo')}) && ${playing('Mara')} && ${inMode} && ${fills('Mara')}`, 30000);
    } catch (e) {
      throw Error(e.message + ': Mara’s video ' + await videoSize('Mara'));
    }
    done.push(mode + ' (' + await videoSize('Mara') + ')');
    await theoShare(true);
    await press(b, { expr: `(${tileOf('Mara')})?.querySelector('.stream-stop')` }, mode + ': Mara’s Stop watching');
    await waitFor(b, mode + ': the last stop ends the fill, back in #general', `${ON_GENERAL} && !document.fullscreenElement && document.body.dataset.streamFill !== 'true' && !document.querySelector('#room-media .media-tile')`, 20000);
  }
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return 'Theo filling the screen stops sharing: Mara fills it in the Lounge, ' + done.join(' and ') + '; her stop, the last, ends the fill and fullscreen, back to #general';
});

// The keyboard model v2 (mobile.mjs) against every scenario Sol has given
// (rounds 6–11), one row each. A row is a phone in a call, back in the
// chat, typing in the composer: it starts with the field left at its first
// size (the page records that orientation's closed baseline; `seed` shows
// other sizes first, unfocused, so their orientation has a baseline too),
// then focuses the field: by a tap (a touch, which opens the keyboard at
// once), with `keys` by focus() alone (a hardware keyboard: closed), or
// with `titleTab` a tap on the channel title, Attach focused and a trusted
// Shift+Tab into the composer (closed: the touch was elsewhere). `exact`
// rows assert nothing between that and their first step (Sol's sequences
// as given). Each step resizes the page (the visible size and the whole
// screen, which gives the screen's orientation; the page's orientation is
// the viewport's) and says whether the keyboard is open: the header chip,
// the composer's chips folded into +, no pill, focus kept; or closed: the
// pill and the chips back, focus kept. `tap` presses the field first,
// `after` waits that long first, `from` starts from that size, `via`
// passes through that size first (a turn's own transient sizes).
// Baselines are per orientation for the whole browser, so a row that needs
// none sideways comes before any row that seeds one.
// Rewritten to v2 (the orchestrator's ruling) from rounds 6–7: a turn never
// changes the state, and with no sideways baseline yet nothing closes by
// height, so "turned straight to the whole screen" and "sideways at the
// whole height" stay open (rows 6, 7); rows that close sideways seed that
// orientation's baseline (rounds 8, 9 B, 10 B, 10 C); a tap opens at once,
// before any shrink.
const KEYBOARD_ROWS = {
  'keyboard-turn': [
    { name: 'round 6: turned the first time with the keyboard open (375 × 667, no bars)', start: [375, 667], steps: [
      ['upright, keyboard open', 'open', [375, 407], [375, 667]],
      ['turned the first time, keyboard still open', 'open', [667, 220], [667, 375]],
      ['turned back, keyboard open', 'open', [375, 407], [375, 667]],
      ['turned again, keyboard open', 'open', [667, 220], [667, 375]],
      ['sideways at the whole height, focus kept: still open (no sideways baseline yet, v2)', 'open', [667, 375], [667, 375]],
      ['turned back upright at the whole height: dismissed, closed', 'closed', [375, 667], [375, 667]],
      ['sideways, keyboard open again (the field tapped)', 'open', [667, 220], [667, 375], { tap: true }],
      ['upright, keyboard open again', 'open', [375, 407], [375, 667]],
    ] },
    { name: 'round 7: turned straight to the whole screen (360 × 640, no bars)', start: [360, 640], steps: [
      ['upright, keyboard open', 'open', [360, 380], [360, 640]],
      ['turned straight to the whole screen: still open (a turn changes nothing, v2)', 'open', [640, 360], [640, 360]],
      ['then sideways, keyboard up (the field tapped)', 'open', [640, 200], [640, 360], { tap: true }],
      ['turned back with it open', 'open', [360, 380], [360, 640]],
      ['upright, keyboard closed', 'closed', [360, 640], [360, 640]],
    ] },
  ],
  'keyboard-chrome': [
    // Round 8: the browser's bars 0, 47 and 56 px; turned with the keyboard
    // still open, or dismissed with the turn (at the sideways baseline).
    ...[
      [[360, 640], 0, false], [[384, 654], 0, true],
      [[370, 660], 47, false], [[375, 667], 47, true, 380, 330],
      [[352, 626], 56, false], [[380, 676], 56, true],
    ].map(([[W, H], bars, closedByTurn, kbUp = H - bars - 287, side = W - bars]) => ({
      name: 'round 8: ' + W + ' × ' + H + ', bars ' + bars + ' px, ' + (closedByTurn ? 'closed by the turn' : 'open through the turn') + (W === 375 ? ' (Sol’s numbers)' : ''),
      start: [W, H - bars], screen: [W, H], seed: [[[H, side], [H, W]]],
      steps: [
        ['upright, keyboard open', 'open', [W, kbUp], [W, H]],
        ...(closedByTurn ? [
          ['turned, the keyboard dismissed with the turn: closed', 'closed', [H, side], [H, W]],
          ['sideways, keyboard opened (the field tapped)', 'open', [H, side - 155], [H, W], { tap: true }],
        ] : [
          ['turned, keyboard still open', 'open', [H, side - 155], [H, W]],
          ['sideways, keyboard closed', 'closed', [H, side], [H, W]],
          ['sideways, keyboard open again (the field tapped)', 'open', [H, side - 155], [H, W], { tap: true }],
        ]),
        ['turned back, keyboard open', 'open', [W, kbUp], [W, H]],
        ['upright, keyboard closed', 'closed', [W, H - bars], [W, H]],
      ],
    })),
    // Round 9, repro A: no keyboard (the field focused by a hardware key),
    // the window made shorter (390 × 844 → 390 × 650): a window, not a
    // keyboard; back to full; then the field tapped and the keyboard up.
    { name: 'round 9 A: a window resized while typing (390 × 844)', start: [390, 844], keys: true, steps: [
      ['a shorter window, 2 s after the focus: no keyboard', 'closed', [390, 650], [390, 844], { after: 2000 }],
      ['the whole window again: no keyboard', 'closed', [390, 844], [390, 844]],
      ['a shorter window again, later still: no keyboard', 'closed', [390, 600], [390, 844], { after: 2000 }],
      ['the window back, the field tapped, the keyboard up', 'open', [390, 520], [390, 844], { tap: true, from: [390, 844] }],
      ['keyboard closed', 'closed', [390, 844], [390, 844]],
    ] },
  ],
  'keyboard-asym': [
    // Round 9, repro B: tall bars upright (375 × 523 of 375 × 667), the
    // keyboard open (375 × 270), turned with it still open (667 × 175 of
    // 667 × 375): still open; then closed sideways, turned back closed,
    // opened upright, turned with it open, turned back.
    { name: 'round 9 B: bars 144 px upright, turned with the keyboard open (Sol’s numbers)', start: [375, 523], screen: [375, 667], seed: [[[667, 343], [667, 375]]], steps: [
      ['upright, keyboard open', 'open', [375, 270], [375, 667]],
      ['turned with it still open', 'open', [667, 175], [667, 375]],
      ['turned back with it open', 'open', [375, 270], [375, 667]],
      ['turned again with it open', 'open', [667, 175], [667, 375]],
      ['sideways, keyboard closed (bars 32 px)', 'closed', [667, 343], [667, 375]],
      ['turned back, keyboard closed', 'closed', [375, 523], [375, 667]],
      ['upright, keyboard open again (the field tapped)', 'open', [375, 270], [375, 667], { tap: true }],
      ['upright, keyboard closed', 'closed', [375, 523], [375, 667]],
    ] },
    // Round 10, repro B: the keyboard open upright on a 430 × 932 screen,
    // turned to 932 × 302 with it dismissed by the turn (the sideways
    // baseline): closed; then opened sideways by a tap, turned back open,
    // closed.
    { name: 'round 10 B: turned with the keyboard dismissed, 128 px of bars (430 × 932)', start: [430, 872], screen: [430, 932], seed: [[[932, 302], [932, 430]]], steps: [
      ['upright, keyboard open', 'open', [430, 580], [430, 932]],
      ['turned to 932 × 302, the keyboard dismissed by the turn', 'closed', [932, 302], [932, 430]],
      ['sideways, keyboard opened (the field tapped)', 'open', [932, 140], [932, 430], { tap: true }],
      ['turned back with it open', 'open', [430, 580], [430, 932]],
      ['upright, keyboard closed', 'closed', [430, 872], [430, 932]],
    ] },
  ],
  'keyboard-settle': [
    // Round 10, repro C: the keyboard open upright, turned through a brief
    // 932 × 392 (the keyboard laid out again) to 932 × 220 with it shown:
    // open; then turned through 932 × 220 to 932 × 392 with it dismissed.
    { name: 'round 10 C: turned through a brief 932 × 392 to the keyboard at 932 × 220', start: [430, 872], screen: [430, 932], seed: [[[932, 392], [932, 430]]], steps: [
      ['upright, keyboard open', 'open', [430, 520], [430, 932]],
      ['turned through 932 × 392 to 932 × 220: keyboard open', 'open', [932, 220], [932, 430], { via: [932, 392], after: 1600 }],
      ['turned back with it open', 'open', [430, 520], [430, 932]],
      ['turned again through 932 × 220 to 932 × 392, the keyboard dismissed: closed', 'closed', [932, 392], [932, 430], { via: [932, 220] }],
      ['turned back, keyboard closed', 'closed', [430, 872], [430, 932]],
    ] },
    // Round 10, repro A: a hardware keyboard (the composer focused with no
    // touch) on a 430 × 932 screen, the split window made shorter (430 ×
    // 872 → 430 × 704) right after the focus: a window, the pill stays;
    // the window back; then the field tapped and the keyboard up.
    { name: 'round 10 A: hardware keys, a split window shortened right after the focus (430 × 932)', start: [430, 872], screen: [430, 932], keys: true, steps: [
      ['the window 430 × 704 right after the focus: no keyboard', 'closed', [430, 704], [430, 932]],
      ['the window back: no keyboard', 'closed', [430, 872], [430, 932]],
      ['the field tapped, the keyboard up', 'open', [430, 520], [430, 932], { tap: true }],
      ['keyboard closed', 'closed', [430, 872], [430, 932]],
    ] },
  ],
  'keyboard-v2': [
    { name: 'small keyboard shrink and restore', start: [430, 872], screen: [430, 932], steps: [
      ['50 px shorter while tapped', 'open', [430, 822], [430, 932]],
      ['restored with focus retained', 'closed', [430, 872], [430, 932]],
    ] },
    // Round 11, Sol's blocker 1: a 393 × 852 screen (standalone: no bars),
    // the composer tapped and the keyboard up (393 × 508), turned to an
    // 852 × 393 screen settling at 852 × 244 with the keyboard still shown,
    // no sideways baseline yet; 500 ms later the focused composer tapped at
    // the same height: open throughout.
    { name: 'round 11, 1: standalone 393 × 852, turned to 852 × 244 with the keyboard still up', start: [393, 852], screen: [393, 852], exact: true, steps: [
      ['upright, the keyboard up at 393 × 508', 'open', [393, 508], [393, 852]],
      ['turned, settled at 852 × 244 with the keyboard still up', 'open', [852, 244], [852, 393]],
      ['the focused composer tapped again 500 ms later, the same height', 'open', [852, 244], [852, 393], { tap: true, after: 500 }],
      ['turned back with it up', 'open', [393, 508], [393, 852]],
      ['upright, the keyboard dismissed', 'closed', [393, 852], [393, 852]],
    ] },
    // Round 11, Sol's blocker 2 (second half): a tap, and the keyboard's
    // geometry only 1.62 s later: open (no time window); a tap on the
    // focused field opens it at once, before any shrink.
    { name: 'round 11, 4: the keyboard 1.62 s after the tap (430 × 932)', start: [430, 872], screen: [430, 932], exact: true, steps: [
      ['the keyboard up 1.62 s after the tap (430 × 580): open', 'open', [430, 580], [430, 932], { after: 1620 }],
      ['the keyboard dismissed: closed', 'closed', [430, 872], [430, 932]],
      ['the focused field tapped, the view unchanged: open at once', 'open', [430, 872], [430, 932], { tap: true }],
      ['the keyboard up', 'open', [430, 580], [430, 932]],
      ['the keyboard dismissed again: closed', 'closed', [430, 872], [430, 932]],
    ] },
    // Round 11, Sol's blocker 2: the channel title tapped (a touch, not in a
    // text field), Attach focused, a trusted Shift+Tab into the composer,
    // the split window made 430 × 704 at once: closed, the pill stays.
    { name: 'round 11, 3: the title tapped, Shift+Tab into the composer, a split window 430 × 704', start: [430, 872], screen: [430, 932], titleTab: true, steps: [
      ['the window shortened to 430 × 704: no keyboard', 'closed', [430, 704], [430, 932]],
      ['the window back: no keyboard', 'closed', [430, 872], [430, 932]],
      ['the field tapped, the keyboard up', 'open', [430, 580], [430, 932], { tap: true }],
      ['the keyboard dismissed', 'closed', [430, 872], [430, 932]],
    ] },
    // Round 11, Sol's blocker 1 (second sequence): a fresh sideways baseline
    // (932 × 430), the composer tapped upright while closed, the phone
    // turned as the keyboard comes up, straight to 932 × 220: open.
    { name: 'round 11, 2: tapped upright, turned as the keyboard rises to 932 × 220', start: [430, 872], screen: [430, 932], seed: [[[932, 430], [932, 430]]], exact: true, steps: [
      ['turned as the keyboard comes up, to 932 × 220', 'open', [932, 220], [932, 430]],
      ['turned back with it up', 'open', [430, 580], [430, 932]],
      ['upright, the keyboard dismissed', 'closed', [430, 872], [430, 932]],
    ] },
  ],
};
// A trusted Shift+Tab (hardware keys).
async function shiftTab(b) {
  for (const type of ['rawKeyDown', 'keyUp']) await b.send('Input.dispatchKeyEvent', { type, modifiers: 8, key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
}
async function keyboardSection(name) {
  const b = await open(name, { width: 375, height: 667, media: true });
  await joinLounge(b);
  await press(b, '#call-back', 'Back to chat');
  await waitFor(b, 'the chat with the call pill', `document.body.dataset.channelKind === 'text' && ${q('#call-pill')}.checkVisibility()`);
  await b.evaluate(`(() => { const m = ${q('#message')}; m.value = 'turning the phone'; m.dispatchEvent(new Event('input', { bubbles: true })); })()`);
  const typing = `document.activeElement?.id === 'message'`;
  const STATE = {
    open: `${typing} && document.body.dataset.keyboard === 'open' && ${q('#call-chip')}.checkVisibility() && !${q('#call-pill')}.checkVisibility() && ${q('#attach')}.checkVisibility() && !${q('#gif-btn')}.checkVisibility() && ${q('#compose-more')}.checkVisibility()`,
    closed: `${typing} && document.body.dataset.keyboard === 'closed' && !${q('#call-chip')}.checkVisibility() && ${q('#call-pill')}.checkVisibility() && ${q('#attach')}.checkVisibility()`,
  };
  const state = () => b.evaluate(`JSON.stringify({ keyboard: document.body.dataset.keyboard, chip: ${q('#call-chip')}.checkVisibility(), pill: ${q('#call-pill')}.checkVisibility(), attach: ${q('#attach')}.checkVisibility(), focus: document.activeElement?.id, vv: [visualViewport.width, visualViewport.height], screen: [screen.width, screen.height], orientation: screen.orientation?.type, landscape: matchMedia('(orientation: landscape)').matches })`);
  // The page has measured this size: a frame after the resize, twice.
  const measured = () => b.evaluate('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
  const done = [];
  // NOISE_KEYBOARD_ROWS=<text>: only the rows whose name contains it (a proof, row by row).
  const only = process.env.NOISE_KEYBOARD_ROWS;
  for (const row of KEYBOARD_ROWS[name].filter((r) => !only || r.name.includes(only))) {
    const [W, H] = row.start, screenSize = row.screen || row.start;
    await b.evaluate(`${q('#message')}.blur()`);
    for (const [view, whole] of row.seed || []) { await device(b, view[0], view[1], true, whole); await measured(); }
    await device(b, W, H, true, screenSize);
    await measured();
    await waitFor(b, row.name + ': no keyboard', `document.body.dataset.keyboard === 'closed' && ${q('#call-pill')}.checkVisibility()`);
    if (row.keys) await b.evaluate(`${q('#message')}.focus()`);
    else if (row.titleTab) {
      await press(b, '#channel-name', 'the channel title');
      await b.evaluate(`${q('#attach')}.focus()`);
      for (let i = 0; i < 4 && !(await b.evaluate(typing)); i++) await shiftTab(b);
      assert.ok(await b.evaluate(typing), row.name + ': Shift+Tab reached the composer (' + await b.evaluate('document.activeElement?.id') + ')');
    } else await press(b, '#message', 'the composer');
    await measured();
    if (!row.exact) {
      const first = row.keys || row.titleTab ? 'closed' : 'open';
      await waitFor(b, row.name + ': focused, keyboard ' + first, STATE[first]);
    }
    for (const [label, want, [w, hgt], screenNow, { tap = false, after = 0, from, via } = {}] of row.steps) {
      const what = row.name + ': ' + label;
      if (from) { await device(b, from[0], from[1], true, screenNow); await measured(); }
      if (after) await wait(after);
      if (tap) await press(b, '#message', 'the composer');
      if (via) { await device(b, via[0], via[1], true, screenNow); await measured(); }
      await device(b, w, hgt, true, screenNow);
      try {
        await waitFor(b, what, STATE[want], 10000);
        await wait(600);
        assert.ok(await b.evaluate(STATE[want]), what + ' (after settling)');
      } catch (e) {
        throw Error(e.message + ' ' + await state());
      }
    }
    done.push(row.name);
  }
  await b.evaluate(`${q('#message')}.blur()`);
  await device(b, 375, 667, true);
  await waitFor(b, 'the field left: no keyboard, the pill', `document.body.dataset.keyboard === 'closed' && ${q('#call-pill')}.checkVisibility()`);
  await press(b, '#call-pill-leave', 'the pill’s Leave');
  await waitFor(b, 'left', "document.body.dataset.call === 'none'");
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return done.length + ' rows: ' + done.join('; ');
}
section('keyboard-turn', () => keyboardSection('keyboard-turn'));
section('keyboard-chrome', () => keyboardSection('keyboard-chrome'));
section('keyboard-asym', () => keyboardSection('keyboard-asym'));
section('keyboard-settle', () => keyboardSection('keyboard-settle'));
section('keyboard-v2', () => keyboardSection('keyboard-v2'));

// Sol's seventh-round repro: filling the screen in your own call. In the
// Lounge call, Mara watched on its stage; Back to chat, Theo watched from
// the drawer (Squad up) and filling the screen; the switch to Mara (the
// Lounge), then her Stop watching: the call's stage stays (the return rule),
// so the fill and fullscreen end and the Lounge call screen shows, never an
// empty fullscreen; Theo is still watched. Also: Theo stopped while filling
// the screen, and Theo ending, show Mara filling it in the Lounge; her stop,
// the last, ends the fill. In element fullscreen and filling the window.
section('fill-own-call', async () => {
  await theoLive(h.channels.squad);
  const b = await open('fill-own-call', { media: true });
  const fills = (name) => `document.body.dataset.streamFill === 'true' && (${tileOf(name)})?.dataset.fill === 'true' && (() => {
    const v = (${tileOf(name)}).querySelector('video').getBoundingClientRect();
    return v.left <= 1 && v.top <= 1 && v.width >= innerWidth - 1 && v.height >= innerHeight - 1;
  })()`;
  // The Lounge call screen as itself: not filled, not fullscreen, its
  // controls on screen and nothing covering Leave.
  const callScreen = `${inRoom('Lounge')} && document.body.dataset.callHere === 'true' && !document.fullscreenElement && document.body.dataset.streamFill !== 'true' && (() => {
    const leave = document.querySelector('.call-dock [data-action=dock-leave]');
    if (!leave?.checkVisibility()) return false;
    const r = leave.getBoundingClientRect(), hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    return !!hit && leave.contains(hit);
  })()`;
  const state = () => b.evaluate(`JSON.stringify({ room: ${q('#channel-name')}.textContent, kind: document.body.dataset.channelKind, fullscreen: document.fullscreenElement ? document.fullscreenElement.id || document.fullscreenElement.className || document.fullscreenElement.localName : null, leave: (() => {
    const leave = document.querySelector('.call-dock [data-action=dock-leave]');
    if (!leave?.checkVisibility()) return 'not shown';
    const r = leave.getBoundingClientRect(), hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    return leave.contains(hit) ? 'free' : 'under ' + (hit ? hit.id || hit.className || hit.localName : 'nothing') + ' at ' + Math.round(r.left) + ',' + Math.round(r.top);
  })(), fill: document.body.dataset.streamFill || null, callHere: document.body.dataset.callHere, tiles: [...document.querySelectorAll('#room-media .media-tile')].map((f) => f.querySelector('.stream-stop')?.getAttribute('aria-label') + (f.checkVisibility() ? '' : ' (hidden)')) })`);
  const expect = async (label, cond) => {
    try { await waitFor(b, label, cond, 20000); } catch (e) { throw Error(e.message + ' ' + await state()); }
    await wait(800);
    assert.ok(await b.evaluate(cond), label + ' (after settling) ' + await state());
  };
  await joinLounge(b);
  const done = [];
  // Mara on the Lounge call's stage, Back to chat, Theo from the drawer, his fill button.
  const setup = async (label, inMode) => {
    if (await b.evaluate("document.body.dataset.callHere !== 'true'")) await press(b, '#call-pill-open', 'the call pill');
    await waitFor(b, label + ': the Lounge call screen', "document.body.dataset.callHere === 'true'");
    await mediaStep(b, label + ': Mara watched in the call', () => press(b, OFFER, 'Mara’s Watch on the stage'), `${inRoom('Lounge')} && ${playing('Mara')}`);
    await press(b, '#call-back', 'Back to chat');
    await waitFor(b, label + ': back in #general', ON_GENERAL);
    await mediaStep(b, label + ': Theo watched from the drawer', () => fromSidebar(b, sidebarTag('squad', 'theo'), 'Theo’s LIVE tag'), `${inRoom('Squad up')} && ${playing('Theo')}`);
    await press(b, { expr: `(${tileOf('Theo')})?.querySelector('[data-stream-action=full]')` }, label + ': Theo’s fill button');
    await expect(label + ': Theo fills the screen', `${inMode} && ${fills('Theo')}`);
  };
  // Sol's eighth-round repro: one frame of an empty fullscreen. Every frame
  // from just before a stop (or a stream ending) until the screen settles is
  // sampled: none may be fullscreen, or the stream fill, with no picture in
  // it.
  const sampleFrames = () => b.evaluate(`(() => {
    const frames = window.__frames = [];
    window.__sampling = true;
    const tick = () => {
      const fs = document.fullscreenElement, fill = document.body.dataset.streamFill === 'true';
      const shown = [...document.querySelectorAll('#room-media .media-tile video')].filter((v) => {
        if (!v.checkVisibility() || (fs && !fs.contains(v))) return false;
        const r = v.getBoundingClientRect();
        return r.width > 0 && r.height > 0 && r.right > 0 && r.bottom > 0 && r.left < innerWidth && r.top < innerHeight;
      }).length;
      // Our fullscreen (a tile or the tiles' container), not the whole app's.
      frames.push({ fs: !!fs?.closest('#room-media'), app: !!fs && !fs.closest('#room-media'), fill, shown, t: Math.round(performance.now()) });
      if (window.__sampling) requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  })()`);
  const framesClean = async (label) => {
    const frames = await b.evaluate('window.__sampling = false; window.__frames');
    const empty = frames.filter((f) => (f.fs || f.fill) && f.shown === 0);
    assert.ok(frames.length >= 10, label + ': frames sampled (' + frames.length + ')');
    assert.deepEqual(empty, [], label + ': ' + empty.length + ' of ' + frames.length + ' frames ' + (empty[0]?.fs ? 'fullscreen' : 'filling the screen') + ' with no picture');
    steps.push(label + ': ' + frames.length + ' frames, none empty');
  };
  const steps = [];
  const stop = async (name, label) => {
    await sampleFrames();
    await press(b, { expr: `(${tileOf(name)})?.querySelector('.stream-stop')` }, label + ': ' + name + '’s Stop watching');
  };
  // Sol's ninth- and tenth-round repros: the switch to Mara, then a browser
  // that does not leave fullscreen when asked, and her Stop watching. Her
  // picture stays until the fullscreen has really ended, then the Lounge
  // call screen shows, out of fullscreen; no frame is an empty fullscreen;
  // Theo still watched. The exits: refused once (rejected); an exit whose
  // promise never settles, the fullscreen then ended natively (Esc, the
  // system's back); an exit that settles at once without leaving, the
  // browser allowing it from the next frame on.
  const EXITS = [
    ['the exit refused once', "document.exitFullscreen = function () { delete document.exitFullscreen; window.__exits++; return Promise.reject(new TypeError('refused by the test')); }", null],
    ['the exit never settling, then ended natively', 'document.exitFullscreen = function () { window.__exits++; return new Promise(() => {}); }',
      'delete document.exitFullscreen; Document.prototype.exitFullscreen.call(document).catch(() => {})'],
    ['the exit doing nothing until the next frame', 'document.exitFullscreen = function () { window.__exits++; if (!window.__allowed) { requestAnimationFrame(() => { window.__allowed = true; }); return Promise.resolve(); } delete document.exitFullscreen; return Document.prototype.exitFullscreen.call(document); }', null],
  ];
  for (const [how, fake, native] of EXITS) {
    const label = 'fullscreen, switched to Mara, ' + how + ', her stop';
    await setup(label, '!!document.fullscreenElement');
    await press(b, '#room-media .media-tile[data-fill="true"] .tile-next', label + ': the switch to Mara');
    await expect(label + ': Mara fills the screen in the Lounge', `${inRoom('Lounge')} && !!document.fullscreenElement && ${fills('Mara')}`);
    await b.evaluate(`window.__exits = 0; window.__allowed = false; ${fake}; 0`);
    await stop('Mara', label);
    if (native) {
      // Her picture kept while the exit hangs, then the fullscreen ended.
      await wait(700);
      assert.ok(await b.evaluate(`!!document.fullscreenElement && ${playing('Mara')}`), label + ': her picture kept while the exit hangs ' + await state());
      await b.evaluate(native);
    }
    await expect(label + ': the Lounge call screen, Theo still watched', `${callScreen} && !(${tileOf('Mara')}) && !!(${tileOf('Theo')})`);
    assert.ok(await b.evaluate('window.__exits') >= 1, label + ': the exit was asked for');
    await b.evaluate('delete document.exitFullscreen; 0');
    await framesClean(label + ', from her stop');
    await press(b, '#call-back', 'Back to chat');
    await waitFor(b, label + ': back in #general', ON_GENERAL);
    await fromSidebar(b, sidebarTag('squad', 'theo'), 'Theo’s LIVE tag (Stop watching)');
    await waitFor(b, label + ': nothing watched', "!document.querySelector('#room-media .media-tile')", 20000);
    if (await b.evaluate("document.body.dataset.navOpen === 'true'")) await press(b, '#nav-close', 'Close channels');
    done.push(label + ' → the Lounge call screen');
  }
  for (const mode of ['fullscreen', 'window']) {
    const inMode = mode === 'fullscreen' ? '!!document.fullscreenElement' : '!document.fullscreenElement';
    if (mode === 'window') await b.evaluate("Object.defineProperty(Element.prototype, 'requestFullscreen', { value: undefined, configurable: true }); 0");
    // The repro: switched to Mara (the call's room), then her stop.
    let label = mode + ', switched to Mara, her stop';
    await setup(label, inMode);
    await press(b, '#room-media .media-tile[data-fill="true"] .tile-next', label + ': the switch to Mara');
    await expect(label + ': Mara fills the screen in the Lounge', `${inRoom('Lounge')} && ${inMode} && ${fills('Mara')}`);
    await stop('Mara', label);
    await expect(label + ': the Lounge call screen, Theo still watched', `${callScreen} && !(${tileOf('Mara')}) && !!(${tileOf('Theo')})`);
    await framesClean(label + ', from her stop');
    done.push(label + ' → the Lounge call screen');
    // Theo stopped from the drawer (a phone's sidebar stop keeps the chat).
    await press(b, '#call-back', 'Back to chat');
    await waitFor(b, label + ': back in #general', ON_GENERAL);
    await fromSidebar(b, sidebarTag('squad', 'theo'), 'Theo’s LIVE tag (Stop watching)');
    await waitFor(b, label + ': nothing watched', "!document.querySelector('#room-media .media-tile')", 20000);
    if (await b.evaluate("document.body.dataset.navOpen === 'true'")) await press(b, '#nav-close', 'Close channels');
    // Theo, filling the screen in Squad up, stopped (or ending): Mara fills it in the Lounge.
    label = mode + (mode === 'fullscreen' ? ', Theo stopped while filling' : ', Theo ending while filling');
    await setup(label, inMode);
    if (mode === 'fullscreen') await stop('Theo', label);
    else {
      await sampleFrames();
      await theoShare(false);
    }
    await expect(label + ': Mara fills the screen in the Lounge', `${inRoom('Lounge')} && !(${tileOf('Theo')}) && ${playing('Mara')} && ${inMode} && ${fills('Mara')}`);
    await framesClean(label + ', from Theo’s ' + (mode === 'fullscreen' ? 'stop' : 'end'));
    if (mode !== 'fullscreen') await theoShare(true);
    await stop('Mara', label);
    await expect(label + ': the last stop, the Lounge call screen', `${callScreen} && !document.querySelector('#room-media .media-tile')`);
    await framesClean(label + ', from Mara’s stop, the last');
    done.push(label + ' → Mara fills the Lounge; her stop → the call screen');
  }
  await press(b, '.call-dock [data-action=dock-leave]', 'Leave');
  await waitFor(b, 'left', "document.body.dataset.call === 'none'");
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return 'in the Lounge call: ' + done.join('; ') + '; every frame from each stop: ' + steps.join('; ');
});

// The phone call screen against the mockup (mobile, mctl, mph, kb) and
// Sol's seventh-round repros: the header's actions are Invite then More in
// #general during a call and on the Lounge watch screen (Members under More);
// the six call controls in one row at 390, 375 and 320 px wide, none under
// 44 px, Leave last; typing in the room chat with Mara watched (375 × 340
// of 375 × 667) Send is on top (hit-tested); the voice controls opened at
// 667 × 375 and the phone turned to 390 × 844 stay wholly on screen.
section('call-screen', async () => {
  const b = await open('call-screen', { media: true });
  // The header's actions right of the room: in a text channel Invite and
  // More; on a voice room's stage WP7's stage actions, as the mockup's mhdr
  // draws them on a phone: Invite only (merge ruling: no Chat there).
  const header = () => b.evaluate(`[...document.querySelectorAll('#channel-head :is(#head-actions button, #head-more, .stage-header-actions button)')].filter((x) => x.checkVisibility()).map((x) => {
    const r = x.getBoundingClientRect();
    return { label: x.getAttribute('aria-label') || x.textContent.trim(), icon: x.querySelector('use')?.getAttribute('href'), left: r.left, w: r.width, h: r.height };
  })`);
  const checkHeader = async (where, voice = false) => {
    const got = await header();
    const want = voice ? ['Invite to voice #i-adduser'] : ['Invite #i-adduser', 'More channel actions #i-more'];
    assert.deepEqual(got.map((x) => x.label + ' ' + x.icon), want, where + ': the header’s actions ' + JSON.stringify(got.map((x) => x.label + ' ' + x.icon)));
    assert.ok(got.every((x, i) => i === 0 || got[i - 1].left < x.left) && got.every((x) => x.w >= 44 && x.h >= 44), where + ': ' + want.map((x) => x.split(' #')[0]).join(' then ') + ', 44 px');
  };
  const steps = [];
  await joinLounge(b);
  // mctl at three widths, with the open mic and then push to talk (Sol's
  // eighth-round repro: Hold to talk squeezed the row past 320 px). With
  // push to talk, Hold to talk takes its own full-width row above the six.
  const CONTROLS = ['dock-mute', 'dock-deafen', 'share-voice-screen', 'dock-soundboard', 'dock-settings', 'dock-leave'];
  const transmit = (mode) => b.evaluate(`(() => {
    const field = [...document.querySelectorAll('#voice-dock .voice-popover select')].find((s) => [...s.options].some((o) => o.value === 'ptt'));
    if (!field) throw Error('no Transmit field');
    field.value = ${JSON.stringify(mode)};
    field.dispatchEvent(new Event('change', { bubbles: true }));
  })()`);
  for (const mode of ['open', 'ptt']) {
    await transmit(mode);
    const ptt = mode === 'ptt', how = ptt ? ' (push to talk)' : ' (open mic)';
    for (const [w, hgt] of [[390, 844], [375, 667], [320, 568]]) {
      await device(b, w, hgt, true);
      await waitFor(b, w + how + ': the call controls', `document.body.dataset.callHere === 'true' && ${q('.call-dock [data-action=dock-leave]')}?.checkVisibility() && !!${q('.call-dock [data-action=hold-to-talk]')}?.checkVisibility() === ${ptt}`);
      await wait(300);
      const all = await b.evaluate(`[...document.querySelectorAll('.call-dock button')].filter((x) => x.checkVisibility()).map((x) => {
        const r = x.getBoundingClientRect(), hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
        return { action: x.dataset.action, top: Math.round(r.top), bottom: r.bottom, left: r.left, right: r.right, w: r.width, h: r.height, hit: !!hit && x.contains(hit) };
      }).sort((a, b) => a.left - b.left)`);
      // Every control on screen and what a tap at its centre hits.
      for (const c of all) {
        assert.ok(c.left >= 0 && c.right <= w && c.top >= 0 && c.bottom <= hgt, w + how + ': ' + c.action + ' on screen (' + [c.left, c.right].map(Math.round).join('–') + ' of ' + w + ')');
        assert.ok(c.hit, w + how + ': ' + c.action + ' is what a tap at its centre hits');
      }
      const row = all.filter((c) => c.action !== 'hold-to-talk');
      const tops = new Set(row.map((c) => c.top));
      assert.equal(tops.size, 1, w + how + ': one row (tops ' + [...tops].join(', ') + ')');
      assert.deepEqual(row.map((c) => c.action).slice(-1), ['dock-leave'], w + how + ': Leave last');
      assert.deepEqual(row.map((c) => c.action).sort(), [...CONTROLS].sort(), w + how + ': the six controls (WP7: Go live added)');
      for (const c of row) {
        assert.ok(c.w >= 44 && c.h >= 44, w + how + ': ' + c.action + ' at least 44 × 44 (' + Math.round(c.w) + ' × ' + Math.round(c.h) + ')');
        // Six controls fit at 52 × 48 from 360 px; below that they shrink toward the 44 px touch minimum.
        assert.ok(c.w >= (w < 360 ? 44 : 52) - 0.5 && c.h >= 48 - 0.5, w + how + ': ' + c.action + ' is ' + (w < 360 ? 'at least 44' : '52') + ' × 48');
      }
      const hold = all.find((c) => c.action === 'hold-to-talk');
      if (ptt) {
        const first = row[0], last = row[row.length - 1];
        assert.ok(hold.bottom <= Math.min(...row.map((c) => c.top)), w + how + ': Hold to talk on its own row, above the six');
        assert.ok(Math.abs(hold.left - first.left) <= 1 && Math.abs(hold.right - last.right) <= 1 && hold.h >= 44, w + how + ': Hold to talk as wide as the row (' + Math.round(hold.left) + '–' + Math.round(hold.right) + ' over ' + Math.round(first.left) + '–' + Math.round(last.right) + '), 44 px tall');
      } else assert.equal(hold, undefined, w + how + ': no Hold to talk');
      steps.push(w + ' × ' + hgt + how + ': six in one row' + (ptt ? ', Hold to talk above them' : ''));
    }
  }
  await transmit('open');
  // mph on the watch screen.
  await device(b, 390, 844, true);
  await waitFor(b, 'Mara’s stream offer', `!!${q(OFFER)}`, 40000);
  await mediaStep(b, 'Mara watched in the call', watchNamed(b, 'Mara'), `${inRoom('Lounge')} && ${playing('Mara')}`);
  await checkHeader('the Lounge watch screen', true);
  // mvid's pills (Sol's eighth-round fidelity item): top left the red LIVE
  // badge and the streamer's name in its own glass pill, 8 px apart; top
  // right the spec pill, mono, with the green dot, codec first
  // ("AV1 · 1080p60"); 8 px in from the picture's corner. Upright and
  // turned (the stream filling the screen).
  const fillsMara = `document.body.dataset.streamFill === 'true' && (${tileOf('Mara')})?.dataset.fill === 'true' && (() => {
    const v = (${tileOf('Mara')}).querySelector('video').getBoundingClientRect();
    return v.left <= 1 && v.top <= 1 && v.width >= innerWidth - 1 && v.height >= innerHeight - 1;
  })()`;
  const pills = () => b.evaluate(`(() => {
    const tile = ${tileOf('Mara')}, t = tile.querySelector('video').getBoundingClientRect();
    const probe = document.createElement('i');
    probe.style.cssText = 'position:absolute;color:var(--live);background:var(--on-media-green)';
    document.body.append(probe);
    const live = getComputedStyle(probe).color, green = getComputedStyle(probe).backgroundColor;
    probe.remove();
    const look = (sel) => {
      const el = tile.querySelector(sel);
      if (!el?.checkVisibility()) return null;
      const s = getComputedStyle(el), r = el.getBoundingClientRect();
      return { text: el.innerText.trim(), left: r.left - t.left, top: r.top - t.top, right: t.right - r.right, w: r.width, h: r.height, padding: s.paddingLeft, radius: s.borderTopLeftRadius, bg: s.backgroundColor, color: s.color, size: s.fontSize, weight: s.fontWeight, mono: s.fontFamily.includes('Mono') };
    };
    // WP7's picture overlay (merge ruling): LIVE and the name's glass top
    // left, the quality chip top right (a 44 px target, its short form).
    const badge = look('.ov.tl .live'), name = look('.ov.tl .stream-who'), spec = look('.ov.tr .spec-pill'), dot = look('.ov.tr .gd');
    const s = tile.querySelector('.stream-stop').getBoundingClientRect();
    return { live, green, badge, name, spec, dot, phoneSpec: look('.ov.tr .qshort')?.text, desktopSpec: !!look('.ov.tr .qfull'), stop: { left: s.left - t.left, bottom: t.bottom - s.bottom }, facts: ${STOP_FACTS('tile')} };
  })()`);
  const checkPills = async (where) => {
    const p = await pills();
    const say = where + ': ' + JSON.stringify(p);
    assert.ok(p.badge && p.name && p.spec, where + ': the LIVE badge, the name pill and the quality chip ' + say);
    assert.equal(p.badge.text, 'LIVE', where + ': the badge reads LIVE');
    assert.deepEqual([p.badge.bg, p.badge.color, p.badge.h, p.badge.padding, p.badge.radius, p.badge.size, p.badge.weight], [p.live, 'rgb(255, 255, 255)', 16, '5px', '4px', '10px', '700'], where + ': the badge as the mockup’s .live (red, white 10 px bold, 16 px, 5 px padding, 4 px corners) ' + say);
    assert.equal(p.name.text, 'Mara', where + ': the name pill reads Mara');
    assert.deepEqual([p.name.h, p.name.padding, p.name.size], [24, '8px', '11.5px'], where + ': the name pill as the mockup’s mvid .glass (24 px, 8 px padding, 11.5 px) ' + say);
    // The chip opens stats: a 44 px target with the 24 px glass drawn
    // behind its text (WP7's documented deviation); its dot shows the
    // decoder once known (green hardware, amber software).
    assert.ok(p.spec.h >= 44 && p.spec.mono, where + ': the quality chip, a 44 px target in the mono face ' + say);
    if (p.dot) assert.deepEqual([p.dot.w, p.dot.h], [7, 7], where + ': the chip’s 7 px dot ' + say);
    assert.match(p.phoneSpec || '', /^[A-Z0-9]+ · \d+p\d*$/, where + ': the short spec, codec first, then height and rate (AV1 · 1080p60)');
    assert.equal(p.spec.text, p.phoneSpec, where + ': only the short spec in the chip');
    assert.ok(!p.desktopSpec, where + ': not the full spec');
    // Stop watching as the mockup's .ov.bl, the same from both edges (Sol's
    // ninth-round repro: 18 px from the left, 8 px above the bottom).
    assertStop(p.facts, p.stop, where, JSON.stringify([p.stop, p.facts]));
    assert.ok(Math.abs(p.name.left - (p.badge.left + p.badge.w + 8)) <= 1 && Math.abs(p.badge.top + p.badge.h / 2 - (p.name.top + p.name.h / 2)) <= 1, where + ': the name pill 8 px after the badge, centred on it ' + say);
    return p;
  };
  const upright = await checkPills('390 × 844');
  assert.ok(Math.abs(upright.badge.left - 8) <= 1 && Math.abs(upright.spec.right - 8) <= 1, '390 × 844: the pills 8 px in from the picture’s corners ' + JSON.stringify(upright));
  await device(b, 844, 390, true);
  try { await waitFor(b, '844 × 390: Mara fills the screen', fillsMara, 20000); } catch (e) { throw Error(e.message + ' ' + await b.evaluate(`JSON.stringify({ fill: document.body.dataset.streamFill, fullscreen: !!document.fullscreenElement })`)); }
  await wait(500);
  await checkPills('844 × 390, filling the screen');
  steps.push('the stream’s pills as the mockup’s, upright and filling the screen');
  // Sol's eighth-round safe-area repro: filling the screen sideways (844 ×
  // 390, 47 px side insets, a 21 px bottom inset) and upright (47 top, 34
  // bottom), every control and pill on the picture is inside the insets.
  const safe = async (where, [w, hgt], insets, filled) => {
    await b.send('Emulation.setSafeAreaInsetsOverride', { insets });
    await device(b, w, hgt, true);
    await waitFor(b, where + ': Mara on screen', filled ? fillsMara : `${playing('Mara')} && document.body.dataset.streamFill !== 'true'`, 20000);
    await wait(500);
    const got = await assertInsets(b, 'Mara', insets, where, filled);
    steps.push(where + ': ' + got.count + ' controls and pills inside the insets, Stop watching in its corner');
  };
  await safe('844 × 390 filling the screen, insets 47 | 47 | 21', [844, 390], { top: 0, right: 47, bottom: 21, left: 47 }, true);
  await safe('390 × 844, insets 47 top | 34 bottom', [390, 844], { top: 47, right: 0, bottom: 34, left: 0 }, false);
  await b.send('Emulation.setSafeAreaInsetsOverride', { insets: { top: 0, right: 0, bottom: 0, left: 0 } });
  // kb in the room chat: Send on top of everything.
  await device(b, 375, 667, true);
  // The page lays out at this size before the field is tapped.
  await b.evaluate('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
  await press(b, '#message', 'the composer');
  await b.evaluate(`(() => { const m = ${q('#message')}; m.value = 'that jump though'; m.dispatchEvent(new Event('input', { bubbles: true })); })()`);
  await device(b, 375, 340, true, [375, 667]);
  const sendOnTop = `document.body.dataset.keyboard === 'open' && document.activeElement?.id === 'message' && (() => {
    const s = ${q('#send')}, r = s.getBoundingClientRect(), v = visualViewport;
    const x = r.left + r.width / 2, y = r.top + r.height / 2, hit = document.elementFromPoint(x, y);
    return s.checkVisibility() && !!hit && s.contains(hit) && r.top >= v.offsetTop - 1 && r.bottom <= v.offsetTop + v.height + 1 && r.right <= v.offsetLeft + v.width + 1;
  })()`;
  const sendState = () => b.evaluate(`(() => { const r = ${q('#send')}.getBoundingClientRect(), hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2); return 'Send at ' + Math.round(r.left + r.width / 2) + ',' + Math.round(r.top + r.height / 2) + ' hits ' + (hit ? hit.localName + (hit.id ? '#' + hit.id : '') + '.' + String(hit.className).split(' ').join('.') : 'nothing') + ', keyboard ' + document.body.dataset.keyboard; })()`);
  try { await waitFor(b, 'typing in the room chat: Send on top', sendOnTop, 10000); } catch (e) { throw Error(e.message + ': ' + await sendState()); }
  await wait(800);
  assert.ok(await b.evaluate(sendOnTop), 'Send stays on top ' + await sendState());
  steps.push('typing at 375 × 340 with Mara watched: Send on top');
  await b.evaluate(`${q('#message')}.blur()`);
  await device(b, 375, 667, true);
  await waitFor(b, 'the keyboard closed: Mara on the stage again', `document.body.dataset.keyboard !== 'open' && ${playing('Mara')}`, 20000);
  await press(b, { expr: `(${tileOf('Mara')})?.querySelector('.stream-stop')` }, 'Mara’s Stop watching');
  await waitFor(b, 'Mara stopped, the call’s stage stays', `${inRoom('Lounge')} && !document.querySelector('#room-media .media-tile')`);
  // The voice controls, opened sideways, then the phone turned upright.
  const panel = `${q('.voice-popover')}.matches(':popover-open')`;
  const inside = `(() => { const r = ${q('.voice-popover')}.getBoundingClientRect(); return r.left >= 0 && r.top >= 0 && r.right <= innerWidth && r.bottom <= innerHeight && r.width > 100; })()`;
  const where = () => b.evaluate(`(() => { const r = ${q('.voice-popover')}.getBoundingClientRect(); return 'the panel at ' + [r.left, r.top, r.right, r.bottom].map(Math.round).join(', ') + ' in ' + innerWidth + ' × ' + innerHeight + (${panel} ? '' : ', closed'); })()`);
  await device(b, 667, 375, true);
  await press(b, '.call-dock [data-action=dock-settings]', 'Voice settings');
  await waitFor(b, 'sideways: the voice controls open, on screen', `${panel} && ${inside}`);
  for (const [w, hgt] of [[390, 844], [667, 375]]) {
    await device(b, w, hgt, true);
    try { await waitFor(b, 'turned to ' + w + ' × ' + hgt + ': the voice controls wholly on screen', `${panel} && ${inside}`, 10000); } catch (e) { throw Error(e.message + ': ' + await where()); }
    await wait(500);
    assert.ok(await b.evaluate(`${panel} && ${inside}`), 'still on screen: ' + await where());
    steps.push('the voice controls turned to ' + w + ' × ' + hgt + ': on screen');
  }
  await press(b, '.call-dock [data-action=dock-settings]', 'Voice settings (close)');
  await waitFor(b, 'the voice controls closed', '!' + panel);
  // Zoomed in (Sol's eighth-round repro: at 667 × 375 zoomed 2× the panel
  // reached 484, 286 in a 333.5 × 187.5 visual viewport; at 390 × 844
  // zoomed 5× its button was off screen and it stayed open). The app
  // follows the visual viewport on a phone (it is laid out in the part on
  // screen), so where its button sits in the view depends on the zoom
  // only: at 2× and 3× it is in view, at 5× (a 78 px wide view, narrower
  // than the five controls) it is not. Opened, then pinched in around its
  // button: at 2× and 3× wholly inside the visual viewport, scrolling
  // inside, beside its button, not over it; at 5× closed. Then panned down
  // and up (the view must move; the app follows it): at 2× and 3× placed
  // again inside the moved view, at 5× still closed. Opened again, then
  // zoomed in at the top left corner: inside the view, or closed if its
  // button is off screen.
  const gearSel = '.call-dock [data-action=dock-settings]';
  const zoomed = `(() => {
    const p = ${q('.voice-popover')}, r = p.getBoundingClientRect(), v = visualViewport, g = ${q(gearSel)}.getBoundingClientRect();
    const gx = g.left + g.width / 2, gy = g.top + g.height / 2;
    return { open: p.matches(':popover-open'), panel: [r.left, r.top, r.right, r.bottom].map((n) => Math.round(n * 10) / 10), view: [v.offsetLeft, v.offsetTop, v.offsetLeft + v.width, v.offsetTop + v.height].map((n) => Math.round(n * 10) / 10), scale: v.scale,
      gearOn: g.width > 0 && gx >= v.offsetLeft && gx <= v.offsetLeft + v.width && gy >= v.offsetTop && gy <= v.offsetTop + v.height,
      gearHit: ${q(gearSel)}.contains(document.elementFromPoint(gx, gy)),
      inside: r.width > 50 && r.left >= v.offsetLeft - 0.5 && r.top >= v.offsetTop - 0.5 && r.right <= v.offsetLeft + v.width + 0.5 && r.bottom <= v.offsetTop + v.height + 0.5,
      scrolls: ['auto', 'scroll'].includes(getComputedStyle(p).overflowY), gear: [(gx - v.offsetLeft) * v.scale, (gy - v.offsetTop) * v.scale] };
  })()`;
  // Open and wholly inside the view while its button is in it; closed once
  // its button is out of it.
  const placed = (f) => `(() => { const z = ${zoomed}; return Math.abs(z.scale - ${f}) < 0.1 && (z.gearOn ? z.open && z.inside && z.scrolls : !z.open); })()`;
  const zoomState = async () => JSON.stringify(await b.evaluate(zoomed));
  const zoomTo = (f) => b.send('Emulation.setPageScaleFactor', { pageScaleFactor: f });
  const settleZoom = async (label, cond) => {
    try { await waitFor(b, label, cond, 10000); } catch (e) { throw Error(e.message + ': ' + await zoomState()); }
    await wait(500);
    assert.ok(await b.evaluate(cond), label + ' (after settling): ' + await zoomState());
    const z = await b.evaluate(zoomed);
    return z.open ? 'inside the view' : 'closed (its button off screen)';
  };
  // Six controls since WP7 (Go live): at 390 × 844 zoomed 3× the 130 px
  // view is narrower than the row up to its fifth control, so the gear is
  // off the view there, as at 5×; 2× keeps it in view.
  const gearOff = (w, f) => f >= (w < 600 ? 3 : 5);
  for (const [w, hgt, f] of [[667, 375, 2], [390, 844, 2], [390, 844, 3], [390, 844, 5]]) {
    const at = w + ' × ' + hgt + ' zoomed ' + f + '×';
    await device(b, w, hgt, true);
    await zoomTo(1);
    await waitFor(b, w + ' × ' + hgt + ' unzoomed', 'visualViewport.scale === 1');
    await press(b, gearSel, 'Voice controls');
    await waitFor(b, w + ' × ' + hgt + ': the voice controls open', `${panel} && ${inside}`);
    const g = await rect(b, gearSel);
    await b.send('Input.synthesizePinchGesture', { x: g.left + g.width / 2, y: g.top + g.height / 2, scaleFactor: f, gestureSourceType: 'mouse' });
    const pinched = gearOff(w, f)
      ? `(() => { const z = ${zoomed}; return Math.abs(z.scale - ${f}) < 0.1 && !z.gearOn && !z.open; })()`
      : `(() => { const z = ${zoomed}; return Math.abs(z.scale - ${f}) < 0.1 && z.gearOn && z.gearHit && z.open && z.inside && z.scrolls; })()`;
    await settleZoom(at + ' around its button: ' + (gearOff(w, f) ? 'its button off the view, the voice controls closed' : 'the voice controls inside the visual viewport, clear of their button'), pinched);
    steps.push(at + ' around its button: the voice controls ' + (gearOff(w, f) ? 'closed (its button off the view)' : 'inside the view, clear of their button'));
    // Panned away and back (a wheel over the page where the panel is not):
    // up first when the view is not at the top (pinched around the dock's
    // button it is at the bottom, with no room to go down), else down.
    const startTop = (await b.evaluate(zoomed)).view[1];
    for (const dy of startTop > 0.5 ? [-4000, 4000] : [4000, -4000]) {
      const before = (await b.evaluate(zoomed)).view;
      const [x, y] = await b.evaluate(`(() => {
        const p = ${q('.voice-popover')}, v = visualViewport, g = ${q(gearSel)}.getBoundingClientRect();
        const spots = [[g.left + g.width / 2, g.top + g.height / 2], [v.offsetLeft + 3, v.offsetTop + 3], [v.offsetLeft + v.width - 3, v.offsetTop + 3], [v.offsetLeft + 3, v.offsetTop + v.height - 3], [v.offsetLeft + v.width - 3, v.offsetTop + v.height - 3]];
        const inView = ([sx, sy]) => sx >= v.offsetLeft && sx <= v.offsetLeft + v.width && sy >= v.offsetTop && sy <= v.offsetTop + v.height;
        const [sx, sy] = spots.filter(inView).find(([sx, sy]) => !p.contains(document.elementFromPoint(sx, sy))) || spots[1];
        return [(sx - v.offsetLeft) * v.scale, (sy - v.offsetTop) * v.scale];
      })()`);
      await b.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x, y, deltaX: 0, deltaY: dy });
      try { await waitFor(b, at + ': the view panned ' + (dy > 0 ? 'down' : 'up'), `JSON.stringify(${zoomed}.view) !== ${JSON.stringify(JSON.stringify(before))}`, 10000); } catch (e) { throw Error(e.message + ': ' + await zoomState()); }
      if (!gearOff(w, f)) assert.ok((await b.evaluate(zoomed)).open, at + ', panned: the voice controls still open (their button in view) ' + await zoomState());
      const got = await settleZoom(at + ', panned ' + (dy > 0 ? 'down' : 'up'), placed(f));
      steps.push(at + ', panned ' + (dy > 0 ? 'down' : 'up') + ': ' + got);
    }
    await zoomTo(1);
    await waitFor(b, w + ' × ' + hgt + ' unzoomed', 'visualViewport.scale === 1');
    if (!(await b.evaluate(panel))) await press(b, gearSel, 'Voice controls');
    await waitFor(b, w + ' × ' + hgt + ': the voice controls open again', `${panel} && ${inside}`);
    await zoomTo(f);
    steps.push(at + ' at the corner: ' + await settleZoom(at + ' at the top left corner', placed(f)));
    if (await b.evaluate(panel)) {
      await zoomTo(1);
      await waitFor(b, 'unzoomed', 'visualViewport.scale === 1');
      await press(b, gearSel, 'Voice controls (close)');
      await waitFor(b, 'the voice controls closed', '!' + panel);
    }
  }
  await zoomTo(1);
  await waitFor(b, 'unzoomed', 'visualViewport.scale === 1');
  // mph in #general during the call.
  await device(b, 390, 844, true);
  await press(b, '#call-back', 'Back to chat');
  await waitFor(b, '#general with the pill', `${ON_GENERAL} && ${q('#call-pill')}.checkVisibility()`);
  await checkHeader('#general during a call');
  await press(b, '#head-invite', 'Invite');
  await waitFor(b, 'the invite dialog', `${q('#invite-editor')}.open`);
  await b.evaluate(`${q('#invite-editor')}.close()`);
  steps.push('the header: Invite then More, on the watch screen and in #general; Invite opens the invite dialog');
  await press(b, '#call-pill-leave', 'the pill’s Leave');
  await waitFor(b, 'left', "document.body.dataset.call === 'none'");
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return steps.join('; ');
});

// Sol's ninth-round safe-area repro: one stream filling the screen upright
// by its fill button (element fullscreen of its tile) was never marked
// filled, so its controls ignored the insets (pills at y 8, buttons to
// 836 at 390 × 844 with 47 top and 34 bottom). Every fill path, upright
// (47 top, 34 bottom) and turned (47 | 47 | 21): one stream by the fill
// button and turned (filling the window); two streams in the room by the
// fill button (their shared container fullscreen), turned and switched;
// two streams in two rooms (Theo filling in Squad up, the switch to Mara in
// the Lounge), upright and turned. Each: marked filled, every control and
// pill inside the insets, Stop watching 12 px in from them.
section('fill-insets', async () => {
  await theoLive(h.channels.lounge);
  const b = await open('fill-insets', { media: true });
  const UP = { top: 47, right: 0, bottom: 34, left: 0 }, SIDE = { top: 0, right: 47, bottom: 21, left: 47 };
  const fillsOf = (name) => `document.body.dataset.streamFill === 'true' && (${tileOf(name)})?.dataset.fill === 'true' && (${tileOf(name)}).checkVisibility()`;
  const steps = [];
  const at = async (label, name, [w, hgt], insets, cond) => {
    await b.send('Emulation.setSafeAreaInsetsOverride', { insets });
    await device(b, w, hgt, true);
    try { await waitFor(b, label, cond, 20000); } catch (e) { throw Error(e.message + ' ' + await b.evaluate(`JSON.stringify({ fill: document.body.dataset.streamFill, fullscreen: document.fullscreenElement?.className, tiles: [...document.querySelectorAll('#room-media .media-tile')].map((f) => f.dataset.fill + ' ' + f.checkVisibility()) })`)); }
    await wait(500);
    const got = await assertInsets(b, name, insets, label, true);
    steps.push(label + (got.fullscreen ? ' (fullscreen: ' + got.fullscreen + ')' : ''));
  };
  const fillButton = (name, label) => press(b, { expr: `(${tileOf(name)})?.querySelector('[data-stream-action=full]')` }, label);
  const leaveFill = async (name, label) => {
    await b.send('Emulation.setSafeAreaInsetsOverride', { insets: UP });
    await device(b, 390, 844, true);
    // Turned back upright a fill by turning ends by itself; one by the fill
    // button stays until the button is pressed again.
    const ended = "document.body.dataset.streamFill !== 'true' && !document.fullscreenElement";
    try { await waitFor(b, label + ': the fill ended by turning back', ended, 2500); } catch {
      await fillButton(name, label + ': the fill button again');
    }
    await waitFor(b, label + ': the fill ended', "document.body.dataset.streamFill !== 'true' && !document.fullscreenElement", 20000);
  };
  await joinLounge(b);
  await waitFor(b, 'two stream offers', "document.querySelectorAll('.voice-stage .share-offer [data-action=watch-stream]').length === 2", 40000);
  await mediaStep(b, 'Mara watched', watchNamed(b, 'Mara'), `${inRoom('Lounge')} && ${playing('Mara')}`);
  // One stream.
  await b.send('Emulation.setSafeAreaInsetsOverride', { insets: UP });
  await fillButton('Mara', 'one stream: Mara’s fill button');
  await at('one stream, the fill button, upright', 'Mara', [390, 844], UP, `${fillsOf('Mara')} && !!document.fullscreenElement`);
  await at('one stream, the fill button, turned', 'Mara', [844, 390], SIDE, `${fillsOf('Mara')} && !!document.fullscreenElement`);
  await leaveFill('Mara', 'one stream');
  await at('one stream, turned (filling the window)', 'Mara', [844, 390], SIDE, `${fillsOf('Mara')} && !document.fullscreenElement`);
  await leaveFill('Mara', 'one stream, turned back');
  // Sol's tenth-round repro: only the video's own fullscreen (iPhone
  // Safari: webkitEnterFullscreen, no Element.requestFullscreen). The fill
  // button fills the window in the app (its controls, the insets), never
  // the native player.
  await b.evaluate("window.__rfs = Element.prototype.requestFullscreen; Object.defineProperty(Element.prototype, 'requestFullscreen', { value: undefined, configurable: true, writable: true }); window.__native = 0; HTMLVideoElement.prototype.webkitEnterFullscreen = function () { window.__native++; }; 0");
  await b.send('Emulation.setSafeAreaInsetsOverride', { insets: UP });
  await fillButton('Mara', 'one stream, the video’s fullscreen only: Mara’s fill button');
  await at('one stream, the video’s fullscreen only (WebKit), the fill button, upright', 'Mara', [390, 844], UP, `${fillsOf('Mara')} && !document.fullscreenElement`);
  await at('one stream, the video’s fullscreen only (WebKit), the fill button, turned', 'Mara', [844, 390], SIDE, `${fillsOf('Mara')} && !document.fullscreenElement`);
  assert.equal(await b.evaluate('window.__native'), 0, 'the native video fullscreen not used');
  await leaveFill('Mara', 'one stream, the video’s fullscreen only');
  await b.evaluate("Object.defineProperty(Element.prototype, 'requestFullscreen', { value: window.__rfs, configurable: true, writable: true }); 0");
  // Two streams in the room.
  await mediaStep(b, 'Theo watched too', watchNamed(b, 'Theo'), `${playing('Mara')} && ${playing('Theo')}`);
  await fillButton('Mara', 'two streams: Mara’s fill button');
  await at('two streams, the fill button, upright', 'Mara', [390, 844], UP, `${fillsOf('Mara')} && !!document.fullscreenElement`);
  await at('two streams, the fill button, turned', 'Mara', [844, 390], SIDE, `${fillsOf('Mara')} && !!document.fullscreenElement`);
  await press(b, { expr: `(${tileOf('Mara')})?.querySelector('.tile-next')` }, 'two streams: the switch to Theo');
  await at('two streams, switched to Theo, turned', 'Theo', [844, 390], SIDE, `${fillsOf('Theo')} && !!document.fullscreenElement`);
  await at('two streams, switched to Theo, upright', 'Theo', [390, 844], UP, `${fillsOf('Theo')} && !!document.fullscreenElement`);
  await leaveFill('Theo', 'two streams');
  await at('two streams, turned (filling the window)', 'Theo', [844, 390], SIDE, `${fillsOf('Theo')} && !document.fullscreenElement`);
  await leaveFill('Theo', 'two streams, turned back');
  await press(b, { expr: `(${tileOf('Theo')})?.querySelector('.stream-stop')` }, 'Theo’s Stop watching');
  await waitFor(b, 'Theo stopped', `!(${tileOf('Theo')}) && ${playing('Mara')}`, 20000);
  // Two streams in two rooms.
  await theoLive(h.channels.squad);
  await press(b, '#call-back', 'Back to chat');
  await waitFor(b, 'back in #general', ON_GENERAL);
  await mediaStep(b, 'Theo watched from the drawer', () => fromSidebar(b, sidebarTag('squad', 'theo'), 'Theo’s LIVE tag'), `${inRoom('Squad up')} && ${playing('Theo')}`);
  await fillButton('Theo', 'two rooms: Theo’s fill button');
  await at('two rooms, Theo filling, upright', 'Theo', [390, 844], UP, `${inRoom('Squad up')} && ${fillsOf('Theo')} && !!document.fullscreenElement`);
  await press(b, { expr: `(${tileOf('Theo')})?.querySelector('.tile-next')` }, 'two rooms: the switch to Mara');
  await at('two rooms, switched to Mara in the Lounge, upright', 'Mara', [390, 844], UP, `${inRoom('Lounge')} && ${fillsOf('Mara')} && !!document.fullscreenElement`);
  await at('two rooms, switched to Mara in the Lounge, turned', 'Mara', [844, 390], SIDE, `${inRoom('Lounge')} && ${fillsOf('Mara')} && !!document.fullscreenElement`);
  await leaveFill('Mara', 'two rooms');
  await b.send('Emulation.setSafeAreaInsetsOverride', { insets: { top: 0, right: 0, bottom: 0, left: 0 } });
  await press(b, '.call-dock [data-action=dock-leave]', 'Leave');
  await waitFor(b, 'left', "document.body.dataset.call === 'none'");
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return steps.join('; ');
});

// Sol's ninth-round long-name repro: a 32-character name ("W" × 32) on an
// H.264 stream pushed the spec off the picture (to x 344 at 320 wide).
// Theo renamed so (his own /nick), watched in the Lounge call: at 320, 375
// and 390 upright and at 667 × 375 and 844 × 390 turned (filling the
// screen), nothing on the picture's top runs past it; the name pill gives
// way with an ellipsis; the LIVE badge and the spec pill are not cut; the
// spec keeps its codec and height. Theo's name comes back after.
// A trusted Enter (hardware keys) on the focused element.
async function enter(b) {
  const cr = String.fromCharCode(13);
  await b.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', text: cr, unmodifiedText: cr, windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 });
  await b.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 });
}
// Sol's round-10 blocker 5: two streams upright clipped the people's row
// (the mockup's mppl, avatars with names). The pager: one stream at a time
// in the single stream's place, so at 390 × 844, 375 × 667 and 320 × 568
// every avatar and name sits inside the stage with the stage unscrolled;
// "1/2" and a dot per stream, previous and next 44 px and hit at their
// centres; the next page by a tap (its own LIVE badge, name pill and spec),
// back by a swipe, and by the keyboard (Enter on previous); one stream
// watched and the other offered: the row still in view.
section('portrait-pager', async () => {
  await theoLive();
  const b = await open('portrait-pager', { media: true });
  await joinLounge(b);
  await waitFor(b, 'two stream offers', "document.querySelectorAll('.voice-stage .share-offer [data-action=watch-stream]').length === 2", 40000);
  const watchOffered = async () => {
    await b.evaluate("[...document.querySelectorAll('#room-media .media-tile')].filter((f) => !(f.querySelector('video')?.videoWidth > 0)).forEach((f) => f.querySelector('.stream-stop')?.click())");
    await waitFor(b, 'a Watch offered', `!!${q(OFFER)}?.checkVisibility()`, 40000);
    await click(b, OFFER);
  };
  for (let i = 0; i < 2; i++) {
    await mediaStep(b, 'watching ' + (i + 1), watchOffered, `[...document.querySelectorAll('#room-media .media-tile video')].filter((v) => v.videoWidth > 0).length === ${i + 1}`);
  }
  // WP7's column lays the stage out with display: contents: the people's
  // own row is the box they must be inside.
  const row = `(() => {
    const stage = document.querySelector('#room-media .voice-stage .voice-participants').getBoundingClientRect();
    const people = [...document.querySelectorAll('#room-media .voice-stage .voice-participant')].filter((p) => p.checkVisibility());
    const inside = (r) => r.top >= stage.top - 0.5 && r.bottom <= stage.bottom + 0.5 && r.top >= -0.5 && r.bottom <= innerHeight + 0.5 && r.left >= -0.5 && r.right <= innerWidth + 0.5;
    return people.length >= 3 && document.querySelector('#room-media').scrollTop === 0 && people.every((p) => inside(p.querySelector('.avatar').getBoundingClientRect()) && inside(p.querySelector('strong').getBoundingClientRect()));
  })()`;
  const where = () => b.evaluate(`JSON.stringify({ pager: document.body.dataset.streamPager || null, page: ${PAGER_BOX}?.dataset.page, text: document.querySelector('.stream-pager-text')?.textContent, stage: (() => { const r = document.querySelector('#room-media .voice-stage .voice-participants').getBoundingClientRect(); return [r.top, r.bottom].map(Math.round); })(), scrollTop: document.querySelector('#room-media').scrollTop, people: [...document.querySelectorAll('#room-media .voice-stage .voice-participant')].filter((p) => p.checkVisibility()).map((p) => { const r = p.getBoundingClientRect(); return p.querySelector('strong')?.textContent + ' ' + [r.top, r.bottom].map(Math.round).join('–'); }), size: [innerWidth, innerHeight] })`);
  const onScreen = `[...document.querySelectorAll('#room-media .media-tile')].filter((f) => { const r = f.getBoundingClientRect(); return f.checkVisibility() && r.right > 1 && r.left < innerWidth - 1; })`;
  const controls = `(() => {
    const ok = (sel) => { const el = document.querySelector(sel); if (!el?.checkVisibility()) return false; const r = el.getBoundingClientRect(), hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2); return r.width >= 44 - 0.5 && r.height >= 44 - 0.5 && !!hit && el.contains(hit); };
    return ok('.stream-pager-prev') && ok('.stream-pager-next') && document.querySelectorAll('.stream-pager-dot').length === 2 && document.querySelector('.stream-pager-count').checkVisibility();
  })()`;
  // Each page's own picture top: the LIVE badge, the name pill and the spec, inside its tile on screen.
  const ownTop = `(() => {
    const tiles = ${onScreen};
    if (tiles.length !== 1) return false;
    const t = tiles[0], tr = t.getBoundingClientRect();
    return ['.ov.tl .live', '.ov.tl .stream-who', '.ov.tr .spec-pill'].every((sel) => { const el = t.querySelector(sel), r = el?.getBoundingClientRect(); return !!r && el.checkVisibility() && r.left >= Math.max(0, tr.left) - 0.5 && r.right <= Math.min(innerWidth, tr.right) + 0.5; });
  })()`;
  const nameShown = () => b.evaluate(`${onScreen}.map((f) => f.querySelector('.stream-stop').getAttribute('aria-label')).join()`);
  const steps = [];
  for (const [w, hgt] of [[390, 844], [375, 667], [320, 568]]) {
    const at = w + ' × ' + hgt;
    await device(b, w, hgt, true);
    await b.evaluate(`document.querySelector('#room-media').scrollTop = 0`);
    const ready = `document.body.dataset.streamPager === 'true' && ${onScreen}.length === 1 && ${row} && ${controls} && ${ownTop}`;
    try { await waitFor(b, at + ': the pager, one stream, the people’s row with names in view', ready, 15000); } catch (e) { throw Error(e.message + ' ' + await where()); }
    await wait(400);
    assert.ok(await b.evaluate(ready), at + ': still so after settling ' + await where());
    steps.push(at + ': one stream, the row in view');
  }
  await device(b, 390, 844, true);
  await showPage(b, 0);
  const first = await nameShown();
  assert.equal(await b.evaluate("document.querySelector('.stream-pager-text').textContent"), '1/2', 'the indicator at 1/2');
  assert.equal(await b.evaluate("document.querySelector('.stream-pager-prev').disabled"), true, 'previous disabled on the first page');
  // W93. The selected stream and the audible one are independent.
  const audible = `[...${PAGER_BOX}.children].findIndex(tile => tile.querySelector('.stream-speaker[aria-pressed=true]'))`;
  const marked = `[...document.querySelectorAll('.stream-pager-dot')].findIndex(dot => dot.querySelector('use[href="#i-vol"]'))`;
  await waitFor(b, 'speaker marks the audible page', `${audible} === ${marked}`);
  for (const selector of ['.spec-pill','.stream-vol-btn']) {
    const opener = `${onScreen}[0].querySelector('${selector}')`;
    if (!await b.evaluate(`${opener}.checkVisibility()`)) continue;
    await press(b, { expr:opener }, 'open '+selector);
    await waitFor(b, 'pager stays clear of '+selector, "document.querySelector('.stream-pager').hidden");
    await b.send('Input.dispatchKeyEvent', {type:'keyDown',key:'Escape',code:'Escape',windowsVirtualKeyCode:27});
    await b.send('Input.dispatchKeyEvent', {type:'keyUp',key:'Escape',code:'Escape',windowsVirtualKeyCode:27});
    await waitFor(b, 'pager returns after Escape', controls);
  }
  // W92. Turning the phone keeps the live mic control on the picture.
  await device(b, 568, 320, true);
  const mic = '#room-media [data-fill="true"] .stream-mic';
  await waitFor(b, 'filled picture mic', `${q(mic)}?.checkVisibility()`);
  assert.ok(await b.evaluate(`(() => {
    const m = ${q(mic)}, r = m.getBoundingClientRect();
    return r.width >= 44 && r.height >= 44 && m.nextElementSibling.matches('.stream-vol-btn') &&
      r.left - m.parentElement.querySelector('.stream-stop').getBoundingClientRect().right >= 220;
  })()`), '44 px mic before Volume, clear of Stop');
  const wasOff = await b.evaluate(`${q(mic)}.getAttribute('aria-pressed')`);
  await press(b, mic, 'toggle mic on video');
  await waitFor(b, 'mic state changed', `${q(mic)}.getAttribute('aria-pressed') !== '${wasOff}'`);
  await press(b, mic, 'restore mic on video');
  await device(b, 390, 844, true);
  await showPage(b, 0);
  steps.push('Stats and Volume clear the pager, landscape mic toggles');
  await press(b, '.stream-pager-next', 'Next stream');
  await waitFor(b, 'next: page 2', `${PAGER_BOX}.dataset.page === '1' && document.querySelector('.stream-pager-text').textContent === '2/2' && ${ownTop}`, 10000);
  await wait(400);
  const second = await nameShown();
  assert.notEqual(second, first, 'page 2 shows the other stream');
  assert.ok(await b.evaluate(`${row} && ${ownTop}`), 'page 2: its own badge, name and spec; the row in view ' + await where());
  // Back by a swipe (a touch drag to the right over the picture).
  const mid = await b.evaluate(`(() => { const r = ${PAGER_BOX}.getBoundingClientRect(); return [r.top + r.height * 0.3, r.left, r.right]; })()`);
  const y = Math.round(mid[0]);
  await b.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: 80, y }] });
  for (let x = 100; x <= 340; x += 20) await b.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x, y }] });
  await b.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  try {
    await waitFor(b, 'swiped back: page 1, settled', `${PAGER_BOX}.dataset.page === '0' && ${PAGER_BOX}.scrollLeft < 1 && document.querySelector('.stream-pager-text').textContent === '1/2'`, 10000);
  } catch (e) { throw Error(e.message + ' ' + await b.evaluate(`JSON.stringify({ left: ${PAGER_BOX}.scrollLeft, width: ${PAGER_BOX}.clientWidth, at: document.elementFromPoint(80, ${'${y}'})?.className })`)); }
  assert.equal(await nameShown(), first, 'swiped back to the first stream (page 1 was ' + first + ', page 2 ' + second + '; the pages now ' + await b.evaluate(`[...${PAGER_BOX}.children].map((f) => f.querySelector('.stream-stop')?.getAttribute('aria-label')).join(' | ')`) + ') ' + await where());
  // The keyboard: next focused, Enter; previous, Enter.
  await b.evaluate("document.querySelector('.stream-pager-next').focus()");
  await enter(b);
  await waitFor(b, 'Enter on next: page 2', `${PAGER_BOX}.dataset.page === '1'`, 10000);
  await b.evaluate("document.querySelector('.stream-pager-prev').focus()");
  await enter(b);
  await waitFor(b, 'Enter on previous: page 1', `${PAGER_BOX}.dataset.page === '0'`, 10000);
  steps.push('next by a tap (2/2, its own badge, name and spec), back by a swipe, both by Enter');
  // One stream watched, the other offered: no pager, the row still in view.
  await press(b, { expr: `${onScreen}[0].querySelector('.stream-stop')` }, 'Stop watching');
  await waitFor(b, 'one stream watched, the other offered', `document.querySelectorAll('#room-media .media-tile').length === 1 && !!${q(OFFER)}?.checkVisibility() && document.body.dataset.streamPager !== 'true'`, 20000);
  for (const [w, hgt] of [[390, 844], [375, 667], [320, 568]]) {
    const at = w + ' × ' + hgt + ', one watched and one offered';
    await device(b, w, hgt, true);
    await b.evaluate(`document.querySelector('#room-media').scrollTop = 0`);
    try { await waitFor(b, at + ': the people’s row with names in view', row, 15000); } catch (e) { throw Error(e.message + ' ' + await where()); }
    steps.push(at + ': the row in view');
  }
  await device(b, 390, 844, true);
  await press(b, '.call-dock [data-action=dock-leave]', 'Leave');
  await waitFor(b, 'left', "document.body.dataset.call === 'none'");
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return steps.join('; ');
});

section('long-name', async () => {
  await theoLive(h.channels.lounge);
  const LONG = 'W'.repeat(32);
  const nick = async (name) => {
    await theo.evaluate(`(() => { const m = document.getElementById('message'); m.focus(); m.value = ${JSON.stringify('/nick ' + name)}; m.dispatchEvent(new Event('input', { bubbles: true })); document.getElementById('compose-form').requestSubmit(); })()`);
    await until('Theo named ' + name.slice(0, 8) + '…', () => theo.evaluate(`[...document.querySelectorAll('.app-status, #status, .status-line, [role=status]')].some((s) => s.textContent.includes(${JSON.stringify('You are now ' + name)})) || document.getElementById('message').value === ''`), 20000);
  };
  const b = await open('long-name', { media: true });
  const steps = [];
  try {
    await nick(LONG);
    await joinLounge(b);
    const offer = `[...document.querySelectorAll('.voice-stage .share-offer')].find((o) => o.textContent.includes(${JSON.stringify(LONG)}))?.querySelector('[data-action=watch-stream]')`;
    await waitFor(b, 'the offer under the long name', `!!(${offer})`, 40000);
    await mediaStep(b, 'the long name watched', watchNamed(b, LONG), `${playing(LONG)}`);
    const top = () => b.evaluate(`(() => {
      const tile = ${tileOf(LONG)}, v = tile.querySelector('video').getBoundingClientRect();
      const box = (el) => { const r = el.getBoundingClientRect(); return { left: Math.round(r.left - v.left), right: Math.round(v.right - r.right), w: Math.round(r.width), clipped: el.scrollWidth > el.clientWidth + 0.5 }; };
      const parts = [...tile.querySelectorAll('.stream-picture :is(.ov.tl, .ov.tr) *')].filter((x) => x.checkVisibility());
      const out = parts.filter((x) => { const r = x.getBoundingClientRect(); return r.left < v.left - 0.5 || r.right > v.right + 0.5; }).map((x) => x.className || x.localName);
      const name = tile.querySelector('.ov.tl .stream-who b');
      return { width: Math.round(v.width), out, badge: box(tile.querySelector('.ov.tl .live')), spec: box(tile.querySelector('.ov.tr .spec-pill')), specText: tile.querySelector('.ov.tr .qshort').innerText.trim(), name: { ...box(tile.querySelector('.ov.tl .stream-who')), cut: name.scrollWidth > name.clientWidth + 0.5, ellipsis: getComputedStyle(name).textOverflow === 'ellipsis', whole: name.scrollWidth <= name.clientWidth + 0.5 && name.innerText.trim() === name.textContent.trim() } };
    })()`);
    for (const [w, hgt, filled] of [[320, 568, false], [375, 667, false], [390, 844, false], [667, 375, true], [844, 390, true]]) {
      const at = w + ' × ' + hgt + (filled ? ' turned, filling the screen' : ' upright');
      await device(b, w, hgt, true);
      await waitFor(b, at + ': the stream shown', filled ? `document.body.dataset.streamFill === 'true' && (${tileOf(LONG)}).dataset.fill === 'true'` : `document.body.dataset.streamFill !== 'true' && ${playing(LONG)}`, 20000);
      await wait(500);
      const p = await top();
      const say = at + ' ' + JSON.stringify(p);
      assert.deepEqual(p.out, [], at + ': nothing on the picture’s top runs past it ' + say);
      // Upright the 32 W's cannot fit beside the badge and the spec, so the
      // name must give way; turned there may be room for all of it, and then
      // it is shown whole. Cut or not, the cut is an ellipsis.
      if (!filled) assert.ok(p.name.cut, at + ': the name gives way (no room for all of it) ' + say);
      assert.ok(p.name.ellipsis && (p.name.cut || p.name.whole) && !p.badge.clipped && !p.spec.clipped, at + ': the name cut with an ellipsis or shown whole, the badge and the spec whole ' + say);
      assert.match(p.specText, /^[A-Z0-9]+ · \d+p/, at + ': the spec keeps its codec and height ' + say);
      assert.ok(p.spec.right >= 8 - 0.5, at + ': the spec 8 px in from the picture’s right ' + say);
      steps.push(at + ': spec “' + p.specText + '” whole, the name pill ' + p.name.w + ' px ' + (p.name.cut ? 'with an ellipsis' : 'whole'));
    }
    await device(b, 390, 844, true);
    await press(b, '.call-dock [data-action=dock-leave]', 'Leave');
    await waitFor(b, 'left', "document.body.dataset.call === 'none'");
  } finally {
    await nick('Theo');
  }
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return steps.join('; ');
});

// Sol's ninth-round touch-target repros (the soundboard's Stop at 29 px at
// 320 with push to talk; the update banner's Reload and Later at 28 px
// turned to 844 × 390). Every visible control (buttons, links, fields,
// menu items, anything focusable) at least 44 × 44 (its own box or its
// --tap hit box) at 320 × 568, 375 × 667, 390 × 844, and turned at 667 ×
// 375 and 844 × 390: the chat, the channel drawer, the call screen (push to
// talk), the soundboard (its panel open, then a clip playing), watching on
// the call screen, and the update banner.
section('targets', async () => {
  const b = await open('targets', { media: true });
  const SIZES = [[320, 568], [375, 667], [390, 844], [667, 375], [844, 390]];
  const failures = [], swept = [];
  const sweep = async (state, sizes = SIZES, prepare) => {
    for (const [w, hgt] of sizes) {
      await device(b, w, hgt, true);
      await waitFor(b, state + ' at ' + w + ' × ' + hgt + ': the phone layout', "window.NoiseShell.layout() === 'phone'", 3000);
      if (prepare) await prepare(w, hgt);
      await wait(400);
      const tiny = await tinyTargets(b, 'body');
      if (tiny.length) failures.push(state + ' at ' + w + ' × ' + hgt + ': ' + tiny.join(', '));
    }
    swept.push(state);
  };
  await openGeneral(b);
  await sweep('the chat');
  // The drawer: open again at each size (turned too: a phone keeps the
  // phone layout sideways, 844 wide included).
  await sweep('the channel drawer', SIZES, async () => {
    if (await b.evaluate("document.body.dataset.navOpen !== 'true'")) await press(b, '#nav-toggle', 'the channel drawer');
    await waitFor(b, 'the channel drawer open', `document.body.dataset.navOpen === 'true' && ${q('#navigation')}.checkVisibility()`);
  });
  await device(b, 390, 844, true);
  if (await b.evaluate("document.body.dataset.navOpen === 'true'")) await click(b, '#drawer-scrim');
  await joinLounge(b);
  await waitFor(b, 'the call screen', "document.body.dataset.callHere === 'true'");
  await b.evaluate(`(() => {
    const field = [...document.querySelectorAll('#voice-dock .voice-popover select')].find((s) => [...s.options].some((o) => o.value === 'ptt'));
    field.value = 'ptt';
    field.dispatchEvent(new Event('change', { bubbles: true }));
  })()`);
  await sweep('the call screen with push to talk');
  // A clip of our own: uploaded from Settings (a WAV made here, encoded by
  // the page), then played from the soundboard panel.
  await device(b, 390, 844, true);
  await press(b, '.call-dock [data-action=dock-soundboard]', 'Soundboard');
  await waitFor(b, 'the soundboard panel', `${q('#soundboard-popover')}.matches(':popover-open')`);
  await press(b, '#soundboard-popover [data-action=soundboard-manage]', 'Manage / Upload');
  await waitFor(b, 'the soundboard settings', `${q('#soundboard-upload-form')}?.checkVisibility()`, 20000);
  await b.evaluate(`(() => {
    const fetch = window.fetch;
    window.clipWrites = {begin:0,commit:0};
    window.fetch = async (url, init) => {
      const op = init?.body && JSON.parse(init.body).request?.command?.op;
      if (op === 'begin_soundboard_upload') window.clipWrites.begin++;
      const response = await fetch(url, init);
      if (op === 'commit_soundboard_upload' && ++window.clipWrites.commit === 1 && response.ok) throw new TypeError('Failed to fetch');
      return response;
    };
    const rate = 48000, seconds = 90, n = rate * seconds, data = new DataView(new ArrayBuffer(44 + n * 2));
    const text = (at, s) => [...s].forEach((c, i) => data.setUint8(at + i, c.charCodeAt(0)));
    text(0, 'RIFF'); data.setUint32(4, 36 + n * 2, true); text(8, 'WAVEfmt '); data.setUint32(16, 16, true); data.setUint16(20, 1, true); data.setUint16(22, 1, true);
    data.setUint32(24, rate, true); data.setUint32(28, rate * 2, true); data.setUint16(32, 2, true); data.setUint16(34, 16, true); text(36, 'data'); data.setUint32(40, n * 2, true);
    for (let i = 0; i < n; i++) data.setInt16(44 + i * 2, Math.round(Math.sin(i / rate * 2 * Math.PI * 440) * 3000), true);
    const files = new DataTransfer();
    files.items.add(new File([data.buffer], 'tone.wav', { type: 'audio/wav' }));
    document.getElementById('sb-upload-file').files = files.files;
    document.getElementById('sb-upload-name').value = 'Tone';
    document.getElementById('soundboard-upload-form').requestSubmit();
  })()`);
  await waitFor(b, 'clip commit reply dropped', "document.querySelector('#soundboard-upload-form .sst-actions button')?.textContent === 'Retry' && window.clipWrites.commit === 1", 90000);
  await press(b, '#soundboard-upload-form .sst-actions button', 'Retry clip upload');
  await until('the clip uploaded', () => b.evaluate("document.body.textContent.includes('Soundboard clip uploaded')"), 90000);
  assert.deepEqual(await b.evaluate('window.clipWrites'), {begin:1,commit:1});
  await press(b, '#settings-close', 'Close settings');
  await waitFor(b, 'settings closed', `!${q('#soundboard-upload-form')}?.checkVisibility()`);
  await press(b, '.call-dock [data-action=dock-soundboard]', 'Soundboard');
  await waitFor(b, 'the soundboard panel with the clip', `${q('#soundboard-popover')}.matches(':popover-open') && !!${q('#soundboard-popover .sb-clip-btn')}`, 20000);
  await sweep('the soundboard panel', [[390, 844]]);
  await press(b, '#soundboard-popover .sb-clip-btn', 'the clip');
  // On WP7's stage the clip's Stop is the soundboard panel's Stop audio
  // (merge ruling: the sidebar's now-playing bar is off the stage).
  const clipPlaying = `${q('#voice-dock .soundboard-now-playing')}?.hidden === false`;
  await waitFor(b, 'the clip playing', clipPlaying, 20000);
  if (await b.evaluate(`${q('#soundboard-popover')}.matches(':popover-open')`)) await b.evaluate(`${q('#soundboard-popover')}.hidePopover()`);
  await sweep('a clip playing with push to talk', SIZES, async () => {
    await waitFor(b, 'the clip still playing', clipPlaying);
  });
  await device(b, 390, 844, true);
  await press(b, '.call-dock [data-action=dock-soundboard]', 'Soundboard');
  await waitFor(b, 'the soundboard panel', `${q('#soundboard-popover')}.matches(':popover-open')`);
  await sweep('the soundboard panel with a clip playing', [[390, 844], [320, 568]]);
  await device(b, 390, 844, true);
  await press(b, '#soundboard-popover [data-action=soundboard-stop]', 'the panel’s Stop all');
  await waitFor(b, 'the clip stopped', `!(${clipPlaying})`, 20000);
  if (await b.evaluate(`${q('#soundboard-popover')}.matches(':popover-open')`)) await b.evaluate(`${q('#soundboard-popover')}.hidePopover()`);
  // Watching on the call screen (turned, the stream fills the screen).
  await waitFor(b, 'Mara’s stream offer', `!!${q(OFFER)}`, 40000);
  await mediaStep(b, 'Mara watched', watchNamed(b, 'Mara'), `${inRoom('Lounge')} && ${playing('Mara')}`);
  await sweep('watching on the call screen');
  // A modal update waits until playback stops. Skip must release the call controls.
  await device(b, 390, 844, true);
  await waitFor(b, 'the worker in control', '!!navigator.serviceWorker.controller', 30000);
  h.bumpShell();
  await b.evaluate("navigator.serviceWorker.getRegistration('/client/').then((r) => r.update())");
  await waitFor(b, 'replacement worker ready', "navigator.serviceWorker.getRegistration('/client/').then(r => !!r.waiting)", 30000);
  assert.equal(await visible(b, '#update-banner'), false, 'no update over a playing stream');
  await press(b, { expr: `(${tileOf('Mara')})?.querySelector('.stream-stop')` }, 'Stop watching');
  await waitFor(b, 'update offered', `${q('#update-banner')}?.matches(':modal')`, 30000);
  await sweep('the update dialog on the call screen');
  await device(b, 390, 844, true);
  await press(b, '#update-later', 'Skip the update');
  await press(b, '#call-back', 'Back to chat');
  await waitFor(b, 'back in the chat', ON_GENERAL);
  await sweep('the chat after skipping the update');
  assert.equal(await visible(b, '#update-banner'), false, 'skip persists across navigation');
  assert.deepEqual(failures, [], 'controls under 44 × 44: ' + failures.join(' | '));
  await device(b, 390, 844, true);
  await press(b, '#call-pill-leave', 'the pill’s Leave');
  await waitFor(b, 'left', "document.body.dataset.call === 'none'");
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return swept.length + ' states at ' + SIZES.map(([w, hgt]) => w + ' × ' + hgt).join(', ') + ', all in the phone layout: ' + swept.join('; ') + '; none under 44 × 44';
});

// Sol's tenth-round soundboard repro: the panel opened in the Lounge call at
// 844 × 390, then the phone turned to 390 × 844: the panel stayed at x 397,
// wholly off screen. Every turn and size change places an open picker again:
// after each turn (both ways, opened in either orientation) the panel is
// inside the window, and Stop audio and Manage / Upload are hit at their
// centres.
section('soundboard-turn', async () => {
  const b = await open('soundboard-turn', { media: true });
  const panel = `${q('#soundboard-popover')}.matches(':popover-open')`;
  const reachable = `${panel} && (() => {
    const p = ${q('#soundboard-popover')}.getBoundingClientRect();
    if (p.left < -0.5 || p.top < -0.5 || p.right > innerWidth + 0.5 || p.bottom > innerHeight + 0.5) return false;
    return [...${q('#soundboard-popover')}.querySelectorAll('.picker-head-row button')].filter((x) => x.checkVisibility()).every((x) => {
      const r = x.getBoundingClientRect(), hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
      return r.width > 0 && !!hit && x.contains(hit);
    }) && ${q('#soundboard-popover')}.querySelectorAll('.picker-head-row button').length >= 2;
  })()`;
  const where = () => b.evaluate(`JSON.stringify({ open: ${panel}, panel: (() => { const r = ${q('#soundboard-popover')}.getBoundingClientRect(); return [r.left, r.top, r.right, r.bottom].map(Math.round); })(), size: [innerWidth, innerHeight], layout: document.body.dataset.layout })`);
  const steps = [];
  const check = async (label) => {
    try { await waitFor(b, label, reachable, 10000); } catch (e) { throw Error(e.message + ' ' + await where()); }
    await wait(400);
    assert.ok(await b.evaluate(reachable), label + ' (after settling) ' + await where());
    steps.push(label);
  };
  await device(b, 844, 390, true);
  await joinLounge(b);
  await waitFor(b, 'the call screen', "document.body.dataset.callHere === 'true'");
  for (const [[w, hgt], [w2, h2]] of [[[844, 390], [390, 844]], [[390, 844], [844, 390]]]) {
    await device(b, w, hgt, true);
    if (!(await b.evaluate(panel))) {
      await press(b, '.call-dock [data-action=dock-soundboard]', 'Soundboard');
    }
    await check('opened at ' + w + ' × ' + hgt + ': inside, Stop audio and Manage / Upload hit');
    await device(b, w2, h2, true);
    await check('turned to ' + w2 + ' × ' + h2 + ': inside, Stop audio and Manage / Upload hit');
    await device(b, w, hgt, true);
    await check('turned back to ' + w + ' × ' + hgt + ': inside, Stop audio and Manage / Upload hit');
    await b.evaluate(`${q('#soundboard-popover')}.hidePopover()`);
  }
  // Sol's round-10 repro: open at 390 × 844, pinched to 2× around the
  // top-left. Against the visual viewport (the part on screen): the panel
  // inside it and no wider than it less 16 px, its header actions (Stop
  // audio, Manage / Upload) inside and hit at their centres, every action
  // within its width (the list scrolls inside the panel); then panned with
  // the panel open: placed again inside the new view.
  await device(b, 390, 844, true);
  // The host metadata drives the real clip renderer, independently of uploads
  // performed by other sections. The two names stress both grid columns.
  await b.evaluate(`(() => {
    const fetch = window.fetch;
    window.fetch = (url, init) => {
      if (init?.body && JSON.parse(init.body).request?.command?.op === 'list_soundboard') {
        const clips = ['Long first sound', 'Long second sound'].map((name,i) => ({clip_id:i+1,name,duration_ms:90000}));
        return Promise.resolve(Response.json({ok:true,result:{clips}}));
      }
      return fetch(url, init);
    };
  })()`);
  await press(b, '.call-dock [data-action=dock-soundboard]', 'Soundboard');
  await check('opened at 390 × 844 (before the zoom): inside, Stop audio and Manage / Upload hit');
  const inView = `${panel} && (() => {
    const v = visualViewport, pop = ${q('#soundboard-popover')}, p = pop.getBoundingClientRect();
    const inside = (r) => r.left >= v.offsetLeft - 0.5 && r.top >= v.offsetTop - 0.5 && r.right <= v.offsetLeft + v.width + 0.5 && r.bottom <= v.offsetTop + v.height + 0.5;
    if (!inside(p) || p.width > v.width - 16 + 0.5) return false;
    const heads = [...pop.querySelectorAll('.picker-head-row button')].filter((x) => x.checkVisibility());
    const across = [...pop.querySelectorAll('button')].filter((x) => x.checkVisibility());
    const grid = pop.querySelector('.soundboard-grid');
    const clips = [...pop.querySelectorAll('.sb-clip-btn')];
    if (clips.length !== 2 || clips.some(x => {
      const r = x.getBoundingClientRect(), g = grid.getBoundingClientRect();
      return r.left < g.left - 0.5 || r.right > g.right + 0.5;
    })) return false;
    return heads.length >= 2 && heads.every((x) => {
      const r = x.getBoundingClientRect(), hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
      return inside(r) && !!hit && x.contains(hit);
    }) && across.every((x) => { const r = x.getBoundingClientRect(); return r.left >= Math.max(p.left, v.offsetLeft) - 0.5 && r.right <= Math.min(p.right, v.offsetLeft + v.width) + 0.5; });
  })()`;
  const zoomWhere = () => b.evaluate(`JSON.stringify({ open: ${panel}, view: [visualViewport.offsetLeft, visualViewport.offsetTop, visualViewport.width, visualViewport.height, visualViewport.scale].map((n) => Math.round(n * 10) / 10), panel: (() => { const r = ${q('#soundboard-popover')}.getBoundingClientRect(); return [r.left, r.top, r.right, r.bottom].map((n) => Math.round(n * 10) / 10); })(), heads: [...${q('#soundboard-popover')}.querySelectorAll('.picker-head-row button')].map((x) => { const r = x.getBoundingClientRect(); return (x.textContent.trim() || x.getAttribute('aria-label')) + ' ' + [r.left, r.top, r.right, r.bottom].map(Math.round).join(','); }) })`);
  const zoomCheck = async (label) => {
    try { await waitFor(b, label, inView, 10000); } catch (e) { throw Error(e.message + ' ' + await zoomWhere()); }
    await wait(400);
    assert.ok(await b.evaluate(inView), label + ' (after settling) ' + await zoomWhere());
    steps.push(label);
  };
  await b.send('Input.synthesizePinchGesture', { x: 4, y: 4, scaleFactor: 2, gestureSourceType: 'mouse' }, { timeoutMs: 20000 });
  await waitFor(b, 'zoomed 2× around the top-left', 'visualViewport.scale > 1.9');
  await zoomCheck('390 × 844 pinched to 2× around the top-left: the panel, Stop audio and Manage / Upload inside the visual viewport');
  for (const dy of [4000, -4000]) {
    const before = await b.evaluate('visualViewport.offsetTop');
    const [x, y] = await b.evaluate(`(() => {
      const v = visualViewport, p = ${q('#soundboard-popover')}.getBoundingClientRect();
      const spots = [[v.offsetLeft + 3, v.offsetTop + 3], [v.offsetLeft + v.width - 3, v.offsetTop + 3], [v.offsetLeft + 3, v.offsetTop + v.height - 3], [v.offsetLeft + v.width - 3, v.offsetTop + v.height - 3]];
      return spots.find(([x, y]) => x < p.left || x > p.right || y < p.top || y > p.bottom) || spots[0];
    })()`);
    await b.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x, y, deltaX: 0, deltaY: dy });
    await until('the view panned ' + (dy > 0 ? 'down' : 'up'), async () => Math.abs((await b.evaluate('visualViewport.offsetTop')) - before) > 20, 10000).catch(async (e) => { throw Error(e.message + ' ' + await zoomWhere()); });
    await zoomCheck('zoomed 2×, panned ' + (dy > 0 ? 'down' : 'up') + ' with the panel open: placed again inside the view');
  }
  await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 1 });
  await b.send('Emulation.resetPageScaleFactor').catch(() => {});
  await waitFor(b, 'zoom back', 'visualViewport.scale < 1.05');
  await b.evaluate(`${q('#soundboard-popover')}.hidePopover()`);
  await device(b, 390, 844, true);
  await press(b, '.call-dock [data-action=dock-leave]', 'Leave');
  await waitFor(b, 'left', "document.body.dataset.call === 'none'");
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return steps.join('; ');
});

// Sol's round-10 picker zoom, for the composer's pickers too: in #general
// at 390 × 844, the emoji and GIF pickers opened, then pinched to 2× around
// the top-left: each inside the visual viewport, no wider than it less
// 16 px, its first row's controls inside and hit at their centres, every
// control within the view's width (the rest scrolls inside the panel).
section('picker-zoom', async () => {
  const b = await open('picker-zoom');
  await openGeneral(b);
  const steps = [];
  for (const [id, button, name] of [['emoji-popover', '#emoji-btn', 'the emoji picker'], ['gif-popover', '#gif-btn', 'the GIF picker']]) {
    const pop = q('#' + id);
    const inView = `${pop}.matches(':popover-open') && (() => {
      const v = visualViewport, pop = ${pop}, p = pop.getBoundingClientRect();
      const inside = (r) => r.left >= v.offsetLeft - 0.5 && r.top >= v.offsetTop - 0.5 && r.right <= v.offsetLeft + v.width + 0.5 && r.bottom <= v.offsetTop + v.height + 0.5;
      if (!inside(p) || p.width > v.width - 16 + 0.5) return false;
      const controls = [...pop.querySelectorAll('button, input:not([type=file]), [role=tab]')].filter((x) => x.checkVisibility());
      const head = [...(pop.querySelector('.picker-head-row')?.querySelectorAll('button, input:not([type=file])') || [])].filter((x) => x.checkVisibility());
      return controls.length > 0 && head.every((x) => {
        const r = x.getBoundingClientRect(), hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
        return inside(r) && !!hit && (x === hit || x.contains(hit));
      }) && controls.every((x) => { const r = x.getBoundingClientRect(); return r.left >= v.offsetLeft - 0.5 && r.right <= v.offsetLeft + v.width + 0.5; });
    })()`;
    const where = () => b.evaluate(`JSON.stringify({ open: ${pop}.matches(':popover-open'), view: [visualViewport.offsetLeft, visualViewport.offsetTop, visualViewport.width, visualViewport.height, visualViewport.scale].map((n) => Math.round(n * 10) / 10), panel: (() => { const r = ${pop}.getBoundingClientRect(); return [r.left, r.top, r.right, r.bottom].map((n) => Math.round(n * 10) / 10); })(), wide: [...${pop}.querySelectorAll('button, input:not([type=file])')].filter((x) => x.checkVisibility()).map((x) => { const r = x.getBoundingClientRect(); return [x.id || x.className || x.localName, Math.round(r.left), Math.round(r.right)]; }).filter(([, l, r]) => l < visualViewport.offsetLeft - 0.5 || r > visualViewport.offsetLeft + visualViewport.width + 0.5).slice(0, 6) })`);
    await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 1 });
    await waitFor(b, name + ': unzoomed', 'visualViewport.scale < 1.05');
    await press(b, button, name + '’s button');
    await waitFor(b, name + ' open', `${pop}.matches(':popover-open')`);
    await b.send('Input.synthesizePinchGesture', { x: 4, y: 4, scaleFactor: 2, gestureSourceType: 'mouse' }, { timeoutMs: 20000 });
    await waitFor(b, name + ': zoomed 2× around the top-left', 'visualViewport.scale > 1.9');
    const label = name + ' at 390 × 844 pinched to 2×: inside the visual viewport';
    try { await waitFor(b, label, inView, 10000); } catch (e) { throw Error(e.message + ' ' + await where()); }
    await wait(400);
    assert.ok(await b.evaluate(inView), label + ' (after settling) ' + await where());
    steps.push(label);
    await b.evaluate(`${pop}.hidePopover()`);
    await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 1 });
    await b.send('Emulation.resetPageScaleFactor').catch(() => {});
  }
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return steps.join('; ');
});

// Sol's tenth-round go-live row: in #general, the phone's "Mara is live"
// row around the 44 px Watch, 12 px in from the feed's sides, at 390 × 844,
// 375 × 667 and 320 × 568; on a desktop its 28 px Watch. Since rc.8 (owner
// feedback) a quiet line, without the card's border.
section('live-card', async () => {
  const b = await open('live-card');
  await openGeneral(b);
  const card = `#feed .ev[data-room="${h.channels.lounge}"][data-member="${h.members.mara.member_id}"]`;
  await waitFor(b, 'Mara’s go-live card', `!!${q(card)}`, 20000);
  const measure = () => b.evaluate(`(() => {
    const c = ${q(card)}; c.scrollIntoView({ block: 'center' });
    const s = getComputedStyle(c), w = c.querySelector('.ev-watch');
    return { h: Math.round(c.getBoundingClientRect().height * 10) / 10, watch: Math.round(w.getBoundingClientRect().height * 10) / 10,
      padding: [s.paddingTop, s.paddingRight, s.paddingBottom, s.paddingLeft].join(' '), border: s.borderTopWidth,
      inset: (() => { const r = c.getBoundingClientRect(), f = c.parentElement.getBoundingClientRect(); return [Math.round(r.left - f.left), Math.round(f.right - r.right)]; })() };
  })()`);
  const steps = [];
  for (const [w, hgt] of [[390, 844], [375, 667], [320, 568]]) {
    await device(b, w, hgt, true);
    await wait(300);
    const m = await measure();
    // rc.8 (owner feedback): a quiet system line, no box, its Watch still a
    // 44 px target.
    assert.deepEqual([m.watch, m.border], [44, '0px'], w + ' × ' + hgt + ': an unboxed row around the 44 px Watch ' + JSON.stringify(m));
    assert.ok(m.h >= 44 && m.h <= 56, w + ' × ' + hgt + ': the row no taller than its Watch and padding ' + JSON.stringify(m));
    assert.deepEqual(m.inset, [12, 12], w + ' × ' + hgt + ': 12 px in from the feed’s sides ' + JSON.stringify(m));
    steps.push(w + ' × ' + hgt + ' ' + m.h + ' px');
  }
  await device(b, 1440, 900, false);
  await wait(300);
  const d = await measure();
  assert.deepEqual([d.watch, d.border], [28, '0px'], '1440 × 900: the desktop row, unboxed, its 28 px Watch ' + JSON.stringify(d));
  assert.ok(d.h >= 28 && d.h <= 44, '1440 × 900: no taller than before (44 px) ' + JSON.stringify(d));
  steps.push('1440 × 900 ' + d.h + ' px');
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return 'Mara’s go-live card in #general: ' + steps.join(', ');
});

// Sol's tenth-round minor: a 1024 × 768 touch tablet watching a stream,
// its window made 1024 × 390 (sideways in shape, but not a phone: the
// screen's short side is 768): the stream does not fill the window. A
// phone turned sideways (844 × 390) still fills it.
section('tablet-fill', async () => {
  const b = await open('tablet-fill', { width: 1024, height: 768, media: true });
  await joinLounge(b);
  await mediaStep(b, 'Mara watched', watchNamed(b, 'Mara'), `${inRoom('Lounge')} && ${playing('Mara')}`);
  const filled = `document.body.dataset.streamFill === 'true' || (${tileOf('Mara')})?.dataset.fill === 'true'`;
  const state = () => b.evaluate(`JSON.stringify({ fill: document.body.dataset.streamFill || null, tile: (${tileOf('Mara')})?.dataset.fill || null, layout: document.body.dataset.layout, size: [innerWidth, innerHeight], screen: [screen.width, screen.height] })`);
  assert.equal(await b.evaluate(filled), false, '1024 × 768: not filled ' + await state());
  await device(b, 1024, 390, true, [1024, 768]);
  await wait(1200);
  assert.equal(await b.evaluate(filled), false, 'the tablet’s window 1024 × 390 (screen 1024 × 768): not filled ' + await state());
  await device(b, 844, 390, true);
  await waitFor(b, 'a phone turned sideways (844 × 390): filled', `document.body.dataset.streamFill === 'true' && (${tileOf('Mara')})?.dataset.fill === 'true'`, 20000);
  await device(b, 390, 844, true);
  await waitFor(b, 'upright: not filled', `document.body.dataset.streamFill !== 'true'`, 20000);
  // Sol's round-10 voice-phone repro: a 390 × 844 phone whose screen reports
  // landscape-primary at angle 0 (Chromium, with no screen orientation
  // given): the viewport is portrait, so the stream stays inline with the
  // call around it (header, avatars, controls), not filled.
  await b.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 3, mobile: true, screenWidth: 390, screenHeight: 844, screenOrientation: { type: 'landscapePrimary', angle: 0 } });
  await waitFor(b, 'the screen reporting landscape-primary at 390 × 844', "screen.orientation?.type === 'landscape-primary' && innerWidth === 390");
  await wait(1200);
  const inline = `!(${filled}) && document.body.dataset.layout === 'phone' && ${playing('Mara')} && ${q('.call-dock [data-action=dock-leave]')}.checkVisibility() && (() => { const r = (${tileOf('Mara')}).getBoundingClientRect(); return r.height < innerHeight * 0.6; })()`;
  assert.ok(await b.evaluate(inline), '390 × 844 with the screen reporting landscape-primary: inline, the call around it ' + await state());
  // Keep the focused field and physical screen unchanged while the window
  // crosses the CSS orientation breakpoint and the keyboard reports closing.
  await device(b, 430, 872, true, [430,932]);
  await b.evaluate(`(() => {
    const field = document.body.appendChild(document.createElement('textarea'));
    field.id = 'resize-probe'; field.focus();
    const vk = navigator.virtualKeyboard;
    Object.defineProperty(vk, 'boundingRect', {configurable:true, get:() => new DOMRect(0,0,430,window.keyboardReported || 0)});
    vk.overlaysContent = false;
  })()`);
  await device(b, 430, 400, true, [430,932]);
  await waitFor(b, 'focused same-width landscape window fills', `matchMedia('(orientation: landscape)').matches && ${filled}`);
  for (const [height, chip] of [[252,'open'],[0,'closed']]) {
    await b.evaluate(`window.keyboardReported = ${height}; navigator.virtualKeyboard.dispatchEvent(new Event('geometrychange'))`);
    await waitFor(b, 'reported height '+height+' while still focused', `document.activeElement.id === 'resize-probe' && innerHeight === 400 && document.body.dataset.keyboard === '${chip}'`);
  }
  await b.evaluate("document.getElementById('resize-probe').remove()");
  await device(b, 430, 872, true, [430,932]);
  await waitFor(b, 'back upright', `!(${filled})`);
  await b.evaluate(`const draft = document.getElementById('message'); draft.focus(); draft.value = 'still typing'; draft.dispatchEvent(new Event('input',{bubbles:true}));
    window.keyboardReported = 252; navigator.virtualKeyboard.dispatchEvent(new Event('geometrychange'));`);
  await waitFor(b, 'focused composer with positive keyboard geometry', "document.activeElement.id === 'message' && navigator.virtualKeyboard.boundingRect.height === 252 && document.body.dataset.keyboard === 'open'");
  await device(b, 430, 400, true, [430,932]);
  await b.evaluate('new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(done)))');
  assert.equal(await b.evaluate(filled), false, 'portrait keyboard must keep the watched stream inline ' + await state());
  assert.ok(await b.evaluate(`(() => {
    const m=document.getElementById('message'), r=m.getBoundingClientRect();
    return document.body.dataset.keyboard === 'open' && m === document.activeElement && m.value === 'still typing' &&
      m.contains(document.elementFromPoint(r.x+r.width/2,r.y+r.height/2));
  })()`), 'focused draft remains usable with the keyboard up');
  await b.evaluate("document.activeElement.blur(); delete navigator.virtualKeyboard.boundingRect");
  await device(b, 390, 844, true);
  await press(b, '.call-dock [data-action=dock-leave]', 'Leave');
  await waitFor(b, 'left', "document.body.dataset.call === 'none'");
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return 'a tablet’s 1024 × 390 window (screen 1024 × 768) not filled; a phone at 844 × 390 filled; 390 × 844 with the screen reporting landscape-primary: inline, not filled; focused resize to 430 × 400 fills; keyboard geometry 252 → 0 closes the chip';
});

// Every Watch notes where it was pressed (Sol's sixth-round repro: the
// phone drawer's LIVE tag from #general, then Stop watching on the stage,
// stayed in the Lounge). Each entry point, then Stop watching on the stage:
// the drawer's LIVE tag, the go-live row's Watch and /watch from #general
// return there; the room's own stage offer (its preview) stays on the
// room's stage; on a desktop the sidebar's LIVE tag, and the go-live row
// the same (Focus starts no watch). (The command palette and notifications
// offer no Watch.)
section('watch-entry', async () => {
  const b = await open('watch-entry', { media: true });
  const lounge = `#voice-room-${h.channels.lounge}`;
  const maraRow = `#feed .ev[data-room="${h.channels.lounge}"][data-member="${h.members.mara.member_id}"] .ev-watch`;
  const done = [];
  // From `where` (opened first, again on a busy host's retry), `start`, then
  // Stop watching on the stage: back to `back`.
  const entry = async (label, where, start, back, backName) => {
    await mediaStep(b, label + ': watching Mara', async () => {
      await where();
      await start();
    }, `${inRoom('Lounge')} && ${playing('Mara')}`);
    await press(b, { expr: `(${tileOf('Mara')})?.querySelector('.stream-stop')` }, label + ': Stop watching on the stage');
    await waitFor(b, label + ': Stop watching returns to ' + backName, `${back} && !document.querySelector('#room-media .media-tile')`, 20000);
    assert.equal(await b.evaluate('document.body.dataset.call'), 'none', label + ': no call joined');
    // Not just for a moment.
    await wait(500);
    assert.ok(await b.evaluate(back), label + ': still on ' + backName);
    if (await b.evaluate("document.body.dataset.navOpen === 'true'")) await press(b, '#nav-close', 'Close channels');
    done.push(label + ' → ' + backName);
  };
  const general = async () => {
    if (!(await b.evaluate(ON_GENERAL))) await openGeneral(b);
    if (await b.evaluate("document.body.dataset.navOpen === 'true'")) await press(b, '#nav-close', 'Close channels');
  };
  // The room's preview without joining it (its row joins): an occupant row
  // opens the room's stage (a live person's row watches them, rc.8 P8-S).
  const loungeStage = async () => {
    await b.evaluate(`${q(lounge + ' .room-member:not(:has(.occupant-live-tag))')}.click()`);
    await waitFor(b, 'the Lounge’s stage', `${inRoom('Lounge')} && !!${q(OFFER)}`, 30000);
    if (await b.evaluate("document.body.dataset.navOpen === 'true'")) await press(b, '#nav-close', 'Close channels');
  };
  const slash = async () => {
    await b.evaluate(`(() => { const m = ${q('#message')}; m.value = '/watch mara'; m.dispatchEvent(new Event('input', { bubbles: true })); ${q('#compose-form')}.requestSubmit(); })()`);
  };
  for (const layout of ['phone', 'desktop']) {
    if (layout === 'desktop') await device(b, 1440, 900, false);
    await entry(layout + ', the ' + (layout === 'phone' ? 'drawer' : 'sidebar') + '’s LIVE tag', general, () => fromSidebar(b, `${lounge} .occupant-live-tag[data-member-id="${h.members.mara.member_id}"]`, 'Mara’s LIVE tag'), ON_GENERAL, '#general');
    await entry(layout + ', the go-live row’s Watch', general, async () => {
      await waitFor(b, 'Mara’s Watch in #general', `!!${q(maraRow)}?.checkVisibility()`, 30000);
      await press(b, maraRow, 'Mara’s Watch');
    }, ON_GENERAL, '#general');
    await entry(layout + ', /watch', general, slash, ON_GENERAL, '#general');
    await entry(layout + ', the room’s stage offer', loungeStage, () => press(b, OFFER, 'the stage’s Watch'), inRoom('Lounge'), 'the Lounge’s stage');
  }
  // No entry from the stage's Focus: it lays out a stream you watch and
  // never starts one (merge ruling: WP7's Focus).
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return done.join('; ');
});

// Two streams in two rooms (Sol's third repro): Mara in the Lounge watched
// from #general, Theo in Squad up added from the sidebar (the stage moves to
// Squad up). Stopping one shows the other in its own room; stopping the last
// returns to #general. Stops from the stage and from the sidebar (the
// member's LIVE tag), on a phone and on a desktop, with real taps and clicks:
// a phone reaches the sidebar from the chat (Back to chat, the drawer), so a
// stop there leaves the chat on screen and the other stream is shown again
// from its go-live row.
section('cross-room', async () => {
  await theoLive(h.channels.squad);
  const b = await open('cross-room', { media: true });
  const sidebar = sidebarTag;
  const onGeneral = ON_GENERAL;
  const stopFromSidebar = async (room, member) => {
    const name = h.demo.members.find((m) => m.key === member)?.name || member;
    await waitFor(b, 'the sidebar offers Stop watching ' + name, `${q(sidebar(room, member))}?.getAttribute('aria-label') === ${JSON.stringify('Stop watching ' + name + '’s stream')}`, 20000);
    await fromSidebar(b, sidebar(room, member), name + '’s LIVE tag');
  };
  const stopOnStage = (name) => press(b, { expr: `(${tileOf(name)})?.querySelector('.stream-stop')` }, name + '’s Stop watching');
  const stillPlaying = async (label, name) => {
    const frames = await b.evaluate(`(${tileOf(name)}).querySelector('video').getVideoPlaybackQuality().totalVideoFrames`);
    await waitFor(b, label, `${playing(name)} && (${tileOf(name)}).querySelector('video').getVideoPlaybackQuality().totalVideoFrames > ${frames + 10}`, 20000);
  };
  // Mara from #general, then Theo from the sidebar: the stage shows Squad up.
  const watchBoth = async (label) => {
    await watchMaraFromGeneral(b, label);
    await mediaStep(b, label + ': Theo added from the sidebar', () => fromSidebar(b, sidebar('squad', 'theo'), 'Theo’s LIVE tag'), `${inRoom('Squad up')} && ${playing('Theo')}`);
  };
  // The last stop goes back to where that stream was watched from (WP7's
  // per-stream origin, merge ruling): #general, or the Lounge for Theo
  // added from its sidebar while the Lounge's stage was shown (desktop).
  const lastStopReturns = async (label, toLounge = false) => {
    if (toLounge) await waitFor(b, label + ': the last stop returns to the Lounge (where Theo was watched from)', `${inRoom('Lounge')} && !${q('#room-media .media-tile')}`, 20000);
    else await waitFor(b, label + ': the last stop returns to #general', onGeneral, 20000);
    assert.equal(await b.evaluate("document.querySelectorAll('#room-media .media-tile video').length"), 0, label + ': nothing still watched');
    if (await b.evaluate("document.body.dataset.navOpen === 'true'")) await press(b, '#nav-close', 'Close channels');
    await waitFor(b, label + ': drawers closed', "document.body.dataset.navOpen === 'false'");
  };
  const phone = () => b.evaluate("document.body.dataset.layout === 'phone'");
  // A phone reaches the sidebar from the chat (Back to chat): a stop there
  // leaves the chat on screen, the other stream still watched; its go-live
  // row's Watch shows it again on its room's stage.
  const otherKept = async (label, name, room, member, roomName) => {
    await waitFor(b, label + ': still on #general, ' + name + ' still watched', `${onGeneral} && !!(${tileOf(name)})?.querySelector('video') && document.querySelectorAll('#room-media .media-tile video').length === 1`, 20000);
    await press(b, '#nav-close', 'Close channels');
    await waitFor(b, label + ': ' + name + '’s Watch in #general', `document.body.dataset.navOpen === 'false' && !!(${chatWatch(room, member)})`, 20000);
    await press(b, { expr: chatWatch(room, member) }, name + '’s Watch in #general');
    await waitFor(b, label + ': ' + name + ' shown in ' + roomName, `${inRoom(roomName)} && ${playing(name)}`, 20000);
  };
  const runs = {
    // Sol's order: Theo stopped on the stage shows Mara in the Lounge; Mara
    // stopped from the sidebar then returns to #general.
    'Theo on the stage, then Mara from the sidebar': async (label) => {
      await stopOnStage('Theo');
      await waitFor(b, label + ': Mara shown in the Lounge', `${inRoom('Lounge')} && !(${tileOf('Theo')})`, 20000);
      await stillPlaying(label + ': Mara playing', 'Mara');
      await stopFromSidebar('lounge', 'mara');
    },
    'Theo from the sidebar, then Mara on the stage': async (label) => {
      await stopFromSidebar('squad', 'theo');
      if (await phone()) await otherKept(label, 'Mara', 'lounge', 'mara', 'Lounge');
      await waitFor(b, label + ': Mara shown in the Lounge', `${inRoom('Lounge')} && !(${tileOf('Theo')})`, 20000);
      await stillPlaying(label + ': Mara playing', 'Mara');
      await stopOnStage('Mara');
    },
    // Mara (not on the stage) stopped from the sidebar: Theo's stage stays.
    'Mara from the sidebar, then Theo on the stage': async (label) => {
      await stopFromSidebar('lounge', 'mara');
      if (await phone()) await otherKept(label, 'Theo', 'squad', 'theo', 'Squad up');
      await waitFor(b, label + ': Theo still shown in Squad up', `${inRoom('Squad up')} && !(${tileOf('Mara')})`, 20000);
      await stillPlaying(label + ': Theo playing', 'Theo');
      await stopOnStage('Theo');
      return !(await phone());
    },
  };
  const done = [];
  for (const layout of ['phone', 'desktop']) {
    if (layout === 'desktop') await device(b, 1440, 900, false);
    for (const [name, run] of Object.entries(runs)) {
      const label = layout + ', ' + name;
      await watchBoth(label);
      await lastStopReturns(label, await run(label));
      done.push(label);
    }
  }
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  await theoGone();
  return done.join('; ') + ': the other stream shown in its own room (a phone’s sidebar stop keeps the chat, its go-live row shows the other), the last stop back to where it was watched from (#general; the Lounge for Theo added there on a desktop); real taps and clicks, the drawer from Back to chat';
});

section('desktop', async () => {
  const b = await open('desktop', { width: 1440, height: 900, mobile: false, media: true });
  for (const [w, hgt] of [[1440, 900], [820, 560]]) {
    await device(b, w, hgt, false);
    await waitFor(b, `desktop layout at ${w}`, "document.body.dataset.layout !== 'phone'");
    await joinLounge(b);
    await waitFor(b, 'voice panel at ' + w, "!!document.querySelector('.media-call')?.textContent.includes('Voice connected')", 30000);
    await openGeneral(b);
    const shown = await b.evaluate(`['#call-pill', '#call-chip', '#call-back', '.viewer-bar', '#compose-more', '.tile-tools', '#room-count'].filter((s) => document.querySelector(s)?.checkVisibility())`);
    assert.deepEqual(shown, [], `no phone parts at ${w} × ${hgt}`);
    assert.equal(await visible(b, '.media-call .vc-top'), true, `the voice panel as before at ${w}`);
    assert.equal(await b.evaluate('getComputedStyle(document.querySelector(".workspace")).position'), 'static', `the workspace flows at ${w}`);
    await click(b, '[data-action=leave-voice]');
    await waitFor(b, 'left at ' + w, "document.body.dataset.call === 'none'");
  }
  await closeBrowser(b);
  return '1440 × 900 and 820 × 560: no phone parts, the voice panel as before';
});

section('update', async () => {
  const b = await open('update', { before: plantForeign });
  await waitFor(b, 'tab 1 controlled', '!!navigator.serviceWorker.controller', 30000);
  const buildA = h.worker.salt;
  const shellA = await shellOf(b);
  // A page opened before the worker existed names build A: the worker
  // answers it from build A; loaded again, too.
  assert.deepEqual(await controllerVersion(b), { version: shellA.version, page: shellA.version }, 'the first page names build A');
  await b.navigate(h.origin + '/client/', 30000);
  await waitFor(b, 'tab 1 signed in from the shell', SIGNED_IN, 30000);
  assert.deepEqual(await controllerVersion(b), { version: shellA.version, page: shellA.version });
  // A second tab on build A.
  const { targetId } = await b.send('Target.createTarget', { url: 'about:blank', background: true }, { sessionId: null });
  const { sessionId } = await b.send('Target.attachToTarget', { targetId, flatten: true }, { sessionId: null });
  const tab2 = Object.create(b);
  tab2.sessionId = sessionId;
  tab2.label = 'tab2';
  await tab2.send('Page.enable', {}, { timeoutMs: 90000 });
  await tab2.navigate(h.origin + '/client/');
  await waitFor(tab2, 'tab 2 signed in', SIGNED_IN, 90000);
  await waitFor(tab2, 'tab 2 controlled', '!!navigator.serviceWorker.controller', 90000);
  assert.equal(await buildSeen(b), buildA);
  assert.equal(await buildSeen(tab2), buildA);
  const rejoining = process.argv.includes('--rejoin');
  if (rejoining) {
    await b.evaluate(`document.querySelector('#voice-room-${h.channels.lounge} [data-action=join-voice]').click()`);
    await waitFor(b, 'listen option', '!!document.querySelector(".join-prompt [data-action=listen-only]")');
    await b.evaluate("document.querySelector('.join-prompt [data-action=listen-only]').click()");
    await waitFor(b, 'listener joined', "document.querySelector('.media-call')?.textContent.includes('Listening')");
    await waitFor(tab2, 'other tab sees voice', "!document.querySelector('#voice-transfer').hidden");
  }
  // Build B: tab 1 offers Reload, takes it.
  assert.equal(await visible(b, '#update-banner'), false, 'matching server build stays quiet');
  h.bumpShell();
  const buildB = h.worker.salt;
  const shellB = await shellOf(b);
  assert.notEqual(shellB.version, shellA.version);
  await b.evaluate("window.dispatchEvent(new Event('online'))");
  await waitFor(b, 'update offered', `${q('#update-banner')}?.checkVisibility() && ${q('#update-banner')}.textContent.includes('new version')`, 30000);
  assert.deepEqual(await controllerVersion(b), { version: shellA.version, page: shellA.version }, 'tab 1 keeps build A until Reload');
  assert.equal(await buildSeen(b, '/client/live.css'), buildA);
  // Measured at rest: the banner scales in, and 0.985 of 44 px reads 43.
  await waitFor(b, 'update banner settled', `${q('#update-banner')}.getAnimations({ subtree: true }).every((x) => x.playState !== 'running')`, 30000);
  assert.deepEqual(await tinyTargets(b, '#update-banner'), [], 'update banner targets under 44 px');
  await b.evaluate('window.beforeUpdate = true');
  await click(b, '#update-reload');
  await reloadedOn(b, 'tab 1 reloaded on build B', shellB.version);
  await waitFor(b, 'tab 1 signed in on build B', SIGNED_IN, 30000);
  assert.equal(await buildSeen(b), buildB, 'tab 1 now gets build B');
  if (rejoining) {
    await waitFor(b, 'listener rejoined new build', "document.querySelector('.media-call')?.textContent.includes('Listening')");
    await waitFor(tab2, 'other tab still sees voice', "!document.querySelector('#voice-transfer').hidden");
    assert.equal(await visible(tab2, '#update-banner'), false);
    await b.evaluate("document.querySelector('[data-action=leave-voice]').click()");
    console.log('PASS installed worker reload rejoined listen-only, second tab deferred');
  }
  // Tab 2 has not reloaded: still build A for every file, told to reload.
  await waitFor(tab2, 'tab 2 told to reload', `${q('#update-banner')}?.checkVisibility() && ${q('#update-banner')}.textContent.includes('another tab')`, 20000);
  for (const file of ['/client/app.mjs', '/client/live.css', '/client/mobile.mjs', '/offline.mjs'])
    assert.equal(await buildSeen(tab2, file), buildA, 'tab 2 still gets build A for ' + file);
  assert.deepEqual(await controllerVersion(tab2), { version: shellB.version, page: shellA.version }, 'tab 2: the new worker, its own build');
  await assertShellOnly(b, 'both builds open', shellB, [shellA.version]);
  await assertForeign(b, 'after the update activated');
  // Tab 2 reloads: build B, and build A's cache goes.
  await tab2.evaluate('location.reload()').catch(() => {});
  await until('tab 2 on build B', async () => (await controllerVersion(tab2).catch(() => null))?.page === shellB.version, 30000);
  await waitFor(tab2, 'tab 2 signed in on build B', SIGNED_IN, 90000);
  assert.equal(await buildSeen(tab2), buildB);
  await until('build A removed', async () => !Object.keys(await cacheStorage(b)).includes(NOISE + shellA.version), 20000);
  await assertShellOnly(b, 'after both reloaded', shellB);
  await assertForeign(b, 'after build A went');
  await b.send('Target.closeTarget', { targetId }, { sessionId: null });
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return 'two tabs, two builds: tab 2 keeps build A for every file after tab 1 took build B; build A’s cache goes once tab 2 reloads; another app’s cache kept';
});

section('retire-dev-ui', async () => {
  const b = await open('retire-dev-ui', { before: async (b) => { await plantForeign(b); await plantOtherWorker(b); } });
  await waitFor(b, 'controlled', '!!navigator.serviceWorker.controller', 30000);
  await waitFor(b, 'shell cached', "caches.keys().then((k) => k.some((n) => n.startsWith('noise-shell-')))");
  const navs = countNavigations(b);
  h.worker.enabled = false;
  try {
    await b.send('Page.reload');
    await waitFor(b, 'the page from the network, the worker gone', `${fromNetwork} && document.readyState === 'complete' && ${noWorker}`, 30000);
    await waitFor(b, 'signed in', SIGNED_IN, 30000);
    assert.equal(await visible(b, '#update-banner'), false, 'no update offered');
    assert.ok(navs.n <= 2, 'at most one extra load (' + navs.n + ')');
    // Loop-proof: the page registers the retiring worker again; it only
    // unregisters, and nothing reloads.
    const settled = navs.n;
    await b.evaluate('window.stayed = true');
    await b.evaluate("navigator.serviceWorker.register('/client/sw.js', { scope: '/client/' }).then(() => true)");
    await waitFor(b, 'the second worker gone by itself', noWorker, 20000);
    await waitFor(b, 'still the same page', 'window.stayed === true');
    assert.equal(navs.n, settled, 'no further loads');
    await assertForeign(b, 'after retiring');
    assert.ok(await otherWorkerKept(b), 'after retiring: another app’s worker stays registered');
  } finally {
    h.worker.enabled = true;
  }
  await closeBrowser(b);
  return 'dev-ui switched off --sw: the first reload ends on a page from the network with no worker, no update offer, no loop';
});

section('retire-windows', async () => {
  const b = await open('retire-windows', { before: async (b) => { await plantForeign(b); await plantOtherWorker(b); } });
  await waitFor(b, 'controlled', '!!navigator.serviceWorker.controller', 30000);
  await waitFor(b, 'shell cached', "caches.keys().then((k) => k.some((n) => n.startsWith('noise-shell-')))");
  // Noise for Windows on the same profile: the bridge exists before the
  // page's scripts. The first launch ends on the host's page, once.
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: BRIDGE });
  const navs = countNavigations(b);
  await b.send('Page.navigate', { url: h.origin + '/client/' });
  await waitFor(b, 'the host’s page, no worker, no shell', `!!window.__noiseDesktop && ${fromNetwork} && document.readyState === 'complete' && ${noWorker}`, 30000);
  assert.ok(navs.n <= 2, 'one launch and at most one reload (' + navs.n + ')');
  const settled = navs.n;
  await b.evaluate('window.stayed = true');
  await waitFor(b, 'still the same page', `window.stayed === true && ${fromNetwork}`);
  assert.equal(navs.n, settled, 'no loop');
  await assertForeign(b, 'Noise for Windows');
  assert.ok(await otherWorkerKept(b), 'Noise for Windows: another app’s worker (' + OTHER_SCOPE + ') stays registered');
  await closeBrowser(b);
  return 'Noise for Windows: the first launch ends on the host’s page (one reload), no Noise worker or cache, no loop; another app’s worker and cache kept';
});

section('teardown', async () => {
  const b = await open('teardown', { before: plantForeign });
  await waitFor(b, 'controlled', '!!navigator.serviceWorker.controller', 30000);
  const shell = await shellOf(b);
  await waitFor(b, 'the whole shell cached', `caches.open(${JSON.stringify(NOISE + shell.version)}).then((c) => c.keys()).then((k) => k.length === ${shell.files.length})`);
  // A private entry planted in Noise's cache and a stray Noise cache: a
  // teardown leaves neither, and leaves another app's cache alone.
  const plant = () => b.evaluate(`(async () => {
    await (await caches.open(${JSON.stringify(NOISE + shell.version)})).put('/api/leak', new Response('private'));
    await (await caches.open(${JSON.stringify(NOISE + 'stray')})).put('/client/', new Response('private'));
    return true;
  })()`);
  // The sweep a session end asks for (pwa.mjs, reason 'session'): waited on
  // by its answer, then Cache Storage is checked once.
  const sessionSweeps = () => b.evaluate("window.__sweeps.filter((s) => s.reason === 'session').length");
  const swept = async (label, before) => {
    await waitFor(b, label, `window.__sweeps.filter((s) => s.reason === 'session').length > ${before}`, 20000);
    const result = await b.evaluate(`window.__sweeps.filter((s) => s.reason === 'session')[${before}]`);
    assert.ok(!result.failed && result.removed.includes(NOISE + 'stray'), label + ': ' + JSON.stringify(result));
    const stored = await cacheStorage(b);
    assert.ok(!stored[NOISE + 'stray'] && !stored[NOISE + shell.version].includes('/api/leak'), label + ': planted entries gone');
  };
  // A session lock (the host refuses this session).
  await plant();
  let before = await sessionSweeps();
  await b.evaluate(`(() => {
    const real = window.fetch;
    window.fetch = (url, init) => {
      let cmd = null;
      try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
      if (cmd?.op === 'list_channels')
        return Promise.resolve(new Response(JSON.stringify({ ok: false, error: 'unauthenticated' }), { status: 200, headers: { 'Content-Type': 'application/json' } }));
      return real(url, init);
    };
    window.dispatchEvent(new Event('noise:refresh'));
  })()`);
  await waitFor(b, 'session locked', `!${q('#session-banner')}.hidden || !${q('#panes')}.checkVisibility()`, 30000);
  await swept('Cache Storage swept on a session lock', before);
  await assertShellOnly(b, 'after a session lock', shell);
  await assertForeign(b, 'after a session lock');
  // Sign-out.
  await b.navigate(h.origin + '/client/'); // without the refusing fetch
  await passwordSignIn(b);
  await plant();
  before = await sessionSweeps();
  await click(b, '#logout');
  await waitFor(b, 'signed out', `${q('#login')}?.checkVisibility() || !${q('#entry')}?.hidden`);
  await swept('Cache Storage swept on sign-out', before);
  await assertShellOnly(b, 'after sign-out', shell);
  await assertForeign(b, 'after sign-out');
  await closeBrowser(b);
  return 'session lock and sign-out: Noise’s caches keep the shell only (planted entries gone); another app’s cache kept';
});

// A second tab in the same browser (the same profile and worker).
async function secondTab(b) {
  const { targetId } = await b.send('Target.createTarget', { url: 'about:blank', background: true }, { sessionId: null });
  const { sessionId } = await b.send('Target.attachToTarget', { targetId, flatten: true }, { sessionId: null });
  const tab = Object.create(b);
  tab.sessionId = sessionId;
  tab.label = 'tab2';
  tab.targetId = targetId;
  await tab.send('Page.enable');
  return tab;
}
const cacheEntries = (b, version) => b.evaluate(`caches.has(${JSON.stringify(NOISE + version)}).then(async (has) => has ? (await (await caches.open(${JSON.stringify(NOISE + version)})).keys()).length : -1)`);

// Signed in, in stages with their own timings (Sol's round-10 eviction
// note: one broad wait said nothing about where a slow start stopped): the
// app booted (its layout chosen), the session (the panes shown), the feed
// (#general's seeded messages). A stage that times out reports the worker,
// the navigation and the page's last requests.
const READY_STAGES = [
  ['app boot', "document.readyState !== 'loading' && !!document.body.dataset.layout"],
  ['session', "!!document.querySelector('#panes') && !document.querySelector('#panes').hidden"],
  ['feed', "!!document.querySelector('#feed')?.textContent.includes('joining after Mara')"],
];
const bootState = (b) => b.evaluate(`JSON.stringify({
  ready: document.readyState, layout: document.body.dataset.layout || null,
  panes: !!document.querySelector('#panes') && !document.querySelector('#panes').hidden,
  login: !!document.querySelector('#login')?.checkVisibility(), feed: (document.querySelector('#feed')?.textContent || '').length,
  worker: navigator.serviceWorker.controller ? navigator.serviceWorker.controller.scriptURL.replace(location.origin, '') + ' ' + navigator.serviceWorker.controller.state : null,
  nav: (() => { const n = performance.getEntriesByType('navigation')[0]; return n && { type: n.type, workerStart: Math.round(n.workerStart), status: n.responseStatus, ms: Math.round(n.duration) }; })(),
  requests: performance.getEntriesByType('resource').slice(-15).map((r) => [r.initiatorType, r.name.replace(location.origin, '').slice(0, 60), r.responseStatus, r.workerStart > 0, Math.round(r.duration)]),
})`);
async function readyStaged(b, label, ms = 30000) {
  const start = Date.now();
  const times = [];
  for (const [stage, js] of READY_STAGES) {
    try { await waitFor(b, label + ': ' + stage, js, ms); } catch (e) {
      throw Error(e.message + ' (' + (times.join(', ') || 'no stage reached') + ') ' + await bootState(b).catch((x) => 'no state: ' + x.message));
    }
    times.push(stage + ' ' + (Date.now() - start) + ' ms');
  }
  return times;
}

section('eviction', async () => {
  const b = await open('eviction');
  await waitFor(b, 'controlled', '!!navigator.serviceWorker.controller', 30000);
  await b.navigate(h.origin + '/client/', 30000);
  await readyStaged(b, 'tab 1 from the shell');
  const shellA = await shellOf(b);
  const tab2 = await secondTab(b);
  await tab2.navigate(h.origin + '/client/', 30000);
  await readyStaged(tab2, 'tab 2 signed in');
  assert.equal((await controllerVersion(tab2)).page, shellA.version);
  // Build B; tab 1 takes it, tab 2 stays on build A.
  h.bumpShell();
  const buildB = h.worker.salt;
  const shellB = await shellOf(b);
  await b.evaluate("navigator.serviceWorker.getRegistration('/client/').then((r) => r.update())");
  await waitFor(b, 'update offered', `${q('#update-banner')}?.checkVisibility() && ${q('#update-banner')}.textContent.includes('new version')`, 30000);
  await b.evaluate('window.beforeUpdate = true');
  await click(b, '#update-reload');
  await reloadedOn(b, 'tab 1 on build B', shellB.version);
  await readyStaged(b, 'tab 1 signed in on build B');
  // The browser evicts build A while tab 2 runs it: tab 2 is refused a file
  // rather than given build B's, and offered Reload.
  await b.evaluate(`caches.delete(${JSON.stringify(NOISE + shellA.version)})`);
  const got = await tab2.evaluate(`fetch(${ownFile('client/chat.mjs')}).then((r) => r.ok ? 'answered by ' + r.headers.get('x-noise-dev-build') : 'refused', () => 'refused')`);
  assert.equal(got, 'refused', 'an evicted build’s page gets no other build’s file');
  await waitFor(tab2, 'tab 2 offered Reload', `${q('#shell-reload')}?.checkVisibility()`, 20000);
  await click(tab2, '#shell-reload button');
  await until('tab 2 on build B', async () => (await controllerVersion(tab2).catch(() => null))?.page === shellB.version, 30000);
  await b.send('Target.closeTarget', { targetId: tab2.targetId }, { sessionId: null });
  // The browser evicts the current build: the next load (online) stores it
  // again, verified, and the app then starts offline from it.
  await b.evaluate(`caches.delete(${JSON.stringify(NOISE + shellB.version)})`);
  await b.navigate(h.origin + '/client/', 30000);
  await readyStaged(b, 'signed in from the host');
  await until('build B stored again', async () => (await cacheEntries(b, shellB.version)) === shellB.files.length, 20000);
  // Loaded again, the page comes from the cache now that it is whole.
  await b.navigate(h.origin + '/client/', 30000);
  await readyStaged(b, 'signed in from the shell');
  assert.ok(await b.evaluate("performance.getEntriesByType('navigation')[0].workerStart > 0"), 'answered by the worker');
  await assertShellOnly(b, 'after the current build was evicted', shellB);
  assert.equal(await buildSeen(b), buildB);
  h.worker.offline = true;
  try {
    await b.navigate(h.origin + '/client/', 30000);
    await waitFor(b, 'the app started offline from the shell', "performance.getEntriesByType('navigation')[0].workerStart > 0 && document.body.dataset.layout === 'phone' && !!document.getElementById('call-pill')", 30000);
  } finally {
    h.worker.offline = false;
  }
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return 'an evicted old build: its page is refused other builds’ files and offered Reload; an evicted current build is stored again on the next load and starts offline';
});

section('release-swap', async () => {
  // The host switches release while the worker installs: from the 8th file
  // the install fetches, every script and style is release B's.
  let armed = false, fetched = 0;
  h.worker.onAsset = (path, req) => {
    if (path === '/client/sw.js') { armed = true; return; }
    if (!armed || req.headers['sec-fetch-dest'] !== 'empty') return;
    if (++fetched === 8) { h.worker.release = 'B'; h.bumpShell(); }
  };
  try {
    const b = await open('release-swap');
    await waitFor(b, 'the install refused the mixed shell', "window.__installs.includes('redundant')", 30000);
    assert.ok(fetched > 8, 'the release changed mid-install (' + fetched + ' files)');
    assert.equal(h.worker.release, 'B');
    const builds = Object.keys(await cacheStorage(b)).filter((n) => n.startsWith(NOISE));
    assert.deepEqual(builds, [], 'no shell kept from a mixed install');
    // The next load installs release B whole.
    h.worker.onAsset = null;
    await b.navigate(h.origin + '/client/', 30000);
    await waitFor(b, 'signed in', SIGNED_IN, 30000);
    await waitFor(b, 'release B installed', "window.__installs.includes('activated')", 30000);
    const shell = await shellOf(b);
    await assertShellOnly(b, 'release B', shell);
    const mixed = await b.evaluate(`(async () => {
      const cache = await caches.open(${JSON.stringify(NOISE + shell.version)});
      const out = [];
      for (const request of await cache.keys()) {
        const response = await cache.match(request);
        if (/javascript|css/.test(response.headers.get('content-type')) && !(await response.text()).endsWith('/* release B */' + String.fromCharCode(10))) out.push(new URL(request.url).pathname);
      }
      return out;
    })()`);
    assert.deepEqual(mixed, [], 'every stored script and style is release B’s');
    await closeBrowser(b);
  } finally {
    h.worker.onAsset = null;
    h.worker.release = '';
    h.bumpShell();
  }
  return 'a release switched mid-install: the install fails and keeps nothing; the next load installs the new release whole';
});

// ------------------------------------------------------------- lost shells
// A page's way out when it cannot run: the page's inline Reload notice
// (index.html), the update banner (pwa.mjs) or the worker's offline page.
const WAY_OUT = "[...document.querySelectorAll('#shell-reload, #update-banner, #offline-retry')].some((el) => el.checkVisibility())";
const takeWayOut = (b) => b.evaluate(`(() => {
  const el = [...document.querySelectorAll('#shell-reload button, #update-reload, #offline-retry')].find((e) => e.checkVisibility());
  if (!el) throw Error('no way out');
  el.click();
  return true;
})()`);
// The page and the scripts and styles it received (CDP Network), each with
// the dev-ui build that served it: one page, one build.
async function recordBuilds(b) {
  const seen = [];
  b.ws.addEventListener('message', (event) => {
    let msg;
    try { msg = JSON.parse(typeof event.data === 'string' ? event.data : Buffer.from(event.data).toString('utf8')); } catch { return; }
    if (msg.method !== 'Network.responseReceived' || msg.sessionId !== b.sessionId) return;
    const { type, response } = msg.params;
    if (!['Document', 'Script', 'Stylesheet'].includes(type) || response.status !== 200) return;
    const build = Object.entries(response.headers).find(([k]) => k.toLowerCase() === 'x-noise-dev-build')?.[1];
    if (build) seen.push({ url: response.url.slice(h.origin.length), build });
  });
  await b.send('Network.enable');
  return seen;
}
function assertOneBuild(seen, label) {
  const builds = [...new Set(seen.map((r) => r.build))];
  assert.ok(seen.length > 0, label + ': files seen');
  assert.equal(builds.length, 1, label + ': one build per page, got ' + JSON.stringify(seen.map((r) => r.url + ' ' + r.build)));
}
// Stop the worker (as the browser does when idle): nothing it kept in
// memory survives.
async function restartWorker(b) {
  await b.send('ServiceWorker.enable');
  await b.send('ServiceWorker.stopAllWorkers');
}

// Sol's first repro and variants: the shell evicted, the page loaded again,
// and the host deploys a new release at the nth client file it serves (the
// page, its files and the worker's verified copies all count).
section('rebuild-deploy', async () => {
  // --deploy-at 8,8r runs those only (r: the worker restarted first).
  const runs = arg('--deploy-at')?.split(',').map((s) => ({ at: parseInt(s, 10), restart: s.endsWith('r') }))
    ?? [{ at: 1 }, { at: 4 }, { at: 8 }, { at: 8, restart: true }, { at: 16 }, { at: 30 }, { at: 50 }];
  const outcomes = [];
  try {
    for (const { at, restart } of runs) {
      const label = 'deploy at file ' + at + (restart ? ', worker restarted' : '');
      const b = await open('rebuild-' + at + (restart ? 'r' : ''));
      await waitFor(b, 'controlled', '!!navigator.serviceWorker.controller', 30000);
      const shellA = await shellOf(b);
      await until('shell stored', async () => (await cacheEntries(b, shellA.version)) === shellA.files.length, 20000);
      // Evicted (with an earlier worker's page map, if any).
      await b.evaluate(`Promise.all([caches.delete(${JSON.stringify(NOISE + shellA.version)}), caches.delete(${JSON.stringify(MAP)})])`);
      if (restart) await restartWorker(b);
      const seen = await recordBuilds(b);
      let served = 0;
      h.worker.onAsset = (path) => {
        if (path === '/client/sw.js') return;
        if (++served === at) { h.worker.release = 'R' + at; h.bumpShell(); }
      };
      // Marked, so the checks below never read the page being left.
      await b.evaluate('window.__left = true');
      await b.send('Page.navigate', { url: h.origin + '/client/' });
      await until(label + ': the app, or a way out', () => b.evaluate(`!window.__left && ((${SIGNED_IN}) || ${WAY_OUT})`).catch(() => false), 30000);
      assertOneBuild(seen, label);
      let outcome = 'ran on one build';
      if (!(await b.evaluate(SIGNED_IN).catch(() => false))) {
        // Not runnable: Reload loads one whole build.
        seen.length = 0;
        await b.evaluate('window.__left = true');
        await takeWayOut(b);
        await waitFor(b, label + ': signed in after Reload', `!window.__left && ${SIGNED_IN}`, 30000);
        assertOneBuild(seen, label + ', reloaded');
        outcome = 'Reload offered, then one build';
      }
      h.worker.onAsset = null;
      assert.ok(served >= at, label + ': the release changed (' + served + ' files)');
      // On the release now served, or on build A whole with the new release
      // offered.
      const now = await h.shellBuild();
      const page = await b.evaluate(PAGE_BUILD);
      if (page !== now.version) {
        assert.equal(page, shellA.version, label + ': the page names build A or the release now served');
        await waitFor(b, label + ': the new release offered', `${q('#update-banner')}?.checkVisibility() && ${q('#update-banner')}.textContent.includes('new version')`, 30000);
        outcome += ' (A), the new release offered';
      }
      outcomes.push(at + (restart ? 'r' : '') + ': ' + outcome);
      await closeBrowser(b);
    }
  } finally {
    h.worker.onAsset = null;
    h.worker.release = '';
    h.bumpShell();
  }
  return 'evicted shell, release deployed at file ' + outcomes.join('; ');
});

// Sol's second repro and variants: two tabs on build A, release B activated
// from the first, then build A's files lost: the second tab is refused (and
// offered Reload) rather than given release B's file.
section('old-tab-loss', async () => {
  const b = await open('old-tab-loss');
  await waitFor(b, 'controlled', '!!navigator.serviceWorker.controller', 30000);
  await b.navigate(h.origin + '/client/', 30000);
  await waitFor(b, 'tab 1 from the shell', SIGNED_IN, 30000);
  const shellA = await shellOf(b);
  const buildA = h.worker.salt;
  const tab2 = await secondTab(b);
  await tab2.navigate(h.origin + '/client/', 30000);
  await waitFor(tab2, 'tab 2 signed in', SIGNED_IN, 90000);
  await waitFor(tab2, 'tab 2 controlled', '!!navigator.serviceWorker.controller', 90000);
  const steps = [];
  try {
    h.worker.release = 'B';
    h.bumpShell();
    const buildB = h.worker.salt;
    await b.evaluate("navigator.serviceWorker.getRegistration('/client/').then((r) => r.update())");
    await waitFor(b, 'update offered', `${q('#update-banner')}?.checkVisibility() && ${q('#update-banner')}.textContent.includes('new version')`, 30000);
    await b.evaluate('window.beforeUpdate = true');
    await click(b, '#update-reload');
    await until('tab 1 on release B', async () => !(await b.evaluate('window.beforeUpdate === true').catch(() => true)) && (await buildSeen(b).catch(() => null)) === buildB, 30000);
    await waitFor(b, 'tab 1 signed in on release B', SIGNED_IN, 30000);
    assert.equal(await buildSeen(tab2), buildA, 'tab 2 still on build A');
    // A file of tab 2, as tab 2 would load it: build A's or refused.
    const fileOf = (file) => tab2.evaluate(`fetch(${ownFile(file)}).then(async (r) => {
      if (!r.ok) return 'refused (' + r.status + ')';
      const build = r.headers.get('x-noise-dev-build');
      return build === ${JSON.stringify(buildA)} && !(await r.text()).includes('/* release B */') ? 'build A' : 'release B (' + build + ')';
    }, () => 'refused')`);
    const check = async (label, files, lost) => {
      for (const file of files) {
        const got = await fileOf(file);
        assert.ok(!got.startsWith('release B'), label + ': tab 2 (build A) was given ' + got + ' for ' + file);
        if (lost.includes(file)) assert.ok(got.startsWith('refused'), label + ': ' + file + ' lost, ' + got);
        steps.push(label + ' ' + file.replace(/^client\//, '') + ' ' + got.split(' ')[0]);
      }
    };
    // 1. Only chat.mjs gone from build A's cache.
    const chat = await tab2.evaluate(ownFile('client/chat.mjs'));
    assert.ok(await b.evaluate(`caches.open(${JSON.stringify(NOISE + shellA.version)}).then((c) => c.delete(${JSON.stringify(chat)}))`), 'chat.mjs was stored');
    await check('one file lost:', ['client/chat.mjs', 'client/live.css'], ['client/chat.mjs']);
    await waitFor(tab2, 'tab 2 offered Reload', `${q('#shell-reload')}?.checkVisibility()`, 20000);
    // 2. The worker restarted.
    await restartWorker(b);
    await check('worker restarted:', ['client/chat.mjs', 'client/live.css'], ['client/chat.mjs']);
    // 3. Build A's whole cache gone (and an earlier worker's page map), the
    //    worker restarted.
    await b.evaluate(`Promise.all([caches.delete(${JSON.stringify(NOISE + shellA.version)}), caches.delete(${JSON.stringify(MAP)})])`);
    await restartWorker(b);
    const all = ['client/chat.mjs', 'client/app.mjs', 'client/live.css', 'offline.mjs'];
    await check('cache lost:', all, all);
    // Tab 2 takes the way out: release B, whole.
    await takeWayOut(tab2);
    await until('tab 2 on release B', async () => (await buildSeen(tab2).catch(() => null)) === buildB, 30000);
    await waitFor(tab2, 'tab 2 signed in on release B', SIGNED_IN, 90000);
    await b.send('Target.closeTarget', { targetId: tab2.targetId }, { sessionId: null });
  } finally {
    h.worker.release = '';
    h.bumpShell();
  }
  await closeBrowser(b);
  return 'tab 2 on build A after release B took over: ' + steps.join(', ') + '; Reload offered, then release B';
});

// Offline after a loss: the worker's offline page offers to try again
// (never the app with a file missing); online again, that loads the app,
// stores the shell, and the next offline start works.
section('offline-loss', async () => {
  const b = await open('offline-loss');
  await waitFor(b, 'controlled', '!!navigator.serviceWorker.controller', 30000);
  const shell = await shellOf(b);
  await until('shell stored', async () => (await cacheEntries(b, shell.version)) === shell.files.length, 20000);
  // The installed app offline: its manifest and icons from the shell.
  h.worker.offline = true;
  try {
    await b.evaluate('window.__left = true');
    await b.send('Page.navigate', { url: h.origin + '/client/' }).catch(() => {});
    await waitFor(b, 'offline: the app from the shell', `!window.__left && performance.getEntriesByType('navigation')[0].workerStart > 0 && ${PAGE_BUILD} === ${JSON.stringify(shell.version)} && document.body.dataset.layout === 'phone'`, 30000);
    await manifestFromShell(b, shell.version, 'dev-ui offline');
  } finally {
    h.worker.offline = false;
  }
  const chat = await b.evaluate(ownFile('client/chat.mjs'));
  const outcomes = [];
  for (const [label, lose] of [
    ['one file lost', `caches.open(${JSON.stringify(NOISE + shell.version)}).then((c) => c.delete(${JSON.stringify(chat)}))`],
    ['the shell lost', `caches.delete(${JSON.stringify(NOISE + shell.version)})`],
  ]) {
    await b.evaluate(lose);
    h.worker.offline = true;
    try {
      await b.evaluate('window.__left = true');
      await b.send('Page.navigate', { url: h.origin + '/client/' }).catch(() => {});
      await until(label + ', offline: a way out', () => b.evaluate(`!window.__left && ${WAY_OUT}`).catch(() => false), 20000);
      outcomes.push(label + ': ' + await b.evaluate("document.querySelector('#offline-retry')?.checkVisibility() ? 'offline page' : 'Reload notice'"));
    } finally {
      h.worker.offline = false;
    }
    await takeWayOut(b);
    await waitFor(b, label + ', online: signed in', SIGNED_IN, 30000);
    await until(label + ': shell stored again', async () => (await cacheEntries(b, shell.version)) === shell.files.length, 20000);
  }
  h.worker.offline = true;
  try {
    await b.navigate(h.origin + '/client/', 30000);
    await waitFor(b, 'the app started offline from the shell', "performance.getEntriesByType('navigation')[0].workerStart > 0 && document.body.dataset.layout === 'phone' && !!document.getElementById('call-pill')", 30000);
  } finally {
    h.worker.offline = false;
  }
  await closeBrowser(b);
  return 'offline, the manifest and its three icons from the shell at the build’s address, installable; ' + outcomes.join('; ') + '; online again the way out loads the app and stores the shell; then it starts offline';
});

// The real host (target/debug/noise-server), not dev-ui: its manifest is the
// bytes dev-ui's rewrite makes for its build (and the worker's hash of them),
// and offline the installed app reads it and its icons from the shell. The
// browser reaches the host through a TCP relay the check switches off.
section('host-manifest', async () => {
  const table = assetMap();
  const source = fs.readFileSync(table.map.get(table.manifest).file);
  const hostShell = JSON.parse(/^self\.NOISE_SHELL = (.*);$/m.exec(await (await fetch(h.hostBase + '/client/sw.js')).text())[1]);
  const served = async (url) => Buffer.from(await (await fetch(url)).arrayBuffer());
  const hostVersioned = await served(h.hostBase + table.prefix + hostShell.version + table.manifest);
  const hostPlain = await served(h.hostBase + table.manifest);
  const expected = rewriteManifest(source, hostShell.version, hostShell.files, table.prefix);
  assert.equal(hostVersioned.toString('utf8'), expected.toString('utf8'), 'the host’s manifest is dev-ui’s rewrite for its build');
  assert.ok(hostPlain.equals(hostVersioned), 'the same bytes at the unversioned path');
  assert.equal(hostShell.hashes[table.manifest], createHash('sha256').update(hostVersioned).digest('hex'), 'the host worker’s hash is of the served manifest');
  // dev-ui's own build: the same bytes but for the version.
  const dev = await h.shellBuild();
  const devShell = JSON.parse(dev.worker.split('\n')[0].replace(/^self\.NOISE_SHELL = /, '').replace(/;$/, ''));
  assert.deepEqual(devShell.files, hostShell.files, 'dev-ui’s worker names the host’s shell files, in its order');
  assert.equal(dev.bodies.get(table.manifest).toString('utf8').replaceAll(dev.version, hostShell.version), hostVersioned.toString('utf8'), 'dev-ui serves the host’s manifest');
  assert.equal(JSON.parse(dev.worker.split('\n')[0].replace(/^self\.NOISE_SHELL = /, '').replace(/;$/, '')).hashes[table.manifest], createHash('sha256').update(dev.bodies.get(table.manifest)).digest('hex'), 'dev-ui’s worker hash is of its served manifest');

  // A switchable relay in front of the host.
  const upstream = new URL(h.hostBase);
  const sockets = new Set();
  let offline = false;
  const relay = net.createServer((client) => {
    if (offline) return client.destroy();
    const host = net.connect(Number(upstream.port), upstream.hostname);
    for (const s of [client, host]) { sockets.add(s); s.on('close', () => sockets.delete(s)); s.on('error', () => {}); }
    client.pipe(host).pipe(client);
    client.on('close', () => host.destroy());
    host.on('close', () => client.destroy());
  });
  await new Promise((resolve) => relay.listen(0, '127.0.0.1', resolve));
  const origin = 'http://127.0.0.1:' + relay.address().port;
  const b = await launchBrowser({ label: 'mobile-host-manifest', disableGpu: true });
  browsers.add(b);
  try {
    await b.send('Page.enable');
    await device(b, 390, 844, true);
    await b.navigate(origin + '/client/', 30000);
    await waitFor(b, 'the host’s worker controls the page', '!!navigator.serviceWorker.controller', 30000);
    const shell = await shellOf(b);
    assert.equal(shell.version, hostShell.version, 'the host’s build');
    await until('the host’s shell stored', async () => (await cacheEntries(b, shell.version)) === shell.files.length, 30000);
    offline = true;
    for (const s of sockets) s.destroy();
    await b.evaluate('window.__left = true');
    await b.send('Page.navigate', { url: origin + '/client/' }).catch(() => {});
    await waitFor(b, 'offline: the host’s app from the shell', `!window.__left && performance.getEntriesByType('navigation')[0].workerStart > 0 && ${PAGE_BUILD} === ${JSON.stringify(shell.version)}`, 30000);
    assert.equal(await b.evaluate("fetch('/client/sw.js', { cache: 'no-store' }).then(() => 'reached', () => 'offline')"), 'offline', 'the host is unreachable');
    await manifestFromShell(b, shell.version, 'real host offline');
  } finally {
    offline = true;
    for (const s of sockets) s.destroy();
    relay.close();
    await closeBrowser(b);
  }
  return `the host’s manifest (${hostVersioned.length} bytes, versioned and unversioned) equals dev-ui’s rewrite for build ${hostShell.version} and the worker’s hash; dev-ui serves the same bytes for its build; offline the host’s installed app reads it and its three icons from the shell, installable`;
});

// rc.3 FUNC-01: reloaded offline, a signed-in app opens from the shell with
// the messages this device saved and an offline banner with Retry; a
// network failure of whoami is offline, never signed out. A private
// channel's saved history stays locked until the host confirms the session
// (its name stays listed); online again, it reads as before.
section('offline-reload', async () => {
  const b = await open('offline-reload');
  await waitFor(b, 'controlled', '!!navigator.serviceWorker.controller', 30000);
  const shell = await shellOf(b);
  await until('shell stored', async () => (await cacheEntries(b, shell.version)) === shell.files.length, 20000);
  // A private channel Jamie reads, its message saved on this device.
  const secret = 'private before the reload ' + process.pid;
  const priv = (await h.api('jamie', 'account', { op: 'create_channel', name: 'offline-private', kind: 'text', private: true })).channel_id;
  const { role_id } = await h.api('jamie', 'account', { op: 'create_role', name: 'Offline ' + process.pid });
  await h.api('jamie', 'account', { op: 'assign_role', role_id, member_id: h.members.jamie.member_id });
  await h.api('jamie', 'account', { op: 'set_channel_overrides', channel_id: priv, target_type: 'role', target_id: role_id, allow: ['view_channels'], deny: [] });
  await h.api('jamie', 'history', { op: 'send_message', channel_id: priv, client_message_id: 'offline-private-' + process.pid, body: secret, upload_ids: [] });
  const privButton = `#channels button[data-id="${priv}"]`;
  const feedHas = (text) => `document.querySelector('#feed').textContent.includes(${JSON.stringify(text)})`;
  await waitFor(b, 'the private channel listed', `!!document.querySelector(${JSON.stringify(privButton)})`, 20000);
  await click(b, privButton);
  await waitFor(b, 'the private message', feedHas(secret), 20000);
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  await waitFor(b, 'back in #general', SIGNED_IN, 20000);
  const saved = `new Promise((resolve) => { const r = indexedDB.open('noise-offline-v1'); r.onsuccess = () => { const c = r.result.transaction('messages').objectStore('messages').count(); c.onsuccess = () => { resolve(c.result); r.result.close(); }; c.onerror = () => resolve(0); }; r.onerror = () => resolve(0); })`;
  await waitFor(b, 'messages saved on this device', saved + '.then((n) => n > 0)', 20000);
  const keptHere = `new Promise((resolve) => { const r = indexedDB.open('noise-offline-v1'); r.onsuccess = () => { const g = r.result.transaction('messages').objectStore('messages').getAll(); g.onsuccess = () => { r.result.close(); resolve(g.result.some((m) => m.c === ${priv} && m.body === ${JSON.stringify(secret)})); }; g.onerror = () => resolve(false); }; r.onerror = () => resolve(false); })`;
  await waitFor(b, 'the private message saved on this device', keptHere, 20000);
  const banner = "document.getElementById('offline-banner')";
  h.worker.offline = true;
  try {
    await b.navigate(h.origin + '/client/', 30000);
    await waitFor(b, 'offline: the saved messages, signed in', `${SIGNED_IN} && ${banner}.checkVisibility() && !document.getElementById('login').checkVisibility()`, 30000);
    const text = await b.evaluate(`${banner}.textContent`);
    assert.match(text, /offline/i, 'the banner says offline');
    assert.match(text, /Retry/, 'the banner offers Retry');
    // The private channel: listed, its history locked (still saved here).
    await waitFor(b, 'the private channel listed offline', `!!document.querySelector(${JSON.stringify(privButton)})`, 20000);
    await click(b, privButton);
    await waitFor(b, 'the private channel locked offline', feedHas('confirms your session'), 20000);
    assert.equal(await b.evaluate(feedHas(secret)), false, 'no private history offline');
    assert.equal(await b.evaluate(keptHere), true, 'the private message is still saved on this device');
    await click(b, `#channels button[data-id="${h.channels.general}"]`);
    await waitFor(b, 'offline, back in #general', SIGNED_IN, 20000);
    // Retry while still offline keeps the saved view.
    await click(b, '#offline-banner-retry');
    await waitFor(b, 'still offline after Retry', `${banner}.checkVisibility() && !document.getElementById('offline-banner-retry').disabled && ${SIGNED_IN}`, 20000);
  } finally {
    h.worker.offline = false;
  }
  await click(b, '#offline-banner-retry');
  await waitFor(b, 'online again', `!${banner}.checkVisibility() && ${SIGNED_IN}`, 20000);
  const body = 'back online ' + process.pid;
  await h.api('mara', 'history', { op: 'send_message', channel_id: h.channels.general, client_message_id: 'offline-reload-' + process.pid, body, upload_ids: [] });
  await waitFor(b, 'live events again', `document.querySelector('#feed').textContent.includes(${JSON.stringify(body)})`, 20000);
  // Online, the private channel reads again.
  await click(b, privButton);
  await waitFor(b, 'the private message online again', feedHas(secret), 20000);
  assert.deepEqual(b.pageErrors, [], 'no page errors');
  await closeBrowser(b);
  return 'reloaded offline: signed in on the saved messages with the offline banner, a private channel listed but locked; Retry offline stays, online it connects, live events arrive and the private channel reads again';
});

// ------------------------------------------------------------------ run
// Sections without media between those with it, so their waits overlap.
const ORDER = ['web-app', 'home-screen', 'phone-insets', 'call', 'drawers', 'update', 'two-streams', 'retire-dev-ui', 'retire-windows', 'eviction', 'watch-from-chat', 'teardown', 'release-swap', 'cross-room-switch', 'keyboard-turn', 'keyboard-chrome', 'keyboard-asym', 'keyboard-settle', 'keyboard-v2', 'fill-ends', 'fill-own-call', 'watch-entry', 'call-screen', 'fill-insets', 'portrait-pager', 'long-name', 'targets', 'soundboard-turn', 'picker-zoom', 'live-card', 'tablet-fill', 'cross-room', 'rebuild-deploy', 'old-tab-loss', 'offline-loss', 'offline-reload', 'host-manifest', 'desktop'];
SECTIONS.sort((a, b) => ORDER.indexOf(a.name) - ORDER.indexOf(b.name));
const failures = [];
let passed = 0;
try {
  for (const name of only ?? []) {
    assert.ok(SECTIONS.some(section => section.name === name), 'Unknown mobile section: ' + name);
  }
  for (const { name, run } of SECTIONS) {
    if (only && !only.includes(name)) continue;
    try {
      const what = await run();
      passed++;
      console.log(`ok    ${name}: ${what}`);
    } catch (e) {
      failures.push(name);
      console.log(`FAIL  ${name}: ${e.message.split('\n')[0]}`);
      for (const b of browsers) console.log('      ' + b.label + ': ' + await snapshot(b).catch((x) => x.message));
      if (!keepGoing) throw e;
      for (const b of [...browsers]) await closeBrowser(b);
    }
  }
} finally {
  for (const b of [...browsers]) await closeBrowser(b);
  await h.close().catch(() => {});
}
if (failures.length) {
  console.log(`\nmobile: ${passed} sections passed, ${failures.length} failed (${failures.join(', ')})`);
  process.exit(1);
}
console.log(`\nmobile: ${passed} sections passed`);
