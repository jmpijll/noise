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
import { icon } from './icons.mjs';

const sw = navigator.serviceWorker;
const desktopApp = !!window.__noiseDesktop;
const SCOPE = '/client/';
const CHECK_EVERY = 60_000;

// The status bar / title bar colour follows the theme (custom themes too).
const themeMeta = document.querySelector('meta[name="theme-color"]');
function syncThemeColor() {
  const colour = getComputedStyle(document.body).getPropertyValue('--bg2').trim();
  if (themeMeta && colour && themeMeta.content !== colour) themeMeta.content = colour;
}
new MutationObserver(syncThemeColor).observe(document.body, { attributes: true, attributeFilter: ['data-theme', 'data-tone', 'style'] });
syncThemeColor();

const bridge = window.__noiseDesktop;
const build = document.querySelector('meta[name="noise-build"]')?.content;
let registration = null, reloading = false, checking = false, checked = 0;
let prompt, offeredBuild = '', serverBuild = '', workerOffer = '', skippedBuild = '', nativeVersion = '', currentVersion = '';
// The Windows choice belongs to this server origin on this device. A shell
// update can still be offered independently, including during a resumable call.
const skipKey = 'noise.update.skippedWindows.v1';
let skippedWindows = '';
try { skippedWindows = localStorage.getItem(skipKey) || ''; } catch { /* Storage is optional. */ }
let desktopBusy = false, working = false, problem = '';
let idle = () => true, confirmIdle = async () => true;

// The app supplies local and account-wide call state, including listen-only.
// A UI-only reload may resume this exact call. Desktop Setup still needs
// every open server to be idle, including voice elsewhere on this account.
let resumeCall = () => null, prepareResume = () => false, reloadCall = null;
export function setUpdateGuard(ready, verify, resumable, prepare) {
  if (resumable && prepare) { resumeCall = resumable; prepareResume = prepare; }
  idle = ready;
  confirmIdle = verify;
  renderUpdate();
}

const canUpdate = () => navigator.onLine !== false && !desktopBusy && idle();
function desktopState(state) {
  if (!state) return;
  if (state.version) currentVersion = state.version;
  if (Array.isArray(state.openServers)) desktopBusy = state.openServers.some(s => s.voice || s.sharing);
  renderUpdate();
}
window.addEventListener('noise-desktop-servers', e => desktopState(e.detail));

function release(v) {
  if (typeof v !== 'string') return null;
  const match = /^(\d{1,5})\.(\d{1,5})\.(\d{1,5})(?:-rc\.([1-9]\d{0,2}))?$/.exec(v);
  if (!match || match.slice(1,4).some(s => +s > 65535 || String(+s) !== s)) return null;
  return [+match[1], +match[2], +match[3], +(match[4] ?? 1000)];
}
export function newerWindows(next, current) {
  const a = release(next), b = release(current);
  if (!a || !b || (b[3] === 1000 && a[3] !== 1000)) return false;
  const i = a.findIndex((part,i) => part !== b[i]);
  return i >= 0 && a[i] > b[i];
}

function makeUpdatePrompt() {
  const dialog = document.createElement('dialog');
  dialog.id = 'update-banner';
  dialog.setAttribute('aria-labelledby', 'update-title');
  dialog.setAttribute('aria-describedby', 'update-message');
  const title = document.createElement('h2');
  title.id = 'update-title';
  // Enter pressed while typing mustn't accept an arriving update.
  title.tabIndex = -1;
  title.autofocus = true;
  const message = document.createElement('p');
  message.id = 'update-message';
  message.setAttribute('role', 'status');
  const actions = document.createElement('div');
  actions.className = 'update-actions';
  dialog.append(icon('download'), title, message, actions);
  function button(id, label, action) {
    const control = document.createElement('button');
    control.type = 'button';
    control.id = id;
    control.className = 'chrome-btn';
    control.textContent = label;
    control.onclick = action;
    actions.append(control);
    return control;
  }
  function skip() {
    if (working) return;
    if (!reload.hidden) skippedBuild = offeredBuild || workerOffer;
    if (!install.hidden) {
      skippedWindows = nativeVersion;
      try { localStorage.setItem(skipKey, skippedWindows); } catch { /* Keep the in-memory choice. */ }
    }
    renderUpdate();
  }
  const later = button('update-later', 'Skip', skip);
  const reload = button('update-reload', 'Reload', applyUpdate);
  const install = button('update-windows', '', () => updateWindows(nativeVersion));
  install.classList.add('primary');
  dialog.addEventListener('cancel', event => { event.preventDefault(); skip(); });
  document.body.append(dialog);
  return { dialog, title, message, reload, install, later };
}

// Let an existing dialog (e.g. voice setup) finish before asking to update.
document.addEventListener('close', event => {
  if (event.target instanceof HTMLDialogElement && event.target !== prompt?.dialog) renderUpdate();
}, true);

const offerId = () => (offeredBuild || workerOffer) + '/' + nativeVersion;
export function renderUpdate() {
  const reload = !!(workerOffer || serverBuild) && skippedBuild !== (offeredBuild || workerOffer);
  const rejoin = reload && navigator.onLine !== false && !!resumeCall();
  const install = !rejoin && !!bridge && skippedWindows !== nativeVersion && newerWindows(nativeVersion, currentVersion);
  if ((!reload && !install) || (!rejoin && !canUpdate())) {
    if (prompt?.dialog.open) prompt.dialog.close();
    return;
  }
  if (!prompt?.dialog.open && document.querySelector('dialog[open]')) return;
  prompt ??= makeUpdatePrompt();
  const title = install ? 'Windows update available' : 'Noise update available';
  const message = problem || (working ? 'Preparing update…' : [
    install && 'Update Noise for Windows from ' + currentVersion + ' to ' + nativeVersion + '.',
    reload && (install ? 'You can also reload just the interface.' : workerOffer || 'A new version of Noise is ready.'),
    rejoin && 'You’ll briefly disconnect and rejoin your call.',
  ].filter(Boolean).join(' '));
  if (prompt.title.textContent !== title) prompt.title.textContent = title;
  if (prompt.message.textContent !== message) prompt.message.textContent = message;
  prompt.reload.hidden = !reload;
  prompt.reload.textContent = rejoin ? 'Reload and rejoin' : install ? 'Reload only' : 'Reload';
  prompt.reload.classList.toggle('primary', !install);
  prompt.install.hidden = !install;
  prompt.install.textContent = bridge?.prepareUpdate ? 'Update Windows app' : 'Get Windows update';
  prompt.reload.disabled = prompt.install.disabled = prompt.later.disabled = working;
  if (!prompt.dialog.open) prompt.dialog.showModal();
}

async function verifiedIdle() {
  if (!canUpdate() || !(await confirmIdle())) return false;
  if (bridge?.getState) desktopState(await bridge.getState());
  return canUpdate();
}

// Download requires a gesture. Windows independently verifies the official
// release, asks for confirmation and rechecks every open server before exit.
export async function updateWindows(version, status) {
  if (working || !release(version)) return;
  const tell = message => {
    problem = message;
    if (status) status.textContent = message;
  };
  if (!canUpdate()) { tell('Finish your call or share before updating.'); return; }
  working = true;
  tell('Preparing the Windows update…');
  renderUpdate();
  try {
    if (!bridge?.prepareUpdate || !bridge.installUpdate) {
      await bridge.openExternal('https://github.com/jmpijll/noise/releases/download/v' + version + '/Noise-Setup.exe');
      tell('Run Setup once to enable future in-app updates.');
      return;
    }
    if (!await bridge.prepareUpdate(version)) { tell('Update cancelled.'); return; }
    if (!await verifiedIdle()) { tell('Update paused. Try again when all devices are out of voice.'); return; }
    const installed = await bridge.installUpdate(version);
    tell(installed ? 'Installing the update…' : 'Update cancelled.');
  } catch (e) {
    tell(e?.message || 'Windows update unavailable. Try again in Settings.');
  } finally { working = false; renderUpdate(); }
}

async function reloadReady() {
  if (!reloadCall) return verifiedIdle();
  return navigator.onLine !== false && resumeCall() === reloadCall;
}
function reloadNow() {
  if (reloadCall && (resumeCall() !== reloadCall || !prepareResume(reloadCall))) {
    problem = 'Could not save your call. Leave voice before reloading.';
    return;
  }
  location.reload();
}

async function applyUpdate() {
  if (working || reloading) return;
  working = true;
  problem = '';
  renderUpdate();
  try {
    reloadCall = resumeCall();
    if (!await reloadReady()) { problem = 'Your call changed. Please try again.'; return; }
    const waiting = registration?.waiting;
    if (!waiting) { reloadNow(); return; }
    reloading = true;
    waiting.postMessage({ type: 'skip-waiting' });
    setTimeout(() => {
      if (!reloading) return;
      reloading = working = false;
      problem = 'Reload did not finish. Please try again.';
      renderUpdate();
    }, 10000);
  } catch { reloading = false; problem = 'Could not check the call. Try again.'; }
  finally { if (!reloading) { working = false; renderUpdate(); } }
}

function watch(reg) {
  function offer() {
    workerOffer = 'A new version of Noise is ready.';
    renderUpdate();
  }
  const track = worker => worker?.addEventListener('statechange', () => {
    if (worker.state === 'installed' && sw.controller) offer();
  });
  if (reg.waiting && sw.controller) offer();
  track(reg.installing);
  reg.addEventListener('updatefound', () => track(reg.installing));
  let controlled = !!sw.controller;
  sw.addEventListener('controllerchange', async () => {
    const ours = reloading;
    reloading = false;
    if (ours) {
      try {
        if (await reloadReady()) {
          reloadNow();
          if (!problem) return;
        }
      } catch {}
      working = false;
    }
    if (controlled) {
      workerOffer = 'Noise was updated in another tab. Reload to use the new version.';
      renderUpdate();
    }
    controlled = true;
  });
}

// Independent of service workers. WebView2 deliberately has none and a tab
// can remain open in the foreground through several server deployments.
async function checkBuild(force = false) {
  if (!build || checking || document.hidden || navigator.onLine === false || (!force && Date.now() - checked < 10000)) return;
  checking = true;
  checked = Date.now();
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 8000);
  try {
    const response = await fetch('/client/version.json', { cache:'no-store', credentials:'omit', redirect:'error', signal:controller.signal });
    if (!response.ok) {
      // A host rolled back to an older release can still serve a new worker.
      if (response.status === 404 && registration) await registration.update();
      return;
    }
    const next = await response.json();
    if (typeof next?.build !== 'string' || !/^[a-f0-9]{16}$/.test(next.build)) return;
    if (bridge?.getState && !currentVersion) desktopState(await bridge.getState());
    const previous = offerId();
    nativeVersion = release(next.windows) ? next.windows : '';
    offeredBuild = next.build !== build ? next.build : '';
    if (previous !== offerId()) problem = '';
    // A controlling worker answers navigation from its own cache. Wait
    // for the replacement's installed event before showing Reload.
    serverBuild = !desktopApp && sw?.controller ? '' : offeredBuild;
    renderUpdate();
    if (offeredBuild && registration && !registration.waiting && !registration.installing) {
      await registration.update();
    }
  } catch { /* Offline, proxy failure or an older host. Keep the last valid offer. */ }
  finally { clearTimeout(timeout); checking = false; }
}

if (build) {
  setInterval(checkBuild, CHECK_EVERY);
  window.addEventListener('focus', () => checkBuild());
  window.addEventListener('online', () => checkBuild(true));
  window.addEventListener('offline', renderUpdate);
  document.addEventListener('visibilitychange', () => checkBuild());
  checkBuild();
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
  if (offeredBuild) checkBuild(true);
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
