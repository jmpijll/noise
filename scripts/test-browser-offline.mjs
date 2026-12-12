// Run from the repository root after building noise-server. A temporary host
// and two throwaway memberships exercise the real HTTP and IndexedDB APIs.
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import http from 'node:http';
import dgram from 'node:dgram';
import { once } from 'node:events';
import { launchBrowser } from './browser/cdp.mjs';

const tmp = await fs.mkdtemp(path.join(os.tmpdir(), 'noise-web-cache-'));
const state = path.join(tmp, 'state');
const binary = path.resolve(
  process.argv[2] || 'target/debug/noise-server' + (process.platform === 'win32' ? '.exe' : ''),
);
const exec = (...args) => execFileSync(binary, args, { encoding: 'utf8', windowsHide: true });
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
let child, browser, base;
const fixture = http.createServer(async (req, res) => {
  try {
    if (req.url === '/' || req.url === '/second-tab') {
      res.writeHead(200, { 'content-type': 'text/html' });
      res.end(`<!doctype html><title>Noise offline test</title>
        <script type="module">
          import { NoiseOffline } from '/offline.mjs';
          window.openNoise = token => NoiseOffline.open(token, { autoSync: false });
        </script>`);
      return;
    }
    const body = [];
    for await (const part of req) body.push(part);
    const target = await fetch(base + req.url, {
      method: req.method,
      headers: {
        ...(req.method === 'POST' ? { 'Content-Type': 'application/json', Origin: origin } : {}),
        // The attachment GET carries its session as a bearer token.
        ...(req.headers.authorization ? { Authorization: req.headers.authorization } : {}),
        ...(req.headers['x-noise-server-pin']
          ? { 'x-noise-server-pin': req.headers['x-noise-server-pin'] }
          : {}),
      },
      body: req.method === 'POST' ? Buffer.concat(body) : undefined,
    });
    res.writeHead(target.status, { 'content-type': target.headers.get('content-type') });
    res.end(Buffer.from(await target.arrayBuffer()));
  } catch {
    res.writeHead(502);
    res.end();
  }
});
let origin;
try {
  fixture.listen(0, '127.0.0.1');
  await once(fixture, 'listening');
  origin = 'http://127.0.0.1:' + fixture.address().port;
  const reserve = http.createServer();
  reserve.listen(0, '127.0.0.1');
  await once(reserve, 'listening');
  const addr = '127.0.0.1:' + reserve.address().port;
  await new Promise((r) => reserve.close(r));
  const udp = dgram.createSocket('udp4');
  udp.bind(0, '127.0.0.1');
  await once(udp, 'listening');
  const rtc = '127.0.0.1:' + udp.address().port;
  await new Promise((r) => udp.close(r));
  base = 'http://' + addr;
  exec('init', state);
  const { invite } = JSON.parse(exec('bootstrap', state));
  const env = { ...process.env };
  for (const k in env) if (k.startsWith('NOISE_')) delete env[k];
  child = spawn(binary, ['host', state, '127.0.0.1:0'], {
    windowsHide: true,
    stdio: 'ignore',
    env: { ...env, NOISE_WEB_HTTP_ADDR: addr, NOISE_WEB_ORIGINS: [origin, base].join(','), NOISE_RTC_ADDR: rtc },
  });
  for (let i = 0; i < 60; i++) {
    try {
      if ((await fetch(base + '/health')).ok) break;
    } catch {}
    if (child.exitCode !== null) throw Error('host exited');
    await wait(100);
  }
  const api = async (session, area, command) => {
    const resp = await fetch(base + '/api/v1/request', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session, request: { area, command } }),
    });
    const data = await resp.json();
    assert.equal(data.ok, true, data.error);
    return data.result;
  };
  const mismatched = await fetch(base + '/api/v1/request', {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      'X-Noise-Server-Pin': '0'.repeat(64),
    },
    body: JSON.stringify({ request: { area: 'account', command: { op: 'whoami' } } }),
  });
  assert.equal(mismatched.status, 409);
  assert.equal((await mismatched.json()).error, 'server_identity_changed');
  const owner = randomBytes(32).toString('base64url');
  const guest = randomBytes(32).toString('base64url');
  const acct = (s, op, options = {}) => api(s, 'account', { op, ...options });
  await acct(null, 'join', { invite, join_secret: owner, display_name: 'test-owner' });
  const denied = await fetch(base + '/api/v1/request', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ session: owner, request: { area: 'admin', command: { op: 'stop' } } }),
  });
  assert.equal((await denied.json()).error, 'forbidden');
  const guestInvite = await acct(owner, 'create_invite', {
    expires_at: Math.floor(Date.now() / 1000) + 3600,
  });
  const member = await acct(null, 'join', {
    invite: guestInvite.invite,
    join_secret: guest,
    display_name: 'test-guest',
  });
  const account = await acct(guest, 'upgrade', {
    username: 'testguest',
    password: 'test-password-918',
  });
  const { channel_id: c } = await acct(owner, 'create_channel', {
    name: 'private',
    kind: 'text',
    private: true,
  });
  const { role_id: role } = await acct(owner, 'create_role', { name: 'reader' });
  await acct(owner, 'assign_role', { role_id: role, member_id: member.member_id });
  const grant = (on) =>
    acct(owner, 'set_channel_overrides', {
      channel_id: c,
      target_type: 'role',
      target_id: role,
      allow: on ? ['view_channels'] : [],
      deny: [],
    });
  await grant(true);
  browser = await launchBrowser({ label: 'offline-storage', disableGpu: true });
  // Drive the shipped HTML on its own origin before testing the lower-level cache.
  await browser.navigate(base + '/client/');
  const until = async expression => {
    for (let attempt = 0; attempt < 120; attempt++) {
      if (await browser.evaluate(expression)) return;
      await wait(100);
    }
    throw Error('Client did not reach ' + expression);
  };
  await browser.evaluate(`document.querySelector('#username').value='testguest';
    document.querySelector('#password').value='test-password-918';
    document.querySelector('#login').requestSubmit()`);
  await until("!document.querySelector('#panes').hidden && !document.querySelector('#message').disabled && document.querySelector('#menu-refresh').dataset.synced");
  await browser.evaluate(`document.querySelector('#message').value='Message from the signed-in client';
    document.querySelector('#compose-form').requestSubmit()`);
  await until("document.querySelector('#feed').textContent.includes('Message from the signed-in client') && !document.querySelector('#feed').textContent.includes('Queued')");
  await browser.navigate(base + '/client/');
  await until("document.querySelector('#feed').textContent.includes('Message from the signed-in client')");
  await until("document.querySelector('#menu-refresh').dataset.synced");
  const activeChannel = await browser.evaluate("Number(document.querySelector('#channels [aria-current=page]').dataset.id)");
  await browser.send('Network.enable');
  const network = offline => browser.send('Network.emulateNetworkConditions', {
    offline, latency: 0, downloadThroughput: -1, uploadThroughput: -1,
  });
  await network(true);
  try {
    await until("!navigator.onLine");
    await browser.evaluate(`document.querySelector('#message').value='Queued from the client while offline';
      document.querySelector('#compose-form').requestSubmit()`);
    // The outbox line under a queued message (mockup states: outbox).
    await until("document.querySelector('#feed .post.is-pending:last-child .post-state')?.textContent==='Offline · sends when you’re back'");
  } finally { await network(false); }
  await until("document.querySelector('#feed .post:last-child .post-text')?.textContent==='Queued from the client while offline' && !document.querySelector('#feed .post:last-child .post-state')");
  const delivered = await api(guest, 'history', {op:'sync', channel_id:activeChannel, after_seq:0});
  assert.equal(delivered.messages.filter(m => m.body === 'Queued from the client while offline').length, 1);
  await browser.evaluate(`document.querySelector('#settings-create-theme').click();
    document.querySelector('[data-palette="Lagoon"]').click();
    document.querySelector('#theme-name').value='Lagoon at night';
    document.querySelector('#save-theme').click()`);
  await until("!document.querySelector('#theme-editor').open && document.body.dataset.theme==='custom'");
  // Custom themes store canvas + accent; palette.js derives the token set.
  assert.equal(await browser.evaluate("getComputedStyle(document.body).getPropertyValue('--bg0').trim()"),
    await browser.evaluate("NoisePalette.derive('#14282c','#73e0c3').tokens.bg0"));
  await browser.evaluate("document.querySelector('#logout').click()");
  await until("!document.querySelector('#entry').hidden && document.querySelector('#feed').childElementCount===0");
  assert.equal(await browser.evaluate("sessionStorage.getItem('noise.web.session.v1')"), null);
  await browser.navigate(origin);
  const evaluate = (fn, ...args) =>
    browser.evaluate('(' + fn.toString() + ')(...' + JSON.stringify(args) + ')');
  await evaluate(
    async (token, c) => {
      const { NoiseOffline } = await import('/offline.mjs');
      window.off = await NoiseOffline.open(token, { autoSync: false });
      window.c = c;
      await off.sync();
      // A receive-only WebRTC admission exercises the host's live transfer
      // policy without opening an input device or depending on a media file.
      const pc = new RTCPeerConnection({ bundlePolicy: 'max-bundle' });
      const receiver = pc.addTransceiver('audio', { direction: 'recvonly' });
      await pc.setLocalDescription(await pc.createOffer());
      const signal = await off.host('rtc', {
        channel: 2,
        sdp: pc.localDescription.sdp,
        tracks: [{ mid: receiver.mid, track: 3, direction: 'watch', kind: 'audio' }],
      });
      await pc.setRemoteDescription({ type: 'answer', sdp: signal.sdp });
      window.id = await off.queue(c, 'durable', [
        new File([new Uint8Array(70000).fill(73)], 'saved.bin'),
      ]);
      window.oldFetch = window.fetch.bind(window);
      const bulk = { upload_chunk: [], download_chunk: [], download_file: [], sync: [] };
      let loseAck = true;
      window.fetch = async (url, init) => {
        if (String(url).startsWith('/api/v1/attachments/')) {
          if (init.priority !== 'low') throw Error('background file fetch did not yield');
          const response = await oldFetch(url, init);
          bulk.download_file.push((await response.clone().arrayBuffer()).byteLength);
          return response;
        }
        const { command } = JSON.parse(init.body).request;
        const response = await oldFetch(url, init);
        if (command.op in bulk) {
          if (init.priority !== 'low') throw Error('background fetch did not yield');
          const result = (await response.clone().json()).result;
          bulk[command.op].push(
            command.op === 'upload_chunk'
              ? atob(command.data_b64).length
              : command.op === 'download_chunk'
                ? atob(result.data_b64).length
                : 0,
          );
        }
        if (command.op === 'send_message' && loseAck) {
          loseAck = false;
          throw TypeError('lost ACK');
        }
        return response;
      };
      try {
        await off.flush();
        throw Error('missing lost ACK');
      } catch (e) {
        if (e.message !== 'lost ACK') throw e;
      }
      if ((await off.outbox()).length !== 1) throw Error('lost pending original');
      await off.sync();
      // Attachment downloads run detached from the sync.
      await off.backfilled();
      // Uploads keep full 64 KiB chunks during a call (the host paces each
      // member's share instead of shrinking chunks).
      if (bulk.upload_chunk.reduce((n, x) => n + x, 0) !== 70000 || Math.max(...bulk.upload_chunk) > 65536 || bulk.upload_chunk.length !== 2)
        throw Error('upload_chunk did not use 64 KiB chunks: ' + bulk.upload_chunk);
      // A download is one GET (the host paces it during a call).
      if (bulk.download_file.length !== 1 || bulk.download_file[0] !== 70000 || bulk.download_chunk.length)
        throw Error('download did not use one GET: ' + JSON.stringify([bulk.download_file, bulk.download_chunk]));
      if (!bulk.sync.length) throw Error('missing history fetch');
      window.fetch = oldFetch;
      pc.close();
      // A request queued in the microtask after a run's last download
      // resolves still runs (it was once stranded until the next sync), and
      // a failing channel doesn't stop the others.
      {
        const real = off.backfill;
        const ran = [];
        let release;
        off.backfill = (c) => {
          ran.push(c);
          if (c === 1) return new Promise((r) => (release = r));
          if (c === 3) return Promise.reject(Error('boom'));
          return Promise.resolve();
        };
        const errors = [];
        const onError = (e) => errors.push(e.detail?.message);
        off.addEventListener('syncerror', onError);
        try {
          off.startBackfill(1);
          release();
          queueMicrotask(() => off.startBackfill(2));
          await off.backfilled();
          off.startBackfill(3);
          off.startBackfill(4);
          await off.backfilled();
        } finally {
          off.backfill = real;
          off.removeEventListener('syncerror', onError);
        }
        if (ran.join() !== '1,2,3,4') throw Error('backfill runner stranded a request: ran ' + ran.join());
        if (errors.join() !== 'boom') throw Error('backfill runner errors: ' + errors.join());
      }
    },
    guest,
    c,
  );
  // The GIF picker's check on opening: 40 indexed messages among 40,000
  // stored in 8 channels, looked up by key in one read. Gone, expired and
  // locked (a private channel past its lease) come back null.
  const lookup = await evaluate(async () => {
    const CH = [9001, 9002, 9003, 9004, 9005, 9006, 9007, 9008];
    const ask = (req) => new Promise((resolve, reject) => { req.onsuccess = () => resolve(req.result); req.onerror = () => reject(req.error); });
    const seed = (fn) => new Promise((resolve, reject) => {
      const tx = off.db.transaction(['channels', 'messages'], 'readwrite');
      fn(tx.objectStore('channels'), tx.objectStore('messages'));
      tx.oncomplete = resolve;
      tx.onerror = tx.onabort = () => reject(tx.error);
    });
    const at = Date.now();
    await seed((channels, messages) => {
      for (const ch of CH)
        channels.put({ p: off.p, c: ch, seq: 5000, change: null, private: ch === 9007 || ch === 9008, lease: ch === 9008 ? at - 1 : ch === 9007 ? at + 3600_000 : null });
      for (let i = 0; i < 40_000; i++) {
        const ch = CH[i % 8], seq = 1 + Math.floor(i / 8);
        messages.put({ p: off.p, c: ch, seq, message_id: ch * 100_000 + seq, author_id: 2, created_at_ms: at - 60_000 + i,
          body: (seq % 125 === 0 ? 'gif https://x.test/' + ch + '-' + seq + '.gif ' : 'filler line ') + 'x'.repeat(120),
          attachments: [], reactions: [], expires: ch === 9006 && seq === 125 ? at - 1 : null, metadataBytes: 200 });
      }
    });
    const keys = [];
    for (const ch of CH) for (let seq = 125; seq <= 5000; seq += 125) if (keys.length < 40 * (CH.indexOf(ch) + 1) / 8) keys.push([ch, seq]);
    keys.push([9001, 999_999]);
    const runs = [];
    let found;
    for (let k = 0; k < 5; k++) {
      const t0 = performance.now();
      found = await off.lookup(keys);
      runs.push(performance.now() - t0);
    }
    // The old check, one full history read per indexed channel, for comparison.
    const t0 = performance.now();
    for (const ch of CH) await off.history(ch);
    const old = performance.now() - t0;
    // The rows those reads kept (history's row cache) go with the next
    // write, and with a lock: never held after they can no longer be used.
    const rowCache = { kept: off.rowCache.size };
    await off.write(async () => {});
    rowCache.afterWrite = off.rowCache.size;
    await off.history(9001);
    rowCache.again = off.rowCache.size;
    off.applyLock(off.session(), { from: 'restore' });
    rowCache.afterLock = off.rowCache.size;
    off.lockedNow = off.lockKnown = false;
    const result = {
      rowCache,
      ms: runs.sort((a, b) => a - b)[2],
      old,
      keys: keys.length,
      shown: found.filter(Boolean).length,
      byChannel: CH.map((ch) => found.filter((m, i) => m && keys[i][0] === ch).length),
      missing: found[found.length - 1],
      body: found[0]?.body.slice(0, 26),
    };
    await seed((channels, messages) => {
      for (const ch of CH) channels.delete([off.p, ch]);
      messages.delete(IDBKeyRange.bound([off.p, 9001, 0], [off.p, 9008, Infinity]));
    });
    if ((await ask(off.db.transaction('messages').objectStore('messages').count(IDBKeyRange.bound([off.p, 9001, 0], [off.p, 9008, Infinity])))) !== 0)
      throw Error('seeded rows left behind');
    return result;
  });
  // 5 per channel; 9006 lost its expired one and 9008 (lease over) shows none.
  assert.deepEqual(
    { keys: lookup.keys, shown: lookup.shown, byChannel: lookup.byChannel, missing: lookup.missing, body: lookup.body },
    { keys: 41, shown: 34, byChannel: [5, 5, 5, 5, 5, 4, 5, 0], missing: null, body: 'gif https://x.test/9001-12' },
  );
  assert.ok(lookup.ms < 100, `picker lookup took ${lookup.ms.toFixed(1)} ms (full history reads: ${lookup.old.toFixed(0)} ms)`);
  assert.deepEqual({ ...lookup.rowCache, kept: lookup.rowCache.kept > 0 }, { kept: true, afterWrite: 0, again: 1, afterLock: 0 }, 'history’s row cache goes with a write and a lock: ' + JSON.stringify(lookup.rowCache));
  console.log(`GIF picker lookup: ${lookup.ms.toFixed(1)} ms for 40 keys in 40,000 messages (full history reads: ${lookup.old.toFixed(0)} ms)`);
  assert.deepEqual(
    await evaluate(async () => {
      const { messages } = await off.history(c);
      const f = messages[0].attachments[0].blob;
      return [
        messages.length,
        f.size,
        new Uint8Array(await f.arrayBuffer())[69999],
        (await off.outbox()).length,
      ];
    }),
    [1, 70000, 73, 0],
  );
  await evaluate(async () => {
    await off.setBudget(1500);
    await off.queue(c, 'private pending', [new File(['author bytes'], 'pending.txt')]);
  });
  assert.equal(
    await evaluate(async () => Boolean((await off.history(c)).messages[0].attachments[0].blob)),
    false,
  );
  assert.equal(
    await evaluate(async () => {
      const saved = Date.now;
      Date.now = () => saved() + 25 * 3600_000;
      try {
        return (await off.history(c)).locked;
      } finally {
        Date.now = saved;
      }
    }),
    true,
  );
  await grant(false);
  await evaluate(async () => off.sync());
  await grant(true);
  await evaluate(async () => off.sync());
  assert.deepEqual(
    await evaluate(async () => {
      const [item] = await off.outbox();
      return [item.state, await item.files[0].blob.text()];
    }),
    ['failed_access', 'author bytes'],
  );
  await evaluate(async () => {
    window.siblingTab = window.open('/second-tab', '_blank');
    if (!siblingTab) throw Error('second test tab did not open');
    const deadline = Date.now() + 5000;
    while (!siblingTab.openNoise) {
      if (Date.now() >= deadline) throw Error('second test tab did not load');
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    window.sibling = await siblingTab.openNoise(off.token);
    window.unacked = await off.queue(1, 'after password reset');
  });
  const reset = await acct(null, 'recover', {
    username: 'testguest',
    recovery_code: account.recovery_code,
    new_password: 'renewed-password-183',
  });
  await evaluate(async () => {
    try {
      await off.sync();
      throw Error('old token accepted');
    } catch (e) {
      if (e.message !== 'unauthenticated') throw e;
    }
  });
  // The refused session locked this instance. A sign-in with a token the
  // host refuses is let through the gate for its one validation whoami and
  // nothing else; the instance stays locked.
  await evaluate(async () => {
    if (!off.gateError()) throw Error('the refused session did not lock the instance');
    const originalFetch = window.fetch;
    const sent = [];
    window.fetch = (url, init) => {
      sent.push(JSON.parse(init.body).request.command.op);
      return originalFetch(url, init);
    };
    try {
      let refused = null;
      try {
        await off.signIn('not-a-session-token');
      } catch (e) {
        refused = e;
      }
      if (!refused) throw Error('a bad token was accepted');
      if (refused.message !== 'unauthenticated') throw Error('a bad token was not validated: ' + refused.message);
      if (!off.gateError()) throw Error('a bad token unlocked the instance');
      let gated = null;
      try {
        await off.sync();
      } catch (e) {
        gated = e.message;
      }
      if (gated !== 'sign in again') throw Error('locked instance synced: ' + gated);
      if (JSON.stringify(sent) !== '["whoami"]') throw Error('a bad sign-in sent ' + JSON.stringify(sent));
    } finally {
      window.fetch = originalFetch;
    }
  });
  await evaluate(async (token) => {
    // The control: the other tab, on the same (old) session and sending
    // nothing itself, was locked by this tab's lock broadcast.
    if (!sibling.gateError()) throw Error("the other tab ignored its session's lock");
    const oldSession = sibling.tokenHash;
    // A locked instance takes a new valid token and unlocks.
    await off.signIn(token);
    if (off.gateError()) throw Error('a valid sign-in left the instance locked');
    // A lock of the old session (tagged with it, as another tab still on
    // it would post) does not lock the new one. Messages from one sender arrive in order: the change
    // after it shows it was handled.
    const tell = new BroadcastChannel('noise-offline-v1');
    const handled = new Promise((resolve) => off.addEventListener('change', resolve, { once: true }));
    tell.postMessage({ p: off.p, locked: true, session: oldSession });
    tell.postMessage(off.p);
    await handled;
    if (off.gateError()) throw Error("an older session's lock locked the new session");
    await off.sync();
    // Both tabs were open before recovery. Only this one has signed in
    // again. The older tab cannot add work to the resumed shared outbox
    // (locked with its session, and of the old generation).
    let refused = false;
    try {
      await sibling.queue(1, 'stale tab');
    } catch (e) {
      refused = e.message;
    }
    if (!['signed out', 'sign in again'].includes(refused)) throw Error('recovered outbox accepted a draft from the old tab: ' + refused);
    await sibling.signIn(token);
    if ((await sibling.history(c)).locked) throw Error('reauthenticated tab stayed locked');
    tell.close();
    sibling.close();
    siblingTab.close();
  }, reset.token);
  assert.equal(
    await evaluate(async () => (await off.outbox()).find((i) => i.id === unacked).state),
    'review',
  );
  await evaluate(async () => {
    await off.flush(unacked);
    // Let the last attachment chunk cross the review cutoff after the
    // receipt check. Only explicit confirmation may publish this message.
    const crossing = await off.queue(1, 'aged during upload', [new File(['draft'], 'draft.txt')]);
    const wallClock = Date.now;
    const originalFetch = window.fetch;
    let submitted = 0;
    window.fetch = async (url, init) => {
      const { command } = JSON.parse(init.body).request;
      const response = await originalFetch(url, init);
      if (command.op === 'upload_chunk') Date.now = () => wallClock() + 3600_001;
      if (command.op === 'send_message') submitted++;
      return response;
    };
    try {
      await off.flush();
      const item = (await off.outbox()).find((i) => i.id === crossing);
      if (submitted || item?.state !== 'review' || (await item.files[0].blob.text()) !== 'draft')
        throw Error('message crossed one hour during upload without being held for review');
      await off.flush(crossing);
      if (submitted !== 1 || (await off.outbox()).some((i) => i.id === crossing))
        throw Error('explicit confirmation did not publish the staged message once');
    } finally {
      Date.now = wallClock;
      window.fetch = originalFetch;
    }
    window.aged = await off.queue(1, 'over one hour');
    const saved = Date.now;
    Date.now = () => saved() + 3600_001;
    try {
      await off.flush();
    } finally {
      Date.now = saved;
    }
  });
  assert.equal(
    await evaluate(async () => (await off.outbox()).find((i) => i.id === aged).state),
    'review',
  );
  await evaluate(async () => {
    await off.pauseSignOut();
    await off.flush(aged);
    await off.pauseSignOut(false);
    await off.flush(aged);
    await off.pauseSignOut();
    if (!(await off.confirmSignOut()).remoteRevoked)
      throw Error('online sign-out did not reach host');
  });
  const select = await acct(null, 'sign_in', {
    username: 'testguest',
    password: 'renewed-password-183',
  });
  assert.equal(
    await evaluate(async (token) => {
      off = await (await import('/offline.mjs')).NoiseOffline.open(token, { autoSync: false });
      const cnt = (await off.outbox()).length;
      off.close();
      return cnt;
    }, select.token),
    0,
  );
  const configure = (secs) =>
    execFileSync(binary, ['admin', state], {
      encoding: 'utf8',
      windowsHide: true,
      input: JSON.stringify({ op: 'set_storage', retention_secs: secs }),
    });
  configure(2);
  await api(select.token, 'history', {
    op: 'send_message',
    channel_id: 1,
    client_message_id: 'expiring',
    body: 'expires offline',
  });
  await evaluate(async (token) => {
    off = await (await import('/offline.mjs')).NoiseOffline.open(token);
    // open() starts the first background sync, even without a rendered page.
    await off.refreshing;
    if (!(await off.history(1)).messages.some((m) => m.client_message_id === 'expiring'))
      throw Error('automatic sync missing');
    window.fetch = () => Promise.reject(new TypeError('simulated disconnect'));
    await new Promise((resolve, reject) => {
      const timeout = setTimeout(() => reject(Error('no offline expiry event')), 4500);
      off.addEventListener('change', async () => {
        if (!(await off.history(1)).messages.some((m) => m.client_message_id === 'expiring')) {
          clearTimeout(timeout);
          resolve();
        }
      });
    });
    const { NoiseOffline } = await import('/offline.mjs');
    await off.pauseSignOut();
    if ((await off.confirmSignOut()).remoteRevoked)
      throw Error('offline sign-out claimed remote revocation');
    window.fetch = oldFetch;
    try {
      await NoiseOffline.open(token, { autoSync: false });
      throw Error('locally signed-out session reopened');
    } catch (err) {
      if (err.message !== 'session revoked') throw err;
    }
  }, select.token);
  const signIn = async () => (await acct(null, 'sign_in', { username: 'testguest', password: 'renewed-password-183' })).token;
  // The page's requests, logged and, by rule, held: a held request answers
  // when released (with a refusal `error`, or the host's own reply), or
  // fails when its signal aborts, as a real request would. `seen` resolves
  // when a rule first holds a request; `consumed`, once its answer has been
  // read (or it was aborted), after which one macrotask lets the store's
  // handling of it run to its next request. `invariant`: whether the gate
  // refused at every 'locked' of an instance.
  await evaluate(() => {
    window.netHook = () => {
      const real = (window.realFetch ||= window.fetch);
      const net = { log: [], rules: [] };
      const answer = (rule, entry, url, init, resolve) => {
        entry.released = true;
        if (!rule.error) return resolve(real(url, init));
        const data = { ok: false, error: rule.error };
        resolve({ ok: true, status: 200, json: async () => { queueMicrotask(() => rule.done()); return data; } });
      };
      window.fetch = (url, init) => {
        const body = JSON.parse(init.body);
        const entry = { op: body.request.command.op, token: body.session };
        net.log.push(entry);
        const rule = net.rules.find((r) => !r.used && r.match(entry));
        if (!rule) return real(url, init);
        if (!rule.multi) rule.used = true;
        entry.held = true;
        return new Promise((resolve, reject) => {
          const signal = init.signal;
          const aborted = () => {
            entry.aborted = true;
            rule.done();
            reject(signal.reason ?? new DOMException('aborted', 'AbortError'));
          };
          if (signal?.aborted) return aborted();
          signal?.addEventListener('abort', aborted, { once: true });
          const go = () => {
            signal?.removeEventListener('abort', aborted);
            if (!entry.aborted) answer(rule, entry, url, init, resolve);
          };
          rule.waiting.push(go);
          if (rule.released) go();
          rule.held();
        });
      };
      net.hold = (match, { error = null, multi = false } = {}) => {
        const rule = { match, error, multi, waiting: [] };
        rule.seen = new Promise((r) => (rule.held = r));
        rule.consumed = new Promise((r) => (rule.done = r));
        rule.release = () => {
          rule.released = true;
          for (const go of rule.waiting.splice(0)) go();
          if (!rule.used && !rule.multi) rule.done();
        };
        net.rules.push(rule);
        return rule;
      };
      net.restore = () => (window.fetch = real);
      net.whoamis = (token, from = 0) => net.log.slice(from).filter((e) => e.op === 'whoami' && e.token === token).length;
      return net;
    };
    window.flush = () => new Promise((r) => setTimeout(r, 0));
    window.watchLocked = (inst) => {
      const seen = [];
      inst.addEventListener('locked', () => seen.push(!!inst.gateError()));
      return seen;
    };
    // After a lock: the gate refuses the next host call, and nothing goes out.
    window.gateHolds = async (inst, net) => {
      const sent = net.log.length;
      const err = await inst.host('account', { op: 'list_channels' }).then(() => null, (e) => e);
      if (err?.message !== 'sign in again') throw Error('a host call after the lock was not refused by the gate: ' + err?.message);
      if (net.log.length !== sent) throw Error('a host call after the lock reached the network');
    };
    window.storedProfile = (inst) => inst.read((t) => new Promise((resolve, reject) => {
      const q = t.profiles.get(inst.p);
      q.onsuccess = () => resolve(q.result);
      q.onerror = () => reject(q.error);
    }));
  });
  // Sol's repro 1: a request of the current session, sent before signIn()
  // with that same token, refused while the activation write is held; its
  // classification probe finishing during the activation, or after it.
  // Either way, once signIn() has completed, that refusal (an older epoch)
  // has changed nothing; a refusal of a request made after signIn() locks
  // with the gate shut ('locked' only with lockedNow), and nothing more
  // goes out.
  for (const probeEnds of ['during activation', 'after activation']) {
    const token = await signIn();
    await evaluate(async ([token, probeEnds]) => {
      const { NoiseOffline } = await import('/offline.mjs');
      const inst = await NoiseOffline.open(token, { autoSync: false });
      const net = netHook();
      const locked = watchLocked(inst);
      try {
        const before = net.hold((e) => e.op === 'list_members' && e.token === token, { error: 'unauthenticated' });
        const early = inst.host('account', { op: 'list_members' }).then(() => null, (e) => e);
        await before.seen;
        // The activation write (the first write once signIn() starts) is held.
        const realWrite = inst.write.bind(inst);
        let writeHeld, releaseWrite, armed = true;
        const held = new Promise((r) => (writeHeld = r));
        const gate = new Promise((r) => (releaseWrite = r));
        inst.write = (fn) => {
          if (!armed) return realWrite(fn);
          armed = false;
          writeHeld();
          return gate.then(() => realWrite(fn));
        };
        const probe = net.hold((e) => e.op === 'whoami' && e.token === token && before.released, {});
        const signedIn = inst.signIn(token).then(() => null, (e) => e);
        await held;
        before.release();
        await before.consumed;
        await flush();
        if (probeEnds === 'during activation') {
          probe.release();
          await early;
        } else {
          await Promise.race([probe.seen, early]);
        }
        releaseWrite();
        const failed = await signedIn;
        if (failed) throw Error('signIn() failed: ' + failed.message);
        probe.release();
        await early;
        await flush();
        if (locked.length) throw Error('a refusal of the older epoch emitted locked (gate shut: ' + locked + ')');
        if (inst.gateError()) throw Error('a refusal of the older epoch shut the gate');
        const stored = await storedProfile(inst);
        if (stored.locked || stored.revoked?.includes(inst.tokenHash)) throw Error('a refusal of the older epoch stored a lock');
        // A request made after signIn(), refused: the lock.
        const after = net.hold((e) => e.op === 'list_members' && e.token === token, { error: 'unauthenticated' });
        const lockedEvent = new Promise((r) => inst.addEventListener('locked', r, { once: true }));
        after.release();
        const late = await inst.host('account', { op: 'list_members' }).then(() => null, (e) => e);
        if (late?.message !== 'unauthenticated') throw Error('the new request was not refused: ' + late?.message);
        await lockedEvent;
        if (locked.length !== 1 || !locked[0]) throw Error('locked fired without the gate shut: ' + JSON.stringify(locked));
        await gateHolds(inst, net);
      } finally {
        net.restore();
        inst.close();
      }
    }, [token, probeEnds]);
  }
  // Sol's repro 2: requests of the old and the new session in flight across
  // signIn(), refusals released new, old, new while the probes are held:
  // one probe for the new session (and none for the old one, whose epoch
  // signIn() ended), the sign-in's validation whoami sent once, no other
  // whoami; the lock shuts the gate.
  {
    const t1 = await signIn();
    const t2 = await signIn();
    await evaluate(async ([t1, t2]) => {
      const { NoiseOffline } = await import('/offline.mjs');
      const inst = await NoiseOffline.open(t1, { autoSync: false });
      const net = netHook();
      const locked = watchLocked(inst);
      try {
        const o = net.hold((e) => e.op === 'list_members' && e.token === t1, { error: 'unauthenticated' });
        const old = inst.host('account', { op: 'list_members' }).then(() => null, (e) => e);
        await o.seen;
        const mark = net.log.length;
        const signedIn = inst.signIn(t2).then(() => null, (e) => e);
        const failed = await signedIn;
        if (failed) throw Error('signIn() failed: ' + failed.message);
        const validations = net.whoamis(t2, mark);
        const afterSignIn = net.log.length;
        const n1 = net.hold((e) => e.op === 'list_channels' && e.token === t2, { error: 'unauthenticated' });
        const n2 = net.hold((e) => e.op === 'list_members' && e.token === t2, { error: 'unauthenticated' });
        const probes = net.hold((e) => e.op === 'whoami', { multi: true });
        const a = inst.host('account', { op: 'list_channels' }).then(() => null, (e) => e);
        const b = inst.host('account', { op: 'list_members' }).then(() => null, (e) => e);
        await n1.seen;
        await n2.seen;
        n1.release();
        await n1.consumed;
        await flush();
        o.release();
        await o.consumed;
        await flush();
        n2.release();
        await n2.consumed;
        await flush();
        probes.release();
        await Promise.all([a, b, old]);
        await flush();
        const newProbes = net.whoamis(t2, afterSignIn);
        const oldProbes = net.whoamis(t1, afterSignIn);
        if (validations !== 1) throw Error('the sign-in validation whoami was sent ' + validations + ' times');
        if (newProbes !== 1 || oldProbes !== 0) throw Error(`probes after the sign-in: ${newProbes} for the new session, ${oldProbes} for the old one`);
        if (locked.length !== 1 || !locked[0]) throw Error('locked fired without the gate shut: ' + JSON.stringify(locked));
        await gateHolds(inst, net);
      } finally {
        net.restore();
        inst.close();
      }
    }, [t1, t2]);
  }
  // A client restored locked (a refused session at startup) that signs in
  // again leaves cached mode: presence, sync and send reach the host.
  const lockedToken = await signIn();
  const { channel_id: lounge } = await acct(owner, 'create_channel', { name: 'lounge', kind: 'voice', private: false });
  await evaluate(async (token) => {
    const { NoiseOffline } = await import('/offline.mjs');
    const first = await NoiseOffline.open(token, { autoSync: false });
    await first.sync();
    first.close();
  }, lockedToken);
  await acct(lockedToken, 'sign_out');
  const freshToken = await signIn();
  const sent = await evaluate(async ([token, freshToken, lounge]) => {
    const { NoiseOffline } = await import('/offline.mjs');
    const offR = await NoiseOffline.open(token, { autoSync: false });
    try {
      if (!offR.view || !offR.gateError()) throw Error('the refused session was not restored locked');
      await offR.signIn(freshToken);
      if (offR.gateError()) throw Error('the sign-in left the restored client locked');
      const presence = await offR.host('presence', { channel: lounge });
      if (!Array.isArray(presence.voice_members)) throw Error('presence did not come from the host');
      await offR.sync();
      const id = await offR.queue(1, 'sent after a locked restore');
      await offR.flush(id);
      if ((await offR.outbox()).some((i) => i.id === id)) throw Error('the message stayed in the outbox');
      return id;
    } finally {
      offR.close();
    }
  }, [lockedToken, freshToken, lounge]);
  const receipt = await api(freshToken, 'history', { op: 'get_receipt', channel_id: 1, client_message_id: sent });
  assert.equal(receipt.status, 'delivered', 'the message sent after a locked restore reached the host');
  console.log(
    'Passed browser IndexedDB, multi-chunk file, lost ACK, cache budget, private expiry, access removal/regrant, multi-tab recovery, one-hour review during upload and sign-out against a local Noise host.',
  );
} finally {
  try {
    await browser?.close();
  } finally {
    fixture.closeAllConnections();
    fixture.close();
    if (child && child.exitCode === null) {
      const done = once(child, 'exit');
      child.kill();
      await done;
    }
    await fs.rm(tmp, { recursive: true, force: true, maxRetries: 3, retryDelay: 200 });
  }
}
