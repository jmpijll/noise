// Same-origin storage for an already loaded Noise web client. A fresh page
// authenticates online before it can open an account's local history.
const HOUR = 3_600_000;
const DEFAULT_LIMIT = 250_000_000;
const CHUNK = 64 * 1024;
// Files on screen fetched at once (fetchFile); the backfill runs beside them.
const FILE_FETCHES = 3;
const FILE_IDLE_MS = 45_000;
const stores = ['profiles', 'channels', 'messages', 'outbox', 'settings'];
const PHONE = 'phone-push';
const clockOrigin = Date.now() - performance.now();
const now = () => Math.max(Date.now(), clockOrigin + performance.now());

function result(request) {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

async function database() {
  const open = indexedDB.open('noise-offline-v1', 1);
  open.onupgradeneeded = () => {
    const db = open.result;
    db.createObjectStore('profiles', { keyPath: 'p' });
    db.createObjectStore('settings');
    for (const [name, keyPath] of [
      ['channels', ['p', 'c']],
      ['messages', ['p', 'c', 'seq']],
      ['outbox', ['p', 'id']],
    ]) {
      const store = db.createObjectStore(name, { keyPath });
      store.createIndex('profile', 'p');
    }
  };
  const db = await result(open);
  db.onversionchange = () => db.close();
  return db;
}

async function transaction(db, names, mode, run) {
  const tx = db.transaction(names, mode);
  const done = new Promise((resolve, reject) => {
    tx.oncomplete = resolve;
    tx.onabort = () => reject(tx.error || new Error('storage transaction aborted'));
  });
  try {
    const value = await run(Object.fromEntries(names.map((name) => [name, tx.objectStore(name)])));
    await done;
    return value;
  } catch (err) {
    try {
      tx.abort();
    } catch {}
    await done.catch(() => {});
    throw err;
  }
}

class HostError extends Error {}

// The channel a refusal says this membership may not read, with why: only
// reads of a channel (its permission check, its history sync or a search
// result's context, its voice presence, an attachment download) answer for
// access. On those the host
// says `not_found` when the channel is gone (or is not that kind) and
// `forbidden` when access is denied (`download_chunk` says `not_found` for
// a missing attachment too, so only its `forbidden` counts). A refused
// action (send, edit, delete, react, moderation) says nothing about access:
// a demoted moderator's Delete is `forbidden` in a channel they still read.
function refusedChannel(area, cmd, err) {
  if (!(err instanceof HostError) || !['forbidden', 'not_found'].includes(err.message)) return null;
  const why = err.message === 'not_found' ? 'gone' : 'access';
  if (area === 'presence') return cmd?.channel != null ? { channel: cmd.channel, why } : null;
  if (cmd?.channel_id == null) return null;
  if ((area === 'account' && cmd.op === 'check_channel') || (area === 'history' && (cmd.op === 'sync' || cmd.op === 'context'))) return { channel: cmd.channel_id, why };
  if (area === 'history' && (cmd.op === 'download_chunk' || cmd.op === 'download_file') && err.message === 'forbidden') return { channel: cmd.channel_id, why };
  return null;
}

// Host operations safe to repeat after server_busy: reads, and writes that
// set a state rather than add to one. mark_read: the host's marker only
// moves forward, so a repeat is a no-op. An edit, a delete and a display
// name end in the same state however often they run (the host refuses
// server_busy before running anything, and a repeat changes nothing more),
// so a member's action does not fail on a burst of other members' requests.
// set_notifications sets a level or a mute, the same however often it runs.
// The Settings lists (roles, emojis, soundboard) are reads too: a save that
// went through reloads them, and a busy reload must not report the save as
// failed.
const BUSY_RETRY_OPS = new Set(['whoami', 'check_channel', 'sync', 'get_receipt', 'get_policy', 'download_chunk', 'download_file', 'read_state', 'mark_read', 'edit_message', 'delete_message', 'set_profile', 'set_notifications', 'list_roles', 'list_emojis', 'list_soundboard', 'search', 'context']);

function uploadSize(reply) {
  const bytes = reply.max_chunk_bytes ?? CHUNK;
  if (!Number.isSafeInteger(bytes) || bytes < 1 || bytes > CHUNK)
    throw new Error('invalid host upload chunk limit');
  return bytes;
}

// The gate. Every request this module sends to the host goes through
// transport(), and nothing else here calls fetch. `gate` is the client whose
// session lock applies: while its in-memory lock is set (a refusal being
// classified, a classified lock or removal, or a lock another tab of the
// profile posted), every request is refused right before it would be sent,
// on every attempt of every retry loop, unless it is the classification
// probe of the current epoch's session (`probe`: that session) or the validation of a new, different session token by
// signIn() (`signIn`: that one whoami, with that token; a removal still
// refuses it). `gate` is null only where no client exists yet: the
// startup whoami and a password sign-in (NoiseOffline.request), which
// belong to no profile's session. A refusal here is a plain Error
// (gateError), never a host answer, and is announced as
// 'noise:gate-refused' on the window (area and op).
async function transport(gate, token, area, command, pin, { cancel = null, keepalive = false, probe = false, signIn = false } = {}) {
  const fresh = signIn && command?.op === 'whoami' && !!token && token !== gate?.token && !gate?.removedNow;
  const probing = !!probe && probe.epoch === gate?.epoch && probe.token === gate?.token && command?.op === 'whoami' && !gate?.removedNow;
  const locked = gate && !probing && !fresh ? gate.gateError() : null;
  if (locked) {
    globalThis.dispatchEvent?.(new CustomEvent('noise:gate-refused', { detail: { area, op: command?.op ?? null } }));
    throw locked;
  }
  if (area === 'history' && command?.op === 'download_file') return fileTransport(token, command, pin, cancel);
  const background =
    area === 'events' ||
    (area === 'streaming' && command.op === 'report_quality') ||
    (area === 'history' && ['sync', 'upload_chunk', 'download_chunk', 'download_file'].includes(command.op));
  const signal = AbortSignal.any([AbortSignal.timeout(15_000), ...(cancel ? [cancel] : [])]);
  const response = await fetch('/api/v1/request', {
    method: 'POST',
    redirect: 'error',
    cache: 'no-store',
    priority: background ? 'low' : 'auto',
    credentials: 'omit',
    keepalive,
    headers: { 'Content-Type': 'application/json', ...(pin ? { 'X-Noise-Server-Pin': pin } : {}) },
    signal,
    body: JSON.stringify({ session: token, request: { area, command } }),
  });
  // A rate limit (HTTP 429, rc.4 voice invites) carries the host's JSON
  // refusal and when to try again: a HostError 'rate_limited' with
  // `retryAfterMs`, not a bare status.
  // Pinned account entry must be able to withdraw the invite's key match
  // if the server has changed since preview.
  const reconnect = gate?.offlineView && command?.op === 'whoami';
  const checkPin = (!gate || reconnect) && pin && area === 'account' && response.status === 409;
  if (!response.ok && response.status !== 429 && !checkPin) throw new Error('HTTP ' + response.status);
  // A deadline can expire after the headers arrive. Reading an aborted
  // body then rejects with AbortError even though the deadline timed out.
  const data = await response.json().catch(error => {
    if (signal.aborted) throw signal.reason;
    if (error?.name === 'TimeoutError') throw error;
    return null;
  });
  if (checkPin && data?.error !== 'server_identity_changed') throw new Error('HTTP 409');
  // Match goOnline's identity check when the server refuses the old pin
  // before returning a membership. The page must leave its offline view.
  if (checkPin && reconnect) throw new Error('identity changed');
  if (data?.ok === false && typeof data.error === 'string') {
    const error = new HostError(data.error);
    error.detail = data.detail;
    if (Number.isFinite(data.retry_after_ms)) error.retryAfterMs = data.retry_after_ms;
    throw error;
  }
  if (!response.ok || !data) throw new Error(response.ok ? 'invalid Noise response' : 'HTTP ' + response.status);
  if (data.ok !== true || data.result == null) throw new Error('invalid Noise response');
  return data.result;
}

// One file's bytes in one plain GET (hosts from 2.0.0): no base64 and no
// round trip per 64 KiB chunk. Called by transport() only, after the gate.
// The host's JSON error becomes a HostError like the request API's; a host
// without the route (an HTML 404 or 405) is HostError 'unsupported', and
// the caller falls back to download_chunk.
// A transfer is given up only when it stalls (FILE_IDLE_MS without a byte),
// never for its length: the host paces files during a call, and a large one
// on a slow link takes minutes.
async function fileTransport(token, command, pin, cancel) {
  const idle = new AbortController();
  let timer = 0;
  const alive = () => {
    clearTimeout(timer);
    timer = setTimeout(() => idle.abort(new DOMException('attachment download stalled', 'TimeoutError')), FILE_IDLE_MS);
  };
  alive();
  try {
    return await fileFetch(token, command, pin, AbortSignal.any([idle.signal, ...(cancel ? [cancel] : [])]), alive);
  } finally {
    clearTimeout(timer);
  }
}

async function fileFetch(token, command, pin, signal, alive) {
  const response = await fetch(
    '/api/v1/attachments/' + encodeURIComponent(command.channel_id) + '/' + encodeURIComponent(command.attachment_id),
    {
      method: 'GET',
      redirect: 'error',
      cache: 'no-store',
      priority: 'low',
      credentials: 'omit',
      headers: { Authorization: 'Bearer ' + token, ...(pin ? { 'X-Noise-Server-Pin': pin } : {}) },
      signal,
    },
  );
  if (response.ok) {
    if (!response.body) return response.blob();
    const parts = [];
    let received = 0;
    const reader = response.body.getReader();
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return new Blob(parts);
      alive();
      received += value.byteLength;
      // Never hold more than the file's size (its digest check follows).
      if (Number.isSafeInteger(command.size_bytes) && received > command.size_bytes) {
        reader.cancel().catch(() => {});
        throw new Error('invalid attachment size');
      }
      parts.push(value);
    }
  }
  let code = null;
  if ((response.headers.get('Content-Type') || '').includes('application/json')) {
    code = await response.json().then((d) => (d?.ok === false && typeof d.error === 'string' ? d.error : null), () => null);
  }
  if (code && response.status !== 409) throw new HostError(code);
  if (!code && [404, 405, 501].includes(response.status)) throw new HostError('unsupported');
  throw new Error('HTTP ' + response.status);
}

// A request that never reached the host (or no Noise host answered it):
// the network, a timeout, a proxy without its upstream.
export function unreachable(err) {
  if (err instanceof HostError) return false;
  return err instanceof TypeError || err?.name === 'TimeoutError' || /^HTTP 50[234]$/.test(err?.message ?? '');
}

function identity(who) {
  if (!/^[0-9a-f]{64}$/i.test(who.server_pin) || !Number.isSafeInteger(who.member_id))
    throw new Error('server did not identify the membership');
  return who.server_pin.toLowerCase() + ':' + who.member_id;
}

const localRows = (store, p) => result(store.index('profile').getAll(p));
// One channel's stored messages, in seq order, by their primary key range
// ([p, c, seq]): never a read of the whole profile (PERF-01).
const channelRange = (p, c) => IDBKeyRange.bound([p, c, -Infinity], [p, c, Infinity]);
const channelRows = (store, p, c) => result(store.getAll(channelRange(p, c)));
// The newest `count` rows of a channel (newest first), by a reverse cursor.
function newestRows(store, p, c, count) {
  return new Promise((resolve, reject) => {
    const rows = [];
    const req = store.openCursor(channelRange(p, c), 'prev');
    req.onerror = () => reject(req.error);
    req.onsuccess = () => {
      const cursor = req.result;
      if (!cursor || rows.length >= count) return resolve(rows);
      rows.push(cursor.value);
      cursor.continue();
    };
  });
}
// Files fetched without being asked for (the backfill, a row on screen):
// images (inline, up to IMAGE_AUTO_BYTES) anywhere, other files only up to
// FILE_AUTO_BYTES and, in the backfill, only in channels this device has
// opened (PERF-04). Anything else downloads when the reader asks for it.
export const IMAGE_AUTO_BYTES = 16 * 1024 * 1024;
export const FILE_AUTO_BYTES = 1024 * 1024;
export function autoFetched(f) {
  const image = INLINE.includes(f?.content_type);
  return image ? !(f.size_bytes > IMAGE_AUTO_BYTES) : !(f?.size_bytes > FILE_AUTO_BYTES);
}
// Rows the backfill looks at per channel: the newest (older files come when
// their rows are on screen).
const BACKFILL_ROWS = 400;
const PAGE_NOTE_MS = 500;
const WHO_REUSE_MS = 10_000;
// A channel opened within this long of its last sync is not synced again.
const VISIT_FRESH_MS = 30_000;
// history()'s row cache: at most this many channels and rows.
const ROW_CACHE_CHANNELS = 4, ROW_CACHE_ROWS = 40_000, ROW_CACHE_MIN = 1000;
// Pages a background (idle) channel sync fetches per idle slot.
const IDLE_PAGES = 8;

export const DELETE_UNDO_MS = 5000;

async function purgeChannel(t, p, c) {
  t.channels.delete([p, c]);
  t.messages.delete(channelRange(p, c));
  for (const item of await localRows(t.outbox, p)) {
    if (item.c !== c) continue;
    if (item.kind === 'delete') {
      t.outbox.delete([p, item.id]);
      continue;
    }
    item.state = 'failed_access';
    t.outbox.put(item);
  }
}

// A session lock gates the profile until a fresh sign-in. A refused pin
// retires only that credential, even if another login shares the profile.
function revokeSession(x, tokenHash, { lock = true } = {}) {
  x.revoked ||= [];
  if (!x.revoked.includes(tokenHash)) {
    x.revoked.push(tokenHash);
    if (lock) x.locked = true;
  }
}

// Installation-wide browser state is separate from the login. Try both
// operations even if the other one fails, including on an offline sign-out.
export async function clearPhoneSubscription(registration, { lock = false } = {}) {
  const reg = registration ?? await globalThis.navigator?.serviceWorker?.getRegistration?.('/client/');
  if (!reg || reg.scope !== new URL('/client/', location.origin).href) return;
  const unsubscribe = async () => {
    const sub = await reg.pushManager?.getSubscription();
    if (sub) await sub.unsubscribe();
  };
  // Another tab can hold the subscription lock during a permission prompt.
  // Closing alerts for the retired login must start immediately.
  const results = await Promise.allSettled([
    (async () => {
      for (const note of await reg.getNotifications?.() ?? []) note.close();
    })(),
    lock && navigator.locks ? navigator.locks.request('noise-phone-push', unsubscribe) : unsubscribe(),
  ]);
  if (results.some(r => r.status === 'rejected')) throw Error('push_cleanup');
}

// The profile and owner change atomically, on both fresh and cached sign-in.
// An old window cannot reinstall its receipt after a slow server request.
async function phoneOwner(t, { p, generation }, session) {
  if (!globalThis.navigator?.serviceWorker) return false;
  const owner = await result(t.settings.get(PHONE));
  if (owner?.session === session && owner.p === p && owner.generation === generation) return false;
  t.settings.put({ p, session, generation, revision: crypto.randomUUID() }, PHONE);
  return !!owner;
}

async function retirePhone() {
  if (!globalThis.navigator?.serviceWorker?.getRegistration) return;
  // The local revocation already committed. Never let a browser waiting for
  // its network or a suspended tab hold up sign-out or account switching.
  let timer;
  try {
    await Promise.race([
      clearPhoneSubscription(null, { lock: true }),
      new Promise(resolve => { timer = setTimeout(resolve, 1500); }),
    ]);
  } catch {} finally { clearTimeout(timer); }
}

// A removed member's profile `x`: every stored channel purged, the outbox
// failed (failed_access), the session revoked and the cached view dropped.
// Returns the channels purged.
async function purgeMember(t, x, tokenHash) {
  const purged = [];
  for (const ch of await localRows(t.channels, x.p)) {
    await purgeChannel(t, x.p, ch.c);
    purged.push(ch.c);
  }
  for (const item of await localRows(t.outbox, x.p)) {
    if (item.kind === 'delete') {
      t.outbox.delete([x.p, item.id]);
      continue;
    }
    item.state = 'failed_access';
    t.outbox.put(item);
  }
  revokeSession(x, tokenHash);
  delete x.view;
  t.profiles.put(x);
  return purged;
}

function cost(m) {
  return m.metadataBytes + m.attachments.reduce((n, f) => n + (f.blob?.size || 0), 0);
}

function newest(a, b) {
  return b.created_at_ms - a.created_at_ms || b.message_id - a.message_id || a.p.localeCompare(b.p);
}

// The order text rows leave the cache in: each channel's (per profile) from
// its old end by seq, the host's order, so what a channel keeps is always
// one run of seqs up to its newest and never has a hole (a clock rollback
// can date a later seq before an earlier one). Across channels the oldest
// channel end goes first.
function evictionOrder(rows) {
  const runs = new Map();
  for (const m of rows) {
    const k = m.p + '\u0000' + m.c;
    if (!runs.has(k)) runs.set(k, []);
    runs.get(k).push(m);
  }
  const heads = [...runs.values()].map((run) => ({ run: run.sort((a, b) => a.seq - b.seq), at: 0 }));
  const order = [];
  while (heads.length) {
    let pick = 0;
    for (let i = 1; i < heads.length; i++) {
      if (newest(heads[i].run[heads[i].at], heads[pick].run[heads[pick].at]) > 0) pick = i;
    }
    const h = heads[pick];
    order.push(h.run[h.at++]);
    if (h.at === h.run.length) heads.splice(pick, 1);
  }
  return order;
}

// The host's word on rows removed outside a sync: expired rows are gone
// there too; evicted ones are still there (a 'synced' detail's fields).
function hostTruth(seqs, why) {
  return why === 'expired'
    ? { host: new Map(seqs.map((seq) => [seq, null])), evicted: new Set(), complete: false, retention: null }
    : { host: new Map(), evicted: new Set(seqs), complete: false, retention: null };
}

// Text rows trim() evicts are pushed to `removed` as { p, c, seq, row:
// null }, rows whose attachment bytes it drops as { p, c, seq, row } (any
// profile on this origin), for the caller to announce once committed.
async function trim(t, maximum, free = 0, removed = null) {
  // Kept payloads always form a newest-first selection across this origin,
  // shared by every membership. Pending originals live in a separate store.
  const rows = (await result(t.messages.getAll())).sort(newest).reverse();
  const total = rows.reduce((n, m) => n + cost(m), 0);
  const target = Math.max(0, Math.min(maximum, total - free));
  let used = total;
  for (const m of rows) {
    let changed = false;
    for (const file of m.attachments) {
      if (used <= target) break;
      if (file.blob) {
        used -= file.blob.size;
        delete file.blob;
        changed = true;
      }
    }
    if (changed) {
      t.messages.put(m);
      removed?.push({ p: m.p, c: m.c, seq: m.seq, row: m });
    }
  }
  for (const m of evictionOrder(rows)) {
    if (used <= target) break;
    used -= m.metadataBytes;
    t.messages.delete([m.p, m.c, m.seq]);
    removed?.push({ p: m.p, c: m.c, seq: m.seq, row: null });
    const ch = await result(t.channels.get([m.p, m.c]));
    if (ch && !ch.textEvicted) t.channels.put({ ...ch, textEvicted: true });
  }
  return used;
}

function bytes64(bytes) {
  let raw = '';
  for (let i = 0; i < bytes.length; i += 8192)
    raw += String.fromCharCode(...bytes.subarray(i, i + 8192));
  return btoa(raw);
}

const INLINE = ['image/png', 'image/jpeg', 'image/webp', 'image/gif', 'image/avif'];
// An image's pixel size, or null when it does not decode here.
async function imageSize(blob) {
  try {
    if (typeof createImageBitmap !== 'function') return null;
    const bitmap = await createImageBitmap(blob);
    const size = { width: bitmap.width, height: bitmap.height };
    bitmap.close?.();
    return size.width > 0 && size.height > 0 && size.width <= 65535 && size.height <= 65535 ? size : null;
  } catch {
    return null;
  }
}

async function hexDigest(blob) {
  const bytes = new Uint8Array(await crypto.subtle.digest('SHA-256', await blob.arrayBuffer()));
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

// A host row as stored: its expiry in this device's clock (`offset`: the
// device's time less the host's when its page came), keeping the bytes a
// cached copy (`cached`) holds of the same files.
function storedRow(p, c, row, offset, cached, summaryChange) {
  const m = {
    ...row,
    p,
    c,
    expires: row.expires_at_ms == null ? null : offset + row.expires_at_ms,
    metadataBytes: new TextEncoder().encode(JSON.stringify(row)).length,
  };
  if (Number.isSafeInteger(summaryChange)) {
    m.summaryChange = summaryChange;
    if (cached?.summaryChange > summaryChange) {
      m.summaryChange = cached.summaryChange;
      if (cached.thread) m.thread = cached.thread;
      else delete m.thread;
    }
  }
  for (const file of m.attachments) {
    const old = cached?.attachments.find(
      (a) => a.attachment_id === file.attachment_id && a.sha256 === file.sha256,
    );
    if (old?.blob) file.blob = old.blob;
  }
  return m;
}

export class NoiseOffline extends EventTarget {
  static async open(token, { autoSync = true, serverPin } = {}) {
    const client = await navigator.locks.request('noise-offline-v1', async () => {
      let who;
      try {
        who = await transport(null, token, 'account', { op: 'whoami' }, serverPin);
      } catch (err) {
        if (err instanceof HostError && ['unauthenticated', 'member_removed'].includes(err.message)) {
          const restored = await NoiseOffline.refusedAtStart(token, serverPin, err.message);
          if (restored) return restored;
        }
        // The host could not be reached (rc.3 FUNC-01): not a refusal. A
        // session this device has opened before reopens from what it keeps.
        if (unreachable(err)) {
          const cached = await NoiseOffline.openCached(token, serverPin);
          if (cached) return cached;
        }
        throw err;
      }
      const tokenHash = await hexDigest(new Blob([token]));
      const client = new NoiseOffline(await database(), identity(who), token);
      // Known before activation, so a sibling's lock of another session
      // (its tag) is told apart from one of this session.
      client.tokenHash = tokenHash;
      client.who = { reply: who, at: now(), epoch: client.epoch };
      try {
        await client.activate(token, who);
        return client;
      } catch (err) {
        client.close();
        throw err;
      }
    });
    try {
      await client.sweep();
      // Rows another tab stored while this page was hidden are scanned too.
      client.onResume = () => {
        client
          .sweep({ force: true })
          .catch((error) => client.dispatchEvent(new CustomEvent('syncerror', { detail: error })));
        client.scheduleDeletes();
      };
      document.addEventListener('visibilitychange', client.onResume);
      window.addEventListener('pageshow', client.onResume);
      // A client restored locked starts this on its sign-in (signIn()).
      client.autoSync = autoSync;
      // Reopened offline, it starts once the host answers (goOnline()).
      if (autoSync && !client.view && !client.offlineView) client.startRefresh();
      client.scheduleDeletes();
      return client;
    } catch (err) {
      client.close();
      throw err;
    }
  }

  // A session the host refuses at startup (a reload), before any client
  // knows its profile: the profile it opened (activate() records the
  // sessions of the profile's current generation) is found by its hash. A
  // removal purges it as a running client would (and tells its other
  // tabs). A refused session reopens it locked: a client drawing its
  // cached view (restoredReply), with private history and the outbox gated
  // and the lock stored. Null when nothing is to be restored.
  static async refusedAtStart(token, pin, why) {
    const tokenHash = await hexDigest(new Blob([token]));
    const db = await database();
    let locked = null;
    try {
      const removed = await transaction(db, stores, 'readwrite', async (t) => {
        const hit = [];
        for (const x of await result(t.profiles.getAll())) {
          if (!x.sessions?.includes(tokenHash) || (pin && !x.p.startsWith(pin.toLowerCase() + ':'))) continue;
          if (why === 'server_identity_changed') {
            revokeSession(x, tokenHash, { lock: false });
            x.sessions = x.sessions.filter(h => h !== tokenHash);
            t.profiles.put(x);
          } else if (why === 'member_removed') {
            await purgeMember(t, x, tokenHash);
            hit.push(x.p);
          } else if (!locked && x.view?.who && x.view?.list) {
            revokeSession(x, tokenHash);
            t.profiles.put(x);
            locked = x;
          }
        }
        return hit;
      });
      const events = new BroadcastChannel('noise-offline-v1');
      for (const p of removed) events.postMessage({ p, removed: true });
      if (locked) events.postMessage({ p: locked.p, locked: true, session: tokenHash });
      events.close();
    } catch (err) {
      db.close();
      throw err;
    }
    if (!locked) {
      db.close();
      return null;
    }
    const client = new NoiseOffline(db, locked.p, token);
    Object.assign(client, { generation: locked.generation, tokenHash, view: locked.view });
    client.applyLock(client.session(), { from: 'restore' });
    return client;
  }

  // A session that could not reach the host at startup (rc.3 FUNC-01): the
  // profile it opened before (its hash among the profile's sessions, not
  // locked or revoked), reopened offline from its cached view (whoami, the
  // channel list, members, public read states) and its stored history.
  // Every other request fails as the network did; goOnline() ends it. Null
  // when this device has nothing for the session. Until then private
  // channels read as locked (history, lookups, file bytes): a device kept
  // offline after its session was ended elsewhere shows no private history
  // across a reload; public channels and the outbox stay readable.
  static async openCached(token, pin) {
    const tokenHash = await hexDigest(new Blob([token]));
    const db = await database();
    try {
      let retire = false;
      const x = await transaction(db, ['profiles', 'settings'], 'readwrite', async (t) => {
        for (const x of await result(t.profiles.getAll())) {
          if (!x.sessions?.includes(tokenHash) || x.locked || x.revoked?.includes(tokenHash)) continue;
          if (pin && !x.p.startsWith(pin.toLowerCase() + ':')) continue;
          if (x.view?.who && x.view?.list) {
            retire = await phoneOwner(t, x, tokenHash);
            return x;
          }
        }
        return null;
      });
      if (!x) {
        db.close();
        return null;
      }
      if (retire) await retirePhone();
      const client = new NoiseOffline(db, x.p, token);
      Object.assign(client, { generation: x.generation, tokenHash, offlineView: x.view });
      return client;
    } catch (err) {
      db.close();
      throw err;
    }
  }
  offlineReply(area, cmd) {
    const v = this.offlineView;
    const key = area === 'account' && { whoami: 'who', list_channels: 'list', list_members: 'members' }[cmd?.op];
    if (key && v[key]) return structuredClone(v[key]);
    if (area === 'history' && cmd?.op === 'read_state') {
      const read = structuredClone(v.read || []);
      return { read: Array.isArray(cmd.channel_ids) ? read.filter((r) => cmd.channel_ids.includes(r.channel_id)) : read };
    }
    throw new TypeError('Failed to fetch');
  }
  // Reached the host again: once this offline client is an online one (the
  // session checked and recorded as at a start, in the serial queue as
  // there), the host's whoami (true when it was online already). A refusal
  // of the session is thrown as the host said it (the page classifies it).
  async goOnline() {
    if (!this.offlineView) return true;
    const who = await transport(this, this.token, 'account', { op: 'whoami' }, this.pin, { cancel: this.cancel.signal });
    if (identity(who) !== this.p) throw new Error('identity changed');
    await this.serial(() => this.activate(this.token, who));
    if (this.closed) return true;
    this.offlineView = null;
    this.who = { reply: who, at: now(), epoch: this.epoch };
    // Private channels read again: what was read while they were locked
    // is read anew.
    this.rowCache.clear();
    if (this.autoSync) this.startRefresh();
    this.scheduleDeletes();
    return structuredClone(who);
  }

  // Background sync: when back online, every 30 s, and now.
  startRefresh() {
    if (this.refresh || this.closed) return;
    this.refresh = (event) => {
      if (event?.type === 'online') this.deleteRetryAt = 0;
      if (!navigator.onLine || this.refreshing || this.closed) return;
      this.refreshing = this.sync()
        .catch((error) => {
          this.dispatchEvent(new CustomEvent('syncerror', { detail: error }));
        })
        .finally(() => {
          this.refreshing = null;
        });
    };
    window.addEventListener('online', this.refresh);
    this.poll = setInterval(this.refresh, 30_000);
    this.refresh();
  }

  // A request made before any client exists (a password sign-in): the same
  // transport, with no session lock to apply.
  static request(area, command, { token, pin } = {}) {
    return transport(null, token, area, command, pin);
  }

  // A client restored locked (refusedAtStart) answers whoami, the channel
  // list, the member directory and public channels' read states from its
  // cached view, and nothing else (presence is unavailable, not refused, so
  // the sidebar still draws).
  restoredReply(area, cmd) {
    const key = area === 'account' && { whoami: 'who', list_channels: 'list', list_members: 'members' }[cmd?.op];
    if (key && this.view[key]) return structuredClone(this.view[key]);
    if (area === 'history' && cmd?.op === 'read_state' && !cmd.channel_ids) return { read: structuredClone(this.view.read || []) };
    if (area === 'presence') throw new Error('presence unavailable while locked');
    throw new HostError('unauthenticated');
  }

  // The names a locked reload draws with (refusedAtStart): the last
  // whoami, channel list, member directory and read states, kept on the
  // profile while it is unlocked. Written only when changed.
  remember(key, value) {
    if (this.closed || this.view || this.lockedNow) return;
    const json = JSON.stringify(value);
    if ((this.remembered ||= new Map()).get(key) === json) return;
    this.remembered.set(key, json);
    this.write(async (t) => {
      const x = await this.profile(t);
      if (x.locked) return;
      x.view = { ...x.view, [key]: value };
      t.profiles.put(x);
    }).catch(() => {});
  }

  constructor(db, p, token) {
    super();
    // The request epoch (see session()): its number, its abort signal,
    // its work in flight, and its classification probes by session hash.
    this.epoch = 0;
    this.cancel = new AbortController();
    this.inflight = new Set();
    this.probes = new Map();
    this.db = db;
    this.p = p;
    this.pin = p.split(':')[0];
    this.token = token;
    this.events = new BroadcastChannel('noise-offline-v1');
    // Writes here and notes from other tabs, counted (history's row cache).
    this.writes = 0;
    this.rowCache = new Map();
    // A profile's other clients post its id after a change, or
    // { p, signedOut } / { p, locked, session } / { p, removed } once a
    // sign-out has committed, or when a session lock or the member's removal
    // happens: those act at once, before anything reads storage. A lock is
    // tagged with the hash of the session it refused; a client on another
    // session (a fresh one after a sign-in) ignores it.
    this.events.onmessage = (e) => {
      const from = typeof e.data === 'string' ? e.data : e.data?.p;
      // Any profile's write on this origin counts against the cache budget.
      this.spent = null;
      if (from !== this.p || this.closed) return;
      this.moved({ remote: true });
      if (e.data?.removed) {
        this.lockedNow = this.removedNow = true;
        this.dispatchEvent(new Event('removed'));
        return;
      }
      if (e.data?.signedOut) {
        this.dispatchEvent(new CustomEvent('signedout', { detail: { local: false } }));
        return;
      }
      if (e.data?.locked) {
        // Tagged with the session refused: a lock of another session (an
        // older one) does not apply here.
        if (e.data.session && this.tokenHash && e.data.session !== this.tokenHash) return;
        this.applyLock({ ...this.session(), hash: this.tokenHash }, { from: 'tab' });
      }
      this.dispatchEvent(new Event('change'));
      this.scheduleDeletes();
      // Another tab may have signed this profile out (or recovered it, which
      // also ends this tab's session): say so at once.
      this.read((t) => this.profile(t)).catch((err) => {
        if (err.message === 'signed out' && !this.closed) this.dispatchEvent(new CustomEvent('signedout', { detail: { local: false } }));
      });
    };
    // Other clients sharing the database (other tabs) say which rows of this
    // profile each committed write stored or removed (a sync page, an
    // expiry, an eviction: ids only), which channels they purged or locked,
    // and which outbox items they discarded; this client reads the rows back
    // from storage, tears the channels down and drops the items.
    this.rows = new BroadcastChannel('noise-rows-v1:' + p);
    this.rows.onmessage = (e) => {
      if (this.closed || (e.data?.p != null && e.data.p !== this.p)) return;
      this.moved({ remote: true });
      if (e.data?.invalidate != null && e.data.reason === 'lease') this.markStale(e.data.invalidate);
      if (e.data?.invalidate != null)
        this.dispatchEvent(new CustomEvent('invalidate', { detail: { channel: e.data.invalidate, reason: e.data.reason, remote: true } }));
      else if (e.data?.discarded != null)
        this.dispatchEvent(new CustomEvent('discarded', { detail: { id: e.data.discarded, remote: true } }));
      else if (e.data?.deleteFailed != null)
        this.dispatchEvent(new CustomEvent('deletefailed', { detail: { ...e.data.deleteFailed, remote: true } }));
      else if (e.data?.deleteSent != null)
        this.dispatchEvent(new CustomEvent('deletesent', { detail: { ...e.data.deleteSent, remote: true } }));
      else if (e.data?.deleteUndone != null)
        this.dispatchEvent(new CustomEvent('deleteundone', { detail: { id: e.data.deleteUndone, remote: true } }));
      else this.remoteSynced(e.data?.channel, e.data?.seqs, e.data).catch(() => {});
    };
    this.timer = null;
    this.deleteTimer = null;
  }

  serial(fn) {
    return navigator.locks.request('noise-offline-v1', fn);
  }
  // Every write moves `writes` on, as it starts and once it has ended: a
  // channel's rows kept by history() are used only while it has not moved,
  // so they go at once (not pinned in memory until another channel pushes
  // them out: private rows and file bytes among them). Another tab's write
  // (`remote`) also makes the cache budget's running estimate unknown: its
  // bytes are not in it.
  moved({ remote = false } = {}) {
    this.writes++;
    this.rowCache.clear();
    if (remote) this.spent = null;
  }
  write(fn) {
    this.moved();
    return transaction(this.db, stores, 'readwrite', fn).finally(() => this.moved());
  }
  read(fn) {
    return transaction(this.db, stores, 'readonly', fn);
  }
  // The cache budget after a write that added about `added` bytes: the
  // whole origin's rows are read and trimmed (trim()) only when the running
  // estimate of what they take is unknown, more than a minute old, or would
  // pass the limit; otherwise the estimate grows by `added` (PERF-01: no
  // full read per sync page). The estimate never counts low (what goes is
  // not taken off, a replaced row counts twice), so within it the cache is
  // within the limit. Another tab's write makes it unknown (moved()), as
  // does a QuotaExceededError's trim.
  async budget(t, maximum, removed, added = 0) {
    const spent = this.spent;
    if (spent && now() - spent.at < 60_000 && spent.bytes + added <= maximum) {
      spent.bytes += added;
      return spent.bytes;
    }
    const used = await trim(t, maximum, 0, removed);
    this.spent = { bytes: used, at: now() };
    return used;
  }
  // What this origin's rows take (cost()), from the running estimate when
  // it is fresh, else counted.
  async logicalBytes(t) {
    const spent = this.spent;
    if (spent && now() - spent.at < 60_000) return spent.bytes;
    const bytes = (await result(t.messages.getAll())).reduce((n, m) => n + cost(m), 0);
    this.spent = { bytes, at: now() };
    return bytes;
  }
  // A channel's oldest rows while `keep(row)` holds (seq order). Used for
  // rows past the retention period, which assumes the host's timestamps
  // rise with seq; a row a host clock rollback dated earlier than the rows
  // before it is still removed by the sweep, at the expiry stored with it.
  oldestWhile(t, c, keep) {
    return new Promise((resolve, reject) => {
      const rows = [];
      const req = t.messages.openCursor(channelRange(this.p, c));
      req.onerror = () => reject(req.error);
      req.onsuccess = () => {
        const cursor = req.result;
        if (!cursor || !keep(cursor.value)) return resolve(rows);
        rows.push(cursor.value);
        cursor.continue();
      };
    });
  }
  // A row stored with an expiry: the sweep runs by then.
  expiresBy(at) {
    if (!this.swept || !(at < this.swept.next)) return;
    this.swept.next = at;
    this.sweepAt(at);
  }
  sweepAt(next) {
    clearTimeout(this.timer);
    this.timer = null;
    if (this.closed || !Number.isFinite(next)) return;
    this.timer = setTimeout(
      () => {
        this.sweep({ force: true }).catch((error) =>
          this.dispatchEvent(new CustomEvent('syncerror', { detail: error })),
        );
      },
      Math.min(2_147_000_000, Math.max(1, Math.ceil(next - now()))),
    );
  }
  // Channels whose stored content was purged or whose access lapsed: an
  // 'invalidate' here and in the profile's other tabs (detail: channel and
  // reason: 'access', 'removed', 'gone' or 'lease').
  invalidated(channels, reason) {
    if (this.closed) return;
    for (const c of channels) {
      // A lapsed lease is renewed by the channel's next sync (its
      // permission check): the next refresh syncs it (rc.3, sync `first`).
      if (reason === 'lease') this.markStale(c);
      this.rows.postMessage({ p: this.p, invalidate: c, reason });
      this.dispatchEvent(new CustomEvent('invalidate', { detail: { channel: c, reason } }));
    }
  }
  // Stored rows a committed write changed outside a channel sync: removed
  // (expired by the sweep, evicted by the cache budget; `row` null) or
  // stripped of attachment bytes (`row`: as stored now), as { p, c, seq,
  // row } of any profile on this origin. This client's own rows come as a
  // 'synced' with `removed` set; every profile's other clients get the ids
  // on its rows channel and read them back. `why`: 'expired' (the host's
  // retention: gone there too, in the detail's `host` as null; the note
  // names them `expired` and the detail's `reason` is 'expired', WP6) or
  // 'evicted' (this device's cache budget: still on the host, `evicted`).
  announceRows(rows, why = 'evicted') {
    if (this.closed || !rows.length) return;
    const groups = new Map();
    for (const { p, c, seq, row = null } of rows) {
      const k = JSON.stringify([p, c]);
      if (!groups.has(k)) groups.set(k, { p, c, changed: new Map() });
      const g = groups.get(k).changed;
      // A row stripped then removed in the same write is removed.
      if (!g.has(seq) || row === null) g.set(seq, row);
    }
    for (const { p, c, changed } of groups.values()) {
      const seqs = [...changed.keys()];
      const note = { p, channel: c, seqs, removed: true, why, ...(why === 'expired' ? { expired: seqs } : {}) };
      if (p === this.p) {
        this.rows.postMessage(note);
        // `reason`: 'expired' from the sweep (eviction gives none).
        const reason = why === 'expired' ? 'expired' : null;
        this.dispatchEvent(new CustomEvent('synced', { detail: { channel: c, changed, removed: true, why, reason, ...hostTruth(seqs, why) } }));
      } else {
        const other = new BroadcastChannel('noise-rows-v1:' + p);
        other.postMessage(note);
        other.close();
      }
    }
  }
  // Channels this membership may no longer read, said by the host itself
  // (a channel list without them, a definitive refusal): torn down here and
  // in other tabs first (they draw them as locked from then on), then their
  // stored history is purged. Neither waits for the serial queue or the
  // next sync.
  async revoke(channels, reason) {
    if (this.closed || !channels.length) return [];
    this.invalidated(channels, reason);
    await this.write(async (t) => {
      for (const c of channels) await purgeChannel(t, this.p, c);
    });
    this.changed();
    return channels;
  }
  // Channel lists are numbered as they are sent (this page's and this
  // client's own): a reply older than one already applied is stale
  // (`fresh` false) and decides nothing, so a denial released late cannot
  // undo the access a newer list confirmed.
  async listChannels() {
    const n = (this.listsSent = (this.listsSent ?? 0) + 1);
    const at = this.nextRead();
    const reply = await this.host('account', { op: 'list_channels' }, { at });
    if (!Array.isArray(reply?.channels)) throw new Error('invalid channel discovery');
    for (const c of NoiseOffline.channelKinds(reply).keys()) this.accessSeen(c, at);
    const fresh = n > (this.listApplied ?? 0);
    if (fresh) {
      this.listApplied = n;
      this.listLatest = reply;
      this.remember('list', { ...reply, read_state: this.publicReadStates(reply.read_state, reply) });
    }
    return { reply, fresh, n };
  }
  // Read states a locked reload may show: public channels' only, never a
  // private channel's or a DM's (decision 11), as of the latest list.
  publicReadStates(states, list = this.listLatest) {
    if (!Array.isArray(states) || !Array.isArray(list?.channels)) return [];
    const open = new Set(list.channels.filter((c) => c.accessible && !c.private).map((c) => c.channel_id));
    for (const d of Array.isArray(list.dms) ? list.dms : []) open.delete(d.channel_id);
    // A timed mute keeps its end on this device's clock (`mutedUntil`), not
    // the time left when the host sent it: a reload later ends it in time.
    return states
      .filter((s) => open.has(s?.channel_id))
      .map((s) => Number.isSafeInteger(s.mutedUntil) || !s.muted || !Number.isSafeInteger(s.mute_left_ms) ? s : { ...s, mutedUntil: Date.now() + s.mute_left_ms });
  }
  rememberRead(states) {
    this.remember('read', this.publicReadStates(states));
  }
  // Reads are numbered as they are sent (channel lists, permission checks
  // and every other request), so a read refusal is weighed against the
  // reads that confirmed the channel's access: one sent before a list
  // including the channel, or a successful check of it, arrives stale and
  // purges nothing.
  nextRead() {
    return (this.reads = (this.reads ?? 0) + 1);
  }
  // Read `at` confirmed access to channel `c`. A permission check
  // (`checked`) newer than any denial applied says so ('access'), so a
  // page that drew the channel as revoked draws it again.
  accessSeen(c, at, checked = false) {
    this.accessAt ||= new Map();
    if ((this.accessAt.get(c) ?? 0) < at) this.accessAt.set(c, at);
    if (checked && !this.closed && (this.deniedAt?.get(c) ?? 0) < at)
      this.dispatchEvent(new CustomEvent('access', { detail: { channel: c } }));
  }
  // The channels a list_channels reply says this membership may read (text
  // and voice it can access, and DMs) with their kinds.
  static channelKinds(reply) {
    const kinds = new Map();
    for (const c of reply.channels) {
      if (c.accessible && (c.kind === 'text' || c.kind === 'voice')) kinds.set(c.channel_id, c.kind);
    }
    if (Array.isArray(reply.dms)) for (const d of reply.dms) kinds.set(d.channel_id, 'text');
    return kinds;
  }
  // Applies list `n` (from listChannels): remembers the kinds, and revokes
  // stored channels outside it at once, unless a newer list has been
  // applied meanwhile.
  async applyChannelList(reply, n) {
    const kinds = NoiseOffline.channelKinds(reply);
    this.channelKinds = kinds;
    const active = new Set(kinds.keys());
    if (this.closed) return active;
    const stored = await this.read(async (t) => (await localRows(t.channels, this.p)).map((ch) => ch.c));
    if (n !== this.listApplied) return active;
    await this.revoke(stored.filter((c) => !active.has(c)), 'gone');
    return active;
  }
  // Sessions and request epochs. Every host request (host()) and every
  // classification probe belongs to the request epoch it was made in
  // (`session`: token, hash, epoch, and the epoch's abort signal). signIn()
  // quiesces first: it starts a new epoch, aborts every request and probe
  // of the old one and waits until they have settled (track()), so no
  // old-epoch refusal is left to race with the activation. A reply or a
  // refusal of an older epoch is discarded and changes nothing, except a
  // removal, which always applies (it is the member's, whatever the
  // session). A host() call made while signIn() runs waits for it, and is
  // then made with the new session, or refused by the gate if the sign-in
  // failed.
  session() {
    return { token: this.token, hash: this.tokenHash, epoch: this.epoch, signal: this.cancel.signal };
  }
  track(work) {
    this.inflight.add(work);
    const done = () => this.inflight.delete(work);
    work.then(done, done);
    return work;
  }

  // The host refused this session (`why`: unauthenticated or
  // member_removed), on any request. This page gates its content at once
  // ('gated': private history, the outbox and overlays go; no banner yet).
  // Then the refusal is classified: unauthenticated is also what a member
  // removed while a request ran gets, so it is probed with whoami, which
  // says member_removed for a removed member. At most one probe runs per
  // session and epoch (`probes`, by session hash), shared by every refusal
  // of that session. Only then: a session lock (applyLock()) or the
  // removal (removed()). `session` is the one the refused request was made
  // with; a refusal of an older epoch is discarded (a removal still
  // applies). `null`: nothing of this instance was refused (a new token
  // signIn() rejected).
  refusedSession(why, session = this.session()) {
    return this.track(this.classifyRefusal(why, session));
  }
  async classifyRefusal(why, session) {
    if (!session || this.closed || this.removedNow) return;
    if (why === 'member_removed') return this.removed(session);
    if (session.epoch !== this.epoch || this.lockKnown) return;
    if (!this.lockedNow) {
      // The gated state: refused, not yet classified. Only here, and only
      // signIn() clears it.
      this.lockedNow = this.lockPending = true;
      this.rowCache.clear();
      this.dispatchEvent(new Event('gated'));
    }
    let probe = this.probes.get(session.hash);
    if (!probe) this.probes.set(session.hash, (probe = this.classify(session)));
    const answer = await probe;
    if (this.closed || this.removedNow) return;
    if (answer === 'member_removed') return this.removed(session);
    if (answer === 'unauthenticated') await this.applyLock(session);
  }
  // The classification probe: one whoami with the refused session's token,
  // past the gate only as this epoch's probe of the current session
  // (transport's `probe`), asked again while the host is busy (server_busy
  // says nothing about the session). member_removed is a removal; another
  // answer, or none, a lock; 'aborted' once its epoch has ended (nothing).
  async classify(session) {
    for (let attempt = 1; ; attempt++) {
      try {
        await transport(this, session.token, 'account', { op: 'whoami' }, this.pin, { cancel: session.signal, probe: session });
        return session.epoch === this.epoch ? 'unauthenticated' : 'aborted';
      } catch (err) {
        if (session.epoch !== this.epoch || session.signal.aborted || this.closed) {
          return err instanceof HostError && err.message === 'member_removed' ? err.message : 'aborted';
        }
        if (err instanceof HostError && err.message === 'member_removed') return err.message;
        if (!(err instanceof HostError && err.message === 'server_busy') || attempt >= 5) return 'unauthenticated';
        await new Promise((r) => setTimeout(r, 100 * 2 ** attempt * (0.75 + Math.random() / 2)));
      }
    }
  }
  // The one way into the classified lock: lockedNow, lockKnown and
  // lockPending are set together, here, before anything is announced, so
  // 'locked' never fires while the gate is open. Nothing else sets
  // lockKnown, emits 'locked', posts a lock or stores one. `from`: 'here'
  // (this instance classified a refusal: the lock is posted to the
  // profile's other tabs, tagged with the session, emitted, and stored),
  // 'tab' (another tab posted it: emitted), 'restore' (a locked restore
  // that refusedAtStart() has already stored and posted). Only a lock of
  // the current epoch's session applies; signIn() alone clears it.
  applyLock(session, { from = 'here' } = {}) {
    if (this.closed || this.removedNow || session.epoch !== this.epoch || session.hash !== this.tokenHash) return;
    // Rows read while unlocked (private ones among them) leave memory now.
    this.rowCache.clear();
    const known = this.lockKnown;
    this.lockedNow = this.lockKnown = true;
    this.lockPending = false;
    if (known || from === 'restore') return;
    if (from === 'here') this.events.postMessage({ p: this.p, locked: true, session: session.hash });
    this.dispatchEvent(new Event('locked'));
    if (from !== 'here') return;
    return this.write(async (t) => {
      const x = await this.profile(t);
      revokeSession(x, session.hash);
      t.profiles.put(x);
    }).then(() => this.changed());
  }
  // The host said this member was removed: the page leaves at once
  // ('removed': the sign-in screen, which closes this client) and the
  // profile's other tabs are told now; the purge runs apart from that, in a
  // transaction begun first, which the closing database waits for, so busy
  // storage holds back neither the teardown nor the purge. A removal is
  // the member's, whichever session or epoch heard of it.
  async removed(session = this.session()) {
    this.lockedNow = this.removedNow = true;
    this.lockPending = false;
    this.rowCache.clear();
    const purge = this.write(async (t) => {
      const x = await result(t.profiles.get(this.p));
      return x ? purgeMember(t, x, session.hash) : [];
    });
    this.events.postMessage({ p: this.p, removed: true });
    this.dispatchEvent(new Event('removed'));
    const purged = await purge.catch(() => []);
    this.invalidated(purged, 'removed');
    this.changed();
  }
  changed() {
    if (this.closed) return;
    this.events.postMessage(this.p);
    this.dispatchEvent(new Event('change'));
  }
  async profile(t) {
    const x = await result(t.profiles.get(this.p));
    if (!x || x.generation !== this.generation) throw new Error('signed out');
    return x;
  }

  async activate(token = this.token, who = null) {
    const p = this.p;
    const tokenHash = await hexDigest(new Blob([token]));
    let retire = false;
    const generation = await this.write(async (t) => {
      const x = (await result(t.profiles.get(p))) || { p, generation: crypto.randomUUID() };
      if (x.revoked?.includes(tokenHash)) throw new Error('session revoked');
      if (x.locked) {
        // Other tabs still hold their pre-recovery sessions. They must
        // authenticate again before accessing this resumed device profile.
        x.generation = crypto.randomUUID();
        x.locked = false;
        x.sessions = [];
        for (const item of await localRows(t.outbox, p)) {
          if (item.kind === 'delete') continue;
          if (item.state === 'pending') {
            item.state = 'review';
            t.outbox.put(item);
          }
        }
      }
      // The sessions of this generation (the last few), by hash, so a
      // refusal at startup finds its profile (refusedAtStart).
      x.sessions = [...(x.sessions || []).filter((h) => h !== tokenHash), tokenHash].slice(-16);
      if (who) x.view = { ...x.view, who };
      retire = await phoneOwner(t, x, tokenHash);
      t.profiles.put(x);
      return x.generation;
    });
    this.generation = generation;
    this.tokenHash = tokenHash;
    this.token = token;
    if (retire) await retirePhone();
  }

  clearPhoneSubscription(registration) {
    return clearPhoneSubscription(registration);
  }

  // The worker checks these same profile fields at display and tap. Only an
  // active owner can alter the binding. A new login never adopts an old one.
  phonePushRecord(update, revision) {
    return transaction(this.db, ['settings', 'profiles'], update === undefined ? 'readonly' : 'readwrite', async t => {
      const profile = await this.profile(t);
      const owner = await result(t.settings.get(PHONE)) ?? {
        p: this.p, generation: this.generation, session: this.tokenHash, revision: null,
      };
      if (profile.locked || !profile.sessions?.includes(this.tokenHash) || profile.revoked?.includes(this.tokenHash)
        || owner.session !== this.tokenHash || owner.p !== this.p || owner.generation !== this.generation) {
        throw Error('push_session_ended');
      }
      if (update !== undefined) {
        if (revision !== undefined && owner.revision !== revision) throw Error('push_changed');
        // A sound claim shares the worker's transaction, not the subscription revision.
        if (update?.cue) {
          const cues = update.cue(owner.cues ?? []);
          if (cues) t.settings.put({ ...owner, cues }, PHONE);
          return;
        }
        owner.revision = crypto.randomUUID();
        if (update) {
          owner.binding = update.binding;
          owner.fingerprint = update.fingerprint;
        } else {
          delete owner.binding;
          delete owner.fingerprint;
          delete owner.cues;
        }
        t.settings.put(owner, PHONE);
      }
      return { revision: owner.revision, binding: owner.binding, fingerprint: owner.fingerprint };
    });
  }

  // Reuse after a recovery prompt. Different accounts open their own instance.
  // It quiesces first (a new request epoch: the old one's requests and
  // probes aborted and settled), then validates the token: a locked
  // instance lets through only that one whoami with a new, different token
  // (transport's `signIn`). A refused or invalid token, or another
  // identity, leaves the instance as it was (locked: a refusal still being
  // classified is classified again in the new epoch) and sends nothing
  // else. Signed in, it leaves locked mode entirely: the in-memory lock,
  // the probes, and a locked restore's cached view (refusedAtStart), so
  // requests go to the host again and background sync starts as open()
  // would.
  async signIn(token) {
    return this.serial(async () => {
      const run = this.signInNow(token);
      this.signingIn = run;
      try {
        return await run;
      } finally {
        if (this.signingIn === run) this.signingIn = null;
      }
    });
  }
  async signInNow(token) {
    this.epoch++;
    this.cancel.abort(new DOMException('superseded by a sign-in', 'AbortError'));
    this.cancel = new AbortController();
    this.probes = new Map();
    await Promise.allSettled([...this.inflight]);
    let who;
    try {
      try {
        who = await transport(this, token, 'account', { op: 'whoami' }, this.pin, { cancel: this.cancel.signal, signIn: true });
      } catch (err) {
        // A refusal of the new token, not of this instance's session.
        if (err instanceof HostError) err.session = null;
        throw err;
      }
      if (identity(who) !== this.p) throw new Error('identity changed');
      await this.activate(token, who);
    } catch (err) {
      // The old session stays; a refusal of it that was being classified
      // (its probe aborted with the old epoch) is classified again.
      if (this.lockPending && !this.lockKnown && !this.removedNow) this.refusedSession('unauthenticated').catch(() => {});
      throw err;
    }
    if (this.removedNow) return;
    this.lockedNow = this.lockKnown = this.lockPending = false;
    const restored = !!this.view;
    this.view = null;
    this.remembered?.clear();
    if (restored && this.autoSync) this.startRefresh();
    this.changed();
    this.scheduleDeletes();
  }

  leaveWorkspace(clientId) {
    return transport(this, this.token, 'account', { op: 'leave_workspace', client_id: clientId }, this.pin, { keepalive: true });
  }

  // `purge: false` for a probe whose refusal is not the final word (a
  // permission check that guesses the channel's kind).
  async host(area, cmd, opts = {}) {
    while (this.signingIn) await this.signingIn.catch(() => {});
    return this.track(this.hostNow(area, cmd, this.session(), opts));
  }
  // `signal` (optional) cancels this one request, as far as the transport.
  async hostNow(area, cmd, session, { purge = true, at = this.nextRead(), signal = null } = {}) {
    try {
      if (this.view) return this.restoredReply(area, cmd);
      if (this.offlineView) return this.offlineReply(area, cmd);
      const reply = await this.rpcRetrying(area, cmd, session, signal);
      // A reply of an older epoch changes nothing.
      if (session.epoch !== this.epoch) throw new DOMException('superseded by a sign-in', 'AbortError');
      if (area === 'account' && cmd?.op === 'list_members') this.remember('members', reply);
      if (area === 'account' && cmd?.op === 'whoami') this.who = { reply, at: now(), epoch: session.epoch };
      return reply;
    } catch (err) {
      // A removal is not a lock: it ends in the sign-in screen, never the
      // locked state. The refused session (err.session) goes with the error.
      if (err instanceof HostError && ['unauthenticated', 'member_removed'].includes(err.message)) {
        err.session ??= session;
        await this.refusedSession(err.message, err.session);
      }
      if (session.epoch !== this.epoch) throw err;
      // A definitive refusal to read a channel: the same teardown as a
      // channel list without it, unless a read sent after this one
      // confirmed access (accessSeen). Network errors, timeouts,
      // server_busy and rate limits are not HostError refusals of this kind
      // and leave everything as it is.
      const refused = purge ? refusedChannel(area, cmd, err) : null;
      if (refused && !((this.accessAt?.get(refused.channel) ?? 0) > at)) {
        (this.deniedAt ||= new Map()).set(refused.channel, at);
        await this.revoke([refused.channel], refused.why);
      }
      throw err;
    }
  }

  // Operations safe to repeat (BUSY_RETRY_OPS) are retried briefly when the
  // host's request slots are full (server_busy), so a burst of other
  // members' requests does not fail this device's sync, receipt checks,
  // retries or a member's edit, delete or /nick. Every attempt
  // is made with `session` (its token, and its epoch's abort signal).
  async rpcRetrying(area, cmd, session = this.session(), signal = null) {
    const idempotent = BUSY_RETRY_OPS.has(cmd?.op);
    const cancel = signal ? AbortSignal.any([session.signal, signal]) : session.signal;
    for (let attempt = 1; ; attempt++) {
      try {
        // Each attempt passes the gate (transport) right before it is sent.
        return await transport(this, session.token, area, cmd, this.pin, { cancel });
      } catch (err) {
        if (!idempotent || !(err instanceof HostError) || err.message !== 'server_busy' || attempt >= 5) throw err;
        await new Promise((r) => setTimeout(r, 100 * 2 ** attempt * (0.75 + Math.random() / 2)));
        cancel.throwIfAborted();
      }
    }
  }

  // The in-memory lock's error: 'session refused' while a refusal is
  // classified, 'sign in again' after (or null when unlocked). transport()
  // enforces it on every request; the early returns in verify(), queue()
  // and deliver() only stop work sooner, and lockedInsert() applies it to
  // outbox inserts.
  // whoami as the host answered it in the last WHO_REUSE_MS, this epoch.
  recentWho() {
    const w = this.who;
    return w && w.epoch === this.epoch && now() - w.at < WHO_REUSE_MS && !this.lockedNow ? structuredClone(w.reply) : null;
  }
  gateError() {
    return this.lockedNow ? new Error(this.lockPending ? 'session refused' : 'sign in again') : null;
  }

  async verify() {
    const gate = this.gateError();
    if (gate) throw gate;
    // The host's answer of the last few seconds (this session's) is reused
    // (rc.3 PERF-04: one whoami at start, not one per sync); a refused
    // session is still caught by the sync's own requests.
    const who = this.recentWho() ?? await this.host('account', { op: 'whoami' });
    if (identity(who) !== this.p) throw new Error('identity changed');
    const x = await this.read((t) => this.profile(t));
    if (x.locked || x.revoked?.includes(this.tokenHash)) throw new Error('sign in again');
    return x;
  }

  async permission(c) {
    const began = now();
    const knownKind = this.channelKinds?.get(c);
    let check;
    let at = this.nextRead();
    try {
      // A guessed kind's not_found is not the final answer: no purge.
      check = await this.host('account', { op: 'check_channel', channel_id: c, kind: knownKind || 'text' }, { purge: !!knownKind, at });
    } catch (err) {
      if (!knownKind && err instanceof HostError && err.message === 'not_found') {
        at = this.nextRead();
        check = await this.host('account', { op: 'check_channel', channel_id: c, kind: 'voice' }, { at });
        if (!this.channelKinds) this.channelKinds = new Map();
        this.channelKinds.set(c, 'voice');
      } else {
        throw err;
      }
    }
    if (
      check.member_id !== Number(this.p.split(':')[1]) ||
      check.channel_id !== c ||
      typeof check.private !== 'boolean' ||
      (check.private &&
        !(Number.isFinite(check.offline_until_ms) && Number.isFinite(check.verified_at_ms)))
    )
      throw new Error('invalid channel permission');
    const lease = check.private
      ? began + Math.min(24 * HOUR, check.offline_until_ms - check.verified_at_ms)
      : null;
    await this.write(async (t) => {
      await this.profile(t);
      const ch = (await result(t.channels.get([this.p, c]))) || {
        p: this.p,
        c,
        seq: 0,
        change: null,
      };
      Object.assign(ch, { private: check.private, lease });
      t.channels.put(ch);
    });
    this.accessSeen(c, at, true);
  }

  // Call on sign-in, network reconnection or a background refresh. No timer
  // starts a network operation on a tab which the application has disconnected.
  // The attachment downloads are then started in the background
  // (`startBackfill`), never awaited: a slow file holds up no send, receipt,
  // channel sync, sign-in, refresh or event poll. sync() resolves once the
  // channels are synced.
  //
  // `first` (rc.3 PERF-04): the channels to sync now (the open one and the
  // recently opened, the page's list); every other channel the list names
  // is synced afterwards, one at a time while the page is idle (queueIdle),
  // and when it is opened (visit). Without it, every channel now.
  async sync({ first = null } = {}) {
    let later = [];
    const synced = await this.serial(async () => {
      if ((await this.verify()).paused) return;
      const list = await this.listChannels();
      const active = list.fresh
        ? await this.applyChannelList(list.reply, list.n)
        : new Set(NoiseOffline.channelKinds(list.reply).keys());
      // Now: the open and recent channels, and those marked stale (an event
      // this client did not sync, a lapsed lease to renew).
      const now_ = first ? [...active].filter((c) => first.includes(c) || this.stale?.has(c)) : [...active];
      // Later: what no sync of this client has reached yet (afterwards the
      // event stream and opening a channel keep each one current).
      later = first ? [...active].filter((c) => !now_.includes(c) && !this.syncedHere?.has(c)) : [];
      try {
        // Resolve outstanding receipts before spending bandwidth on backfill.
        await this.deliver();
        for (const c of now_) {
          try {
            await this.permission(c);
            await this.syncChannel(c);
          } catch (err) {
            if (!(err instanceof HostError && ['forbidden', 'not_found'].includes(err.message)))
              throw err;
          }
        }
        (this.syncedHere ??= new Set());
        for (const c of now_) this.syncedHere.add(c);
        // Opened while this first sync ran (visit()): synced next, before
        // the background's turn.
        if (this.visitedEarly) {
          later = later.filter((c) => !this.visitedEarly.has(c));
          for (const c of this.visitedEarly) if (!now_.includes(c)) this.syncOne(c).catch(() => {});
          this.visitedEarly = null;
        }
        return true;
      } finally {
        await this.sweep();
        this.changed();
      }
    });
    if (!synced) return;
    if (first) for (const c of first) this.startBackfill(c);
    else this.startBackfill();
    this.queueIdle(later);
  }

  // Channels synced in the background, one at a time, each when the page is
  // idle (rc.3 PERF-04: a host with fifty channels is not asked for all of
  // them at once on every refresh). A channel opened meanwhile is synced at
  // once (visit).
  queueIdle(channels) {
    const queue = (this.idleQueue ??= []);
    for (const c of channels) if (!queue.includes(c)) queue.push(c);
    this.drainIdle();
  }
  drainIdle() {
    if (this.idleRun || this.closed || !this.idleQueue?.length) return;
    const go = () => {
      const c = this.idleQueue?.shift();
      if (c == null || this.closed || !navigator.onLine) { this.idleRun = null; return; }
      this.idleRun = {};
      this.syncOne(c, { quiet: true })
        .catch((error) => this.dispatchEvent(new CustomEvent('syncerror', { detail: error })))
        .finally(() => { this.idleRun = null; this.drainIdle(); });
    };
    if (typeof requestIdleCallback === 'function') {
      const id = requestIdleCallback(go, { timeout: 1500 });
      this.idleRun = { cancel: () => cancelIdleCallback(id) };
    } else {
      const id = setTimeout(go, 100);
      this.idleRun = { cancel: () => clearTimeout(id) };
    }
  }

  // The channels this device's page opened, most recent first (kept per
  // profile on this device): synced first at a refresh, and the only ones
  // whose files that are not images the backfill fetches (`opened`, once
  // the page tracks them: trackOpened).
  recent() {
    try {
      const list = JSON.parse(localStorage.getItem('noise-recent-v1:' + this.p) || '[]');
      return Array.isArray(list) ? list.filter(Number.isSafeInteger) : [];
    } catch {
      return [];
    }
  }
  // The host said channel `c` changed (an event) and no sync was started:
  // opening it syncs it.
  markStale(c) {
    (this.stale ??= new Set()).add(c);
  }
  // Events were lost (the host's event ring overran this client's cursor):
  // no channel counts as synced since, so the next sync's background takes
  // every one the list names and opening one syncs it.
  forgetSynced() {
    this.syncedHere?.clear();
    this.syncedAt?.clear();
  }
  trackOpened() {
    this.opened = new Set(this.recent());
  }
  // The page opened channel `c`: remembered, and synced now if no sync of
  // it ran since this client's first refresh.
  visit(c) {
    if (!Number.isSafeInteger(c) || this.closed) return;
    const list = [c, ...this.recent().filter((x) => x !== c)].slice(0, 12);
    try { localStorage.setItem('noise-recent-v1:' + this.p, JSON.stringify(list)); } catch {}
    (this.opened ??= new Set()).add(c);
    const fresh = now() - (this.syncedAt?.get(c) ?? -Infinity) < VISIT_FRESH_MS && !this.stale?.has(c);
    // Opened while the first sync runs: synced right after it (sync()).
    if (!this.syncedHere && !this.offlineView) (this.visitedEarly ??= new Set()).add(c);
    if (this.syncedHere && !fresh && navigator.onLine && !this.offlineView) {
      this.idleQueue = this.idleQueue?.filter((x) => x !== c);
      this.syncOne(c).catch(() => {});
    }
  }

  // One sync per channel waits in the serial queue at a time: a burst of
  // chat events (hundreds of rows) joins the queued sync instead of stacking
  // one per event in front of everything else (retries, sends, sign-out).
  // `quiet` (a background sync, queueIdle): the page hears of it only by
  // its 'synced', and nothing more when it changed nothing.
  syncOne(c, { quiet = false } = {}) {
    const queued = (this.queuedSyncs ??= new Map());
    if (queued.has(c)) {
      // A waiting background run becomes a whole one when asked for so.
      if (!quiet) queued.get(c).job.quiet = false;
      return queued.get(c);
    }
    let wrote = true;
    const job = { quiet };
    const run = this.serial(async () => {
      queued.delete(c);
      const { quiet } = job;
      if ((await this.verify()).paused) return;
      try {
        await this.deliver();
        await this.permission(c);
        wrote = (await this.syncChannel(c, { pages: quiet ? IDLE_PAGES : Infinity })) > 0 || !quiet;
        // A long backlog in the background goes on later, behind the
        // other channels, so sends and opened channels wait for one slot.
        if (this.unfinished?.has(c)) this.queueIdle([c]);
        else this.syncedHere?.add(c);
        // The new rows' attachments too, as a full sync would, in the
        // background and outside this queue: a message that arrived by its
        // event shows its files without waiting for the next refresh, and a
        // slow file holds up nothing else.
        this.startBackfill(c);
      } catch (err) {
        if (!(err instanceof HostError && ['forbidden', 'not_found'].includes(err.message)))
          throw err;
      } finally {
        await this.sweep();
        if (wrote) this.changed();
      }
    });
    run.job = job;
    queued.set(c, run);
    run.catch(() => {}).finally(() => { if (queued.get(c) === run) queued.delete(c); });
    return run;
  }

  // New messages come by `after_seq`; edits, reactions, system-row updates
  // and deletions of any older message come by the change cursor
  // (`after_change_seq`: `updates` and `deletions`).
  //
  // Runs are counted per channel (`syncRuns`): a caller that heard of a
  // change can tell when stored history reflects it, because a run started
  // after that moment and has finished. Each finished run dispatches
  // 'synced', whichever caller started it, with what it committed:
  // { channel, changed, host, evicted, complete, retention }: `changed`
  // maps each seq stored or removed to the stored row (null when removed:
  // deleted, expired, evicted, or dropped by a snapshot reset and not
  // fetched again). The host's word on rows, cached or not, is `host`: seq
  // to the row as the host has it now (new, edited) or null (deleted, or
  // expired by its retention); `complete` (a snapshot reset) says rows it
  // leaves out are gone too. `evicted`: rows this device's cache budget
  // dropped (still on the host: not a change). `retention`: the host's
  // { secs, offset } (offset: local clock minus the host's).
  // `pages` (rc.3 PERF-04): a background run stops after that many pages,
  // the channel in `unfinished`; the run then counts as neither done nor
  // synced, and the next run goes on from its cursor.
  async syncChannel(c, { pages = Infinity } = {}) {
    const runs = (this.runs ??= new Map());
    const count = runs.get(c) ?? { started: 0, done: 0 };
    runs.set(c, count);
    const run = ++count.started;
    this.stale?.delete(c);
    const changed = new Map();
    const host = new Map(), evictedHere = new Set();
    let complete = false, retention = null;
    // Why rows went (work package 6: a thread's root, a pin): seq ->
    // { message_id, reason: 'deleted' | 'expired' }, also for messages this
    // device does not hold.
    const gone = new Map();
    let again = true, fetched = 0, partial = false;
    let pageNote = null, pageNoted = -Infinity;
    while (again) {
      const ch = await this.read((t) => result(t.channels.get([this.p, c])));
      if (!ch) break;
      const began = now();
      const afterSeq = ch.seq;
      const page = await this.historyPage(c, afterSeq, ch.change);
      // The host compacted past this device's change cursor: the channel's
      // whole history is fetched again and staged in memory, and replaces
      // the stored rows in one transaction once complete. Until then the
      // stored rows stay as they are; an interrupted reset (a network
      // failure) leaves them, and the cursors, untouched.
      const snap = page.snapshot_required ? await this.fetchSnapshot(c) : null;
      // This page's writes, kept once its transaction has committed, rows
      // of other channels or profiles the cache budget evicted, and the
      // host's word on this channel's rows (seen, its evictions).
      let wrote, evicted, told, trimmedHere;
      const persist = () =>
        this.write(async (t) => {
          wrote = new Map();
          evicted = [];
          told = new Map();
          trimmedHere = new Set();
          const ch = await result(t.channels.get([this.p, c]));
          if (!ch) return;
          // Bytes this page adds (an over-estimate: replaced rows count
          // twice), for the cache budget's running estimate (budget()).
          let added = 0;
          if (snap) {
            const rows = await channelRows(t.messages, this.p, c);
            const cached = new Map(rows.map((r) => [r.seq, r]));
            for (const m of rows) {
              if (snap.rows.has(m.seq)) continue;
              t.messages.delete([this.p, c, m.seq]);
              wrote.set(m.seq, null);
              told.set(m.seq, null);
            }
            for (const { row, offset, summaryChange } of snap.rows.values()) {
              const m = storedRow(this.p, c, row, offset, cached.get(row.seq), summaryChange);
              t.messages.put(m);
              if (m.expires != null) this.expiresBy(m.expires);
              added += m.metadataBytes;
              wrote.set(m.seq, m);
              told.set(row.seq, row);
            }
            ch.seq = snap.seq;
            ch.change = snap.change;
            ch.lastSync = snap.began;
            ch.attachmentPolicy = { bytes: snap.policy.max_file_bytes, count: snap.policy.max_attachments_per_message };
          } else {
            const ttl = page.policy.retention_secs;
            const offset = began - page.server_time_ms;
            const removed = new Set(page.deletions.map((x) => x.seq));
            for (const seq of removed) told.set(seq, null);
            for (const x of page.deletions) gone.set(x.seq, { message_id: x.message_id, reason: x.reason === 'expired' ? 'expired' : 'deleted' });
            // Deleted rows go by key: no read of the channel (PERF-01).
            for (const seq of removed) {
              if (!(await result(t.messages.getKey([this.p, c, seq])))) continue;
              t.messages.delete([this.p, c, seq]);
              wrote.set(seq, null);
            }
            // Rows past the retention period by the host's clock, and every
            // stored row's expiry in this device's clock. All of the
            // channel's rows are read only when the retention or the clock
            // offset changed (beyond 2 s) since the last page; otherwise only
            // its oldest rows, while they are past the period (seq order).
            const expiredAt = (m) => ttl != null && m.created_at_ms + ttl * 1000 <= page.server_time_ms;
            const retimed = ch.ttl === undefined || ttl !== ch.ttl || (ttl != null && !(Math.abs(offset - (ch.offset ?? NaN)) <= 2000));
            const aged = !retimed && ttl != null ? await this.oldestWhile(t, c, expiredAt) : [];
            for (const m of retimed ? await channelRows(t.messages, this.p, c) : aged) {
              if (removed.has(m.seq)) continue;
              if (expiredAt(m)) {
                gone.set(m.seq, { message_id: m.message_id, reason: 'expired' });
                t.messages.delete([this.p, c, m.seq]);
                wrote.set(m.seq, null);
                told.set(m.seq, null);
                continue;
              }
              const expires =
                ttl == null ? null : began + m.created_at_ms + ttl * 1000 - page.server_time_ms;
              if (m.expires !== expires) {
                m.expires = expires;
                t.messages.put(m);
              }
              // A shortened retention: the sweep runs by the new expiry.
              if (expires != null) this.expiresBy(expires);
            }
            if (retimed) Object.assign(ch, { ttl, offset });
            // An update replaces a cached message; one this device no longer
            // keeps (trimmed or never fetched) is left to backfill, and is
            // still the host's word on it (a search result, its context).
            for (const row of [...(page.updates ?? []), ...page.messages]) if (!removed.has(row.seq)) told.set(row.seq, row);
            // The cached copies of this page's rows, by key, read at once.
            const incoming = [...page.messages, ...(page.updates ?? [])].filter((row) => !removed.has(row.seq) && !wrote.has(row.seq));
            const cachedRows = new Map();
            await Promise.all(incoming.map(async (row) => {
              const m = await result(t.messages.get([this.p, c, row.seq]));
              if (m) cachedRows.set(row.seq, m);
            }));
            const updated = (page.updates ?? []).filter((row) => cachedRows.has(row.seq) && !removed.has(row.seq) && !wrote.has(row.seq));
            for (const row of [...page.messages.filter((row) => !removed.has(row.seq) && !wrote.has(row.seq)), ...updated]) {
              const m = storedRow(this.p, c, row, offset, cachedRows.get(row.seq), page.current_change_seq);
              t.messages.put(m);
              added += m.metadataBytes;
              if (m.expires != null) this.expiresBy(m.expires);
              wrote.set(m.seq, m);
            }
            ch.seq = Math.max(ch.seq, page.next_after_seq ?? ch.seq);
            ch.change = page.next_change_seq;
            ch.lastSync = began;
            ch.attachmentPolicy = {bytes:page.policy.max_file_bytes, count:page.policy.max_attachments_per_message};
          }
          t.channels.put(ch);
          const maximum = (await result(t.settings.get('limit'))) ?? DEFAULT_LIMIT;
          const trimmed = [];
          await this.budget(t, maximum, trimmed, added);
          for (const r of trimmed) {
            if (r.p === this.p && r.c === c) {
              if (!wrote.has(r.seq) || r.row === null) wrote.set(r.seq, r.row);
              trimmedHere.add(r.seq);
            } else evicted.push(r);
          }
        });
      try {
        await persist();
      } catch (err) {
        if (err.name !== 'QuotaExceededError') throw err;
        const bytes = new TextEncoder().encode(JSON.stringify(snap ? [...snap.rows.values()].map((x) => x.row) : page)).length;
        const freed = [];
        this.spent = null;
        await this.write((t) => trim(t, Infinity, bytes + 65_536, freed));
        this.announceRows(freed);
        await persist();
      }
      this.announceRows(evicted ?? []);
      for (const [seq, m] of wrote ?? []) changed.set(seq, m);
      // A snapshot is the whole retained history: what it leaves out is
      // gone, whatever earlier pages of this run said.
      if (snap) { host.clear(); complete = true; }
      for (const [seq, row] of told ?? []) { host.set(seq, row); evictedHere.delete(seq); }
      for (const seq of trimmedHere ?? []) if (!told.has(seq)) evictedHere.add(seq);
      const policy = snap ? snap.policy : page.policy;
      if (policy) retention = { secs: policy.retention_secs ?? null, offset: snap ? null : began - page.server_time_ms };
      // A staged snapshot is complete: it reaches the host's latest.
      again = !snap && (page.has_more || page.has_more_deletions);
      if (again && ++fetched >= pages) { again = false; partial = true; }
      // Each committed page is announced at once (ids only: other tabs read
      // the rows back; the host's word on rows they may not keep, and which
      // of them went by expiry, go with them), not when the last page is in:
      // a long backlog or a snapshot reset does not leave old rows on screen
      // meanwhile.
      const pageTruth = { host: new Map(told ?? []), evicted: new Set([...(trimmedHere ?? [])].filter((seq) => !told.has(seq))), complete: !!snap, retention };
      if ((wrote?.size || told?.size) && !this.closed) {
        const seqs = [...wrote.keys()];
        this.rows.postMessage({ p: this.p, channel: c, seqs, expired: seqs.filter((seq) => gone.get(seq)?.reason === 'expired'), host: [...pageTruth.host], evicted: [...pageTruth.evicted], complete: pageTruth.complete, retention });
        // A long backlog's pages are announced together, at most every
        // PAGE_NOTE_MS (PERF-01: a 10k channel is 200 pages, and each
        // announcement draws the feed again); the run's end says it all.
        if (again) {
          if (pageNote) {
            for (const [seq, m] of wrote) pageNote.changed.set(seq, m);
            for (const [seq, row] of pageTruth.host) { pageNote.host.set(seq, row); pageNote.evicted.delete(seq); }
            for (const seq of pageTruth.evicted) pageNote.evicted.add(seq);
            pageNote.retention = pageTruth.retention;
          } else pageNote = { changed: new Map(wrote), ...pageTruth, host: new Map(pageTruth.host), evicted: new Set(pageTruth.evicted) };
          if (now() - pageNoted >= PAGE_NOTE_MS) {
            this.dispatchEvent(new CustomEvent('synced', { detail: { channel: c, gone: new Map(gone), page: true, ...pageNote } }));
            pageNote = null;
            pageNoted = now();
          }
        }
      }
    }
    (this.unfinished ??= new Set())[partial ? 'add' : 'delete'](c);
    if (!partial) {
      count.done = Math.max(count.done, run);
      (this.syncedAt ??= new Map()).set(c, now());
    }
    this.dispatchEvent(new CustomEvent('synced', { detail: { channel: c, changed, gone, host, evicted: evictedHere, complete, retention } }));
    return changed.size + host.size;
  }

  // Serialize with channel syncs so a page already in flight commits before
  // the retention batch. Announce even uncached seqs to list_pins consumers.
  // The expired seqs are the host's word too: gone there (`host`, as null).
  async applyExpiry({ channel_id: c, change_seq: revision, seqs, thread_roots_changed: roots }) {
    await this.serial(async () => {
      if (this.closed) return;
      const changed = new Map(), gone = new Map();
      await this.write(async (t) => {
        for (const seq of seqs) {
          t.messages.delete([this.p, c, seq]);
          changed.set(seq, null);
          gone.set(seq, { message_id: null, reason: 'expired' });
        }
        const channel = await result(t.channels.get([this.p, c]));
        // A tombstone is permanent. A summary is only true at its commit.
        if (!Number.isSafeInteger(revision) || revision <= (channel?.change ?? -1)) return;
        for (const { root_seq, thread } of roots) {
          const root = await result(t.messages.get([this.p, c, root_seq]));
          if (!root || revision <= (root.summaryChange ?? -1)) continue;
          root.summaryChange = revision;
          if (thread) root.thread = thread;
          else delete root.thread;
          t.messages.put(root);
          changed.set(root_seq, root);
        }
      });
      if (this.closed) return;
      this.dispatchEvent(new CustomEvent('synced', { detail: { channel: c, changed, gone, expiry: true, ...hostTruth(seqs, 'expired') } }));
      this.rows.postMessage({ p: this.p, channel: c, seqs: [...changed.keys()], expired: seqs, host: seqs.map((seq) => [seq, null]) });
    });
  }

  // One history page of `c` after `afterSeq` (and the change cursor), checked.
  async historyPage(c, afterSeq, change) {
    const page = await this.host('history', {
      op: 'sync',
      channel_id: c,
      after_seq: afterSeq,
      ...(change != null ? { after_change_seq: change } : {}),
    });
    if (
      page.channel_id !== c ||
      !Number.isFinite(page.server_time_ms) ||
      !Array.isArray(page.messages) ||
      !Array.isArray(page.updates ?? []) ||
      !Array.isArray(page.deletions ?? [])
    )
      throw new Error('invalid history page');
    return page;
  }

  // The whole history of `c` from its start, page by page, held in memory
  // (nothing is stored until the last page is in): its rows by seq, each
  // with the clock offset of the page it came in, and the cursors to store
  // with them. A reset asked for again meanwhile starts it over.
  async fetchSnapshot(c) {
    for (let attempt = 1; ; attempt++) {
      const rows = new Map();
      let afterSeq = 0, change = null, began = null, page;
      do {
        const at = now();
        began ??= at;
        page = await this.historyPage(c, afterSeq, change);
        if (page.snapshot_required) break;
        const offset = at - page.server_time_ms;
        for (const d of page.deletions ?? []) rows.delete(d.seq);
        for (const row of page.updates ?? []) if (rows.has(row.seq)) rows.set(row.seq, { row, offset, summaryChange: page.current_change_seq });
        for (const row of page.messages) rows.set(row.seq, { row, offset, summaryChange: page.current_change_seq });
        afterSeq = Math.max(afterSeq, page.next_after_seq ?? afterSeq);
        change = page.next_change_seq;
      } while (page.has_more || page.has_more_deletions);
      if (page.snapshot_required) {
        if (attempt >= 3) throw new Error('history reset did not settle');
        continue;
      }
      // Rows past the retention period by the host's clock at the end.
      const ttl = page.policy.retention_secs;
      if (ttl != null)
        for (const [seq, { row }] of rows) if (row.created_at_ms + ttl * 1000 <= page.server_time_ms) rows.delete(seq);
      return { rows, seq: afterSeq, change, began, policy: page.policy };
    }
  }

  // A sync another client of this profile committed: the rows it wrote, as
  // stored now (null when gone, expired or locked), and the host's word on
  // rows it does not keep (`host`, `evicted`, `complete`, `retention`, as
  // syncChannel's), as a 'synced' with `remote` set (that client's run
  // counts are not this one's). `removed`: the other tab evicted or let
  // expire these rows (announceRows, `why`). `expired`: the seqs that went
  // by the host's retention (WP6: `gone`, `expiry`).
  async remoteSynced(c, seqs, note = {}) {
    if (this.closed || c == null || !Array.isArray(seqs)) return;
    const told = Array.isArray(note.host) ? note.host.filter((e) => Array.isArray(e) && Number.isSafeInteger(e[0])) : [];
    if (!seqs.length && !told.length) return;
    const found = seqs.length ? await this.lookup(seqs.map((seq) => [c, seq])) : [];
    if (this.closed) return;
    const changed = new Map(seqs.map((seq, i) => [seq, found[i]]));
    const expired = Array.isArray(note.expired) ? note.expired : [];
    const gone = new Map(expired.filter((seq) => changed.get(seq) === null).map((seq) => [seq, { message_id: null, reason: 'expired' }]));
    const removed = !!note.removed;
    const truth = removed
      ? hostTruth(seqs, note.why)
      : { host: new Map(told), evicted: new Set(Array.isArray(note.evicted) ? note.evicted : []), complete: !!note.complete, retention: note.retention ?? null };
    this.dispatchEvent(new CustomEvent('synced', { detail: { channel: c, changed, gone, expiry: gone.size > 0, remote: true, removed, why: note.why ?? null, ...truth } }));
  }

  syncRuns(c) {
    const count = this.runs?.get(c);
    return { started: count?.started ?? 0, done: count?.done ?? 0 };
  }

  // Starts the attachment downloads, every channel's (`only` null) or one
  // channel's, and returns at once: detached, with its own error handling
  // (a failed file is reported as a 'syncerror' and the others go on).
  // Single-flighted: while one run goes, requests are gathered and run
  // after it, once each. Nothing on the sync, refresh, sign-in or event path
  // waits for it; `backfilled()` is for tests.
  startBackfill(only = null) {
    if (this.closed) return;
    const pending = (this.backfillPending ??= new Set());
    pending.add(only);
    if (this.backfilling) return;
    // The runner clears `backfilling` in the same task as its last look at
    // `pending` (no await in between), so a request can't slip in after the
    // check and before the clear and be stranded. A failed channel is
    // reported and the rest still run.
    this.backfilling = (async () => {
      try {
        while (pending.size && !this.closed) {
          const channels = pending.has(null) ? [null] : [...pending];
          pending.clear();
          for (const c of channels) {
            try {
              await this.backfill(c);
            } catch (error) {
              this.dispatchEvent(new CustomEvent('syncerror', { detail: error }));
            }
          }
        }
      } finally {
        this.backfilling = null;
      }
    })();
  }

  // Resolves once no attachment download is running or asked for.
  async backfilled() {
    while (this.backfilling) await this.backfilling;
  }

  // Downloads missing attachments, newest first, within the cache budget:
  // every channel's, or only channel `only`'s (the budget still counts all).
  // Runs outside the serial queue (`startBackfill` runs it): which files are
  // missing is read in one short transaction, each download goes to the host
  // on its own, and each blob is written in its own short transaction, only
  // if the session (epoch) is the same and the row and the channel's access
  // still hold. Across this profile's tabs a file downloads once: each takes
  // the attachment's lock first, leaves a file another tab is downloading to
  // that tab (whose save is announced to every tab), and under the lock
  // checks the store, so a file another tab already saved is not fetched.
  // How many bytes this profile's rows may take in the browser's quota.
  async browserLimit() {
    const estimate = await navigator.storage.estimate();
    // Quota also includes this origin's other storage and protected outbox.
    const logical = await this.read((t) => this.logicalBytes(t));
    return Number.isFinite(estimate.quota) && Number.isFinite(estimate.usage)
      ? logical + Math.max(0, estimate.quota - estimate.usage)
      : Infinity;
  }

  async backfill(only = null) {
    if (this.closed) return;
    const epoch = this.epoch;
    // Each channel's newest rows (PERF-01: never the whole history; older
    // files come as their rows are shown), every channel's or `only`'s.
    const rows = (await this.read(async (t) => {
      const channels = only == null ? (await localRows(t.channels, this.p)).map((ch) => ch.c) : [only];
      const all = [];
      for (const c of channels) all.push(...await newestRows(t.messages, this.p, c, BACKFILL_ROWS));
      return all;
    })).sort(newest);
    // PERF-04: what is fetched unasked (autoFetched), and other files only
    // in channels this device has opened (`opened`: the page's list; every
    // channel when the page keeps none).
    const wanted = (m, f) => autoFetched(f) && (INLINE.includes(f.content_type) || !this.opened || this.opened.has(m.c));
    if (!rows.some((m) => m.attachments.some((f) => !f.blob && wanted(m, f)))) return;
    const browserLimit = await this.browserLimit();
    for (const m of rows) {
      for (const f of m.attachments.filter((f) => !f.blob && wanted(m, f))) {
        if (this.closed || this.epoch !== epoch) return;
        try {
          await navigator.locks.request(
            'noise-file-v1:' + this.p + ':' + f.attachment_id,
            { ifAvailable: true },
            async (lock) => {
              if (!lock || this.closed || this.epoch !== epoch) return;
              const stored = await this.read(async (t) =>
                (await result(t.messages.get([this.p, m.c, m.seq])))?.attachments
                  .find((a) => a.attachment_id === f.attachment_id)?.blob,
              );
              if (!stored) await this.backfillOne(m, f, browserLimit, epoch);
            },
          );
        } catch (error) {
          this.dispatchEvent(new CustomEvent('syncerror', { detail: error }));
        }
      }
    }
  }

  // One file's bytes from the host, checked against its size and digest:
  // one GET, or 64 KiB chunks from a host without it (before 2.0.0; also
  // after a not_found, so the chunk API has the last word on a gone file).
  async downloadFile(c, f) {
    if (this.fileRoute !== false) {
      try {
        const blob = await this.host('history', {
          op: 'download_file',
          channel_id: c,
          attachment_id: f.attachment_id,
          size_bytes: f.size_bytes,
        });
        if (blob.size !== f.size_bytes) throw new Error('invalid attachment size');
        if ((await hexDigest(blob)) !== f.sha256) throw new Error('attachment digest mismatch');
        return f.content_type ? new Blob([blob], { type: f.content_type }) : blob;
      } catch (err) {
        if (!(err instanceof HostError) || !['unsupported', 'not_found'].includes(err.message)) throw err;
        if (err.message === 'unsupported') this.fileRoute = false;
      }
    }
    return this.downloadChunks(c, f);
  }

  async downloadChunks(c, f) {
    const parts = [];
    let offset = 0;
    while (offset < f.size_bytes) {
      const part = await this.host('history', {
        op: 'download_chunk',
        channel_id: c,
        attachment_id: f.attachment_id,
        offset,
        max_bytes: CHUNK,
      });
      const bytes = Uint8Array.from(atob(part.data_b64), (x) => x.charCodeAt(0));
      if (
        !bytes.length ||
        bytes.length > CHUNK ||
        part.next_offset !== offset + bytes.length ||
        part.next_offset > f.size_bytes
      )
        throw new Error('invalid attachment chunk');
      parts.push(bytes);
      offset = part.next_offset;
    }
    const blob = new Blob(parts, { type: f.content_type });
    if ((await hexDigest(blob)) !== f.sha256) throw new Error('attachment digest mismatch');
    return blob;
  }

  // A file drawn on screen, now (not in the backfill's turn): resolves to its
  // bytes, or rejects (a HostError 'forbidden', 'not_found' or 'expired' when
  // the host no longer serves it). Each file downloads once: concurrent asks
  // share one fetch, and it takes the file's lock (waiting for a backfill or
  // another tab downloading it, then reading what they stored). Bytes the
  // cache has room for are stored as the backfill stores them (the row is
  // drawn again); otherwise they are only returned. At most FILE_FETCHES run
  // at once; the rest wait their turn, newest asked first.
  fetchFile(c, seq, f) {
    if (this.closed) return Promise.reject(new Error('closed'));
    const id = c + ':' + f.attachment_id + ':' + f.sha256;
    const flights = (this.fileFlights ??= new Map());
    if (flights.has(id)) return flights.get(id);
    const epoch = this.epoch;
    const run = this.fileSlot(() => navigator.locks.request(
      'noise-file-v1:' + this.p + ':' + f.attachment_id,
      async () => {
        if (this.closed || this.epoch !== epoch) throw new Error('closed');
        // A private channel's bytes wait for the host too (openCached).
        if (this.offlineView && (await this.read((t) => result(t.channels.get([this.p, c]))))?.private) throw new Error('channel locked offline');
        const row = await this.read(async (t) => result(t.messages.get([this.p, c, seq])));
        const stored = row?.attachments.find((a) => a.attachment_id === f.attachment_id && a.sha256 === f.sha256)?.blob;
        if (stored) return stored;
        const blob = await this.downloadFile(c, f);
        if (row && !this.closed && this.epoch === epoch) {
          try {
            await this.backfillOne(row, row.attachments.find((a) => a.attachment_id === f.attachment_id) ?? f, await this.browserLimit(), epoch, blob);
          } catch (error) {
            this.dispatchEvent(new CustomEvent('syncerror', { detail: error }));
          }
        }
        return blob;
      },
    ));
    flights.set(id, run);
    run.then(() => flights.delete(id), () => flights.delete(id));
    return run;
  }

  fileSlot(task) {
    const slots = (this.fileSlots ??= { busy: 0, waiting: [] });
    return new Promise((resolve, reject) => {
      const go = () => {
        slots.busy++;
        Promise.resolve().then(task).then(resolve, reject).finally(() => {
          slots.busy--;
          slots.waiting.shift()?.();
        });
      };
      if (slots.busy < FILE_FETCHES) go();
      else slots.waiting.unshift(go);
    });
  }

  async backfillOne(m, f, browserLimit, epoch, fetched = null) {
    const permitted = await this.read(async (t) => {
      const ch = await result(t.channels.get([this.p, m.c]));
      if (!ch || (ch.private && ch.lease <= now()) || (m.expires != null && m.expires <= now()))
        return false;
      const maximum = Math.min(
        browserLimit,
        (await result(t.settings.get('limit'))) ?? DEFAULT_LIMIT,
      );
      // Well within the budget by the running estimate: no full read.
      const spent = this.spent;
      const want = m.attachments.slice(0, m.attachments.indexOf(f) + 1).reduce((n, a) => n + a.size_bytes, 0);
      if (spent && now() - spent.at < 60_000 && spent.bytes + want <= maximum) return true;
      const all = await result(t.messages.getAll());
      // Keep newer cached attachments when deciding whether an older one fits.
      const ahead = all
        .filter((r) => newest(r, m) < 0)
        .reduce((n, r) => n + r.attachments.reduce((b, a) => b + (a.blob?.size || 0), 0), 0);
      return (
        all.reduce((n, r) => n + r.metadataBytes, 0) +
          ahead +
          m.attachments
            .slice(0, m.attachments.indexOf(f) + 1)
            .reduce((n, a) => n + a.size_bytes, 0) <=
        maximum
      );
    });
    if (!permitted) return fetched;
    let blob = fetched;
    if (!blob) {
      try {
        blob = await this.downloadFile(m.c, f);
      } catch (err) {
        if (
          err instanceof HostError &&
          ['forbidden', 'not_found', 'expired'].includes(err.message)
        )
          return null;
        throw err;
      }
    }
    try {
      const saveFile = () =>
        this.write(async (t) => {
          if (this.closed || this.epoch !== epoch) return;
          const ch = await result(t.channels.get([this.p, m.c]));
          if (!ch || (ch.private && ch.lease <= now())) return;
          const row = await result(t.messages.get([this.p, m.c, m.seq]));
          if (!row || (row.expires != null && row.expires <= now())) return;
          const slot = row.attachments.find((a) => a.attachment_id === f.attachment_id);
          if (slot) slot.blob = blob;
          t.messages.put(row);
          stored = slot ? row : null;
          trimmed = [];
          await this.budget(t, (await result(t.settings.get('limit'))) ?? DEFAULT_LIMIT, trimmed, slot ? blob.size : 0);
        });
      let trimmed = [];
      let stored = null;
      // Outside the queue no sync's 'change' follows: the row that now has
      // its file is announced here, so this tab draws it and this profile's
      // other tabs read it back.
      const saved = () => {
        this.announceRows(trimmed);
        if (!stored || this.closed || this.epoch !== epoch) return;
        this.rows.postMessage({ p: this.p, channel: m.c, seqs: [m.seq] });
        this.dispatchEvent(new CustomEvent('synced', { detail: { channel: m.c, changed: new Map([[m.seq, stored]]) } }));
      };
      try {
        await saveFile();
        saved();
      } catch (err) {
        if (err.name !== 'QuotaExceededError') throw err;
        // Browser quotas are approximate. Free only older downloaded bytes,
        // leaving newer files, filenames and the user's queued work intact.
        this.spent = null;
        const stripped = [];
        const released = await this.write(async (t) => {
          stripped.length = 0;
          const older = (await result(t.messages.getAll()))
            .filter((r) => newest(r, m) > 0)
            .sort(newest)
            .reverse();
          let freed = 0;
          for (const old of older) {
            let dropped = false;
            for (const entry of old.attachments) {
              if (entry.blob) {
                freed += entry.blob.size;
                delete entry.blob;
                dropped = true;
              }
            }
            t.messages.put(old);
            if (dropped) stripped.push({ p: old.p, c: old.c, seq: old.seq, row: old });
            if (freed >= blob.size + 4096) break;
          }
          return freed;
        });
        this.announceRows(stripped);
        if (released) {
          await saveFile();
          saved();
        }
      }
    } catch (err) {
      if (err.name === 'QuotaExceededError') return;
      throw err;
    }

  }

  // Expired rows and lapsed leases go. Leases are checked every time (the
  // profile's channel records, read only, written only when one lapsed). The
  // messages are a full read of the profile's rows, so they are scanned
  // (PERF-01) when asked (`force`: at start, on resume, at the next expiry
  // it scheduled, a read that met an expired row) or when the last scan is
  // a minute old; rows this tab stores with an expiry move its timer
  // (expiresBy). Reads filter expired rows themselves meanwhile (history,
  // lookup).
  async sweep({ force = false } = {}) {
    if (this.closed) return;
    const scanRows = force || !this.swept || now() - this.swept.at >= 60_000 || now() >= this.swept.next;
    if (!scanRows) {
      const at = now();
      let leaseNext = Infinity, lapsing = false;
      for (const ch of await this.read((t) => localRows(t.channels, this.p))) {
        if (!ch.private || !ch.lease) continue;
        if (ch.lease <= at) lapsing = true;
        else leaseNext = Math.min(leaseNext, ch.lease);
      }
      if (!lapsing) {
        if (this.swept && leaseNext < this.swept.next) {
          this.swept.next = leaseNext;
          this.sweepAt(leaseNext);
        }
        return;
      }
    }
    const scan = await this.write(async (t) => {
      const at = now();
      let next = Infinity;
      let changed = false;
      const lapsed = [];
      for (const ch of await localRows(t.channels, this.p)) {
        if (!ch.private || !ch.lease) continue;
        if (ch.lease <= at) {
          t.channels.put({ ...ch, lease: 0 });
          lapsed.push(ch.c);
          changed = true;
        } else next = Math.min(next, ch.lease);
      }
      const expired = [];
      if (scanRows) {
        for (const m of await localRows(t.messages, this.p)) {
          if (m.expires == null) continue;
          if (m.expires <= at) {
            t.messages.delete([this.p, m.c, m.seq]);
            expired.push({ p: this.p, c: m.c, seq: m.seq });
            changed = true;
          } else next = Math.min(next, m.expires);
        }
      }
      return { changed, next, lapsed, expired };
    });
    if (scanRows) this.swept = { at: now(), next: scan.next };
    else if (this.swept) this.swept.next = Math.min(this.swept.next, scan.next);
    this.invalidated(scan.lapsed, 'lease');
    this.announceRows(scan.expired, 'expired');
    this.sweepAt(scanRows ? scan.next : this.swept?.next ?? scan.next);
    if (scan.changed) this.changed();
  }

  async history(c, swept = false) {
    if (!swept) await this.sweep();
    const gen = this.writes;
    let fresh = null, expiredSeen = false;
    const read = await this.read(async (t) => {
      const x = await this.profile(t);
      const sessionLocked = !!x.locked || !!this.lockedNow;
      const ch = await result(t.channels.get([this.p, c]));
      // Reopened offline: private history waits for the host (openCached).
      const offlineLocked = !!ch?.private && !!this.offlineView;
      // A removed member reads nothing while the purge commits.
      const locked = !ch || !!this.removedNow || (ch.private && (sessionLocked || offlineLocked || now() >= ch.lease));
      const at = now();
      let rows = [];
      if (!locked) {
        // A channel read again with nothing written since (a switch back
        // to it, rc.3 PERF-01) uses the rows read last time: 10,000 rows
        // cost tens of milliseconds to read and clone.
        const kept = this.rowCache.get(c);
        if (kept?.writes === gen) rows = kept.rows;
        else {
          rows = await channelRows(t.messages, this.p, c);
          fresh = rows;
        }
      }
      const messages = rows.filter((m) => m.expires == null || at < m.expires);
      // A row past its expiry that no sweep has removed (its expiry was
      // stored elsewhere): swept now, so it goes as expired, and read again.
      if (messages.length !== rows.length) expiredSeen = true;
      // `lockPending`: gated, the refusal not yet classified (no banner).
      // `unsynced`: this device holds nothing of the channel yet (its first
      // sync has not committed), which is not a lapsed lease.
      return { locked, unsynced: !ch, sessionLocked, offlineLocked, lockPending: !!this.lockPending && !x.locked, removed: !!this.removedNow, lastSync: ch?.lastSync ?? null, attachmentPolicy: ch?.attachmentPolicy, messages };
    });
    if (expiredSeen && !swept) {
      await this.sweep({ force: true });
      return this.history(c, true);
    }
    // Kept only when nothing was written meanwhile, for a channel long
    // enough for its read to cost; a few channels, the most recent last.
    if (fresh && fresh.length >= ROW_CACHE_MIN && this.writes === gen) {
      this.rowCache.delete(c);
      this.rowCache.set(c, { writes: gen, rows: fresh });
      let total = 0;
      for (const [k, v] of [...this.rowCache].reverse()) {
        total += v.rows.length;
        if (k !== c && (total > ROW_CACHE_ROWS || this.rowCache.size > ROW_CACHE_CHANNELS)) this.rowCache.delete(k);
      }
    }
    return read;
  }

  // Stored messages by [channel, seq], in one read and without a sweep: null
  // for one that is gone or expired, or in a channel this device may not
  // show now (no channel record, or private without a current lease).
  async lookup(keys) {
    return this.read(async (t) => {
      const x = await this.profile(t);
      const at = now();
      const open = new Map();
      for (const [c] of keys) {
        if (open.has(c)) continue;
        const ch = await result(t.channels.get([this.p, c]));
        open.set(c, !!ch && !(ch.private && (x.locked || this.lockedNow || this.offlineView || at >= ch.lease)));
      }
      return Promise.all(
        keys.map(async ([c, seq]) => {
          if (!open.get(c)) return null;
          const m = await result(t.messages.get([this.p, c, seq]));
          return m && (m.expires == null || at < m.expires) ? m : null;
        }),
      );
    });
  }

  async usage() {
    return this.read(async (t) => {
      await this.profile(t);
      const rows = await result(t.messages.getAll());
      const limit = (await result(t.settings.get('limit'))) ?? DEFAULT_LIMIT;
      return {
        limit,
        cacheBytes: rows.reduce((n, m) => n + cost(m), 0),
        memberCacheBytes: rows.filter((m) => m.p === this.p).reduce((n, m) => n + cost(m), 0),
      };
    });
  }

  async setBudget(bytes) {
    if (!Number.isSafeInteger(bytes) || bytes < 0) throw new Error('invalid cache limit');
    const trimmed = [];
    await this.serial(() =>
      this.write(async (t) => {
        await this.profile(t);
        const previous = (await result(t.settings.get('limit'))) ?? DEFAULT_LIMIT;
        if (bytes > previous) {
          for (const ch of await result(t.channels.getAll())) {
            if (ch.textEvicted) t.channels.put({ ...ch, seq: 0, textEvicted: false });
          }
        }
        t.settings.put(bytes, 'limit');
        this.spent = { bytes: await trim(t, bytes, 0, trimmed), at: now() };
      }),
    );
    this.announceRows(trimmed);
    this.changed();
  }

  // Locked with the session until a fresh sign-in: then none.
  async outbox() {
    return this.read(async (t) => {
      const x = await this.profile(t);
      if (x.locked || this.lockedNow) return [];
      return localRows(t.outbox, this.p);
    });
  }

  // Only the author's text and immutable file bytes enter the outbox. A
  // cached reply preview must stay in the channel's evictable history.
  async queue(c, body, files = [], opts = {}) {
    const gate = this.gateError();
    if (gate) throw gate;
    if (
      typeof body !== 'string' ||
      !Array.isArray(files) ||
      files.length > 16 ||
      (!body && !files.length)
    )
      throw new Error('invalid message');
    // An inline image's size, measured once here so every attempt to
    // upload it says the same (its placeholder takes its shape before its
    // bytes arrive on other devices).
    const sizes = await Promise.all(files.map((f) => (f instanceof Blob && INLINE.includes(f.type) ? imageSize(f) : null)));
    const created = now();
    const item = {
      p: this.p,
      id: crypto.randomUUID(),
      c,
      body,
      ...(opts?.reply_to_seq != null ? { reply_to_seq: opts.reply_to_seq } : {}),
      // A reply in a thread (work package 6): the root's seq.
      ...(opts?.thread_root_seq != null ? { thread_root_seq: opts.thread_root_seq } : {}),
      created,
      state: 'pending',
      files: files.map((f, i) => {
        if (!(f instanceof Blob) || !f.name)
          throw new TypeError('queued attachments require named files');
        return {
          id: crypto.randomUUID(),
          name: f.name,
          type: f.type || 'application/octet-stream',
          blob: f,
          ...(sizes[i] ? { width: sizes[i].width, height: sizes[i].height } : {}),
        };
      }),
    };
    const save = () =>
      this.lockedInsert(async (t) => {
        const x = await this.profile(t);
        if (x.paused || x.locked) throw new Error('outbox is paused');
        const ch = await result(t.channels.get([this.p, c]));
        if (!ch || (ch.private && ch.lease <= now())) throw new Error('channel access expired');
        return t.outbox.add(item);
      });
    try {
      await save();
    } catch (err) {
      if (err.name !== 'QuotaExceededError') throw err;
      const size = files.reduce((n, f) => n + f.size, new TextEncoder().encode(body).length);
      const freed = [];
      this.spent = null;
      await this.write((t) => trim(t, Infinity, size + 65_536, freed));
      this.announceRows(freed);
      await save();
    }
    this.changed();
    this.refresh?.();
    return item.id;
  }

  // An outbox insert that takes a message (queue(), the replacement of a
  // retry without files) commits only while the session is unlocked. `fn`
  // makes the transaction's requests and returns its last one; in that
  // request's callback, the last moment before the commit, a set lock
  // aborts the transaction (no row). The insert resolves, and the composer
  // is cleared, only once the transaction has completed and only if the lock
  // is still unset then; otherwise it rejects and the draft stays. A lock
  // that arrives after the commit finds the row as pre-lock data: a removal
  // purges it, a lock keeps it locked with the rest of the outbox.
  async lockedInsert(fn) {
    await this.write(async (t) => {
      await result(await fn(t));
      const gate = this.gateError();
      if (gate) throw gate; // transaction() aborts the transaction
    });
    const gate = this.gateError();
    if (gate) throw gate;
  }

  async setState(item, state, reason) {
    await this.write(async (t) => {
      const current = await result(t.outbox.get([this.p, item.id]));
      if (current && current.state !== 'failed_access') t.outbox.put({ ...current, state, reason });
    });
  }

  // design: undo (W242). Queue a deletion in the shared offline outbox so
  // Undo can cancel it within DELETE_UNDO_MS, while a closed app, crash,
  // reload, lost connection or second tab still sends it exactly once.
  async queueDelete(c, messageId, { seq = null, thread_root_seq = null, delayMs = DELETE_UNDO_MS } = {}) {
    const gate = this.gateError();
    if (gate) throw gate;
    if (!Number.isSafeInteger(c) || messageId == null) throw new Error('invalid delete');
    const id = 'del:' + c + ':' + messageId;
    const created = now();
    const send_at = created + Math.max(0, Number(delayMs) || 0);
    const item = {
      p: this.p,
      id,
      kind: 'delete',
      // A page from before Undo, still open in another tab, reads this row as a
      // message. These keep it out of that page's sending.
      body: '',
      files: [],
      c,
      message_id: messageId,
      ...(seq != null ? { seq } : {}),
      ...(thread_root_seq != null ? { thread_root_seq } : {}),
      created,
      send_at,
      state: 'review',
    };
    await this.lockedInsert(async (t) => {
      const x = await this.profile(t);
      if (x.paused || x.locked) throw new Error('outbox is paused');
      const existing = await result(t.outbox.get([this.p, id]));
      if (existing) {
        return t.outbox.put({ ...existing, send_at: Math.min(existing.send_at ?? send_at, send_at) });
      }
      return t.outbox.put(item);
    });
    this.changed();
    if (send_at <= now()) this.flushDueDeletes().catch(() => {});
    else this.scheduleDeletes();
    return { id, send_at };
  }

  // Cancel a waiting deletion before deliver() sends it. Runs under the
  // cross-tab serial lock so Undo never races with delivery in another tab.
  async undoDelete(id) {
    return this.serial(async () => {
      if (this.closed || this.lockedNow) return { undone: false, reason: 'locked' };
      let undone = false;
      let removed = null;
      await this.write(async (t) => {
        const x = await this.profile(t);
        if (x.locked || this.lockedNow) return;
        const item = await result(t.outbox.get([this.p, id]));
        // Once a request went out the host may have deleted it already.
        if (!item || item.kind !== 'delete' || item.tried) return;
        t.outbox.delete([this.p, id]);
        undone = true;
        removed = item;
      });
      if (undone && !this.closed) {
        this.rows.postMessage({ p: this.p, deleteUndone: id });
        this.dispatchEvent(new CustomEvent('deleteundone', { detail: { id } }));
        this.changed();
        this.scheduleDeletes();
      }
      return { undone, item: removed, reason: undone ? null : 'sent' };
    });
  }

  scheduleDeletes() {
    clearTimeout(this.deleteTimer);
    this.deleteTimer = null;
    if (this.closed || this.lockedNow || this.removedNow) return;
    this.outbox()
      .then((items) => {
        if (this.closed || this.lockedNow || this.removedNow) return;
        const deletes = items.filter((o) => o.kind === 'delete');
        if (!deletes.length) return;
        const earliest = Math.min(...deletes.map((o) => o.send_at ?? 0));
        const wait = Math.max(0, earliest - now(), (this.deleteRetryAt ?? 0) - now());
        clearTimeout(this.deleteTimer);
        this.deleteTimer = setTimeout(() => {
          this.deleteTimer = null;
          this.flushDueDeletes().catch(() => {});
        }, wait);
      })
      .catch(() => {});
  }

  async flushDueDeletes() {
    if (this.closed || this.lockedNow || this.removedNow) return;
    if (!navigator.onLine || this.offlineView || this.view) {
      // Offline when the 5s window ends: tell the page to close Undo, and
      // keep the deletion queued until the connection returns. Only this
      // page: other tabs run their own timer, and would answer this one.
      this.dispatchEvent(new Event('change'));
      return;
    }
    const syncedChannels = new Set();
    // Until this attempt succeeds the next one waits: 2 s, doubling to 1 min.
    const tries = (this.deleteTries = (this.deleteTries ?? 0) + 1);
    this.deleteRetryAt = now() + Math.min(60_000, 1000 * 2 ** Math.min(tries, 6));
    await this.serial(async () => {
      try {
        const x = await this.verify();
        if (x.paused) return;
        await this.deliver(undefined, { syncedChannels, retryDeletes: true });
        this.deleteTries = this.deleteRetryAt = 0;
        for (const c of syncedChannels) {
          try {
            await this.permission(c);
            await this.syncChannel(c);
          } catch (err) {
            if (!(err instanceof HostError && ['forbidden', 'not_found'].includes(err.message)))
              throw err;
          }
        }
      } finally {
        this.changed();
        this.scheduleDeletes();
      }
    });
  }

  async flushDeletesForSignOut() {
    if (this.closed || this.lockedNow || this.removedNow || !navigator.onLine || this.offlineView || this.view) {
      return (await this.outbox()).filter((o) => o.kind === 'delete');
    }
    try {
      await this.serial(async () => {
        await this.verify();
        await this.deliver(undefined, { forceDeletes: true });
      });
    } catch {}
    return (await this.outbox()).filter((o) => o.kind === 'delete');
  }

  async deliver(confirmedId, { forceDeletes = false, retryDeletes = forceDeletes, syncedChannels = null } = {}) {
    const items = (await this.outbox()).sort((a, b) => a.created - b.created);
    for (const item of items) {
      if (item.kind === 'delete') {
        if (confirmedId && confirmedId !== item.id) continue;
        if (!forceDeletes && confirmedId !== item.id && (item.send_at ?? 0) > now()) continue;
        // A sync leaves a refused try to its own timer.
        if (!retryDeletes && (this.deleteRetryAt ?? 0) > now()) continue;
        const x = await this.read((t) => this.profile(t));
        if (x.locked || (!forceDeletes && x.paused)) return;
        try {
          const gate = this.gateError();
          if (gate) throw gate;
          if (!item.tried) await this.write((t) => t.outbox.put({ ...item, tried: true }));
          await this.host('history', { op: 'delete_message', channel_id: item.c, message_id: item.message_id });
          await this.write((t) => t.outbox.delete([this.p, item.id]));
          syncedChannels?.add(item.c);
          if (!this.closed) {
            const detail = { id: item.id, channel: item.c, message_id: item.message_id };
            this.rows.postMessage({ p: this.p, deleteSent: detail });
            this.dispatchEvent(new CustomEvent('deletesent', { detail }));
          }
        } catch (err) {
          if (!(err instanceof HostError)) throw err;
          if (err.message === 'not_found') {
            await this.write((t) => t.outbox.delete([this.p, item.id]));
            syncedChannels?.add(item.c);
            if (!this.closed) {
              const detail = { id: item.id, channel: item.c, message_id: item.message_id };
              this.rows.postMessage({ p: this.p, deleteSent: detail });
              this.dispatchEvent(new CustomEvent('deletesent', { detail }));
            }
            continue;
          }
          if (
            [
              'server_busy',
              'rate_limited',
              'unauthenticated',
              'member_removed',
              'internal_error',
            ].includes(err.message)
          )
            throw err;
          // Permanent refusal (e.g. forbidden): drop the pending deletion so
          // the message returns in place and tell the page why.
          await this.write((t) => t.outbox.delete([this.p, item.id]));
          if (!this.closed) {
            const detail = { id: item.id, channel: item.c, message_id: item.message_id, reason: err.message };
            this.rows.postMessage({ p: this.p, deleteFailed: detail });
            this.dispatchEvent(new CustomEvent('deletefailed', { detail }));
          }
        }
        continue;
      }
      if (item.state === 'failed_access' || (confirmedId && confirmedId !== item.id)) continue;
      const x = await this.read((t) => this.profile(t));
      if (x.paused || x.locked) return;
      const key = { channel_id: item.c, client_message_id: item.id };
      try {
        const gate = this.gateError();
        if (gate) throw gate;
        await this.permission(item.c);
        const receipt = await this.host('history', { op: 'get_receipt', ...key });
        if (receipt.status === 'not_found') {
          if (
            confirmedId !== item.id &&
            (item.state !== 'pending' || now() - item.created >= HOUR)
          ) {
            if (item.state === 'pending') await this.setState(item, 'review');
            continue;
          }
          const uploads = [];
          for (const f of item.files) {
            const started = await this.host('history', {
              op: 'start_upload',
              channel_id: item.c,
              client_upload_id: f.id,
              filename: f.name,
              content_type: f.type,
              size_bytes: f.blob.size,
              inline: INLINE.includes(f.type),
              ...(f.width > 0 && f.height > 0 ? { width: f.width, height: f.height } : {}),
            });
            let offset = started.received_bytes;
            let maxChunk = uploadSize(started);
            if (!Number.isSafeInteger(offset) || offset < 0 || offset > f.blob.size)
              throw new Error('invalid upload offset');
            while (offset < f.blob.size) {
              if ((await this.read((t) => this.profile(t))).paused) return;
              const chunk = new Uint8Array(
                await f.blob.slice(offset, offset + maxChunk).arrayBuffer(),
              );
              const reply = await this.host('history', {
                op: 'upload_chunk',
                channel_id: item.c,
                upload_id: started.upload_id,
                offset,
                data_b64: bytes64(chunk),
              });
              maxChunk = uploadSize(reply);
              offset += chunk.length;
              if (reply.received_bytes !== offset) throw new Error('invalid upload acknowledgement');
            }
            uploads.push(started.upload_id);
          }
          if ((await this.read((t) => this.profile(t))).paused) return;
          if (confirmedId !== item.id && now() - item.created >= HOUR) {
            await this.setState(item, 'review');
            continue;
          }
          await this.host('history', {
            op: 'send_message',
            ...key,
            body: item.body,
            upload_ids: uploads,
            ...(item.reply_to_seq != null ? { reply_to_seq: item.reply_to_seq } : {}),
            ...(item.thread_root_seq != null ? { thread_root_seq: item.thread_root_seq } : {}),
          });
          this.dispatchEvent(new Event('messagesent'));
        } else if (!['delivered', 'deleted'].includes(receipt.status)) {
          throw new Error('invalid delivery receipt');
        }
        await this.write((t) => t.outbox.delete([this.p, item.id]));
      } catch (err) {
        if (!(err instanceof HostError)) throw err; // Lost ACKs stay pending.
        if (
          [
            'server_busy',
            'rate_limited',
            'unauthenticated',
            'member_removed',
            'internal_error',
          ].includes(err.message)
        )
          throw err;
        if (err.message === 'forbidden') {
          // A refused send says nothing about access: the channel's own
          // check decides (lost access purges and marks it failed_access).
          try {
            await this.permission(item.c);
          } catch (check) {
            if (check instanceof HostError && ['forbidden', 'not_found'].includes(check.message)) continue;
            throw check;
          }
        }
        await this.setState(item, 'failed', err.message === 'conflict:thread_root_gone' && err.detail === 'expired' ? 'conflict:thread_root_gone:expired' : err.message);
        // A linked DM now continues elsewhere (cross-dm.mjs): the page reads its route again.
        if (err.message === 'conflict:dm_redirected') try { this.onDmRedirected?.(item.c, err); } catch {}
      }
    }
  }

  // The text and file list are immutable for an outbox id. Recheck the
  // mutable state inside the same cross-tab lock as the requested action.
  checkOutboxItem(item, expected) {
    if (expected && (!item || item.id !== expected.id || item.state !== expected.state || item.reason !== expected.reason))
      throw new Error('message changed');
  }
  async flush(confirmedId, expected = null) {
    return this.serial(async () => {
      await this.verify();
      if (expected) this.checkOutboxItem((await this.outbox()).find((o) => o.id === confirmedId), expected);
      try {
        await this.deliver(confirmedId);
      } finally {
        this.changed();
      }
    });
  }

  // A message whose files the host refused, sent again as text alone. The
  // original's receipt is checked first: if it reached the host after all,
  // nothing is re-sent. Otherwise the original is swapped for a text-only
  // replacement in one transaction, and its new id is returned for flush().
  async retryWithoutFiles(id, expected = null) {
    return this.serial(async () => {
      await this.verify();
      const item = (await this.outbox()).find((o) => o.id === id);
      this.checkOutboxItem(item, expected);
      if (!item || item.state !== 'failed' || !item.body.trim()) return null;
      await this.permission(item.c);
      const receipt = await this.host('history', { op: 'get_receipt', channel_id: item.c, client_message_id: item.id });
      if (receipt.status !== 'not_found') {
        if (!['delivered', 'deleted'].includes(receipt.status)) throw new Error('invalid delivery receipt');
        await this.write((t) => t.outbox.delete([this.p, item.id]));
        this.changed();
        return null;
      }
      const replacement = { ...item, id: crypto.randomUUID(), created: now(), state: 'pending', files: [] };
      delete replacement.reason;
      await this.lockedInsert(async (t) => {
        const x = await this.profile(t);
        if (x.locked || this.lockedNow) throw new Error('sign in again');
        this.checkOutboxItem(await result(t.outbox.get([this.p, item.id])), item);
        t.outbox.delete([this.p, item.id]);
        return t.outbox.add(replacement);
      });
      this.changed();
      return replacement.id;
    });
  }

  // Discarding an item ends what shows it here and in other tabs at once
  // ('discarded', with its id), before their outbox is read again.
  async discard(id, expected = null) {
    await this.serial(() =>
      this.write(async (t) => {
        const x = await this.profile(t);
        if (x.locked || this.lockedNow) throw new Error('sign in again');
        if (expected) this.checkOutboxItem(await result(t.outbox.get([this.p, id])), expected);
        t.outbox.delete([this.p, id]);
      }),
    );
    if (!this.closed) {
      this.rows.postMessage({ p: this.p, discarded: id });
      this.dispatchEvent(new CustomEvent('discarded', { detail: { id } }));
    }
    this.changed();
  }

  async pauseSignOut(paused = true) {
    await this.write(async (t) => {
      const x = await this.profile(t);
      t.profiles.put({ ...x, paused });
    });
    this.changed();
    return this.outbox();
  }

  // Confirmation clears this membership locally, even if the server is
  // unreachable. The session ends when that purge commits: a 'signedout'
  // (detail.local) here and at once in the profile's other tabs, then this
  // client closes. The result, later, tells whether remote revocation
  // succeeded; nothing waits for it.
  async confirmSignOut() {
    let retire = false;
    const token = await this.serial(async () => {
      const x = await this.read((t) => this.profile(t));
      if (!x.paused) throw new Error('pause outgoing sends before confirming sign-out');
      await this.write(async (t) => {
        const profile = await this.profile(t);
        for (const name of ['channels', 'messages', 'outbox']) {
          for (const key of await result(t[name].index('profile').getAllKeys(this.p)))
            t[name].delete(key);
        }
        const revoked = [...new Set([...(profile.revoked || []), this.tokenHash])];
        const owner = await result(t.settings.get(PHONE));
        if (!owner || owner.p === this.p) {
          t.settings.delete(PHONE);
          retire = true;
        }
        t.profiles.put({ p: this.p, generation: crypto.randomUUID(), revoked });
      });
      const token = this.token;
      // Posted first: this page's own teardown closes this client.
      if (!this.closed) this.events.postMessage({ p: this.p, signedOut: true });
      this.dispatchEvent(new CustomEvent('signedout', { detail: { local: true } }));
      this.close();
      return token;
    });
    if (retire) await retirePhone();
    try {
      await transport(this, token, 'account', { op: 'sign_out' }, this.pin);
      return { remoteRevoked: true };
    } catch (err) {
      return {
        remoteRevoked:
          err instanceof HostError && ['member_removed', 'unauthenticated'].includes(err.message),
      };
    }
  }

  close() {
    this.closed = true;
    this.rowCache?.clear();
    this.cancel.abort();
    clearInterval(this.poll);
    if (this.onResume) {
      document.removeEventListener('visibilitychange', this.onResume);
      window.removeEventListener('pageshow', this.onResume);
    }
    if (this.refresh) window.removeEventListener('online', this.refresh);
    clearTimeout(this.timer);
    clearTimeout(this.deleteTimer);
    this.idleRun?.cancel?.();
    this.idleQueue = [];
    this.events.close();
    this.rows.close();
    this.db.close();
    this.token = '';
  }
}
