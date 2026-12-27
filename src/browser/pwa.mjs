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
import { placePopup, followViewport } from './dom.mjs';
import { isMacApp, isMobileDevice } from './mac-settings.mjs';
import { toast } from './streaming.mjs';

const sw = navigator.serviceWorker;
const desktopApp = !!window.__noiseDesktop;
const SCOPE = '/client/';
const CHECK_EVERY = 60_000;

// Keep the one-shot browser offer until the user chooses Install. The
// Settings page may open long after the browser dispatched the event.
const installPhone = document.getElementById('install-phone');
if (!desktopApp && installPhone) {
  const standalone = matchMedia('(display-mode: standalone)');
  const guidance = document.getElementById('install-guidance');
  const iphone = /iPhone|iPad|iPod/.test(navigator.userAgent) || (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1);
  let offer, installed = false, pending = false;
  function showInstall(note = '') {
    const done = installed || standalone.matches || navigator.standalone;
    document.getElementById('install-title').textContent = done ? 'Noise is installed' : 'Add Noise to your Home Screen';
    installPhone.hidden = !!done || !offer;
    installPhone.disabled = pending;
    guidance.textContent = done ? 'Open Noise from your Home Screen.' : note || (iphone
      ? 'In Safari, tap Share, then Add to Home Screen.'
      : offer ? '' : 'In your browser menu, look for Install app or Add to Home Screen.');
    guidance.hidden = !guidance.textContent;
  }
  window.addEventListener('beforeinstallprompt', event => {
    if (!isMobileDevice()) return;
    event.preventDefault();
    offer = event;
    showInstall();
  });
  window.addEventListener('appinstalled', () => { installed = true; offer = null; showInstall(); });
  standalone.addEventListener('change', () => showInstall());
  installPhone.onclick = async () => {
    if (!offer || pending) return;
    const request = offer;
    pending = installPhone.disabled = true;
    try {
      await request.prompt();
      const choice = await request.userChoice;
      if (offer === request) offer = null;
      showInstall(choice?.outcome === 'accepted' ? 'Follow the instructions on your device to finish installing Noise.' : '');
    } catch {
      if (offer === request) offer = null;
      showInstall('Couldn’t start installation. Try Add to Home Screen in your browser menu.');
    } finally { pending = installPhone.disabled = false; }
  };
  showInstall();
}

// The status bar / title bar colour follows the theme (custom themes too).
const themeMeta = document.querySelector('meta[name="theme-color"]');
function syncThemeColor() {
  const colour = getComputedStyle(document.body).getPropertyValue('--bg2').trim();
  if (themeMeta && colour && themeMeta.content !== colour) themeMeta.content = colour;
}
new MutationObserver(syncThemeColor).observe(document.body, { attributes: true, attributeFilter: ['data-theme', 'data-tone', 'style'] });
syncThemeColor();

const mac = isMacApp();
const bridge = mac ? null : window.__noiseDesktop;
const build = document.querySelector('meta[name="noise-build"]')?.content;
let registration = null, reloading = false, checking = false, checked = 0;
let prompt, offeredBuild = '', serverBuild = '', workerOffer = '', skippedBuild = '', nativeVersion = '', currentVersion = '';
// The Windows choice belongs to this server origin on this device. A shell
// update can still be offered independently, including during a resumable call.
const skipKey = mac ? 'noise.update.skippedMac.v1' : 'noise.update.skippedWindows.v1', buildKey = 'noise.update.skippedBuild.v1';
let skippedWindows = '', laterWindows = '', laterBuild = '', reviewing = false;
try {
  skippedWindows = localStorage.getItem(skipKey) || '';
  skippedBuild = localStorage.getItem(buildKey) || '';
  laterWindows = sessionStorage.getItem(skipKey) || '';
  laterBuild = sessionStorage.getItem(buildKey) || '';
} catch { /* Storage is optional. */ }
let desktopBusy = false, working = false, problem = '';
let idle = () => true, confirmIdle = async () => true;
let deferredMac = '', checkingMac = false, signedInMac = false, lastMacCheck = 0, reminder;
const MAC_CHECK_INTERVAL = 6 * 60 * 60 * 1000;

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
  if (state.version) {
    const status = document.getElementById('desktop-update-status');
    if (!currentVersion && status && status.textContent === 'Not checked yet') status.textContent = 'Noise ' + state.version;
    currentVersion = state.version;
  }
  if (typeof state.nativeUpdateConfirmation === 'boolean') {
    nativeConfirmation = state.nativeUpdateConfirmation && !!(bridge?.checkUpdates && bridge.prepareUpdate && bridge.installUpdate && windowsRow);
  }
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

// The native dialog owns the Windows confirmation. Check an eligible
// version once, even in a call, so the shell can arm its quiet reminder.
// Only the exact verified result can go from Review straight to preparation.
const windowsRow = document.getElementById('windows-offer');
const windowsReview = document.querySelector('[data-settings=desktop] .review-update');
const windowsProgress = document.getElementById('windows-progress');
let nativeConfirmation = false, readDesktopCapabilities = false, windowsCheck;
function deferWindows(skip) {
  laterWindows = nativeVersion;
  if (skip) skippedWindows = nativeVersion;
  try {
    sessionStorage.setItem(skipKey, laterWindows);
    if (skip) localStorage.setItem(skipKey, skippedWindows);
  } catch {}
}
// A server hint need not have an installable release. Keep the ordinary
// Settings check (and its guarded manual download) reachable in that case.
function unverifiedWindows(version) {
  if (nativeVersion !== version) return;
  windowsCheck = { version, unverified:true };
  const status = document.getElementById('desktop-update-status');
  status.textContent = 'Couldn’t verify this version. Check for updates again.';
}
function checkWindowsOffer(manual = false) {
  if (!nativeConfirmation || !newerWindows(nativeVersion, currentVersion)) return;
  if (!manual && (windowsCheck || skippedWindows === nativeVersion || laterWindows === nativeVersion)) return;
  const check = windowsCheck = { version:nativeVersion, pending:true };
  windowsProgress.textContent = '';
  Promise.resolve().then(() => bridge.checkUpdates()).then(offer => {
    if (offer?.latest === check.version && offer.source === 'github' && offer.canInstall === true && !offer.error)
      check.offer = offer;
  }).catch(() => {}).finally(() => {
    if (windowsCheck !== check) return;
    check.pending = false;
    if (!check.offer) unverifiedWindows(check.version);
    renderUpdate();
  });
}
function renderWindowsOffer(show, available) {
  if (!windowsRow) return;
  windowsRow.hidden = !show;
  if (!show) return;
  const later = document.getElementById('windows-later'), skip = document.getElementById('windows-skip');
  if (windowsReview.parentNode !== windowsRow) later.before(windowsReview);
  const reload = document.getElementById('windows-interface');
  const skipped = skippedWindows === nativeVersion;
  document.getElementById('windows-version').textContent =
    'Noise for Windows ' + currentVersion + ' → ' + nativeVersion + (skipped ? ' · Skipped' : '');
  later.hidden = skipped || laterWindows === nativeVersion;
  skip.hidden = skipped;
  later.disabled = skip.disabled = working;
  later.onclick = skip.onclick = event => {
    deferWindows(event.currentTarget === skip);
    renderUpdate();
    windowsReview.focus();
  };
  reload.hidden = !available;
  reload.disabled = working || !(canUpdate() || (navigator.onLine !== false && resumeCall()));
  reload.onclick = reviewPage;
  windowsReview.disabled = working || !!windowsCheck?.pending || !canUpdate();
  windowsReview.textContent = windowsCheck?.pending ? 'Checking update…' :
    !canUpdate() ? 'Review update when online and out of voice' : windowsCheck?.offer ? 'Review update' : 'Check Windows update';
}
// A manual check can find a release before the server advertises it.
// Send verified offers through the same review path as automatic discovery.
let checkedWindowsVersion = '';
export function showWindowsUpdate(offer) {
  if (!bridge || offer?.source !== 'github' || offer.canInstall !== true || offer.error ||
      !newerWindows(offer.latest, currentVersion || offer.current)) return false;
  currentVersion ||= offer.current;
  nativeVersion = checkedWindowsVersion = offer.latest;
  windowsCheck = { version: nativeVersion, offer };
  windowsProgress.textContent = offer.note || '';
  problem = '';
  renderUpdate();
  return true;
}

const appOffer = document.getElementById('app-offer');
const appMore = document.getElementById('app-update-more');
const appMenu = document.getElementById('app-update-menu');
const appSkip = document.getElementById('app-update-skip');
let menuOffer;
if (appMenu) {
  const place = () => {
    if (!appMenu.matches(':popover-open')) return;
    if (!appMore.checkVisibility()) { appMenu.hidePopover(); return; }
    placePopup(appMenu, { anchor: appMore.getBoundingClientRect() });
  };
  appMore.addEventListener('keydown', event => {
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      appMenu.showPopover();
    }
  });
  appMenu.addEventListener('beforetoggle', event => {
    const open = event.newState === 'open';
    appMore.setAttribute('aria-expanded', String(open));
    if (open) menuOffer = offerId();
  });
  appMenu.addEventListener('toggle', event => {
    if (event.newState === 'open') { place(); appSkip.focus({ preventScroll: true }); }
  });
  followViewport(place);
  appMore.closest('[data-settings]').addEventListener('scroll', place);
  appSkip.onclick = () => {
    appMenu.hidePopover();
    if (menuOffer !== offerId() || working || appMore.hidden || appOffer.hidden) return;
    if (appMore.dataset.kind === 'native') deferWindows(true);
    else if (offeredBuild) deferInterface(true);
    renderUpdate();
    windowsReview.focus();
  };
}

function renderAppOffer(native, available) {
  if (!appOffer) return;
  if (windowsCheck?.unverified && !available) native = false;
  const windows = nativeConfirmation && native;
  const checks = document.getElementById('app-checks');
  const moved = checks.contains(document.activeElement);
  checks.hidden = native || available;
  appOffer.hidden = windows || !checks.hidden;
  if (!appOffer.hidden) {
    if (windowsReview.parentNode !== appOffer) appMore.before(windowsReview);
    const skipped = native ? skippedWindows === nativeVersion : skippedBuild === offeredBuild;
    const label = native ? 'Noise ' + nativeVersion + ' is available' : 'Interface update available';
    const version = document.getElementById('app-version');
    const text = label + (skipped ? ' · Skipped' : '');
    if (version.textContent !== text) version.textContent = text;
    appMore.dataset.kind = native ? 'native' : 'interface';
    appMore.hidden = skipped || !(native || offeredBuild);
    appMore.disabled = working;
  }
  if (appMenu.matches(':popover-open') && (appOffer.hidden || appMore.hidden || menuOffer !== offerId())) appMenu.hidePopover();
  renderWindowsOffer(windows, available);
  if (checks.hidden && moved) windowsReview.focus({ preventScroll: true });
}

function deferInterface(skip) {
  if (recovery) rememberReload({...recovery, finished:true});
  recovery = null;
  awaitingRejoin = false;
  laterBuild = offeredBuild || workerOffer;
  if (skip && offeredBuild) skippedBuild = offeredBuild;
  try {
    sessionStorage.setItem(buildKey, laterBuild);
    if (skip && offeredBuild) localStorage.setItem(buildKey, skippedBuild);
  } catch {}
}

function reviewPage() {
  reviewing = true;
  problem = '';
  renderUpdate();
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
  function dismiss(skip = false) {
    if (working) return;
    if (!reload.hidden) deferInterface(skip);
    if (!install.hidden) deferWindows(skip);
    problem = '';
    reviewing = false;
    renderUpdate();
  }
  const skip = button('update-skip', 'Skip this version', () => dismiss(true));
  const later = button('update-later', 'Later', () => dismiss());
  const reload = button('update-reload', 'Reload', applyUpdate);
  const install = button(mac ? 'update-mac' : 'update-windows', '', () => mac ? installMacUpdate(nativeVersion) : updateWindows(nativeVersion));
  install.classList.add('btn-accent');
  dialog.addEventListener('cancel', event => { event.preventDefault(); dismiss(); });
  document.body.append(dialog);
  return { dialog, title, message, reload, install, later, skip };
}

// Do not take Enter or focus from a live draft. An auto-focused empty
// composer should still allow an idle update.
let typingUntil = 0, typingTimer;
function editingDraft() {
  const focus = document.activeElement;
  return Date.now() < typingUntil || focus?.isContentEditable || (focus?.matches(textField) && focus.value);
}
const textField = 'input:not([type]),input:is([type=text],[type=search],[type=email],[type=password],[type=url],[type=tel]),textarea,[contenteditable]';
document.addEventListener('input', event => {
  if (!event.target.matches?.(textField)) return;
  typingUntil = Date.now() + 3000;
  clearTimeout(typingTimer);
  typingTimer = setTimeout(renderUpdate, 3010);
});
document.addEventListener('focusout', event => {
  if (event.target.matches?.(textField)) setTimeout(renderUpdate, 0);
});

const notices = document.querySelectorAll('.update-dot, .review-update');
for (const button of document.querySelectorAll('.review-update')) button.onclick = () => {
  if (button === windowsReview && nativeConfirmation && newerWindows(nativeVersion, currentVersion)) {
    if (windowsCheck?.offer) void updateWindows(nativeVersion, windowsProgress, windowsCheck.offer);
    else { checkWindowsOffer(true); renderUpdate(); }
    return;
  }
  reviewPage();
};

// Let an existing dialog (e.g. voice setup) finish before asking to update.
document.addEventListener('close', event => {
  if (event.target instanceof HTMLDialogElement && event.target !== prompt?.dialog) renderUpdate();
}, true);

const offerId = () => (offeredBuild || workerOffer) + '/' + nativeVersion;
export function renderUpdate() {
  // The voice callback can run before the listener connections have
  // been started. Check the settled state at the end of this turn.
  if (awaitingRejoin) queueMicrotask(finishAfterRejoin);
  const available = !!(workerOffer || serverBuild) && !(mac && nativeVersion);
  const native = mac ? signedInMac && !!nativeVersion : !!bridge && newerWindows(nativeVersion, currentVersion);
  const id = offeredBuild || workerOffer;
  const reload = available && (reviewing || (skippedBuild !== id && laterBuild !== id));
  const rejoin = reload && navigator.onLine !== false && !!resumeCall();
  const install = !nativeConfirmation && !rejoin && native && (reviewing || (skippedWindows !== nativeVersion && laterWindows !== nativeVersion));
  const hideNotice = !available && !native;
  for (const control of notices) {
    if (control.hidden !== hideNotice) control.hidden = hideNotice;
    if (control.hidden) continue;
    if (control === windowsReview && nativeConfirmation && native) continue;
    if (control.tagName === 'BUTTON') {
      control.disabled = working || !(canUpdate() || (available && navigator.onLine !== false && resumeCall()));
      const label = control.disabled && !working ? 'Review update when online and out of voice'
        : control === windowsReview ? 'Update' : 'Review update';
      if (control.textContent !== label) control.textContent = label;
    }
  }
  renderAppOffer(native, available);
  // An offer discovered in a call must never take focus on hang-up.
  // Keep the Settings dot after Later, Escape and Skip this version.
  if (mac && install && (desktopBusy || !idle()) && !working) deferredMac = nativeVersion;
  const quiet = mac && install && !reviewing && !working && deferredMac === nativeVersion;
  if (quiet && canUpdate()) {
    if (!reminder?.isConnected) {
      reminder = toast('mac-update', 'Mac update available', nativeVersion, 'Review', () => {
        if (!canUpdate()) return;
        reviewing = true;
        problem = '';
        renderUpdate();
      }, { persistent: true });
      reminder.setAttribute('role', 'status');
      reminder.id = 'mac-update-reminder';
      reminder.querySelector('button').id = 'mac-review';
      reminder.querySelector('svg')?.replaceWith(icon('download'));
    }
    if (reminder.querySelector('small').textContent !== nativeVersion) reminder.querySelector('small').textContent = nativeVersion;
  } else if (reminder) {
    reminder.remove();
    reminder = null;
  }
  if (quiet || (!reload && !install) || (!rejoin && !canUpdate())) {
    reviewing = false;
    if (prompt?.dialog.open) prompt.dialog.close();
    if (!working) problem = '';
    return;
  }
  if (!prompt?.dialog.open && !reviewing) {
    if (document.querySelector('dialog[open]') || editingDraft()) return;
  }
  prompt ??= makeUpdatePrompt();
  const title = install ? mac ? 'Mac update available' : 'Windows update available' : 'Noise update available';
  const message = problem || (working ? 'Preparing update…' : [
    install && (mac ? 'Update Noise for Mac to ' + nativeVersion + ' and restart the app.' : 'Update Noise for Windows from ' + currentVersion + ' to ' + nativeVersion + '.'),
    reload && (install ? 'You can also reload just the interface.' : workerOffer || 'A new version of Noise is ready.'),
    rejoin && 'You’ll briefly disconnect and rejoin your call.',
  ].filter(Boolean).join(' '));
  if (prompt.title.textContent !== title) prompt.title.textContent = title;
  if (prompt.message.textContent !== message) prompt.message.textContent = message;
  prompt.reload.hidden = !reload;
  prompt.reload.textContent = rejoin ? 'Reload and rejoin' : install ? 'Reload only' : 'Reload';
  prompt.reload.classList.toggle('btn-accent', !install);
  prompt.install.hidden = !install;
  prompt.skip.hidden = !install && !offeredBuild;
  prompt.install.textContent = mac ? 'Update and restart' : bridge?.prepareUpdate && bridge.installUpdate ? 'Update Windows app' : 'Get Windows update';
  prompt.reload.disabled = prompt.install.disabled = prompt.later.disabled = prompt.skip.disabled = working;
  if (!prompt.dialog.open) prompt.dialog.showModal();
}

async function verifiedIdle() {
  if (!canUpdate() || !(await confirmIdle())) return false;
  if (bridge?.getState) desktopState(await bridge.getState());
  return canUpdate();
}

// The server supplies a release number, never a download. The Mac bridge
// compares it with its own bundle version and verifies any offer natively.
const macHints = new Set();
let serverMacVersion = '', macCheck = 0;
async function hintMacUpdate() {
  const version = serverMacVersion;
  if (!signedInMac || !window.noiseMac.features?.includes('updateHint') || !version ||
      macHints.has(version) || document.hidden || !navigator.onLine || checkingMac || working) return;
  if (currentVersion && !newerWindows(version, currentVersion)) return;
  macHints.add(version);
  const check = ++macCheck;
  try {
    const offer = await window.noiseMac.request('updateHint', { version });
    if (check !== macCheck || !signedInMac || !release(offer?.version)) return;
    showMacOffer(offer.version);
  } catch { /* An ignored or unavailable hint leaves the current offer alone. */ }
}

function showMacOffer(version) {
  if (version !== nativeVersion) problem = '';
  nativeVersion = version;
  document.getElementById('mac-update-status').textContent =
    version ? 'Noise ' + version + ' is available.' : 'No updates available.';
  renderUpdate();
}

// The native updater is the source of verified Mac versions and checks
// all open servers again before installation. No install-on-quit path.
async function checkMacUpdate(manual = false) {
  if (checkingMac || working || !signedInMac) return;
  if (!manual && (document.hidden || Date.now() - lastMacCheck < MAC_CHECK_INTERVAL)) return;
  const button = document.getElementById('mac-check-updates');
  const status = document.getElementById('mac-update-status');
  if (!navigator.onLine) {
    status.textContent = 'Reconnect to check for updates.';
    return;
  }
  const check = ++macCheck;
  checkingMac = true;
  lastMacCheck = Date.now();
  button.disabled = true;
  status.textContent = 'Checking…';
  try {
    const offer = await window.noiseMac.request('checkUpdate');
    if (check !== macCheck) return;
    if (offer != null && !release(offer.version)) throw Error();
    showMacOffer(offer?.version || '');
  } catch {
    if (check === macCheck) status.textContent = 'Couldn’t check for updates. Try again when online.';
  } finally {
    button.disabled = checkingMac = false;
    hintMacUpdate();
  }
}
async function installMacUpdate(version) {
  if (working || !version) return;
  if (!canUpdate()) { renderUpdate(); return; }
  working = true;
  problem = '';
  renderUpdate();
  try {
    if (!await verifiedIdle() || nativeVersion !== version || !canUpdate()) {
      problem = 'Finish your call or share and try again.';
      return;
    }
    if (await window.noiseMac.request('installUpdate', { version }) === false) throw Error();
    problem = 'Restarting Noise…';
  } catch {
    problem = 'Couldn’t install the update. Check your connection and finish any calls or shares, then try again.';
  } finally {
    working = false;
    renderUpdate();
  }
}
if (mac) {
  document.getElementById('mac-check-updates').onclick = () => checkMacUpdate(true);
  window.addEventListener('noise:mac-signed-in', () => {
    signedInMac = true;
    renderUpdate();
    checkMacUpdate();
    hintMacUpdate();
  });
  window.addEventListener('noise:session-cleared', () => { signedInMac = false; macCheck++; renderUpdate(); });
  window.addEventListener('noise-mac', ({ detail }) => {
    if (detail?.type !== 'activity') return;
    desktopBusy = !!detail.busy;
    renderUpdate();
  });
  window.addEventListener('online', () => checkMacUpdate());
  document.addEventListener('visibilitychange', () => checkMacUpdate());
  setInterval(() => checkMacUpdate(), CHECK_EVERY);
}

// /client/version.json identifies the server's build, not a published
// installer. Check only on request. Cache the matching release for retries
// if the check took longer than the click's activation or focus changed.
let checkedRelease = '';
export async function updateWindows(version, status, checked) {
  const tell = message => {
    if (status) status.textContent = message;
    else { problem = message; renderUpdate(); }
  };
  if (working) { tell('An update is already in progress.'); return; }
  if (!release(version)) { tell('This version needs a manual download. Check for updates in Settings › App & support.'); return; }
  if (!canUpdate()) { tell(navigator.onLine === false ? 'Reconnect to update Noise.' : 'Finish your call or share before updating.'); return; }
  working = true;
  tell('Preparing the Windows update…');
  if (status) renderUpdate();
  try {
    if (checked || checkedRelease !== version) {
      const offer = checked || await bridge?.checkUpdates?.();
      if (offer?.error) { tell('Couldn’t check for updates: ' + offer.error); return; }
      if (offer?.latest !== version || offer.source !== 'github' || offer.canInstall !== true) {
        unverifiedWindows(version);
        tell('This version can’t be installed in the app. Check for downloads in Settings › App & support.');
        return;
      }
      if (windowsCheck?.unverified && windowsCheck.version === version) windowsCheck = null;
      checkedRelease = version;
      if (!canUpdate()) { tell('Update paused. Try again when online and out of voice.'); return; }
    }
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
    tell(e?.message === 'Update Noise from a click'
      ? 'Update checked. Click Update Windows app again to continue.'
      : e?.message || 'Windows update unavailable. Try again in Settings.');
  } finally {
    working = false;
    if (status) problem = '';
    renderUpdate();
  }
}

async function reloadReady() {
  if (!reloadCall) return verifiedIdle();
  return navigator.onLine !== false && resumeCall() === reloadCall;
}
let navigating = false;
function reloadNow() {
  // A controller change may race the timeout while navigation starts.
  if (navigating) return true;
  if (reloadCall && (resumeCall() !== reloadCall || !prepareResume(reloadCall))) {
    problem = 'Couldn’t save your call. Leave voice before reloading.';
    return;
  }
  location.reload();
  navigating = true;
  return true;
}

const unfinished = 'Reload didn’t finish. Try again.';
const readyMessage = 'A new version of Noise is ready.';
let requestedWorker, reloadTimer, recovery, awaitingRejoin = false;

// A build hint can change while a worker waits. Ask the actual worker.
function workerVersion(worker) {
  return new Promise(resolve => {
    const { port1, port2 } = new MessageChannel();
    const timer = setTimeout(() => finish(null), 1500);
    function finish(version) {
      clearTimeout(timer);
      port1.close();
      resolve(/^[a-f0-9]{16}$/.test(version) ? version : null);
    }
    port1.onmessage = event => finish(event.data?.version);
    try { worker.postMessage({type:'version'}, [port2]); }
    catch { finish(null); }
  });
}

// The entry survives a reload without sessionStorage. Record the attempt
// before navigating. If the browser cannot keep the limit, stop here.
function rememberReload(note) {
  try {
    history.replaceState({...history.state, noiseReload:note}, '');
    const saved = history.state?.noiseReload;
    return saved?.version === note.version && saved.finished === note.finished;
  } catch { return false; }
}

function reloadFailed() {
  reloading = working = false;
  problem ||= unfinished;
  renderUpdate();
}

async function releaseWaiting(worker, version) {
  if (!reloading || worker !== requestedWorker) return;
  try {
    const target = await version;
    const unused = target && target !== build && history.state?.noiseReload?.version !== target;
    if (unused && registration.waiting === worker && await reloadReady()) {
      if (worker !== requestedWorker) return;
      const note = {from:build, version:target, rejoin:!!reloadCall};
      if (!editingDraft() && registration.waiting === worker && rememberReload(note) && reloadNow()) return;
    }
  } catch {}
  if (worker === requestedWorker) reloadFailed();
}

function finishAfterRejoin() {
  if (!awaitingRejoin) return;
  const call = resumeCall();
  if (!call?.transfer?.reload || call.net === 'connecting') return;
  awaitingRejoin = false;
  reloadCall = call;
  void finishReload();
}

async function finishReload() {
  reloading = working = true;
  try {
    if (await reloadReady() && !editingDraft() && reloadNow()) return;
  } catch {}
  reloadFailed();
}

// The navigation that released the worker may itself have used the old
// cached page. Finish once, only under the controller we asked to activate.
async function finishReleasedWorker(controller) {
  const note = recovery;
  if (!note || !controller || await workerVersion(controller) !== note.version ||
      controller !== sw.controller || note !== recovery) return;
  recovery = null;
  workerOffer = unfinished;
  if (note.finished || !rememberReload({...note, finished:true})) { renderUpdate(); return; }
  // The app consumes a one-use call intent at startup. Wait for that exact
  // rejoin before preparing it for the final load. Never adopt a new call.
  if (note.rejoin) { awaitingRejoin = true; renderUpdate(); }
  else { reloadCall = null; await finishReload(); }
}

async function applyUpdate() {
  if (working || reloading) return;
  working = true;
  recovery = null;
  awaitingRejoin = false;
  problem = '';
  renderUpdate();
  try {
    reloadCall = resumeCall();
    if (!await reloadReady()) { problem = 'Your call changed. Try again.'; return; }
    const waiting = registration?.waiting;
    if (!waiting) { reloadNow(); return; }
    reloading = true;
    requestedWorker = waiting;
    const hint = offeredBuild;
    const version = workerVersion(waiting).then(id => id || hint);
    waiting.postMessage({ type: 'skip-waiting' });
    reloadTimer = setTimeout(() => releaseWaiting(waiting, version), 10000);
  } catch { reloading = false; problem = 'Couldn’t check the call. Try again.'; }
  finally { if (!reloading) { working = false; renderUpdate(); } }
}

function watch(reg) {
  const note = history.state?.noiseReload;
  if (note && build && note.from === build && note.version !== build &&
      performance.getEntriesByType('navigation')[0]?.type === 'reload') recovery = note;
  function offer() {
    workerOffer = recovery ? unfinished : readyMessage;
    renderUpdate();
  }
  const track = worker => worker?.addEventListener('statechange', () => {
    if (worker.state === 'installed' && sw.controller) offer();
  });
  if (reg.waiting && sw.controller) offer();
  track(reg.installing);
  reg.addEventListener('updatefound', () => track(reg.installing));
  let controlled = !!sw.controller;
  sw.addEventListener('controllerchange', () => {
    if (requestedWorker && sw.controller === requestedWorker) {
      clearTimeout(reloadTimer);
      requestedWorker = null;
      if (reloading) void finishReload();
      else offer(); // This tab asked, but the worker took longer than 10 s.
    } else if (recovery) {
      void finishReleasedWorker(sw.controller);
    } else if (controlled) {
      workerOffer = 'Noise was updated in another tab. Reload to use the new version.';
      renderUpdate();
    }
    controlled = true;
  });
  if (recovery && !reg.waiting) void finishReleasedWorker(sw.controller);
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
    if (bridge?.getState && (!readDesktopCapabilities || !currentVersion)) {
      desktopState(await bridge.getState());
      readDesktopCapabilities = true;
    }
    const previous = offerId();
    let version = release(next.windows) ? next.windows : '';
    if (mac) {
      serverMacVersion = version;
      hintMacUpdate();
    } else {
      if (checkedWindowsVersion && (!version || newerWindows(checkedWindowsVersion, version))) version = checkedWindowsVersion;
      if (version !== nativeVersion) {
        windowsCheck = null;
        if (windowsProgress) windowsProgress.textContent = '';
      }
      nativeVersion = version;
      checkWindowsOffer();
    }
    // The desktop apps may prepare the next offline start. The current page
    // and the decision to reload stay with the normal update offer. Only the
    // Mac bridge answers with a promise; a refused hint changes nothing here.
    if (next.build !== build && next.build !== offeredBuild) window.__noiseDesktop?.cacheOfflineClient?.(next.build)?.catch?.(() => {});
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
