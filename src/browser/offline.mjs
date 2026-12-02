// Same-origin storage for an already loaded Noise web client. A fresh page
// authenticates online before it can open an account's local history.
const HOUR = 3_600_000;
const DEFAULT_LIMIT = 250_000_000;
const CHUNK = 64 * 1024;
const stores = ['profiles', 'channels', 'messages', 'outbox', 'settings'];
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

function uploadSize(reply) {
  const bytes = reply.max_chunk_bytes ?? CHUNK;
  if (!Number.isSafeInteger(bytes) || bytes < 1 || bytes > CHUNK)
    throw new Error('invalid host upload chunk limit');
  return bytes;
}

async function rpc(token, area, command, pin, cancel, keepalive = false) {
  const background =
    area === 'events' ||
    (area === 'history' && ['sync', 'upload_chunk', 'download_chunk'].includes(command.op));
  const response = await fetch('/api/v1/request', {
    method: 'POST',
    redirect: 'error',
    cache: 'no-store',
    priority: background ? 'low' : 'auto',
    credentials: 'omit',
    keepalive,
    headers: { 'Content-Type': 'application/json', ...(pin ? { 'X-Noise-Server-Pin': pin } : {}) },
    signal: AbortSignal.any([AbortSignal.timeout(15_000), ...(cancel ? [cancel] : [])]),
    body: JSON.stringify({ session: token, request: { area, command } }),
  });
  if (!response.ok) throw new Error('HTTP ' + response.status);
  const data = await response.json();
  if (data.ok === false && typeof data.error === 'string') throw new HostError(data.error);
  if (data.ok !== true || data.result == null) throw new Error('invalid Noise response');
  return data.result;
}

function identity(who) {
  if (!/^[0-9a-f]{64}$/i.test(who.server_pin) || !Number.isSafeInteger(who.member_id))
    throw new Error('server did not identify the membership');
  return who.server_pin.toLowerCase() + ':' + who.member_id;
}

const localRows = (store, p) => result(store.index('profile').getAll(p));

async function purgeChannel(t, p, c) {
  t.channels.delete([p, c]);
  for (const m of await localRows(t.messages, p)) {
    if (m.c === c) t.messages.delete([p, c, m.seq]);
  }
  for (const item of await localRows(t.outbox, p)) {
    if (item.c !== c) continue;
    item.state = 'failed_access';
    t.outbox.put(item);
  }
}

function cost(m) {
  return m.metadataBytes + m.attachments.reduce((n, f) => n + (f.blob?.size || 0), 0);
}

function newest(a, b) {
  return b.created_at_ms - a.created_at_ms || b.message_id - a.message_id || a.p.localeCompare(b.p);
}

async function trim(t, maximum, free = 0) {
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
    if (changed) t.messages.put(m);
  }
  for (const m of rows) {
    if (used <= target) break;
    used -= m.metadataBytes;
    t.messages.delete([m.p, m.c, m.seq]);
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

async function hexDigest(blob) {
  const bytes = new Uint8Array(await crypto.subtle.digest('SHA-256', await blob.arrayBuffer()));
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

export class NoiseOffline extends EventTarget {
  static async open(token, { autoSync = true, serverPin } = {}) {
    const client = await navigator.locks.request('noise-offline-v1', async () => {
      const who = await rpc(token, 'account', { op: 'whoami' }, serverPin);
      const client = new NoiseOffline(await database(), identity(who), token);
      try {
        await client.activate();
        return client;
      } catch (err) {
        client.close();
        throw err;
      }
    });
    try {
      await client.sweep();
      client.onResume = () =>
        client
          .sweep()
          .catch((error) => client.dispatchEvent(new CustomEvent('syncerror', { detail: error })));
      document.addEventListener('visibilitychange', client.onResume);
      window.addEventListener('pageshow', client.onResume);
      if (autoSync) {
        client.refresh = () => {
          if (!navigator.onLine || client.refreshing || client.closed) return;
          client.refreshing = client
            .sync()
            .catch((error) => {
              client.dispatchEvent(new CustomEvent('syncerror', { detail: error }));
            })
            .finally(() => {
              client.refreshing = null;
            });
        };
        window.addEventListener('online', client.refresh);
        client.poll = setInterval(client.refresh, 30_000);
        client.refresh();
      }
      return client;
    } catch (err) {
      client.close();
      throw err;
    }
  }

  constructor(db, p, token) {
    super();
    this.cancel = new AbortController();
    this.db = db;
    this.p = p;
    this.pin = p.split(':')[0];
    this.token = token;
    this.events = new BroadcastChannel('noise-offline-v1');
    this.events.onmessage = (e) => {
      if (e.data === this.p) this.dispatchEvent(new Event('change'));
    };
    this.timer = null;
  }

  serial(fn) {
    return navigator.locks.request('noise-offline-v1', fn);
  }
  write(fn) {
    return transaction(this.db, stores, 'readwrite', fn);
  }
  read(fn) {
    return transaction(this.db, stores, 'readonly', fn);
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

  async activate(token = this.token) {
    const p = this.p;
    const tokenHash = await hexDigest(new Blob([token]));
    const generation = await this.write(async (t) => {
      const x = (await result(t.profiles.get(p))) || { p, generation: crypto.randomUUID() };
      if (x.revoked?.includes(tokenHash)) throw new Error('session revoked');
      if (x.locked) {
        // Other tabs still hold their pre-recovery sessions. They must
        // authenticate again before accessing this resumed device profile.
        x.generation = crypto.randomUUID();
        x.locked = false;
        for (const item of await localRows(t.outbox, p)) {
          if (item.state === 'pending') {
            item.state = 'review';
            t.outbox.put(item);
          }
        }
      }
      t.profiles.put(x);
      return x.generation;
    });
    this.generation = generation;
    this.tokenHash = tokenHash;
    this.token = token;
  }

  // Reuse after a recovery prompt. Different accounts open their own instance.
  async signIn(token) {
    return this.serial(async () => {
      if (identity(await rpc(token, 'account', { op: 'whoami' }, this.pin)) !== this.p)
        throw new Error('identity changed');
      await this.activate(token);
      this.changed();
    });
  }

  leaveWorkspace(clientId) {
    return rpc(this.token, 'account', { op: 'leave_workspace', client_id: clientId }, this.pin, undefined, true);
  }

  async host(area, cmd) {
    try {
      return await rpc(this.token, area, cmd, this.pin, this.cancel.signal);
    } catch (err) {
      if (err instanceof HostError && ['unauthenticated', 'member_removed'].includes(err.message)) {
        await this.write(async (t) => {
          const x = await this.profile(t);
          x.revoked ||= [];
          if (!x.revoked.includes(this.tokenHash)) {
            x.revoked.push(this.tokenHash);
            x.locked = true;
          }
          if (err.message === 'member_removed') {
            for (const ch of await localRows(t.channels, this.p))
              await purgeChannel(t, this.p, ch.c);
            for (const item of await localRows(t.outbox, this.p)) {
              item.state = 'failed_access';
              t.outbox.put(item);
            }
          }
          t.profiles.put(x);
        });
        this.changed();
      }
      if (
        err instanceof HostError &&
        ['forbidden', 'not_found'].includes(err.message) &&
        cmd.channel_id != null &&
        (cmd.op === 'check_channel' || err.message === 'forbidden')
      ) {
        await this.write((t) => purgeChannel(t, this.p, cmd.channel_id));
        this.changed();
      }
      throw err;
    }
  }

  async verify() {
    const who = await this.host('account', { op: 'whoami' });
    if (identity(who) !== this.p) throw new Error('identity changed');
    const x = await this.read((t) => this.profile(t));
    if (x.locked || x.revoked?.includes(this.tokenHash)) throw new Error('sign in again');
    return x;
  }

  async permission(c) {
    const began = now();
    const knownKind = this.channelKinds?.get(c);
    let check;
    try {
      check = await this.host('account', { op: 'check_channel', channel_id: c, kind: knownKind || 'text' });
    } catch (err) {
      if (!knownKind && err instanceof HostError && err.message === 'not_found') {
        check = await this.host('account', { op: 'check_channel', channel_id: c, kind: 'voice' });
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
  }

  // Call on sign-in, network reconnection or a background refresh. No timer
  // starts a network operation on a tab which the application has disconnected.
  async sync() {
    return this.serial(async () => {
      if ((await this.verify()).paused) return;
      const { channels, dms = [] } = await this.host('account', { op: 'list_channels' });
      if (!Array.isArray(channels)) throw new Error('invalid channel discovery');
      if (!this.channelKinds) this.channelKinds = new Map();
      this.channelKinds.clear();
      for (const c of channels) {
        if (c.accessible && (c.kind === 'text' || c.kind === 'voice')) {
          this.channelKinds.set(c.channel_id, c.kind);
        }
      }
      if (Array.isArray(dms)) {
        for (const d of dms) this.channelKinds.set(d.channel_id, 'text');
      }
      const active = new Set([
        ...channels.filter((c) => c.accessible && (c.kind === 'text' || c.kind === 'voice')).map((c) => c.channel_id),
        ...(Array.isArray(dms) ? dms.map((d) => d.channel_id) : []),
      ]);
      await this.write(async (t) => {
        for (const ch of await localRows(t.channels, this.p)) {
          if (!active.has(ch.c)) await purgeChannel(t, this.p, ch.c);
        }
      });
      try {
        // Resolve outstanding receipts before spending bandwidth on backfill.
        await this.deliver();
        for (const c of active) {
          try {
            await this.permission(c);
            await this.syncChannel(c, { refreshRecent: true });
          } catch (err) {
            if (!(err instanceof HostError && ['forbidden', 'not_found'].includes(err.message)))
              throw err;
          }
        }
        await this.backfill();
      } finally {
        await this.sweep();
        this.changed();
      }
    });
  }

  async syncOne(c, refreshRecent = true) {
    return this.serial(async () => {
      if ((await this.verify()).paused) return;
      try {
        await this.deliver();
        await this.permission(c);
        await this.syncChannel(c, { refreshRecent });
      } catch (err) {
        if (!(err instanceof HostError && ['forbidden', 'not_found'].includes(err.message)))
          throw err;
      } finally {
        await this.sweep();
        this.changed();
      }
    });
  }

  async syncChannel(c, { refreshRecent = false } = {}) {
    let again = true;
    let firstPass = true;
    while (again) {
      const ch = await this.read((t) => result(t.channels.get([this.p, c])));
      if (!ch) return;
      const began = now();
      const afterSeq = firstPass && refreshRecent && ch.seq > 0 ? Math.max(0, ch.seq - 50) : ch.seq;
      firstPass = false;
      const page = await this.host('history', {
        op: 'sync',
        channel_id: c,
        after_seq: afterSeq,
        ...(ch.change != null ? { after_change_seq: ch.change } : {}),
      });
      if (
        page.channel_id !== c ||
        !Number.isFinite(page.server_time_ms) ||
        !Array.isArray(page.messages)
      )
        throw new Error('invalid history page');
      const persist = () =>
        this.write(async (t) => {
          const ch = await result(t.channels.get([this.p, c]));
          if (!ch) return;
          const rows = (await localRows(t.messages, this.p)).filter((m) => m.c === c);
          if (page.snapshot_required) {
            for (const m of rows) t.messages.delete([this.p, c, m.seq]);
            ch.seq = 0;
            ch.change = null;
            t.channels.put(ch);
            return;
          }
          const ttl = page.policy.retention_secs;
          const removed = new Set(page.deletions.map((x) => x.seq));
          for (const m of rows) {
            if (
              removed.has(m.seq) ||
              (ttl != null && m.created_at_ms + ttl * 1000 <= page.server_time_ms)
            ) {
              t.messages.delete([this.p, c, m.seq]);
              continue;
            }
            const expires =
              ttl == null ? null : began + m.created_at_ms + ttl * 1000 - page.server_time_ms;
            if (m.expires !== expires) {
              m.expires = expires;
              t.messages.put(m);
            }
          }
          for (const row of page.messages) {
            const m = {
              ...row,
              p: this.p,
              c,
              expires:
                row.expires_at_ms == null ? null : began + row.expires_at_ms - page.server_time_ms,
              metadataBytes: new TextEncoder().encode(JSON.stringify(row)).length,
            };
            const cached = rows.find((r) => r.seq === m.seq);
            for (const file of m.attachments) {
              const old = cached?.attachments.find(
                (a) => a.attachment_id === file.attachment_id && a.sha256 === file.sha256,
              );
              if (old?.blob) file.blob = old.blob;
            }
            t.messages.put(m);
          }
          ch.seq = Math.max(ch.seq, page.next_after_seq ?? ch.seq);
          ch.change = page.next_change_seq;
          ch.lastSync = began;
          ch.attachmentPolicy = {bytes:page.policy.max_file_bytes, count:page.policy.max_attachments_per_message};
          t.channels.put(ch);
          const maximum = (await result(t.settings.get('limit'))) ?? DEFAULT_LIMIT;
          await trim(t, maximum);
        });
      try {
        await persist();
      } catch (err) {
        if (err.name !== 'QuotaExceededError') throw err;
        const bytes = new TextEncoder().encode(JSON.stringify(page)).length;
        await this.write((t) => trim(t, Infinity, bytes + 65_536));
        await persist();
      }
      again = page.snapshot_required || page.has_more || page.has_more_deletions;
    }
  }

  async backfill() {
    const estimate = await navigator.storage.estimate();
    // Quota also includes this origin's other storage and protected outbox.
    const logical = await this.read(async (t) =>
      (await result(t.messages.getAll())).reduce((n, m) => n + cost(m), 0),
    );
    const browserLimit =
      Number.isFinite(estimate.quota) && Number.isFinite(estimate.usage)
        ? logical + Math.max(0, estimate.quota - estimate.usage)
        : Infinity;
    const rows = (await this.read((t) => localRows(t.messages, this.p))).sort(newest);
    for (const m of rows) {
      for (const f of m.attachments.filter((f) => !f.blob)) {
        const permitted = await this.read(async (t) => {
          const ch = await result(t.channels.get([this.p, m.c]));
          if (!ch || (ch.private && ch.lease <= now()) || (m.expires != null && m.expires <= now()))
            return false;
          const maximum = Math.min(
            browserLimit,
            (await result(t.settings.get('limit'))) ?? DEFAULT_LIMIT,
          );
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
        if (!permitted) continue;
        const parts = [];
        let offset = 0;
        try {
          while (offset < f.size_bytes) {
            const part = await this.host('history', {
              op: 'download_chunk',
              channel_id: m.c,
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
        } catch (err) {
          if (
            err instanceof HostError &&
            ['forbidden', 'not_found', 'expired'].includes(err.message)
          )
            continue;
          throw err;
        }
        const blob = new Blob(parts, { type: f.content_type });
        if ((await hexDigest(blob)) !== f.sha256) throw new Error('attachment digest mismatch');
        try {
          const saveFile = () =>
            this.write(async (t) => {
              const row = await result(t.messages.get([this.p, m.c, m.seq]));
              if (!row || (row.expires != null && row.expires <= now())) return;
              const slot = row.attachments.find((a) => a.attachment_id === f.attachment_id);
              if (slot) slot.blob = blob;
              t.messages.put(row);
              await trim(t, (await result(t.settings.get('limit'))) ?? DEFAULT_LIMIT);
            });
          try {
            await saveFile();
          } catch (err) {
            if (err.name !== 'QuotaExceededError') throw err;
            // Browser quotas are approximate. Free only older downloaded bytes,
            // leaving newer files, filenames and the user's queued work intact.
            const released = await this.write(async (t) => {
              const older = (await result(t.messages.getAll()))
                .filter((r) => newest(r, m) > 0)
                .sort(newest)
                .reverse();
              let freed = 0;
              for (const old of older) {
                for (const entry of old.attachments) {
                  if (entry.blob) {
                    freed += entry.blob.size;
                    delete entry.blob;
                  }
                }
                t.messages.put(old);
                if (freed >= blob.size + 4096) break;
              }
              return freed;
            });
            if (released) await saveFile();
          }
        } catch (err) {
          if (err.name === 'QuotaExceededError') return;
          throw err;
        }
      }
    }
  }

  async sweep() {
    if (this.closed) return;
    const scan = await this.write(async (t) => {
      const at = now();
      let next = Infinity;
      let changed = false;
      for (const ch of await localRows(t.channels, this.p)) {
        if (!ch.private || !ch.lease) continue;
        if (ch.lease <= at) {
          t.channels.put({ ...ch, lease: 0 });
          changed = true;
        } else next = Math.min(next, ch.lease);
      }
      for (const m of await localRows(t.messages, this.p)) {
        if (m.expires == null) continue;
        if (m.expires <= at) {
          t.messages.delete([this.p, m.c, m.seq]);
          changed = true;
        } else next = Math.min(next, m.expires);
      }
      return { changed, next };
    });
    clearTimeout(this.timer);
    if (!this.closed && Number.isFinite(scan.next))
      this.timer = setTimeout(
        () => {
          this.sweep().catch((error) =>
            this.dispatchEvent(new CustomEvent('syncerror', { detail: error })),
          );
        },
        Math.min(2_147_000_000, Math.max(1, Math.ceil(scan.next - now()))),
      );
    if (scan.changed) this.changed();
  }

  async history(c) {
    await this.sweep();
    return this.read(async (t) => {
      const x = await this.profile(t);
      const ch = await result(t.channels.get([this.p, c]));
      const locked = !ch || (ch.private && (x.locked || now() >= ch.lease));
      const messages = locked
        ? []
        : (await localRows(t.messages, this.p))
            .filter((m) => m.c === c && (m.expires == null || now() < m.expires))
            .sort((a, b) => a.seq - b.seq);
      return { locked, sessionLocked: !!x.locked, lastSync: ch?.lastSync ?? null, attachmentPolicy: ch?.attachmentPolicy, messages };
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
        await trim(t, bytes);
      }),
    );
    this.changed();
  }

  async outbox() {
    return this.read(async (t) => {
      await this.profile(t);
      return localRows(t.outbox, this.p);
    });
  }

  // Only the author's text and immutable file bytes enter the outbox. A
  // cached reply preview must stay in the channel's evictable history.
  async queue(c, body, files = [], opts = {}) {
    if (
      typeof body !== 'string' ||
      !Array.isArray(files) ||
      files.length > 16 ||
      (!body && !files.length)
    )
      throw new Error('invalid message');
    const created = now();
    const item = {
      p: this.p,
      id: crypto.randomUUID(),
      c,
      body,
      ...(opts?.reply_to_seq != null ? { reply_to_seq: opts.reply_to_seq } : {}),
      created,
      state: 'pending',
      files: files.map((f) => {
        if (!(f instanceof Blob) || !f.name)
          throw new TypeError('queued attachments require named files');
        return {
          id: crypto.randomUUID(),
          name: f.name,
          type: f.type || 'application/octet-stream',
          blob: f,
        };
      }),
    };
    const save = () =>
      this.write(async (t) => {
        const x = await this.profile(t);
        if (x.paused || x.locked) throw new Error('outbox is paused');
        const ch = await result(t.channels.get([this.p, c]));
        if (!ch || (ch.private && ch.lease <= now())) throw new Error('channel access expired');
        t.outbox.add(item);
      });
    try {
      await save();
    } catch (err) {
      if (err.name !== 'QuotaExceededError') throw err;
      const size = files.reduce((n, f) => n + f.size, new TextEncoder().encode(body).length);
      await this.write((t) => trim(t, Infinity, size + 65_536));
      await save();
    }
    this.changed();
    this.refresh?.();
    return item.id;
  }

  async setState(item, state, reason) {
    await this.write(async (t) => {
      const current = await result(t.outbox.get([this.p, item.id]));
      if (current && current.state !== 'failed_access') t.outbox.put({ ...current, state, reason });
    });
  }

  async deliver(confirmedId) {
    const items = (await this.outbox()).sort((a, b) => a.created - b.created);
    for (const item of items) {
      if (item.state === 'failed_access' || (confirmedId && confirmedId !== item.id)) continue;
      const x = await this.read((t) => this.profile(t));
      if (x.paused || x.locked) return;
      const key = { channel_id: item.c, client_message_id: item.id };
      try {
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
              inline: ['image/png', 'image/jpeg', 'image/webp', 'image/gif', 'image/avif'].includes(
                f.type,
              ),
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
          });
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
        if (err.message === 'forbidden') continue; // host() already purged.
        await this.setState(item, 'failed', err.message);
      }
    }
  }

  async flush(confirmedId) {
    return this.serial(async () => {
      await this.verify();
      try {
        await this.deliver(confirmedId);
      } finally {
        this.changed();
      }
    });
  }

  async discard(id) {
    await this.serial(() =>
      this.write(async (t) => {
        await this.profile(t);
        t.outbox.delete([this.p, id]);
      }),
    );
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
  // unreachable. The result tells the caller whether remote revocation succeeded.
  async confirmSignOut() {
    return this.serial(async () => {
      const x = await this.read((t) => this.profile(t));
      if (!x.paused) throw new Error('pause outgoing sends before confirming sign-out');
      await this.write(async (t) => {
        const profile = await this.profile(t);
        for (const name of ['channels', 'messages', 'outbox']) {
          for (const key of await result(t[name].index('profile').getAllKeys(this.p)))
            t[name].delete(key);
        }
        const revoked = [...new Set([...(profile.revoked || []), this.tokenHash])];
        t.profiles.put({ p: this.p, generation: crypto.randomUUID(), revoked });
      });
      const token = this.token;
      this.changed();
      this.close();
      try {
        await rpc(token, 'account', { op: 'sign_out' }, this.pin);
        return { remoteRevoked: true };
      } catch (err) {
        return {
          remoteRevoked:
            err instanceof HostError && ['member_removed', 'unauthenticated'].includes(err.message),
        };
      }
    });
  }

  close() {
    this.closed = true;
    this.cancel.abort();
    clearInterval(this.poll);
    if (this.onResume) {
      document.removeEventListener('visibilitychange', this.onResume);
      window.removeEventListener('pageshow', this.onResume);
    }
    if (this.refresh) window.removeEventListener('online', this.refresh);
    clearTimeout(this.timer);
    this.events.close();
    this.db.close();
    this.token = '';
  }
}
