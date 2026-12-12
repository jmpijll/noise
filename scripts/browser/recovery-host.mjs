// Disposable host and its own loopback reverse proxy. No account or media
// from outside the fixture is needed. The desktop test supplies a driver
// script to the guest page before the app loads, without changing its build.
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import http from 'node:http';
import { pickFreeUdpPort, pickLocalRtcIp } from '../test-browser-media.mjs';
import { setTimeout as sleep } from 'node:timers/promises';

export async function until(label, fn, ms = 15000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await fn()) return;
    await sleep(100);
  }
  throw Error('Timed out waiting for ' + label);
}

export async function recoveryHost(binary, driver) {
  const exe = path.resolve(binary);
  const env = { ...process.env };
  for (const name in env) if (name.startsWith('NOISE_')) delete env[name];
  const run = (...args) => execFileSync(exe, args, { env, windowsHide: true, encoding: 'utf8' });
  const ip = '127.0.0.1';
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'noise-recovery-'));
  const state = path.join(root, 'state');
  const archive = path.join(root, 'backup.tar.gz');
  let upstream, origin, child, cutBody = null, shortHtml = false, cuts = 0, pageFailures = 0;
  const proxy = http.createServer((req, res) => {
    if (driver && req.url === '/fixture.js') {
      res.writeHead(200, { 'content-type': 'text/javascript', 'cache-control': 'no-store' });
      return res.end(driver.script());
    }
    if (driver && req.url.startsWith('/fixture/')) {
      const status = driver.report(req.url.slice('/fixture/'.length));
      return res.writeHead(200, { 'cache-control': 'no-store' }).end(JSON.stringify(status));
    }
    const request = http.request({
      hostname: ip, port: upstream, path: req.url, method: req.method,
      headers: { ...req.headers, 'accept-encoding': 'identity', host: ip + ':' + upstream },
    }, reply => {
      reply.on('error', () => res.destroy());
      if (driver && req.url === '/client/' && reply.statusCode === 200) {
        const chunks = [];
        reply.on('data', chunk => chunks.push(chunk));
        reply.on('end', () => {
          const html = Buffer.concat(chunks).toString().replace('<head>', '<head><script src="/fixture.js"></script>');
          const headers = { ...reply.headers, 'cache-control': 'no-store' };
          delete headers['content-length'];
          delete headers['transfer-encoding'];
          res.writeHead(200, headers).end(html);
        });
        return;
      }
      if (shortHtml && req.url === '/client/' && reply.statusCode === 200) {
        const chunks = [];
        reply.on('data', chunk => chunks.push(chunk));
        reply.on('end', () => {
          // A proxy can truncate HTML and then frame the short body as a
          // complete 200, with no transfer error visible to fetch().
          const bytes = Buffer.concat(chunks).subarray(0, 400);
          cuts++;
          res.writeHead(200, {
            'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store',
            'content-length': bytes.length,
          }).end(bytes);
        });
        return;
      }
      res.writeHead(reply.statusCode, reply.headers);
      if (cutBody && req.url.endsWith(cutBody)) {
        cuts++;
        reply.once('data', chunk => {
          res.write(chunk.subarray(0, 40));
          setTimeout(() => res.destroy(), 40);
        });
        reply.resume();
      } else reply.pipe(res);
    });
    res.on('close', () => request.destroy());
    request.on('error', () => {
      if (res.headersSent) return res.destroy();
      if (req.url === '/client/') pageFailures++;
      res.writeHead(502, { 'cache-control': 'no-store' }).end('Bad gateway');
    });
    req.pipe(request);
  });
  async function listen(server, port = 0) {
    server.listen(port, ip);
    await once(server, 'listening');
    return server.address().port;
  }
  async function close(server) {
    if (!server.listening) return;
    const closed = once(server, 'close');
    server.close();
    server.closeAllConnections();
    await closed;
  }
  const health = async () => {
    const response = await fetch(origin + '/health', { signal: AbortSignal.timeout(2000) });
    await response.arrayBuffer();
    return response.status;
  };
  async function start() {
    child = spawn(exe, ['host', state, ip + ':0'], { env, windowsHide: true, stdio: 'ignore' });
    await once(child, 'spawn');
    await until('healthy host through proxy', async () => {
      assert.equal(child.exitCode, null, 'host exited');
      return await health() === 200;
    });
  }
  async function halt() {
    if (!child || child.exitCode !== null || child.signalCode !== null) return;
    const done = once(child, 'exit');
    child.kill();
    await done;
  }
  async function api(session, area, command) {
    const r = await fetch(origin + '/api/v1/request', {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session, request: { area, command } }),
    });
    const result = await r.json();
    assert.ok(result.ok, command.op + ' failed: ' + result.error);
    return result.result;
  }
  const acct = (s, op, fields) => api(s, 'account', { op, ...fields });
  const owner = randomBytes(32).toString('base64url');
  const guest = randomBytes(32).toString('base64url');
  async function dispose() {
    await halt();
    await close(proxy);
    await fs.rm(root, { force: true, recursive: true, maxRetries: 10, retryDelay: 200 });
  }
  try {
    const port = await listen(proxy);
    origin = 'http://' + ip + ':' + port;
    const client = origin + '/client/';
    const reserve = http.createServer();
    upstream = await listen(reserve);
    await close(reserve);
    // Chromium ICE excludes loopback when a guest has a network adapter.
    const rtcIp = pickLocalRtcIp();
    const rtc = rtcIp + ':' + await pickFreeUdpPort(rtcIp);
    run('init', state);
    const { invite } = JSON.parse(run('bootstrap', state));
    env.NOISE_WEB_HTTP_ADDR = ip + ':' + upstream;
    env.NOISE_WEB_ORIGINS = [origin, 'http://' + env.NOISE_WEB_HTTP_ADDR].join(',');
    env.NOISE_RTC_ADDR = rtc;
    await start();
    await acct(null, 'join', { invite, join_secret: owner, display_name: 'fixture-owner' });
    const invitation = await acct(owner, 'create_invite', { expires_at: Math.floor(Date.now()/1000) + 3600 });
    await acct(null, 'join', { invite: invitation.invite, join_secret: guest, display_name: 'fixture-guest' });
    await acct(guest, 'upgrade', { username: 'testguest', password: 'test-password-918' });
    const {channel_id} = await acct(owner, 'create_channel', { name: 'recovery-room', kind: 'voice', private: false });
    return {
      api, run, guest, owner, channel_id, client, origin, state, root, archive, health, start, halt, dispose,
      stopProxy: () => close(proxy),
      resumeProxy: () => listen(proxy, port),
      truncateHtml(enabled) { shortHtml = enabled; },
      interruptResponse(suffix) { cutBody = suffix; },
      get cuts() { return cuts; },
      get pageFailures() { return pageFailures; },
    };
  } catch (error) {
    await dispose();
    throw error;
  }
}
