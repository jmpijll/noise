// Developer harness for the browser client (UX work package 0).
//
//   node scripts/dev-ui.mjs [--binary path] [--port 5174] [--seed demo|empty] [--voice] [--keep]
//                          [--fixture voice|streaming|threads | --preview-host] [--sw]
//
// Starts a throwaway native host from a built noise-server, seeds the mockup's
// demo server (After Hours) through the public API, and runs a loopback proxy
// that serves /client/* and /offline.mjs straight from src/browser and assets/
// so a reload shows edited files without rebuilding the server. Every other
// request goes to the host unchanged. The host only accepts the proxy's origin
// through its normal NOISE_WEB_ORIGINS allowlist.
//
// Sign-in: the printed /__dev/signin#<pin>.<token> link stores the member's
// session in this browser exactly as a redeemed invite does (localStorage
// noise.web.guest.v1 plus the tab's noise.web.session.v1), then opens /client/.
// The token travels only in the URL fragment, which the browser never sends.
//
// --voice launches headless Chromium members (Mara, Jules, Theo) that join the
// Lounge with generated audio; Mara also goes live with a generated game picture.
//
// --fixture threads seeds the mockup's thread and pin through the host and
// puts a thin browser-test transport in the proxy (feature masking, held or
// refused requests, a request log); see scripts/dev-fixture-threads.mjs.
//
// Import startDevUi() to embed the harness (scripts/ui-shots.mjs does).
import { bridgeScript, streamingFixture } from './dev-fixture-streaming.mjs';
import { fixtureStatus, seedVoiceHistory, voicePreviewFixture, watchRelay } from './dev-fixture-voice.mjs';
import { execFileSync, spawn } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import { once } from 'node:events';
import { DatabaseSync } from 'node:sqlite';
import { fileURLToPath } from 'node:url';
import { launchBrowser } from './browser/cdp.mjs';
import { threadsFixture } from './dev-fixture-threads.mjs';
import { pickFreeTcpPort, pickFreeUdpPort, pickLocalRtcIp } from './test-browser-media.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
export const SESSION_FILE = path.join(ROOT, 'target', 'dev-ui', 'session.json');
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const exe = process.platform === 'win32' ? '.exe' : '';

// ---------------------------------------------------------------- demo data
// Keys are stable handles used by scripts; `name` is the display name.
// Join order fixes member ids, and the client's default portrait is
// (member_id - 1) % 4, so Jamie, Mara, Jules and Theo get the mockup's p0..p3.
export const DEMO = {
  server: 'After Hours',
  members: [
    { key: 'jamie', name: 'Jamie', owner: true, username: 'jamie' },
    { key: 'mara', name: 'Mara' },
    { key: 'jules', name: 'Jules', moderator: true },
    { key: 'theo', name: 'Theo', online: true },
    { key: 'rik', name: 'Rik', avatar: ['RK', '#4b3b8f'], online: true },
    { key: 'sanne', name: 'Sanne', avatar: ['SN', '#2f5d50'] },
    { key: 'obi', name: 'Obi', avatar: ['OB', '#6a3b3b'] },
    { key: 'noor', name: 'Noor', avatar: ['NO', '#5a4a2a'] },
    { key: 'bram', name: 'Bram', avatar: ['BR', '#2a4a6a'] },
  ],
  sections: { text: 'Text channels', voice: 'Voice channels' },
  // general (id 1) and the default voice room (id 2) exist on every new host;
  // the demo renames room 2 to Lounge in its own database (renameDefaultRoom),
  // so the voice list reads as in the mockup. Product defaults are unchanged.
  defaultRoom: { key: 'lounge', name: 'Lounge' },
  topics: { general: 'Game nights, builds and everything in between' },
  channels: [
    { key: 'clips', name: 'clips', kind: 'text' },
    { key: 'devBuilds', name: 'dev-builds', kind: 'text' },
    { key: 'lfg', name: 'lfg', kind: 'text' },
    { key: 'announcements', name: 'announcements', kind: 'text' },
    { key: 'squad', name: 'Squad up', kind: 'voice' },
    { key: 'mods', name: 'Mods only', kind: 'voice', private: true, role: 'Mods', roleColor: '#E67E22', roleMembers: ['jamie', 'jules'] },
  ],
  // Extra roles below the built-in Moderator, for the Roles & permissions page:
  // coloured, holding members, with no permission beyond @everyone's.
  roles: [{ name: 'Regulars', color: '#3BA55D', members: ['theo', 'rik'] }],
  // Posted in this order; the host stamps each with its own clock.
  messages: [
    { ch: 'announcements', by: 'jamie', body: 'Server maintenance on Sunday at 10:00. Expect about 15 minutes of downtime.' },
    { ch: 'lfg', by: 'theo', body: 'anyone up for Starfall co-op after 21:00?' },
    { ch: 'clips', by: 'rik', body: 'clip from last night, the boss phase at 2:14 is wild' },
    { ch: 'clips', by: 'sanne', body: 'that dodge 😂' },
    { ch: 'devBuilds', by: 'jules', body: '@Jamie nightly 1.4.5-dev.3 is up: str0m TWCC fixes and H.264 level 5.2' },
    { ch: 'devBuilds', by: 'mara', body: 'testing it on the dual-GPU rig tonight, @Jamie want the logs?' },
    { dm: ['mara', 'jamie'], by: 'mara', body: 'sent you my 1440p120 preset, try it before the stream?' },
    { ch: 'lounge', by: 'mara', body: 'ok this is the new build, 4K60 AV1. tell me if it stutters' },
    { ch: 'lounge', by: 'jules', body: 'smooth here. the sky used to look like stairs' },
    { ch: 'lounge', by: 'theo', body: 'banding is GONE on the sky gradient' },
    { ch: 'lounge', by: 'theo', body: 'what bitrate is that?' },
    { ch: 'lounge', by: 'mara', body: 'auto, hovering ~24 Mbps. press S on the stream for the full numbers' },
    { ch: 'general', by: 'mara', body: "patch notes for tonight's build are up, the new capture path is **so** much smoother" },
    {
      key: 'maraGraph', ch: 'general', by: 'mara', body: "here's the frame-time graph from my run", file: 'frametime-run3.png',
      reactions: { '🔥': ['jamie', 'jules', 'theo'], '👀': ['rik'] },
    },
    {
      ch: 'general', by: 'jules',
      body: 'config that fixed my stutter, for anyone on dual GPU:\n```toml\n# Settings → Streaming (browser)\ncodec = "auto"  # hardware AV1, then H.264, VP9, VP8\nfps   = 60\n```',
    },
    {
      key: 'theoAsk', ch: 'general', by: 'theo',
      body: '@Jamie can you stream the 4K build in Lounge? want to see if banding is gone',
      edit: '@Jamie can you stream the 4K build in Lounge? want to see if the banding is gone',
    },
    // Late: posted once the voice members are up, so Mara's go-live row (the
    // host posts it when her stream starts) sits above Jamie's reply.
    { late: true, ch: 'general', by: 'jamie', replyTo: 'theoAsk', body: 'yep, joining after Mara. `Ctrl K` → `lo` → `Enter` gets you to Lounge' },
  ],
  // Jamie last read #general up to Mara's graph, so NEW sits above Jules.
  // Host read markers (work package 4): #lfg and the Lounge's chat are read,
  // #clips and #dev-builds (two @Jamie mentions) are not, #announcements is
  // muted, and Mara's DM waits (the rail's DM badge).
  readUpTo: { by: 'jamie', ch: 'general', key: 'maraGraph' },
  readAll: { by: 'jamie', ch: ['lfg', 'lounge'] },
  muted: { by: 'jamie', ch: ['announcements'] },
  typing: { by: 'rik', ch: 'general' },
  // Jamie joins from the app (ui-shots) after the bots, and the host lists
  // voice members in join order, so the Lounge reads Mara / Jules / Jamie.
  // Jules joins listen-only, so the row shows "No mic published".
  voice: { room: 'lounge', members: ['mara', 'jules'], streamer: 'mara', noMic: ['jules'] },
  // Server health (work package 12): how the demo host says it is deployed,
  // its upload (an 81 Mbps video budget after the 10 % reserve), and 24 h of
  // video payload in the shape of the mockup's chart ([fraction of the day
  // from 24 h ago to now, Mbps]), written before the host starts.
  health: {
    env: { NOISE_DEPLOYMENT: 'compose:server:../host.env', NOISE_IMAGE_REF: 'ghcr.io/jmpijll/noise:1.4.4', NOISE_SERVER_UPLOAD_KBPS: '90000' },
    curve: [[0, 57], [0.04, 51], [0.08, 40], [0.13, 16], [0.17, 4], [0.25, 1.5], [0.33, 1.5], [0.42, 3], [0.5, 4.5], [0.58, 7.5],
      [0.67, 10], [0.75, 13], [0.83, 25], [0.89, 51], [0.94, 72], [0.97, 78], [1, 49]],
  },
  // What the mockup shows that this host cannot express yet.
  notSeeded: [
    'Server icon (the rail shows the initials "AH"; an owner can upload one in Settings → Overview)',
    'Mockup clock times (20:14 … 20:39): the host stamps messages with its own clock',
    'Threads ("3 replies") and pinned messages (seeded only with --fixture threads)',
    'Member activity and idle ("Playing Starfall", "Idle · 12 min"); Jules shows "no mic published" (remote mute arrives with work package 7)',
    'Other servers on the rail (LAN Crew, Build Club)',
    'The game on go-live rows ("· Starfall"): the host knows the codec and size, not what is shared; the voice member streams a test pattern',
  ],
};

// ------------------------------------------------------------ tiny PNG/RGBA
function pngEncode(width, height, rgba) {
  const raw = Buffer.alloc((width * 4 + 1) * height);
  for (let y = 0; y < height; y++) rgba.copy(raw, y * (width * 4 + 1) + 1, y * width * 4, (y + 1) * width * 4);
  const chunk = (type, data) => {
    const len = Buffer.alloc(4);
    len.writeUInt32BE(data.length);
    const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(zlib.crc32(body) >>> 0);
    return Buffer.concat([len, body, crc]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; ihdr[9] = 6; ihdr[10] = 0; ihdr[11] = 0; ihdr[12] = 0;
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr), chunk('IDAT', zlib.deflateSync(raw)), chunk('IEND', Buffer.alloc(0)),
  ]);
}
const hex = (c) => [1, 3, 5].map((i) => parseInt(c.slice(i, i + 2), 16));
function canvas(w, h, bg) {
  const px = Buffer.alloc(w * h * 4);
  const [r, g, b] = hex(bg);
  for (let i = 0; i < w * h; i++) px.set([r, g, b, 255], i * 4);
  const blend = (x, y, [cr, cg, cb], a = 1) => {
    x = Math.round(x); y = Math.round(y);
    if (x < 0 || y < 0 || x >= w || y >= h) return;
    const i = (y * w + x) * 4;
    px[i] = px[i] * (1 - a) + cr * a; px[i + 1] = px[i + 1] * (1 - a) + cg * a; px[i + 2] = px[i + 2] * (1 - a) + cb * a;
  };
  return { w, h, px, blend };
}
// Initials avatars (32 × 32 RGBA), drawn once per seed in headless Chromium
// with the client's own Figtree, so they read as clean bold initials.
async function initialsAvatars(h, list) {
  // The media peers may target a specific GPU. Seed artwork always uses software.
  const launching = launchBrowser({ label: 'dev-ui-avatars', disableGpu: true, adapter: null, profileRoot: h.profiles });
  h.launching.add(launching);
  let b;
  try { b = await launching; } finally { h.launching.delete(launching); }
  try {
    await b.navigate(h.origin + '/client/');
    return await b.evaluate(`(async () => {
      const face = new FontFace('SeedFigtree', 'url(/client/Figtree-Variable.woff2)', { weight: '100 900' });
      await face.load();
      document.fonts.add(face);
      const mono = new FontFace('SeedMono', 'url(/client/JetBrainsMono-Regular.woff2)', { weight: '400' });
      await mono.load();
      document.fonts.add(mono);
      const out = {};
      // The mockup's frame-time attachment (420 × 140, drawn at 2×) with its
      // legend: "frame time · ms", native and browser.
      {
        const c = document.createElement('canvas');
        c.width = 840;
        c.height = 280;
        const g = c.getContext('2d');
        g.scale(2, 2);
        g.fillStyle = '#0e0e10';
        g.fillRect(0, 0, 420, 140);
        g.strokeStyle = 'rgba(255,255,255,.06)';
        g.lineWidth = 1;
        for (const y of [35, 70, 105]) { g.beginPath(); g.moveTo(0, y); g.lineTo(420, y); g.stroke(); }
        const line = (pts, colour, alpha) => {
          g.globalAlpha = alpha;
          g.strokeStyle = colour;
          g.lineWidth = 2;
          g.lineJoin = 'round';
          g.beginPath();
          pts.forEach(([x, y], i) => (i ? g.lineTo(x, y) : g.moveTo(x, y)));
          g.stroke();
          g.globalAlpha = 1;
        };
        line([[0,92],[20,90],[40,93],[60,89],[80,91],[100,58],[110,91],[130,90],[150,92],[170,89],[190,91],[210,90],[230,92],[250,89],[270,91],[290,90],[310,93],[330,89],[350,91],[370,90],[390,92],[420,90]], '#ffb562', 0.8);
        line([[0,112],[40,111],[80,112],[120,110],[160,112],[200,111],[240,112],[280,110],[320,112],[360,111],[420,111]], '#3ecf8e', 1);
        g.font = '400 11px SeedMono';
        g.textBaseline = 'alphabetic';
        g.fillStyle = '#8b8b94';
        g.fillText('frame time · ms', 10, 20);
        g.fillStyle = '#3ecf8e';
        g.fillText('● native', 324, 20);
        g.fillStyle = '#ffb562';
        g.fillText('● browser', 324, 36);
        out.chart = c.toDataURL('image/png').split(',')[1];
      }
      for (const [key, text, colour] of ${JSON.stringify(list)}) {
        const c = document.createElement('canvas');
        c.width = c.height = 32;
        const g = c.getContext('2d');
        g.fillStyle = colour;
        g.fillRect(0, 0, 32, 32);
        g.fillStyle = '#ffffff';
        g.font = '700 13px SeedFigtree';
        g.textAlign = 'center';
        g.textBaseline = 'middle';
        g.fillText(text, 16, 16.5);
        let bin = '';
        for (const v of g.getImageData(0, 0, 32, 32).data) bin += String.fromCharCode(v);
        out[key] = btoa(bin);
      }
      return out;
    })()`);
  } finally {
    await b.close().catch(() => {});
  }
}
// The demo's default voice room is Lounge; written before the host starts.
function renameDefaultRoom(state, name) {
  const db = new DatabaseSync(path.join(state, 'noise.sqlite3'));
  try { db.prepare("UPDATE channels SET name = ? WHERE id = 2 AND kind = 'voice'").run(name); } finally { db.close(); }
}
// The demo's 24 h video history (DEMO.health.curve): 96 buckets of 15 min,
// in the host's own table, which it reads back when it starts.
function seedHealthHistory(state, curve, now = Date.now()) {
  const BUCKET = 15 * 60 * 1000;
  const last = Math.floor(now / BUCKET);
  const db = new DatabaseSync(path.join(state, 'noise.sqlite3'));
  try {
    const insert = db.prepare('INSERT OR REPLACE INTO health_egress(bucket, bytes, covered_ms) VALUES (?, ?, ?)');
    for (let i = 0; i < 96; i++) {
      const f = i / 95;
      const k = curve.findIndex(([x]) => x >= f);
      const [[x0, y0], [x1, y1]] = k <= 0 ? [curve[0], curve[0]] : [curve[k - 1], curve[k]];
      const mbps = x1 === x0 ? y0 : y0 + ((y1 - y0) * (f - x0)) / (x1 - x0);
      const covered = i === 95 ? Math.max(1000, now - last * BUCKET) : BUCKET;
      insert.run(last - 95 + i, Math.round((mbps * 1e6 / 8) * (covered / 1000)), covered);
    }
  } finally { db.close(); }
}
// A frame-time chart in the spirit of the mockup's attachment; the seed draws
// the mockup's own (with its legend) in Chromium and uses this as a fallback.
function frameTimePng() {
  const c = canvas(840, 280, '#0e0e10');
  for (const y of [70, 140, 210]) for (let x = 0; x < 840; x++) c.blend(x, y, [255, 255, 255], 0.06);
  const line = (pts, colour, alpha) => {
    for (let i = 1; i < pts.length; i++) {
      const [x0, y0] = pts[i - 1], [x1, y1] = pts[i];
      const steps = Math.ceil(Math.hypot(x1 - x0, y1 - y0));
      for (let s = 0; s <= steps; s++) {
        const x = x0 + ((x1 - x0) * s) / steps, y = y0 + ((y1 - y0) * s) / steps;
        for (let dy = -2; dy <= 2; dy++) for (let dx = -2; dx <= 2; dx++)
          if (dx * dx + dy * dy <= 4) c.blend(x + dx, y + dy, hex(colour), alpha);
      }
    }
  };
  const browser = [], native = [];
  for (let x = 0; x <= 840; x += 40) {
    browser.push([x, x === 200 ? 116 : 180 + ((x / 40) % 3) * 3 - 3]);
    native.push([x, 222 + ((x / 40) % 2) * 2]);
  }
  line(browser, '#ffb562', 0.8);
  line(native, '#3ecf8e', 1);
  return pngEncode(840, 280, c.px);
}

// ------------------------------------------------------------ static assets
// Mirror const ASSETS in src/web/assets.rs so new client files are picked up
// automatically when a later work package adds them there; and its build
// addressing (the host contract in docs/ux-hillclimb/IMPLEMENTATION.md, work
// package 13: CLIENT_CSP, BUILD_PREFIX, BUILD_META; see shellBuild). Until
// web/assets.rs defines those constants, the harness uses the contract's values
// (the page's CSP as web/assets.rs serves it now, plus the inline script's hash).
const CONTRACT = {
  prefix: '/client/v/',
  meta: '<meta name="noise-build" content="">',
  manifest: '/client/manifest.webmanifest',
};
export function assetMap() {
  const webDir = path.join(ROOT, 'src', 'web');
  const src = fs.readFileSync(path.join(webDir, 'assets.rs'), 'utf8');
  const body = /const ASSETS: &\[\(&str, &str, &\[u8\]\)\] = &\[([\s\S]*?)\];/.exec(src)?.[1] ?? '';
  const map = new Map();
  const re = /\(\s*"(\/[^"]*)",\s*"([^"]+)",\s*include_bytes!\(\s*"([^"]+)"\s*\)\s*,?\s*\)/g;
  // NOISE_DEV_CLIENT_ROOT: serve the client's files (src/browser/...) from
  // another copy of src/ (a snapshot, to show a new check failing on it).
  const clientRoot = process.env.NOISE_DEV_CLIENT_ROOT;
  // include_bytes! paths are relative to src/web/ (the file holding the table).
  for (const [, route, mime, include] of body.matchAll(re)) {
    const file = path.relative(path.join(ROOT, 'src'), path.resolve(webDir, include)).split(path.sep).join('/');
    map.set(route, { mime, file: clientRoot && file.startsWith('browser/') ? path.join(clientRoot, file) : path.join(ROOT, 'src', file) });
  }
  if (!map.has('/client/')) throw Error('Could not read the asset table from src/web/assets.rs');
  const entries = (body.match(/include_(?:bytes|str)!/g) ?? []).length;
  if (entries !== map.size) throw Error(`Could not read every entry of ASSETS in src/web/assets.rs (${map.size} of ${entries})`);
  const csp = /const CLIENT_CSP: &str =\s*"([^"]+)"/.exec(src)?.[1]
    ?? /parts\.uri\.path\(\) == "\/client\/"[\s\S]*?from_static\(\s*"([^"]+)"/.exec(src)?.[1]?.replace("script-src 'self'", "script-src 'self' {fallback}");
  const prefix = /const BUILD_PREFIX: &str = "([^"]+)"/.exec(src)?.[1] ?? CONTRACT.prefix;
  const meta = /const BUILD_META: &str = r#"(.*)"#;/.exec(src)?.[1] ?? CONTRACT.meta;
  const manifest = /const MANIFEST_PATH: &str = "([^"]+)"/.exec(src)?.[1] ?? CONTRACT.manifest;
  if (!csp?.includes('{fallback}')) throw Error('Could not read the client page CSP from src/web/assets.rs');
  const shell = [...map.keys()];
  return { map, shell, csp, prefix, meta, manifest };
}

// manifest.webmanifest as served (src/web/assets.rs, rewrite_manifest): every
// string equal to a shell file other than the page (icons, screenshots,
// shortcut icons, at any depth) at this build's address, the install
// identity (any `id`, `start_url` and `scope` key) unchanged. Written as
// serde_json::to_vec writes it: compact, object keys in byte order (its
// map is a BTreeMap), the same string escapes as JSON.stringify. Floats
// would print differently (1.0 against 1), so the manifest has none.
const MANIFEST_KEEP = new Set(['id', 'start_url', 'scope']);
const byteOrder = (a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b));
export function rewriteManifest(source, version, files, prefix = CONTRACT.prefix) {
  const shell = new Set(files.filter((route) => route !== '/client/'));
  const value = JSON.parse(Buffer.isBuffer(source) ? source.toString('utf8') : source);
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw Error('the client manifest must be a JSON object');
  const write = (v, keep = false) => {
    if (Array.isArray(v)) return '[' + v.map((x) => write(x)).join(',') + ']';
    if (v && typeof v === 'object') {
      return '{' + Object.keys(v).sort(byteOrder).map((k) => JSON.stringify(k) + ':' + write(v[k], MANIFEST_KEEP.has(k))).join(',') + '}';
    }
    if (typeof v === 'number' && !Number.isSafeInteger(v)) throw Error('the client manifest has a number serde_json writes differently: ' + v);
    if (typeof v === 'string' && !keep && shell.has(v)) return JSON.stringify(prefix + version + v);
    return JSON.stringify(v);
  };
  return Buffer.from(write(value));
}
const BASE_HEADERS = {
  'cache-control': 'no-store',
  'x-content-type-options': 'nosniff',
  'referrer-policy': 'no-referrer',
  'content-security-policy': "default-src 'none'; frame-ancestors 'none'",
  'cross-origin-resource-policy': 'same-origin',
};
const SIGNIN_PAGE = `<!doctype html><meta charset="utf-8"><title>Noise dev sign-in</title>
<p>Signing in…</p><script>
// Dev harness only: store a member session the way a redeemed invite does, then open the client.
const [pin, token] = location.hash.slice(1).split('.');
history.replaceState(null, '', location.pathname);
if (/^[0-9a-f]{64}$/.test(pin) && /^[A-Za-z0-9_-]{43,}$/.test(token)) {
  // Read markers are on the host (seeded with mark_read).
  localStorage.setItem('noise.web.guest.v1', JSON.stringify({ token, pin, digest: 'dev-ui' }));
  sessionStorage.setItem('noise.web.session.v1', JSON.stringify({ token, pin }));
  // The server name comes from the host (set_server_profile); no device alias.
  localStorage.removeItem('noise.serverAlias.v1');
  location.replace('/client/');
} else document.body.textContent = 'This sign-in link is incomplete.';
</script>`;

// The service worker (src/web/assets.rs, service_worker()): sw.js after the line
// that names the shell, versioned by a digest of the files on disk, so an
// edit installs a new version as a new build would (work package 13). It is
// off unless asked for (--sw, { serviceWorker: true } or NOISE_DEV_SW=1): a
// cached shell keeps showing the old files until Reload. Off, the harness
// answers with a worker that removes itself and any shell a run with --sw
// left in the browser profile, so reloading shows edits again.
//
// Retiring takes effect on the first load after switching: the old worker
// still answers that navigation from its cache, so once this one has taken
// over, removed the shells and unregistered, it loads each open page again
// from the network. Only when it found a shell to remove: the page it loads
// registers this worker again, which then finds none and only unregisters,
// so it never loops.
const RETIRE_WORKER = `// dev-ui without --sw: no service worker; remove one left by an earlier run.
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (event) => event.waitUntil((async () => {
  let found = false;
  for (const name of await caches.keys()) {
    if (name.startsWith('noise-shell-')) { found = true; await caches.delete(name); }
  }
  if (found) await self.clients.claim();
  const pages = found ? await self.clients.matchAll({ type: 'window' }) : [];
  await self.registration.unregister();
  for (const page of pages) await page.navigate(page.url).catch(() => {});
})()));
`;
// The build the files on disk make (src/web/assets.rs, fn build): its version, a
// digest of every file as this release serves it, of the worker and of the
// salt; the page with each shell file at this build's address
// (BUILD_PREFIX + version + path) and BUILD_META naming it; the manifest
// with its asset URLs at that address (rewriteManifest); the page's CSP,
// allowing its inline script by hash; and the worker script, whose hashes
// are of the files as served. Kept until a file, the salt or the release
// changes.
let lastBuild = { key: '', build: null };
export async function shellBuild(table, worker) {
  const { map, csp, prefix, meta, manifest = CONTRACT.manifest } = table;
  const files = table.shell ?? [...map.keys()];
  const source = path.join(ROOT, 'src', 'browser', 'sw.js');
  const stats = await Promise.all([...files.map((route) => map.get(route).file), source].map((file) => fsp.stat(file)));
  const key = JSON.stringify([files, stats.map((s) => [s.mtimeMs, s.size]), worker.salt, worker.release, csp, prefix, meta, manifest]);
  if (lastBuild.key === key) return lastBuild.build;
  const hash = createHash('sha256');
  const bodies = new Map();
  for (const route of files) {
    const asset = map.get(route);
    const data = await assetBody(asset, worker);
    bodies.set(route, data);
    hash.update(route + '\0' + asset.mime + '\0');
    hash.update(data);
  }
  const script = await fsp.readFile(source, 'utf8');
  hash.update(script);
  hash.update(worker.salt);
  const version = hash.digest('hex').slice(0, 16);
  let page = bodies.get('/client/').toString('utf8');
  for (const route of files) if (route !== '/client/') page = page.replaceAll(`"${route}"`, `"${prefix}${version}${route}"`);
  page = page.replace(meta, `<meta name="noise-build" content="${version}">`);
  bodies.set('/client/', Buffer.from(page));
  if (bodies.has(manifest)) bodies.set(manifest, rewriteManifest(bodies.get(manifest), version, files, prefix));
  const start = page.indexOf('<script>') + '<script>'.length;
  const inline = page.slice(start, page.indexOf('</script>', start)).replace(/\r\n?/g, '\n');
  const sha = (data) => createHash('sha256').update(data);
  const hashes = Object.fromEntries(files.map((route) => [route, sha(bodies.get(route)).digest('hex')]));
  const build = {
    version, files, bodies,
    csp: csp.replace('{fallback}', `'sha256-${sha(inline).digest('base64')}'`),
    worker: `self.NOISE_SHELL = ${JSON.stringify({ version, files, hashes })};\n` + script,
  };
  lastBuild = { key, build };
  return build;
}

// A client file as this release serves it: with h.worker.release set, its
// scripts and styles end in a comment naming it, so two releases differ as
// two deployed builds would (the check switches releases mid-install).
async function assetBody(asset, worker) {
  const data = await fsp.readFile(asset.file);
  if (!worker.release || !/javascript|css/.test(asset.mime)) return data;
  return Buffer.concat([data, Buffer.from(`\n/* release ${worker.release} */\n`)]);
}

// Another app's service worker on the same origin (scope /__dev/other/):
// Noise must leave it alone.
const OTHER_WORKER = "self.addEventListener('fetch', () => {});\n";

// One request to the host, body buffered: { status, headers, body }.
function forwardBuffered(upstream, req, body) {
  const target = new URL(upstream);
  return new Promise((resolve, reject) => {
    const forward = http.request({
      host: target.hostname, port: target.port, method: req.method, path: req.url,
      headers: { ...req.headers, host: target.host, 'content-length': String(body.length) },
    }, (up) => {
      const chunks = [];
      up.on('data', (c) => chunks.push(c));
      up.on('end', () => resolve({ status: up.statusCode, headers: up.headers, body: Buffer.concat(chunks) }));
      up.on('error', reject);
    });
    forward.on('error', reject);
    forward.end(body);
  });
}

// getApiHook() → null, or async (command, forward, req) answering one
// /api/v1/request: { status, headers, body } to send, or 'drop' to cut the
// connection (an unreachable host). Only the dev fixtures use it.
function startProxy(port, getUpstream, fixture, worker = { enabled: false, salt: '' }, bridge = null, getApiHook = () => null) {
  const server = http.createServer(async (req, res) => {
    // h.worker.offline: the host is unreachable (every request fails).
    if (worker.offline) { req.socket.destroy(); return; }
    const url = new URL(req.url, 'http://proxy');
    try {
      // The invite fixtures (work package 11) answer first, only when on.
      const hook = url.pathname === '/api/v1/request' && req.method === 'POST' && !url.search ? getApiHook() : null;
      if (hook && getUpstream()) {
        const chunks = [];
        for await (const c of req) chunks.push(c);
        const raw = Buffer.concat(chunks);
        let command = null;
        try { command = JSON.parse(raw.toString('utf8'))?.request?.command ?? null; } catch {}
        const answer = await hook(command, () => forwardBuffered(getUpstream(), req, raw), req);
        if (answer === 'drop') return req.socket.destroy();
        const headers = { ...answer.headers, 'content-length': String(answer.body.length) };
        delete headers['transfer-encoding'];
        res.writeHead(answer.status, headers);
        return res.end(answer.body);
      }
      // A fixture answers API requests itself (forwarding what it does not change).
      // Two kinds: an object with request() (work package 6's threads
      // transport) answers every API request here; a function (the voice and
      // streaming fixtures) is asked below, once the host is known.
      if (typeof fixture?.request === 'function' && url.pathname === '/api/v1/request' && req.method === 'POST') {
        const chunks = [];
        for await (const chunk of req) chunks.push(chunk);
        let body;
        try { body = JSON.parse(Buffer.concat(chunks).toString('utf8')); } catch { body = null; }
        const r = await fixture.request(body, req.headers);
        const out = r.data ? JSON.stringify(r.data) : r.text;
        res.writeHead(r.status, { 'content-type': 'application/json', 'cache-control': 'no-store' });
        return res.end(out);
      }
      if (url.pathname === '/__dev/signin' && req.method === 'GET') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store', 'referrer-policy': 'no-referrer' });
        return res.end(SIGNIN_PAGE);
      }
      if (url.pathname === '/' && req.method === 'GET') {
        res.writeHead(302, { location: '/client/' });
        return res.end();
      }
      // Read the table on every request so new client files work without a restart.
      const table = assetMap();
      if (url.pathname === '/__dev/other/' && req.method === 'GET') {
        // Its own page, without Noise's CSP (which allows no worker here).
        res.writeHead(200, { 'cache-control': 'no-store', 'content-type': 'text/html; charset=utf-8' });
        return res.end('<!doctype html><title>Another app</title>');
      }
      if (url.pathname === '/__dev/other/sw.js' && req.method === 'GET') {
        res.writeHead(200, { ...BASE_HEADERS, 'content-type': 'text/javascript; charset=utf-8' });
        return res.end(OTHER_WORKER);
      }
      // Any `?`, an empty query too, goes to the host, which refuses it.
      const query = req.url.includes('?');
      // The local shell has its own salted version. Forwarding this check
      // to the binary would offer a reload on every development page.
      if (url.pathname === '/client/version.json' && !query && (req.method === 'GET' || req.method === 'HEAD')) {
        const { version:build } = await shellBuild(table, worker);
        const cargo = await fsp.readFile(path.join(ROOT, 'Cargo.toml'), 'utf8');
        const windows = [/^version\s*=\s*"([^"]+)"/m, /^desktop_prerelease\s*=\s*"([^"]*)"/m]
          .map(re => re.exec(cargo)?.[1]).filter(Boolean).join('-');
        res.writeHead(200, {...BASE_HEADERS, 'cache-control':'no-store', 'content-type':'application/json; charset=utf-8'});
        return res.end(req.method === 'HEAD' ? undefined : JSON.stringify({build, windows}));
      }
      if (url.pathname === '/client/sw.js' && !query && (req.method === 'GET' || req.method === 'HEAD')) {
        worker.onAsset?.(url.pathname, req);
        const script = worker.enabled ? (await shellBuild(table, worker)).worker : RETIRE_WORKER;
        res.writeHead(200, {
          ...BASE_HEADERS, 'content-type': 'text/javascript; charset=utf-8',
          'content-security-policy': "default-src 'none'; connect-src 'self'",
        });
        return res.end(req.method === 'HEAD' ? undefined : script);
      }
      // A client file: the page, a file at this build's address (another
      // build's is not found, as on the host) or at its unversioned path.
      const versioned = !query && url.pathname.startsWith(table.prefix);
      const route = !query && (versioned || table.map.has(url.pathname)) && url.pathname;
      if (route && (req.method === 'GET' || req.method === 'HEAD')) {
        // Before the build is read: a check may switch releases here.
        worker.onAsset?.(url.pathname, req);
        const build = await shellBuild(table, worker);
        let file = route;
        if (versioned) {
          const rest = route.slice(table.prefix.length);
          file = rest.startsWith(build.version) ? rest.slice(build.version.length) : '';
          if (file === '/client/' || !table.map.has(file)) {
            res.writeHead(404, { ...BASE_HEADERS, 'content-type': 'application/json' });
            return res.end(req.method === 'HEAD' ? undefined : '{"error":"not_found"}');
          }
        }
        const headers = { ...BASE_HEADERS, 'content-type': table.map.get(file).mime };
        // Which build answered (tests tell builds apart by it): the shell's salt.
        if (worker.enabled) headers['x-noise-dev-build'] = worker.salt;
        if (route === '/client/') headers['content-security-policy'] = build.csp;
        let body = build.bodies.get(file);
        // The streaming fixture's Windows-app bridge (work package 8) runs before shell.js.
        if (bridge && file === '/client/shell.js') body = Buffer.concat([Buffer.from(bridge.replace('__STREAM_FIXTURE_ORIGIN__', JSON.stringify('http://127.0.0.1:' + server.address().port))), body]);
        res.writeHead(200, headers);
        return res.end(req.method === 'HEAD' ? undefined : body);
      }
      // A server can supply data on the simulated local origin, never an
      // executable document, script, worker or frame for the privileged UI.
      if (bridge && (!url.pathname.startsWith('/api/') ||
          ['document','iframe','script','worker','sharedworker','serviceworker'].includes(req.headers['sec-fetch-dest']))) {
        res.writeHead(404,BASE_HEADERS); return res.end();
      }
      const upstream = getUpstream();
      if (!upstream) {
        res.writeHead(503);
        return res.end();
      }
      let payload;
      if (typeof fixture === 'function' && req.method === 'POST' && url.pathname === '/api/v1/request') {
        const chunks = [];
        let size = 0;
        for await (const chunk of req) {
          size += chunk.length;
          if (size > 2 * 1024 * 1024) { res.writeHead(413); return res.end(); }
          chunks.push(chunk);
        }
        payload = Buffer.concat(chunks);
        const body = JSON.parse(payload);
        // A host refusal the fixture passes on keeps the host's own status
        // (409 server_identity_changed, 403 cross_origin_forbidden, …).
        const statuses = new WeakMap();
        const result = await fixture(body, async (area, command, { signal } = {}) => {
          const headers = {...req.headers};
          delete headers.host;
          delete headers['content-length'];
          const forwarded = await fetch(new URL(req.url, upstream), {method:'POST', headers, signal,
            body:JSON.stringify({...body,request:{area,command}})});
          const answer = await forwarded.json();
          if (answer && typeof answer === 'object') statuses.set(answer, forwarded.status);
          return answer;
        });
        if (result) {
          const retry = result.retry_after_ms > 0 ? { 'retry-after': String(Math.ceil(result.retry_after_ms / 1000)) } : {};
          res.writeHead(statuses.get(result) ?? fixtureStatus.get(result) ?? 200, {'content-type':'application/json', 'cache-control':'no-store', ...retry});
          return res.end(JSON.stringify(result));
        }
      }
      const target = new URL(upstream);
      // Forward unchanged (Origin and Sec-Fetch-* included) so the host applies its own checks.
      const forward = http.request({
        host: target.hostname, port: target.port, method: req.method, path: req.url,
        headers: { ...req.headers, host: target.host },
      }, (up) => {
        const headers=bridge ? {...up.headers,'x-content-type-options':'nosniff',
          'content-security-policy':"sandbox; default-src 'none'; frame-ancestors 'none'"} : up.headers;
        res.writeHead(up.statusCode, headers);
        up.pipe(res);
      });
      forward.on('error', () => { if (!res.headersSent) res.writeHead(502); res.end(); });
      res.on('close', () => forward.destroy());
      if (payload) forward.end(payload); else req.pipe(forward);
    } catch (e) {
      if (!res.headersSent) res.writeHead(e.code === 'ENOENT' ? 404 : 500, { 'content-type': 'text/plain' });
      res.end(String(e.message));
    }
  });
  server.listen(port, '127.0.0.1');
  return server;
}

// --------------------------------------------------------------- voice bots
// Installed before every document: generated microphone and game capture.
function deviceStub(opts) {
  return `(${((opts) => {
    window.__noiseBot = true;
    if (opts.streaming) {
      try { localStorage.setItem('noise.web.media.v1', JSON.stringify({codec:'av1',bitrate:25})); } catch {}
      navigator.mediaCapabilities.decodingInfo = async()=> { if (opts.noReport) throw Error('Not reported'); return {supported:true,powerEfficient:true,smooth:true}; };
      // The page's presence client id (its voice lease's proof), for the
      // real host's streaming conformance (the fixture keeps its own).
      const realFetch = window.fetch;
      window.fetch = (url, init) => {
        try {
          const command = JSON.parse(typeof init?.body === 'string' ? init.body : '{}').request?.command;
          if (command?.op === 'online_members' && command.client_id) window.__noiseClientId = command.client_id;
        } catch {}
        return realFetch.call(window, url, init);
      };
    }
    const tone = (hz, pulse) => {
      const ctx = new AudioContext(), osc = ctx.createOscillator(), gain = ctx.createGain(), out = ctx.createMediaStreamDestination();
      osc.frequency.value = hz; osc.connect(gain); gain.connect(out); osc.start(); ctx.resume();
      gain.gain.value = 0.25;
      // Talk in bursts so speaking rings come and go.
      if (pulse) setInterval(() => { gain.gain.value = Math.random() < pulse ? 0.25 : 0; }, 900);
      return out.stream.getAudioTracks()[0];
    };
    Object.defineProperty(navigator.mediaDevices, 'enumerateDevices', {
      value: async () => [{ kind: 'audioinput', label: 'Generated microphone', deviceId: 'generated-mic', groupId: 'g' }],
    });
    Object.defineProperty(navigator.mediaDevices, 'getUserMedia', {
      value: async () => new MediaStream([tone(opts.hz, opts.pulse)]),
    });
    Object.defineProperty(navigator.mediaDevices, 'getDisplayMedia', {
      value: async () => {
        const canvas = document.createElement('canvas');
        canvas.width = 1280; canvas.height = 720;
        const g = canvas.getContext('2d');
        window.__devShareCanvas = g.canvas;
        const stars = Array.from({ length: 140 }, () => [Math.random() * 1280, Math.random() * 720, 1 + Math.random() * 3]);
        let t = 0;
        const paint = () => {
          t++;
          const sky = g.createLinearGradient(0, 0, 0, 720);
          sky.addColorStop(0, '#0b1026'); sky.addColorStop(0.55, '#3b1f5e'); sky.addColorStop(1, '#e0743a');
          g.fillStyle = sky; g.fillRect(0, 0, 1280, 720);
          g.fillStyle = '#fff';
          for (const s of stars) {
            s[1] = (s[1] + s[2] * 2) % 720; s[0] = (s[0] + s[2] * 0.6) % 1280;
            g.globalAlpha = 0.5 + s[2] / 6; g.fillRect(s[0], s[1], s[2], s[2] * 4);
          }
          g.globalAlpha = 1;
          g.fillStyle = '#120a1c';
          g.beginPath(); g.moveTo(0, 720);
          for (let x = 0; x <= 1280; x += 40) g.lineTo(x, 600 + Math.sin((x + t * 3) / 90) * 30);
          g.lineTo(1280, 720); g.fill();
          const sx = 640 + Math.sin(t / 40) * 360, sy = 420 + Math.cos(t / 27) * 60;
          g.fillStyle = '#ffb562';
          g.beginPath(); g.moveTo(sx, sy - 26); g.lineTo(sx - 20, sy + 18); g.lineTo(sx + 20, sy + 18); g.fill();
          g.font = '600 34px sans-serif'; g.fillStyle = 'rgba(255,255,255,.85)';
          g.fillText('STARFALL', 40, 64);
          g.font = '20px monospace'; g.fillText('SCORE ' + String(t * 7).padStart(7, '0'), 1040, 64);
        };
        paint();
        setInterval(paint, 33);
        const stream = canvas.captureStream(30);
        Object.defineProperty(stream.getVideoTracks()[0],'label',{value:'Starfall'});
        stream.addTrack(tone(220, 1));
        return stream;
      },
    });
  }).toString()})(${JSON.stringify(opts)})`;
}

async function until(label, fn, ms = 30000) {
  const end = Date.now() + ms;
  let last;
  do {
    try { if (await fn()) return; } catch (e) { last = e; }
    await wait(150);
  } while (Date.now() < end);
  throw Error('Timed out waiting for ' + label + (last ? ' (' + last.message + ')' : ''));
}

// Two real receive peers for screenshots and grant checks on Jamie’s stream.
export async function watchFixtureShare(h) {
  const selector='.voice-participant[data-member-id="'+h.members.jamie.member_id+'"] .tile-watch';
  for (const bot of h.bots.slice(1)) {
    const sidebar='#voice-room-'+h.channels.lounge+' .media-source[data-member-id="'+h.members.jamie.member_id+'"] [data-action=watch-stream][aria-pressed=false]';
    const button='document.querySelector('+JSON.stringify(sidebar)+') || document.querySelector('+JSON.stringify(selector)+')';
    await until('Jamie’s stream offer',()=>bot.evaluate('!!('+button+')'));
    await bot.evaluate('('+button+').click()');
    try { await until('both streams playing',()=>bot.evaluate("[...document.querySelectorAll('.media-tile video')].filter(v=>v.videoWidth>0).length===2")); }
    catch (e) { throw Error(e.message+' / '+await bot.evaluate("document.querySelector('#room-media')?.textContent.slice(-1200)")); }
  }
}

export async function confirmBotShare(b) {
  // W239: browser capture goes live right after the picker unless a wider-sound
  // review sheet opens; confirm that sheet only when present.
  await until('share live or confirmation', () => b.evaluate(
    "!!document.querySelector('.stream-sheet[open] .submit') || !!document.querySelector('[data-action=share-screen][aria-pressed=true]')?.title.includes('Sharing picture') || !!document.querySelector('.sender-tile')",
  ));
  if (await b.evaluate("!!document.querySelector('.stream-sheet[open] .submit')")) {
    await b.evaluate("document.querySelector('.stream-sheet .submit').click()");
  }
}

// noMic joins listen-only, so the member is in the room with no microphone
// track published (what the sidebar marks as "No mic published").
export async function startVoiceBot(h, key, { stream = false, noMic = false, room } = {}) {
  const member = h.members[key];
  // The profile lives inside this run's directory, so cleanup never needs a path from elsewhere.
  const launching = launchBrowser({ label: 'dev-ui-' + key, disableGpu: true, profileRoot: h.profiles });
  h.launching.add(launching);
  let b;
  try {
    b = await launching;
  } finally {
    h.launching.delete(launching);
  }
  h.bots.push(b);
  (h.botOf ||= {})[key] = b;
  try {
    if (h.closed) throw Error('dev-ui stopped');
    await b.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
    await b.send('Page.addScriptToEvaluateOnNewDocument', {
      source: deviceStub({ streaming:h.streaming, noReport:key==='jules', hz: 180 + member.member_id * 40, pulse: key === h.demo?.voice?.streamer ? 0.7 : 0.4 }),
    });
    if (noMic) {
      await b.send('Page.addScriptToEvaluateOnNewDocument', {
        source: "try { localStorage.setItem('noise.web.media.v1', JSON.stringify({...JSON.parse(localStorage.getItem('noise.web.media.v1')||'{}'),joinMode:'listen'})); } catch {}",
      });
    }
    await b.navigate(h.signInUrl(key));
    const roomSel = `#voice-room-${room} [data-action=join-voice]`;
    await until(key + ' sees the voice room', () => b.evaluate(`!!document.querySelector(${JSON.stringify(roomSel)}) && !document.querySelector(${JSON.stringify(roomSel)}).disabled`));
    await b.evaluate(`document.querySelector(${JSON.stringify(roomSel)}).click()`);
    await b.evaluate("document.querySelector('.join-prompt [data-action=confirm-voice]')?.click()");
    const joined = noMic ? 'Listening' : 'Voice connected';
    await until(key + ' in voice', () => b.evaluate("document.querySelector('.media-call')?.textContent.includes(" + JSON.stringify(joined) + ')'));
    if (stream) {
      const shareSel = `#voice-room-${room} [data-action=share-screen]`;
      await until(key + ' share control', () => b.evaluate(`!!document.querySelector(${JSON.stringify(shareSel)}) && !document.querySelector(${JSON.stringify(shareSel)}).disabled`));
      await b.evaluate(`document.querySelector(${JSON.stringify(shareSel)}).click()`);
      await confirmBotShare(b);
      // Live: the room's share control carries the share's detail in its tooltip.
      await until(key + ' live', () => b.evaluate(`!!document.querySelector(${JSON.stringify(shareSel)})?.title.includes('Sharing picture')`));
    }
    return b;
  } catch (e) {
    h.bots.splice(h.bots.indexOf(b), 1);
    await b.close().catch(() => {});
    throw e;
  }
}

// ------------------------------------------------------------------ harness
const RUN_PREFIX = 'noise-dev-ui-';
const RUN_NAME = /^noise-dev-ui-[A-Za-z0-9]{6}$/; // fs.mkdtemp adds six characters
const samePath = (a, b) => (process.platform === 'win32' ? a.toLowerCase() === b.toLowerCase() : a === b);

// Resolve a run directory only if it is a real directory directly inside the
// temp root with the harness name: no symlink or junction at the entry, and
// its real path is the expected child of the real temp root.
function verifiedRunDir(name) {
  if (!RUN_NAME.test(name)) return null;
  const root = fs.realpathSync.native(os.tmpdir());
  const dir = path.join(os.tmpdir(), name);
  const st = fs.lstatSync(dir);
  if (st.isSymbolicLink() || !st.isDirectory()) return null;
  const real = fs.realpathSync.native(dir);
  if (!samePath(real, path.join(root, name)) || !samePath(path.dirname(real), root)) return null;
  return real;
}

// A killed harness (closed terminal, task manager) cannot clean up after itself.
// Remove run directories whose harness process is gone. Everything a run creates
// (host state, log, voice-member browser profiles) lives inside its directory;
// owner.json only supplies the pid and the --keep flag, never a path.
export function sweepStale() {
  let entries;
  try { entries = fs.readdirSync(os.tmpdir(), { withFileTypes: true }); } catch { return; }
  for (const entry of entries) {
    if (!entry.name.startsWith(RUN_PREFIX)) continue;
    try {
      const dir = verifiedRunDir(entry.name);
      if (!dir) continue;
      const ownerFile = path.join(dir, 'owner.json');
      if (!fs.lstatSync(ownerFile).isFile()) continue;
      const owner = JSON.parse(fs.readFileSync(ownerFile, 'utf8'));
      if (owner.keep || !Number.isInteger(owner.pid) || owner.pid <= 0) continue;
      try { process.kill(owner.pid, 0); continue; } catch (e) { if (e.code === 'EPERM') continue; }
      // fs.rm removes links found inside the tree without following them.
      fs.rmSync(dir, { recursive: true, force: true, maxRetries: 3 });
    } catch {}
  }
}

// Harnesses started by this process; closeAll() stops them on a signal, even
// one that arrives while a harness is still seeding or launching browsers.
const active = new Set();
export async function closeAll() {
  await Promise.all([...active].map((h) => h.close().catch(() => {})));
}
// Synchronous last resort for process exit: kill children, nothing async.
function killAllSync() {
  for (const h of active) {
    for (const b of h.bots) try { b.proc?.kill(); } catch {}
    try { h.child?.kill(); } catch {}
  }
}
let cleanupInstalled = false;
/** Install Ctrl C / termination / exit handling once; safe to call before startDevUi. */
export function installCleanup({ log = console.log, exitCode = 130 } = {}) {
  if (cleanupInstalled) return;
  cleanupInstalled = true;
  let stopping = false;
  const stop = async () => {
    if (stopping) return;
    stopping = true;
    log('\nStopping…');
    await closeAll();
    process.exit(exitCode);
  };
  for (const signal of ['SIGINT', 'SIGTERM', 'SIGBREAK', 'SIGHUP']) process.on(signal, stop);
  process.on('exit', killAllSync);
}

function defaultBinary() {
  const found = ['release', 'debug']
    .map((p) => path.join(ROOT, 'target', p, 'noise-server' + exe))
    .filter((p) => fs.existsSync(p))
    .sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs);
  if (!found.length) throw Error('No noise-server binary. Run: cargo build --locked --bin noise-server');
  return found[0];
}

// ------------------------------------------------- invite page fixtures
// Optional invite-page scenarios layered over the real host responses.
async function inviteFixtureAnswer(h, command, forward) {
  const f = h.fixtures;
  if (command?.op === 'preview_invite') {
    if (f.previewDown) return 'drop';
    if (f.previewPaceMs) {
      const slot = Math.max(Date.now(), f.nextPreviewAt || 0);
      f.nextPreviewAt = slot + f.previewPaceMs;
      await wait(Math.max(0, slot - Date.now()));
    }
    const answer = await forward();
    if (answer.status !== 200) return answer;
    let data;
    try { data = JSON.parse(answer.body.toString('utf8')); } catch { return answer; }
    const r = data?.ok && data.result;
    if (!r) return answer;
    if (f.legacyPreview) {
      for (const key of ['server', 'inviter', 'counts', 'version', 'max_uses', 'grants_owner']) delete r[key];
      return { ...answer, body: Buffer.from(JSON.stringify(data)) };
    }
    if (f.previewCounts && r.status === 'valid' && r.counts) {
      r.counts = { ...r.counts, ...f.previewCounts };
      return { ...answer, body: Buffer.from(JSON.stringify(data)) };
    }
    if (!f.preview || r.status === 'unknown' || 'server' in r) return answer;
    const made = h.inviteCreators.get(command.invite);
    if (made) r.max_uses = made.max_uses;
    if (r.status === 'valid') {
      const who = await h.api('jamie', 'account', { op: 'whoami' });
      const { members } = await h.api('jamie', 'account', { op: 'list_members' });
      r.server = { name: who.server?.name ?? null };
      r.version = who.server_version;
      r.grants_owner = false;
      r.counts = { online: f.counts.online, members: members.length, live_streams: f.counts.live_streams };
      const inviter = made && members.find((m) => m.member_id === made.member_id);
      r.inviter = inviter ? { display_name: inviter.display_name, portrait: (inviter.member_id - 1) % 4 } : null;
    }
    return { ...answer, body: Buffer.from(JSON.stringify(data)) };
  }
  if (command?.op === 'whoami' && f.busyWhoami) {
    const body = Buffer.from(JSON.stringify({ ok: false, error: 'server_busy' }));
    return { status: 200, headers: { 'content-type': 'application/json' }, body };
  }
  return forward();
}

/**
 * Start a host, seed it and serve the client from disk.
 * Options: { binary, port=5174, seed='demo'|'empty', voice=false, keep=false, rtcIp,
 *            fixture ('voice': room previews from scripts/dev-fixture-voice.mjs;
 *              'threads': the work package 6 transport, scripts/dev-fixture-threads.mjs),
 *            preview ('host': room previews from the real host instead, with
 *              NOISE_VOICE_PREVIEW=1, NOISE_STREAMING_V1=0 and no fixture;
 *              Mara's consent is set),
 *            streaming ('host': the real host's streaming v1 instead of
 *              --fixture streaming: NOISE_VOICE_PREVIEW=1, NOISE_STREAMING_V1=1
 *              and an 81000 kbps video budget, the fixture's audience and
 *              devices, no desktop simulator),
 *            env (extra NOISE_* variables for the host, e.g. a test's update feed),
 *            serviceWorker=false (or NOISE_DEV_SW=1): serve the real service worker,
 *            inviteFixture=false (enable invite preview fixtures),
 *            sessionFile=true (write target/dev-ui/session.json), log=console.log }
 * With the service worker, h.bumpShell() makes the next /client/sw.js a new
 * version (an update, as after a new build); every client file then carries
 * the new build's name in an x-noise-dev-build header (h.worker.salt).
 * h.worker.enabled can be switched while running; h.worker.release (a name)
 * makes the client's scripts and styles another release's bytes, and
 * h.worker.onAsset(path, req) sees each client file request and
 * h.worker.offline makes the host unreachable. h.shellBuild() is the build
 * served now: its version names the address of every shell file but the page.
 */
export async function startDevUi(options = {}) {
  const opt = { port: 5174, seed: 'demo', voice: false, keep: false, log: console.log, ...options };
  if (opt.preview === 'host' && opt.fixture) throw Error('--preview-host replaces --fixture voice');
  if (opt.streaming === 'host' && opt.fixture) throw Error('--streaming-host replaces --fixture streaming');
  // The real streaming host has the host's own room previews too.
  if (opt.streaming === 'host') opt.preview = 'host';
  // Room previews from either source: the fixture, or the host's own.
  const previews = opt.fixture === 'voice' || opt.preview === 'host';
  const binary = path.resolve(opt.binary || process.env.NOISE_TEST_SERVER_BINARY || defaultBinary());
  sweepStale();
  const tmp = await fsp.mkdtemp(path.join(os.tmpdir(), RUN_PREFIX));
  fs.writeFileSync(path.join(tmp, 'owner.json'), JSON.stringify({ pid: process.pid, keep: !!opt.keep }));
  const profiles = path.join(tmp, 'profiles');
  fs.mkdirSync(profiles);
  const state = path.join(tmp, 'state');
  const exec = (...args) => execFileSync(binary, args, { encoding: 'utf8', windowsHide: true });
  let child, proxy, upstream, ticker, closed = false;
  const bots = [];
  const h = {
    tmp, state, profiles, binary, bots, launching: new Set(), members: {}, channels: {},
    demo: opt.seed === 'demo' ? DEMO : null, closed: false,
    worker: { enabled: !!(opt.serviceWorker ?? process.env.NOISE_DEV_SW === '1'), salt: randomBytes(6).toString('hex'), release: '', onAsset: null, offline: false },
  };
  h.bumpShell = () => { h.worker.salt = randomBytes(6).toString('hex'); };
  // The build the harness serves now (version, files, bodies, csp, worker).
  h.shellBuild = () => shellBuild(assetMap(), h.worker);
  // Opt-in overrides for mockup counts, old hosts, unreachable previews,
  // and a busy host. Pacing keeps browser checks inside the host token bucket.
  h.fixtures = {
    preview: !!opt.inviteFixture, previewDown: false, legacyPreview: false,
    previewCounts: null, previewPaceMs: 0, nextPreviewAt: 0, busyWhoami: false,
    counts: { online: 5, live_streams: 1 },
  };
  h.inviteCreators = new Map(); // invite token → { key, member_id, max_uses }
  const inviteFixture = (command, forward) => inviteFixtureAnswer(h, command, forward);
  active.add(h);
  // Each await in startup checks this, so a stop during seeding or a browser
  // launch ends startup instead of starting more processes.
  const live = () => { if (closed) throw Error('dev-ui stopped'); };

  h.close = async () => {
    if (closed) return;
    closed = h.closed = true;
    clearInterval(ticker);
    // Browsers still launching are closed once their launch settles.
    const launched = await Promise.allSettled([...h.launching]);
    for (const r of launched) if (r.status === 'fulfilled' && !bots.includes(r.value)) bots.push(r.value);
    await Promise.all(bots.map((b) => b.close().catch(() => {})));
    if (proxy) { proxy.closeAllConnections(); await new Promise((r) => proxy.close(r)); }
    h.relay?.close();
    if (child && child.exitCode === null) {
      const done = once(child, 'exit');
      child.kill();
      await Promise.race([done, wait(5000)]);
    }
    try { if (h.sessionFile && fs.existsSync(h.sessionFile)) fs.rmSync(h.sessionFile); } catch {}
    if (!opt.keep) await fsp.rm(tmp, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }).catch(() => {});
    active.delete(h);
  };

  try {
    h.relay = ['voice','streaming'].includes(opt.fixture) ? watchRelay() : null;
    h.fixture = ['voice','streaming'].includes(opt.fixture) ? voicePreviewFixture(h, { relay: h.relay }) : null;
    h.streaming = opt.fixture === 'streaming' || opt.streaming === 'host';
    h.streamingHost = opt.streaming === 'host';
    if (opt.fixture === 'streaming') h.fixture = streamingFixture(h,h.fixture);
    // Work package 6 fixture (threads and pins), only when asked for.
    if (opt.fixture === 'threads') h.fixture = threadsFixture(h);
    proxy = startProxy(opt.port, () => upstream, h.fixture, h.worker, opt.fixture === 'streaming' ? bridgeScript() : null,
      () => (h.fixtures.preview || h.fixtures.previewDown || h.fixtures.legacyPreview || h.fixtures.previewCounts || h.fixtures.previewPaceMs || h.fixtures.busyWhoami ? inviteFixture : null));
    await Promise.race([once(proxy, 'listening'), once(proxy, 'error').then(([e]) => { throw e; })]);
    const port = proxy.address().port;
    h.origin = 'http://127.0.0.1:' + port;
    const origins = [h.origin, 'http://localhost:' + port];

    const httpPort = await pickFreeTcpPort('127.0.0.1');
    const rtcIp = pickLocalRtcIp(opt.rtcIp);
    const rtcPort = await pickFreeUdpPort(rtcIp);
    h.localRtc = {ip:rtcIp, port:rtcPort};
    h.hostBase = upstream = 'http://127.0.0.1:' + httpPort;
    live();
    exec('init', state);
    const { invite } = JSON.parse(exec('bootstrap', state));
    if (h.demo) renameDefaultRoom(state, DEMO.defaultRoom.name);
    if (h.demo) seedHealthHistory(state, DEMO.health.curve);
    const env = { ...process.env };
    for (const k in env) if (k.startsWith('NOISE_')) delete env[k];
    const logFile = path.join(tmp, 'host.log');
    const hostEnv = {
      ...env,
      NOISE_WEB_HTTP_ADDR: '127.0.0.1:' + httpPort,
      NOISE_WEB_ORIGINS: [...origins, h.hostBase].join(','),
      NOISE_RTC_ADDR: rtcIp + ':' + rtcPort,
      // The host's own /client/ page then carries the test-hooks mark
      // (the proxy's copy from src/browser never does).
      ...(opt.testHooks ? { NOISE_WEB_TEST_HOOKS: '1' } : {}),
      ...(h.demo ? DEMO.health.env : {}),
      // The voice/streaming fixtures layer over a stock host, so turn the
      // host's own default-on flags off when running those fixtures.
      ...(['voice', 'streaming'].includes(opt.fixture)
        ? { NOISE_VOICE_PREVIEW: '0', NOISE_STREAMING_V1: '0' }
        : {}),
      ...(opt.preview === 'host' ? { NOISE_VOICE_PREVIEW: '1' } : {}),
      // The fixture's forwarding budget (decimal payload kbps).
      ...(opt.streaming === 'host'
        ? { NOISE_STREAMING_V1: '1', NOISE_VIDEO_BUDGET_KBPS: '81000' }
        : opt.preview === 'host'
          ? { NOISE_STREAMING_V1: '0' }
          : {}),
      ...opt.env,
    };
    h.logFile = logFile;
    async function launchHost() {
      live();
      const logFd = fs.openSync(logFile, 'a');
      try {
        child = h.child = spawn(binary, ['host', state, '127.0.0.1:0'], {
          windowsHide: true, stdio: ['ignore', logFd, logFd], env: hostEnv,
        });
      } finally {
        fs.closeSync(logFd);
      }
      await until('host health (see ' + logFile + ')', async () => {
        if (child.exitCode !== null) throw Error('host exited with ' + child.exitCode);
        return (await fetch(h.hostBase + '/health')).ok;
      }, 20000);
    }
    await launchHost();
    // Test-only crash/restart of this harness's own temporary host. Keep
    // its database and origin but leave all in-memory media state behind.
    if (opt.allowHostRestart) h.restartHost = async () => {
      live();
      const done = once(child, 'exit');
      if (!child.kill()) throw Error('Failed to stop disposable host');
      await done;
      await launchHost();
    };

    const upstreamApi = async (who, area, command) => {
      live();
      const session = h.members[who]?.token ?? who;
      const resp = await fetch(h.hostBase + '/api/v1/request', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ session, request: { area, command } }),
      });
      const data = await resp.json();
      if (!data.ok) throw Error(`${area}.${command.op ?? ''}: ${data.error}`);
      return data.result;
    };
    const api = h.api = (who, area, command) => h.fixture?.rawCommand && area !== 'events'
      ? h.fixture.rawCommand(() => upstreamApi(who, area, command))
      : upstreamApi(who, area, command);
    const join = async (key, name, code) => {
      const token = randomBytes(32).toString('base64url');
      await api(null, 'account', { op: 'join', invite: code, join_secret: token, display_name: name });
      const who = await api(token, 'account', { op: 'whoami' });
      h.pin = who.server_pin.toLowerCase();
      return (h.members[key] = { key, name, token, member_id: who.member_id });
    };

    // An invite made by a member, remembered so the preview fixture can say who made it.
    h.invite = async (key, { expiresIn = 6 * 86400 + 3600, maxUses = null } = {}) => {
      const made = await api(key, 'account', {
        op: 'create_invite', expires_at: Math.floor(Date.now() / 1000) + expiresIn, max_uses: maxUses,
      });
      h.inviteCreators.set(made.invite, { key, member_id: h.members[key].member_id, max_uses: maxUses, invite_id: made.invite_id });
      return made;
    };
    // Integration tests redeem the one-use bootstrap invite through the
    // browser, against the executable's embedded client and real test hooks.
    if (opt.seed === 'unclaimed') {
      h.bootstrap = { invite, pin: exec('fingerprint', state).trim() };
      return h;
    }
    const members = h.demo ? DEMO.members : [{ key: 'jamie', name: 'Jamie', owner: true, username: 'jamie' }];
    await join('jamie', members[0].name, invite);
    h.password = 'noise-dev-' + randomBytes(6).toString('hex');
    await api('jamie', 'account', { op: 'upgrade', username: 'jamie', password: h.password });
    h.channels = { general: 1, voice: 2 };
    if (h.demo) await seed(h, api, join);
    if (['voice','streaming'].includes(opt.fixture) && h.demo) await seedVoiceHistory(h, api);
    if (opt.inviteFixture) {
      // Mara invites, as in the mockup: only account holders with
      // manage_invites (or the owner) may make invites.
      const by = h.demo ? 'mara' : 'jamie';
      if (by === 'mara') {
        await api('mara', 'account', { op: 'upgrade', username: 'mara', password: 'noise-dev-' + randomBytes(6).toString('hex') });
        const inviterRole = await api('jamie', 'account', { op: 'create_role', name: 'Inviters', permissions: ['manage_invites'] });
        await api('jamie', 'account', { op: 'assign_role', role_id: inviterRole.role_id, member_id: h.members.mara.member_id });
      }
      h.fixtureInvite = (await h.invite(by, { maxUses: 5 })).invite;
    }

    h.signInUrl = (key = 'jamie') => `${h.origin}/__dev/signin#${h.pin}.${h.members[key].token}`;

    // Keep the roster lively: Rik online and typing; other members online when no bots run.
    // Presence expires after 90 s and typing after 5 s.
    let tick = 0;
    const pulse = async () => {
      if (!h.demo) return;
      if (tick++ % 10 === 0) {
        const online = DEMO.members.filter((m) => m.online || (!opt.voice && DEMO.voice.members.includes(m.key)));
        for (const m of online)
          await api(m.key, 'account', { op: 'online_members', client_id: 'dev-ui-' + m.key }).catch(() => {});
      }
      await api(DEMO.typing.by, 'typing', { op: 'set', channel_id: h.channels[DEMO.typing.ch] }).catch(() => {});
    };
    await pulse();
    ticker = setInterval(pulse, 3000);

    if (opt.voice) {
      const v = h.demo ? DEMO.voice : { room: 'voice', members: [], streamer: null, noMic: [] };
      const room = h.channels[v.room];
      // The host's previews start with consent off; the demo streamer's is on
      // (the fixture's default), so her client uploads stills.
      if (opt.preview === 'host' && v.streamer)
        await api(v.streamer, 'voice_preview', { op: 'set_previews', channel: room, enabled: true });
      for (const key of ((previews || h.streaming) && h.demo ? [...v.members, 'theo'] : v.members)) {
        opt.log(`Starting voice member ${h.members[key].name}…`);
        live();
        await startVoiceBot(h, key, { room, stream: key === v.streamer, noMic: v.noMic.includes(key) || (h.streaming && key==='theo') });
      }
    }
    if (h.streaming && opt.voice && h.demo) {
      // The reference audience actually subscribes. Idle occupants consume no forwarding budget.
      for (const bot of h.bots.slice(1)) {
        await bot.evaluate("document.querySelector('#channels button[data-id=\""+h.channels.lounge+"\"]').click()");
        await until('subscriber can watch',()=>bot.evaluate("!!document.querySelector('.tile-watch:not(:disabled)')"));
        await bot.evaluate("document.querySelector('.tile-watch:not(:disabled)').click()");
        await until('subscriber receiving video',()=>bot.evaluate("document.querySelector('.media-tile video')?.videoWidth>0"));
      }
    }
    live();
    if (h.demo) {
      // With voice, wait for the go-live row Mara's stream posts, then the rest.
      if (opt.voice && DEMO.voice.streamer) await waitForLiveRow(h, api, h.channels.general);
      await postMessages(h, api, DEMO.messages.filter((m) => m.late));
      if (h.fixture?.seed) await h.fixture.seed();
    }
    live();
    // Room activity rows from here on are real transitions (Host contract v2).
    await h.fixture?.arm?.();

    if (opt.sessionFile !== false) {
      h.sessionFile = SESSION_FILE;
      fs.mkdirSync(path.dirname(SESSION_FILE), { recursive: true });
      fs.writeFileSync(SESSION_FILE, JSON.stringify({
      pid: process.pid, origin: h.origin, pin: h.pin, voice: !!opt.voice, seed: opt.seed, fixture: opt.fixture ?? null,
        channels: h.channels, signIn: Object.fromEntries(Object.keys(h.members).map((k) => [k, h.signInUrl(k)])),
        readMarkers: h.readMarkers,
        invite: h.fixtureInvite ? `${h.origin}/client/#${h.pin}.${h.fixtureInvite}` : null,
      }, null, 2));
    }
    return h;
  } catch (e) {
    if (h.logFile && fs.existsSync(h.logFile)) {
      const tail = fs.readFileSync(h.logFile, 'utf8').split('\n').slice(-15).join('\n');
      if (tail.trim() && !closed) opt.log('host.log tail:\n' + tail);
    }
    await h.close();
    throw e;
  }
}

async function seed(h, api, join) {
  // Owner-set server name, shown to every member (rail, sidebar header).
  await api('jamie', 'account', { op: 'set_server_profile', name: DEMO.server });
  const modRoleId = (await api('jamie', 'account', { op: 'list_roles' })).roles.find((r) => r.builtin === 'moderator')?.role_id;
  if (!modRoleId) throw Error('Built-in Moderator role missing');
  const { invite } = await api('jamie', 'account', {
    op: 'create_invite', expires_at: Math.floor(Date.now() / 1000) + 3600, max_uses: DEMO.members.length,
  });
  const avatars = await initialsAvatars(h, DEMO.members.filter((m) => m.avatar).map((m) => [m.key, ...m.avatar]));
  if (avatars.chart) h.chart = Buffer.from(avatars.chart, 'base64');
  for (const m of DEMO.members.slice(1)) {
    await join(m.key, m.name, invite);
    if (m.moderator) await api('jamie', 'account', { op: 'assign_role', role_id: modRoleId, member_id: h.members[m.key].member_id });
    if (m.avatar) await api(m.key, 'account', { op: 'set_profile', display_name: null, avatar_rgba: avatars[m.key] });
  }
  const textSection = (await api('jamie', 'account', { op: 'create_section', name: DEMO.sections.text })).section_id;
  const voiceSection = (await api('jamie', 'account', { op: 'create_section', name: DEMO.sections.voice })).section_id;
  for (const [id, section] of [[1, textSection], [2, voiceSection]])
    await api('jamie', 'account', { op: 'set_channel_section', channel_id: id, section_id: section });
  h.channels[DEMO.defaultRoom.key] = 2;
  for (const [key, topic] of Object.entries(DEMO.topics))
    await api('jamie', 'account', { op: 'set_channel_topic', channel_id: h.channels[key], topic });
  for (const c of DEMO.channels) {
    const made = await api('jamie', 'account', {
      op: 'create_channel', name: c.name, kind: c.kind, private: !!c.private,
      section_id: c.kind === 'text' ? textSection : voiceSection,
    });
    h.channels[c.key] = made.channel_id;
    if (c.role) {
      const { role_id } = await api('jamie', 'account', { op: 'create_role', name: c.role, color: c.roleColor ?? null });
      for (const k of c.roleMembers) await api('jamie', 'account', { op: 'assign_role', role_id, member_id: h.members[k].member_id });
      await api('jamie', 'account', { op: 'set_channel_overrides', channel_id: made.channel_id, target_type: 'role', target_id: role_id, allow: ['view_channels'], deny: [] });
    }
  }
  for (const r of DEMO.roles) {
    const { role_id } = await api('jamie', 'account', { op: 'create_role', name: r.name, color: r.color });
    for (const k of r.members) await api('jamie', 'account', { op: 'assign_role', role_id, member_id: h.members[k].member_id });
    // Wherever the host places a new role, keep it the lowest so Moderator outranks it.
    const { roles } = await api('jamie', 'account', { op: 'list_roles' });
    const order = roles.filter((x) => !x.is_everyone && x.role_id !== role_id).sort((a, b) => b.position - a.position).map((x) => x.role_id);
    await api('jamie', 'account', { op: 'reorder_roles', role_ids: [...order, role_id] });
  }
  await postMessages(h, api, DEMO.messages.filter((m) => !m.late));
  // Host read markers, as the demo describes them (h.readMarkers: the seeded
  // #general marker, for scripts that put it back).
  const r = DEMO.readUpTo;
  h.readMarkers = { [r.by]: { [h.channels[r.ch]]: h.sent[r.key].seq } };
  await api(r.by, 'history', { op: 'mark_read', channel_id: h.channels[r.ch], seq: h.sent[r.key].seq });
  for (const ch of DEMO.readAll.ch)
    await api(DEMO.readAll.by, 'history', { op: 'mark_read', channel_id: h.channels[ch], seq: Number.MAX_SAFE_INTEGER });
  for (const ch of DEMO.muted.ch)
    await api(DEMO.muted.by, 'history', { op: 'set_notifications', channel_id: h.channels[ch], mute: 'forever' });
}

async function waitForLiveRow(h, api, channelId) {
  await until('go-live row in #general', async () => {
    // The first page can hold a run of join rows and report has_more, so
    // follow the host's cursor through every page for the go-live row.
    for (let after = 0; ;) {
      const page = await api('jamie', 'history', { op: 'sync', channel_id: channelId, after_seq: after });
      if (page.messages.some((m) => m.kind === 'live')) return true;
      if (!page.has_more || !(page.next_after_seq > after)) return false;
      after = page.next_after_seq;
    }
  }, 20000);
}

async function postMessages(h, api, messages) {
  const sent = (h.sent ??= {});
  let n = h.sentCount ?? 0;
  for (const m of messages) {
    let channelId = h.channels[m.ch];
    if (m.dm) {
      const peer = m.dm.find((k) => k !== m.by);
      channelId = (await api(m.by, 'account', { op: 'open_dm', member_id: h.members[peer].member_id })).channel_id;
    }
    const upload_ids = [];
    if (m.file) {
      const png = h.chart || frameTimePng();
      const started = await api(m.by, 'history', {
        op: 'start_upload', channel_id: channelId, client_upload_id: 'dev-ui-' + n,
        filename: m.file, content_type: 'image/png', size_bytes: png.length, inline: true, width: 840, height: 280,
      });
      for (let off = 0; off < png.length; off += 60000)
        await api(m.by, 'history', {
          op: 'upload_chunk', channel_id: channelId, upload_id: started.upload_id, offset: off,
          data_b64: png.subarray(off, off + 60000).toString('base64'),
        });
      upload_ids.push(started.upload_id);
    }
    const result = await api(m.by, 'history', {
      op: 'send_message', channel_id: channelId, client_message_id: 'dev-ui-' + n++, body: m.body, upload_ids,
      ...(m.replyTo ? { reply_to_seq: sent[m.replyTo].seq } : {}),
    });
    const record = { channelId, seq: result.message.seq, id: result.message.message_id };
    if (m.key) sent[m.key] = record;
    if (m.edit) await api(m.by, 'history', { op: 'edit_message', channel_id: channelId, message_id: record.id, body: m.edit });
    for (const [emoji, who] of Object.entries(m.reactions || {}))
      for (const k of who) await api(k, 'history', { op: 'toggle_reaction', channel_id: channelId, message_id: record.id, emoji });
  }
  h.sentCount = n;
}

// --------------------------------------------------------------------- CLI
function parseArgs(argv) {
  const o = {};
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--binary') o.binary = argv[++i];
    else if (a === '--port') o.port = Number(argv[++i]);
    else if (a === '--fixture') { o.fixture = argv[++i]; if (!['voice','streaming','threads'].includes(o.fixture)) throw Error('Expected --fixture voice, streaming or threads'); }
    else if (a === '--preview-host') o.preview = 'host';
    else if (a === '--streaming-host') o.streaming = 'host';
    else if (a === '--seed') o.seed = argv[++i];
    else if (a === '--rtc-ip') o.rtcIp = argv[++i];
    else if (a === '--voice') o.voice = true;
    else if (a === '--keep') o.keep = true;
    else if (a === '--sw') o.serviceWorker = true;
    else if (a === '--invite-fixture') o.inviteFixture = true;
    else if (a === '--help' || a === '-h') o.help = true;
    else throw Error('Unknown argument ' + a);
  }
  if (o.seed && !['demo', 'empty'].includes(o.seed)) throw Error('--seed must be demo or empty');
  if (o.fixture === 'threads' && o.seed === 'empty') throw Error('--fixture threads needs the demo seed');
  if (o.port !== undefined && !(Number.isInteger(o.port) && o.port >= 0 && o.port < 65536)) throw Error('--port must be a port number');
  return o;
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const o = parseArgs(process.argv.slice(2));
  if (o.help) {
    console.log('node scripts/dev-ui.mjs [--fixture voice|streaming|threads | --preview-host | --streaming-host] [--binary path] [--port 5174] [--seed demo|empty] [--voice] [--keep] [--rtc-ip ip] [--sw] [--invite-fixture]');
    process.exit(0);
  }
  // Before startup, so Ctrl C during seeding or a browser launch still cleans up.
  installCleanup({ exitCode: 0 });
  let h;
  try {
    h = await startDevUi(o);
  } catch (e) {
    await closeAll();
    console.error('dev-ui failed: ' + e.message);
    process.exit(1);
  }
  console.log(`
Noise dev UI (${o.seed || 'demo'} seed${o.voice ? ', voice members live' : ''}${o.fixture === 'threads' ? ', threads fixture (not the host)' : ''})
  Client (files from src/browser, reload to see edits):  ${h.origin}/client/${h.worker.enabled ? '\n  Service worker on (--sw): edits wait for the page’s Reload offer.' : ''}
  Signed in as Jamie (owner):                            ${h.signInUrl('jamie')}
  Password sign-in:                                      jamie / ${h.password}
  Host ${h.hostBase} · binary ${path.relative(ROOT, h.binary)}
  State ${h.state}${o.keep ? ' (kept)' : ' (removed on exit)'} · log ${h.logFile}
  Session file for ui-shots --connect: ${path.relative(ROOT, SESSION_FILE)}${o.inviteFixture ? `
  Invite page fixture on (preview scenarios). Mara's invite:   ${h.origin}/client/#${h.pin}.${h.fixtureInvite}` : ''}
${h.demo ? '\nNot seeded (no host API yet):\n' + DEMO.notSeeded.map((s) => '  - ' + s).join('\n') + '\n' : ''}
Ctrl C stops the host, the proxy and any voice members.`);
}
