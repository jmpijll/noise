// Isolated Docker Desktop / local Linux test. From the repository root:
// docker build --target relay -t noise-relay:rc9-local .
// docker pull nginx:stable-alpine
// docker pull busybox:latest
// node scripts/verify-rc-proxy.mjs [local-image [candidate-downloads-directory]]
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { copyFile, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';

const image = process.argv[2] ?? 'noise-relay:rc9-local';
const downloads = process.argv[3];
const names = ['Noise-Setup.exe', 'Noise-Windows-x64.msi'];
const engine = process.platform === 'win32' ? 'npipe:////./pipe/dockerDesktopLinuxEngine' : 'unix:///var/run/docker.sock';
const project = 'noise-recovery-' + randomBytes(8).toString('hex');
const network = project + '-external';
const cwd = await mkdtemp(path.join(tmpdir(), project));
const env = { ...process.env };
for (const key of Object.keys(env)) if (/^(NOISE_|COMPOSE_|DOCKER_)/i.test(key)) delete env[key];
Object.assign(env, {
  NOISE_IMAGE: image,
  NOISE_PROXY_NETWORK: network,
  NOISE_PUBLIC_ORIGIN: 'http://127.0.0.1:8080',
  NOISE_RTC_PUBLIC_ADDR: '127.0.0.1:47991',
});
const docker = (...args) => execFileSync('docker', ['--host', engine, ...args], {
  env, cwd, windowsHide: true, timeout: 60000, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'],
}).trim();
const compose = (...args) => docker('compose', '--env-file', 'empty.env', '-p', project,
  '-f', 'compose.yaml', '-f', 'compose.proxy.yaml', '-f', 'fixture.yaml', ...args);
const up = name => compose('up', '-d', '--no-build', '--pull', 'never', '--force-recreate', name);
const cid = name => compose('ps', '-q', name);
const address = id => JSON.parse(docker('inspect', '-f', '{{json .NetworkSettings.Networks}}', id))[network].IPAddress;
const port = () => 'http://' + compose('port', 'proxy', '8080');
async function reply(origin, route) {
  const response = await fetch(origin + route, { signal: AbortSignal.timeout(2500) });
  return { code: response.status, text: await response.text() };
}
let build;
async function check(origin) {
  const begin = Date.now();
  let last;
  do {
    try {
      const health = await reply(origin, '/health');
      const page = await reply(origin, '/client/');
      const id = page.text.match(/<meta name="noise-build" content="([a-f0-9]+)">/)?.[1];
      last = [health.code, page.code, id];
      if (health.code === 200 && page.code === 200 && id) {
        build ??= id;
        assert.equal(id, build);
        return Date.now() - begin;
      }
    } catch (e) {
      if (e instanceof assert.AssertionError) throw e;
      last = e.message;
    }
    await sleep(200);
  } while (Date.now() - begin < 15000);
  throw Error('Proxy did not return a healthy Noise build, last result ' + JSON.stringify(last));
}

async function verifyDownloads(origin) {
  if (!downloads) return;
  async function sameFile(name) {
    const expected = await readFile(path.join(downloads, name));
    const res = await fetch(origin + '/download/' + name,
      { redirect: 'error', signal: AbortSignal.timeout(30000) });
    assert.equal(res.status, 200, name);
    const received = Buffer.from(await res.arrayBuffer());
    assert.ok(received.equals(expected), 'Unexpected bytes served for ' + name);
    return received;
  }
  // Noise validates and reserializes the manifest. Only the files it names
  // are published. Use the independent local checksum list as a second check.
  const response = await reply(origin, '/download/manifest.json');
  assert.equal(response.code, 200);
  const manifest = JSON.parse(response.text);
  assert.deepEqual(manifest, JSON.parse(await readFile(path.join(downloads, 'manifest.json'))));
  assert.equal(manifest.version, '2.0.0-rc.9');
  assert.deepEqual(manifest.files.map(f => f.name), names);
  const checksums = (await readFile(path.join(downloads, 'SHA256SUMS.txt'))).toString().trim().split(/\r?\n/);
  assert.equal(checksums.length, names.length);
  for (const { name, size, sha256 } of manifest.files) {
    const data = await sameFile(name);
    assert.equal(data.length, size);
    assert.equal(createHash('sha256').update(data).digest('hex'), sha256);
    assert.ok(checksums.includes(sha256 + '  ' + name));
    console.log('PASS local download', name, size, sha256);
  }
}

let created = false;
try {
  for (const file of ['compose.yaml', 'compose.proxy.yaml']) await copyFile(file, path.join(cwd, file));
  await mkdir(path.join(cwd, 'downloads'));
  if (downloads) {
    for (const file of [...names, 'SHA256SUMS.txt', 'manifest.json']) {
      await copyFile(path.join(downloads, file), path.join(cwd, 'downloads', file));
    }
  }
  await writeFile(path.join(cwd, 'empty.env'), '');
  // Exercise the shipped network declaration without publishing its normal
  // ports or attaching a real state directory. A short-lived stand-in takes
  // the server's old address so recreating a container cannot pass by luck.
  await writeFile(path.join(cwd, 'fixture.yaml'), `services:
  server:
    ports: !reset []
    restart: "no"
  proxy:
    image: nginx:stable-alpine
    ports: ["127.0.0.1::8080"]
    networks: [proxy]
    configs:
      - source: routing
        target: /etc/nginx/conf.d/default.conf
  standin:
    image: nginx:stable-alpine
    entrypoint: ["sleep", "180"]
    networks: [proxy]
configs:
  routing:
    content: |
      # Give the control its own upstream name. A static proxy_pass
      # directly to the same hostname also pins the variable path.
      upstream fixed_control { server noise-server:8080; }
      server {
        listen 8080;
        resolver 127.0.0.11 valid=1s ipv6=off;
        resolver_timeout 1s;
        proxy_connect_timeout 1s;
        proxy_set_header Host 127.0.0.1:8080;
        location / {
          set $$target noise-server:8080;
          proxy_pass http://$$target;
        }
        location /static/ { proxy_pass http://fixed_control/; }
      }
`);
  docker('network', 'create', network);
  created = true;
  for (const step of ['init', 'bootstrap']) {
    compose('run', '--pull', 'never', '--no-deps', '--rm', 'server', step, '/data/identity');
  }
  up('server');
  const first = cid('server');
  const before = address(first);
  up('proxy');
  const proxy = cid('proxy');
  const proxyAddress = address(proxy);
  const origin = port();
  await check(origin);
  await verifyDownloads(origin);
  assert.equal((await reply(origin, '/static/health')).code, 200);
  console.log('PASS dynamic and static upstream at startup, build', build);
  // Same stopped-volume backup shape and exclusions as Owner Health.
  compose('stop', 'server');
  docker('run', '--pull', 'never', '--rm', '--volumes-from', first, '-v', cwd + ':/backup',
    'busybox:latest', 'tar', 'czf', '/backup/checkpoint.tgz', '-C', '/data',
    ...['host.lock', 'admin.port', 'launcher.lock', 'host.log', '.pre-restore-*', '.restore-*',
      '.health-probe*', 'client/.restore-write-probe-*'].flatMap(name => ['--exclude', 'identity/' + name]),
    'identity');
  compose('rm', '-f', 'server');
  up('standin');
  assert.equal(address(cid('standin')), before, 'Did not hold old server IP');
  const unavailable = await reply(origin, '/health');
  assert.ok([502, 504].includes(unavailable.code), 'Expected a gateway error while stopped');
  console.log('PASS outage visible while stopped, HTTP', unavailable.code);
  up('server');
  const replacement = cid('server');
  assert.notEqual(replacement, first);
  assert.notEqual(address(replacement), before);
  const elapsed = await check(origin);
  assert.equal(cid('proxy'), proxy);
  assert.equal((await reply(origin, '/static/health')).code, 502);
  console.log('PASS server replaced on new IP, dynamic /health and /client/ recovered in ms', elapsed, 'static control 502');
  up('proxy');
  assert.notEqual(cid('proxy'), proxy);
  console.log('Recreated proxy address changed:', address(cid('proxy')) !== proxyAddress,
    '(routing check only, no trusted-proxy rate-limit assertion)');
  await check(port());
  assert.equal((await reply(port(), '/static/health')).code, 200);
  compose('exec', '-T', 'server', '/usr/local/bin/noise-server', 'check', '/data/identity', '127.0.0.1:47990');
  console.log('PASS proxy replaced, both routes healthy, native host check successful');
  // Exercise the current image's recovery path without creating a real
  // rollback tag. Check while running, then apply only to this fixture.
  const restore = (...args) => compose('run', '--pull', 'never', '--rm', '--no-deps',
    '-v', cwd + ':/backup:ro', 'server', 'restore', '/data/identity', '/backup/checkpoint.tgz', ...args);
  restore('--check');
  compose('stop', 'server');
  assert.match(restore(), /Restored/);
  assert.match(restore(), /already restored/);
  compose('up', '-d', '--wait', '--wait-timeout', '45', '--pull', 'never', '--no-build', 'server');
  await check(port());
  await verifyDownloads(port());
  console.log('PASS stopped-volume backup, live check, restore, idempotent retry and healthy restart');
} catch (e) {
  if (created) {
    const errors = compose('logs', '--no-color', '--tail', '10', 'proxy', 'server')
      .split('\n').filter(line => /Error:|failed|invalid|emerg/i.test(line));
    console.error(errors.join('\n'));
  }
  throw e;
} finally {
  if (created) {
    try { compose('down', '--volumes', '--timeout', '3'); }
    finally { docker('network', 'rm', network); }
  }
  await rm(cwd, { force: true, recursive: true });
}
