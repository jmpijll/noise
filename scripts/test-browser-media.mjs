#!/usr/bin/env node
/**
 * Opt-in browser WebRTC media integration test for Noise.
 *
 * Modes:
 *   --self-test           Verify local Chromium/Edge, self-signed SPKI cert, loopback HTTPS,
 *                         synthetic mic + moving canvas, VP8/Opus unidirectional transceivers,
 *                         and decoded A/V advancement independent of the Noise gateway.
 *   (default / fresh)     Start a private isolated noise-server host (init + bootstrap + web-cert),
 *                         join two friends, test simultaneous bidirectional audio/video over
 *                         POST /api/v1/request (area:"rtc"), verify presence, verify close frees
 *                         peers/tracks, verify revoke frees peers/tracks, and clean up all state.
 *   --api-url <url>       Attach to an already-running local Noise HTTP(S) host using credentials
 *                         from env vars (NOISE_TEST_SESSION_A / NOISE_TEST_SESSION_B) or
 *                         --credentials-a / --credentials-b JSON files. Tokens are never logged.
 */
import crypto from 'node:crypto';
import dgram from 'node:dgram';
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { spawn, execFile, execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

import { launchBrowser, listInstalledBrowsers } from './browser/cdp.mjs';
import { generateLoopbackCert, spkiHashFromPem } from './browser/certs.mjs';
import { startHarnessServer, upstreamRequest } from './browser/server.mjs';
import { ContainerHost } from './browser/container.mjs';
import { checkCodecFallback } from './browser/codec-fallback.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');
const runFile = promisify(execFile);

export const LIVE_SHARE_SPEC = Object.freeze({
  width: 640,
  height: 360,
  fps: 30,
  kbps: 1500,
});

export function parsePositiveU32(raw, label) {
  const text = String(raw ?? '').trim();
  if (!/^\d+$/.test(text)) {
    throw new Error(`Invalid ${label}: expected positive integer kbps, got "${raw}"`);
  }
  const value = Number(text);
  if (!Number.isSafeInteger(value) || value < 1 || value > 0xffffffff) {
    throw new Error(`Invalid ${label}: value out of 1..4294967295 range, got "${raw}"`);
  }
  return value;
}

export function resolveVideoBudgetKbps(opts, env = process.env) {
  if (opts.videoBudgetKbps !== null && opts.videoBudgetKbps !== undefined) {
    return parsePositiveU32(opts.videoBudgetKbps, '--video-budget-kbps');
  }
  const raw = env?.NOISE_VIDEO_BUDGET_KBPS;
  if (raw === undefined || raw === null || String(raw).trim() === '') {
    return null;
  }
  return parsePositiveU32(raw, 'NOISE_VIDEO_BUDGET_KBPS');
}

export function computeExpectedSingleTrackEffectiveKbps(requestedKbps, budgetKbps, viewerCount) {
  if (budgetKbps === null || budgetKbps === undefined) {
    return requestedKbps;
  }
  if (viewerCount <= 0) {
    return 0;
  }
  return Math.min(requestedKbps, Math.floor(budgetKbps / viewerCount));
}

export function computeExpectedRenditionKbps(renditionKbps, sourceKbps, budgetKbps) {
  if (budgetKbps === null || budgetKbps === undefined) {
    return renditionKbps;
  }
  const half = Math.floor(budgetKbps / 2);
  if (sourceKbps !== null && sourceKbps !== undefined) {
    if (sourceKbps + renditionKbps <= budgetKbps) {
      return renditionKbps;
    }
    if (sourceKbps < half) {
      return Math.min(renditionKbps, budgetKbps - sourceKbps);
    }
  }
  return Math.min(renditionKbps, half);
}

export function computeLiveShareDurationSec(opts, { budgetTest = false } = {}) {
  const sampleMs = Number.isFinite(opts.sampleMs) && opts.sampleMs > 0 ? opts.sampleMs : 2500;
  let sec = Math.max(45, Math.ceil((sampleMs + 35000) / 1000));
  if (budgetTest) {
    sec += 45 + Math.ceil((2 * sampleMs) / 1000);
  }
  if (opts.gpuRendition) {
    sec += 60 + Math.ceil((2 * sampleMs) / 1000);
  }
  return Math.min(3600, Math.max(1, sec));
}

export function buildShareLiveArgs({
  memberFilePath,
  channel,
  track,
  width = LIVE_SHARE_SPEC.width,
  height = LIVE_SHARE_SPEC.height,
  fps = LIVE_SHARE_SPEC.fps,
  kbps = LIVE_SHARE_SPEC.kbps,
  durationSec,
}) {
  return [
    'share-live',
    memberFilePath,
    String(channel),
    String(track),
    String(width),
    String(height),
    String(fps),
    String(kbps),
    String(durationSec),
  ];
}

export function parseLiveEncoderLine(line) {
  const match = /(?:^|\s)live_encoder_kbps=(\S+)/.exec(line);
  if (!match) return null;
  const rawValue = match[1];
  if (!/^[1-9]\d*$/.test(rawValue)) {
    return { valid: false, rawValue, rawLine: line };
  }
  const kbps = Number(rawValue);
  if (!Number.isSafeInteger(kbps) || kbps <= 0 || kbps > 0xffffffff) {
    return { valid: false, rawValue, rawLine: line };
  }
  const reqMatch = /(?:^|\s)requested_kbps=([1-9]\d*)(?=\s|$)/.exec(line);
  const requestedKbps = reqMatch ? Number(reqMatch[1]) : null;
  return { valid: true, kbps, requestedKbps, rawLine: line };
}

export function createLiveEncoderLogTracker() {
  const events = [];
  const invalidEvents = [];
  let lineBuffer = '';

  const processLine = (rawLine) => {
    const line = rawLine.replace(/\r$/, '');
    if (!line) return;
    const parsed = parseLiveEncoderLine(line);
    if (!parsed) return;
    if (parsed.valid) {
      events.push({
        index: events.length,
        kbps: parsed.kbps,
        requestedKbps: parsed.requestedKbps,
        rawLine: parsed.rawLine,
        atMs: Date.now(),
      });
    } else {
      invalidEvents.push({
        rawValue: parsed.rawValue,
        rawLine: parsed.rawLine,
        atMs: Date.now(),
      });
    }
  };

  return {
    events,
    invalidEvents,
    pushStdout(chunk) {
      lineBuffer += typeof chunk === 'string' ? chunk : chunk.toString('utf8');
      const parts = lineBuffer.split('\n');
      lineBuffer = parts.pop() ?? '';
      for (const line of parts) {
        processLine(line);
      }
    },
    flush() {
      if (lineBuffer.length > 0) {
        const remaining = lineBuffer;
        lineBuffer = '';
        processLine(remaining);
      }
    },
    cursor() {
      return events.length;
    },
    eventsSince(fromCursor = 0) {
      return events.slice(fromCursor);
    },
    latestEvent(fromCursor = 0) {
      return events.length > fromCursor ? events[events.length - 1] : null;
    },
    matchSince(fromCursor, expectedKbps, expectedRequestedKbps = null) {
      const recent = events.slice(fromCursor);
      const latest = recent.length > 0 ? recent[recent.length - 1] : null;
      const requestedOk =
        expectedRequestedKbps === null ||
        latest?.requestedKbps === null ||
        latest?.requestedKbps === expectedRequestedKbps;
      const matched =
        invalidEvents.length === 0 &&
        Boolean(latest) &&
        latest.kbps === expectedKbps &&
        requestedOk;
      return {
        matched,
        latest,
        recentKbps: recent.map((e) => e.kbps),
        allKbps: events.map((e) => e.kbps),
        invalidCount: invalidEvents.length,
        invalidEvents: invalidEvents.slice(-3),
        fromCursor,
      };
    },
  };
}

export function validateOptions(opts, env = process.env) {
  if (opts.threeShares && (opts.apiUrl || opts.selfTest || opts.gpuRendition || opts.liveNativeShare || opts.containerImage || opts.headed)) {
    throw new Error('--three-shares requires a fresh local Windows host and headless viewers');
  }
  if (opts.codecFallback && (opts.apiUrl || opts.selfTest || opts.gpuRendition)) {
    throw new Error('--codec-fallback requires a private forwarding-only host');
  }
  if (opts.nativeWatch && (opts.apiUrl || opts.selfTest)) {
    throw new Error('--native-watch requires the private test host and its memberships');
  }
  if (opts.liveNativeShare && opts.av1Ivf) {
    throw new Error(
      '--live-native-share cannot be combined with --av1-ivf (share-live encodes synthetic NV12 frames directly via NVENC).'
    );
  }
  if (opts.selfTest) {
    return { effectiveVideoBudgetKbps: opts.videoBudgetKbps };
  }
  const effectiveVideoBudgetKbps = resolveVideoBudgetKbps(opts, env);
  if (opts.liveNativeShare && effectiveVideoBudgetKbps !== null) {
    const expectedSingle = computeExpectedSingleTrackEffectiveKbps(
      LIVE_SHARE_SPEC.kbps,
      effectiveVideoBudgetKbps,
      1
    );
    const expectedCapped = computeExpectedSingleTrackEffectiveKbps(
      LIVE_SHARE_SPEC.kbps,
      effectiveVideoBudgetKbps,
      2
    );
    if (expectedCapped <= 0 || expectedCapped >= expectedSingle) {
      throw new Error(
        `--live-native-share with video budget requires NOISE_VIDEO_BUDGET_KBPS / --video-budget-kbps in 2..${LIVE_SHARE_SPEC.kbps * 2 - 1} so a second viewer caps the ${LIVE_SHARE_SPEC.kbps} kbps source to a strictly lower positive rate (got ${effectiveVideoBudgetKbps}; recommended: 2000).`
      );
    }
  }
  return { effectiveVideoBudgetKbps };
}

export function parseArgs(argv) {
  const opts = {
    selfTest: false,
    browser: 'auto',
    headed: false,
    serverBin: null,
    containerImage: null,
    codecProbeBin: null,
    ffmpegBin: null,
    apiUrl: null,
    tlsCert: null,
    credentialsA: null,
    credentialsB: null,
    channel: 2,
    sampleMs: 2500,
    closeTimeoutMs: 12000,
    rtcIp: null,
    revokeMode: null,
    nativeAv1: false,
    liveNativeShare: false,
    codecFallback: false,
    nativeWatch: null,
    gpuRendition: false,
    av1Track: 21,
    av1Ivf: null,
    videoBudgetKbps: null,
    disableMdnsObfuscation: true,
    json: false,
    help: false,
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`Missing value for ${arg}`);
      return argv[++i];
    };
    switch (arg) {
      case '--help':
      case '-h':
        opts.help = true;
        break;
      case '--self-test':
        opts.selfTest = true;
        break;
      case '--codec-fallback':
        opts.codecFallback = true;
        break;
      case '--native-watch':
        opts.nativeWatch = next();
        break;
      case '--browser':
        opts.browser = next();
        break;
      case '--headed':
        opts.headed = true;
        break;
      case '--server-bin':
        opts.serverBin = next();
        break;
      case '--container-image':
        opts.containerImage = next();
        break;
      case '--codec-probe-bin':
        opts.codecProbeBin = next();
        break;
      case '--ffmpeg-bin':
        opts.ffmpegBin = next();
        break;
      case '--api-url':
        opts.apiUrl = next();
        break;
      case '--tls-cert':
        opts.tlsCert = next();
        break;
      case '--credentials-a':
        opts.credentialsA = next();
        break;
      case '--credentials-b':
        opts.credentialsB = next();
        break;
      case '--channel':
        opts.channel = Number(next());
        break;
      case '--sample-ms':
        opts.sampleMs = Number(next());
        break;
      case '--close-timeout-ms':
        opts.closeTimeoutMs = Number(next());
        break;
      case '--rtc-ip':
        opts.rtcIp = next();
        break;
      case '--revoke-mode':
        opts.revokeMode = next();
        break;
      case '--three-shares':
        opts.threeShares = true;
        break;
      case '--native-av1':
        opts.nativeAv1 = true;
        break;
      case '--live-native-share':
        opts.liveNativeShare = true;
        opts.nativeAv1 = true;
        break;
      case '--gpu-rendition':
        opts.gpuRendition = true;
        opts.nativeAv1 = true;
        break;
      case '--av1-track':
        opts.av1Track = Number(next());
        break;
      case '--av1-ivf':
        opts.av1Ivf = next();
        break;
      case '--video-budget-kbps':
        opts.videoBudgetKbps = parsePositiveU32(next(), '--video-budget-kbps');
        break;
      case '--keep-mdns':
        opts.disableMdnsObfuscation = false;
        break;
      case '--json':
        opts.json = true;
        break;
      default:
        throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

function printHelp() {
  console.log(`Usage: node scripts/test-browser-media.mjs [options]

Options:
  --self-test                  Run gateway-independent browser/cert/media harness verification
  --browser <name|path>        auto | edge | chrome | mixed | both | <path-to-exe> (default: auto)
  --headed                     Launch visible browser windows instead of --headless=new
  --server-bin <path>          Path to noise-server binary (auto-detects newest target/* build)
  --container-image <image>    Run the private host in this Docker image and test its published ports
  --codec-probe-bin <path>     Path to noise-codec-probe binary (for --native-av1 / --live-native-share / --gpu-rendition)
  --ffmpeg-bin <path>          Absolute path to ffmpeg executable (auto-detected from PATH)
  --api-url <url>              Attach to an existing local Noise HTTP(S) host instead of fresh state
  --tls-cert <pem>             PEM certificate to trust for --api-url https://...
  --credentials-a <json-file>  JSON file with {"session":"..."} for Friend A (or env NOISE_TEST_SESSION_A)
  --credentials-b <json-file>  JSON file with {"session":"..."} for Friend B (or env NOISE_TEST_SESSION_B)
  --channel <id>               Voice channel ID (default: 2)
  --rtc-ip <ip>                Concrete local IPv4 for NOISE_RTC_ADDR / NOISE_RTC_PUBLIC_ADDR (auto-detected)
  --sample-ms <ms>             Media sampling window in milliseconds (default: 2500)
  --close-timeout-ms <ms>      Max wait for close/revoke peer cleanup (default: 12000)
  --revoke-mode <mode>         kick_member | sign_out | skip
  --three-shares               Windows only. Three generated WGC/NVENC publishers and six simultaneous AV1 watches
  --native-av1                 Optional: also test native-to-browser AV1 via noise-codec-probe share + FFmpeg IVF
  --live-native-share          Optional: implies --native-av1; publishes live 640x360@30 1500 kbps AV1 via noise-codec-probe share-live (Windows NVENC) instead of IVF
  --gpu-rendition              Optional: implies --native-av1; enables NOISE_RENDITION_FFMPEG and tests GPU 320x180@15fps rendition alongside 640x360@30fps source
  --av1-track <u8>             Track ID for --native-av1 / --live-native-share / --gpu-rendition diagnostic (default: 21)
  --av1-ivf <path>             Optional pre-built AV1 .ivf input for --native-av1 (else FFmpeg synthetic; incompatible with --live-native-share)
  --video-budget-kbps <u32>    Optional: sets NOISE_VIDEO_BUDGET_KBPS on the private host (else inherits env NOISE_VIDEO_BUDGET_KBPS); with --live-native-share, tests 2-viewer cap, live_encoder_kbps reconfig & restoration
  --keep-mdns                  Do not pass --disable-features=WebRtcHideLocalIpsWithMdns
  --json                       Print full structured JSON report to stdout
  --codec-fallback             Verify an incompatible receive-only offer during an active voice and video call
  --native-watch <client>      Watch both browsers' VP8 tracks with the signed-in Windows client
  -h, --help                   Show this help`);
}

function resolveTargetBin(baseName, explicitPath) {
  if (explicitPath) {
    const resolved = path.resolve(explicitPath);
    if (!fs.existsSync(resolved)) {
      throw new Error(`${baseName} binary not found at ${resolved}`);
    }
    return resolved;
  }
  const ext = process.platform === 'win32' ? '.exe' : '';
  const candidates = [
    path.join(REPO_ROOT, 'target', 'debug', `${baseName}${ext}`),
    path.join(REPO_ROOT, 'target', 'release', `${baseName}${ext}`),
  ].filter((p) => fs.existsSync(p));
  if (candidates.length === 0) return null;
  candidates.sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs);
  return candidates[0];
}

function resolveNoiseServerBin(explicitPath) {
  return resolveTargetBin('noise-server', explicitPath);
}

function resolveCodecProbeBin(explicitPath) {
  return resolveTargetBin('noise-codec-probe', explicitPath);
}

/**
 * Copy a built executable into the test's isolated temp dir before executing it
 * so Windows does not hold an image lock on target/debug or target/release during
 * concurrent cargo build/test runs.
 */
function stageExecutable(srcPath, workDir) {
  if (!srcPath) return null;
  const binDir = path.join(workDir, 'bin');
  fs.mkdirSync(binDir, { recursive: true });
  const dstPath = path.join(binDir, path.basename(srcPath));
  fs.copyFileSync(srcPath, dstPath);
  return dstPath;
}

function resolveFfmpegBin(explicitPath) {
  if (explicitPath) {
    const resolved = path.resolve(explicitPath);
    if (!fs.existsSync(resolved) || !fs.statSync(resolved).isFile()) {
      throw new Error(`ffmpeg executable not found at ${resolved}`);
    }
    return resolved;
  }
  const locator = process.platform === 'win32' ? 'where.exe' : 'which';
  try {
    const out = execFileSync(locator, ['ffmpeg'], {
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
    })
      .toString('utf8')
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter(Boolean);
    for (const candidate of out) {
      if (path.isAbsolute(candidate) && fs.existsSync(candidate) && fs.statSync(candidate).isFile()) {
        return candidate;
      }
    }
  } catch {
    // Not in PATH
  }
  return null;
}

async function generateSyntheticAv1Ivf(
  outPath,
  { ffmpegBin = 'ffmpeg', width = 320, height = 240, fps = 15, durationSec = 10 } = {}
) {
  const encoders = [
    {
      name: 'libsvtav1',
      args: [
        '-c:v',
        'libsvtav1',
        '-preset',
        '10',
        '-crf',
        '35',
        '-g',
        String(fps),
        '-svtav1-params',
        'pred-struct=1:color-primaries=1:transfer-characteristics=1:matrix-coefficients=1',
      ],
    },
    {
      name: 'libaom-av1',
      args: ['-c:v', 'libaom-av1', '-cpu-used', '8', '-usage', 'realtime', '-lag-in-frames', '0', '-g', String(fps)],
    },
    {
      name: 'av1_nvenc',
      args: ['-c:v', 'av1_nvenc', '-preset', 'p1', '-bf', '0', '-zerolatency', '1', '-g', String(fps)],
    },
    { name: 'av1_qsv', args: ['-c:v', 'av1_qsv', '-g', String(fps)] },
    { name: 'av1_amf', args: ['-c:v', 'av1_amf', '-g', String(fps)] },
  ];
  const errors = [];
  for (const enc of encoders) {
    try {
      await runFile(
        ffmpegBin,
        [
          '-y',
          '-hide_banner',
          '-loglevel',
          'error',
          '-f',
          'lavfi',
          '-i',
          `testsrc2=size=${width}x${height}:rate=${fps}:duration=${durationSec}`,
          '-pix_fmt',
          'yuv420p',
          '-color_trc',
          'bt709',
          '-color_primaries',
          'bt709',
          '-colorspace',
          'bt709',
          ...enc.args,
          '-bsf:v',
          'av1_metadata=color_primaries=1:transfer_characteristics=1:matrix_coefficients=1',
          '-f',
          'ivf',
          outPath,
        ],
        { windowsHide: true, timeout: 60000 }
      );
      const stat = fs.statSync(outPath);
      if (stat.size > 32) {
        return { encoder: enc.name, bytes: stat.size, width, height, fps, durationSec, color: 'bt709' };
      }
    } catch (err) {
      const stderr = err.stderr ? err.stderr.toString('utf8').trim() : err.message;
      errors.push(`${enc.name}: ${stderr.slice(0, 120)}`);
    }
  }
  throw new Error(`Failed to generate synthetic AV1 IVF via ffmpeg (${errors.join('; ')})`);
}

function waitForChildExit(proc, timeoutMs = 4000) {
  const hasExited = (p) => !p || p.exitCode !== null || p.signalCode !== null;
  if (hasExited(proc)) return Promise.resolve(true);
  return new Promise((resolve) => {
    let done = false;
    const finish = (exited) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      proc.off('exit', onExit);
      resolve(exited);
    };
    const onExit = () => finish(true);
    const timer = setTimeout(() => finish(hasExited(proc)), timeoutMs);
    proc.once('exit', onExit);
  });
}

async function stopChildProcess(proc) {
  const hasExited = (p) => !p || p.exitCode !== null || p.signalCode !== null;
  if (hasExited(proc)) return true;
  try {
    proc.kill('SIGTERM');
  } catch {
    // ignore
  }
  await new Promise((resolve) => {
    let done = false;
    const finish = () => {
      if (!done) {
        done = true;
        resolve();
      }
    };
    proc.once('exit', finish);
    setTimeout(() => {
      if (!done && !hasExited(proc)) {
        try {
          if (process.platform === 'win32') {
            execFileSync('taskkill', ['/PID', String(proc.pid), '/T', '/F'], {
              stdio: 'ignore',
              windowsHide: true,
            });
          } else {
            proc.kill('SIGKILL');
          }
        } catch {
          // ignore
        }
      }
      setTimeout(finish, 300);
    }, 2500);
  });
  return hasExited(proc);
}

export function pickFreeTcpPort(host = '127.0.0.1') {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.once('error', reject);
    srv.listen(0, host, () => {
      const { port } = srv.address();
      srv.close(() => resolve(port));
    });
  });
}

export function pickLocalRtcIp(preferred = null) {
  if (preferred) return preferred;
  // Chromium's ICE engine excludes 127.0.0.1 when non-loopback interfaces exist,
  // and on Windows a UDP socket bound to a non-loopback IP cannot send to 127.0.0.1.
  // Pick a concrete local non-loopback IPv4 interface so browser host candidates can
  // reach NOISE_RTC_ADDR / NOISE_RTC_PUBLIC_ADDR locally without STUN.
  const ifaces = os.networkInterfaces();
  const candidates = [];
  for (const [name, addrs] of Object.entries(ifaces)) {
    for (const info of addrs || []) {
      if (info.family === 'IPv4' && !info.internal && !info.address.startsWith('169.254.')) {
        candidates.push({ name, address: info.address });
      }
    }
  }
  if (candidates.length === 0) return '127.0.0.1';
  // Prefer non-virtual LAN/Wi-Fi/Ethernet interfaces over Hyper-V/WSL vEthernet if multiple exist
  const preferredIface = candidates.find(
    (c) => !/vethernet|wsl|docker|virtual|vmware|vbox/i.test(c.name)
  );
  return (preferredIface || candidates[0]).address;
}

export function pickFreeUdpPort(host = '127.0.0.1') {
  return new Promise((resolve, reject) => {
    const sock = dgram.createSocket('udp4');
    sock.once('error', reject);
    sock.bind(0, host, () => {
      const { port } = sock.address();
      sock.close(() => resolve(port));
    });
  });
}

function randomSecret() {
  return crypto.randomBytes(32).toString('base64url');
}

function loadSessionCredential(filePath, envName) {
  if (filePath) {
    const raw = JSON.parse(fs.readFileSync(filePath, 'utf8'));
    const token = raw.session || raw.token || raw.join_secret;
    if (typeof token !== 'string' || token.length < 16) {
      throw new Error(`Credential file ${filePath} missing valid session/token field`);
    }
    return token;
  }
  const envVal = process.env[envName];
  if (envVal && envVal.trim().length >= 16) {
    return envVal.trim();
  }
  return null;
}

async function waitForHealth(baseUrl, caPem, timeoutMs = 10000) {
  const deadline = Date.now() + timeoutMs;
  let lastErr = null;
  while (Date.now() < deadline) {
    try {
      const res = await upstreamRequest({
        baseUrl,
        method: 'GET',
        reqPath: '/health',
        ca: caPem,
        rejectUnauthorized: true,
        timeoutMs: 2000,
      });
      if (res.status === 200) {
        const parsed = JSON.parse(res.body.toString('utf8'));
        if (parsed.ok === true) return true;
      }
      lastErr = `HTTP ${res.status}`;
    } catch (err) {
      lastErr = err.message;
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`Timed out waiting for Noise /health at ${baseUrl}: ${lastErr}`);
}

async function noiseApiCall({ baseUrl, caPem, session, request }) {
  const res = await upstreamRequest({
    baseUrl,
    method: 'POST',
    reqPath: '/api/v1/request',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ session, request }),
    ca: caPem,
    rejectUnauthorized: true,
  });
  let json = null;
  try {
    json = JSON.parse(res.body.toString('utf8'));
  } catch {
    throw new Error(`Non-JSON response from Noise API (HTTP ${res.status})`);
  }
  return { httpStatus: res.status, ...json };
}

async function waitForCondition(fn, { timeoutMs = 10000, intervalMs = 200, label = 'condition' }) {
  const start = Date.now();
  const deadline = start + timeoutMs;
  let lastVal = null;
  while (Date.now() < deadline) {
    lastVal = await fn();
    if (lastVal && (lastVal.matched || lastVal.failed || lastVal.exitedEarly)) {
      return { ...lastVal, elapsedMs: Date.now() - start };
    }
    await new Promise((r) => setTimeout(r, intervalMs));
  }
  return { ...(lastVal || {}), matched: false, elapsedMs: Date.now() - start, label };
}

function createRecorder(silent = false) {
  const steps = [];
  return {
    steps,
    record(name, passed, details = {}) {
      steps.push({ name, passed: Boolean(passed), details });
      if (!silent) {
        const tag = passed ? 'PASS' : 'FAIL';
        const summary = Object.entries(details)
          .map(([k, v]) => `${k}=${typeof v === 'object' ? JSON.stringify(v) : v}`)
          .join(' ');
        console.log(`[${tag}] ${name}${summary ? ' — ' + summary : ''}`);
      }
      return Boolean(passed);
    },
    allPassed() {
      return steps.length > 0 && steps.every((s) => s.passed);
    },
  };
}

// Each fixture watches one track per kind. Edge can expose multiple RTP
// records on the same MID, including an unused one with no codec. Inspect
// the most active record even for stop checks, so idle entries cannot pass.
function activeInbound(sample, kind) {
  const count = kind === 'video' ? 'framesDecodedDelta' : 'packetsReceivedDelta';
  return sample.inbound.filter(r => r.kind === kind)
    .sort((a, b) => b[count] - a[count] || b.bytesReceivedDelta - a.bytesReceivedDelta)[0];
}

function evaluateMediaSample(label, sample, { expectColorBias = null } = {}) {
  const inVideo = activeInbound(sample, 'video');
  const inAudio = activeInbound(sample, 'audio');
  const outVideo = sample.outbound.find((r) => r.kind === 'video');
  const outAudio = sample.outbound.find((r) => r.kind === 'audio');
  const vidPx = sample.videoAnalysis[0] || null;
  const audLvl = sample.audioAnalysis[0] || null;

  const checks = [];

  checks.push({
    name: `${label}: peer connected`,
    passed: sample.connectionState === 'connected',
    details: {
      connectionState: sample.connectionState,
      iceConnectionState: sample.iceConnectionState,
      dtlsState: sample.transports[0]?.dtlsState || null,
    },
  });

  checks.push({
    name: `${label}: outbound audio/video sending`,
    passed:
      Boolean(outVideo) &&
      outVideo.packetsSentDelta > 0 &&
      outVideo.bytesSentDelta > 0 &&
      outVideo.framesEncodedDelta > 0 &&
      Boolean(outAudio) &&
      outAudio.packetsSentDelta > 0 &&
      outAudio.bytesSentDelta > 0,
    details: {
      outVideoCodec: outVideo?.codecMimeType || null,
      outVideoFrames: outVideo?.framesEncodedDelta || 0,
      outVideoBytes: outVideo?.bytesSentDelta || 0,
      outAudioCodec: outAudio?.codecMimeType || null,
      outAudioPkts: outAudio?.packetsSentDelta || 0,
    },
  });

  const videoCodecOk =
    Boolean(inVideo?.codecMimeType) && inVideo.codecMimeType.toLowerCase() === 'video/vp8';
  const audioCodecOk =
    Boolean(inAudio?.codecMimeType) && inAudio.codecMimeType.toLowerCase() === 'audio/opus';
  checks.push({
    name: `${label}: negotiated codecs (VP8 + Opus)`,
    passed: videoCodecOk && audioCodecOk,
    details: {
      inboundVideoCodec: inVideo?.codecMimeType || null,
      inboundAudioCodec: inAudio?.codecMimeType || null,
    },
  });

  const videoDecodedOk =
    Boolean(inVideo) &&
    inVideo.framesDecodedDelta >= 5 &&
    inVideo.bytesReceivedDelta > 0 &&
    inVideo.frameWidth >= 160 &&
    inVideo.frameHeight >= 120 &&
    Boolean(vidPx) &&
    vidPx.capturedBoth &&
    vidPx.lumaVariance >= 40 &&
    vidPx.meanAbsDiff >= 4.0 &&
    vidPx.changedPixelRatio >= 0.04;

  checks.push({
    name: `${label}: decoded video really advances (stats + pixels)`,
    passed: videoDecodedOk,
    details: {
      framesDecodedDelta: inVideo?.framesDecodedDelta || 0,
      rvfcDelta: vidPx?.rvfcCountDelta || 0,
      size: `${inVideo?.frameWidth || 0}x${inVideo?.frameHeight || 0}`,
      lumaVariance: vidPx?.lumaVariance || 0,
      meanAbsDiff: vidPx?.meanAbsDiff || 0,
      changedPixelRatio: vidPx?.changedPixelRatio || 0,
      avgRgb: vidPx?.avgRgb || null,
    },
  });

  if (expectColorBias && vidPx?.avgRgb) {
    const { r, b } = vidPx.avgRgb;
    const colorOk = expectColorBias === 'warm' ? r > b + 15 : b > r + 15;
    checks.push({
      name: `${label}: remote video matches peer palette (${expectColorBias})`,
      passed: colorOk,
      details: { avgRgb: vidPx.avgRgb, expected: expectColorBias },
    });
  }

  const audioStatsAdvancing =
    Boolean(inAudio) &&
    inAudio.packetsReceivedDelta >= 15 &&
    inAudio.bytesReceivedDelta > 0 &&
    inAudio.totalSamplesReceivedDelta > 0;
  const audioEnergyDetected =
    (inAudio?.totalAudioEnergyDelta || 0) > 0.0001 || (audLvl?.maxRms || 0) >= 0.01;

  checks.push({
    name: `${label}: decoded audio really advances (stats + energy)`,
    passed: audioStatsAdvancing && audioEnergyDetected,
    details: {
      packetsDelta: inAudio?.packetsReceivedDelta || 0,
      bytesDelta: inAudio?.bytesReceivedDelta || 0,
      samplesDelta: inAudio?.totalSamplesReceivedDelta || 0,
      audioEnergyDelta: inAudio?.totalAudioEnergyDelta || 0,
      analyserMaxRms: audLvl?.maxRms || 0,
      analyserMaxPeak: audLvl?.maxPeak || 0,
      nonZeroPolls: `${audLvl?.nonZeroPolls || 0}/${audLvl?.polls || 0}`,
    },
  });

  return checks;
}

function checkAdvancingAv1Sample(sample, { expectedWidth = null, expectedHeight = null } = {}) {
  const vid = activeInbound(sample, 'video') || null;
  const px = sample.videoAnalysis[0] || null;
  const codecOk = Boolean(vid?.codecMimeType) && vid.codecMimeType.toLowerCase() === 'video/av1';
  const dimsOk =
    expectedWidth !== null && expectedHeight !== null
      ? vid?.frameWidth === expectedWidth &&
        vid?.frameHeight === expectedHeight &&
        px?.videoWidth === expectedWidth &&
        px?.videoHeight === expectedHeight
      : Boolean(vid) && vid.frameWidth >= 160 && vid.frameHeight >= 120;
  const advancing =
    codecOk &&
    dimsOk &&
    (vid?.framesDecodedDelta || 0) >= 5 &&
    (vid?.bytesReceivedDelta || 0) > 0 &&
    Boolean(px?.capturedBoth) &&
    (px?.lumaVariance || 0) >= 40 &&
    (px?.meanAbsDiff || 0) >= 4.0 &&
    (px?.changedPixelRatio || 0) >= 0.04;
  return {
    vid,
    px,
    codecOk,
    dimsOk,
    advancing,
    details: {
      inboundCodec: vid?.codecMimeType || null,
      statsSize: `${vid?.frameWidth || 0}x${vid?.frameHeight || 0}`,
      renderedSize: `${px?.videoWidth || 0}x${px?.videoHeight || 0}`,
      framesDecodedDelta: vid?.framesDecodedDelta || 0,
      bytesReceivedDelta: vid?.bytesReceivedDelta || 0,
      deliveredKbps: vid?.deliveredKbps ?? null,
      rvfcDelta: px?.rvfcCountDelta || 0,
      signalingToFirstFrameMs: px?.signalingToFirstFrameMs ?? null,
      lumaVariance: px?.lumaVariance || 0,
      meanAbsDiff: px?.meanAbsDiff || 0,
      changedPixelRatio: px?.changedPixelRatio || 0,
    },
  };
}

async function runSelfTestForBrowser(browserChoice, opts, recorder) {
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'noise-browser-selftest-'));
  const certDir = path.join(workDir, 'cert');
  const noiseBin = stageExecutable(resolveNoiseServerBin(opts.serverBin), workDir);
  let harnessServer = null;
  let browserA = null;
  let browserB = null;
  const cleanupSummary = { browserAProfileRemoved: true, browserBProfileRemoved: true, workDirRemoved: false };

  try {
    const cert = generateLoopbackCert({
      dir: certDir,
      host: '127.0.0.1',
      noiseServerBin: noiseBin,
    });
    recorder.record(`${browserChoice}: loopback self-signed cert`, Boolean(cert.spkiBase64), {
      generator: cert.generator,
      spkiPrefix: cert.spkiBase64.slice(0, 12) + '...',
    });

    harnessServer = await startHarnessServer({
      certPem: cert.certPem,
      keyPem: cert.keyPem,
      listenHost: '127.0.0.1',
      listenPort: 0,
    });

    browserA = await launchBrowser({
      label: `${browserChoice}-A`,
      browser: browserChoice,
      spkiPins: [cert.spkiBase64],
      headless: !opts.headed,
      disableMdnsObfuscation: opts.disableMdnsObfuscation,
    });
    browserB = await launchBrowser({
      label: `${browserChoice}-B`,
      browser: browserChoice,
      spkiPins: [cert.spkiBase64],
      headless: !opts.headed,
      disableMdnsObfuscation: opts.disableMdnsObfuscation,
    });

    const verA = await browserA.getVersion();
    await Promise.all([
      browserA.navigate(harnessServer.origin),
      browserB.navigate(harnessServer.origin),
    ]);

    const [envA, envB] = await Promise.all([
      browserA.callHarness('getEnvironment'),
      browserB.callHarness('getEnvironment'),
    ]);
    recorder.record(
      `${browserChoice}: secure HTTPS context via SPKI pin`,
      envA.isSecureContext && envB.isSecureContext && envA.origin === harnessServer.origin,
      { product: verA.product, origin: envA.origin }
    );

    // Initialize Friend A with 4 unidirectional transceivers (publish A audio+video, watch B audio+video)
    await browserA.callHarness('initSession', {
      profile: 'friendA',
      publish: [
        { kind: 'audio', track: 1 },
        { kind: 'video', track: 11 },
      ],
      watch: [
        { kind: 'audio', track: 2 },
        { kind: 'video', track: 12 },
      ],
      video: { width: 320, height: 240, fps: 15 },
    });

    const offer = await browserA.callHarness('createCompleteOffer', { iceGatherTimeoutMs: 5000 });
    const hasRealHostCandidate =
      offer.summary.candidateCounts.hostIpv4 > 0 || offer.summary.candidateCounts.hostIpv6 > 0;
    const allUnidirectional = offer.summary.mediaSections.every(
      (m) => m.direction === 'sendonly' || m.direction === 'recvonly'
    );
    recorder.record(
      `${browserChoice}: offer shape (BUNDLE, unidirectional, host ICE, VP8+Opus)`,
      offer.gatheringComplete &&
        offer.summary.hasBundle &&
        allUnidirectional &&
        offer.tracks.length === 4 &&
        hasRealHostCandidate,
      {
        gatheringComplete: offer.gatheringComplete,
        bundle: offer.summary.bundleLine,
        candidates: offer.summary.candidateCounts,
        tracks: offer.tracks.map((t) => `${t.mid}:${t.direction}:${t.kind}:${t.track}`),
      }
    );

    const answer = await browserB.callHarness('acceptSelfTestOffer', {
      profile: 'friendB',
      offerSdp: offer.sdp,
      iceGatherTimeoutMs: 5000,
      video: { width: 320, height: 240, fps: 15 },
    });
    await browserA.callHarness('applyAnswer', answer.sdp);

    const [connA, connB] = await Promise.all([
      browserA.callHarness('waitForConnected', 10000),
      browserB.callHarness('waitForConnected', 10000),
    ]);
    recorder.record(
      `${browserChoice}: loopback WebRTC connected`,
      connA.connected && connB.connected,
      { friendA: connA.connectionState, friendB: connB.connectionState }
    );

    // Allow ~700ms warm-up for first keyframe + audio jitter buffer before measuring delta
    await new Promise((r) => setTimeout(r, 700));

    const [sampleA, sampleB] = await Promise.all([
      browserA.callHarness('sampleMedia', { durationMs: opts.sampleMs, pollMs: 150 }),
      browserB.callHarness('sampleMedia', { durationMs: opts.sampleMs, pollMs: 150 }),
    ]);

    for (const c of evaluateMediaSample(`${browserChoice}-FriendA`, sampleA, { expectColorBias: 'warm' })) {
      recorder.record(c.name, c.passed, c.details);
    }
    for (const c of evaluateMediaSample(`${browserChoice}-FriendB`, sampleB, { expectColorBias: 'cool' })) {
      recorder.record(c.name, c.passed, c.details);
    }

    // Verify clean close stops media on the remote peer
    await browserA.callHarness('closePeer');
    await new Promise((r) => setTimeout(r, 400));
    const postCloseSampleB = await browserB.callHarness('sampleMedia', { durationMs: 1200, pollMs: 200 });
    const postVid = activeInbound(postCloseSampleB, 'video');
    const postAud = activeInbound(postCloseSampleB, 'audio');
    recorder.record(
      `${browserChoice}: close stops remote media advancement`,
      (postVid?.framesDecodedDelta || 0) === 0 && (postAud?.packetsReceivedDelta || 0) === 0,
      {
        postCloseVideoFramesDelta: postVid?.framesDecodedDelta || 0,
        postCloseAudioPacketsDelta: postAud?.packetsReceivedDelta || 0,
        friendBState: postCloseSampleB.connectionState,
      }
    );
  } finally {
    if (browserA) {
      const r = await browserA.close();
      cleanupSummary.browserAProfileRemoved = r.profileRemoved;
    }
    if (browserB) {
      const r = await browserB.close();
      cleanupSummary.browserBProfileRemoved = r.profileRemoved;
    }
    if (harnessServer) {
      await harnessServer.close();
    }
    try {
      fs.rmSync(workDir, { recursive: true, force: true });
      cleanupSummary.workDirRemoved = !fs.existsSync(workDir);
    } catch {
      cleanupSummary.workDirRemoved = false;
    }
    recorder.record(
      `${browserChoice}: isolated temp profiles and workspace cleaned`,
      cleanupSummary.browserAProfileRemoved &&
        cleanupSummary.browserBProfileRemoved &&
        cleanupSummary.workDirRemoved,
      cleanupSummary
    );
  }
}

async function runGatewayIntegration(opts, recorder) {
  const { effectiveVideoBudgetKbps } = validateOptions(opts);
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), 'noise-gateway-media-test-'));
  const certDir = path.join(workDir, 'cert');
  const stateDir = path.join(workDir, 'state');

  let noiseProc = null;
  let container = null;
  let noiseLogs = '';
  let harnessServer = null;
  let browserA = null;
  let browserB = null;
  let browserC = null;
  let codecProbeProc = null;

  const isExternal = Boolean(opts.apiUrl);
  const revokeMode = opts.revokeMode || (isExternal ? 'sign_out' : 'kick_member');

  const cleanupSummary = {
    serverStopped: true,
    profilesRemoved: true,
    workDirRemoved: false,
  };

  try {
    let upstreamUrl;
    let upstreamCertPem = null;
    let harnessCert;
    let sessionA;
    let sessionB;
    let sessionC = null;
    let sessionD = null;
    let memberAId = null;
    let memberBId = null;
    let memberCId = null;
    let memberDId = null;
    let nativeQuicAddress = null;
    let localRtc;
    let nativePinHex = null;
    let ffmpegAbsPath = null;

    if (!isExternal) {
      const resolvedNoiseBin = resolveNoiseServerBin(opts.serverBin);
      if (!resolvedNoiseBin) {
        throw new Error(
          'noise-server binary not found in target/debug or target/release. Build it first or pass --server-bin.'
        );
      }
      const noiseBin = stageExecutable(resolvedNoiseBin, workDir);

      if (opts.gpuRendition) {
        ffmpegAbsPath = resolveFfmpegBin(opts.ffmpegBin);
        if (!ffmpegAbsPath) {
          throw new Error(
            '--gpu-rendition requires an absolute ffmpeg executable path (install ffmpeg in PATH or pass --ffmpeg-bin).'
          );
        }
      }

      // Initialize fresh private server state + self-signed web cert
      if (opts.containerImage) container = new ContainerHost(opts.containerImage);
      const hostCommand = (op) => container ? container.command(op) : execFileSync(noiseBin, [op, stateDir], {
        stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true, encoding: 'utf8',
      });
      hostCommand('init');
      nativePinHex = hostCommand('fingerprint').trim();
      const bootstrapOut = hostCommand('bootstrap');
      const bootstrapJson = JSON.parse(bootstrapOut);
      let ownerInvite = bootstrapJson.invite;
      if (!ownerInvite) {
        throw new Error('noise-server bootstrap did not return an invite token');
      }

      harnessCert = generateLoopbackCert({
        dir: certDir,
        host: '127.0.0.1',
        noiseServerBin: noiseBin,
      });
      upstreamCertPem = harnessCert.certPem;

      harnessServer = await startHarnessServer({
        certPem: harnessCert.certPem,
        keyPem: harnessCert.keyPem,
        listenHost: '127.0.0.1',
        listenPort: 0,
        preserveOrigin: true,
      });

      const quicPort = process.env.NOISE_NATIVE_TRANSPORT === 'tcp'
        ? await pickFreeTcpPort('127.0.0.1') : await pickFreeUdpPort('127.0.0.1');
      nativeQuicAddress = `127.0.0.1:${quicPort}`;
      const httpsPort = await pickFreeTcpPort('127.0.0.1');
      const rtcIp = pickLocalRtcIp(opts.rtcIp);
      const rtcPort = await pickFreeUdpPort(rtcIp);
      localRtc = { ip: rtcIp, port: rtcPort };
      upstreamUrl = `${container ? 'http' : 'https'}://127.0.0.1:${httpsPort}`;

      harnessServer.setUpstream({
        upstreamUrl,
        upstreamCertPem,
        preserveOrigin: true,
      });

      const serverEnv = {
        ...process.env,
        NOISE_WEB_HTTPS_ADDR: `127.0.0.1:${httpsPort}`,
        NOISE_WEB_TLS_CERT: harnessCert.certPath,
        NOISE_WEB_TLS_KEY: harnessCert.keyPath,
        NOISE_WEB_ORIGINS: harnessServer.origin,
        NOISE_RTC_ADDR: `${rtcIp}:${rtcPort}`,
        NOISE_RTC_PUBLIC_ADDR: `${rtcIp}:${rtcPort}`,
      };
      // Clear unrelated web/rendition env vars from caller shell to avoid accidental misconfig
      delete serverEnv.NOISE_WEB_HTTP_ADDR;
      if (opts.gpuRendition && ffmpegAbsPath) {
        serverEnv.NOISE_RENDITION_FFMPEG = ffmpegAbsPath;
      } else {
        delete serverEnv.NOISE_RENDITION_FFMPEG;
      }
      if (effectiveVideoBudgetKbps !== null) {
        serverEnv.NOISE_VIDEO_BUDGET_KBPS = String(effectiveVideoBudgetKbps);
      } else {
        delete serverEnv.NOISE_VIDEO_BUDGET_KBPS;
      }

      noiseProc = container ? container.start({ quicPort, webPort: httpsPort, rtcIp, rtcPort, origin: harnessServer.origin, gpu: opts.gpuRendition, videoBudgetKbps: effectiveVideoBudgetKbps }) : spawn(noiseBin, ['host', stateDir, `127.0.0.1:${quicPort}`], {
        env: serverEnv,
        stdio: ['ignore', 'pipe', 'pipe'],
        windowsHide: true,
      });
      // Older binaries keep the pre-start invite. HTTPS hosts rotate it at
      // startup. Read whole lines so a split credential never reaches a report.
      const ownerPrefix = harnessServer.origin + '/client/#' + nativePinHex + '.';
      for (const input of [noiseProc.stdout, noiseProc.stderr]) {
        createInterface({ input, crlfDelay: Infinity }).on('line', line => {
          if (line.startsWith(ownerPrefix)) ownerInvite = line.slice(ownerPrefix.length);
          if (!line.includes('/client/#')) noiseLogs += line + '\n';
        });
      }

      await waitForHealth(upstreamUrl, upstreamCertPem, 10000);
      recorder.record('server: private fresh noise-server started & healthy', true, {
        hostMode: container ? 'container' : 'native',
        containerImage: container ? opts.containerImage : null,
        bin: container ? 'noise-server' : path.basename(noiseBin),
        stagedCopy: !container,
        quicPort,
        httpsPort,
        rtcAddr: `${rtcIp}:${rtcPort}`,
        harnessOrigin: harnessServer.origin,
        gpuRenditionEnabled: Boolean(opts.gpuRendition),
        liveNativeShareEnabled: Boolean(opts.liveNativeShare),
        videoBudgetKbps: effectiveVideoBudgetKbps,
      });

      // Join Owner (Friend A), mint invite, join Friend B, Friend C (reclaim/native pub), and Friend D (rendition viewer)
      sessionA = randomSecret();
      const joinA = await noiseApiCall({
        baseUrl: upstreamUrl,
        caPem: upstreamCertPem,
        session: null,
        request: {
          area: 'account',
          command: { op: 'join', invite: ownerInvite, join_secret: sessionA, display_name: 'FriendA' },
        },
      });
      if (!joinA.ok) throw new Error(`Owner join failed: ${joinA.error}`);
      memberAId = joinA.result?.member?.id ?? joinA.result?.member_id ?? null;

      const invRes = await noiseApiCall({
        baseUrl: upstreamUrl,
        caPem: upstreamCertPem,
        session: sessionA,
        request: {
          area: 'account',
          command: {
            op: 'create_invite',
            expires_at: Math.floor(Date.now() / 1000) + 3600,
            max_uses: 4,
          },
        },
      });
      if (!invRes.ok) throw new Error(`create_invite failed: ${invRes.error}`);
      const friendInvite = invRes.result?.invite;

      sessionB = randomSecret();
      const joinB = await noiseApiCall({
        baseUrl: upstreamUrl,
        caPem: upstreamCertPem,
        session: null,
        request: {
          area: 'account',
          command: { op: 'join', invite: friendInvite, join_secret: sessionB, display_name: 'FriendB' },
        },
      });
      if (!joinB.ok) throw new Error(`FriendB join failed: ${joinB.error}`);
      memberBId = joinB.result?.member?.id ?? joinB.result?.member_id ?? null;

      sessionC = randomSecret();
      const joinC = await noiseApiCall({
        baseUrl: upstreamUrl,
        caPem: upstreamCertPem,
        session: null,
        request: {
          area: 'account',
          command: { op: 'join', invite: friendInvite, join_secret: sessionC, display_name: 'FriendC' },
        },
      });
      if (!joinC.ok) throw new Error(`FriendC join failed: ${joinC.error}`);
      memberCId = joinC.result?.member?.id ?? joinC.result?.member_id ?? null;

      sessionD = randomSecret();
      const joinD = await noiseApiCall({
        baseUrl: upstreamUrl,
        caPem: upstreamCertPem,
        session: null,
        request: {
          area: 'account',
          command: { op: 'join', invite: friendInvite, join_secret: sessionD, display_name: 'FriendD' },
        },
      });
      if (!joinD.ok) throw new Error(`FriendD join failed: ${joinD.error}`);
      memberDId = joinD.result?.member?.id ?? joinD.result?.member_id ?? null;

      recorder.record('accounts: bootstrapped owner + joined test friends', true, {
        memberAId,
        memberBId,
        memberCId,
        memberDId,
      });

      // Verify rendition endpoint reports disabled cleanly when NOISE_RENDITION_FFMPEG is not configured
      if (!opts.gpuRendition) {
        const disabledRes = await noiseApiCall({
          baseUrl: upstreamUrl,
          caPem: upstreamCertPem,
          session: sessionA,
          request: {
            area: 'rendition',
            command: { channel: opts.channel, source: opts.av1Track, height: 180, fps: 15, kbps: 600 },
          },
        });
        recorder.record(
          'rendition: returns renditions_disabled when NOISE_RENDITION_FFMPEG unset',
          disabledRes.ok === false && disabledRes.error === 'renditions_disabled',
          { error: disabledRes.error || null }
        );
      }
    } else {
      upstreamUrl = opts.apiUrl;
      if (opts.tlsCert) {
        upstreamCertPem = fs.readFileSync(opts.tlsCert, 'utf8');
      }
      sessionA = loadSessionCredential(opts.credentialsA, 'NOISE_TEST_SESSION_A');
      sessionB = loadSessionCredential(opts.credentialsB, 'NOISE_TEST_SESSION_B');
      if (!sessionA || !sessionB) {
        throw new Error(
          'External --api-url requires Friend A & B sessions via --credentials-a/--credentials-b or NOISE_TEST_SESSION_A/NOISE_TEST_SESSION_B'
        );
      }

      harnessCert = generateLoopbackCert({
        dir: certDir,
        host: '127.0.0.1',
        noiseServerBin: stageExecutable(resolveNoiseServerBin(opts.serverBin), workDir),
      });
      harnessServer = await startHarnessServer({
        certPem: harnessCert.certPem,
        keyPem: harnessCert.keyPem,
        listenHost: '127.0.0.1',
        listenPort: 0,
        upstreamUrl,
        upstreamCertPem,
        preserveOrigin: false,
      });

      await waitForHealth(upstreamUrl, upstreamCertPem, 10000);
      const whoA = await noiseApiCall({
        baseUrl: upstreamUrl,
        caPem: upstreamCertPem,
        session: sessionA,
        request: { area: 'account', command: { op: 'whoami' } },
      });
      const whoB = await noiseApiCall({
        baseUrl: upstreamUrl,
        caPem: upstreamCertPem,
        session: sessionB,
        request: { area: 'account', command: { op: 'whoami' } },
      });
      if (!whoA.ok || !whoB.ok) {
        throw new Error(`Supplied credentials failed whoami (A=${whoA.error}, B=${whoB.error})`);
      }
      memberAId = whoA.result?.member?.id ?? whoA.result?.id ?? null;
      memberBId = whoB.result?.member?.id ?? whoB.result?.id ?? null;
      recorder.record('server: external Noise host healthy & credentials valid', true, {
        apiUrl: upstreamUrl,
        memberAId,
        memberBId,
      });
    }

    const spkiPins = [harnessCert.spkiBase64];
    if (upstreamCertPem) {
      const upPin = spkiHashFromPem(upstreamCertPem);
      if (!spkiPins.includes(upPin)) spkiPins.push(upPin);
    }

    const browserChoiceA = opts.browser === 'mixed' ? 'chrome' : opts.browser;
    const browserChoiceB = opts.browser === 'mixed' ? 'edge' : opts.browser;
    browserA = await launchBrowser({
      label: 'friendA',
      browser: browserChoiceA,
      spkiPins,
      headless: !opts.headed,
      disableMdnsObfuscation: opts.disableMdnsObfuscation,
    });
    browserB = await launchBrowser({
      label: 'friendB',
      browser: browserChoiceB,
      spkiPins,
      headless: !opts.headed,
      disableMdnsObfuscation: opts.disableMdnsObfuscation,
    });

    const [verA, verB] = await Promise.all([browserA.getVersion(), browserB.getVersion()]);
    await Promise.all([
      browserA.navigate(harnessServer.origin),
      browserB.navigate(harnessServer.origin),
    ]);

    if (opts.threeShares) {
      const probe = resolveCodecProbeBin(opts.codecProbeBin);
      if (!probe || process.platform !== 'win32') throw new Error('Provide the Windows NVENC/WGC codec probe');
      const { runThreeShares } = await import('./browser/three-shares.mjs');
      await runThreeShares({
        recorder, workDir, channel: opts.channel, sessions: [sessionA, sessionB, sessionC], localRtc, budgetKbps: effectiveVideoBudgetKbps,
        address: nativeQuicAddress, pin: nativePinHex, probe: stageExecutable(probe, workDir),
        first: [browserA, browserB], browser: browserChoiceA, spkiPins, origin: harnessServer.origin,
        disableMdnsObfuscation: opts.disableMdnsObfuscation,
        presence: async () => (await noiseApiCall({ baseUrl: upstreamUrl, caPem: upstreamCertPem,
          session: sessionA, request: { area: 'presence', command: { channel: opts.channel } } })).result?.tracks || [],
        videoHealth: async () => (await noiseApiCall({ baseUrl: upstreamUrl, caPem: upstreamCertPem,
          session: sessionA, request: { area: 'health', command: { op: 'overview' } } })).result?.video,
      });
      return;
    }

    // --- Phase 1: Simultaneous publish + receive ---
    await Promise.all([
      browserA.callHarness('initSession', {
        profile: 'friendA',
        publish: [
          { kind: 'audio', track: 1 },
          { kind: 'video', track: 11 },
        ],
        watch: [
          { kind: 'audio', track: 2 },
          { kind: 'video', track: 12 },
        ],
        video: { width: 320, height: 240, fps: 15 },
      }),
      browserB.callHarness('initSession', {
        profile: 'friendB',
        publish: [
          { kind: 'audio', track: 2 },
          { kind: 'video', track: 12 },
        ],
        watch: [
          { kind: 'audio', track: 1 },
          { kind: 'video', track: 11 },
        ],
        video: { width: 320, height: 240, fps: 15 },
      }),
    ]);

    const [offerA, offerB] = await Promise.all([
      browserA.callHarness('createCompleteOffer', { iceGatherTimeoutMs: 5000 }),
      browserB.callHarness('createCompleteOffer', { iceGatherTimeoutMs: 5000 }),
    ]);

    const [sigA, sigB] = await Promise.all([
      browserA.callHarness('signalNoise', {
        endpoint: '/api/v1/request',
        session: sessionA,
        channel: opts.channel,
        sdp: offerA.sdp,
        tracks: offerA.tracks,
      }),
      browserB.callHarness('signalNoise', {
        endpoint: '/api/v1/request',
        session: sessionB,
        channel: opts.channel,
        sdp: offerB.sdp,
        tracks: offerB.tracks,
      }),
    ]);

    recorder.record('signaling: simultaneous RTC offers accepted by gateway', sigA.ok && sigB.ok, {
      browserA: verA.product,
      browserB: verB.product,
      friendA: sigA.ok ? { http: sigA.httpStatus, answerCands: sigA.answerSummary?.candidateCounts } : sigA,
      friendB: sigB.ok ? { http: sigB.httpStatus, answerCands: sigB.answerSummary?.candidateCounts } : sigB,
    });
    if (!sigA.ok || !sigB.ok) {
      throw new Error(`RTC signaling failed: A=${sigA.error || 'ok'}, B=${sigB.error || 'ok'}`);
    }

    const [connA, connB] = await Promise.all([
      browserA.callHarness('waitForConnected', 12000),
      browserB.callHarness('waitForConnected', 12000),
    ]);
    let diagDetails = {
      friendA: connA.connectionState,
      friendB: connB.connectionState,
    };
    if (!connA.connected || !connB.connected) {
      const [diagA, diagB] = await Promise.all([
        browserA.callHarness('sampleMedia', { durationMs: 300, pollMs: 150 }),
        browserB.callHarness('sampleMedia', { durationMs: 300, pollMs: 150 }),
      ]);
      diagDetails = {
        friendA: {
          connectionState: connA.connectionState,
          iceConnectionState: connA.iceConnectionState,
          stateHistory: connA.stateHistory,
          transports: diagA.transports,
          candidatePairs: diagA.candidatePairs,
          offerSummary: offerA.summary,
          answerSummary: sigA.answerSummary,
        },
        friendB: {
          connectionState: connB.connectionState,
          iceConnectionState: connB.iceConnectionState,
          stateHistory: connB.stateHistory,
          transports: diagB.transports,
          candidatePairs: diagB.candidatePairs,
        },
      };
    }
    recorder.record('webrtc: both friends ICE/DTLS connected', connA.connected && connB.connected, diagDetails);
    if (!connA.connected || !connB.connected) {
      throw new Error(`WebRTC failed to connect: A=${connA.connectionState}, B=${connB.connectionState}`);
    }

    // Check presence shows both members & all 4 published tracks
    const presBoth = await waitForCondition(
      async () => {
        const res = await noiseApiCall({
          baseUrl: upstreamUrl,
          caPem: upstreamCertPem,
          session: sessionA,
          request: { area: 'presence', command: { channel: opts.channel } },
        });
        const tracks = (res.result?.tracks || []).map((t) => `${t.track}:${t.kind}`).sort();
        const members = res.result?.members || [];
        const expected = ['11:video', '12:video', '1:audio', '2:audio'];
        const matched = res.ok && expected.every((e) => tracks.includes(e)) && members.length >= 2;
        return { matched, tracks, members };
      },
      { timeoutMs: 5000, intervalMs: 200, label: 'presence both friends' }
    );
    recorder.record('presence: lists both friends and all 4 published tracks', presBoth.matched, {
      members: presBoth.members,
      tracks: presBoth.tracks,
      elapsedMs: presBoth.elapsedMs,
    });

    if (opts.nativeWatch) {
      const viewer = stageExecutable(resolveTargetBin('noise-probe', opts.nativeWatch), workDir);
      const member = path.join(workDir, 'native-vp8-viewer.json');
      fs.writeFileSync(member, JSON.stringify({
        address: nativeQuicAddress, pin: nativePinHex, invite_hash: '',
        transport: process.env.NOISE_NATIVE_TRANSPORT || 'udp', session: sessionC,
      }), {mode: 0o600, flag: 'wx'});
      const {stdout} = await runFile(viewer, ['watch', member, String(opts.channel), '11,12', '--seconds', '4'], {
        windowsHide: true, timeout: 20000,
      });
      const watch = JSON.parse(stdout);
      const ok = watch.failed_presents === 0 && [11, 12].every(id => watch.tracks.some(
        tile => tile.track === id && tile.codec === 'vp8' && tile.decoded_pictures >= 8 && tile.presented_updates >= 8
      ));
      recorder.record('native viewer: both live Chromium VP8 tracks decoded and presented', ok, watch);
      if (!ok) throw new Error('Windows Watch did not present both browser publications');
    }

    if (opts.codecFallback) {
      const fallback = await browserB.evaluate(
        '(' + checkCodecFallback.toString() + ')(...' + JSON.stringify([sessionC, opts.channel]) + ')'
      );
      recorder.record(
        'codec fallback: incompatible Watch preserves voice, chat and the original publication',
        fallback.original === 'vp8' && fallback.reason === 'unsupported_codec' &&
          fallback.rendition === 'renditions_disabled' && fallback.tracksUnchanged &&
          fallback.voiceContinued && fallback.chatDelivered,
        fallback
      );
    }

    // Warm-up before measuring real decoded A/V deltas
    await new Promise((r) => setTimeout(r, 800));

    const [sampleA, sampleB] = await Promise.all([
      browserA.callHarness('sampleMedia', { durationMs: opts.sampleMs, pollMs: 150 }),
      browserB.callHarness('sampleMedia', { durationMs: opts.sampleMs, pollMs: 150 }),
    ]);

    for (const c of evaluateMediaSample('FriendA', sampleA, { expectColorBias: 'warm' })) {
      recorder.record(c.name, c.passed, c.details);
    }
    for (const c of evaluateMediaSample('FriendB', sampleB, { expectColorBias: 'cool' })) {
      recorder.record(c.name, c.passed, c.details);
    }

    // --- Phase 2: Close frees peer & track slots ---
    await browserA.callHarness('closePeer');
    const afterClose = await waitForCondition(
      async () => {
        const res = await noiseApiCall({
          baseUrl: upstreamUrl,
          caPem: upstreamCertPem,
          session: sessionB,
          request: { area: 'presence', command: { channel: opts.channel } },
        });
        const trackIds = (res.result?.tracks || []).map((t) => t.track);
        const matched = res.ok && !trackIds.includes(1) && !trackIds.includes(11);
        return { matched, tracks: res.result?.tracks || [], members: res.result?.members || [] };
      },
      { timeoutMs: opts.closeTimeoutMs, intervalMs: 250, label: 'close frees FriendA tracks' }
    );
    recorder.record('close: closing FriendA frees tracks 1 & 11 in presence', afterClose.matched, {
      elapsedMs: afterClose.elapsedMs,
      remainingTracks: (afterClose.tracks || []).map((t) => `${t.track}:${t.kind}`),
    });

    // Re-publish tracks 1 & 11 from Friend A to confirm slots are genuinely free (no track_busy)
    await browserA.callHarness('initSession', {
      profile: 'friendA',
      publish: [
        { kind: 'audio', track: 1 },
        { kind: 'video', track: 11 },
      ],
      watch: [
        { kind: 'audio', track: 2 },
        { kind: 'video', track: 12 },
      ],
      video: { width: 320, height: 240, fps: 15 },
    });
    const offerA2 = await browserA.callHarness('createCompleteOffer', { iceGatherTimeoutMs: 5000 });
    const sigA2 = await browserA.callHarness('signalNoise', {
      endpoint: '/api/v1/request',
      session: sessionA,
      channel: opts.channel,
      sdp: offerA2.sdp,
      tracks: offerA2.tracks,
    });
    const connA2 = sigA2.ok
      ? await browserA.callHarness('waitForConnected', 10000)
      : { connected: false, connectionState: 'signaling_failed' };
    recorder.record('close: FriendA re-publishes tracks 1 & 11 without track_busy', sigA2.ok && connA2.connected, {
      signalingOk: sigA2.ok,
      error: sigA2.error || null,
      connectionState: connA2.connectionState,
    });

    // --- Phase 3: Revoke frees peer & drops upstream ---
    if (revokeMode !== 'skip') {
      let revokeRes;
      if (revokeMode === 'kick_member' && memberBId !== null) {
        revokeRes = await noiseApiCall({
          baseUrl: upstreamUrl,
          caPem: upstreamCertPem,
          session: sessionA,
          request: { area: 'account', command: { op: 'kick_member', member_id: memberBId } },
        });
      } else {
        revokeRes = await noiseApiCall({
          baseUrl: upstreamUrl,
          caPem: upstreamCertPem,
          session: sessionB,
          request: { area: 'account', command: { op: 'sign_out' } },
        });
      }
      recorder.record(`revoke: ${revokeMode} accepted`, Boolean(revokeRes.ok), {
        error: revokeRes.error || null,
      });

      const afterRevoke = await waitForCondition(
        async () => {
          const res = await noiseApiCall({
            baseUrl: upstreamUrl,
            caPem: upstreamCertPem,
            session: sessionA,
            request: { area: 'presence', command: { channel: opts.channel } },
          });
          const trackIds = (res.result?.tracks || []).map((t) => t.track);
          const members = res.result?.members || [];
          const matched =
            res.ok &&
            !trackIds.includes(2) &&
            !trackIds.includes(12) &&
            (memberBId === null || !members.includes(memberBId));
          return { matched, tracks: res.result?.tracks || [], members };
        },
        { timeoutMs: opts.closeTimeoutMs, intervalMs: 200, label: 'revoke frees FriendB tracks' }
      );
      recorder.record('revoke: FriendB removed from presence & tracks 2/12 freed', afterRevoke.matched, {
        elapsedMs: afterRevoke.elapsedMs,
        remainingMembers: afterRevoke.members,
        remainingTracks: (afterRevoke.tracks || []).map((t) => `${t.track}:${t.kind}`),
      });

      // Confirm Friend B's revoked session is rejected by API
      const rejectedCall = await noiseApiCall({
        baseUrl: upstreamUrl,
        caPem: upstreamCertPem,
        session: sessionB,
        request: { area: 'presence', command: { channel: opts.channel } },
      });
      const expectedErr = revokeMode === 'kick_member' ? 'member_removed' : 'unauthenticated';
      recorder.record(
        'revoke: revoked session rejected by gateway',
        rejectedCall.ok === false && rejectedCall.error === expectedErr,
        { error: rejectedCall.error, expected: expectedErr }
      );

      // Confirm Friend A no longer receives advancing media from revoked Friend B
      await new Promise((r) => setTimeout(r, 500));
      const postRevokeA = await browserA.callHarness('sampleMedia', { durationMs: 1400, pollMs: 200 });
      const postVidA = activeInbound(postRevokeA, 'video');
      const postAudA = activeInbound(postRevokeA, 'audio');
      recorder.record(
        'revoke: FriendA stops receiving media from revoked FriendB',
        (postVidA?.framesDecodedDelta || 0) === 0 && (postAudA?.packetsReceivedDelta || 0) === 0,
        {
          videoFramesDelta: postVidA?.framesDecodedDelta || 0,
          // Frames can still drain from the decoder; packets tell a relay leak apart.
          videoPacketsDelta: postVidA?.packetsReceivedDelta || 0,
          audioPacketsDelta: postAudA?.packetsReceivedDelta || 0,
        }
      );

      // In fresh mode, confirm FriendC can claim freed tracks 2 & 12 cleanly
      if (sessionC) {
        browserC = await launchBrowser({
          label: 'friendC',
          browser: browserChoiceA,
          spkiPins,
          headless: !opts.headed,
          disableMdnsObfuscation: opts.disableMdnsObfuscation,
        });
        await browserC.navigate(harnessServer.origin);
        await browserC.callHarness('initSession', {
          profile: 'friendC',
          publish: [
            { kind: 'audio', track: 2 },
            { kind: 'video', track: 12 },
          ],
          watch: [
            { kind: 'audio', track: 1 },
            { kind: 'video', track: 11 },
          ],
          video: { width: 320, height: 240, fps: 15 },
        });
        const offerC = await browserC.callHarness('createCompleteOffer', { iceGatherTimeoutMs: 5000 });
        const sigC = await browserC.callHarness('signalNoise', {
          endpoint: '/api/v1/request',
          session: sessionC,
          channel: opts.channel,
          sdp: offerC.sdp,
          tracks: offerC.tracks,
        });
        const connC = sigC.ok
          ? await browserC.callHarness('waitForConnected', 10000)
          : { connected: false, connectionState: 'signaling_failed' };
        recorder.record(
          'revoke: FriendC reclaims freed tracks 2 & 12 without track_busy',
          sigC.ok && connC.connected,
          { signalingOk: sigC.ok, error: sigC.error || null, connectionState: connC.connectionState }
        );
      }
    }

    // --- Phase 4 (optional): Native-to-browser AV1 (+ optional live NVENC / budget / GPU rendition) diagnostic ---
    if (opts.nativeAv1) {
      const resolvedCodecProbeBin = resolveCodecProbeBin(opts.codecProbeBin);
      if (!resolvedCodecProbeBin) {
        throw new Error(
          '--native-av1 / --live-native-share requires noise-codec-probe binary in target/debug or target/release (or --codec-probe-bin).'
        );
      }
      const codecProbeBin = stageExecutable(resolvedCodecProbeBin, workDir);
      if (!nativeQuicAddress || !nativePinHex) {
        throw new Error(
          '--native-av1 / --live-native-share / --gpu-rendition currently requires fresh server mode (or a native member file with QUIC address + pin).'
        );
      }

      // Close earlier peers cleanly and wait for the host to release them before Phase 4
      // so stale Phase 1-3 video tracks or viewers cannot distort presence or bandwidth caps.
      if (browserC) {
        await browserC.callHarness('closePeer');
      }
      await browserA.callHarness('closePeer');
      await browserB.callHarness('closePeer');

      const channelCleared = await waitForCondition(
        async () => {
          const res = await noiseApiCall({
            baseUrl: upstreamUrl,
            caPem: upstreamCertPem,
            session: sessionA,
            request: { area: 'presence', command: { channel: opts.channel } },
          });
          const tracks = res.result?.tracks || [];
          const members = res.result?.members || [];
          return {
            matched: res.ok && tracks.length === 0 && members.length === 0,
            tracks,
            members,
          };
        },
        { timeoutMs: opts.closeTimeoutMs, intervalMs: 200, label: 'Phase 1-3 channel cleanup' }
      );
      if (!channelCleared.matched) {
        throw new Error(
          `Channel ${opts.channel} did not clear before Phase 4 (members=${JSON.stringify(channelCleared.members)}, tracks=${JSON.stringify(channelCleared.tracks)})`
        );
      }

      const liveBudgetTestEnabled = opts.liveNativeShare && effectiveVideoBudgetKbps !== null;
      const expectedSrcWidth = opts.liveNativeShare || opts.gpuRendition ? LIVE_SHARE_SPEC.width : 320;
      const expectedSrcHeight = opts.liveNativeShare || opts.gpuRendition ? LIVE_SHARE_SPEC.height : 240;
      const expectedSrcFps = opts.liveNativeShare || opts.gpuRendition ? LIVE_SHARE_SPEC.fps : 15;
      const expectedSrcKbps = LIVE_SHARE_SPEC.kbps;
      const expectedDurationSec = opts.liveNativeShare
        ? computeLiveShareDurationSec(opts, { budgetTest: liveBudgetTestEnabled })
        : opts.gpuRendition
          ? 55 + Math.ceil((2 * opts.sampleMs) / 1000)
          : Math.max(10, Math.ceil((opts.sampleMs + 6000) / 1000));

      let ivfPath = null;
      if (!opts.liveNativeShare) {
        ivfPath = opts.av1Ivf ? path.resolve(opts.av1Ivf) : path.join(workDir, 'synthetic-av1.ivf');
        let ivfInfo;
        if (opts.av1Ivf) {
          if (!fs.existsSync(ivfPath)) {
            throw new Error(`--av1-ivf file not found: ${ivfPath}`);
          }
          ivfInfo = { encoder: 'external', bytes: fs.statSync(ivfPath).size };
        } else {
          ivfInfo = await generateSyntheticAv1Ivf(ivfPath, {
            ffmpegBin: ffmpegAbsPath || resolveFfmpegBin(opts.ffmpegBin) || 'ffmpeg',
            width: expectedSrcWidth,
            height: expectedSrcHeight,
            fps: expectedSrcFps,
            durationSec: expectedDurationSec,
          });
        }
        recorder.record('native-av1: synthetic AV1 IVF ready', true, ivfInfo);
      }

      // Write private member file in isolated temp dir (never logged, deleted in finally)
      const memberFilePath = path.join(workDir, 'native-av1-member.json');
      const nativeSession = sessionC || sessionA;
      fs.writeFileSync(
        memberFilePath,
        JSON.stringify({
          address: nativeQuicAddress,
          pin: nativePinHex,
          invite_hash: '',
          transport: process.env.NOISE_NATIVE_TRANSPORT || 'udp',
          session: nativeSession,
        }),
        { mode: 0o600 }
      );

      let probeLogs = '';
      let probeStdout = '';
      let probeStderr = '';
      const liveEncoderTracker = opts.liveNativeShare ? createLiveEncoderLogTracker() : null;
      const probeArgs = opts.liveNativeShare
        ? buildShareLiveArgs({
            memberFilePath,
            channel: opts.channel,
            track: opts.av1Track,
            width: expectedSrcWidth,
            height: expectedSrcHeight,
            fps: expectedSrcFps,
            kbps: expectedSrcKbps,
            durationSec: expectedDurationSec,
          })
        : ['share', memberFilePath, String(opts.channel), String(opts.av1Track), ivfPath];

      codecProbeProc = spawn(codecProbeBin, probeArgs, {
        stdio: ['ignore', 'pipe', 'pipe'],
        windowsHide: true,
      });
      codecProbeProc.stdout.on('data', (c) => {
        const text = c.toString('utf8');
        probeStdout += text;
        probeLogs += text;
        if (liveEncoderTracker) {
          liveEncoderTracker.pushStdout(text);
        }
      });
      codecProbeProc.stderr.on('data', (c) => {
        const text = c.toString('utf8');
        probeStderr += text;
        probeLogs += text;
      });
      if (liveEncoderTracker) {
        codecProbeProc.stdout.on('end', () => liveEncoderTracker.flush());
        codecProbeProc.once('close', () => liveEncoderTracker.flush());
      }

      const probeExited = () =>
        !codecProbeProc || codecProbeProc.exitCode !== null || codecProbeProc.signalCode !== null;

      const av1Present = await waitForCondition(
        async () => {
          if (probeExited()) {
            return {
              matched: false,
              exitedEarly: true,
              exitCode: codecProbeProc?.exitCode ?? null,
              signalCode: codecProbeProc?.signalCode ?? null,
            };
          }
          const res = await noiseApiCall({
            baseUrl: upstreamUrl,
            caPem: upstreamCertPem,
            session: nativeSession,
            request: { area: 'presence', command: { channel: opts.channel } },
          });
          const tracks = res.result?.tracks || [];
          const found = tracks.find((t) => t.track === opts.av1Track && t.kind === 'video');
          if (!res.ok || !found) {
            return { matched: false, tracks };
          }
          if (opts.liveNativeShare) {
            const formatOk =
              found.codec === 'av1' &&
              found.format?.width === expectedSrcWidth &&
              found.format?.height === expectedSrcHeight &&
              found.format?.fps === expectedSrcFps &&
              found.format?.color === 'sdr';
            const initialAllocOk =
              !liveBudgetTestEnabled ||
              (found.allocation?.requested_kbps === expectedSrcKbps &&
                found.allocation?.effective_kbps === 0);
            return {
              matched: formatOk && initialAllocOk,
              found,
              tracks,
              members: res.result?.members || [],
            };
          }
          return { matched: true, found, tracks };
        },
        { timeoutMs: opts.liveNativeShare ? 12000 : 8000, intervalMs: 200, label: 'native AV1 track in presence' }
      );
      recorder.record(
        opts.liveNativeShare
          ? `live-native-share: noise-codec-probe share-live published ${expectedSrcWidth}x${expectedSrcHeight}@${expectedSrcFps} AV1 track ${opts.av1Track}`
          : `native-av1: noise-codec-probe share published track ${opts.av1Track}`,
        av1Present.matched,
        av1Present.matched
          ? opts.liveNativeShare
            ? {
                track: opts.av1Track,
                format: av1Present.found?.format || null,
                requestedKbps: expectedSrcKbps,
                durationSec: expectedDurationSec,
                initialAllocation: av1Present.found?.allocation || null,
                elapsedMs: av1Present.elapsedMs,
              }
            : { track: opts.av1Track, elapsedMs: av1Present.elapsedMs }
          : {
              exitedEarly: av1Present.exitedEarly || false,
              exitCode: av1Present.exitCode ?? null,
              found: av1Present.found || null,
              probeStderrTail: probeStderr.slice(-400),
              probeLogsTail: probeLogs.slice(-400),
            }
      );
      if (!av1Present.matched) {
        const subcmd = opts.liveNativeShare ? 'share-live' : 'share';
        throw new Error(`noise-codec-probe ${subcmd} did not publish track ${opts.av1Track}: ${probeLogs.slice(-400)}`);
      }

      const expectedSingleKbps = computeExpectedSingleTrackEffectiveKbps(
        expectedSrcKbps,
        effectiveVideoBudgetKbps,
        1
      );
      const expectedCappedKbps = computeExpectedSingleTrackEffectiveKbps(
        expectedSrcKbps,
        effectiveVideoBudgetKbps,
        2
      );

      // Snapshot cursor before Browser A subscribes when a budget is configured (0 viewers -> paused)
      const beforeFirstViewerCursor =
        liveEncoderTracker && liveBudgetTestEnabled ? liveEncoderTracker.cursor() : 0;

      const initAv1 = await browserA.callHarness('initSession', {
        profile: 'friendA',
        publish: [],
        watch: [{ kind: 'video', track: opts.av1Track, codec: 'av1' }],
      });
      const av1Pref = initAv1.codecPrefs?.[0] || {};
      recorder.record('native-av1: browser recvonly transceiver prefers video/AV1', Boolean(av1Pref.applied), av1Pref);

      const offerAv1 = await browserA.callHarness('createCompleteOffer', { iceGatherTimeoutMs: 5000 });
      const sigAv1 = await browserA.callHarness('signalNoise', {
        endpoint: '/api/v1/request',
        session: sessionA,
        channel: opts.channel,
        sdp: offerAv1.sdp,
        tracks: offerAv1.tracks,
      });
      recorder.record('native-av1: gateway accepted AV1 watch offer', Boolean(sigAv1.ok), {
        tracks: offerAv1.tracks,
        http: sigAv1.httpStatus,
        error: sigAv1.error || null,
        answerCodecs: sigAv1.answerSummary?.mediaSections?.[0]?.codecs || [],
      });
      if (!sigAv1.ok) {
        throw new Error(`AV1 signaling failed: ${sigAv1.error}`);
      }

      const connAv1 = await browserA.callHarness('waitForConnected', 12000);
      recorder.record('native-av1: browser WebRTC connected', connAv1.connected, {
        connectionState: connAv1.connectionState,
        iceConnectionState: connAv1.iceConnectionState,
      });
      if (!connAv1.connected) {
        throw new Error(`AV1 WebRTC failed to connect: ${connAv1.connectionState}`);
      }

      if (opts.liveNativeShare) {
        if (liveBudgetTestEnabled) {
          const singleAlloc = await waitForCondition(
            async () => {
              if (probeExited()) {
                return { matched: false, exitedEarly: true, exitCode: codecProbeProc?.exitCode ?? null };
              }
              const res = await noiseApiCall({
                baseUrl: upstreamUrl,
                caPem: upstreamCertPem,
                session: nativeSession,
                request: { area: 'presence', command: { channel: opts.channel } },
              });
              const members = res.result?.members || [];
              const found = (res.result?.tracks || []).find(
                (t) => t.track === opts.av1Track && t.kind === 'video'
              );
              const alloc = found?.allocation || null;
              const matched =
                res.ok &&
                Boolean(alloc) &&
                alloc.requested_kbps === expectedSrcKbps &&
                alloc.effective_kbps === expectedSingleKbps &&
                (memberAId === null || members.includes(memberAId)) &&
                (memberDId === null || !members.includes(memberDId));
              return { matched, allocation: alloc, members };
            },
            { timeoutMs: 10000, intervalMs: 150, label: 'single-viewer server allocation' }
          );
          recorder.record(
            'live-native-share: server reports original target & 1-viewer effective allocation',
            singleAlloc.matched,
            {
              budgetKbps: effectiveVideoBudgetKbps,
              expectedRequestedKbps: expectedSrcKbps,
              expectedEffectiveKbps: expectedSingleKbps,
              allocation: singleAlloc.allocation || null,
              members: singleAlloc.members || [],
              elapsedMs: singleAlloc.elapsedMs,
              exitedEarly: singleAlloc.exitedEarly || false,
            }
          );
          if (!singleAlloc.matched) {
            throw new Error(
              `1-viewer server allocation did not match: ${JSON.stringify(singleAlloc)} stdout=${probeStdout.slice(-300)}`
            );
          }
        }

        const initialEncoder = await waitForCondition(
          async () => {
            if (probeExited()) {
              return { matched: false, exitedEarly: true, exitCode: codecProbeProc?.exitCode ?? null };
            }
            return liveEncoderTracker.matchSince(
              beforeFirstViewerCursor,
              expectedSingleKbps,
              expectedSrcKbps
            );
          },
          { timeoutMs: 10000, intervalMs: 150, label: 'initial live_encoder_kbps stdout' }
        );
        recorder.record(
          'live-native-share: hardware encoder emitted initial live_encoder_kbps on stdout',
          initialEncoder.matched,
          {
            expectedKbps: expectedSingleKbps,
            expectedRequestedKbps: expectedSrcKbps,
            observedLatest: initialEncoder.latest || null,
            recentKbps: initialEncoder.recentKbps || [],
            invalidCount: initialEncoder.invalidCount || 0,
            elapsedMs: initialEncoder.elapsedMs,
            exitedEarly: initialEncoder.exitedEarly || false,
          }
        );
        if (!initialEncoder.matched) {
          throw new Error(
            `share-live did not emit expected initial live_encoder_kbps=${expectedSingleKbps}: stdout=${probeStdout.slice(-400)} stderr=${probeStderr.slice(-300)}`
          );
        }

        const firstLivePicture = await waitForCondition(
          async () => {
            if (probeExited()) {
              return { matched: false, exitedEarly: true, exitCode: codecProbeProc?.exitCode ?? null };
            }
            const peer = await browserA.callHarness('getPeerState');
            return {
              matched: peer.presentedVideoSizes.some(
                ([w, h]) => w === expectedSrcWidth && h === expectedSrcHeight
              ),
              presentedVideoSizes: peer.presentedVideoSizes,
            };
          },
          { timeoutMs: 8000, intervalMs: 100, label: 'first live AV1 picture' }
        );
        if (!firstLivePicture.matched) {
          throw new Error(
            `Browser A did not present ${expectedSrcWidth}x${expectedSrcHeight} live AV1 picture: ${JSON.stringify(firstLivePicture)}`
          );
        }
      } else {
        // Brief warmup for first AV1 keyframe decode
        await new Promise((r) => setTimeout(r, 900));
      }

      const sampleAv1 = await browserA.callHarness('sampleMedia', { durationMs: opts.sampleMs, pollMs: 150 });
      const av1Check = checkAdvancingAv1Sample(sampleAv1, {
        expectedWidth: opts.liveNativeShare ? expectedSrcWidth : null,
        expectedHeight: opts.liveNativeShare ? expectedSrcHeight : null,
      });

      recorder.record('native-av1: actual getStats() codec is video/AV1', av1Check.codecOk, {
        inboundCodec: av1Check.vid?.codecMimeType || null,
      });

      recorder.record(
        opts.liveNativeShare
          ? `live-native-share: decoded ${expectedSrcWidth}x${expectedSrcHeight} AV1 video really advances (stats + pixels)`
          : 'native-av1: decoded AV1 video really advances (stats + pixels)',
        av1Check.advancing,
        {
          framesDecodedDelta: av1Check.details.framesDecodedDelta,
          bytesReceivedDelta: av1Check.details.bytesReceivedDelta,
          deliveredKbps: av1Check.details.deliveredKbps,
          rvfcDelta: av1Check.details.rvfcDelta,
          signalingToFirstFrameMs: av1Check.details.signalingToFirstFrameMs,
          size: av1Check.details.statsSize,
          ...(opts.liveNativeShare ? { renderedSize: av1Check.details.renderedSize } : {}),
          lumaVariance: av1Check.details.lumaVariance,
          meanAbsDiff: av1Check.details.meanAbsDiff,
          changedPixelRatio: av1Check.details.changedPixelRatio,
        }
      );

      // --- Optional Budget-Sharing + Live NVENC Reconfiguration Sub-Phase ---
      if (liveBudgetTestEnabled) {
        if (!sessionD || memberDId === null || memberDId === memberAId) {
          throw new Error(
            'Live native share budget test requires a distinct second authenticated member session (FriendD).'
          );
        }

        // Snapshot stdout event cursor strictly BEFORE Browser B signals so any newly
        // emitted live_encoder_kbps line is causally tied to the second viewer joining.
        const beforeSecondViewerCursor = liveEncoderTracker.cursor();

        await browserB.callHarness('initSession', {
          profile: 'friendB',
          publish: [],
          watch: [{ kind: 'video', track: opts.av1Track, codec: 'av1' }],
        });
        const offerSecond = await browserB.callHarness('createCompleteOffer', { iceGatherTimeoutMs: 5000 });
        const sigSecond = await browserB.callHarness('signalNoise', {
          endpoint: '/api/v1/request',
          session: sessionD,
          channel: opts.channel,
          sdp: offerSecond.sdp,
          tracks: offerSecond.tracks,
        });
        const connSecond = sigSecond.ok
          ? await browserB.callHarness('waitForConnected', 12000)
          : { connected: false, connectionState: 'signaling_failed' };
        recorder.record(
          'live-native-share: second browser subscribed to same AV1 source track',
          sigSecond.ok && connSecond.connected,
          {
            track: opts.av1Track,
            viewerMemberId: memberDId,
            answerCodecs: sigSecond.answerSummary?.mediaSections?.[0]?.codecs || [],
            connectionState: connSecond.connectionState,
            error: sigSecond.error || null,
          }
        );
        if (!sigSecond.ok || !connSecond.connected) {
          throw new Error(
            `Second browser failed to connect to source track ${opts.av1Track}: ${sigSecond.error || connSecond.connectionState}`
          );
        }

        const cappedAlloc = await waitForCondition(
          async () => {
            if (probeExited()) {
              return { matched: false, exitedEarly: true, exitCode: codecProbeProc?.exitCode ?? null };
            }
            const res = await noiseApiCall({
              baseUrl: upstreamUrl,
              caPem: upstreamCertPem,
              session: nativeSession,
              request: { area: 'presence', command: { channel: opts.channel } },
            });
            const members = res.result?.members || [];
            const found = (res.result?.tracks || []).find(
              (t) => t.track === opts.av1Track && t.kind === 'video'
            );
            const alloc = found?.allocation || null;
            const matched =
              res.ok &&
              Boolean(alloc) &&
              alloc.requested_kbps === expectedSrcKbps &&
              alloc.effective_kbps === expectedCappedKbps &&
              (memberAId === null || members.includes(memberAId)) &&
              members.includes(memberDId);
            return { matched, allocation: alloc, members };
          },
          { timeoutMs: 12000, intervalMs: 150, label: '2-viewer capped server allocation' }
        );
        recorder.record(
          'live-native-share: second viewer caps server effective allocation while preserving requested target',
          cappedAlloc.matched,
          {
            budgetKbps: effectiveVideoBudgetKbps,
            expectedRequestedKbps: expectedSrcKbps,
            expectedCappedKbps,
            previousEffectiveKbps: expectedSingleKbps,
            allocation: cappedAlloc.allocation || null,
            members: cappedAlloc.members || [],
            elapsedMs: cappedAlloc.elapsedMs,
            exitedEarly: cappedAlloc.exitedEarly || false,
          }
        );
        if (!cappedAlloc.matched) {
          throw new Error(`2-viewer capped server allocation did not match: ${JSON.stringify(cappedAlloc)}`);
        }

        const reconfigDown = await waitForCondition(
          async () => {
            if (probeExited()) {
              return { matched: false, exitedEarly: true, exitCode: codecProbeProc?.exitCode ?? null };
            }
            return liveEncoderTracker.matchSince(
              beforeSecondViewerCursor,
              expectedCappedKbps,
              expectedSrcKbps
            );
          },
          { timeoutMs: 12000, intervalMs: 150, label: 'hardware encoder capped live_encoder_kbps' }
        );
        recorder.record(
          'live-native-share: hardware encoder reconfigured to capped live_encoder_kbps on stdout',
          reconfigDown.matched && expectedCappedKbps > 0 && expectedCappedKbps < expectedSingleKbps,
          {
            beforeCursor: beforeSecondViewerCursor,
            expectedCappedKbps,
            observedLatest: reconfigDown.latest || null,
            recentKbps: reconfigDown.recentKbps || [],
            allKbps: reconfigDown.allKbps || [],
            invalidCount: reconfigDown.invalidCount || 0,
            elapsedMs: reconfigDown.elapsedMs,
            exitedEarly: reconfigDown.exitedEarly || false,
          }
        );
        if (!reconfigDown.matched) {
          throw new Error(
            `share-live did not emit post-join live_encoder_kbps=${expectedCappedKbps}: stdout=${probeStdout.slice(-400)} stderr=${probeStderr.slice(-300)}`
          );
        }

        const secondPicture = await waitForCondition(
          async () => {
            if (probeExited()) {
              return { matched: false, exitedEarly: true, exitCode: codecProbeProc?.exitCode ?? null };
            }
            const peer = await browserB.callHarness('getPeerState');
            return {
              matched: peer.presentedVideoSizes.some(
                ([w, h]) => w === expectedSrcWidth && h === expectedSrcHeight
              ),
              presentedVideoSizes: peer.presentedVideoSizes,
            };
          },
          { timeoutMs: 8000, intervalMs: 100, label: 'second viewer live AV1 picture' }
        );
        if (!secondPicture.matched) {
          throw new Error(
            `Second browser did not present ${expectedSrcWidth}x${expectedSrcHeight} live AV1 picture: ${JSON.stringify(secondPicture)}`
          );
        }

        const [cappedSampleA, cappedSampleB] = await Promise.all([
          browserA.callHarness('sampleMedia', { durationMs: opts.sampleMs, pollMs: 150 }),
          browserB.callHarness('sampleMedia', { durationMs: opts.sampleMs, pollMs: 150 }),
        ]);
        const cappedCheckA = checkAdvancingAv1Sample(cappedSampleA, {
          expectedWidth: expectedSrcWidth,
          expectedHeight: expectedSrcHeight,
        });
        const cappedCheckB = checkAdvancingAv1Sample(cappedSampleB, {
          expectedWidth: expectedSrcWidth,
          expectedHeight: expectedSrcHeight,
        });
        const capHeldDuringSample =
          liveEncoderTracker.latestEvent(beforeSecondViewerCursor)?.kbps === expectedCappedKbps;
        recorder.record(
          'live-native-share: both browsers decode advancing 640x360 AV1 under capped hardware rate',
          cappedCheckA.advancing && cappedCheckB.advancing && capHeldDuringSample,
          {
            capHeldDuringSample,
            latestEncoderKbps: liveEncoderTracker.latestEvent(beforeSecondViewerCursor)?.kbps ?? null,
            viewerA: cappedCheckA.details,
            viewerB: cappedCheckB.details,
          }
        );

        // Snapshot stdout cursor strictly BEFORE unsubscribing Browser B so restoration
        // cannot falsely match the earlier 1-viewer live_encoder_kbps line.
        const beforeUnsubscribeCursor = liveEncoderTracker.cursor();
        await browserB.callHarness('closePeer');

        const restoredAlloc = await waitForCondition(
          async () => {
            if (probeExited()) {
              return { matched: false, exitedEarly: true, exitCode: codecProbeProc?.exitCode ?? null };
            }
            const res = await noiseApiCall({
              baseUrl: upstreamUrl,
              caPem: upstreamCertPem,
              session: nativeSession,
              request: { area: 'presence', command: { channel: opts.channel } },
            });
            const members = res.result?.members || [];
            const found = (res.result?.tracks || []).find(
              (t) => t.track === opts.av1Track && t.kind === 'video'
            );
            const alloc = found?.allocation || null;
            const matched =
              res.ok &&
              Boolean(alloc) &&
              alloc.requested_kbps === expectedSrcKbps &&
              alloc.effective_kbps === expectedSingleKbps &&
              (memberAId === null || members.includes(memberAId)) &&
              !members.includes(memberDId);
            return { matched, allocation: alloc, members };
          },
          { timeoutMs: opts.closeTimeoutMs, intervalMs: 150, label: 'post-unsubscribe restored server allocation' }
        );
        recorder.record(
          'live-native-share: second browser unsubscribe restores server effective allocation',
          restoredAlloc.matched,
          {
            expectedRequestedKbps: expectedSrcKbps,
            expectedRestoredKbps: expectedSingleKbps,
            allocation: restoredAlloc.allocation || null,
            members: restoredAlloc.members || [],
            elapsedMs: restoredAlloc.elapsedMs,
            exitedEarly: restoredAlloc.exitedEarly || false,
          }
        );
        if (!restoredAlloc.matched) {
          throw new Error(
            `Server allocation did not restore after Browser B unsubscribed: ${JSON.stringify(restoredAlloc)}`
          );
        }

        const reconfigUp = await waitForCondition(
          async () => {
            if (probeExited()) {
              return { matched: false, exitedEarly: true, exitCode: codecProbeProc?.exitCode ?? null };
            }
            return liveEncoderTracker.matchSince(
              beforeUnsubscribeCursor,
              expectedSingleKbps,
              expectedSrcKbps
            );
          },
          { timeoutMs: 10000, intervalMs: 150, label: 'hardware encoder restored live_encoder_kbps' }
        );
        recorder.record(
          'live-native-share: hardware encoder restored live_encoder_kbps on stdout after unsubscribe',
          reconfigUp.matched,
          {
            beforeCursor: beforeUnsubscribeCursor,
            expectedRestoredKbps: expectedSingleKbps,
            observedLatest: reconfigUp.latest || null,
            recentKbps: reconfigUp.recentKbps || [],
            allKbps: reconfigUp.allKbps || [],
            invalidCount: reconfigUp.invalidCount || 0,
            elapsedMs: reconfigUp.elapsedMs,
            exitedEarly: reconfigUp.exitedEarly || false,
          }
        );
        if (!reconfigUp.matched) {
          throw new Error(
            `share-live did not emit post-unsubscribe live_encoder_kbps=${expectedSingleKbps}: stdout=${probeStdout.slice(-400)} stderr=${probeStderr.slice(-300)}`
          );
        }

        const restoredSampleA = await browserA.callHarness('sampleMedia', {
          durationMs: opts.sampleMs,
          pollMs: 150,
        });
        const restoredCheckA = checkAdvancingAv1Sample(restoredSampleA, {
          expectedWidth: expectedSrcWidth,
          expectedHeight: expectedSrcHeight,
        });
        recorder.record(
          'live-native-share: remaining browser keeps advancing 640x360 AV1 after rate restoration',
          restoredCheckA.advancing,
          restoredCheckA.details
        );
      }

      let renditionTrack = null;

      // --- Optional GPU Rendition Diagnostic (browserA stays on source track 21!) ---
      if (opts.gpuRendition) {
        const renditionSpec = {
          channel: opts.channel,
          source: opts.av1Track,
          height: 180,
          fps: 15,
          kbps: 600,
        };

        // Permission check 1: unauthenticated & revoked member cannot request a rendition
        const unauthRend = await noiseApiCall({
          baseUrl: upstreamUrl,
          caPem: upstreamCertPem,
          session: null,
          request: { area: 'rendition', command: renditionSpec },
        });
        const revokedRend = await noiseApiCall({
          baseUrl: upstreamUrl,
          caPem: upstreamCertPem,
          session: sessionB,
          request: { area: 'rendition', command: renditionSpec },
        });
        recorder.record(
          'gpu-rendition: unauthenticated and revoked members denied',
          unauthRend.ok === false &&
            unauthRend.error === 'unauthenticated' &&
            revokedRend.ok === false &&
            (revokedRend.error === 'member_removed' || revokedRend.error === 'unauthenticated'),
          { unauthError: unauthRend.error || null, revokedError: revokedRend.error || null }
        );

        // Request rendition as FriendA (initial response may be "starting" or "ready")
        const detection = /rendition_backend_available=true detection_ms=(\d+)/.exec(noiseLogs);
        const requestedAt = performance.now();
        const rend1 = await noiseApiCall({
          baseUrl: upstreamUrl,
          caPem: upstreamCertPem,
          session: sessionA,
          request: { area: 'rendition', command: renditionSpec },
        });
        const r1 = rend1.result || {};
        renditionTrack = typeof r1.track === 'number' ? r1.track : null;
        const r1Ok =
          rend1.ok === true &&
          (r1.status === 'starting' || r1.status === 'ready') &&
          renditionTrack !== null &&
          renditionTrack !== opts.av1Track &&
          r1.source === opts.av1Track &&
          r1.format?.width === 320 &&
          r1.format?.height === 180 &&
          r1.format?.fps === 15 &&
          r1.format?.color === 'sdr';
        recorder.record('gpu-rendition: initial request accepted (starting/ready + format)', r1Ok, {
          status: r1.status || null,
          track: renditionTrack,
          source: r1.source ?? null,
          format: r1.format || null,
          error: rend1.error || null,
        });
        if (!r1Ok) {
          throw new Error(`Rendition request failed: ${rend1.error || JSON.stringify(r1)}`);
        }

        // Repeated call with same settings must return the same track
        const viewerSession = sessionD || sessionA;
        const rend2 = await noiseApiCall({
          baseUrl: upstreamUrl,
          caPem: upstreamCertPem,
          session: viewerSession,
          request: { area: 'rendition', command: renditionSpec },
        });
        const r2 = rend2.result || {};
        recorder.record(
          'gpu-rendition: repeated call with same settings returns same track',
          rend2.ok === true && r2.track === renditionTrack && r2.source === opts.av1Track,
          { firstTrack: renditionTrack, repeatTrack: r2.track ?? null, repeatStatus: r2.status || null }
        );

        // Poll until rendition reports status === "ready"
        const rendReady = await waitForCondition(
          async () => {
            if (probeExited()) {
              return { matched: false, exitedEarly: true, exitCode: codecProbeProc?.exitCode ?? null };
            }
            const res = await noiseApiCall({
              baseUrl: upstreamUrl,
              caPem: upstreamCertPem,
              session: viewerSession,
              request: { area: 'rendition', command: renditionSpec },
            });
            if (!res.ok) {
              return { matched: false, failed: true, error: res.error };
            }
            const status = res.result?.status;
            return {
              matched: status === 'ready' && res.result?.track === renditionTrack,
              status,
              track: res.result?.track,
              format: res.result?.format,
            };
          },
          { timeoutMs: 40000, intervalMs: 250, label: 'rendition ready' }
        );
        recorder.record('gpu-rendition: worker transitioned to ready', rendReady.matched, {
          initialStatus: r1.status,
          finalStatus: rendReady.status || null,
          track: rendReady.track ?? renditionTrack,
          elapsedMs: rendReady.elapsedMs,
          requestToReadyMs: Math.round(performance.now() - requestedAt),
          detectionFinishedBeforeRequest: Boolean(detection),
          hardwareDetectionMs: detection ? Number(detection[1]) : null,
          error: rendReady.error || null,
          exitedEarly: rendReady.exitedEarly || false,
        });
        if (!rendReady.matched) {
          throw new Error(`Rendition did not become ready: ${JSON.stringify(rendReady)}`);
        }

        // Second watch-only browser (FriendD on browserB) subscribes to derived rendition track (AV1 recvonly)
        await browserB.callHarness('initSession', {
          profile: 'friendB',
          publish: [],
          watch: [{ kind: 'video', track: renditionTrack, codec: 'av1' }],
        });
        const offerRend = await browserB.callHarness('createCompleteOffer', { iceGatherTimeoutMs: 5000 });

        // Permission check 2: revoked FriendB cannot watch either source track or derived rendition track
        const revokedWatch = await noiseApiCall({
          baseUrl: upstreamUrl,
          caPem: upstreamCertPem,
          session: sessionB,
          request: {
            area: 'rtc',
            command: { channel: opts.channel, sdp: offerRend.sdp, tracks: offerRend.tracks },
          },
        });
        recorder.record(
          'gpu-rendition: revoked member denied watching rendition track',
          revokedWatch.ok === false &&
            (revokedWatch.error === 'member_removed' || revokedWatch.error === 'unauthenticated'),
          { error: revokedWatch.error || null }
        );

        const sigRend = await browserB.callHarness('signalNoise', {
          endpoint: '/api/v1/request',
          session: viewerSession,
          channel: opts.channel,
          sdp: offerRend.sdp,
          tracks: offerRend.tracks,
        });
        const connRend = sigRend.ok
          ? await browserB.callHarness('waitForConnected', 12000)
          : { connected: false, connectionState: 'signaling_failed' };
        recorder.record(
          'gpu-rendition: second watch-only browser connected to derived AV1 track',
          sigRend.ok && connRend.connected,
          {
            track: renditionTrack,
            answerCodecs: sigRend.answerSummary?.mediaSections?.[0]?.codecs || [],
            connectionState: connRend.connectionState,
            error: sigRend.error || null,
          }
        );
        if (!sigRend.ok || !connRend.connected) {
          throw new Error(`Rendition browser failed to connect: ${sigRend.error || connRend.connectionState}`);
        }

        const firstPicture = await waitForCondition(async () => {
          const peer = await browserB.callHarness('getPeerState');
          return { matched: peer.presentedVideoSizes.some(([w, h]) => w === 320 && h === 180) };
        }, { timeoutMs: 5000, intervalMs: 100, label: 'first rendition picture' });
        recorder.record('gpu-rendition: first picture after connecting', firstPicture.matched, {
          elapsedMs: firstPicture.elapsedMs,
          requestToObservedPictureMs: Math.round(performance.now() - requestedAt),
        });
        const sampleStart = performance.now();
        const [dualOrig, dualRend] = await Promise.all([
          browserA.callHarness('sampleMedia', { durationMs: opts.sampleMs, pollMs: 150 }),
          browserB.callHarness('sampleMedia', { durationMs: opts.sampleMs, pollMs: 150 }),
        ]);

        const origCheck = checkAdvancingAv1Sample(dualOrig, {
          expectedWidth: expectedSrcWidth,
          expectedHeight: expectedSrcHeight,
        });
        const rendCheck = checkAdvancingAv1Sample(dualRend, {
          expectedWidth: 320,
          expectedHeight: 180,
        });
        const receivedKbps = Math.round(
          (8 * (rendCheck.vid?.bytesReceivedDelta || 0)) / (performance.now() - sampleStart)
        );
        const expectedRenditionKbps = Math.max(
          50,
          computeExpectedRenditionKbps(
            renditionSpec.kbps,
            opts.liveNativeShare ? expectedSrcKbps : null,
            effectiveVideoBudgetKbps
          )
        );
        // The deterministic high-motion fixture exercises CBR. This catches an
        // encoder using the 90 kHz RTP clock as its nominal frame rate.
        recorder.record(
          'gpu-rendition: delivered bitrate for the moving fixture',
          receivedKbps > Math.min(renditionSpec.kbps, expectedRenditionKbps) * 0.4 &&
            receivedKbps < renditionSpec.kbps * 1.8,
          {
            requestedKbps: renditionSpec.kbps,
            expectedEffectiveKbps: expectedRenditionKbps,
            receivedKbps,
          }
        );

        recorder.record(
          'gpu-rendition: second browser decodes advancing 320x180 AV1 rendition',
          rendCheck.advancing,
          rendCheck.details
        );

        recorder.record(
          `gpu-rendition: original viewer still advances at native ${expectedSrcWidth}x${expectedSrcHeight} AV1`,
          origCheck.advancing,
          origCheck.details
        );
      }

      // Sign out native publisher BEFORE closing viewers so we verify live release of
      // the native source (and any derived rendition) while viewers are attached.
      let signOutOk = true;
      let signOutError = null;
      if (nativeSession !== sessionA) {
        const signOutRes = await noiseApiCall({
          baseUrl: upstreamUrl,
          caPem: upstreamCertPem,
          session: nativeSession,
          request: { area: 'account', command: { op: 'sign_out' } },
        });
        signOutOk = Boolean(signOutRes.ok);
        signOutError = signOutRes.error || null;
      }
      let exitedOnRevoke = null;
      if (opts.liveNativeShare && nativeSession !== sessionA) {
        exitedOnRevoke = await waitForChildExit(codecProbeProc, Math.min(opts.closeTimeoutMs, 6000));
      }
      const probeStopped = exitedOnRevoke || (await stopChildProcess(codecProbeProc));
      codecProbeProc = null;

      const tracksCleared = await waitForCondition(
        async () => {
          const res = await noiseApiCall({
            baseUrl: upstreamUrl,
            caPem: upstreamCertPem,
            session: sessionA,
            request: { area: 'presence', command: { channel: opts.channel } },
          });
          const trackIds = (res.result?.tracks || []).map((t) => t.track);
          const srcGone = !trackIds.includes(opts.av1Track);
          const rendGone = renditionTrack === null || !trackIds.includes(renditionTrack);
          return { matched: res.ok && srcGone && rendGone, tracks: trackIds };
        },
        { timeoutMs: nativeSession !== sessionA ? 8000 : 18000, intervalMs: 200, label: 'AV1 source+rendition cleared' }
      );
      recorder.record(
        renditionTrack !== null
          ? 'gpu-rendition: source sign_out releases both source and rendition tracks'
          : opts.liveNativeShare
            ? 'live-native-share: publisher sign_out stops share-live and frees track in presence'
            : 'native-av1: publisher stop/sign_out frees track in presence',
        signOutOk && probeStopped && tracksCleared.matched,
        {
          signOutOk,
          ...(signOutError ? { signOutError } : {}),
          ...(exitedOnRevoke !== null ? { exitedOnRevoke } : {}),
          probeStopped,
          sourceTrack: opts.av1Track,
          renditionTrack,
          remainingTracks: tracksCleared.tracks || [],
          elapsedMs: tracksCleared.elapsedMs,
        }
      );

      if (opts.gpuRendition && renditionTrack !== null) {
        await new Promise((r) => setTimeout(r, 600));
        const [postOrig, postRend] = await Promise.all([
          browserA.callHarness('sampleMedia', { durationMs: 1200, pollMs: 200 }),
          browserB.callHarness('sampleMedia', { durationMs: 1200, pollMs: 200 }),
        ]);
        const postOrigFrames = activeInbound(postOrig, 'video')?.framesDecodedDelta || 0;
        const postRendFrames = activeInbound(postRend, 'video')?.framesDecodedDelta || 0;
        recorder.record(
          'gpu-rendition: both viewers stop receiving frames after source sign_out',
          postOrigFrames === 0 && postRendFrames === 0,
          { postOrigFrames, postRendFrames }
        );
      } else if (opts.liveNativeShare) {
        await new Promise((r) => setTimeout(r, 600));
        const postOrig = await browserA.callHarness('sampleMedia', { durationMs: 1200, pollMs: 200 });
        const postOrigFrames = activeInbound(postOrig, 'video')?.framesDecodedDelta || 0;
        recorder.record(
          'live-native-share: viewer stops receiving frames after publisher sign_out',
          postOrigFrames === 0,
          { postOrigFrames }
        );
      }

      await browserA.callHarness('closePeer');
      await browserB.callHarness('closePeer');
    }
  } catch (err) {
    recorder.record('gateway-integration: unexpected error', false, {
      error: err.message,
      serverLogsTail: noiseLogs ? noiseLogs.slice(-600) : null,
    });
  } finally {
    if (codecProbeProc) {
      await stopChildProcess(codecProbeProc);
    }
    const profileResults = [];
    for (const b of [browserA, browserB, browserC]) {
      if (b) {
        const res = await b.close();
        profileResults.push(res.profileRemoved);
      }
    }
    cleanupSummary.profilesRemoved = profileResults.every(Boolean);
    if (opts.threeShares && process.env.NOISE_RTC_DIAG === '1') {
      // Only numeric counters and known repair reasons from the test relay.
      for (const line of noiseLogs.split(/\r?\n/)) {
        if (/^RTC_(?:DIAG|AUDIO|STEP)(?: [a-zA-Z_]+=-?[0-9]+)+$/.test(line) ||
            /^RTC_REPAIR track=\d+ age_ms=\d+ cause=(Connected|Browser|OrderGap|Retry|Shed|Burst|Refused)$/.test(line)) {
          console.error(line);
        }
      }
    }

    if (harnessServer) {
      await harnessServer.close();
    }
    if (container) {
      try { container.close(); } catch { cleanupSummary.serverStopped = false; }
    } else if (noiseProc) {
      cleanupSummary.serverStopped = await stopChildProcess(noiseProc);
    }

    for (let i = 0; i < 10; i++) {
      try {
        fs.rmSync(workDir, { recursive: true, force: true });
        break;
      } catch {
        await new Promise((r) => setTimeout(r, 200));
      }
    }
    cleanupSummary.workDirRemoved = !fs.existsSync(workDir);
    recorder.record(
      'cleanup: server stopped, browser profiles & private state removed',
      cleanupSummary.serverStopped && cleanupSummary.profilesRemoved && cleanupSummary.workDirRemoved,
      cleanupSummary
    );
  }
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    printHelp();
    process.exit(0);
  }
  validateOptions(opts);

  const recorder = createRecorder(opts.json);
  const installed = listInstalledBrowsers();
  if (!opts.json) {
    console.log(
      `Installed browsers: ${installed.map((b) => `${b.name} (${b.path})`).join(', ') || 'none'}`
    );
  }

  if (opts.selfTest) {
    const targets =
      opts.browser === 'both'
        ? installed.map((b) => b.name)
        : [opts.browser];
    if (targets.length === 0) {
      throw new Error('No installed Chromium/Edge browsers found');
    }
    for (const target of targets) {
      await runSelfTestForBrowser(target, opts, recorder);
    }
  } else if (opts.browser === 'both') {
    const targets = installed.map((b) => b.name);
    if (targets.length === 0) {
      throw new Error('No installed Chromium/Edge browsers found');
    }
    for (const target of targets) {
      await runGatewayIntegration({ ...opts, browser: target }, recorder);
    }
  } else {
    await runGatewayIntegration(opts, recorder);
  }

  const passed = recorder.allPassed();
  if (opts.json) {
    console.log(JSON.stringify({ ok: passed, mode: opts.selfTest ? 'self-test' : 'gateway', steps: recorder.steps }, null, 2));
  } else {
    const passCount = recorder.steps.filter((s) => s.passed).length;
    console.log(`\nResult: ${passed ? 'PASS' : 'FAIL'} (${passCount}/${recorder.steps.length} checks passed)`);
  }
  process.exit(passed ? 0 : 1);
}

function isMainModule() {
  if (!process.argv[1]) return false;
  try {
    const a = fs.realpathSync(process.argv[1]);
    const b = fs.realpathSync(fileURLToPath(import.meta.url));
    return process.platform === 'win32' ? a.toLowerCase() === b.toLowerCase() : a === b;
  } catch {
    const a = path.resolve(process.argv[1]);
    const b = path.resolve(fileURLToPath(import.meta.url));
    return process.platform === 'win32' ? a.toLowerCase() === b.toLowerCase() : a === b;
  }
}

if (isMainModule()) {
  main().catch((err) => {
    console.error(`Fatal: ${err.message}`);
    process.exit(1);
  });
}
