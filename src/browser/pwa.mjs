// Web app (UX work package 13; owner decision 7): registers the service
// worker that keeps the static client shell (sw.js), so Noise installs to a
// phone's home screen and starts fast, and handles its updates.
//
// - Updates wait. A new version installs beside the running one; this page
//   then offers Reload, which activates it and reloads once. Without that,
//   it takes over when every Noise tab has closed (the next launch).
// - The shell is public and the same for every member; message content stays
//   in the IndexedDB store (offline.mjs). When a session ends here (sign-out,
//   a session lock, a removal: app.mjs teardownSession), the worker is asked
//   to sweep Cache Storage, so nothing but shell files can stay there; its
//   answer is dispatched as `noise:shell-swept`.
// - A page whose build can no longer be served (the browser evicted it and
//   the host moved on) is told so by the worker, which never answers it with
//   another build's files; the page's inline fallback (index.html) offers
//   Reload then, and when any of its scripts or styles fails to load, so it
//   works without this module. It also tells the worker the page's build.
// - Noise for Windows (WebView2) loads the host's client directly and gets no
//   worker: a registration left from an older build (scope /client/ only;
//   other apps' workers on the origin are not Noise's) is removed, and a page
//   that worker answered (an older cached shell) is loaded again, once, from
//   the host.
// - The browser's theme colour follows the theme's header surface.
const sw = navigator.serviceWorker;
const desktopApp = !!window.__noiseDesktop;
const SCOPE = '/client/';
const CHECK_EVERY = 60 * 60 * 1000; // ask the host for a new version at most hourly

// The status bar / title bar colour follows the theme (custom themes too).
const themeMeta = document.querySelector('meta[name="theme-color"]');
function syncThemeColor() {
  const colour = getComputedStyle(document.body).getPropertyValue('--bg2').trim();
  if (themeMeta && colour && themeMeta.content !== colour) themeMeta.content = colour;
}
new MutationObserver(syncThemeColor).observe(document.body, { attributes: true, attributeFilter: ['data-theme', 'data-tone', 'style'] });
syncThemeColor();

let banner = null;
function updateBanner(text) {
  if (!banner) {
    banner = document.createElement('div');
    banner.id = 'update-banner';
    banner.className = 'app-banner';
    banner.setAttribute('role', 'status');
    const message = document.createElement('span');
    message.className = 'app-banner-text';
    const reload = document.createElement('button');
    reload.type = 'button';
    reload.id = 'update-reload';
    reload.className = 'chrome-btn is-active';
    reload.textContent = 'Reload';
    reload.onclick = applyUpdate;
    const later = document.createElement('button');
    later.type = 'button';
    later.id = 'update-later';
    later.className = 'chrome-btn';
    later.textContent = 'Later';
    later.onclick = () => { banner.hidden = true; };
    banner.append(message, reload, later);
    const workspace = document.querySelector('.workspace');
    workspace?.insertBefore(banner, document.getElementById('superseded-banner') || workspace.firstChild);
  }
  banner.querySelector('.app-banner-text').textContent = text;
  banner.hidden = false;
}

let registration = null;
let reloading = false;
async function applyUpdate() {
  reloading = true;
  const waiting = registration?.waiting;
  // The new worker activates, the page is handed to it (controllerchange)
  // and reloads once, now on the new shell.
  if (waiting) waiting.postMessage({ type: 'skip-waiting' });
  else location.reload();
}

function watch(reg) {
  const offer = () => updateBanner('A new version of Noise is ready.');
  const track = (worker) => {
    if (!worker) return;
    worker.addEventListener('statechange', () => {
      // The first install has no controller yet: nothing to update.
      if (worker.state === 'installed' && sw.controller) offer();
    });
  };
  if (reg.waiting && sw.controller) offer();
  if (reg.installing) track(reg.installing);
  reg.addEventListener('updatefound', () => track(reg.installing));
  let controlled = !!sw.controller;
  sw.addEventListener('controllerchange', () => {
    if (reloading) { location.reload(); return; }
    // Another tab applied an update: this page still runs the old code.
    if (controlled) updateBanner('Noise was updated in another tab. Reload to use the new version.');
    controlled = true;
  });
  let checked = Date.now();
  document.addEventListener('visibilitychange', () => {
    if (document.hidden || Date.now() - checked < CHECK_EVERY) return;
    checked = Date.now();
    reg.update().catch(() => {});
  });
}

async function sweep(reason = 'session') {
  const reg = registration || await sw.getRegistration(SCOPE).catch(() => null);
  const worker = sw.controller || reg?.active;
  if (!worker) return;
  const channel = new MessageChannel();
  channel.port1.onmessage = (event) => window.dispatchEvent(new CustomEvent('noise:shell-swept', { detail: { ...event.data, reason } }));
  worker.postMessage({ type: 'sweep' }, [channel.port2]);
}

const RETIRED = 'noise.sw.retired';
async function retire() {
  const answered = !!sw.controller;
  const scope = new URL(SCOPE, location.origin).href;
  for (const reg of await sw.getRegistrations().catch(() => [])) {
    if (reg.scope === scope) await reg.unregister().catch(() => {});
  }
  for (const name of await caches.keys().catch(() => [])) if (name.startsWith('noise-shell-')) await caches.delete(name).catch(() => {});
  // Unregistered, the next load comes from the host. The flag keeps this to
  // one reload even if the browser still hands the page to the old worker.
  let again = false;
  try {
    again = answered && !sessionStorage.getItem(RETIRED);
    if (answered) sessionStorage.setItem(RETIRED, '1');
    else sessionStorage.removeItem(RETIRED);
  } catch {}
  if (again) location.reload();
}

async function start() {
  try {
    registration = await sw.register(SCOPE + 'sw.js', { scope: SCOPE, updateViaCache: 'none' });
  } catch {
    return; // no worker (a host without one, private browsing): the page works as before
  }
  watch(registration);
  sweep('load'); // a build no open page uses any more is removed
}

if (sw && window.isSecureContext) {
  if (desktopApp) retire();
  else {
    window.addEventListener('noise:session-cleared', () => sweep('session'));
    if (document.readyState === 'complete') start();
    else window.addEventListener('load', start, { once: true });
  }
}
