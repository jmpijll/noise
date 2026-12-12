// Run only inside a disposable Windows guest. Uses the real desktop process
// and WebView2 with two synthetic loopback origins and a fresh local profile.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import fs from 'node:fs/promises';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';

assert.equal(process.platform, 'win32');
assert.equal(process.env.NOISE_TEST_DISPOSABLE_GUEST, '1', 'Run in a disposable Windows guest');
const exe = path.resolve(process.argv[2]);
await fs.access(exe);
const profile = await fs.mkdtemp(path.join(os.tmpdir(), 'noise-rc-gateway-'));
const servers = [];
let child;
let healthyLoads = 0;
const attempts = [];
let recovered = false;
let stillRunning = false;
let invitePresent = false;
const syntheticFragment = '#synthetic-pin.not-a-real-invite';

async function site(handler) {
  const server = http.createServer((req, res) => {
    res.setHeader('Cache-Control', 'no-store');
    res.setHeader('Content-Type', 'text/html');
    handler(req.url, res);
  });
  servers.push(server);
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return 'http://127.0.0.1:' + server.address().port + '/client/';
}
const page = script => '<!doctype html><meta name="noise-build" content="fixture"><script>' + script + '</script>';
try {
  const flaky = await site((url, res) => {
    if (url === '/started') recovered = true;
    if (url === '/fragment-present') invitePresent = true;
    if (url !== '/client/') return res.end();
    attempts.push(Date.now());
    if (attempts.length <= 2) {
      res.statusCode = attempts.length === 1 ? 502 : 503;
      return res.end('Temporary gateway error');
    }
    res.end(page(`
      if (window.__noiseDesktop?.gatewayRetry) {
        if (location.hash === ${JSON.stringify(syntheticFragment)}) fetch('/fragment-present');
        fetch('/started');
      }
    `));
  });
  const healthy = await site((url, res) => {
    if (url === '/alive' && recovered) stillRunning = true;
    if (url !== '/client/') return res.end();
    healthyLoads++;
    res.end(page(`
      setInterval(() => fetch('/alive'), 500);
      setTimeout(() => window.__noiseDesktop.openServer(${JSON.stringify(flaky + syntheticFragment)}, 'Restarting'), 750);
    `));
  });
  await fs.mkdir(path.join(profile, 'Noise'));
  await fs.writeFile(path.join(profile, 'Noise', 'desktop.json'), JSON.stringify({
    servers: [healthy, flaky].map((url, i) => ({ url, name: 'Test ' + i, lastUsed: 1 })),
    lastServer: healthy,
  }));
  child = spawn(exe, [healthy], {
    windowsHide: true, stdio: ['ignore', 'ignore', 'pipe'],
    env: { ...process.env, LOCALAPPDATA: profile },
  });
  child.stderr.pipe(process.stderr);
  await once(child, 'spawn');
  const deadline = Date.now() + 45000;
  while (Date.now() < deadline && child.exitCode === null && !stillRunning) await sleep(200);
  const intervals = attempts.slice(1).map((time, i) => time - attempts[i]);
  console.log({ healthyLoads, attempts: attempts.length, intervals, recovered, stillRunning, invitePresent, exit: child.exitCode });
  if (!stillRunning) {
    const log = await fs.readFile(path.join(profile, 'Noise', 'logs', 'desktop.log'), 'utf8').catch(() => '');
    console.log(log.split('\n').slice(-10).join('\n'));
  }
  assert.equal(healthyLoads, 1, 'The healthy view must load just once');
  assert.equal(attempts.length, 3, 'Expect 502, 503, then the app');
  assert.ok(intervals[0] >= 1800 && intervals[1] >= 4700, 'Retries need backoff');
  assert.ok(recovered && stillRunning, 'Both views must execute scripts after recovery');
  assert.ok(invitePresent, 'An invite opened during the outage must reach the recovered page');
  const config = await fs.readFile(path.join(profile, 'Noise', 'desktop.json'), 'utf8');
  assert.ok(!config.includes(syntheticFragment), 'Invite fragments must stay out of saved servers');
} finally {
  if (child?.pid && child.exitCode === null) {
    const exited = once(child, 'exit');
    child.kill();
    await exited;
  }
  for (const server of servers) {
    server.close();
    server.closeAllConnections();
  }
  await fs.rm(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
}
