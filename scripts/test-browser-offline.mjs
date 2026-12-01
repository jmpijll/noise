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
      headers:
        req.method === 'POST'
          ? {
              'Content-Type': 'application/json',
              Origin: origin,
              ...(req.headers['x-noise-server-pin']
                ? { 'x-noise-server-pin': req.headers['x-noise-server-pin'] }
                : {}),
            }
          : {},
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
    acct(owner, on ? 'grant_channel' : 'revoke_channel', { role_id: role, channel_id: c });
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
  await until("!document.querySelector('#panes').hidden && !document.querySelector('#message').disabled && document.querySelector('#channel-description').textContent.startsWith('Synced')");
  await browser.evaluate(`document.querySelector('#message').value='Message from the signed-in client';
    document.querySelector('#compose-form').requestSubmit()`);
  await until("document.querySelector('#feed').textContent.includes('Message from the signed-in client') && !document.querySelector('#feed').textContent.includes('Queued')");
  await browser.navigate(base + '/client/');
  await until("document.querySelector('#feed').textContent.includes('Message from the signed-in client')");
  await until("document.querySelector('#channel-description').textContent.startsWith('Synced')");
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
    await until("document.querySelector('#feed .post:last-child .post-time')?.textContent==='Queued'");
  } finally { await network(false); }
  await until("document.querySelector('#feed .post:last-child .post-text')?.textContent==='Queued from the client while offline' && document.querySelector('#feed .post:last-child .post-time').textContent!=='Queued'");
  const delivered = await api(guest, 'history', {op:'sync', channel_id:activeChannel, after_seq:0});
  assert.equal(delivered.messages.filter(m => m.body === 'Queued from the client while offline').length, 1);
  await browser.evaluate(`document.querySelector('.appearance').open=true;
    document.querySelector('#new-theme').click();
    document.querySelector('[data-palette="Lagoon"]').click();
    document.querySelector('#theme-name').value='Lagoon at night';
    document.querySelector('#save-theme').click()`);
  await until("!document.querySelector('#theme-editor').open && document.body.dataset.theme==='custom'");
  assert.equal(await browser.evaluate("getComputedStyle(document.body).getPropertyValue('--canvas').trim()"), '#14282c');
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
      const bulk = { upload_chunk: [], download_chunk: [], sync: [] };
      let loseAck = true;
      window.fetch = async (url, init) => {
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
      for (const op of ['upload_chunk', 'download_chunk']) {
        if (bulk[op].length !== 9 || Math.max(...bulk[op]) !== 8192)
          throw Error(op + ' did not use live 8KiB chunks: ' + bulk[op]);
      }
      if (!bulk.sync.length) throw Error('missing history fetch');
      window.fetch = oldFetch;
      pc.close();
    },
    guest,
    c,
  );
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
  await evaluate(async (token) => {
    await off.signIn(token);
    await off.sync();
    // Both tabs were open before recovery. Only this one has signed in
    // again. The older tab cannot add work to the resumed shared outbox.
    let refused = false;
    try {
      await sibling.queue(1, 'stale tab');
    } catch (e) {
      refused = e.message === 'signed out';
    }
    if (!refused) throw Error('recovered outbox accepted a draft from the old tab');
    await sibling.signIn(token);
    if ((await sibling.history(c)).locked) throw Error('reauthenticated tab stayed locked');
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
