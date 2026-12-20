// Populated RC16 -> RC17 upgrade, backup, conditional rollback, and full
// restore rehearsal on isolated disposable fixtures only.
//
// Does NOT touch real user data, Docker containers, system services, or fixed
// ports. Every file (host state, backup archive, logs, browser profiles) lives
// inside a unique os.tmpdir() directory and is removed on exit (unless --keep).
//
// Usage (from the repository root):
//   node scripts/browser/rc-recovery.mjs --from <rc16-noise-server> --to <rc17-noise-server> \
//     [--expect-from 2.0.0-rc.16] [--expect-to 2.0.0-rc.17] [--skip-voice] [--browser auto|chrome|edge] [--keep]
import assert from 'node:assert/strict';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import { once } from 'node:events';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import zlib from 'node:zlib';
import { launchBrowser } from './cdp.mjs';
import { pickFreeTcpPort, pickFreeUdpPort, pickLocalRtcIp } from '../test-browser-media.mjs';

const FIXTURE_PREFIX = 'noise-rc-recovery-';
const FIXTURE_NAME_RE = /^noise-rc-recovery-[A-Za-z0-9]{6}$/;
const BACKUP_EXCLUDES = [
  'host.lock', 'admin.port', 'launcher.lock', 'host.log',
  '.pre-restore-*', '.restore-*', '.health-probe*', 'client/.restore-write-probe-*',
];
const USAGE =
  'Usage: node scripts/browser/rc-recovery.mjs --from <rc16-noise-server> --to <rc17-noise-server> ' +
  '[--expect-from 2.0.0-rc.16] [--expect-to 2.0.0-rc.17] [--skip-voice] [--browser auto|chrome|edge] [--keep]';

const samePath = (a, b) => (process.platform === 'win32' ? a.toLowerCase() === b.toLowerCase() : a === b);
const sha256Hex = (buf) => createHash('sha256').update(buf).digest('hex');

function parseArgs(argv) {
  const opts = {
    from: null, to: null,
    expectFrom: '2.0.0-rc.16', expectTo: '2.0.0-rc.17',
    skipVoice: false, browser: 'auto', keep: false, help: false,
  };
  const positional = [];
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--from') opts.from = argv[++i];
    else if (a === '--to') opts.to = argv[++i];
    else if (a === '--expect-from') opts.expectFrom = argv[++i];
    else if (a === '--expect-to') opts.expectTo = argv[++i];
    else if (a === '--skip-voice') opts.skipVoice = true;
    else if (a === '--browser') opts.browser = argv[++i];
    else if (a === '--keep') opts.keep = true;
    else if (a === '--help' || a === '-h') opts.help = true;
    else if (a.startsWith('-')) throw Error(`Unknown option: ${a}\n${USAGE}`);
    else positional.push(a);
  }
  if (opts.help) return opts;
  if (!opts.from && positional[0]) opts.from = positional[0];
  if (!opts.to && positional[1]) opts.to = positional[1];
  if (!opts.from || !opts.to) throw Error(`Both --from and --to binaries are required.\n${USAGE}`);
  if (!opts.expectFrom || !opts.expectTo) throw Error(`--expect-from and --expect-to must be non-empty.\n${USAGE}`);
  if (opts.expectFrom === opts.expectTo) throw Error(`--expect-from and --expect-to must differ (both were ${opts.expectFrom}).`);
  opts.from = path.resolve(opts.from);
  opts.to = path.resolve(opts.to);
  if (!fs.existsSync(opts.from)) throw Error(`From binary not found: ${opts.from}`);
  if (!fs.existsSync(opts.to)) throw Error(`To binary not found: ${opts.to}`);
  if (samePath(opts.from, opts.to)) throw Error(`--from and --to must be different binaries (both resolved to ${opts.from}).`);
  const fromHash = sha256Hex(fs.readFileSync(opts.from));
  const toHash = sha256Hex(fs.readFileSync(opts.to));
  if (fromHash === toHash) throw Error(`--from and --to have identical SHA-256 (${fromHash}); pass distinct build binaries.`);
  return opts;
}

function verifiedFixtureRoot(dir) {
  if (!dir) return null;
  const base = path.basename(dir);
  if (!FIXTURE_NAME_RE.test(base)) return null;
  const tmpReal = fs.realpathSync.native(os.tmpdir());
  const st = fs.lstatSync(dir);
  if (st.isSymbolicLink() || !st.isDirectory()) return null;
  const real = fs.realpathSync.native(dir);
  if (!samePath(path.dirname(real), tmpReal) || !samePath(real, path.join(tmpReal, base))) return null;
  return real;
}

async function safeRemoveFixtureRoot(dir) {
  let real;
  try { real = verifiedFixtureRoot(dir); } catch { return; }
  if (!real) throw Error('Refusing to remove unverified directory: ' + dir);
  await fsp.rm(real, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
}

function cleanEnv(extra = {}) {
  const env = { ...process.env };
  for (const key of Object.keys(env)) if (key.startsWith('NOISE_')) delete env[key];
  return { ...env, ...extra };
}

function makeTestPng(width = 32, height = 16) {
  const raw = Buffer.alloc((width * 4 + 1) * height);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const i = y * (width * 4 + 1) + 1 + x * 4;
      raw[i] = (x * 8) & 0xff; raw[i + 1] = (y * 16) & 0xff; raw[i + 2] = 0x90; raw[i + 3] = 0xff;
    }
  }
  const chunk = (type, data) => {
    const len = Buffer.alloc(4); len.writeUInt32BE(data.length, 0);
    const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
    const crc = Buffer.alloc(4); crc.writeUInt32BE(zlib.crc32(body) >>> 0, 0);
    return Buffer.concat([len, body, crc]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0); ihdr.writeUInt32BE(height, 4); ihdr[8] = 8; ihdr[9] = 6;
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr), chunk('IDAT', zlib.deflateSync(raw)), chunk('IEND', Buffer.alloc(0)),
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

async function until(label, fn, timeoutMs = 20000, intervalMs = 100) {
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
  throw Error('Timed out waiting for ' + label + (lastError ? ': ' + lastError.message : ''));
}

function runCli(binary, args, env, { allowFailure = false, timeout = 30000 } = {}) {
  const res = spawnSync(binary, args, { env, windowsHide: true, encoding: 'utf8', timeout });
  if (res.error) {
    if (allowFailure) return { status: null, stdout: (res.stdout || '').trim(), stderr: String(res.error.message || res.error) };
    throw res.error;
  }
  if (!allowFailure && res.status !== 0) {
    throw Error(`${path.basename(binary)} ${args.join(' ')} exited ${res.status}\nstdout: ${res.stdout}\nstderr: ${res.stderr}`);
  }
  return { status: res.status, stdout: (res.stdout || '').trim(), stderr: (res.stderr || '').trim() };
}

const listPreRestoreDirs = (stateDir) =>
  fs.readdirSync(stateDir, { withFileTypes: true })
    .filter((e) => e.isDirectory() && e.name.startsWith('.pre-restore-'))
    .map((e) => e.name)
    .sort();

function resolveTarBinary() {
  if (process.platform === 'win32') {
    const sysTar = path.join(process.env.SystemRoot || 'C:\\Windows', 'System32', 'tar.exe');
    if (fs.existsSync(sysTar)) return sysTar;
  }
  return 'tar';
}

function createStoppedBackup(rootDir, stateName, archivePath) {
  // Use relative forward-slash paths with cwd=rootDir (plus System32 bsdtar on
  // Windows) so drive-letter colons (C:\...) are never passed to tar.
  const relArchive = path.relative(rootDir, archivePath).split(path.sep).join('/');
  assert.ok(!relArchive.startsWith('..') && !path.isAbsolute(relArchive), 'Archive must live inside fixture root');
  const excludeArgs = BACKUP_EXCLUDES.flatMap((entry) => ['--exclude', `${stateName}/${entry}`]);
  execFileSync(resolveTarBinary(), ['-czf', relArchive, ...excludeArgs, stateName], {
    cwd: rootDir, windowsHide: true, encoding: 'utf8',
  });
  const stat = fs.statSync(archivePath);
  assert.ok(stat.size > 0, 'Backup archive is empty');
  return stat.size;
}

function forceKillPid(pid) {
  if (!pid) return;
  try {
    if (process.platform === 'win32') {
      spawnSync('taskkill', ['/PID', String(pid), '/T', '/F'], { windowsHide: true, stdio: 'ignore' });
    } else {
      process.kill(pid, 'SIGKILL');
    }
  } catch {}
}

// --------------------------------------------------------------- host runner
class DisposableHost {
  constructor(state, logFile, httpPort, rtcAddr) {
    this.state = state;
    this.logFile = logFile;
    this.httpPort = httpPort;
    this.origin = `http://127.0.0.1:${httpPort}`;
    this.rtcAddr = rtcAddr;
    this.child = null;
    this.currentBinary = null;
    this.stopFailed = false;
  }

  async readClientVersion() {
    const resp = await fetch(this.origin + '/client/version.json', { signal: AbortSignal.timeout(5000) });
    assert.equal(resp.status, 200, `/client/version.json returned HTTP ${resp.status}`);
    const data = await resp.json();
    assert.equal(typeof data?.windows, 'string', `/client/version.json missing string "windows": ${JSON.stringify(data)}`);
    assert.ok(data.windows.length > 0, `/client/version.json returned empty "windows"`);
    assert.equal(typeof data?.build, 'string', `/client/version.json missing string "build": ${JSON.stringify(data)}`);
    assert.ok(data.build.length > 0, `/client/version.json returned empty "build"`);
    return data;
  }

  async start(binary, expectedWindowsVersion, { imageRef, expectedBuild = null } = {}) {
    assert.equal(this.child, null, 'Host process is already running');
    const env = cleanEnv({
      NOISE_WEB_HTTP_ADDR: `127.0.0.1:${this.httpPort}`,
      NOISE_WEB_ORIGINS: this.origin,
      NOISE_RTC_ADDR: this.rtcAddr,
      NOISE_VOICE_PREVIEW: '1',
      NOISE_STREAMING_V1: '1',
      NOISE_DEPLOYMENT: 'compose:server:../host.env',
      NOISE_IMAGE_REF: imageRef || `ghcr.io/jmpijll/noise:${expectedWindowsVersion}`,
    });
    const logFd = fs.openSync(this.logFile, 'a');
    try {
      this.child = spawn(binary, ['host', this.state, '127.0.0.1:0'], {
        env, windowsHide: true, stdio: ['ignore', logFd, logFd],
      });
    } finally {
      fs.closeSync(logFd);
    }
    this.currentBinary = binary;
    this.stopFailed = false;
    await once(this.child, 'spawn');
    await until('host /health 200', async () => {
      if (this.child.exitCode !== null) {
        throw Error(`Host exited early with code ${this.child.exitCode} (see ${this.logFile})`);
      }
      const r = await fetch(this.origin + '/health', { signal: AbortSignal.timeout(2000) });
      await r.arrayBuffer();
      return r.status === 200;
    }, 20000);

    const status = JSON.parse(runCli(binary, ['host-status', this.state], cleanEnv()).stdout);
    assert.equal(status.state, 'running', 'host-status did not report running');

    const version = await this.readClientVersion();
    assert.equal(
      version.windows,
      expectedWindowsVersion,
      `Unexpected /client/version.json windows version for ${binary}: expected ${expectedWindowsVersion}, got ${version.windows}`
    );
    if (expectedBuild !== null) {
      assert.equal(
        version.build,
        expectedBuild,
        `Unexpected /client/version.json build digest for ${binary}: expected ${expectedBuild}, got ${version.build}`
      );
    }
    return version;
  }

  // Strictly graceful stop used before backups/restores. Fails the rehearsal
  // if host-stop fails or the host does not exit cleanly (never silently kills).
  async stop() {
    if (!this.child) return;
    const child = this.child;
    const binary = this.currentBinary;
    assert.ok(binary, 'Missing binary reference for graceful host-stop');
    if (child.exitCode !== null || child.signalCode !== null) {
      this.child = null;
      this.currentBinary = null;
      throw Error(`Host already exited unexpectedly before stop (code=${child.exitCode}, signal=${child.signalCode})`);
    }
    const exited = once(child, 'exit');
    const res = runCli(binary, ['host-stop', this.state], cleanEnv(), { allowFailure: true, timeout: 25000 });
    if (res.status !== 0) {
      this.stopFailed = true;
      throw Error(`Graceful host-stop failed (exit ${res.status}): ${res.stderr || res.stdout}`);
    }
    const outcome = await Promise.race([
      exited.then(([code, signal]) => ({ done: true, code, signal })),
      sleep(10000).then(() => ({ done: false })),
    ]);
    if (!outcome.done) {
      this.stopFailed = true;
      throw Error('Graceful host-stop succeeded but host process did not exit within 10 s');
    }
    this.child = null;
    this.currentBinary = null;
    assert.equal(outcome.code, 0, `Host did not exit cleanly on host-stop (code=${outcome.code}, signal=${outcome.signal})`);
    const status = JSON.parse(runCli(binary, ['host-status', this.state], cleanEnv()).stdout);
    assert.equal(status.state, 'stopped', 'host-status did not report stopped after host-stop');
  }

  // Cleanup-only teardown for finally / signals so Windows releases file locks
  // before deleting the disposable fixture root even after an error or hung stop.
  async teardown() {
    if (!this.child) return;
    const child = this.child;
    const binary = this.currentBinary;
    const skipGraceful = this.stopFailed;
    this.child = null;
    this.currentBinary = null;
    this.stopFailed = false;
    if (child.exitCode !== null || child.signalCode !== null || !child.pid) return;
    const exited = once(child, 'exit').catch(() => {});
    if (!skipGraceful && binary && fs.existsSync(this.state)) {
      try { runCli(binary, ['host-stop', this.state], cleanEnv(), { allowFailure: true, timeout: 5000 }); } catch {}
      const clean = await Promise.race([exited.then(() => true), sleep(3000).then(() => false)]);
      if (clean) return;
    }
    try { child.kill(); } catch {}
    const killed = await Promise.race([exited.then(() => true), sleep(2000).then(() => false)]);
    if (!killed) {
      forceKillPid(child.pid);
      await Promise.race([exited, sleep(3000)]);
    }
  }

  async apiRaw(session, area, command) {
    const resp = await fetch(this.origin + '/api/v1/request', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ session, request: { area, command } }),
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
      op: 'start_upload', channel_id: channelId, client_upload_id: clientId,
      filename, content_type: contentType, size_bytes: bytes.length, inline,
      ...(width ? { width, height } : {}),
    });
    for (let offset = 0; offset < bytes.length; offset += 60000) {
      await this.api(session, 'history', {
        op: 'upload_chunk', channel_id: channelId, upload_id: started.upload_id,
        offset, data_b64: bytes.subarray(offset, offset + 60000).toString('base64'),
      });
    }
    const sent = await this.api(session, 'history', {
      op: 'send_message', channel_id: channelId, client_message_id: clientId,
      body, upload_ids: [started.upload_id],
    });
    const att = sent.message.attachments?.[0];
    assert.ok(att?.attachment_id, 'Expected committed attachment on message');
    return { messageId: sent.message.message_id, attachmentId: att.attachment_id, sha256: sha256Hex(bytes) };
  }

  async downloadAttachmentHttp(session, channelId, attachmentId) {
    const resp = await fetch(`${this.origin}/api/v1/attachments/${channelId}/${attachmentId}`, {
      headers: { Authorization: `Bearer ${session}` },
    });
    return { status: resp.status, sha256Header: resp.headers.get('x-noise-sha256'), bytes: Buffer.from(await resp.arrayBuffer()) };
  }

  async downloadAttachmentChunks(session, channelId, attachmentId) {
    const parts = [];
    for (let offset = 0; ; ) {
      const chunk = await this.api(session, 'history', {
        op: 'download_chunk', channel_id: channelId, attachment_id: attachmentId, offset,
      });
      parts.push(Buffer.from(chunk.data_b64, 'base64'));
      if (chunk.eof) return Buffer.concat(parts);
      assert.ok(chunk.next_offset > offset, 'download_chunk did not advance offset');
      offset = chunk.next_offset;
    }
  }
}

// --------------------------------------------------------------- browser check
const SYNTHETIC_MEDIA_STUB = `(() => {
  window.__rehearsal = { mics: [], peers: [], audio: [] };
  const NativePC = window.RTCPeerConnection;
  window.RTCPeerConnection = class extends NativePC {
    constructor(...args) { super(...args); window.__rehearsal.peers.push(this); }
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
    let packets = 0, energy = 0;
    for (const pc of window.__rehearsal.peers) {
      if (pc.connectionState !== 'connected') continue;
      for (const r of (await pc.getStats()).values()) {
        if (r.type === kind && r.kind === 'audio') {
          packets += (kind === 'outbound-rtp' ? r.packetsSent : r.packetsReceived) || 0;
          energy += r.totalAudioEnergy || 0;
        }
      }
    }
    return { packets, energy };
  };
})();`;

async function verifyBrowserUiAndVoice(host, fixture, { label, browser, profilesDir, activeBrowsers }) {
  const openAndSignIn = async (roleLabel, user) => {
    const page = await launchBrowser({ label: `rehearsal-${roleLabel}-${label}`, browser, disableGpu: true, profileRoot: profilesDir });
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

    const joinSel = `#voice-room-${fixture.channels.raidVoice} [data-action=join-voice]`;
    const clickJoin = async (page, optionSel, confirmSel) => {
      await until('Raid Voice join control', () => page.evaluate(`!!document.querySelector(${JSON.stringify(joinSel)}) && !document.querySelector(${JSON.stringify(joinSel)}).disabled`));
      await page.evaluate(`document.querySelector(${JSON.stringify(joinSel)}).click(); void 0`);
      await until('voice join sheet', () => page.evaluate(`!!document.querySelector(${JSON.stringify(optionSel)})`));
      await page.evaluate(`document.querySelector(${JSON.stringify(optionSel)}).click(); document.querySelector(${JSON.stringify(confirmSel)}).click(); void 0`);
    };

    await clickJoin(ownerPage, '.join-options > :first-child', '.join-actions button:last-child');
    await until('owner voice connected', () => ownerPage.evaluate("document.querySelector('.media-call')?.textContent.includes('Voice connected')"), 25000);
    await until('owner outbound audio RTP', async () => (await ownerPage.evaluate("window.__rehearsal.stats('outbound-rtp')")).packets > 10, 20000);

    await clickJoin(crewPage, '.join-options > :nth-child(2)', '[data-action=listen-only]');
    await until('crew inbound synthetic voice audio', async () => {
      const s = await crewPage.evaluate("window.__rehearsal.stats('inbound-rtp')");
      return s.packets >= 10 && s.energy > 0.0001;
    }, 25000);
  } finally {
    for (const p of [ownerPage, crewPage]) {
      if (!p) continue;
      await p.close().catch(() => {});
      activeBrowsers.delete(p);
    }
  }
}

// --------------------------------------------------------------- state checks
async function assertAttachmentIntact(host, httpSession, chunkSession, channelId, att, label) {
  const httpRes = await host.downloadAttachmentHttp(httpSession, channelId, att.attachmentId);
  assert.equal(httpRes.status, 200, `${label}: HTTP download failed`);
  assert.equal(httpRes.sha256Header, att.sha256, `${label}: header SHA-256 mismatch`);
  assert.equal(sha256Hex(httpRes.bytes), att.sha256, `${label}: HTTP body SHA-256 mismatch`);
  const chunkBytes = await host.downloadAttachmentChunks(chunkSession, channelId, att.attachmentId);
  assert.equal(sha256Hex(chunkBytes), att.sha256, `${label}: download_chunk SHA-256 mismatch`);
}

async function assertPopulatedState(host, fixture, { expectPostUpgrade, phaseLabel }) {
  // 1. Fresh owner password login, identity pin, existing sessions, owner-only health.
  const signedIn = await host.api(null, 'account', {
    op: 'sign_in', username: fixture.owner.username, password: fixture.owner.password,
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
    listIds(signedIn.token), listIds(fixture.crew.token), listIds(fixture.guest.token),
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
  assert.equal((await host.downloadAttachmentHttp(fixture.guest.token, fixture.channels.raidVault, fixture.attachments.privateBin.attachmentId)).status, 403, `${phaseLabel}: guest downloaded private attachment`);

  if (fixture.attachments.postUpgradeBin) {
    const postAtt = fixture.attachments.postUpgradeBin;
    const postHttp = await host.downloadAttachmentHttp(signedIn.token, fixture.channels.general, postAtt.attachmentId);
    assert.equal(postHttp.status, expectPostUpgrade ? 200 : 404, `${phaseLabel}: post-upgrade attachment status mismatch`);
    if (expectPostUpgrade) assert.equal(sha256Hex(postHttp.bytes), postAtt.sha256, `${phaseLabel}: post-upgrade attachment SHA-256 mismatch`);
  }
  return overview;
}

function assertRestoreAndIdempotency(binary, state, archivePath, preRestoreBefore, restoreRes) {
  assert.match(restoreRes.stdout, /Restored/, `Expected Restored message, got: ${restoreRes.stdout}`);
  const setAsides = listPreRestoreDirs(state);
  assert.equal(setAsides.length, preRestoreBefore.length + 1, 'Expected one new .pre-restore-* set-aside directory');
  const retry = runCli(binary, ['restore', state, archivePath], cleanEnv());
  assert.match(retry.stdout, /already restored/, `Expected idempotent retry message, got: ${retry.stdout}`);
  assert.deepEqual(listPreRestoreDirs(state), setAsides, 'Idempotent retry created an extra set-aside directory');
  return setAsides[setAsides.length - 1];
}

// ----------------------------------------------------------------------- main
async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) { console.log(USAGE); return; }

  const root = await fsp.mkdtemp(path.join(os.tmpdir(), FIXTURE_PREFIX));
  const state = path.join(root, 'state');
  const backupDir = path.join(root, 'backups');
  const profilesDir = path.join(root, 'profiles');
  const logFile = path.join(root, 'host.log');
  await fsp.mkdir(backupDir);
  await fsp.mkdir(profilesDir);

  const httpPort = await pickFreeTcpPort('127.0.0.1');
  const rtcIp = pickLocalRtcIp();
  const rtcPort = await pickFreeUdpPort(rtcIp);
  const host = new DisposableHost(state, logFile, httpPort, `${rtcIp}:${rtcPort}`);
  const activeBrowsers = new Set();

  let cleanupPromise = null;
  const cleanup = () => (cleanupPromise ??= (async () => {
    await Promise.all([...activeBrowsers].map((b) => b.close().catch(() => {})));
    activeBrowsers.clear();
    await host.teardown();
    if (!opts.keep) await safeRemoveFixtureRoot(root);
  })());
  for (const sig of ['SIGINT', 'SIGTERM', 'SIGBREAK', 'SIGHUP']) {
    process.on(sig, () => { cleanup().finally(() => process.exit(130)); });
  }

  console.log(`Rehearsal root (disposable): ${root}`);
  console.log(`From binary (${opts.expectFrom}): ${opts.from}`);
  console.log(`To binary   (${opts.expectTo}): ${opts.to}`);

  try {
    // --------------------------------------------------------- Phase 1: RC16
    runCli(opts.from, ['init', state], cleanEnv());
    const pin = runCli(opts.from, ['fingerprint', state], cleanEnv()).stdout.toLowerCase();
    assert.match(pin, /^[0-9a-f]{64}$/, 'Unexpected fingerprint output: ' + pin);
    const bootstrap = JSON.parse(runCli(opts.from, ['bootstrap', state], cleanEnv()).stdout);
    assert.ok(bootstrap.invite, 'bootstrap returned no invite');

    const fromVer = await host.start(opts.from, opts.expectFrom);

    const ownerToken = randomBytes(32).toString('base64url');
    const ownerPassword = 'Rehearsal-Owner-' + randomBytes(6).toString('hex');
    await host.api(null, 'account', { op: 'join', invite: bootstrap.invite, join_secret: ownerToken, display_name: 'FixtureOwner' });
    await host.api(ownerToken, 'account', { op: 'upgrade', username: 'rehearsal_owner', password: ownerPassword });
    const ownerWho = await host.api(ownerToken, 'account', { op: 'whoami' });
    await host.api(ownerToken, 'account', { op: 'set_server_profile', name: 'RC Rehearsal Server' });

    const modRole = (await host.api(ownerToken, 'account', { op: 'list_roles' })).roles.find((r) => r.builtin === 'moderator');
    assert.ok(modRole, 'Built-in Moderator role missing');
    const raidCrewRole = await host.api(ownerToken, 'account', {
      op: 'create_role', name: 'Raid Crew', color: '#3BA55D', permissions: ['view_channels', 'send_messages', 'connect_voice', 'speak'],
    });
    const archiveReadersRole = await host.api(ownerToken, 'account', { op: 'create_role', name: 'Archive Readers', color: '#E67E22' });

    const invite = (await host.api(ownerToken, 'account', {
      op: 'create_invite', expires_at: Math.floor(Date.now() / 1000) + 3600, max_uses: 5,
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
      op: 'set_channel_overrides', channel_id: raidVault, target_type: 'role', target_id: raidCrewRole.role_id,
      allow: ['view_channels', 'send_messages'], deny: [],
    });
    await host.api(ownerToken, 'account', {
      op: 'set_channel_overrides', channel_id: raidVoice, target_type: 'role', target_id: raidCrewRole.role_id,
      allow: ['view_channels', 'connect_voice', 'speak'], deny: [],
    });

    const publicPng = await host.uploadAndSend(ownerToken, 1, {
      clientId: 'rc16-public-png', body: 'RC16 baseline public message with inline chart',
      filename: 'baseline-chart.png', contentType: 'image/png', bytes: makeTestPng(32, 16), inline: true, width: 32, height: 16,
    });
    await host.api(crewMember.token, 'history', { op: 'toggle_reaction', channel_id: 1, message_id: publicPng.messageId, emoji: '🔥' });
    await host.api(ownerToken, 'history', { op: 'pin_message', channel_id: 1, message_id: publicPng.messageId, pinned: true });

    const privateBin = await host.uploadAndSend(crewMember.token, raidVault, {
      clientId: 'rc16-private-bin', body: 'RC16 baseline secret raid note',
      filename: 'raid-plan.bin', contentType: 'application/octet-stream', bytes: makeBinaryFixture(80 * 1024, 'rc16-raid-plan-payload'),
    });
    await host.api(crewMember.token, 'history', { op: 'edit_message', channel_id: raidVault, message_id: privateBin.messageId, body: 'RC16 baseline secret raid note (edited)' });

    const dmChannelId = (await host.api(ownerToken, 'account', { op: 'open_dm', member_id: crewMember.memberId })).channel_id;
    await host.api(ownerToken, 'history', { op: 'send_message', channel_id: dmChannelId, client_message_id: 'rc16-dm-1', body: 'RC16 baseline direct message' });

    await host.api(ownerToken, 'health', { op: 'save_checkpoint' });
    const baselineOverview = await host.api(ownerToken, 'health', { op: 'overview' });
    assert.equal(baselineOverview.recovery?.copy_kind, 'conditional', 'Expected conditional recovery copy after save_checkpoint');
    assert.match(baselineOverview.recovery?.copy_text || '', /--if-schema-newer-than/, 'Expected --if-schema-newer-than in recovery copy');

    const fixture = {
      pin, serverName: 'RC Rehearsal Server', schemaVersion: baselineOverview.schema_version,
      owner: { token: ownerToken, username: 'rehearsal_owner', password: ownerPassword, memberId: ownerWho.member_id },
      mod: modMember, crew: crewMember, guest: guestMember,
      roles: { raidCrew: raidCrewRole.role_id, archiveReaders: archiveReadersRole.role_id },
      channels: { general: 1, opsLog, raidVault, raidVoice, dmOwnerCrew: dmChannelId, postUpgradeChannel: null },
      messages: {
        publicBaseline: { messageId: publicPng.messageId, body: 'RC16 baseline public message with inline chart' },
        privateEdited: { messageId: privateBin.messageId, editedBody: 'RC16 baseline secret raid note (edited)' },
        dmBaseline: { body: 'RC16 baseline direct message' },
        postUpgrade: { body: 'RC17 post-upgrade message that rollback restore must remove' },
      },
      attachments: { publicPng, privateBin, postUpgradeBin: null },
    };

    await assertPopulatedState(host, fixture, { expectPostUpgrade: false, phaseLabel: `${fromVer.windows} baseline` });
    console.log(`PASS Phase 1: populated ${fromVer.windows} (build ${fromVer.build}, schema v${fixture.schemaVersion}) and saved health checkpoint`);

    // ------------------------------------------------- Phase 2: Stopped backup
    await host.stop();
    const archivePath = path.join(backupDir, `noise-data-${fromVer.windows}.tgz`);
    const archiveSize = createStoppedBackup(root, 'state', archivePath);
    runCli(opts.from, ['restore', state, archivePath, '--check'], cleanEnv());
    runCli(opts.to, ['restore', state, archivePath, '--check'], cleanEnv());
    console.log(`PASS Phase 2: graceful host-stop, stopped backup (${archiveSize} bytes), and --check on both binaries`);

    // ------------------------------------------------- Phase 3: Upgrade -> RC17
    const toVer = await host.start(opts.to, opts.expectTo);
    assert.notEqual(toVer.windows, fromVer.windows, 'Upgraded binary reported the same /client/version.json windows version');
    assert.equal(runCli(opts.to, ['fingerprint', state], cleanEnv()).stdout.toLowerCase(), fixture.pin);
    const upgradedOverview = await assertPopulatedState(host, fixture, { expectPostUpgrade: false, phaseLabel: `${toVer.windows} upgraded` });
    const schemaAfterUpgrade = upgradedOverview.schema_version;

    if (!opts.skipVoice) {
      await verifyBrowserUiAndVoice(host, fixture, { label: 'upgraded', browser: opts.browser, profilesDir, activeBrowsers });
    }
    console.log(
      `PASS Phase 3a: ${toVer.windows} (build ${toVer.build}, schema v${schemaAfterUpgrade}) verified login, roles, chat, attachments` +
      (opts.skipVoice ? ' (--skip-voice)' : ', UI, and live WebRTC voice')
    );

    await host.api(fixture.owner.token, 'account', { op: 'create_role', name: 'PostUpgradeTempRole', color: '#AA44CC' });
    fixture.channels.postUpgradeChannel = (await host.api(fixture.owner.token, 'account', {
      op: 'create_channel', name: 'post-upgrade-only', kind: 'text', private: false,
    })).channel_id;
    await host.api(fixture.owner.token, 'account', { op: 'unassign_role', role_id: fixture.roles.raidCrew, member_id: fixture.crew.memberId });
    fixture.attachments.postUpgradeBin = await host.uploadAndSend(fixture.owner.token, 1, {
      clientId: 'rc17-post-upgrade-bin', body: fixture.messages.postUpgrade.body,
      filename: 'post-upgrade.bin', contentType: 'application/octet-stream', bytes: makeBinaryFixture(24 * 1024, 'rc17-post-upgrade-payload'),
    });
    await assertPopulatedState(host, fixture, { expectPostUpgrade: true, phaseLabel: `${toVer.windows} mutated` });
    console.log(`PASS Phase 3b: recorded post-upgrade role, channel, message, and attachment mutations on ${toVer.windows}`);

    // ----------------------------------------- Phase 4: Rollback & restore
    runCli(opts.from, ['restore', state, archivePath, '--check'], cleanEnv());
    assert.notEqual(runCli(opts.from, ['restore', state, archivePath], cleanEnv(), { allowFailure: true }).status, 0, 'restore succeeded while host was running');
    console.log('PASS Phase 4a: online --check succeeded and live-host restore failed closed');

    await host.stop();

    const preRestoreBefore = listPreRestoreDirs(state);
    const cond = runCli(opts.from, ['restore', state, archivePath, '--if-schema-newer-than', String(fixture.schemaVersion)], cleanEnv());

    if (schemaAfterUpgrade <= fixture.schemaVersion) {
      assert.match(cond.stdout, /keeping your data/, `Expected conditional rollback to keep data, got: ${cond.stdout}`);
      assert.deepEqual(listPreRestoreDirs(state), preRestoreBefore, 'Conditional no-op restore created a set-aside directory');
      await host.start(opts.from, opts.expectFrom, { expectedBuild: fromVer.build });
      await assertPopulatedState(host, fixture, { expectPostUpgrade: true, phaseLabel: `${fromVer.windows} conditional rollback` });
      console.log(`PASS Phase 4b: conditional rollback (--if-schema-newer-than ${fixture.schemaVersion}) kept post-upgrade data on ${fromVer.windows}`);

      await host.stop();
      const setAside = assertRestoreAndIdempotency(opts.from, state, archivePath, preRestoreBefore, runCli(opts.from, ['restore', state, archivePath], cleanEnv()));
      console.log(`PASS Phase 4c: full backup restore succeeded (${setAside}) and idempotent retry was a no-op`);
    } else {
      const setAside = assertRestoreAndIdempotency(opts.from, state, archivePath, preRestoreBefore, cond);
      console.log(`PASS Phase 4b/c: conditional rollback restored backup on schema bump (${fixture.schemaVersion} -> ${schemaAfterUpgrade}, ${setAside}) and idempotent retry was a no-op`);
    }

    await host.start(opts.from, opts.expectFrom, { expectedBuild: fromVer.build });
    assert.equal(runCli(opts.from, ['fingerprint', state], cleanEnv()).stdout.toLowerCase(), fixture.pin);
    await assertPopulatedState(host, fixture, { expectPostUpgrade: false, phaseLabel: `${fromVer.windows} restored rollback` });
    if (!opts.skipVoice) {
      await verifyBrowserUiAndVoice(host, fixture, { label: 'restored', browser: opts.browser, profilesDir, activeBrowsers });
    }
    console.log(
      `PASS Phase 4d: restored ${fromVer.windows} (build ${fromVer.build}) verified login, roles, chat, attachments` +
      (opts.skipVoice ? ' (--skip-voice)' : ', UI, and live WebRTC voice')
    );

    console.log(`ALL REHEARSAL CHECKS PASSED (${fromVer.windows} -> ${toVer.windows} -> ${fromVer.windows})`);
  } finally {
    await cleanup();
    if (opts.keep) console.log(`Kept disposable fixture at: ${root}`);
  }
}

await main();
