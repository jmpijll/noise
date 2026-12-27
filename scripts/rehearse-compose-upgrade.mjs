#!/usr/bin/env node
// Isolated, repeatable Docker Compose RC18 -> candidate upgrade, backup,
// conditional rollback, and full restore rehearsal on strictly synthetic
// uniquely named resources. All ports default to loopback.
//
// Aligns with ROADMAP.md ("Operator upgrade, restore and rollback rehearsal")
// and docs/playtest.md ("Rehearse upgrade, backup, restore and rollback").
//
// Safety guarantees:
// - NEVER builds or pulls Docker images (uses --pull never --no-build and
//   verifies local image presence before starting).
// - NEVER touches default project "noise", volume "noise_state", tag
//   "noise:rollback", or default host ports 47990/47991/47992.
// - Checks Docker containers, volumes, networks, and rollback tag before use
//   and validates rendered `docker compose config --format json` before any
//   container or volume is created.
// - Uses dynamic ports. Web and native stay on 127.0.0.1. Only the RTC UDP
//   port can bind a different local address via explicit --rtc-ip.
// - Cleans up its own container, network, named volume, rollback tag, and
//   disposable scratch directory explicitly on exit (never `down -v`).
//
// Dry-run example (cached RC18 -> 2.0.0):
//   node scripts/rehearse-compose-upgrade.mjs \
//     --from ghcr.io/jmpijll/noise:2.0.0-rc.18 \
//     --to ghcr.io/jmpijll/noise:2.0.0 \
//     --expect-from 2.0.0-rc.18 \
//     --expect-to 2.0.0
//
// Candidate rerun example (after rebuilding candidate locally):
//   node scripts/rehearse-compose-upgrade.mjs \
//     --from ghcr.io/jmpijll/noise:2.0.0-rc.18 \
//     --to noise-relay:v2.0.0-candidate \
//     --expect-from 2.0.0-rc.18 \
//     --expect-to 2.0.0
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath } from 'node:url';
import zlib from 'node:zlib';
import { launchBrowser } from './browser/cdp.mjs';
import { pickFreeTcpPort, pickFreeUdpPort, pickLocalRtcIp } from './test-browser-media.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');
const COMPOSE_FILE = path.join(REPO_ROOT, 'compose.yaml');
const FORBIDDEN_PORTS = new Set([47990, 47991, 47992, 48990, 48991, 48992]);
const PROJECT_NAME_RE = /^noise-rehearsal-[a-z0-9][a-z0-9_-]{3,42}$/;
const BACKUP_EXCLUDES = [
  'identity/host.lock',
  'identity/admin.port',
  'identity/launcher.lock',
  'identity/host.log',
  'identity/.pre-restore-*',
  'identity/.restore-*',
  'identity/.health-probe*',
  'identity/client/.restore-write-probe-*',
];
const MIN_FREE_DISK_BYTES = 200 * 1024 * 1024;

const USAGE = [
  'Usage: node scripts/rehearse-compose-upgrade.mjs [options]',
  '',
  'Options:',
  '  --from <image>               Baseline cached Docker image (default: ghcr.io/jmpijll/noise:2.0.0-rc.18)',
  '  --to <image>                 Candidate cached Docker image (default: ghcr.io/jmpijll/noise:2.0.0)',
  '  --expect-from <version>      Expected /client/version.json windows version for --from (optional)',
  '  --expect-to <version>        Expected /client/version.json windows version for --to (optional)',
  '  --project <name>             Unique Compose project name (default: noise-rehearsal-<stamp>-<hex>)',
  '  --rollback-tag <ref>         Per-project rollback tag (default: <project>:rollback)',
  '  --busybox <image>            Local busybox image for stopped tar backup (default: busybox:latest)',
  '  --work-dir <dir>             Parent dir for disposable run workspace (default: os.tmpdir())',
  '  --report <file>              Write compact JSON evidence report to <file>',
  '  --browser <auto|chrome|edge> Browser for UI & voice checks (default: auto)',
  '  --rtc-ip <127.0.0.1|auto|ip> Bind/advertise IP for RTC UDP port (default: 127.0.0.1; loopback-only)',
  '  --require-voice-rtp          Fail if two-browser WebRTC audio RTP does not complete (default: true when --rtc-ip != 127.0.0.1)',
  '  --skip-browser               Skip headless browser UI & WebRTC voice checks (API/signaling still run)',
  '  --skip-voice                 Skip browser WebRTC voice RTP check (UI + voice signaling still run)',
  '  --keep                       Keep disposable workspace files after exit',
  '  --keep-docker                Keep Docker container/volume/rollback tag after exit (for debugging)',
  '  --help, -h                   Show this help',
].join('\n');

const sha256Hex = (buf) => createHash('sha256').update(buf).digest('hex');

function makeStamp() {
  const d = new Date();
  const p = (n) => String(n).padStart(2, '0');
  return (
    String(d.getUTCFullYear()) +
    p(d.getUTCMonth() + 1) +
    p(d.getUTCDate()) +
    't' +
    p(d.getUTCHours()) +
    p(d.getUTCMinutes()) +
    p(d.getUTCSeconds()) +
    'z'
  );
}

function parseArgs(argv) {
  const stamp = makeStamp();
  const suffix = randomBytes(3).toString('hex');
  const opts = {
    from: 'ghcr.io/jmpijll/noise:2.0.0-rc.18',
    to: 'ghcr.io/jmpijll/noise:2.0.0',
    expectFrom: null,
    expectTo: null,
    project: `noise-rehearsal-${stamp}-${suffix}`,
    rollbackTag: null,
    busybox: 'busybox:latest',
    workDir: os.tmpdir(),
    report: null,
    browser: 'auto',
    rtcIp: '127.0.0.1',
    requireVoiceRtp: null,
    skipBrowser: false,
    skipVoice: false,
    keep: false,
    keepDocker: false,
    help: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--from') opts.from = argv[++i];
    else if (a === '--to') opts.to = argv[++i];
    else if (a === '--expect-from') opts.expectFrom = argv[++i];
    else if (a === '--expect-to') opts.expectTo = argv[++i];
    else if (a === '--project') opts.project = argv[++i];
    else if (a === '--rollback-tag') opts.rollbackTag = argv[++i];
    else if (a === '--busybox') opts.busybox = argv[++i];
    else if (a === '--work-dir') opts.workDir = path.resolve(argv[++i]);
    else if (a === '--report') opts.report = path.resolve(argv[++i]);
    else if (a === '--browser') opts.browser = argv[++i];
    else if (a === '--rtc-ip') opts.rtcIp = argv[++i];
    else if (a === '--require-voice-rtp') opts.requireVoiceRtp = true;
    else if (a === '--skip-browser') opts.skipBrowser = true;
    else if (a === '--skip-voice') opts.skipVoice = true;
    else if (a === '--keep') opts.keep = true;
    else if (a === '--keep-docker') opts.keepDocker = true;
    else if (a === '--help' || a === '-h') opts.help = true;
    else throw Error(`Unknown option: ${a}\n\n${USAGE}`);
  }
  if (opts.help) return opts;
  if (opts.rtcIp === 'auto') opts.rtcIp = pickLocalRtcIp();
  if (!/^\d{1,3}(?:\.\d{1,3}){3}$/.test(opts.rtcIp)) {
    throw Error(`Invalid --rtc-ip "${opts.rtcIp}": expected IPv4 address (e.g. 127.0.0.1) or "auto".`);
  }
  if (opts.requireVoiceRtp === null) {
    opts.requireVoiceRtp = opts.rtcIp !== '127.0.0.1';
  }
  if (!opts.rollbackTag) opts.rollbackTag = `${opts.project}:rollback`;
  if (!opts.from || !opts.to) throw Error('Both --from and --to images must be non-empty.');
  if (opts.project === 'noise' || !PROJECT_NAME_RE.test(opts.project)) {
    throw Error(
      `Refusing unsafe project name "${opts.project}". Must match ${PROJECT_NAME_RE} and never be "noise".`
    );
  }
  if (
    opts.rollbackTag === 'noise:rollback' ||
    opts.rollbackTag.startsWith('noise:') ||
    !opts.rollbackTag.includes('rehearsal')
  ) {
    throw Error(
      `Refusing unsafe rollback tag "${opts.rollbackTag}". Must be per-project rehearsal tag (never "noise:rollback").`
    );
  }
  if (!fs.existsSync(COMPOSE_FILE)) {
    throw Error(`compose.yaml not found at ${COMPOSE_FILE}`);
  }
  return opts;
}

function cleanEnv(extra = {}) {
  const env = { ...process.env };
  for (const key of Object.keys(env)) {
    if (key.startsWith('NOISE_') || key.startsWith('COMPOSE_')) delete env[key];
  }
  return { ...env, ...extra };
}

function dockerRun(args, { env = cleanEnv(), allowFailure = false, timeout = 120000, cwd = REPO_ROOT } = {}) {
  const res = spawnSync('docker', args, {
    cwd,
    env,
    windowsHide: true,
    encoding: 'utf8',
    timeout,
  });
  if (res.error) {
    if (allowFailure) {
      return { status: null, stdout: (res.stdout || '').trim(), stderr: String(res.error.message || res.error) };
    }
    throw res.error;
  }
  if (!allowFailure && res.status !== 0) {
    throw Error(
      `docker ${args.join(' ')} exited ${res.status}\nstdout:\n${(res.stdout || '').trim()}\nstderr:\n${(res.stderr || '').trim()}`
    );
  }
  return {
    status: res.status,
    stdout: (res.stdout || '').trim(),
    stderr: (res.stderr || '').trim(),
  };
}

function inspectLocalImage(ref) {
  const res = dockerRun(['image', 'inspect', ref], { allowFailure: true, timeout: 15000 });
  if (res.status !== 0) return null;
  const parsed = JSON.parse(res.stdout);
  if (!Array.isArray(parsed) || !parsed[0]) return null;
  const img = parsed[0];
  return {
    ref,
    id: img.Id,
    repoTags: img.RepoTags || [],
    sizeBytes: img.Size || 0,
    created: img.Created || null,
    labels: img.Config?.Labels || {},
    ociVersion: img.Config?.Labels?.['org.opencontainers.image.version'] || null,
    ociRevision: img.Config?.Labels?.['org.opencontainers.image.revision'] || null,
  };
}

async function pickDistinctPorts(rtcIp) {
  const used = new Set(FORBIDDEN_PORTS);
  const pick = async (fn, bindHost) => {
    for (let attempt = 0; attempt < 30; attempt++) {
      const port = await fn(bindHost);
      if (!used.has(port)) {
        used.add(port);
        return port;
      }
    }
    throw Error('Unable to allocate distinct non-default ports');
  };
  const nativePort = await pick(pickFreeUdpPort, '127.0.0.1');
  const rtcPort = await pick(pickFreeUdpPort, rtcIp);
  const webPort = await pick(pickFreeTcpPort, '127.0.0.1');
  return { nativePort, rtcPort, webPort, rtcIp };
}

function makeTestPng(width = 32, height = 16) {
  const raw = Buffer.alloc((width * 4 + 1) * height);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const i = y * (width * 4 + 1) + 1 + x * 4;
      raw[i] = (x * 8) & 0xff;
      raw[i + 1] = (y * 16) & 0xff;
      raw[i + 2] = 0x90;
      raw[i + 3] = 0xff;
    }
  }
  const chunk = (type, data) => {
    const len = Buffer.alloc(4);
    len.writeUInt32BE(data.length, 0);
    const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(zlib.crc32(body) >>> 0, 0);
    return Buffer.concat([len, body, crc]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8;
  ihdr[9] = 6;
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr),
    chunk('IDAT', zlib.deflateSync(raw)),
    chunk('IEND', Buffer.alloc(0)),
  ]);
}

function makeBinaryFixture(sizeBytes, seedText) {
  const buf = Buffer.alloc(sizeBytes);
  let block = createHash('sha256').update(seedText).digest();
  for (let off = 0; off < sizeBytes; off += block.length) {
    block.copy(buf, off, 0, Math.min(block.length, sizeBytes - off));
    block = createHash('sha256').update(block).digest();
  }
  return buf;
}

async function until(label, fn, timeoutMs = 25000, intervalMs = 150) {
  const deadline = Date.now() + timeoutMs;
  let lastError = null;
  while (Date.now() < deadline) {
    try {
      const value = await fn();
      if (value) return value;
      lastError = null;
    } catch (err) {
      lastError = err;
    }
    await sleep(intervalMs);
  }
  throw Error(`Timed out waiting for ${label}${lastError ? ': ' + lastError.message : ''}`);
}

function formatEnvFile({ project, image, nativePort, rtcIp, rtcPort, webPort, downloadsDir, envPath }) {
  // Always use forward slashes in Docker Compose env file paths to avoid escape issues.
  const normDownloads = downloadsDir.split(path.sep).join('/');
  const normEnv = envPath.split(path.sep).join('/');
  return [
    `COMPOSE_PROJECT_NAME=${project}`,
    `NOISE_IMAGE=${image}`,
    `NOISE_NATIVE_PORT=127.0.0.1:${nativePort}`,
    `NOISE_RTC_PORT=${rtcIp}:${rtcPort}`,
    `NOISE_WEB_BIND_IP=127.0.0.1`,
    `NOISE_WEB_PORT=${webPort}`,
    `NOISE_PUBLIC_ORIGIN=http://127.0.0.1:${webPort}`,
    `NOISE_RTC_PUBLIC_ADDR=${rtcIp}:${rtcPort}`,
    `NOISE_DOWNLOADS=${normDownloads}`,
    `NOISE_DEPLOYMENT=compose:server:${normEnv}`,
    `NOISE_VOICE_PREVIEW=1`,
    `NOISE_STREAMING_V1=1`,
    '',
  ].join('\n');
}

// ------------------------------------------------------------ Compose harness
class ComposeRehearsalHost {
  constructor({ project, envPath, ports, rollbackTag, busybox, backupDir }) {
    this.project = project;
    this.envPath = envPath;
    this.ports = ports;
    this.origin = `http://127.0.0.1:${ports.webPort}`;
    this.rollbackTag = rollbackTag;
    this.busybox = busybox;
    this.backupDir = backupDir;
    this.volumeName = `${project}_state`;
    this.networkName = `${project}_default`;
  }

  composeArgs(subArgs) {
    return ['compose', '-f', COMPOSE_FILE, '-p', this.project, '--env-file', this.envPath, ...subArgs];
  }

  compose(subArgs, { envExtra = {}, allowFailure = false, timeout = 120000 } = {}) {
    return dockerRun(this.composeArgs(subArgs), {
      env: cleanEnv(envExtra),
      allowFailure,
      timeout,
    });
  }

  verifyComposeConfig(expectedImage, expectedDownloadsDir) {
    const res = this.compose(['config', '--format', 'json'], { timeout: 30000 });
    const cfg = JSON.parse(res.stdout);
    assert.equal(cfg.name, this.project, `Compose rendered wrong project name: ${cfg.name}`);
    assert.notEqual(cfg.name, 'noise', 'Compose rendered default "noise" project');
    const volName = cfg.volumes?.state?.name;
    assert.equal(volName, this.volumeName, `Compose rendered wrong state volume: ${volName}`);
    assert.notEqual(volName, 'noise_state', 'Compose rendered default "noise_state" volume');
    const netName = cfg.networks?.default?.name;
    assert.equal(netName, this.networkName, `Compose rendered wrong network: ${netName}`);
    assert.equal(cfg.services?.server?.image, expectedImage, `Compose rendered unexpected image: ${cfg.services?.server?.image}`);

    const ports = cfg.services?.server?.ports || [];
    assert.equal(ports.length, 3, `Expected 3 published ports, got ${ports.length}`);
    for (const p of ports) {
      const expectedIp = `${p.target}/${p.protocol}` === '47991/udp' ? this.ports.rtcIp : '127.0.0.1';
      assert.equal(p.host_ip, expectedIp, `Port ${p.published}->${p.target}/${p.protocol} is NOT bound to ${expectedIp} (got ${p.host_ip})`);
      const pub = Number(p.published);
      assert.ok(!FORBIDDEN_PORTS.has(pub), `Refusing default/reserved port ${pub}`);
    }
    const byTarget = new Map(ports.map((p) => [`${p.target}/${p.protocol}`, Number(p.published)]));
    assert.equal(byTarget.get('47990/udp'), this.ports.nativePort, 'Native UDP port mismatch in compose config');
    assert.equal(byTarget.get('47991/udp'), this.ports.rtcPort, 'RTC UDP port mismatch in compose config');
    assert.equal(byTarget.get('8080/tcp'), this.ports.webPort, 'Web TCP port mismatch in compose config');

    const dlMount = (cfg.services?.server?.volumes || []).find((v) => v.target === '/downloads');
    assert.ok(dlMount && dlMount.type === 'bind', 'Missing /downloads bind mount in compose config');
    const normExpected = path.resolve(expectedDownloadsDir).toLowerCase();
    const normActual = path.resolve(dlMount.source).toLowerCase();
    assert.equal(normActual, normExpected, `/downloads mount (${dlMount.source}) does not point to isolated dir (${expectedDownloadsDir})`);
    return { project: cfg.name, volume: volName, network: netName, image: cfg.services.server.image, ports };
  }

  serverContainerId() {
    const id = this.compose(['ps', '-aq', 'server'], { timeout: 15000 }).stdout.split(/\r?\n/).filter(Boolean)[0] || '';
    assert.ok(id, 'Expected a server container ID from docker compose ps -aq server');
    return id;
  }

  containerImageId(containerId) {
    return dockerRun(['inspect', '-f', '{{.Image}}', containerId], { timeout: 15000 }).stdout;
  }

  async waitForHealthy() {
    await until('Compose server /health 200', async () => {
      const r = await fetch(this.origin + '/health', { signal: AbortSignal.timeout(2000) });
      await r.arrayBuffer();
      return r.status === 200;
    }, 30000, 200);
  }

  async readClientVersion() {
    const resp = await fetch(this.origin + '/client/version.json', { signal: AbortSignal.timeout(5000) });
    assert.equal(resp.status, 200, `/client/version.json returned HTTP ${resp.status}`);
    const data = await resp.json();
    assert.equal(typeof data?.windows, 'string', `Missing "windows" in /client/version.json: ${JSON.stringify(data)}`);
    assert.ok(data.windows.length > 0, 'Empty "windows" in /client/version.json');
    assert.equal(typeof data?.build, 'string', `Missing "build" in /client/version.json: ${JSON.stringify(data)}`);
    assert.ok(data.build.length > 0, 'Empty "build" in /client/version.json');
    return data;
  }

  serverRun(args, { imageOverride = null, mountBackupRo = false, allowFailure = false, timeout = 60000 } = {}) {
    const sub = ['run', '--rm', '--no-deps', '--pull', 'never'];
    if (mountBackupRo) sub.push('-v', `${this.backupDir}:/backup:ro`);
    sub.push('server', ...args);
    const envExtra = imageOverride ? { NOISE_IMAGE: imageOverride } : {};
    return this.compose(sub, { envExtra, allowFailure, timeout });
  }

  up({ wait = false, imageOverride = null, timeout = 90000 } = {}) {
    const sub = ['up', '-d', '--pull', 'never', '--no-build'];
    if (wait) sub.push('--wait');
    sub.push('server');
    const envExtra = imageOverride ? { NOISE_IMAGE: imageOverride } : {};
    return this.compose(sub, { envExtra, timeout });
  }

  stop() {
    return this.compose(['stop', 'server'], { timeout: 45000 });
  }

  createStoppedBackup(containerId, archiveName) {
    const excludeArgs = BACKUP_EXCLUDES.flatMap((entry) => ['--exclude', entry]);
    dockerRun(
      [
        'run', '--rm', '--network', 'none',
        '--volumes-from', containerId,
        '-v', `${this.backupDir}:/backup`,
        this.busybox,
        'tar', 'czf', `/backup/${archiveName}`, '-C', '/data',
        ...excludeArgs, 'identity',
      ],
      { timeout: 60000 }
    );
    const fullPath = path.join(this.backupDir, archiveName);
    const stat = fs.statSync(fullPath);
    assert.ok(stat.size > 0, 'Backup archive is empty');
    return { archivePath: fullPath, sizeBytes: stat.size, sha256: sha256Hex(fs.readFileSync(fullPath)) };
  }

  listPreRestoreDirs() {
    const res = dockerRun(
      [
        'run', '--rm', '--network', 'none',
        '-v', `${this.volumeName}:/data:ro`,
        this.busybox,
        'sh', '-c', 'ls -1A /data/identity 2>/dev/null | grep "^\\.pre-restore-" || true',
      ],
      { timeout: 30000 }
    );
    return res.stdout ? res.stdout.split(/\r?\n/).filter(Boolean).sort() : [];
  }

  async apiRaw(session, area, command) {
    const resp = await fetch(this.origin + '/api/v1/request', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session, request: { area, command } }),
      signal: AbortSignal.timeout(15000),
    });
    return { status: resp.status, body: await resp.json() };
  }

  async api(session, area, command) {
    const { body } = await this.apiRaw(session, area, command);
    assert.ok(body.ok, `${area}.${command.op ?? ''} failed: ${body.error}`);
    return body.result;
  }

  async syncAll(session, channelId) {
    const messages = [];
    for (let after = 0; ; ) {
      const page = await this.api(session, 'history', { op: 'sync', channel_id: channelId, after_seq: after });
      messages.push(...page.messages);
      if (!page.has_more || !(page.next_after_seq > after)) return messages;
      after = page.next_after_seq;
    }
  }

  async uploadAndSend(session, channelId, { clientId, body, filename, contentType, bytes, inline = false, width, height }) {
    const started = await this.api(session, 'history', {
      op: 'start_upload',
      channel_id: channelId,
      client_upload_id: clientId,
      filename,
      content_type: contentType,
      size_bytes: bytes.length,
      inline,
      ...(width ? { width, height } : {}),
    });
    for (let offset = 0; offset < bytes.length; offset += 60000) {
      await this.api(session, 'history', {
        op: 'upload_chunk',
        channel_id: channelId,
        upload_id: started.upload_id,
        offset,
        data_b64: bytes.subarray(offset, offset + 60000).toString('base64'),
      });
    }
    const sent = await this.api(session, 'history', {
      op: 'send_message',
      channel_id: channelId,
      client_message_id: clientId,
      body,
      upload_ids: [started.upload_id],
    });
    const att = sent.message.attachments?.[0];
    assert.ok(att?.attachment_id, 'Expected committed attachment on message');
    return { messageId: sent.message.message_id, attachmentId: att.attachment_id, sha256: sha256Hex(bytes) };
  }

  async downloadAttachmentHttp(session, channelId, attachmentId) {
    const resp = await fetch(`${this.origin}/api/v1/attachments/${channelId}/${attachmentId}`, {
      headers: { Authorization: `Bearer ${session}` },
      signal: AbortSignal.timeout(15000),
    });
    return {
      status: resp.status,
      sha256Header: resp.headers.get('x-noise-sha256'),
      bytes: Buffer.from(await resp.arrayBuffer()),
    };
  }

  async downloadAttachmentChunks(session, channelId, attachmentId) {
    const parts = [];
    for (let offset = 0; ; ) {
      const chunk = await this.api(session, 'history', {
        op: 'download_chunk',
        channel_id: channelId,
        attachment_id: attachmentId,
        offset,
      });
      parts.push(Buffer.from(chunk.data_b64, 'base64'));
      if (chunk.eof) return Buffer.concat(parts);
      assert.ok(chunk.next_offset > offset, 'download_chunk did not advance offset');
      offset = chunk.next_offset;
    }
  }
}

// ------------------------------------------------------------ Browser + Voice
const SYNTHETIC_MEDIA_STUB = `(() => {
  window.__rehearsal = { mics: [], peers: [], audio: [], iceStates: [], rtcReplies: [] };
  const NativePC = window.RTCPeerConnection;
  window.RTCPeerConnection = class extends NativePC {
    constructor(...args) {
      super(...args);
      window.__rehearsal.peers.push(this);
      this.addEventListener('iceconnectionstatechange', () => {
        window.__rehearsal.iceStates.push(this.iceConnectionState);
      });
    }
  };
  const nativeFetch = window.fetch.bind(window);
  window.fetch = async (url, opts) => {
    const resp = await nativeFetch(url, opts);
    try {
      if (String(url).includes('/api/v1/request') && opts?.body) {
        const parsed = JSON.parse(opts.body);
        if (parsed?.request?.area === 'rtc') {
          const cloned = await resp.clone().json();
          const sdp = cloned?.result?.sdp || '';
          const candidates = sdp.split(/\\r?\\n/).filter((l) => l.startsWith('a=candidate:'));
          window.__rehearsal.rtcReplies.push({
            status: resp.status,
            ok: Boolean(cloned?.ok),
            error: cloned?.error || null,
            hasSdpAnswer: sdp.includes('v=0') && sdp.includes('m=audio'),
            candidates,
          });
        }
      }
    } catch {}
    return resp;
  };
  Object.defineProperty(navigator.mediaDevices, 'enumerateDevices', {
    value: async () => [{ kind: 'audioinput', label: 'Synthetic rehearsal mic', deviceId: 'synthetic-mic' }],
  });
  Object.defineProperty(navigator.mediaDevices, 'getUserMedia', {
    value: async (c) => {
      if (!c?.audio || c?.video) throw Error('Expected audio-only synthetic mic request');
      const ctx = new AudioContext(), osc = ctx.createOscillator(), dest = ctx.createMediaStreamDestination();
      osc.frequency.value = 370; osc.connect(dest); osc.start(); await ctx.resume();
      window.__rehearsal.audio.push(ctx);
      window.__rehearsal.mics.push(dest.stream.getAudioTracks()[0]);
      return dest.stream;
    },
  });
  window.__rehearsal.stats = async (kind) => {
    let packets = 0, energy = 0, connected = 0;
    const states = [];
    for (const pc of window.__rehearsal.peers) {
      states.push(pc.connectionState + '/' + pc.iceConnectionState);
      if (pc.connectionState === 'connected' || pc.iceConnectionState === 'connected' || pc.iceConnectionState === 'completed') {
        connected++;
        for (const r of (await pc.getStats()).values()) {
          if (r.type === kind && r.kind === 'audio') {
            packets += (kind === 'outbound-rtp' ? r.packetsSent : r.packetsReceived) || 0;
            energy += r.totalAudioEnergy || 0;
          }
        }
      }
    }
    return { packets, energy, connected, peerCount: window.__rehearsal.peers.length, states, rtcReplies: window.__rehearsal.rtcReplies };
  };
})();`;

// Verify voice room signaling/access via HTTP API on loopback.
async function verifyVoiceSignalingApi(host, fixture, { phaseLabel, expectCrewAllowed }) {
  // Check room presence works for owner on private voice channel.
  const presence = await host.api(fixture.owner.token, 'presence', { channel: fixture.channels.raidVoice });
  assert.ok(presence && Array.isArray(presence.tracks), `${phaseLabel}: presence missing tracks array`);

  // Verify guest is denied private voice channel presence.
  const guestPresence = await host.apiRaw(fixture.guest.token, 'presence', { channel: fixture.channels.raidVoice });
  assert.equal(guestPresence.body.ok, false, `${phaseLabel}: guest should be denied private voice presence`);
  assert.equal(guestPresence.body.error, 'forbidden', `${phaseLabel}: expected forbidden for guest voice presence`);

  // Verify crew permission matches expected role state.
  const crewPresence = await host.apiRaw(fixture.crew.token, 'presence', { channel: fixture.channels.raidVoice });
  assert.equal(crewPresence.body.ok, expectCrewAllowed, `${phaseLabel}: crew voice presence access mismatch`);
  if (!expectCrewAllowed) {
    assert.equal(crewPresence.body.error, 'forbidden', `${phaseLabel}: expected forbidden for unassigned crew voice presence`);
  }
  return {
    ownerPresenceTracks: presence.tracks.length,
    guestDenied: true,
    crewAllowed: expectCrewAllowed,
  };
}

async function verifyBrowserUiAndVoice(host, fixture, { label, browser, profilesDir, activeBrowsers, skipVoice, requireVoiceRtp }) {
  const openAndSignIn = async (roleLabel, user) => {
    const page = await launchBrowser({
      label: `rehearsal-${roleLabel}-${label}`,
      browser,
      disableGpu: true,
      profileRoot: profilesDir,
    });
    activeBrowsers.add(page);
    await page.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
    await page.send('Page.addScriptToEvaluateOnNewDocument', { source: SYNTHETIC_MEDIA_STUB });
    await page.navigate(host.origin + '/client/');
    await until(`${roleLabel} login form`, () => page.evaluate("!!document.querySelector('#login') && !!document.querySelector('#username')"));
    await page.evaluate(
      `document.querySelector('#username').value=${JSON.stringify(user.username)};` +
      `document.querySelector('#password').value=${JSON.stringify(user.password)};` +
      `document.querySelector('#login').requestSubmit(); void 0`
    );
    await until(
      `${roleLabel} synced in UI`,
      () => page.evaluate("!document.querySelector('#panes')?.hidden && !!document.querySelector('#menu-refresh')?.dataset.synced && !document.querySelector('#message')?.disabled"),
      25000
    );
    return page;
  };

  let ownerPage, crewPage;
  const result = {
    uiVerified: false,
    voiceRtpStatus: skipVoice ? 'skipped' : 'not-run',
    ownerStats: null,
    crewStats: null,
    voiceBlocker: null,
  };

  try {
    ownerPage = await openAndSignIn('owner', fixture.owner);
    crewPage = await openAndSignIn('crew', fixture.crew);

    await until(
      'owner UI shows baseline chat and inline attachment',
      () => ownerPage.evaluate(
        `document.querySelector('#feed')?.textContent.includes(${JSON.stringify(fixture.messages.publicBaseline.body)}) && ` +
        `[...document.querySelectorAll('#feed img.post-image')].some((img) => img.complete && img.naturalWidth > 0)`
      ),
      20000
    );
    const checkSidebar = (page) => page.evaluate(
      `({` +
      `vault: !!document.querySelector('#channels button[data-id="${fixture.channels.raidVault}"]'),` +
      `voice: !!document.querySelector('#voice-room-${fixture.channels.raidVoice}'),` +
      `postMsg: document.querySelector('#feed')?.textContent.includes(${JSON.stringify(fixture.messages.postUpgrade.body)})` +
      `})`
    );
    assert.deepEqual(await checkSidebar(ownerPage), { vault: true, voice: true, postMsg: false });
    assert.deepEqual(await checkSidebar(crewPage), { vault: true, voice: true, postMsg: false });
    result.uiVerified = true;

    if (skipVoice) return result;

    // Attempt full two-browser WebRTC voice over loopback (127.0.0.1:<rtcPort>).
    // Note: on Windows hosts with non-loopback NICs, Chromium's ICE port
    // allocator may exclude 127.0.0.1 host candidates even when SDP signaling
    // succeeds; we record both SDP signaling and ICE/RTP results explicitly.
    const joinSel = `#voice-room-${fixture.channels.raidVoice} [data-action=join-voice]`;
    // Up to 2.3.0 the join sheet has options and a confirm button. Later
    // versions ask once per device with one button per choice (W238).
    const clickJoin = async (page, optionSel, confirmSel, action) => {
      const card = `.join-prompt.join-first [data-action=${action}]`;
      await until('Raid Voice join control', () => page.evaluate(`!!document.querySelector(${JSON.stringify(joinSel)}) && !document.querySelector(${JSON.stringify(joinSel)}).disabled`));
      await page.evaluate(`document.querySelector(${JSON.stringify(joinSel)}).click(); void 0`);
      await until('voice join sheet', () => page.evaluate(`!!document.querySelector(${JSON.stringify(optionSel + ',' + card)})`));
      if (await page.evaluate(`!!document.querySelector(${JSON.stringify(card)})`)) {
        await page.evaluate(`document.querySelector(${JSON.stringify(card)}).click(); void 0`);
        return;
      }
      await page.evaluate(`document.querySelector(${JSON.stringify(optionSel)}).click(); document.querySelector(${JSON.stringify(confirmSel)}).click(); void 0`);
    };

    await clickJoin(ownerPage, '.join-options > :first-child', '.join-actions button:last-child', 'confirm-voice');
    // First assert the Noise server accepted the voice SDP offer and returned a
    // valid SDP answer advertising the expected RTC candidate.
    await until(
      'server RTC SDP voice answer',
      async () => {
        const s = await ownerPage.evaluate("window.__rehearsal.stats('outbound-rtp')");
        return s.rtcReplies.some((r) => r.ok && r.hasSdpAnswer);
      },
      15000
    );
    const expectedCandidateFragment = `${host.ports.rtcIp} ${host.ports.rtcPort}`;
    const postOfferStats = await ownerPage.evaluate("window.__rehearsal.stats('outbound-rtp')");
    const goodReply = postOfferStats.rtcReplies.find((r) => r.ok && r.hasSdpAnswer);
    assert.ok(goodReply, `${label}: server did not return a valid RTC SDP answer`);
    assert.ok(
      goodReply.candidates.some((c) => c.includes(expectedCandidateFragment)),
      `${label}: RTC SDP answer candidates (${JSON.stringify(goodReply.candidates)}) missing "${expectedCandidateFragment}"`
    );
    result.rtcSignalingVerified = {
      status: goodReply.status,
      hasSdpAnswer: goodReply.hasSdpAnswer,
      candidateMatched: expectedCandidateFragment,
      candidates: goodReply.candidates,
    };

    let ownerConnected = false;
    try {
      await until('owner voice connected', () => ownerPage.evaluate("document.querySelector('.media-call')?.textContent.includes('Voice connected')"), 12000);
      await until('owner outbound audio RTP', async () => (await ownerPage.evaluate("window.__rehearsal.stats('outbound-rtp')")).packets > 10, 12000);
      ownerConnected = true;
    } catch (err) {
      result.ownerStats = await ownerPage.evaluate("window.__rehearsal.stats('outbound-rtp')").catch(() => null);
      const callHeader = await ownerPage.evaluate("document.querySelector('.media-call')?.textContent?.slice(0, 80)?.trim() || ''").catch(() => '');
      result.voiceRtpStatus = host.ports.rtcIp === '127.0.0.1' ? 'signaled-ice-loopback-blocked' : 'failed';
      result.voiceBlocker =
        `WebRTC ICE did not complete on ${host.ports.rtcIp}:${host.ports.rtcPort} (${err.message}; header="${callHeader}"; states=${JSON.stringify(result.ownerStats?.states || [])}). ` +
        `Server SDP voice signaling succeeded (candidate "${expectedCandidateFragment}" returned), ` +
        `but Chromium ICE on Windows filters 127.0.0.1 host candidates when non-loopback NICs exist (rerun with --rtc-ip auto --require-voice-rtp for full RTP).`;
      if (requireVoiceRtp) throw Error(result.voiceBlocker);
      return result;
    }

    if (ownerConnected) {
      result.ownerStats = await ownerPage.evaluate("window.__rehearsal.stats('outbound-rtp')");
      await clickJoin(crewPage, '.join-options > :nth-child(2)', '[data-action=listen-only]', 'listen-only');
      await until('crew inbound synthetic voice audio', async () => {
        const s = await crewPage.evaluate("window.__rehearsal.stats('inbound-rtp')");
        return s.packets >= 10 && s.energy > 0.0001;
      }, 20000);
      result.crewStats = await crewPage.evaluate("window.__rehearsal.stats('inbound-rtp')");
      result.voiceRtpStatus = 'verified-bidirectional-rtp';
    }
    return result;
  } finally {
    for (const p of [ownerPage, crewPage]) {
      if (!p) continue;
      await p.close().catch(() => {});
      activeBrowsers.delete(p);
    }
  }
}

// ------------------------------------------------------------ State assertions
async function assertAttachmentIntact(host, httpSession, chunkSession, channelId, att, label) {
  const httpRes = await host.downloadAttachmentHttp(httpSession, channelId, att.attachmentId);
  assert.equal(httpRes.status, 200, `${label}: HTTP download failed (status ${httpRes.status})`);
  assert.equal(httpRes.sha256Header, att.sha256, `${label}: header SHA-256 mismatch`);
  assert.equal(sha256Hex(httpRes.bytes), att.sha256, `${label}: HTTP body SHA-256 mismatch`);
  const chunkBytes = await host.downloadAttachmentChunks(chunkSession, channelId, att.attachmentId);
  assert.equal(sha256Hex(chunkBytes), att.sha256, `${label}: download_chunk SHA-256 mismatch`);
}

async function assertPopulatedState(host, fixture, { expectPostUpgrade, phaseLabel }) {
  // 1. Fresh owner password login, identity pin, existing sessions, owner-only health.
  const signedIn = await host.api(null, 'account', {
    op: 'sign_in',
    username: fixture.owner.username,
    password: fixture.owner.password,
  });
  assert.ok(signedIn.token, `${phaseLabel}: owner sign_in returned no token`);
  const ownerWho = await host.api(signedIn.token, 'account', { op: 'whoami' });
  assert.equal(ownerWho.server_pin.toLowerCase(), fixture.pin, `${phaseLabel}: server pin changed`);
  assert.equal(ownerWho.rank, 'owner', `${phaseLabel}: signed-in owner lost owner rank`);
  assert.equal(ownerWho.server?.name, fixture.serverName, `${phaseLabel}: server name mismatch`);
  assert.equal((await host.api(fixture.crew.token, 'account', { op: 'whoami' })).member_id, fixture.crew.memberId);
  assert.equal((await host.api(fixture.guest.token, 'account', { op: 'whoami' })).member_id, fixture.guest.memberId);

  const overview = await host.api(signedIn.token, 'health', { op: 'overview' });
  assert.ok(Number.isInteger(overview.schema_version) && overview.schema_version >= 2, `${phaseLabel}: invalid schema_version`);
  assert.equal(overview.checkpoint?.schema_version, fixture.schemaVersion, `${phaseLabel}: checkpoint schema_version lost`);
  const crewHealth = await host.apiRaw(fixture.crew.token, 'health', { op: 'overview' });
  assert.equal(crewHealth.body.ok, false);
  assert.equal(crewHealth.body.error, 'forbidden', `${phaseLabel}: non-owner allowed health.overview`);

  // 2. Roles and channel visibility matrix.
  const { roles } = await host.api(signedIn.token, 'account', { op: 'list_roles' });
  const raidCrew = roles.find((r) => r.role_id === fixture.roles.raidCrew);
  const archiveReaders = roles.find((r) => r.role_id === fixture.roles.archiveReaders);
  const modRole = roles.find((r) => r.builtin === 'moderator');
  assert.ok(raidCrew?.name === 'Raid Crew' && raidCrew.color?.toLowerCase() === '#3ba55d', `${phaseLabel}: Raid Crew mismatch`);
  assert.ok(archiveReaders?.name === 'Archive Readers' && archiveReaders.color?.toLowerCase() === '#e67e22', `${phaseLabel}: Archive Readers mismatch`);
  assert.ok(modRole?.member_ids.includes(fixture.mod.memberId), `${phaseLabel}: Moderator assignment lost`);
  assert.equal(raidCrew.member_ids.includes(fixture.crew.memberId), !expectPostUpgrade, `${phaseLabel}: Raid Crew membership mismatch`);
  assert.equal(roles.some((r) => r.name === 'PostUpgradeTempRole'), expectPostUpgrade, `${phaseLabel}: PostUpgradeTempRole mismatch`);

  const listIds = async (token) => (await host.api(token, 'account', { op: 'list_channels' })).channels.map((c) => c.channel_id);
  const [ownerChannels, crewChannels, guestChannels] = await Promise.all([
    listIds(signedIn.token),
    listIds(fixture.crew.token),
    listIds(fixture.guest.token),
  ]);
  assert.ok(ownerChannels.includes(fixture.channels.raidVault) && ownerChannels.includes(fixture.channels.raidVoice), `${phaseLabel}: owner missing private channels`);
  assert.equal(crewChannels.includes(fixture.channels.raidVault), !expectPostUpgrade, `${phaseLabel}: crew #raid-vault visibility mismatch`);
  assert.equal(crewChannels.includes(fixture.channels.raidVoice), !expectPostUpgrade, `${phaseLabel}: crew Raid Voice visibility mismatch`);
  assert.equal(guestChannels.includes(fixture.channels.raidVault) || guestChannels.includes(fixture.channels.raidVoice), false, `${phaseLabel}: guest leaked private channel`);
  if (fixture.channels.postUpgradeChannel) {
    assert.equal(ownerChannels.includes(fixture.channels.postUpgradeChannel), expectPostUpgrade, `${phaseLabel}: #post-upgrade-only mismatch`);
  }

  const guestSync = await host.apiRaw(fixture.guest.token, 'history', { op: 'sync', channel_id: fixture.channels.raidVault, after_seq: 0 });
  assert.equal(guestSync.body.ok, false);
  assert.equal(guestSync.body.error, 'forbidden', `${phaseLabel}: guest could sync private #raid-vault`);

  // 3. Messages (public + reaction + pin, private edited, DM, post-upgrade).
  const generalMsgs = await host.syncAll(signedIn.token, fixture.channels.general);
  const pubMsg = generalMsgs.find((m) => m.message_id === fixture.messages.publicBaseline.messageId);
  assert.ok(pubMsg?.body === fixture.messages.publicBaseline.body, `${phaseLabel}: baseline public message missing`);
  assert.ok((pubMsg.reactions || []).some((r) => r.emoji === '🔥' && r.count >= 1), `${phaseLabel}: baseline reaction missing`);
  const pins = await host.api(signedIn.token, 'history', { op: 'list_pins', channel_id: fixture.channels.general });
  assert.ok((pins.pins || []).some((p) => p.message_id === fixture.messages.publicBaseline.messageId), `${phaseLabel}: baseline pin missing`);
  assert.equal(generalMsgs.some((m) => m.body === fixture.messages.postUpgrade.body), expectPostUpgrade, `${phaseLabel}: post-upgrade message mismatch`);

  const vaultReader = expectPostUpgrade ? signedIn.token : fixture.crew.token;
  const vaultMsgs = await host.syncAll(vaultReader, fixture.channels.raidVault);
  assert.ok(
    vaultMsgs.find((m) => m.message_id === fixture.messages.privateEdited.messageId)?.body === fixture.messages.privateEdited.editedBody,
    `${phaseLabel}: private edited message mismatch`
  );
  assert.ok(
    (await host.syncAll(fixture.crew.token, fixture.channels.dmOwnerCrew)).some((m) => m.body === fixture.messages.dmBaseline.body),
    `${phaseLabel}: owner<->crew DM missing`
  );

  // 4. Attachments (HTTP + download_chunk + private denial + post-upgrade).
  await assertAttachmentIntact(host, signedIn.token, fixture.guest.token, fixture.channels.general, fixture.attachments.publicPng, `${phaseLabel} baseline PNG`);
  await assertAttachmentIntact(host, vaultReader, vaultReader, fixture.channels.raidVault, fixture.attachments.privateBin, `${phaseLabel} private binary`);
  assert.equal(
    (await host.downloadAttachmentHttp(fixture.guest.token, fixture.channels.raidVault, fixture.attachments.privateBin.attachmentId)).status,
    403,
    `${phaseLabel}: guest downloaded private attachment`
  );

  if (fixture.attachments.postUpgradeBin) {
    const postAtt = fixture.attachments.postUpgradeBin;
    const postHttp = await host.downloadAttachmentHttp(signedIn.token, fixture.channels.general, postAtt.attachmentId);
    assert.equal(postHttp.status, expectPostUpgrade ? 200 : 404, `${phaseLabel}: post-upgrade attachment status mismatch`);
    if (expectPostUpgrade) {
      assert.equal(sha256Hex(postHttp.bytes), postAtt.sha256, `${phaseLabel}: post-upgrade attachment SHA-256 mismatch`);
    }
  }

  // 5. Voice channel access & presence API.
  const voiceApi = await verifyVoiceSignalingApi(host, fixture, { phaseLabel, expectCrewAllowed: !expectPostUpgrade });
  return { overview, voiceApi };
}

function assertRestoreAndIdempotency(host, archiveName, preRestoreBefore, restoreRes) {
  assert.match(restoreRes.stdout, /Restored/, `Expected Restored message, got: ${restoreRes.stdout}`);
  const setAsides = host.listPreRestoreDirs();
  assert.equal(setAsides.length, preRestoreBefore.length + 1, `Expected 1 new .pre-restore-* dir, got ${JSON.stringify(setAsides)}`);
  const retry = host.serverRun(['restore', '/data/identity', `/backup/${archiveName}`], {
    imageOverride: host.rollbackTag,
    mountBackupRo: true,
  });
  assert.match(retry.stdout, /already restored/, `Expected idempotent retry message, got: ${retry.stdout}`);
  assert.deepEqual(host.listPreRestoreDirs(), setAsides, 'Idempotent retry created an extra .pre-restore-* directory');
  return setAsides[setAsides.length - 1];
}

function listDockerResources() {
  const lines = (args) => {
    const out = dockerRun(args, { timeout: 15000 }).stdout;
    return out ? out.split(/\r?\n/).filter(Boolean) : [];
  };
  return {
    containers: lines(['ps', '-a', '--format', '{{.Names}}']),
    volumes: lines(['volume', 'ls', '--format', '{{.Name}}']),
    networks: lines(['network', 'ls', '--format', '{{.Name}}']),
  };
}

// ----------------------------------------------------------------------- main
async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    console.log(USAGE);
    return;
  }

  const evidence = {
    startedAt: new Date().toISOString(),
    finishedAt: null,
    status: 'running',
    project: opts.project,
    rollbackTag: opts.rollbackTag,
    composeFile: COMPOSE_FILE,
    from: null,
    to: null,
    busybox: null,
    ports: null,
    diskFreeBytesBefore: null,
    diskFreeBytesAfter: null,
    composeConfigVerified: null,
    phases: {},
    cleanup: null,
    blockers: [],
  };

  // Pre-flight disk check.
  const statfs = await fsp.statfs(opts.workDir);
  evidence.diskFreeBytesBefore = Number(statfs.bavail) * Number(statfs.bsize);
  assert.ok(
    evidence.diskFreeBytesBefore >= MIN_FREE_DISK_BYTES,
    `Insufficient free disk space (${Math.round(evidence.diskFreeBytesBefore / 1048576)} MiB free; need >= ${MIN_FREE_DISK_BYTES / 1048576} MiB)`
  );

  // Pre-flight local image verification (zero pulls, zero builds).
  const fromImg = inspectLocalImage(opts.from);
  assert.ok(fromImg, `Local baseline image not found: ${opts.from} (this script never pulls or builds images)`);
  const toImg = inspectLocalImage(opts.to);
  assert.ok(toImg, `Local candidate image not found: ${opts.to} (this script never pulls or builds images)`);
  const busyboxImg = inspectLocalImage(opts.busybox);
  assert.ok(busyboxImg, `Local busybox image not found: ${opts.busybox} (needed for stopped tar backup)`);
  assert.notEqual(fromImg.id, toImg.id, `--from (${opts.from}) and --to (${opts.to}) resolve to the same image ID (${fromImg.id})`);

  evidence.from = { ref: opts.from, id: fromImg.id, ociVersion: fromImg.ociVersion, ociRevision: fromImg.ociRevision };
  evidence.to = { ref: opts.to, id: toImg.id, ociVersion: toImg.ociVersion, ociRevision: toImg.ociRevision };
  evidence.busybox = { ref: opts.busybox, id: busyboxImg.id };

  // Pre-flight Docker collision guard: verify none of our unique names exist.
  const beforeDocker = listDockerResources();
  const volumeName = `${opts.project}_state`;
  const networkName = `${opts.project}_default`;
  assert.ok(
    !beforeDocker.containers.some((c) => c === opts.project || c.startsWith(`${opts.project}-`) || c.startsWith(`${opts.project}_`)),
    `Pre-existing container collides with project "${opts.project}"`
  );
  assert.ok(!beforeDocker.volumes.includes(volumeName), `Pre-existing volume collides with "${volumeName}"`);
  assert.ok(!beforeDocker.networks.includes(networkName), `Pre-existing network collides with "${networkName}"`);
  assert.equal(inspectLocalImage(opts.rollbackTag), null, `Pre-existing rollback tag collides with "${opts.rollbackTag}"`);

  // Prepare disposable workspace directory.
  await fsp.mkdir(opts.workDir, { recursive: true });
  const runDir = await fsp.mkdtemp(path.join(opts.workDir, `${opts.project}-`));
  const backupDir = path.join(runDir, 'backups');
  const downloadsDir = path.join(runDir, 'downloads');
  const profilesDir = path.join(runDir, 'profiles');
  const envPath = path.join(runDir, 'rehearsal.env');
  await fsp.mkdir(backupDir);
  await fsp.mkdir(downloadsDir);
  await fsp.mkdir(profilesDir);

  const ports = await pickDistinctPorts(opts.rtcIp);
  evidence.ports = ports;
  await fsp.writeFile(
    envPath,
    formatEnvFile({
      project: opts.project,
      image: opts.from,
      nativePort: ports.nativePort,
      rtcIp: ports.rtcIp,
      rtcPort: ports.rtcPort,
      webPort: ports.webPort,
      downloadsDir,
      envPath,
    }),
    'utf8'
  );

  const host = new ComposeRehearsalHost({
    project: opts.project,
    envPath,
    ports,
    rollbackTag: opts.rollbackTag,
    busybox: opts.busybox,
    backupDir,
  });

  // Validate Compose isolation config BEFORE creating any container/volume.
  evidence.composeConfigVerified = host.verifyComposeConfig(opts.from, downloadsDir);
  console.log(
    `PASS Phase 0: pre-flight isolation verified (project=${opts.project}, volume=${volumeName}, ` +
    `loopback ports native=${ports.nativePort}/udp rtc=${ports.rtcPort}/udp web=${ports.webPort}/tcp)`
  );

  const activeBrowsers = new Set();
  let rollbackTagCreated = false;
  let cleanupPromise = null;

  const cleanup = () => (cleanupPromise ??= (async () => {
    const report = {
      browsersClosed: activeBrowsers.size,
      composeDown: null,
      volumeRemoved: null,
      rollbackTagRemoved: null,
      workspaceRemoved: false,
      residualContainers: [],
      residualVolumes: [],
      residualNetworks: [],
      residualRollbackTag: false,
    };
    await Promise.all([...activeBrowsers].map((b) => b.close().catch(() => {})));
    activeBrowsers.clear();

    if (!opts.keepDocker) {
      // Explicit cleanup matching docs/playtest.md step 7 (never `down -v`).
      const downRes = host.compose(['down', '--remove-orphans'], { allowFailure: true, timeout: 45000 });
      report.composeDown = downRes.status === 0;
      const volRes = dockerRun(['volume', 'rm', volumeName], { allowFailure: true, timeout: 30000 });
      report.volumeRemoved = volRes.status === 0;
      if (rollbackTagCreated || inspectLocalImage(opts.rollbackTag)) {
        const rmiRes = dockerRun(['rmi', opts.rollbackTag], { allowFailure: true, timeout: 30000 });
        report.rollbackTagRemoved = rmiRes.status === 0;
      }
      const afterDocker = listDockerResources();
      report.residualContainers = afterDocker.containers.filter(
        (c) => c === opts.project || c.startsWith(`${opts.project}-`) || c.startsWith(`${opts.project}_`)
      );
      report.residualVolumes = afterDocker.volumes.filter((v) => v === volumeName);
      report.residualNetworks = afterDocker.networks.filter((n) => n === networkName);
      report.residualRollbackTag = inspectLocalImage(opts.rollbackTag) !== null;
    }

    if (!opts.keep && fs.existsSync(runDir)) {
      await fsp.rm(runDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
      report.workspaceRemoved = !fs.existsSync(runDir);
    }
    evidence.cleanup = report;
  })());

  for (const sig of ['SIGINT', 'SIGTERM', 'SIGBREAK', 'SIGHUP']) {
    process.on(sig, () => {
      cleanup().finally(() => process.exit(130));
    });
  }

  try {
    // --------------------------------------------------- Phase 1: RC18 baseline
    host.serverRun(['init', '/data/identity']);
    const pin = host.serverRun(['fingerprint', '/data/identity']).stdout.toLowerCase();
    assert.match(pin, /^[0-9a-f]{64}$/, `Unexpected fingerprint: ${pin}`);
    const bootstrapOut = host.serverRun(['bootstrap', '/data/identity', `127.0.0.1:${ports.nativePort}`]).stdout;
    const bootstrap = JSON.parse(bootstrapOut);
    assert.ok(bootstrap.invite, 'bootstrap returned no invite');

    host.up({ wait: true });
    await host.waitForHealthy();
    const rc16ContainerId = host.serverContainerId();
    const rc16RunningImgId = host.containerImageId(rc16ContainerId);
    assert.equal(rc16RunningImgId, fromImg.id, `Expected running container image ${fromImg.id}, got ${rc16RunningImgId}`);

    const fromVer = await host.readClientVersion();
    if (opts.expectFrom) {
      assert.equal(fromVer.windows, opts.expectFrom, `Expected baseline version ${opts.expectFrom}, got ${fromVer.windows}`);
    }

    const ownerToken = randomBytes(32).toString('base64url');
    const ownerPassword = 'Rehearsal-Owner-' + randomBytes(6).toString('hex');
    await host.api(null, 'account', { op: 'join', invite: bootstrap.invite, join_secret: ownerToken, display_name: 'FixtureOwner' });
    await host.api(ownerToken, 'account', { op: 'upgrade', username: 'rehearsal_owner', password: ownerPassword });
    const ownerWho = await host.api(ownerToken, 'account', { op: 'whoami' });
    await host.api(ownerToken, 'account', { op: 'set_server_profile', name: 'RC Rehearsal Server' });

    const modRole = (await host.api(ownerToken, 'account', { op: 'list_roles' })).roles.find((r) => r.builtin === 'moderator');
    assert.ok(modRole, 'Built-in Moderator role missing');
    const raidCrewRole = await host.api(ownerToken, 'account', {
      op: 'create_role',
      name: 'Raid Crew',
      color: '#3BA55D',
      permissions: ['view_channels', 'send_messages', 'connect_voice', 'speak'],
    });
    const archiveReadersRole = await host.api(ownerToken, 'account', {
      op: 'create_role',
      name: 'Archive Readers',
      color: '#E67E22',
    });

    const invite = (await host.api(ownerToken, 'account', {
      op: 'create_invite',
      expires_at: Math.floor(Date.now() / 1000) + 3600,
      max_uses: 5,
    })).invite;
    const joinMember = async (displayName, username) => {
      const token = randomBytes(32).toString('base64url');
      await host.api(null, 'account', { op: 'join', invite, join_secret: token, display_name: displayName });
      const password = username ? 'Rehearsal-Member-' + randomBytes(6).toString('hex') : null;
      if (username) await host.api(token, 'account', { op: 'upgrade', username, password });
      return { token, username, password, memberId: (await host.api(token, 'account', { op: 'whoami' })).member_id };
    };
    const [modMember, crewMember, guestMember] = [
      await joinMember('FixtureMod', 'rehearsal_mod'),
      await joinMember('FixtureCrew', 'rehearsal_crew'),
      await joinMember('FixtureGuest', null),
    ];

    for (const [role_id, member_id] of [
      [modRole.role_id, modMember.memberId],
      [raidCrewRole.role_id, modMember.memberId],
      [raidCrewRole.role_id, crewMember.memberId],
    ]) {
      await host.api(ownerToken, 'account', { op: 'assign_role', role_id, member_id });
    }

    const textSection = (await host.api(ownerToken, 'account', { op: 'create_section', name: 'Rehearsal Text' })).section_id;
    const voiceSection = (await host.api(ownerToken, 'account', { op: 'create_section', name: 'Rehearsal Voice' })).section_id;
    const opsLog = (await host.api(ownerToken, 'account', { op: 'create_channel', name: 'ops-log', kind: 'text', private: false, section_id: textSection })).channel_id;
    const raidVault = (await host.api(ownerToken, 'account', { op: 'create_channel', name: 'raid-vault', kind: 'text', private: true, section_id: textSection })).channel_id;
    const raidVoice = (await host.api(ownerToken, 'account', { op: 'create_channel', name: 'Raid Voice', kind: 'voice', private: true, section_id: voiceSection })).channel_id;

    await host.api(ownerToken, 'account', {
      op: 'set_channel_overrides',
      channel_id: raidVault,
      target_type: 'role',
      target_id: raidCrewRole.role_id,
      allow: ['view_channels', 'send_messages'],
      deny: [],
    });
    await host.api(ownerToken, 'account', {
      op: 'set_channel_overrides',
      channel_id: raidVoice,
      target_type: 'role',
      target_id: raidCrewRole.role_id,
      allow: ['view_channels', 'connect_voice', 'speak'],
      deny: [],
    });

    const publicPng = await host.uploadAndSend(ownerToken, 1, {
      clientId: 'rc16-public-png',
      body: 'RC18 baseline public message with inline chart',
      filename: 'baseline-chart.png',
      contentType: 'image/png',
      bytes: makeTestPng(32, 16),
      inline: true,
      width: 32,
      height: 16,
    });
    await host.api(crewMember.token, 'history', { op: 'toggle_reaction', channel_id: 1, message_id: publicPng.messageId, emoji: '🔥' });
    await host.api(ownerToken, 'history', { op: 'pin_message', channel_id: 1, message_id: publicPng.messageId, pinned: true });

    const privateBin = await host.uploadAndSend(crewMember.token, raidVault, {
      clientId: 'rc16-private-bin',
      body: 'RC18 baseline secret raid note',
      filename: 'raid-plan.bin',
      contentType: 'application/octet-stream',
      bytes: makeBinaryFixture(80 * 1024, 'rc16-raid-plan-payload'),
    });
    await host.api(crewMember.token, 'history', {
      op: 'edit_message',
      channel_id: raidVault,
      message_id: privateBin.messageId,
      body: 'RC18 baseline secret raid note (edited)',
    });

    const dmChannelId = (await host.api(ownerToken, 'account', { op: 'open_dm', member_id: crewMember.memberId })).channel_id;
    await host.api(ownerToken, 'history', {
      op: 'send_message',
      channel_id: dmChannelId,
      client_message_id: 'rc16-dm-1',
      body: 'RC18 baseline direct message',
    });

    await host.api(ownerToken, 'health', { op: 'save_checkpoint' });
    const baselineOverview = await host.api(ownerToken, 'health', { op: 'overview' });
    assert.equal(baselineOverview.recovery?.copy_kind, 'conditional', 'Expected conditional recovery copy after save_checkpoint');
    assert.match(baselineOverview.recovery?.copy_text || '', /--if-schema-newer-than/, 'Expected --if-schema-newer-than in recovery copy');

    const fixture = {
      pin,
      serverName: 'RC Rehearsal Server',
      schemaVersion: baselineOverview.schema_version,
      owner: { token: ownerToken, username: 'rehearsal_owner', password: ownerPassword, memberId: ownerWho.member_id },
      mod: modMember,
      crew: crewMember,
      guest: guestMember,
      roles: { raidCrew: raidCrewRole.role_id, archiveReaders: archiveReadersRole.role_id },
      channels: { general: 1, opsLog, raidVault, raidVoice, dmOwnerCrew: dmChannelId, postUpgradeChannel: null },
      messages: {
        publicBaseline: { messageId: publicPng.messageId, body: 'RC18 baseline public message with inline chart' },
        privateEdited: { messageId: privateBin.messageId, editedBody: 'RC18 baseline secret raid note (edited)' },
        dmBaseline: { body: 'RC18 baseline direct message' },
        postUpgrade: { body: 'Candidate post-upgrade message that rollback restore must remove' },
      },
      attachments: { publicPng, privateBin, postUpgradeBin: null },
    };

    const p1State = await assertPopulatedState(host, fixture, { expectPostUpgrade: false, phaseLabel: `${fromVer.windows} baseline` });
    const p1Browser = opts.skipBrowser
      ? { skipped: true }
      : await verifyBrowserUiAndVoice(host, fixture, {
          label: 'baseline',
          browser: opts.browser,
          profilesDir,
          activeBrowsers,
          skipVoice: opts.skipVoice,
          requireVoiceRtp: opts.requireVoiceRtp,
        });
    if (p1Browser.voiceBlocker) evidence.blockers.push({ phase: 'phase1-baseline', detail: p1Browser.voiceBlocker });

    evidence.phases.phase1Baseline = {
      passed: true,
      version: fromVer,
      schemaVersion: fixture.schemaVersion,
      pin,
      voiceApi: p1State.voiceApi,
      browser: p1Browser,
    };
    console.log(
      `PASS Phase 1: populated ${fromVer.windows} (build ${fromVer.build}, schema v${fixture.schemaVersion}), ` +
      `checkpoint saved, voice=${p1Browser.voiceRtpStatus || 'api-only'}`
    );

    // -------------------------------- Phase 2: Pin rollback tag & stopped backup
    dockerRun(['tag', rc16RunningImgId, opts.rollbackTag], { timeout: 15000 });
    rollbackTagCreated = true;
    const taggedImg = inspectLocalImage(opts.rollbackTag);
    assert.equal(taggedImg?.id, fromImg.id, 'Rollback tag did not pin the exact baseline image ID');

    host.stop();
    const archiveName = `noise-data-${fromVer.windows}.tgz`;
    const backup = host.createStoppedBackup(rc16ContainerId, archiveName);

    const checkFrom = host.serverRun(['restore', '/data/identity', `/backup/${archiveName}`, '--check'], {
      imageOverride: opts.rollbackTag,
      mountBackupRo: true,
    });
    const checkTo = host.serverRun(['restore', '/data/identity', `/backup/${archiveName}`, '--check'], {
      imageOverride: opts.to,
      mountBackupRo: true,
    });

    evidence.phases.phase2Backup = {
      passed: true,
      rollbackTag: opts.rollbackTag,
      rollbackImageId: taggedImg.id,
      archiveName,
      archiveBytes: backup.sizeBytes,
      archiveSha256: backup.sha256,
      checkFromOut: checkFrom.stdout,
      checkToOut: checkTo.stdout,
    };
    console.log(
      `PASS Phase 2: pinned ${opts.rollbackTag}, stopped server, created backup (${backup.sizeBytes} bytes, sha256 ${backup.sha256.slice(0, 12)}), ` +
      `verified --check on both baseline and candidate images`
    );

    // ----------------------------------------- Phase 3: Upgrade to candidate
    await fsp.writeFile(
      envPath,
      formatEnvFile({
        project: opts.project,
        image: opts.to,
        nativePort: ports.nativePort,
        rtcIp: ports.rtcIp,
        rtcPort: ports.rtcPort,
        webPort: ports.webPort,
        downloadsDir,
        envPath,
      }),
      'utf8'
    );
    host.verifyComposeConfig(opts.to, downloadsDir);
    host.up({ wait: true });
    await host.waitForHealthy();

    const candContainerId = host.serverContainerId();
    const candRunningImgId = host.containerImageId(candContainerId);
    assert.equal(candRunningImgId, toImg.id, `Expected upgraded container image ${toImg.id}, got ${candRunningImgId}`);

    const toVer = await host.readClientVersion();
    if (opts.expectTo) {
      assert.equal(toVer.windows, opts.expectTo, `Expected candidate version ${opts.expectTo}, got ${toVer.windows}`);
    }
    assert.ok(
      toVer.windows !== fromVer.windows || toVer.build !== fromVer.build,
      `Candidate /client/version.json (${JSON.stringify(toVer)}) matched baseline (${JSON.stringify(fromVer)})`
    );

    const candPin = host.serverRun(['fingerprint', '/data/identity'], { imageOverride: opts.to }).stdout.toLowerCase();
    assert.equal(candPin, fixture.pin, 'Server fingerprint changed after upgrade');

    const p3aState = await assertPopulatedState(host, fixture, { expectPostUpgrade: false, phaseLabel: `${toVer.windows} upgraded` });
    const schemaAfterUpgrade = p3aState.overview.schema_version;
    const p3Browser = opts.skipBrowser
      ? { skipped: true }
      : await verifyBrowserUiAndVoice(host, fixture, {
          label: 'upgraded',
          browser: opts.browser,
          profilesDir,
          activeBrowsers,
          skipVoice: opts.skipVoice,
          requireVoiceRtp: opts.requireVoiceRtp,
        });
    if (p3Browser.voiceBlocker) evidence.blockers.push({ phase: 'phase3-upgraded', detail: p3Browser.voiceBlocker });

    console.log(
      `PASS Phase 3a: upgraded to ${toVer.windows} (build ${toVer.build}, schema v${schemaAfterUpgrade}); ` +
      `verified login, roles, chat, attachments, voice=${p3Browser.voiceRtpStatus || 'api-only'}`
    );

    // Record post-upgrade mutations on candidate.
    await host.api(fixture.owner.token, 'account', { op: 'create_role', name: 'PostUpgradeTempRole', color: '#AA44CC' });
    fixture.channels.postUpgradeChannel = (await host.api(fixture.owner.token, 'account', {
      op: 'create_channel',
      name: 'post-upgrade-only',
      kind: 'text',
      private: false,
    })).channel_id;
    await host.api(fixture.owner.token, 'account', {
      op: 'unassign_role',
      role_id: fixture.roles.raidCrew,
      member_id: fixture.crew.memberId,
    });
    fixture.attachments.postUpgradeBin = await host.uploadAndSend(fixture.owner.token, 1, {
      clientId: 'candidate-post-upgrade-bin',
      body: fixture.messages.postUpgrade.body,
      filename: 'post-upgrade.bin',
      contentType: 'application/octet-stream',
      bytes: makeBinaryFixture(24 * 1024, 'candidate-post-upgrade-payload'),
    });
    await assertPopulatedState(host, fixture, { expectPostUpgrade: true, phaseLabel: `${toVer.windows} mutated` });

    evidence.phases.phase3Upgrade = {
      passed: true,
      version: toVer,
      schemaVersion: schemaAfterUpgrade,
      voiceApi: p3aState.voiceApi,
      browser: p3Browser,
      postUpgradeMutated: true,
    };
    console.log(`PASS Phase 3b: recorded & verified post-upgrade role/channel/chat/attachment mutations on ${toVer.windows}`);

    // ------------------------------ Phase 4: Online check, rollback & restore
    const onlineCheck = host.serverRun(['restore', '/data/identity', `/backup/${archiveName}`, '--check'], {
      imageOverride: opts.rollbackTag,
      mountBackupRo: true,
    });
    const liveRestore = host.serverRun(['restore', '/data/identity', `/backup/${archiveName}`], {
      imageOverride: opts.rollbackTag,
      mountBackupRo: true,
      allowFailure: true,
    });
    assert.notEqual(liveRestore.status, 0, 'Mutating restore MUST fail closed while server container is running');
    console.log('PASS Phase 4a: online restore --check succeeded and live-host restore failed closed');

    host.stop();
    const preRestoreBefore = host.listPreRestoreDirs();
    const cond = host.serverRun(
      ['restore', '/data/identity', `/backup/${archiveName}`, '--if-schema-newer-than', String(fixture.schemaVersion)],
      { imageOverride: opts.rollbackTag, mountBackupRo: true }
    );

    let setAsideDir;
    let conditionalPath;
    if (schemaAfterUpgrade <= fixture.schemaVersion) {
      conditionalPath = 'kept-data-same-schema';
      assert.match(cond.stdout, /keeping your data/, `Expected conditional rollback to keep data, got: ${cond.stdout}`);
      assert.deepEqual(host.listPreRestoreDirs(), preRestoreBefore, 'Conditional no-op created unexpected .pre-restore-* dir');

      // Verify starting rollback tag keeps post-upgrade data on baseline image.
      host.up({ wait: true, imageOverride: opts.rollbackTag });
      await host.waitForHealthy();
      assert.equal(host.containerImageId(host.serverContainerId()), fromImg.id, 'Conditional rollback did not run rollback image');
      const condVer = await host.readClientVersion();
      assert.equal(condVer.build, fromVer.build, 'Conditional rollback build mismatch');
      await assertPopulatedState(host, fixture, { expectPostUpgrade: true, phaseLabel: `${fromVer.windows} conditional rollback` });
      console.log(`PASS Phase 4b: conditional rollback (--if-schema-newer-than ${fixture.schemaVersion}) kept post-upgrade data on ${fromVer.windows}`);

      host.stop();
      const fullRestore = host.serverRun(['restore', '/data/identity', `/backup/${archiveName}`], {
        imageOverride: opts.rollbackTag,
        mountBackupRo: true,
      });
      setAsideDir = assertRestoreAndIdempotency(host, archiveName, preRestoreBefore, fullRestore);
      console.log(`PASS Phase 4c: full backup restore succeeded (${setAsideDir} preserved) and idempotent retry was a no-op`);
    } else {
      conditionalPath = 'restored-on-schema-bump';
      setAsideDir = assertRestoreAndIdempotency(host, archiveName, preRestoreBefore, cond);
      console.log(`PASS Phase 4b/c: conditional rollback restored backup on schema bump (${fixture.schemaVersion} -> ${schemaAfterUpgrade}, ${setAsideDir}) and idempotent retry was a no-op`);
    }

    // Reset env file back to baseline image (docs/playtest.md step 6) and start rollback tag.
    await fsp.writeFile(
      envPath,
      formatEnvFile({
        project: opts.project,
        image: opts.from,
        nativePort: ports.nativePort,
        rtcIp: ports.rtcIp,
        rtcPort: ports.rtcPort,
        webPort: ports.webPort,
        downloadsDir,
        envPath,
      }),
      'utf8'
    );
    host.up({ wait: true, imageOverride: opts.rollbackTag });
    await host.waitForHealthy();

    assert.equal(host.containerImageId(host.serverContainerId()), fromImg.id, 'Restored rollback did not run baseline image');
    const restoredVer = await host.readClientVersion();
    assert.equal(restoredVer.windows, fromVer.windows, 'Restored version mismatch');
    assert.equal(restoredVer.build, fromVer.build, 'Restored build digest mismatch');
    const restoredPin = host.serverRun(['fingerprint', '/data/identity'], { imageOverride: opts.rollbackTag }).stdout.toLowerCase();
    assert.equal(restoredPin, fixture.pin, 'Server fingerprint changed after rollback restore');

    const p4State = await assertPopulatedState(host, fixture, { expectPostUpgrade: false, phaseLabel: `${fromVer.windows} restored rollback` });
    const p4Browser = opts.skipBrowser
      ? { skipped: true }
      : await verifyBrowserUiAndVoice(host, fixture, {
          label: 'restored',
          browser: opts.browser,
          profilesDir,
          activeBrowsers,
          skipVoice: opts.skipVoice,
          requireVoiceRtp: opts.requireVoiceRtp,
        });
    if (p4Browser.voiceBlocker) evidence.blockers.push({ phase: 'phase4-restored', detail: p4Browser.voiceBlocker });

    evidence.phases.phase4RollbackRestore = {
      passed: true,
      onlineCheckOut: onlineCheck.stdout,
      liveRestoreExitCode: liveRestore.status,
      conditionalPath,
      conditionalOut: cond.stdout,
      setAsideDir,
      idempotentRetryVerified: true,
      restoredVersion: restoredVer,
      voiceApi: p4State.voiceApi,
      browser: p4Browser,
    };
    console.log(
      `PASS Phase 4d: restored ${restoredVer.windows} (build ${restoredVer.build}); ` +
      `verified login, roles, chat, attachments, voice=${p4Browser.voiceRtpStatus || 'api-only'}`
    );

    evidence.status = 'passed';
  } catch (err) {
    evidence.status = 'failed';
    evidence.error = String(err?.stack || err);
    throw err;
  } finally {
    await cleanup();
    const statfsAfter = await fsp.statfs(opts.workDir).catch(() => null);
    if (statfsAfter) evidence.diskFreeBytesAfter = Number(statfsAfter.bavail) * Number(statfsAfter.bsize);
    evidence.finishedAt = new Date().toISOString();

    if (opts.report) {
      await fsp.mkdir(path.dirname(opts.report), { recursive: true });
      await fsp.writeFile(opts.report, JSON.stringify(evidence, null, 2) + '\n', 'utf8');
      console.log(`Evidence report written to: ${opts.report}`);
    }
    if (evidence.cleanup && !opts.keepDocker) {
      const c = evidence.cleanup;
      const cleanOk =
        c.residualContainers.length === 0 &&
        c.residualVolumes.length === 0 &&
        c.residualNetworks.length === 0 &&
        !c.residualRollbackTag;
      console.log(
        `${cleanOk ? 'PASS' : 'WARN'} Phase 5: explicit cleanup complete ` +
        `(composeDown=${c.composeDown}, volumeRemoved=${c.volumeRemoved}, rollbackTagRemoved=${c.rollbackTagRemoved}, ` +
        `workspaceRemoved=${c.workspaceRemoved})`
      );
      if (!cleanOk) {
        console.error('Residual Docker resources detected:', JSON.stringify(c));
      }
    }
  }

  console.log(`ALL COMPOSE REHEARSAL CHECKS PASSED (${evidence.phases.phase1Baseline.version.windows} -> ${evidence.phases.phase3Upgrade.version.windows} -> ${evidence.phases.phase4RollbackRestore.restoredVersion.windows})`);
}

await main();
