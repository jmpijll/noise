// Noise service worker (UX work package 13): the static client shell, cached
// per build, so the installed app starts fast and offline. Scope /client/.
//
// The host serves this file after one line naming its build's shell
// (src/web.rs, fn build):
//   self.NOISE_SHELL = { version, files, hashes }
// `files` are the static client files (the page at /client/, the modules,
// styles, fonts and icons); `hashes` the SHA-256 of the bytes served;
// `version` a digest of all of them and of this worker, so any change to the
// client installs a new worker with a new cache.
//
// Privacy (owner decision 11): only those listed public files are ever put
// in Cache Storage, fetched without credentials. API requests, the event
// stream, media, attachments and anything else go to the network untouched
// (no respondWith); offline message content lives only in the IndexedDB
// store with its own lock rules (offline.mjs). A sweep (on install, on
// activation, on every page load and when the page reports a sign-out, a
// session lock or a removal) deletes anything else found in Noise's caches.
// Cache Storage is shared by the whole origin: caches whose names do not
// start with PREFIX belong to someone else and are never touched.
//
// One release per page. Every shell file but the page is addressed by its
// build: /client/v/<version>/client/app.mjs, /client/v/<version>/offline.mjs
// (the page names its build's addresses; relative imports stay within it).
// The host serves its own build there and nothing else. So the worker needs
// no record of which page runs which build: a request names it. It is
// answered from that build's cache; otherwise from the host, which gives
// this build's file only if its bytes have this build's hash, and another
// build's only if that build is still the host's; otherwise it fails and the
// page offers Reload (its inline fallback, index.html). The page itself is
// answered from the cache only when this build's whole shell is stored;
// otherwise the host's page, of whichever build it serves now, or offline a
// page that offers to try again.
//
// Eviction. The browser may delete caches. The current build's shell is
// stored again (verified) on the next page load while the host still serves
// it. A build's cache is deleted only by the active worker, while no other
// is installing or waiting, once every open Noise page has said which build
// it runs and none runs that one: a page that does not answer keeps them all.
//
// Updates: a new version installs into its own cache and waits. The page
// offers Reload (pwa.mjs), which sends 'skip-waiting'; otherwise it takes
// over once every Noise tab has closed.
'use strict';

const { version: VERSION, files: FILES, hashes: HASHES } = self.NOISE_SHELL;
const PREFIX = 'noise-shell-';
const CACHE = PREFIX + VERSION;
const PAGE = '/client/';
const BUILDS = '/client/v/'; // src/web.rs BUILD_PREFIX
const BUILD = /^[0-9a-f]{16}$/;
const SHELL = new Set(FILES);
const ASK_TIMEOUT = 1500; // ms a page has to say which build it runs

// A file's address in a build: the page keeps its own.
const address = (version, path) => (path === PAGE ? PAGE : BUILDS + version + path);
const ADDRESSES = new Set(FILES.map((path) => address(VERSION, path)));

// A same-origin GET without a query (the host refuses `/client/?`, an empty
// query, as it refuses any other, and so must this worker): its path.
function plain(request) {
  if (request.method !== 'GET' || request.url.includes('?')) return null;
  const url = new URL(request.url);
  return url.origin === self.location.origin ? url.pathname : null;
}
// A build's file: { version, path, address }.
function buildFile(pathname) {
  if (!pathname?.startsWith(BUILDS)) return null;
  const version = pathname.slice(BUILDS.length, BUILDS.length + 16);
  const path = pathname.slice(BUILDS.length + 16);
  return BUILD.test(version) && path.startsWith('/') ? { version, path, address: pathname } : null;
}

// ------------------------------------------------------------ verified files
const hex = (buffer) => [...new Uint8Array(buffer)].map((b) => b.toString(16).padStart(2, '0')).join('');
// One shell file of this build from the host, only if its bytes are this
// build's: the body is read as it arrives (holding responses unread until
// all have answered would stall on the six connections a browser opens to
// one HTTP/1.1 host).
async function verified(path) {
  let response;
  try {
    response = await fetch(new Request(address(VERSION, path), { cache: 'no-store', credentials: 'omit', redirect: 'error' }));
  } catch (error) {
    throw Object.assign(Error(path + ': network error'), { transient: true, cause: error });
  }
  if (!response.ok) {
    const err = Error(path + ': ' + response.status);
    err.status = response.status;
    if (isTransientGatewayStatus(response.status)) err.transient = true;
    throw err;
  }
  // fetch resolves at headers. A proxy can disappear mid-transfer too.
  let body;
  try {
    body = await response.arrayBuffer();
  } catch (error) {
    throw Object.assign(Error(path + ': interrupted response'), { transient: true, cause: error });
  }
  if (hex(await crypto.subtle.digest('SHA-256', body)) !== HASHES[path]) throw Error(path + ': another release');
  // `arrayBuffer()` already decompressed any HTTP Content-Encoding (e.g. gzip),
  // so strip encoding/length headers before storing the uncompressed bytes.
  const headers = new Headers(response.headers);
  headers.delete('content-encoding');
  headers.delete('content-length');
  return new Response(body, { status: response.status, statusText: response.statusText, headers });
}
// This build's cache holds every listed file.
async function complete() {
  if (!(await caches.has(CACHE))) return false;
  const stored = new Set((await (await caches.open(CACHE)).keys()).map((r) => new URL(r.url).pathname));
  return [...ADDRESSES].every((at) => stored.has(at));
}
// Fetch and verify every file, then store them: all or none. One at a time.
let building = null;
function buildShell() {
  building ??= (async () => {
    try {
      if (await complete()) return;
      const responses = await Promise.all(FILES.map(verified));
      const cache = await caches.open(CACHE);
      try {
        for (let i = 0; i < FILES.length; i++) await cache.put(address(VERSION, FILES[i]), responses[i]);
      } catch (error) {
        await caches.delete(CACHE);
        throw error;
      }
    } finally {
      building = null;
    }
  })();
  return building;
}
// caches.match, never caches.open: opening would create a cache again after
// the page deleted it (Noise for Windows removing the worker).
async function stored(cacheName, at) {
  return (await caches.has(cacheName)) && await caches.match(at, { cacheName }) || null;
}

// --------------------------------------------------------------- open pages
// The builds the open Noise pages run (each page's inline fallback answers
// from its <meta name="noise-build">), or null when one did not answer.
async function buildsInUse() {
  const scope = self.registration.scope;
  const pages = (await self.clients.matchAll({ includeUncontrolled: true, type: 'window' }))
    .filter((page) => page.url.startsWith(scope));
  const builds = await Promise.all(pages.map(askBuild));
  return builds.includes(null) ? null : new Set([VERSION, ...builds]);
}
function askBuild(page) {
  return new Promise((resolve) => {
    const channel = new MessageChannel();
    const timer = setTimeout(() => resolve(null), ASK_TIMEOUT);
    channel.port1.onmessage = (event) => {
      clearTimeout(timer);
      resolve(typeof event.data?.build === 'string' ? event.data.build : null);
    };
    try {
      page.postMessage({ type: 'build?' }, [channel.port2]);
    } catch {
      clearTimeout(timer);
      resolve(null);
    }
  });
}

// Cache Storage keeps Noise's shell files and nothing else: in this build's
// cache its listed addresses; in another build's its page and its own
// addresses (all without a query). A cache no open page's build uses is
// deleted, and only by the active worker while no other is installing or
// waiting (it may be theirs).
async function sweep() {
  const names = (await caches.keys()).filter((name) => name.startsWith(PREFIX));
  // Neither installing nor waiting: this worker is the active one.
  const settled = !self.registration.installing && !self.registration.waiting;
  const inUse = settled && names.some((name) => name !== CACHE) ? await buildsInUse() : null;
  const removed = [];
  for (const name of names) {
    const version = name.slice(PREFIX.length);
    if (name !== CACHE && inUse && !inUse.has(version)) {
      await caches.delete(name);
      removed.push(name);
      continue;
    }
    if (!BUILD.test(version)) continue;
    const cache = await caches.open(name);
    for (const request of await cache.keys()) {
      const url = new URL(request.url);
      const listed = name === CACHE ? ADDRESSES.has(url.pathname)
        : url.pathname === PAGE || url.pathname.startsWith(BUILDS + version + '/');
      if (url.origin !== self.location.origin || request.url.includes('?') || !listed) await cache.delete(request);
    }
  }
  return removed;
}

self.addEventListener('install', (event) => {
  // Every file of this version, verified, or the install fails.
  event.waitUntil(buildShell().then(sweep));
});

self.addEventListener('activate', (event) => {
  // Open pages keep their build: their requests name it.
  event.waitUntil(self.clients.claim().then(sweep));
});

// The page's build cannot be served: say so (the page offers Reload) and
// fail rather than give it another build's file.
async function gone(event) {
  const page = event.clientId && await self.clients.get(event.clientId);
  page?.postMessage({ type: 'build-gone' });
  self.registration.update().catch(() => {});
  return Response.error();
}

// Offline or transient proxy outage without this build's whole shell: a page
// that offers manual retry plus bounded automatic backoff (and answers the
// sweep's question: it runs no build).
const OFFLINE_PAGE = `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Noise</title></head>
<body style="margin:0;min-height:100vh;display:grid;place-content:center;gap:16px;padding:24px;background:#121214;color:#ececef;font:500 16px/1.5 system-ui,sans-serif;text-align:center">
<p id="offline-note" style="margin:0;max-width:32em">Noise can’t start offline: its stored copy is incomplete. Connect to the internet and try again.</p>
<p id="offline-backoff" style="margin:0;color:#b4b4bc;font-size:14px" aria-live="polite"></p>
<p style="margin:0;display:flex;gap:12px;justify-content:center;flex-wrap:wrap"><button type="button" id="offline-retry" style="min-height:44px;padding:0 20px;font:inherit">Try again</button></p>
<script>
(() => {
  const KEY = 'noise.sw.retryAttempt';
  const DELAYS = [2000, 4000, 8000, 16000, 30000];
  let timer = 0;
  const note = document.getElementById('offline-backoff');
  const retryBtn = document.getElementById('offline-retry');
  const readAttempt = () => {
    try { return Math.max(0, Number(sessionStorage.getItem(KEY)) || 0); } catch { return DELAYS.length; }
  };
  const writeAttempt = (n) => {
    try {
      if (n > 0) sessionStorage.setItem(KEY, String(n)); else sessionStorage.removeItem(KEY);
      return true;
    } catch { return false; }
  };
  const clear = () => { if (timer) { clearTimeout(timer); timer = 0; } };
  const reloadNow = (reset = false) => {
    clear();
    if (reset) writeAttempt(0);
    location.reload();
  };
  retryBtn.onclick = () => reloadNow(true);
  const schedule = () => {
    clear();
    // RC9 desktop owns retries for its failed server pages. Do not let
    // two independent timers reload one WebView.
    if (window.__noiseDesktop?.gatewayRetry) return;
    if (navigator.onLine === false) {
      note.textContent = 'Waiting for network connection…';
      return;
    }
    const attempt = readAttempt();
    if (attempt >= DELAYS.length) {
      note.textContent = 'Automatic retries paused. Select Try again when the server is back.';
      return;
    }
    const ms = DELAYS[attempt];
    note.textContent = 'Retrying automatically in ' + Math.round(ms / 1000) + ' s (attempt ' + (attempt + 1) + ' of ' + DELAYS.length + ')…';
    timer = setTimeout(() => {
      if (writeAttempt(attempt + 1)) location.reload();
      else note.textContent = 'Automatic retries paused. Select Try again when the server is back.';
    }, ms);
  };
  addEventListener('online', () => { writeAttempt(0); schedule(); });
  addEventListener('offline', schedule);
  addEventListener('pagehide', clear);
  schedule();
  navigator.serviceWorker?.addEventListener('message', (event) => {
    if (event.data?.type === 'build?') event.ports[0]?.postMessage({ type: 'build', build: '' });
  });
  navigator.serviceWorker?.startMessages();
})();
</script></body></html>`;

const TRANSIENT_GATEWAY_STATUSES = new Set([502, 503, 504, 520, 521, 522, 523, 524]);
const SHELL_BACKOFF_BASE_MS = 2000;
const SHELL_BACKOFF_MAX_MS = 60000;
let shellBackoffMs = 0;
let nextShellRetryAt = 0;

function isTransientGatewayStatus(status) {
  return TRANSIENT_GATEWAY_STATUSES.has(Number(status));
}

function noteShellTransientFailure(now = Date.now()) {
  // One outage can fail the navigation, a shared rebuild and many assets
  // together. Only the first failure in a retry interval advances it.
  if (now < nextShellRetryAt) return shellBackoffMs;
  shellBackoffMs = shellBackoffMs ? Math.min(shellBackoffMs * 2, SHELL_BACKOFF_MAX_MS) : SHELL_BACKOFF_BASE_MS;
  nextShellRetryAt = now + shellBackoffMs;
  return shellBackoffMs;
}

function resetShellBackoff() {
  shellBackoffMs = 0;
  nextShellRetryAt = 0;
}

function retryPageResponse(status = null) {
  const html = status != null
    ? OFFLINE_PAGE.replace(
        'Noise can’t start offline: its stored copy is incomplete. Connect to the internet and try again.',
        'The Noise server is temporarily unavailable (HTTP ' + Number(status) + '). Saved data on this device is preserved.',
      )
    : OFFLINE_PAGE;
  return new Response(html, {
    status: 503,
    headers: { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' },
  });
}

function scheduleShellRebuild(now = Date.now()) {
  if (now < nextShellRetryAt) return Promise.resolve(false);
  return buildShell().then(
    () => { resetShellBackoff(); return true; },
    (error) => {
      if (error?.transient) {
        noteShellTransientFailure(Date.now());
      } else if (typeof self !== 'undefined') {
        self.registration?.update?.().catch(() => {});
      }
      return false;
    },
  );
}

async function page(event) {
  if (await complete()) {
    const cached = await stored(CACHE, PAGE);
    if (cached) return cached;
  }
  // Not stored whole: rebuild this build's shell with bounded backoff during
  // transient proxy outages, and serve the host's page or the retry page now.
  event.waitUntil(scheduleShellRebuild());
  try {
    const response = await fetch(event.request);
    if (isTransientGatewayStatus(response.status)) {
      noteShellTransientFailure();
      return retryPageResponse(response.status);
    }
    // Only the uncached /client/ navigation takes this path. A proxy can
    // disconnect after the 200 headers but before even the inline retry
    // script arrives. Finish reading a copy of the small HTML document
    // before committing the navigation. Preserve the original URL and headers.
    if (response.status === 200 && /^text\/html\b/i.test(response.headers.get('content-type') || '')) {
      const html = await response.clone().text();
      // A connection-delimited response may end early without a read error.
      // Only enforce Noise's own shell terminator. Reverse-proxy login pages
      // must remain usable and must never be auto-reloaded while typing.
      if (!html.trim() || (html.includes('<meta name="noise-build"') && !/<\/html>\s*$/i.test(html))) {
        noteShellTransientFailure();
        return retryPageResponse(null);
      }
    }
    if (response.ok) resetShellBackoff();
    return response;
  } catch {
    noteShellTransientFailure();
    return retryPageResponse(null);
  }
}

async function file(event, { version, path, address: at }) {
  const cached = await stored(PREFIX + version, at);
  if (cached) return cached;
  let transient = false;
  if (version === VERSION && SHELL.has(path)) {
    // This build's file, lost from its cache: the host's copy if it is still
    // this build's (and the shell is stored again).
    try {
      const fresh = await verified(path);
      resetShellBackoff();
      event.waitUntil(scheduleShellRebuild());
      return fresh;
    } catch (error) {
      if (error?.transient) {
        transient = true;
        noteShellTransientFailure();
      }
    }
  } else {
    // Another build's (a newer page's, or an older page's whose cache is
    // gone): the host answers at that address only while it is its build.
    try {
      const response = await fetch(event.request);
      if (response.ok) {
        // A different build cannot be hash-checked with our manifest.
        // Still reject an interrupted transfer before resetting backoff.
        await response.clone().arrayBuffer();
        resetShellBackoff();
        return response;
      }
      if (isTransientGatewayStatus(response.status)) {
        transient = true;
        noteShellTransientFailure();
      }
    } catch {
      transient = true;
      noteShellTransientFailure();
    }
  }
  if (transient) return Response.error();
  return gone(event);
}

self.addEventListener('fetch', (event) => {
  const path = plain(event.request);
  if (!path) return;
  if (event.request.mode === 'navigate') {
    if (path === PAGE) event.respondWith(page(event));
    return;
  }
  const wanted = buildFile(path);
  if (wanted) event.respondWith(file(event, wanted));
});

self.addEventListener('message', (event) => {
  const type = event.data?.type;
  const reply = (data) => event.ports?.[0]?.postMessage(data);
  if (type === 'skip-waiting') {
    event.waitUntil(self.skipWaiting());
  } else if (type === 'sweep') {
    // Each page load and session end: stale builds out, an evicted current
    // shell back (while the host serves it; verified).
    event.waitUntil((async () => {
      const removed = await sweep().catch(() => null);
      const shell = await buildShell().then(() => true, () => false);
      reply({ type: 'swept', version: VERSION, removed, shell, failed: !removed });
    })());
  } else if (type === 'version') {
    reply({ type: 'version', version: VERSION });
  }
});
