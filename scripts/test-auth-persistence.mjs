// Focused tests for RC17 browser sign-in persistence ("Remember this device
// for 7 days") and session-lock caller UX (voice/share teardown notice without
// restarting capture).
//
// Run: node --test scripts/test-auth-persistence.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  REMEMBER_SESSION_MS,
  EXPIRED_SESSION_MESSAGE,
  isRememberedWindowValid,
  normalizeTabSession,
  sealRememberedSession,
  openRememberedSessionRecord,
  sessionLockCopy,
} from '../src/browser/device-session.mjs';
import { launchBrowser } from './browser/cdp.mjs';
import { recoveryHost } from './browser/recovery-host.mjs';

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const serverBinary = process.env.NOISE_TEST_SERVER_BINARY || '';
const PIN = 'a'.repeat(64);
const OTHER_PIN = 'b'.repeat(64);
const ORIGIN = 'https://atelier.example';

// ---------------------------------------------------------------------------
// 1. Unit tests (pure crypto, fixed 7-day window, tamper detection, lock copy)
// ---------------------------------------------------------------------------

test('remembered session window enforces a fixed 7-day timeout and rejects skew/inflation', () => {
  assert.equal(REMEMBER_SESSION_MS, 7 * 24 * 60 * 60 * 1000);
  const t0 = Date.UTC(2026, 11, 20, 12, 0, 0);
  const exp = t0 + REMEMBER_SESSION_MS;
  assert.equal(isRememberedWindowValid(t0, exp, t0), true);
  assert.equal(isRememberedWindowValid(t0, exp, exp - 1), true);
  assert.equal(isRememberedWindowValid(t0, exp, exp), false);
  assert.equal(isRememberedWindowValid(t0, exp, exp + 60_000), false);
  // Inflated duration beyond 7 days is rejected.
  assert.equal(isRememberedWindowValid(t0, exp + 1, t0), false);
  // Small NTP drift (< 5 min) is tolerated; larger backward jump is rejected.
  assert.equal(isRememberedWindowValid(t0, exp, t0 - 60_000), true);
  assert.equal(isRememberedWindowValid(t0, exp, t0 - 10 * 60_000), false);
});

test('sealRememberedSession uses a non-extractable AES-GCM key bound to origin and fixed expiry', async () => {
  const t0 = Date.UTC(2026, 11, 20, 12, 0, 0);
  const token = 'BearerSecretToken_' + 'x'.repeat(30);
  const record = await sealRememberedSession({
    token,
    pin: PIN.toUpperCase(),
    createdAt: t0,
    expiresAt: t0 + REMEMBER_SESSION_MS,
    origin: ORIGIN,
  });
  assert.equal(record.v, 1);
  assert.equal(record.key.extractable, false, 'Web Crypto key must be non-extractable');
  assert.equal(record.iv.byteLength, 12);
  // Plaintext token must never appear in metadata or ciphertext.
  const cipherAscii = Buffer.from(record.ciphertext).toString('utf8');
  assert.equal(cipherAscii.includes(token), false);
  assert.equal(JSON.stringify({ ...record, ciphertext: undefined }).includes(token), false);

  const opened = await openRememberedSessionRecord(record, { nowMs: t0 + 3600_000, origin: ORIGIN });
  assert.equal(opened.status, 'valid');
  assert.deepEqual(opened.session, {
    token,
    pin: PIN,
    createdAt: t0,
    expiresAt: t0 + REMEMBER_SESSION_MS,
    remembered: true,
  });

  // Expired after fixed 7-day timeout.
  const expired = await openRememberedSessionRecord(record, {
    nowMs: t0 + REMEMBER_SESSION_MS,
    origin: ORIGIN,
  });
  assert.equal(expired.status, 'expired');
  assert.equal(expired.token, token);

  // Tampering with expiresAt or origin breaks AES-GCM AAD authentication.
  const tamperedExpiry = await openRememberedSessionRecord(
    { ...record, expiresAt: record.expiresAt + 1000 },
    { nowMs: t0 + 1000, origin: ORIGIN },
  );
  assert.equal(tamperedExpiry.status, 'invalid');
  const wrongOrigin = await openRememberedSessionRecord(record, {
    nowMs: t0 + 1000,
    origin: 'https://other.example',
  });
  assert.equal(wrongOrigin.status, 'invalid');
});

test('normalizeTabSession keeps private tab sessions and expires timed tab sessions', () => {
  const t0 = Date.UTC(2026, 11, 20, 12, 0, 0);
  const plain = normalizeTabSession({ token: 'tok1', pin: PIN }, t0);
  assert.equal(plain.status, 'valid');
  assert.equal(plain.session.remembered, false);
  assert.equal(plain.session.expiresAt, null);

  const timed = normalizeTabSession(
    { token: 'tok2', pin: PIN, createdAt: t0, expiresAt: t0 + REMEMBER_SESSION_MS },
    t0 + REMEMBER_SESSION_MS - 10,
  );
  assert.equal(timed.status, 'valid');
  assert.equal(timed.session.remembered, true);

  const expired = normalizeTabSession(
    { token: 'tok2', pin: PIN, createdAt: t0, expiresAt: t0 + REMEMBER_SESSION_MS },
    t0 + REMEMBER_SESSION_MS,
  );
  assert.equal(expired.status, 'expired');
  assert.equal(expired.token, 'tok2');
});

test('sessionLockCopy describes mic call, listen-only call, screen share, both, 7-day expiry, and chat-only locks', () => {
  const none = sessionLockCopy({ call: false, share: false });
  assert.equal(none.banner, 'Your session ended. Saved public messages are read only.');
  assert.equal(none.reauthNote, '');
  assert.equal(none.resumedStatus, '');

  const micCall = sessionLockCopy({ call: true, share: false, listenOnly: false });
  assert.match(micCall.banner, /disconnected your voice call/i);
  assert.match(micCall.reauthNote, /turn your microphone back on/i);
  assert.match(micCall.resumedStatus, /voice stays off/i);

  const listenCall = sessionLockCopy({ call: true, share: false, listenOnly: true });
  assert.match(listenCall.banner, /disconnected your voice call/i);
  assert.match(listenCall.reauthNote, /won’t rejoin the call/i);
  assert.equal(/microphone/i.test(listenCall.reauthNote), false, 'listen-only note does not mention microphone');

  const share = sessionLockCopy({ call: false, share: true });
  assert.match(share.banner, /stopped your screen share/i);
  assert.match(share.reauthNote, /screen share was stopped/i);
  assert.match(share.resumedStatus, /screen sharing stays off/i);

  const both = sessionLockCopy({ call: true, share: true });
  assert.match(both.banner, /voice call.*screen share/i);
  assert.match(both.reauthNote, /voice call and screen share were stopped/i);
  assert.match(both.resumedStatus, /voice and screen sharing stay off/i);

  const expired = sessionLockCopy({ expired: true });
  assert.match(expired.banner, /7-day sign-in on this browser ended/i);
  assert.match(expired.reauthNote, /7-day sign-in on this browser ended/i);

  const expiredMicCall = sessionLockCopy({ call: true, share: false, listenOnly: false, expired: true });
  assert.match(expiredMicCall.banner, /7-day sign-in on this browser ended.*disconnected your voice call/i);
  assert.match(expiredMicCall.reauthNote, /7-day sign-in on this browser ended.*turn your microphone back on/i);

  const expiredListenCall = sessionLockCopy({ call: true, share: false, listenOnly: true, expired: true });
  assert.match(expiredListenCall.banner, /7-day sign-in on this browser ended.*disconnected your voice call/i);
  assert.match(expiredListenCall.reauthNote, /7-day sign-in on this browser ended.*won’t rejoin the call/i);
  assert.equal(/microphone/i.test(expiredListenCall.reauthNote), false);

  const expiredShare = sessionLockCopy({ call: false, share: true, expired: true });
  assert.match(expiredShare.banner, /7-day sign-in on this browser ended.*stopped your screen share/i);
  assert.match(expiredShare.reauthNote, /7-day sign-in on this browser ended.*screen share was stopped/i);

  const expiredBoth = sessionLockCopy({ call: true, share: true, expired: true });
  assert.match(expiredBoth.banner, /7-day sign-in on this browser ended.*voice call.*screen share/i);
  assert.match(expiredBoth.reauthNote, /7-day sign-in on this browser ended.*voice call and screen share were stopped/i);
});

// ---------------------------------------------------------------------------
// 2. Headless Chromium end-to-end tests against real src/browser/ files
// ---------------------------------------------------------------------------

function createMockHost() {
  let tokenSeq = 0;
  // token -> WHO record
  const activeTokens = new Map();
  const retiredTokens = [];
  const signInRequests = [];
  let offlineMode = false;
  let nextExpirySec = null;
  let sharedVideoTrack = null;

  const SERVER_INFO = { name: 'Atelier', icon_hash: null };
  const USERS = {
    ari: {
      member_id: 1,
      display_name: 'Ari',
      username: 'ari',
      rank: 'member',
      server_pin: PIN,
      server_version: '2.0.0-rc.17',
      server: SERVER_INFO,
    },
    mina: {
      member_id: 2,
      display_name: 'Mina',
      username: 'mina',
      rank: 'owner',
      server_pin: PIN,
      server_version: '2.0.0-rc.17',
      server: SERVER_INFO,
    },
  };
  const WHO_GUEST = {
    member_id: 3,
    display_name: 'GuestFox',
    username: null,
    rank: 'member',
    server_pin: PIN,
    server_version: '2.0.0-rc.17',
    server: SERVER_INFO,
  };

  const CHANNELS = {
    channels: [
      { channel_id: 1, name: 'general', kind: 'text', private: false, accessible: true, topic: 'Notes', position: 0 },
      { channel_id: 2, name: 'lounge', kind: 'voice', private: false, accessible: true, topic: '', position: 1 },
    ],
    dms: [],
    sections: [],
    server: SERVER_INFO,
  };

  const MEMBERS = {
    members: [
      { member_id: 1, display_name: 'Ari', username: 'ari', rank: 'member', joined_at: 1700000000, portrait: 0 },
      { member_id: 2, display_name: 'Mina', username: 'mina', rank: 'owner', joined_at: 1700000000, portrait: 1 },
      { member_id: 3, display_name: 'GuestFox', username: null, rank: 'member', joined_at: 1700000000, portrait: 2 },
    ],
  };

  // Enough messages to make #feed genuinely scrollable for reading-position assertions.
  const baseTime = Date.now() - 40 * 60_000;
  const FEED_MESSAGES = Array.from({ length: 30 }, (_, i) => ({
    seq: i + 1,
    message_id: `m${i + 1}`,
    channel_id: 1,
    author_id: (i % 2) + 1,
    created_at_ms: baseTime + i * 60_000,
    body: `Public release note line ${i + 1}: verifying scroll restoration and read-only lock behavior.`,
    attachments: [],
    reactions: [],
  }));

  const historyFor = (channelId) => ({
    channel_id: channelId,
    server_time_ms: Date.now(),
    messages: channelId === 1 ? FEED_MESSAGES : [],
    updates: [],
    deletions: [],
    policy: { retention_secs: null, max_file_bytes: 8388608, max_attachments_per_message: 4 },
    next_after_seq: channelId === 1 ? FEED_MESSAGES.length : 0,
    next_change_seq: channelId === 1 ? FEED_MESSAGES.length : 0,
    current_change_seq: channelId === 1 ? FEED_MESSAGES.length : 0,
    has_more: false,
    has_more_deletions: false,
  });

  const assetMap = new Map([
    ['/client/', { file: path.join(repoRoot, 'src/browser/index.html'), mime: 'text/html; charset=utf-8' }],
    ['/offline.mjs', { file: path.join(repoRoot, 'src/browser/offline.mjs'), mime: 'text/javascript; charset=utf-8' }],
    ['/client/icon.svg', { file: path.join(repoRoot, 'assets/icon.svg'), mime: 'image/svg+xml' }],
    ['/client/portraits.svg', { file: path.join(repoRoot, 'assets/portraits.svg'), mime: 'image/svg+xml' }],
    ['/client/wordmark.svg', { file: path.join(repoRoot, 'assets/wordmark.svg'), mime: 'image/svg+xml' }],
  ]);
  const extMime = {
    '.mjs': 'text/javascript; charset=utf-8',
    '.js': 'text/javascript; charset=utf-8',
    '.css': 'text/css; charset=utf-8',
    '.webmanifest': 'application/manifest+json',
    '.svg': 'image/svg+xml',
    '.png': 'image/png',
    '.woff2': 'font/woff2',
  };

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    if (url.pathname === '/api/v1/request' && req.method === 'POST') {
      if (offlineMode) {
        req.socket.destroy();
        return;
      }
      const chunks = [];
      for await (const c of req) chunks.push(c);
      const body = JSON.parse(Buffer.concat(chunks).toString('utf8'));
      const area = body.request?.area;
      const cmd = body.request?.command || {};
      const reqPin = req.headers['x-noise-server-pin'];
      const ok = (result) => {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: true, result }));
      };
      const fail = (error, status = 200) => {
        res.writeHead(status, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: false, error }));
      };
      if (reqPin && String(reqPin).toLowerCase() !== PIN) {
        return fail('server_identity_changed', 409);
      }
      if (area === 'account' && ['recover', 'redeem_reset'].includes(cmd.op)) {
        const code = cmd.recovery_code ?? cmd.reset_code;
        if (cmd.username !== 'ari' || reqPin !== PIN) return fail('invalid_credentials');
        const who = USERS[code === 'wrong-account' ? 'mina' : 'ari'];
        const token = 'reset_' + (++tokenSeq) + '_'.repeat(32);
        activeTokens.set(token, who);
        return ok({ ...who, token, recovery_code: 'new-code', expires_at: nextExpirySec });
      }
      if (area === 'account' && cmd.op === 'sign_in') {
        signInRequests.push({ ...cmd });
        const who = USERS[cmd.username];
        if (!who || cmd.password !== 'correct-pass-99') {
          return fail('invalid_credentials');
        }
        const tok = `tok_${++tokenSeq}_${who.username}_${'z'.repeat(30)}`;
        activeTokens.set(tok, who);
        const extra = {};
        if (cmd.remember_device === true) {
          // Match the real Rust host contract: Unix seconds in `expires_at`.
          extra.expires_at = nextExpirySec != null
            ? nextExpirySec
            : Math.floor(Date.now() / 1000) + Math.floor(REMEMBER_SESSION_MS / 1000);
          nextExpirySec = null;
        }
        return ok({ ...who, token: tok, ...extra });
      }
      if (area === 'account' && cmd.op === 'sign_out') {
        if (body.session) {
          activeTokens.delete(body.session);
          retiredTokens.push(body.session);
        }
        return ok({ signed_out: true });
      }
      if (area === 'account' && cmd.op === 'preview_invite') {
        return ok({ status: 'valid', server: SERVER_INFO, remaining_uses: 3 });
      }
      if (area === 'account' && cmd.op === 'join') {
        if (!cmd.join_secret) return fail('invalid_input:join_secret');
        const guestWho = { ...WHO_GUEST, display_name: cmd.display_name || WHO_GUEST.display_name };
        activeTokens.set(cmd.join_secret, guestWho);
        return ok({ member_id: guestWho.member_id, display_name: guestWho.display_name });
      }
      const who = body.session ? activeTokens.get(body.session) : null;
      if (!who) {
        return fail('unauthenticated');
      }
      if (area === 'account' && cmd.op === 'whoami') return ok(who);
      if (area === 'account' && cmd.op === 'upgrade' && !who.username) {
        const account = { ...who, username:cmd.username.toLowerCase() };
        activeTokens.set(body.session, account);
        return ok({ ...account, recovery_code:'sample-code' });
      }
      if (area === 'account' && cmd.op === 'list_channels') return ok(CHANNELS);
      if (area === 'account' && cmd.op === 'check_channel') {
        return ok({ member_id: who.member_id, channel_id: cmd.channel_id, private: false });
      }
      if (area === 'account' && cmd.op === 'list_members') {
        // The fixture reuses one guest member ID. A roster refresh must agree
        // with whoami even when the new invite chose a different display name.
        return ok({ members: MEMBERS.members.map(member => member.member_id === who.member_id
          ? { ...member, display_name: who.display_name } : member) });
      }
      if (area === 'account' && cmd.op === 'my_permissions') {
        const perms = ['view_channels', 'send_messages', 'connect_voice', 'speak', 'stream'];
        return ok({ is_owner: who.rank === 'owner', highest_role_position: 1, server: perms, channels: { '1': perms, '2': perms } });
      }
      if (area === 'account' && cmd.op === 'list_roles') return ok({ roles: [] });
      if (area === 'account' && cmd.op === 'list_emojis') return ok({ emojis: [] });
      if (area === 'account' && cmd.op === 'list_soundboard') return ok({ clips: [] });
      if (area === 'account' && (cmd.op === 'pending_voice_invites' || cmd.op === 'list_voice_invites')) {
        return ok({ invites: [] });
      }
      if (area === 'account' && cmd.op === 'online_members') {
        return ok({
          members: [
            { member_id: 1, display_name: 'Ari', rank: 'member', voice_channel: cmd.voice_channel ?? null, voice_mode: cmd.voice?.mode ?? null },
            { member_id: 2, display_name: 'Mina', rank: 'owner', voice_channel: 2, voice_mode: 'mic' },
          ],
          ...(cmd.voice_channel ? { voice_id: 'v-1' } : {}),
        });
      }
      if (area === 'history' && cmd.op === 'read_state') {
        return ok({ read: [{ channel_id: 1, last_read_seq: FEED_MESSAGES.length, latest_seq: FEED_MESSAGES.length, unread: 0, mentions: 0 }] });
      }
      if (area === 'history' && cmd.op === 'sync') return ok(historyFor(cmd.channel_id ?? 1));
      if (area === 'history' && cmd.op === 'get_receipt') return ok({ status: 'not_found' });
      if (area === 'history' && cmd.op === 'get_policy') return ok({ max_bytes: 8388608, allowed_types: [] });
      if (area === 'presence') {
        const tracks = sharedVideoTrack ? [sharedVideoTrack] : [];
        return ok({ tracks, members: [2], voice_members: [2], streaming_version: 1 });
      }
      if (area === 'streaming' && (cmd.op === 'preview' || cmd.op === 'preview_share')) {
        return ok({
          codec: 'vp8',
          order: ['vp8'],
          decoders: [],
          current_streams: [],
          assumed_viewers: [],
          grant_kbps: 6000,
          forwarded_kbps: 0,
          current_kbps: 0,
          projected_kbps: 2000,
          budget_kbps: null,
        });
      }
      if (body.request?.rtc || area === 'rtc' || body.request?.sdp) {
        const maps = body.request?.command?.tracks || body.request?.tracks || [];
        const vid = Array.isArray(maps) ? maps.find((m) => m.kind === 'video' && m.direction === 'publish') : null;
        if (vid) {
          sharedVideoTrack = {
            kind: 'video',
            member_id: who.member_id,
            track: vid.track ?? 1,
            generation: 1,
            codec: vid.codec || 'vp8',
            rendition_of: null,
          };
        }
        return ok({ sdp: 'v=0\r\n', type: 'answer', voice_id: 'v-1' });
      }
      if (area === 'events' && cmd.op === 'wait') {
        await new Promise((r) => setTimeout(r, 120));
        return ok({ seq: FEED_MESSAGES.length, events: [] });
      }
      return ok({});
    }
    if (url.pathname === '/client/version.json') {
      res.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
      return res.end(JSON.stringify({ build: 'test', windows: '2.0.0-rc.17' }));
    }
    const mapped = assetMap.get(url.pathname);
    if (mapped && fs.existsSync(mapped.file)) {
      res.writeHead(200, { 'Content-Type': mapped.mime });
      return res.end(fs.readFileSync(mapped.file));
    }
    if (url.pathname.startsWith('/client/')) {
      const rel = url.pathname.slice('/client/'.length);
      if (!rel.includes('..')) {
        const target = path.join(repoRoot, 'src/browser', rel);
        if (fs.existsSync(target) && fs.statSync(target).isFile()) {
          res.writeHead(200, { 'Content-Type': extMime[path.extname(target)] || 'application/octet-stream' });
          return res.end(fs.readFileSync(target));
        }
      }
    }
    res.writeHead(404);
    res.end('not found');
  });

  return {
    server,
    activeTokens,
    retiredTokens,
    signInRequests,
    setOffline(v) { offlineMode = v; },
    setNextExpirySec(sec) { nextExpirySec = sec; },
    revokeAll() { activeTokens.clear(); sharedVideoTrack = null; },
    mintUser(name) {
      const who = USERS[name];
      const tok = `mint_${++tokenSeq}_${name}_${'m'.repeat(30)}`;
      activeTokens.set(tok, who);
      return tok;
    },
    mintGuest() {
      const tok = `guest_${++tokenSeq}_${'g'.repeat(34)}`;
      activeTokens.set(tok, WHO_GUEST);
      return tok;
    },
  };
}

const mediaStubScript = `(() => {
  window.__mediaCounts = { peers: 0, closedPeers: 0, mic: 0, display: 0, stoppedTracks: 0 };
  class FakePeer {
    constructor() {
      window.__mediaCounts.peers++;
      this.iceConnectionState = 'connected';
      this.iceGatheringState = 'complete';
      this.connectionState = 'connected';
      this.localDescription = { type: 'offer', sdp: 'v=0\\r\\n' };
      this.signalingState = 'stable';
      this._tracks = [];
    }
    addEventListener() {}
    removeEventListener() {}
    addTrack(t) { this._tracks.push(t); return { track: t, getParameters: () => ({ encodings: [{}] }), setParameters: async () => {}, replaceTrack: async () => {} }; }
    addTransceiver() { return { setCodecPreferences() {}, sender: { replaceTrack: async () => {}, getParameters: () => ({ encodings: [{}] }), setParameters: async () => {} }, receiver: { track: null } }; }
    createOffer() { return Promise.resolve({ type: 'offer', sdp: 'v=0\\r\\n' }); }
    setLocalDescription(d) { this.localDescription = d; return Promise.resolve(); }
    setRemoteDescription() { queueMicrotask(() => { this.oniceconnectionstatechange?.(); this.onconnectionstatechange?.(); }); return Promise.resolve(); }
    getStats() { return Promise.resolve(new Map()); }
    getSenders() { return []; }
    getReceivers() { return []; }
    close() { if (this.connectionState !== 'closed') { window.__mediaCounts.closedPeers++; this.connectionState = 'closed'; this.iceConnectionState = 'closed'; } }
  }
  window.RTCPeerConnection = FakePeer;
  const fakeTrack = (kind) => ({
    kind, id: 'fake-' + kind + '-' + Math.random().toString(36).slice(2),
    label: 'Synthetic ' + kind, enabled: true, readyState: 'live',
    stop() { if (this.readyState !== 'ended') { this.readyState = 'ended'; window.__mediaCounts.stoppedTracks++; } },
    getSettings() { return kind === 'video' ? { width: 1280, height: 720, frameRate: 30 } : {}; },
    applyConstraints: async () => {},
    addEventListener() {}, removeEventListener() {},
  });
  const fakeStream = (kinds) => {
    const tracks = kinds.map(fakeTrack);
    return {
      getTracks: () => tracks,
      getAudioTracks: () => tracks.filter(t => t.kind === 'audio'),
      getVideoTracks: () => tracks.filter(t => t.kind === 'video'),
      removeTrack(t) { const i = tracks.indexOf(t); if (i >= 0) tracks.splice(i, 1); },
    };
  };
  const makeRealAudioStream = () => {
    const ctx = new (window.AudioContext || window.webkitAudioContext)();
    const osc = ctx.createOscillator();
    const dest = ctx.createMediaStreamDestination();
    osc.connect(dest);
    osc.start();
    const stream = dest.stream;
    for (const tr of stream.getAudioTracks()) {
      const origStop = tr.stop.bind(tr);
      let counted = false;
      tr.stop = () => {
        if (!counted) { counted = true; window.__mediaCounts.stoppedTracks++; }
        try { osc.stop(); } catch {}
        ctx.close().catch(() => {});
        return origStop();
      };
    }
    return stream;
  };
  if (navigator.mediaDevices) {
    navigator.mediaDevices.getUserMedia = async () => { window.__mediaCounts.mic++; return makeRealAudioStream(); };
    navigator.mediaDevices.getDisplayMedia = async () => { window.__mediaCounts.display++; return fakeStream(['video']); };
    navigator.mediaDevices.enumerateDevices = async () => [{ kind: 'audioinput', deviceId: 'd1', label: 'Studio Mic' }];
  }
})();`;

// Where the client stood, for a timeout report. CI logs are public: only
// booleans, fixed labels and counts, never text from the page.
const describeClient = async (b) => {
  const view = await b.evaluate(`(() => {
    const el = (id) => document.getElementById(id);
    const shown = (id) => (el(id) ? !el(id).hidden : null);
    const states = ['loading', 'valid', 'expired', 'exhausted', 'revoked', 'unknown', 'unreachable', 'mismatch'];
    const inviteState = el('inv-card')?.dataset.state;
    return JSON.stringify({
      client: location.pathname === '/client/',
      loaded: document.readyState === 'complete',
      signIn: shown('entry'),
      signInNotice: !!el('login-status')?.textContent,
      invite: shown('invite'),
      inviteState: shown('invite') ? (states.includes(inviteState) ? inviteState : 'other') : null,
      workspace: shown('panes'),
      named: !!el('user-name')?.textContent,
      sessionBanner: shown('session-banner'),
      online: navigator.onLine,
      tabSession: !!sessionStorage.getItem('noise.web.session.v1'),
      legacyGuest: !!localStorage.getItem('noise.web.guest.v1'),
      serviceWorker: !!navigator.serviceWorker?.controller,
    });
  })()`, { timeoutMs: 3000 }).catch(() => 'unavailable');
  // Still running: startup is waiting on storage, a lock or the host.
  const startup = await startupDone(b, 1500).then(
    () => 'finished',
    (e) => (/CDP timeout/.test(e.message) ? 'still running' : 'failed'),
  );
  return `state ${view} startup: ${startup}, page errors: ${b.pageErrors.length}`;
};

const waitFor = async (b, desc, expr, timeout = 15000) => {
  const end = Date.now() + timeout;
  let checkThrew = false;
  while (Date.now() < end) {
    if (await b.evaluate(expr).catch(() => { checkThrew = true; return false; })) return;
    await new Promise((r) => setTimeout(r, 40));
  }
  throw new Error(
    'Timeout waiting for ' + desc +
    '\n  ' + await describeClient(b) + (checkThrew ? ', check threw: true' : ''),
  );
};

const waitUntil = async (desc, fn, timeout = 10000) => {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    if (await fn()) return;
    await new Promise((r) => setTimeout(r, 40));
  }
  throw new Error('Timeout waiting for ' + desc);
};

// index.html ships with the sign-in form visible and the workspace hidden, and
// app.mjs decides what to restore across awaits (protected storage, the host)
// in its top-level await. A wait on the sign-in or invite screen is therefore
// true before that decision is made: "did not restore" would pass on the static
// markup alone, and storage seeded for the NEXT page load can be consumed by
// the page still starting up (it migrates a legacy guest out of localStorage).
// Importing the page's own entry module returns the instance already loading:
// it resolves once startup has finished and rejects if startup threw.
const startupDone = (b, timeoutMs) => b.evaluate(`(() => {
  const entry = document.querySelector('script[type="module"][src$="/app.mjs"]');
  if (!entry) throw new Error('client entry module not found on ' + location.pathname);
  return import(entry.src).then(() => true);
})()`, { timeoutMs });
const clientSettled = async (b, timeoutMs = 20000) => {
  try {
    await startupDone(b, timeoutMs);
  } catch (e) {
    if (!/CDP timeout/.test(e.message)) throw e;
    throw new Error('Client startup did not finish within ' + timeoutMs + ' ms\n  ' + await describeClient(b));
  }
};

// For a state the client must END UP in (signed out, invite page): wait for it,
// let startup finish, then require that it still holds.
const settledOn = async (b, desc, expr, timeout) => {
  await waitFor(b, desc, expr, timeout);
  await clientSettled(b);
  assert.equal(!!(await b.evaluate(expr)), true, desc + ' (still true once client startup finished)');
};
const SIGNED_OUT = "!document.getElementById('entry').hidden && document.getElementById('panes').hidden";
// Sign-out shows the sign-in screen when the local purge commits and finishes
// (the button is released) once the host has answered. A sign-in submitted in
// between is dropped when sign-out completes, so the next sign-in waits for it.
const SIGN_OUT_DONE = SIGNED_OUT + " && !document.getElementById('logout').disabled";

const readIdbRecord = (b, key = 'current') => b.evaluate(`new Promise((resolve) => {
  const req = indexedDB.open('noise-device-session-v1', 1);
  req.onupgradeneeded = () => { if (!req.result.objectStoreNames.contains('session')) req.result.createObjectStore('session'); };
  req.onsuccess = () => {
    const db = req.result;
    const tx = db.transaction('session', 'readonly');
    const g = tx.objectStore('session').get(${JSON.stringify(key)});
    g.onsuccess = () => {
      const r = g.result;
      db.close();
      if (!r) return resolve(null);
      resolve({
        v: r.v,
        kind: r.kind,
        extractable: r.key?.extractable,
        createdAt: r.createdAt,
        expiresAt: r.expiresAt,
        tokenHash: r.tokenHash,
        hasCiphertext: r.ciphertext instanceof Uint8Array && r.ciphertext.byteLength > 0,
        cipherTextUtf8: new TextDecoder('utf-8', { fatal: false }).decode(r.ciphertext),
        keys: Object.keys(r),
      });
    };
    g.onerror = () => { db.close(); resolve(null); };
  };
  req.onerror = () => resolve(null);
})`);

test('browser sign-in persistence, offline/pin/guest/desktop preservation, and caller lock UX', { timeout: 120000 }, async (t) => {
  const host = createMockHost();
  await new Promise((r) => host.server.listen(0, '127.0.0.1', r));
  const origin = `http://127.0.0.1:${host.server.address().port}`;
  const browsers = [];

  try {
    // --- A. Default private/tab login, Remember 7 days, fixed timeout, pin, offline, failed save, expiry, token-scoped logout ---
    const b = await launchBrowser({ label: 'auth-persist', disableGpu: true });
    browsers.push(b);
    await b.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
    await b.navigate(origin + '/client/');
    await waitFor(b, 'login screen', "!document.getElementById('entry').hidden && !document.getElementById('login').hidden");

    await t.test('default browser login is unchecked, omits remember_device, and writes no localStorage token or password', async () => {
      const initial = await b.evaluate(`({
        visible: !document.getElementById('login-remember-field').hidden,
        checked: document.getElementById('login-remember').checked,
        disabled: document.getElementById('login-remember').disabled,
      })`);
      assert.deepEqual(initial, { visible: true, checked: false, disabled: false });

      const reqBefore = host.signInRequests.length;
      await b.evaluate(`(() => {
        document.getElementById('username').value = 'ari';
        document.getElementById('password').value = 'correct-pass-99';
        document.getElementById('login').requestSubmit();
      })()`);
      await waitFor(b, 'signed in', "!document.getElementById('panes').hidden && document.querySelectorAll('#feed [data-seq]').length >= 2");

      const cmd = host.signInRequests[reqBefore];
      assert.equal(cmd.username, 'ari');
      assert.equal('remember_device' in cmd, false, 'remember_device must be omitted when not opted in');

      const storage = await b.evaluate(`({
        tab: JSON.parse(sessionStorage.getItem('noise.web.session.v1') || 'null'),
        local: Object.entries(localStorage),
      })`);
      assert.ok(storage.tab?.token && storage.tab?.pin === PIN);
      assert.equal(storage.tab.expiresAt, undefined, 'private tab session has no remembered expiry');
      const localDump = JSON.stringify(storage.local);
      assert.equal(localDump.includes(storage.tab.token), false, 'no bearer token in localStorage');
      assert.equal(localDump.includes('correct-pass-99'), false, 'no password in localStorage');
      assert.equal(await readIdbRecord(b), null, 'private tab login writes no remembered device record');

      // Simulate browser restart / new tab (clear sessionStorage, reload) -> must require sign-in again.
      await b.evaluate(`sessionStorage.clear()`);
      await b.navigate('about:blank');
      await b.navigate(origin + '/client/');
      await settledOn(b, 'returned to sign-in after tab close', SIGNED_OUT);
    });

    await t.test('explicit Remember for 7 days sends remember_device: true, encrypts in IndexedDB, survives restart with fixed timeout, and works offline', async () => {
      const reqBefore = host.signInRequests.length;
      await b.evaluate(`(() => {
        document.getElementById('username').value = 'ari';
        document.getElementById('password').value = 'correct-pass-99';
        document.getElementById('login-remember').checked = true;
        document.getElementById('login').requestSubmit();
      })()`);
      await waitFor(b, 'signed in remembered', "!document.getElementById('panes').hidden && document.querySelectorAll('#feed [data-seq]').length >= 2");

      const cmd = host.signInRequests[reqBefore];
      assert.equal(cmd.remember_device, true, 'remember_device: true must be sent when opted in');

      const tab1 = await b.evaluate(`JSON.parse(sessionStorage.getItem('noise.web.session.v1'))`);
      const rec1 = await readIdbRecord(b);
      assert.ok(rec1 && rec1.hasCiphertext);
      assert.equal(rec1.extractable, false, 'non-extractable Web Crypto key stored in IndexedDB');
      assert.ok(
        rec1.expiresAt - rec1.createdAt <= REMEMBER_SESSION_MS &&
        rec1.expiresAt - rec1.createdAt >= REMEMBER_SESSION_MS - 5000,
        `fixed 7-day window from Unix seconds expires_at: ${rec1.expiresAt - rec1.createdAt}`,
      );
      assert.equal(rec1.expiresAt % 1000, 0, 'expiresAt reflects server Unix-second expires_at');
      assert.equal(tab1.expiresAt, rec1.expiresAt, 'sessionStorage carries matching expiresAt');
      assert.equal(rec1.cipherTextUtf8.includes(tab1.token), false, 'ciphertext does not contain plaintext token');
      assert.equal(rec1.keys.includes('token'), false, 'record has no plaintext token property');
      const localDump = await b.evaluate(`JSON.stringify(Object.entries(localStorage))`);
      assert.equal(localDump.includes(tab1.token), false, 'no plaintext bearer token in localStorage');
      assert.equal(localDump.includes('correct-pass-99'), false, 'no password in localStorage');

      // Simulate browser restart (empty sessionStorage) -> auto-restores without sliding expiresAt!
      await b.evaluate(`sessionStorage.clear()`);
      await b.navigate('about:blank');
      await b.navigate(origin + '/client/');
      await waitFor(b, 'restored after restart', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'Ari'");

      const rec2 = await readIdbRecord(b);
      assert.equal(rec2.createdAt, rec1.createdAt, 'createdAt stays fixed across restarts');
      assert.equal(rec2.expiresAt, rec1.expiresAt, 'expiresAt stays fixed across restarts (not sliding)');

      // Mismatched invite pin in URL hash (fresh tab load) does NOT auto-open with the remembered session!
      await b.evaluate(`sessionStorage.clear()`);
      await b.navigate('about:blank');
      await b.navigate(`${origin}/client/#${OTHER_PIN}.${'A'.repeat(43)}`);
      await settledOn(b, 'invite mismatch screen', "!document.getElementById('invite').hidden && document.getElementById('panes').hidden");
      assert.equal(await b.evaluate(`sessionStorage.getItem('noise.web.session.v1')`), null, 'mismatched invite opens no session from the remembered sign-in');
      assert.ok(await readIdbRecord(b), 'visiting a mismatched invite keeps the remembered sign-in');

      // Offline restart with valid remembered session reopens cached workspace + offline banner!
      host.setOffline(true);
      try {
        await b.navigate('about:blank');
        await b.navigate(origin + '/client/');
        await waitFor(
          b,
          'offline reopen from remembered session',
          "!document.getElementById('panes').hidden && !document.getElementById('offline-banner').hidden && document.querySelectorAll('#feed [data-seq]').length >= 2",
          25000,
        );
      } finally {
        host.setOffline(false);
      }
    });

    await t.test('failed remember save clears previous account X, keeps tab expiry timer, and never restores X', async () => {
      // Account X (Ari) is currently remembered in IndexedDB.
      assert.ok(await readIdbRecord(b), 'account X remembered before switch');
      await b.evaluate(`sessionStorage.clear()`);
      await b.navigate('about:blank');
      await b.navigate(origin + '/client/');
      await waitFor(b, 'restored X', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'Ari'");

      // Clear sessionStorage, open sign-in screen via a different path, keeping X in IndexedDB,
      // then fail the NEXT indexedDB.open('noise-device-session-v1') call (the save) while allowing cleanup.
      const prevRec = await readIdbRecord(b);
      assert.ok(prevRec);
      const shortExpirySec = Math.ceil(Date.now() / 1000) + 1;
      host.setNextExpirySec(shortExpirySec);
      await b.evaluate(`(() => {
        // Put UI back on sign-in without wiping X's IndexedDB record: simulate signing in as Y while X was stored.
        document.getElementById('entry').hidden = false;
        document.getElementById('panes').hidden = true;
        document.getElementById('login').hidden = false;
        document.getElementById('submit-login').disabled = false;
        const origOpen = indexedDB.open.bind(indexedDB);
        let failedOnce = false;
        indexedDB.open = function(name, version) {
          if (name === 'noise-device-session-v1' && !failedOnce) {
            failedOnce = true;
            throw new DOMException('Simulated quota error', 'QuotaExceededError');
          }
          return origOpen(name, version);
        };
        document.getElementById('username').value = 'mina';
        document.getElementById('password').value = 'correct-pass-99';
        document.getElementById('login-remember').checked = true;
        document.getElementById('login').requestSubmit();
      })()`);
      await waitFor(b, 'signed in as Y', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'Mina'");
      await waitFor(b, 'failed save notice shown', "document.getElementById('channel-description').textContent.includes('Couldn’t remember this browser')");
      assert.equal(await readIdbRecord(b), null, 'previous account X record was cleared after failed save');
      const tabAfterFail = await b.evaluate(`JSON.parse(sessionStorage.getItem('noise.web.session.v1'))`);
      assert.equal(tabAfterFail?.expiresAt, shortExpirySec * 1000, 'tab session retains host expires_at even when IDB save failed');
      await waitFor(b, 'tab expiry timer still fires after failed save', "!document.getElementById('session-banner').hidden");
      assert.match(await b.evaluate(`document.getElementById('session-banner-text').textContent`), /7-day sign-in on this browser ended/i);

      // Clearing sessionStorage and reloading must land on sign-in screen, NEVER restoring X!
      await b.evaluate(`sessionStorage.clear()`);
      await b.navigate('about:blank');
      await b.navigate(origin + '/client/');
      await settledOn(b, 'lands on sign-in not X', SIGNED_OUT);
    });

    await t.test('expired local record deletes immediately even offline, sends best-effort sign_out online, and startup refusal shows clear copy', async () => {
      // Seed an expired remembered session and go OFFLINE first: must delete immediately even when offline!
      const tokOffline = host.mintUser('ari');
      await b.evaluate(`(async () => {
        const { saveRememberedSession, REMEMBER_SESSION_MS } = await import('/client/device-session.mjs');
        await saveRememberedSession({
          token: ${JSON.stringify(tokOffline)},
          pin: ${JSON.stringify(PIN)},
          nowMs: Date.now() - REMEMBER_SESSION_MS - 5000,
        });
        sessionStorage.clear();
      })()`);
      host.setOffline(true);
      try {
        await b.navigate('about:blank');
        await b.navigate(origin + '/client/');
        await waitUntil('expired record deleted while offline', async () => (await readIdbRecord(b)) === null);
        await waitFor(b, 'offline expired notice', `document.getElementById('login-status').textContent === ${JSON.stringify(EXPIRED_SESSION_MESSAGE)}`);
        await clientSettled(b);
        assert.equal(await b.evaluate(SIGNED_OUT), true, 'expired sign-in stays on the sign-in screen offline');
      } finally {
        host.setOffline(false);
      }

      // Now seed an expired remembered session ONLINE: deletes local record, shows notice, and sends a
      // best-effort sign_out request (helpful for pre-RC17 hosts; RC17 hosts enforce expiry directly).
      const tokOnline = host.mintUser('ari');
      await b.evaluate(`(async () => {
        const { saveRememberedSession, REMEMBER_SESSION_MS } = await import('/client/device-session.mjs');
        await saveRememberedSession({
          token: ${JSON.stringify(tokOnline)},
          pin: ${JSON.stringify(PIN)},
          nowMs: Date.now() - REMEMBER_SESSION_MS - 5000,
        });
        sessionStorage.clear();
      })()`);
      await b.navigate('about:blank');
      await b.navigate(origin + '/client/');
      await waitUntil('expired record deleted online', async () => (await readIdbRecord(b)) === null);
      await waitUntil('best-effort sign_out sent online', () => host.retiredTokens.includes(tokOnline));
      await waitFor(b, 'online expired notice', `document.getElementById('login-status').textContent === ${JSON.stringify(EXPIRED_SESSION_MESSAGE)}`);
      await clientSettled(b);
      assert.equal(await b.evaluate(SIGNED_OUT), true, 'expired sign-in stays on the sign-in screen online');

      // Startup refusal of a remembered token that still looks locally valid (host clock ahead or revoked):
      // never leaks raw "unauthenticated", clears local record, and shows clear sign-in guidance.
      const tokRefused = 'revoked_before_start_' + 'r'.repeat(24);
      await b.evaluate(`(async () => {
        const { saveRememberedSession } = await import('/client/device-session.mjs');
        await saveRememberedSession({ token: ${JSON.stringify(tokRefused)}, pin: ${JSON.stringify(PIN)} });
        sessionStorage.clear();
      })()`);
      await b.navigate('about:blank');
      await b.navigate(origin + '/client/');
      await waitFor(
        b,
        'startup refusal message shown',
        "!document.getElementById('entry').hidden && document.getElementById('login-status').textContent === 'Your saved sign-in on this browser ended. Sign in again.'",
      );
      await clientSettled(b);
      assert.equal(await b.evaluate(SIGNED_OUT), true, 'refused sign-in stays on the sign-in screen');
      assert.equal(await readIdbRecord(b), null, 'refused remembered record deleted on startup');
    });

    await t.test('a refused saved pin retires the tab and remembered token without sending sign-out', async () => {
      const saved = { token: host.mintUser('ari'), pin: OTHER_PIN };
      await b.evaluate(`(async () => {
        const { saveRememberedSession } = await import('/client/device-session.mjs');
        const saved = ${JSON.stringify(saved)};
        await saveRememberedSession(saved);
        sessionStorage.setItem('noise.web.session.v1', JSON.stringify(saved));
      })()`);
      await b.navigate('about:blank');
      await b.navigate(origin + '/client/');
      await settledOn(b, 'pin refused', SIGNED_OUT);
      assert.equal(await b.evaluate("sessionStorage.getItem('noise.web.session.v1') === null"), true);
      await waitUntil('matching remembered token retired', async () => (await readIdbRecord(b)) === null);
      assert.equal(host.retiredTokens.includes(saved.token), false);
    });

    await t.test('sign-out is token-scoped: signing out a private tab as Y preserves X remembered record', async () => {
      // Remember X (Ari) in IndexedDB.
      const tokX = host.mintUser('ari');
      const tokY = host.mintUser('mina');
      await b.evaluate(`(async () => {
        const { saveRememberedSession } = await import('/client/device-session.mjs');
        await saveRememberedSession({ token: ${JSON.stringify(tokX)}, pin: ${JSON.stringify(PIN)} });
        sessionStorage.setItem('noise.web.session.v1', JSON.stringify({ token: ${JSON.stringify(tokY)}, pin: ${JSON.stringify(PIN)} }));
      })()`);
      await b.navigate('about:blank');
      await b.navigate(origin + '/client/');
      await waitFor(b, 'Y tab signed in', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'Mina'");

      // Sign out of Y -> must NOT delete X's remembered record!
      await b.evaluate(`document.getElementById('logout').click()`);
      await waitFor(b, 'Y signed out', "!document.getElementById('entry').hidden && document.getElementById('panes').hidden");
      const stillX = await readIdbRecord(b);
      assert.ok(stillX, 'X remembered record preserved when private tab Y signs out');

      // Reopening with empty sessionStorage restores X, and signing out as X clears X!
      await b.navigate('about:blank');
      await b.navigate(origin + '/client/');
      await waitFor(b, 'X restored', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'Ari'");
      await b.evaluate(`document.getElementById('logout').click()`);
      await waitFor(b, 'X signed out', "!document.getElementById('entry').hidden && document.getElementById('panes').hidden");
      assert.equal(await readIdbRecord(b), null, 'signing out as X deletes X remembered record');
    });

    await t.test('lock broadcast during delayed IndexedDB save is never missed', async () => {
      await b.navigate('about:blank');
      await b.navigate(origin + '/client/');
      await settledOn(b, 'login ready for race test', SIGNED_OUT);
      await b.evaluate(`(() => {
        const origPut = IDBObjectStore.prototype.put;
        let hooked = false;
        IDBObjectStore.prototype.put = function(value, key) {
          if (!hooked && key === 'current' && value && value.v === 1 && value.tokenHash) {
            hooked = true;
            // Send a sibling-tab lock broadcast right as the device-session save runs!
            const bc = new BroadcastChannel('noise-offline-v1');
            bc.postMessage({ p: ${JSON.stringify(PIN + ':1')}, locked: true, session: value.tokenHash });
            bc.close();
          }
          return origPut.call(this, value, key);
        };
        document.getElementById('username').value = 'ari';
        document.getElementById('password').value = 'correct-pass-99';
        document.getElementById('login-remember').checked = true;
        document.getElementById('login').requestSubmit();
      })()`);
      await waitFor(b, 'banner shown from lock during save', "!document.getElementById('panes').hidden && !document.getElementById('session-banner').hidden");
      assert.equal(await readIdbRecord(b), null, 'remembered record rolled back when locked during save');
    });

    await b.close();

    // --- B. Session lock while in voice + active share, reading position, picker-only share, listen-only, reauth remember_device & focus ---
    const c = await launchBrowser({ label: 'auth-lock-media', disableGpu: true });
    browsers.push(c);
    await c.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
    await c.send('Page.addScriptToEvaluateOnNewDocument', { source: mediaStubScript });
    await c.navigate(origin + '/client/');
    await waitFor(c, 'caller login', "!document.getElementById('entry').hidden");

    await t.test('locking in voice+share ends devices, reports cause, restores draft+caret+scroll without capture restart, and keeps reauth opt-in off by default', async () => {
      await c.evaluate(`(() => {
        document.getElementById('username').value = 'ari';
        document.getElementById('password').value = 'correct-pass-99';
        document.getElementById('login-remember').checked = true;
        document.getElementById('login').requestSubmit();
      })()`);
      await waitFor(c, 'caller signed in', "!document.getElementById('panes').hidden && document.querySelectorAll('#feed [data-seq]').length >= 20 && !!document.querySelector('#voice-room-2 .voice-channel:not(:disabled)')");
      assert.ok(await readIdbRecord(c), 'remembered session exists before lock');

      // Join voice call (with mic) AND start browser screen share in Lounge until genuinely live.
      await c.evaluate(`document.querySelector('#voice-room-2 .voice-channel').click()`);
      await waitFor(c, 'join prompt', "!!document.querySelector('.join-prompt [data-action=confirm-voice]')");
      await c.evaluate(`document.querySelector('.join-prompt [data-action=confirm-voice]').click()`);
      await waitFor(c, 'voice connected', "!!document.querySelector('.dock-leave') && window.__mediaCounts.mic >= 1");

      await waitFor(c, 'share button', "!!document.querySelector('[data-action=\"share-voice-screen\"]:not(:disabled)')");
      await c.evaluate(`document.querySelector('[data-action=\"share-voice-screen\"]:not(:disabled)').click()`);
      await waitFor(c, 'screen share live', "!document.querySelector('.stream-sheet[open]') && !![...document.querySelectorAll('[data-action=\"share-voice-screen\"]')].find(e => e.getAttribute('aria-label') === 'Sharing' || e.title?.startsWith('Sharing'))");

      // Switch to #general, scroll to a mid-feed reading position, write draft & caret.
      await c.evaluate(`document.querySelector('#channels button[data-id="1"]').click()`);
      await waitFor(c, 'general feed scrollable', "(() => { const f = document.getElementById('feed'); return f && f.scrollHeight > f.clientHeight + 100; })()");
      const savedScroll = await c.evaluate(`new Promise((resolve) => {
        const f = document.getElementById('feed');
        const target = Math.round((f.scrollHeight - f.clientHeight) / 3);
        f.scrollTop = target;
        f.dispatchEvent(new Event('scroll'));
        const m = document.getElementById('message');
        m.value = 'Draft preserved across lock';
        m.setSelectionRange(5, 5);
        requestAnimationFrame(() => resolve(f.scrollTop));
      })`);
      assert.ok(savedScroll > 20, 'feed scrolled away from top/bottom: ' + savedScroll);

      const countsBeforeLock = await c.evaluate(`({ ...window.__mediaCounts })`);

      // Server revokes the session -> lock!
      host.revokeAll();
      await c.evaluate(`document.getElementById('menu-refresh').click()`);
      await waitFor(c, 'session banner after lock', "!document.getElementById('session-banner').hidden");

      const lockedState = await c.evaluate(`({
        banner: document.getElementById('session-banner-text').textContent,
        draft: document.getElementById('message').value,
        disabled: document.getElementById('message').disabled,
        roster: document.getElementById('online-members').textContent,
        counts: { ...window.__mediaCounts },
      })`);
      assert.match(lockedState.banner, /disconnected your voice call/i);
      assert.match(lockedState.banner, /stopped your screen share/i);
      assert.equal(lockedState.draft, 'Draft preserved across lock');
      assert.equal(lockedState.disabled, true);
      assert.equal(lockedState.roster.includes('In voice'), false, 'stale voice presence is hidden while locked');
      assert.ok(lockedState.counts.closedPeers > countsBeforeLock.closedPeers, 'peers closed immediately on lock');
      assert.ok(lockedState.counts.stoppedTracks > countsBeforeLock.stoppedTracks, 'capture tracks stopped immediately on lock');
      assert.equal(await readIdbRecord(c), null, 'server refusal/revoke clears remembered device session');

      // Open in-place reauth -> verify aria-describedby, caller note, intentionally unticked checkbox, and focus outline offset!
      await c.evaluate(`document.getElementById('session-signin').click()`);
      await waitFor(c, 'reauth open', "document.getElementById('reauth').open");
      const reauthState = await c.evaluate(`(() => {
        const cb = document.getElementById('reauth-remember');
        cb.focus({ focusVisible: true });
        return {
          describedBy: document.getElementById('reauth').getAttribute('aria-describedby'),
          noteHidden: document.getElementById('reauth-note').hidden,
          noteText: document.getElementById('reauth-note').textContent,
          rememberVisible: !document.getElementById('reauth-remember-field').hidden,
          rememberChecked: cb.checked,
          outlineOffset: getComputedStyle(cb).outlineOffset,
        };
      })()`);
      assert.equal(reauthState.describedBy, 'reauth-note');
      assert.equal(reauthState.noteHidden, false);
      assert.match(reauthState.noteText, /voice call and screen share were stopped/i);
      assert.equal(reauthState.rememberVisible, true);
      assert.equal(reauthState.rememberChecked, false, 'reauth remember stays intentionally off by default');
      // CSS rule sets outline-offset: 2px on :focus-visible; verify rule exists in stylesheet if emulated focus isn't focus-visible.
      const hasFocusOffsetRule = await c.evaluate(`[...document.styleSheets].flatMap(s => { try { return [...s.cssRules]; } catch { return []; } }).some(r => r.selectorText?.includes('auth-remember') && r.selectorText?.includes('focus-visible') && r.style?.outlineOffset === '2px')`);
      assert.equal(hasFocusOffsetRule, true, 'checkbox focus-visible rule sets outline-offset: 2px');

      const countsBeforeReauth = await c.evaluate(`({ ...window.__mediaCounts })`);
      const reqBeforeReauth = host.signInRequests.length;
      // Sign back in WITH Remember checked -> verify remember_device: true, draft + caret + scroll restored, NO capture restart!
      await c.evaluate(`(() => {
        document.getElementById('reauth-password').value = 'correct-pass-99';
        document.getElementById('reauth-remember').checked = true;
        document.getElementById('reauth-form').requestSubmit();
      })()`);
      await waitFor(c, 'unlocked after reauth', "!document.getElementById('reauth').open && document.getElementById('session-banner').hidden && !document.getElementById('message').disabled");
      await new Promise((r) => setTimeout(r, 250));

      assert.equal(host.signInRequests[reqBeforeReauth].remember_device, true, 'reauth sends remember_device: true when checked');
      const afterReauth = await c.evaluate(`({
        draft: document.getElementById('message').value,
        caret: [document.getElementById('message').selectionStart, document.getElementById('message').selectionEnd],
        scrollTop: document.getElementById('feed').scrollTop,
        notice: document.getElementById('channel-description').textContent,
        inCall: document.body.dataset.inCall,
        counts: { ...window.__mediaCounts },
      })`);
      assert.equal(afterReauth.draft, 'Draft preserved across lock');
      assert.deepEqual(afterReauth.caret, [5, 5]);
      assert.ok(Math.abs(afterReauth.scrollTop - savedScroll) <= 60, `reading position restored (~${savedScroll}, got ${afterReauth.scrollTop})`);
      assert.match(afterReauth.notice, /stay off until you restart them/i);
      assert.equal(afterReauth.inCall, 'false');
      assert.equal(afterReauth.counts.mic, countsBeforeReauth.mic, 'mic capture did NOT restart on reauth');
      assert.equal(afterReauth.counts.display, countsBeforeReauth.display, 'screen share did NOT restart on reauth');
      assert.equal(afterReauth.counts.peers, countsBeforeReauth.peers, 'no RTC peer restarted on reauth');
      assert.ok(await readIdbRecord(c), 'reauth with Remember checked saved new 7-day remembered session');

      // Listen-only call + share picker open (NOT sharing yet) -> lock must mention call ONLY (listen-only note) and NOT share!
      // The last choice on this device (W238) joins in one click.
      await c.evaluate(`localStorage.setItem('noise.voice.join.v1', 'listen'); document.querySelector('#voice-room-2 .voice-channel').click()`);
      await waitFor(c, 'listen-only connected', "document.querySelector('#voice-dock')?.textContent.includes('Listening only') || !!document.querySelector('.dock-leave')");
      // Open Go live picker sheet without confirming Go live (picker open, not sharing!).
      await waitFor(c, 'share button listen', "!!document.querySelector('[data-action=\"share-voice-screen\"]:not(:disabled)')");
      await c.evaluate(`(() => {
        const devices = navigator.mediaDevices, pick = devices.getDisplayMedia;
        devices.getDisplayMedia = () => { window.__picking = true; devices.getDisplayMedia = pick; return new Promise(() => {}); };
        document.querySelector('[data-action="share-voice-screen"]:not(:disabled)').click();
      })()`);
      await waitFor(c, 'system picker open', 'window.__picking === true');

      host.revokeAll();
      await c.evaluate(`document.getElementById('menu-refresh').click()`);
      await waitFor(c, 'listen-only lock banner', "!document.getElementById('session-banner').hidden");
      const listenBanner = await c.evaluate(`document.getElementById('session-banner-text').textContent`);
      assert.match(listenBanner, /disconnected your voice call/i);
      assert.equal(/screen share/i.test(listenBanner), false, 'open share picker must not claim a screen share stopped');

      await c.evaluate(`document.getElementById('session-signin').click()`);
      await waitFor(c, 'listen-only reauth open', "document.getElementById('reauth').open");
      const listenNote = await c.evaluate(`document.getElementById('reauth-note').textContent`);
      assert.match(listenNote, /won’t rejoin the call/i);
      assert.equal(/microphone/i.test(listenNote), false, 'listen-only reauth note does not claim microphone was on');

      // Reauth with Remember UNCHECKED -> omits remember_device and leaves no remembered record!
      const reqUnchecked = host.signInRequests.length;
      await c.evaluate(`(() => {
        document.getElementById('reauth-password').value = 'correct-pass-99';
        document.getElementById('reauth-form').requestSubmit();
      })()`);
      await waitFor(c, 'unlocked private after listen-only reauth', "!document.getElementById('reauth').open && document.getElementById('session-banner').hidden && !document.getElementById('message').disabled");
      assert.equal('remember_device' in host.signInRequests[reqUnchecked], false, 'unchecked reauth omits remember_device');
      assert.equal(await readIdbRecord(c), null, 'unchecked reauth leaves no remembered device record');
    });

    await t.test('open-tab expiry locks on time even offline mid-call without bypass, and cannot disable a switched valid account', async () => {
      // Sign out cleanly, then sign in as Ari with Remember checked and a short Unix-second expiry.
      await c.evaluate(`document.getElementById('logout').click()`);
      await waitFor(c, 'back at login for expiry test', SIGN_OUT_DONE);

      host.setNextExpirySec(Math.ceil(Date.now() / 1000) + 4);
      await c.evaluate(`(() => {
        document.getElementById('username').value = 'ari';
        document.getElementById('password').value = 'correct-pass-99';
        document.getElementById('login-remember').checked = true;
        document.getElementById('login').requestSubmit();
      })()`);
      await waitFor(c, 'signed in for short expiry', "!document.getElementById('panes').hidden && !!document.querySelector('#voice-room-2 .voice-channel:not(:disabled)')");

      // Join a mic voice call AND cut the host offline before expiry fires:
      // fixed expiry must STILL lock on time (no live-media bypass!) and tear down the call with accurate copy.
      const beforeJoin = await c.evaluate(`({ ...window.__mediaCounts })`);
      // The last choice on this device (W238) joins in one click.
      await c.evaluate(`localStorage.setItem('noise.voice.join.v1', 'mic'); document.querySelector('#voice-room-2 .voice-channel').click()`);
      await waitFor(
        c,
        'in mic call with active peer before expiry',
        `!!document.querySelector('.dock-leave') && window.__mediaCounts.mic > ${beforeJoin.mic} && window.__mediaCounts.peers > ${beforeJoin.peers}`,
      );
      const countsBeforeExpiry = await c.evaluate(`({ ...window.__mediaCounts })`);

      host.setOffline(true);
      try {
        await waitFor(c, 'locked on time mid-call while offline', "!document.getElementById('session-banner').hidden", 10000);
        const expiredLock = await c.evaluate(`({
          banner: document.getElementById('session-banner-text').textContent,
          counts: { ...window.__mediaCounts },
        })`);
        assert.match(expiredLock.banner, /7-day sign-in on this browser ended/i);
        assert.match(expiredLock.banner, /disconnected your voice call/i);
        assert.ok(expiredLock.counts.closedPeers > countsBeforeExpiry.closedPeers, 'peers closed when expiry locked mid-call');
        assert.ok(expiredLock.counts.stoppedTracks > countsBeforeExpiry.stoppedTracks, 'mic track stopped when expiry locked mid-call');
        assert.equal(await readIdbRecord(c), null, 'remembered record cleared on mid-call expiry');

        await c.evaluate(`document.getElementById('session-signin').click()`);
        await waitFor(c, 'reauth open after mid-call expiry', "document.getElementById('reauth').open");
        const expiredNote = await c.evaluate(`document.getElementById('reauth-note').textContent`);
        assert.match(expiredNote, /7-day sign-in on this browser ended/i);
        assert.match(expiredNote, /turn your microphone back on/i);
      } finally {
        host.setOffline(false);
      }

      // Switch to a different valid account (Mina) after short-lived X -> X's expiry must NOT disable Mina!
      await c.evaluate(`document.getElementById('reauth-switch').click()`);
      await waitFor(c, 'login for switch test', "!document.getElementById('entry').hidden");

      host.setNextExpirySec(Math.ceil(Date.now() / 1000) + 1);
      await c.evaluate(`(() => {
        document.getElementById('username').value = 'ari';
        document.getElementById('password').value = 'correct-pass-99';
        document.getElementById('login-remember').checked = true;
        document.getElementById('login').requestSubmit();
      })()`);
      await waitFor(c, 'ari signed in briefly', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'Ari'");
      await c.evaluate(`document.getElementById('logout').click()`);
      await waitFor(c, 'login for mina', SIGN_OUT_DONE);
      await c.evaluate(`(() => {
        document.getElementById('username').value = 'mina';
        document.getElementById('password').value = 'correct-pass-99';
        document.getElementById('login').requestSubmit();
      })()`);
      await waitFor(c, 'mina signed in', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'Mina'");
      await new Promise((r) => setTimeout(r, 1400));
      const minaStillActive = await c.evaluate(`({
        user: document.getElementById('user-name').textContent,
        bannerHidden: document.getElementById('session-banner').hidden,
        composerEnabled: !document.getElementById('message').disabled,
      })`);
      assert.deepEqual(minaStillActive, { user: 'Mina', bannerHidden: true, composerEnabled: true });
    });

    await c.close();

    // --- C. Windows protected storage bridge preservation ---
    const w = await launchBrowser({ label: 'auth-windows', disableGpu: true });
    browsers.push(w);
    await w.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
    const preDesktopToken = host.mintUser('ari');
    const winScriptId = (await w.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `(() => {
        window.__desktopCalls = [];
        window.__desktopStored = ${JSON.stringify({ token: preDesktopToken, pin: PIN })};
        window.__noiseDesktop = {
          platform: 'windows',
          saveSession: async (s) => { window.__desktopCalls.push(['save', s]); window.__desktopStored = s; return true; },
          loadSession: async () => { window.__desktopCalls.push(['load']); return window.__desktopStored; },
          clearSession: async () => { window.__desktopCalls.push(['clear']); window.__desktopStored = null; return true; },
        };
      })()`,
    })).identifier;
    await w.navigate(origin + '/client/');
    await t.test('Windows protected storage restores session, hides browser 7-day checkbox, and clears on logout', async () => {
      await waitFor(w, 'windows session restored', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'Ari'");
      assert.equal(await readIdbRecord(w), null, 'Windows app does not duplicate session into browser IndexedDB store');
      const calls = await w.evaluate(`window.__desktopCalls`);
      assert.ok(calls.some((c) => c[0] === 'load'));
      assert.ok(calls.some((c) => c[0] === 'save' && c[1]?.token === preDesktopToken));

      await w.evaluate(`document.getElementById('logout').click()`);
      await waitFor(w, 'windows logged out', "!document.getElementById('entry').hidden");
      const hiddenOnWin = await w.evaluate(`({
        loginHidden: document.getElementById('login-remember-field').hidden,
        loginDisabled: document.getElementById('login-remember').disabled,
        cleared: window.__desktopCalls.some((c) => c[0] === 'clear'),
      })`);
      assert.deepEqual(hiddenOnWin, { loginHidden: true, loginDisabled: true, cleared: true });

      // The desktop bridge stores the fixed server deadline with the token.
      // Restoring a legacy token above must not silently extend a new one.
      const expiry = Math.floor(Date.now() / 1000) + 3600;
      host.setNextExpirySec(expiry);
      await w.evaluate(`(() => {
        document.getElementById('username').value = 'ari';
        document.getElementById('password').value = 'correct-pass-99';
        document.getElementById('login').requestSubmit();
      })()`);
      await waitFor(w, 'Windows session has the host deadline', `window.__desktopStored?.expiresAt === ${expiry * 1000}`);
      assert.equal(host.signInRequests.at(-1).remember_device, true);
      assert.equal(await readIdbRecord(w), null);
      await w.evaluate(`document.getElementById('logout').click()`);
      await waitFor(w, 'windows sign-in cleared', "!document.getElementById('entry').hidden && !window.__desktopStored");

      // Legacy guest credential on Windows migrates cleanly out of plaintext localStorage.
      const winGuestTok = host.mintGuest();
      await w.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: winScriptId });
      const expiredWinId = (await w.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `window.__noiseDesktop = {
          platform: 'windows',
          loadSession: async () => ({ token: 'expired-win', pin: ${JSON.stringify(PIN)}, expiresAt: Date.now() - 1000 }),
          discardExpiredSession: async token => { window.__discarded = token; return true; },
          clearSession: async () => { window.__cleared = true; }
        }`,
      })).identifier;
      await w.navigate('about:blank');
      await w.navigate(origin + '/client/');
      await waitFor(w, 'expired Windows session is retired without unlinking', `window.__discarded === 'expired-win' && document.getElementById('login-status').textContent.includes('on this PC ended')`);
      assert.equal(await w.evaluate('!!window.__cleared'), false);
      await w.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: expiredWinId });
      // The server can reject an expired token even if this PC is behind
      // its clock. A failed restore must still preserve the Noise ID link.
      const skewedId = (await w.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `window.__noiseDesktop = {
          platform: 'windows',
          loadSession: async () => ({ token: 'host-expired-win', pin: ${JSON.stringify(PIN)}, expiresAt: Date.now() + 60000 }),
          discardExpiredSession: async token => { window.__discarded = token; return true; },
          clearSession: async () => { window.__cleared = true; }
        }`,
      })).identifier;
      await w.navigate('about:blank');
      await w.navigate(origin + '/client/');
      await waitFor(w, 'host expiry retires the saved Windows token', "window.__discarded === 'host-expired-win' && !document.getElementById('entry').hidden");
      assert.equal(await w.evaluate('!!window.__cleared'), false);
      await clientSettled(w);
      await w.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: skewedId });
      const winGuestScriptId = (await w.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `(() => {
          window.__desktopCalls = [];
          window.__desktopStored = null;
          window.__noiseDesktop = {
            platform: 'windows',
            saveSession: async (s) => { window.__desktopCalls.push(['save', s]); window.__desktopStored = s; return true; },
            loadSession: async () => { window.__desktopCalls.push(['load']); return window.__desktopStored; },
            clearSession: async () => { window.__desktopCalls.push(['clear']); window.__desktopStored = null; return true; },
          };
        })()`,
      })).identifier;
      await w.evaluate(`(() => {
        sessionStorage.clear();
        localStorage.setItem('noise.web.guest.v1', ${JSON.stringify(JSON.stringify({ token: winGuestTok, pin: PIN, digest: 'win-g1' }))});
      })()`);
      await w.navigate('about:blank');
      await w.navigate(origin + '/client/');
      await waitFor(w, 'windows legacy guest restored', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'GuestFox'");
      assert.equal(await w.evaluate(`localStorage.getItem('noise.web.guest.v1')`), null, 'Windows removes legacy plaintext guest after protected migration');
      assert.equal(await w.evaluate(`window.__desktopStored?.token`), winGuestTok, 'Windows persists migrated guest via desktop bridge');
      await w.evaluate(`document.getElementById('logout').click()`);
      await waitFor(w, 'windows guest logged out', "!document.getElementById('entry').hidden");
      await waitUntil('windows guest IDB cleared', async () => (await readIdbRecord(w, 'guest')) === null);

      // Regression: active Windows DPAPI session MUST NOT be overwritten by a stale legacy guest in localStorage
      // (even with a different pin and when connect() fails offline).
      const activeWinTok = host.mintUser('ari');
      const staleGuestTok = host.mintGuest();
      await w.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: winGuestScriptId });
      await w.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `(() => {
          window.__desktopCalls = [];
          window.__desktopStored = ${JSON.stringify({ token: activeWinTok, pin: PIN })};
          window.__noiseDesktop = {
            platform: 'windows',
            saveSession: async (s) => { window.__desktopCalls.push(['save', s]); window.__desktopStored = s; return true; },
            loadSession: async () => { window.__desktopCalls.push(['load']); return window.__desktopStored; },
            clearSession: async () => { window.__desktopCalls.push(['clear']); window.__desktopStored = null; return true; },
          };
        })()`,
      });
      await w.evaluate(`(() => {
        sessionStorage.clear();
        localStorage.setItem('noise.web.guest.v1', ${JSON.stringify(JSON.stringify({ token: staleGuestTok, pin: OTHER_PIN, digest: 'stale-win' }))});
      })()`);
      host.setOffline(true);
      try {
        await w.navigate('about:blank');
        await w.navigate(origin + '/client/');
        await waitUntil(
          'stale legacy guest discarded without touching DPAPI while offline',
          async () => (await w.evaluate(`localStorage.getItem('noise.web.guest.v1')`)) === null,
        );
        const winGuard = await w.evaluate(`({
          stored: window.__desktopStored,
          staleSaves: window.__desktopCalls.filter((c) => c[0] === 'save' && c[1]?.token !== ${JSON.stringify(activeWinTok)}),
        })`);
        assert.equal(winGuard.stored?.token, activeWinTok, 'DPAPI keeps active user token');
        assert.equal(winGuard.stored?.pin, PIN, 'DPAPI keeps active user pin');
        assert.deepEqual(winGuard.staleSaves, [], 'desktop.saveSession was never called with stale guest');
        assert.equal(await readIdbRecord(w, 'guest'), null, 'stale guest was never sealed into IndexedDB');
      } finally {
        host.setOffline(false);
      }
      // Once back online, active Windows session connects as Ari.
      await w.navigate('about:blank');
      await w.navigate(origin + '/client/');
      await waitFor(w, 'windows active Ari still restores cleanly', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'Ari'");
      await w.evaluate(`document.getElementById('logout').click()`);
      await waitFor(w, 'windows final logout', "!document.getElementById('entry').hidden");
    });
    await w.close();

    // --- D. Guest persistence & Phone 44px touch targets ---
    const p = await launchBrowser({ label: 'auth-phone-guest', disableGpu: true });
    browsers.push(p);
    await p.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
    await p.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await p.navigate(origin + '/client/');
    await settledOn(p, 'phone login', "!document.getElementById('entry').hidden && document.body.dataset.layout === 'phone'");

    await t.test('phone remember control has >= 44px touch target and guest persistence stays preserved', async () => {
      const box = await p.evaluate(`(() => {
        const r = document.getElementById('login-remember-field').getBoundingClientRect();
        const cb = document.getElementById('login-remember').getBoundingClientRect();
        return { labelH: Math.round(r.height), cbW: Math.round(cb.width), cbH: Math.round(cb.height) };
      })()`);
      assert.ok(box.labelH >= 44, 'phone remember row meets 44px tap target: ' + JSON.stringify(box));
      assert.equal(box.cbW, 16, 'checkbox face stays compact 16px');
      assert.equal(box.cbH, 16, 'checkbox face stays compact 16px');

      // Legacy guest persisted in noise.web.guest.v1 migrates safely into protected IndexedDB,
      // deletes plaintext localStorage, and still auto-restores across PWA/browser restarts.
      const gTok = host.mintGuest();
      await p.evaluate(`localStorage.setItem('noise.web.guest.v1', ${JSON.stringify(JSON.stringify({ token: gTok, pin: PIN, digest: 'g1' }))})`);
      await p.navigate('about:blank');
      await p.navigate(origin + '/client/');
      await waitFor(p, 'guest restored', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'GuestFox'");
      assert.equal(await p.evaluate(`localStorage.getItem('noise.web.guest.v1')`), null, 'plaintext guest removed from localStorage after migration');
      const guestRec = await readIdbRecord(p, 'guest');
      assert.ok(guestRec && guestRec.hasCiphertext && guestRec.kind === 'guest', 'guest sealed in protected IndexedDB');
      assert.equal(guestRec.extractable, false, 'guest key must be non-extractable');
      assert.equal(guestRec.cipherTextUtf8.includes(gTok), false, 'guest ciphertext contains no plaintext token');
      assert.equal(guestRec.keys.includes('token'), false, 'guest record has no plaintext token property');

      // Simulate PWA / browser restart (clear sessionStorage, reload) -> restores from protected IndexedDB.
      await p.evaluate(`sessionStorage.clear()`);
      await p.navigate('about:blank');
      await p.navigate(origin + '/client/');
      await waitFor(p, 'guest restored after restart', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'GuestFox'");

      // Signing out as guest forgets both legacy localStorage and protected IndexedDB record.
      await p.evaluate(`document.getElementById('logout').click()`);
      await waitFor(p, 'guest signed out', "!document.getElementById('entry').hidden");
      assert.equal(await p.evaluate(`localStorage.getItem('noise.web.guest.v1')`), null);
      await waitUntil('guest IDB cleared on sign-out', async () => (await readIdbRecord(p, 'guest')) === null);

      // Fresh guest invite join persists only in protected IndexedDB (never plaintext localStorage) and survives restart.
      await p.navigate('about:blank');
      await p.navigate(`${origin}/client/#${PIN}.${'G'.repeat(43)}`);
      await waitFor(p, 'invite form ready', "!document.getElementById('invite').hidden && document.getElementById('inv-card').dataset.state === 'valid'");
      await p.evaluate(`(() => {
        document.getElementById('inv-name').value = 'FreshGuest';
        document.getElementById('inv-name').dispatchEvent(new Event('input', { bubbles: true }));
        document.getElementById('inv-form').requestSubmit();
      })()`);
      await waitFor(p, 'fresh guest joined', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'FreshGuest' && !!sessionStorage.getItem('noise.web.session.v1')");
      const freshLocalDump = await p.evaluate(`JSON.stringify(Object.entries(localStorage))`);
      assert.equal(await p.evaluate(`localStorage.getItem('noise.web.guest.v1')`), null, 'fresh guest writes no plaintext guest key');
      const freshTab = await p.evaluate(`JSON.parse(sessionStorage.getItem('noise.web.session.v1'))`);
      assert.equal(freshLocalDump.includes(freshTab.token), false, 'fresh guest token never reaches localStorage');
      const freshGuestRec = await readIdbRecord(p, 'guest');
      assert.ok(freshGuestRec && freshGuestRec.hasCiphertext && freshGuestRec.extractable === false);

      // Restart after fresh join -> still signed in as FreshGuest.
      await p.evaluate(`sessionStorage.clear()`);
      await p.navigate('about:blank');
      await p.navigate(origin + '/client/');
      await waitFor(p, 'fresh guest restored after restart', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'FreshGuest'");
      await p.evaluate(`document.getElementById('logout').click()`);
      await waitFor(p, 'fresh guest signed out', "!document.getElementById('entry').hidden");
      await waitUntil('fresh guest IDB cleared', async () => (await readIdbRecord(p, 'guest')) === null);

      // Storage failure during legacy migration never locks the guest out and preserves legacy localStorage.
      const gTokFail = host.mintGuest();
      await p.evaluate(`localStorage.setItem('noise.web.guest.v1', ${JSON.stringify(JSON.stringify({ token: gTokFail, pin: PIN, digest: 'g-fail' }))})`);
      const failScriptId = (await p.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `(() => {
          const origOpen = indexedDB.open.bind(indexedDB);
          indexedDB.open = function(name, version) {
            if (name === 'noise-device-session-v1') throw new DOMException('Blocked', 'SecurityError');
            return origOpen(name, version);
          };
        })();`,
      })).identifier;
      try {
        await p.navigate('about:blank');
        await p.navigate(origin + '/client/');
        await waitFor(p, 'guest still signed in despite IDB failure', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'GuestFox'");
        assert.ok(await p.evaluate(`localStorage.getItem('noise.web.guest.v1')`), 'legacy guest preserved when protected storage fails');
      } finally {
        await p.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: failScriptId });
      }
      await p.evaluate(`document.getElementById('logout').click()`);
      await waitFor(p, 'failed-storage guest signed out', "!document.getElementById('entry').hidden");
      assert.equal(await p.evaluate(`localStorage.getItem('noise.web.guest.v1')`), null);
      // Reload into a clean document so the removed IDB-blocking script is no longer active.
      await p.navigate('about:blank');
      await p.navigate(origin + '/client/');
      await settledOn(p, 'clean login after IDB failure test', SIGNED_OUT);

      // Regression: remembered 7-day account with a stale legacy guest in localStorage discards the stale guest
      // (never sealing it into IDB), and when the 7-day account expires, startup shows EXPIRED_SESSION_MESSAGE
      // instead of falling back to any stale legacy or protected guest (including on subsequent reloads).
      const remTok = host.mintUser('ari');
      const staleBrowserGuestTok = host.mintGuest();
      await p.evaluate(`(async () => {
        const { saveRememberedSession } = await import('/client/device-session.mjs');
        await saveRememberedSession({ token: ${JSON.stringify(remTok)}, pin: ${JSON.stringify(PIN)} });
        localStorage.setItem('noise.web.guest.v1', ${JSON.stringify(JSON.stringify({ token: staleBrowserGuestTok, pin: PIN, digest: 'stale-b1' }))});
        sessionStorage.clear();
      })()`);
      await p.navigate('about:blank');
      await p.navigate(origin + '/client/');
      await waitFor(p, 'remembered Ari restored without sealing stale guest', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'Ari'");
      assert.equal(await p.evaluate(`localStorage.getItem('noise.web.guest.v1')`), null, 'stale legacy guest discarded');
      assert.equal(await readIdbRecord(p, 'guest'), null, 'stale legacy guest was NOT sealed into IDB');
      await clientSettled(p);

      // Now expire the 7-day remembered account while BOTH a stale legacy guest AND a stale protected guest exist:
      // must show EXPIRED_SESSION_MESSAGE and never fall back to GuestFox (even after reloading again).
      const expTok = host.mintUser('ari');
      const staleGuest2 = host.mintGuest();
      await p.evaluate(`(async () => {
        const { saveRememberedSession, saveProtectedGuest, REMEMBER_SESSION_MS } = await import('/client/device-session.mjs');
        await saveRememberedSession({
          token: ${JSON.stringify(expTok)},
          pin: ${JSON.stringify(PIN)},
          nowMs: Date.now() - REMEMBER_SESSION_MS - 5000,
        });
        await saveProtectedGuest({ token: ${JSON.stringify(staleGuest2)}, pin: ${JSON.stringify(PIN)}, digest: 'stale-idb-exp' });
        localStorage.setItem('noise.web.guest.v1', ${JSON.stringify(JSON.stringify({ token: staleGuest2, pin: PIN, digest: 'stale-ls-exp' }))});
        sessionStorage.clear();
      })()`);
      await p.navigate('about:blank');
      await p.navigate(origin + '/client/');
      await waitFor(
        p,
        'expired remembered session shows expiry message instead of guest fallback',
        `!document.getElementById('entry').hidden && document.getElementById('panes').hidden && document.getElementById('login-status').textContent === ${JSON.stringify(EXPIRED_SESSION_MESSAGE)}`,
      );
      assert.equal(await p.evaluate(`localStorage.getItem('noise.web.guest.v1')`), null);
      await waitUntil('stale IDB guest cleared after expired session', async () => (await readIdbRecord(p, 'guest')) === null);
      // Subsequent reload must remain on login screen, never resurrecting the stale guest.
      await p.navigate('about:blank');
      await p.navigate(origin + '/client/');
      await settledOn(p, 'remains on login after second reload', SIGNED_OUT);
      assert.equal(await readIdbRecord(p, 'guest'), null, 'no guest record resurfaces on the second reload');

      // Mismatched invite pin in URL does NOT auto-sign-in or destroy a legitimate legacy guest for PIN.
      // The guest is seeded only once this page has finished starting (settledOn above): a /client/
      // page that is still starting would migrate it into protected storage itself, and the invite
      // page would then find no legacy record to preserve (the RC17 CI and RC18 local failure).
      const legitGuestTok = host.mintGuest();
      const legitGuestRaw = JSON.stringify({ token: legitGuestTok, pin: PIN, digest: 'legit-pin' });
      await p.evaluate(`(() => {
        sessionStorage.clear();
        localStorage.setItem('noise.web.guest.v1', ${JSON.stringify(legitGuestRaw)});
      })()`);
      await p.navigate('about:blank');
      await p.navigate(`${origin}/client/#${OTHER_PIN}.${'M'.repeat(43)}`);
      // What the guest sees: the invite is refused as being for another server, with nothing to join.
      await settledOn(
        p,
        'mismatch invite shown without auto-signin',
        "!document.getElementById('invite').hidden && document.getElementById('panes').hidden && document.getElementById('inv-card').dataset.state === 'mismatch'",
      );
      const mismatchView = await p.evaluate(`({
        title: document.getElementById('inv-state-title').textContent,
        stateShown: !document.getElementById('inv-state').hidden,
        formHidden: document.getElementById('inv-form').hidden,
        trust: document.getElementById('inv-vf').textContent,
        hashRemoved: !location.hash,
        tabAbsent: sessionStorage.getItem('noise.web.session.v1') === null,
        guestUnchanged: localStorage.getItem('noise.web.guest.v1') === ${JSON.stringify(legitGuestRaw)},
      })`);
      assert.equal(mismatchView.stateShown, true, 'mismatch explanation is visible');
      assert.match(mismatchView.title, /Not the server this invite is for/);
      assert.match(mismatchView.trust, /Server key doesn’t match this invite/);
      assert.equal(mismatchView.formHidden, true, 'a mismatched invite offers no join form');
      assert.ok(mismatchView.hashRemoved, 'invite secret is removed from the address bar');
      assert.ok(mismatchView.tabAbsent, 'mismatched invite opens no session for the saved guest');
      assert.ok(mismatchView.guestUnchanged, 'mismatched invite URL preserves legitimate guest unchanged');
      assert.equal(await readIdbRecord(p, 'guest'), null, 'guest for another server is not moved while its invite is refused');
      assert.equal(host.activeTokens.has(legitGuestTok), true, 'mismatched invite does not sign the saved guest out on its own host');
      // Returning cleanly to /client/ restores and migrates the legitimate guest.
      await p.navigate('about:blank');
      await p.navigate(origin + '/client/');
      await waitFor(p, 'legitimate guest restored after mismatched invite visit', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'GuestFox'");
      await clientSettled(p);
      assert.equal(await p.evaluate(`localStorage.getItem('noise.web.guest.v1')`), null, 'plaintext guest removed once protected');
      assert.ok(await p.evaluate(`JSON.parse(sessionStorage.getItem('noise.web.session.v1')).token === ${JSON.stringify(legitGuestTok)}`), 'restored as the guest that was saved');
      const legitRec = await readIdbRecord(p, 'guest');
      assert.ok(legitRec && legitRec.hasCiphertext && legitRec.extractable === false, 'restored guest is sealed in protected IndexedDB');
      assert.equal(legitRec.cipherTextUtf8.includes(legitGuestTok), false, 'sealed guest holds no plaintext token');
      await p.evaluate(`document.getElementById('logout').click()`);
      await waitFor(p, 'final guest signed out', "!document.getElementById('entry').hidden");
      await waitUntil('final guest IDB cleared on sign-out', async () => (await readIdbRecord(p, 'guest')) === null);
      // A signed-out guest stays signed out on the next visit.
      await p.navigate('about:blank');
      await p.navigate(origin + '/client/');
      await settledOn(p, 'signed-out guest is not restored on the next visit', SIGNED_OUT);
    });
    await p.close();
  } finally {
    for (const br of browsers) await br.close().catch(() => {});
    host.server.close();
  }
});

// ---------------------------------------------------------------------------
// 3. Real browser-to-Rust-host integration test (gated on NOISE_TEST_SERVER_BINARY)
// ---------------------------------------------------------------------------

test(
  'real Rust host: remember_device, expires_at, fixed-deadline restore, server revocation, and default opt-out',
  { skip: !serverBinary ? 'NOISE_TEST_SERVER_BINARY not set' : false, timeout: 90000 },
  async (t) => {
    const host = await recoveryHost(serverBinary);
    const b = await launchBrowser({ label: 'auth-real-host', disableGpu: true });
    try {
      await b.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
      // Non-invasively observe real /api/v1/request sign_in payloads and responses.
      await b.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `(() => {
          window.__signInWire = [];
          const origFetch = window.fetch.bind(window);
          window.fetch = async (input, init) => {
            const url = typeof input === 'string' ? input : input?.url || '';
            let signInCmd = null;
            if (url.endsWith('/api/v1/request') && typeof init?.body === 'string') {
              try {
                const parsed = JSON.parse(init.body);
                if (parsed?.request?.area === 'account' && parsed?.request?.command?.op === 'sign_in') {
                  signInCmd = parsed.request.command;
                }
              } catch {}
            }
            const res = await origFetch(input, init);
            if (signInCmd) {
              try {
                const json = await res.clone().json();
                window.__signInWire.push({ command: signInCmd, response: json });
              } catch {}
            }
            return res;
          };
        })()`,
      });

      await b.navigate(host.client);
      await waitFor(b, 'real host login screen', "!document.getElementById('entry').hidden && !document.getElementById('login').hidden");

      await t.test('default opt-out omits remember_device, receives no expires_at, and does not restore in a new tab', async () => {
        assert.equal(await b.evaluate(`document.getElementById('login-remember').checked`), false);
        await b.evaluate(`(() => {
          document.getElementById('username').value = 'testguest';
          document.getElementById('password').value = 'test-password-918';
          document.getElementById('login').requestSubmit();
        })()`);
        await waitFor(b, 'signed in opt-out', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'fixture-guest'");
        await waitFor(b, 'tab session written after signed in opt-out', "!!sessionStorage.getItem('noise.web.session.v1')");

        const wire = await b.evaluate(`window.__signInWire.at(-1)`);
        assert.equal(wire.command.username, 'testguest');
        assert.equal('remember_device' in wire.command, false, 'default sign-in omits remember_device');
        assert.equal(wire.response?.ok, true);
        assert.equal('expires_at' in wire.response.result, false, 'default sign-in response omits expires_at');
        assert.equal(await readIdbRecord(b), null, 'default opt-out writes no IndexedDB record');
        const tab = await b.evaluate(`JSON.parse(sessionStorage.getItem('noise.web.session.v1'))`);
        assert.equal(tab.expiresAt, undefined, 'default opt-out tab session has no expiresAt');

        // Simulate new tab / browser restart -> returns to sign-in screen.
        await b.evaluate(`sessionStorage.clear()`);
        await b.navigate('about:blank');
        await b.navigate(host.client);
        await settledOn(b, 'opt-out returns to login after restart', SIGNED_OUT);
      });

      let rememberedRecord = null;
      await t.test('Remember option sends remember_device: true, receives Unix-second expires_at, and seals fixed deadline', async () => {
        const beforeSec = Math.floor(Date.now() / 1000);
        await b.evaluate(`(() => {
          document.getElementById('username').value = 'testguest';
          document.getElementById('password').value = 'test-password-918';
          document.getElementById('login-remember').checked = true;
          document.getElementById('login').requestSubmit();
        })()`);
        await waitFor(b, 'signed in remembered on real host', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'fixture-guest'");
        await waitFor(b, 'tab session written after signed in remembered on real host', "!!sessionStorage.getItem('noise.web.session.v1')");

        const wire = await b.evaluate(`window.__signInWire.at(-1)`);
        assert.equal(wire.command.remember_device, true, 'remembered sign-in sends remember_device: true');
        assert.equal(wire.response?.ok, true);
        const serverExpiresAt = wire.response.result?.expires_at;
        assert.equal(typeof serverExpiresAt, 'number', 'real Rust host returns numeric Unix-second expires_at');
        const sevenDaysSec = Math.floor(REMEMBER_SESSION_MS / 1000);
        assert.ok(
          serverExpiresAt >= beforeSec + sevenDaysSec - 60 && serverExpiresAt <= beforeSec + sevenDaysSec + 60,
          `expires_at should be ~7 days ahead in Unix seconds, got ${serverExpiresAt} (now ${beforeSec})`,
        );

        const rec = await readIdbRecord(b);
        assert.ok(rec && rec.hasCiphertext);
        assert.equal(rec.extractable, false, 'non-extractable Web Crypto key stored in IndexedDB');
        assert.ok(
          Math.abs(rec.expiresAt - serverExpiresAt * 1000) <= 2000,
          `sealed expiresAt (${rec.expiresAt}) matches server expires_at*1000 (${serverExpiresAt * 1000})`,
        );
        const tab = await b.evaluate(`JSON.parse(sessionStorage.getItem('noise.web.session.v1'))`);
        assert.equal(tab.expiresAt, rec.expiresAt);
        rememberedRecord = rec;
      });

      await t.test('new tab restores remembered session without extending its fixed deadline', async () => {
        await new Promise((r) => setTimeout(r, 1100));
        await b.evaluate(`sessionStorage.clear()`);
        await b.navigate('about:blank');
        await b.navigate(host.client);
        await waitFor(b, 'restored remembered session on real host', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'fixture-guest'");
        await waitFor(b, 'tab session written after restored remembered session on real host', "!!sessionStorage.getItem('noise.web.session.v1')");

        const recAfter = await readIdbRecord(b);
        assert.ok(recAfter);
        assert.equal(recAfter.createdAt, rememberedRecord.createdAt, 'createdAt stays fixed across restart');
        assert.equal(recAfter.expiresAt, rememberedRecord.expiresAt, 'expiresAt is never extended across restart');
        const tabAfter = await b.evaluate(`JSON.parse(sessionStorage.getItem('noise.web.session.v1'))`);
        assert.equal(tabAfter.expiresAt, rememberedRecord.expiresAt);
      });

      await t.test('server revocation locks active tab cleanly without speculative expiry claim and clears remembered record', async () => {
        const changed = await host.api(host.guest, 'account', {
          op: 'change_password',
          current_password: 'test-password-918',
          new_password: 'test-password-919',
        });
        assert.ok(changed.sessions_revoked >= 1, 'real Rust host revoked the remembered browser session');

        await b.evaluate(`document.getElementById('menu-refresh').click()`);
        await waitFor(b, 'real host lock banner after revocation', "!document.getElementById('session-banner').hidden");
        const banner = await b.evaluate(`document.getElementById('session-banner-text').textContent`);
        assert.match(banner, /Your session ended/i);
        assert.equal(/7-day/i.test(banner), false, 'revocation before expiry must not speculatively claim 7-day expiry');
        assert.equal(await readIdbRecord(b), null, 'revocation clears remembered IndexedDB record');

        // Clearing sessionStorage and reloading lands back on sign-in screen.
        await b.evaluate(`sessionStorage.clear()`);
        await b.navigate('about:blank');
        await b.navigate(host.client);
        await settledOn(b, 'lands on sign-in after server revocation', SIGNED_OUT);
      });
    } finally {
      await b.close().catch(() => {});
      await host.dispose().catch(() => {});
    }
  },
);

test('installed recovery stays in the locked account and keeps the host deadline', { timeout: 90000 }, async () => {
  const host = createMockHost();
  await new Promise(resolve => host.server.listen(0, '127.0.0.1', resolve));
  const b = await launchBrowser({ label: 'locked-recovery', disableGpu: true });
  const read = code => b.evaluate(code);
  try {
    await b.send('Page.addScriptToEvaluateOnNewDocument', { source: "Object.defineProperty(navigator,'standalone',{value:true}); window.byId=id=>document.getElementById(id)" });
    await b.navigate('http://127.0.0.1:' + host.server.address().port + '/client/');
    await clientSettled(b);
    await read("username.value='ari'; password.value='correct-pass-99'; login.requestSubmit()");
    await waitFor(b, 'signed in with a selected channel', "!byId('panes').hidden && !byId('message').disabled && !!document.querySelector('#feed [data-seq]')");
    await read("byId('message').value='Keep this draft';byId('message').dispatchEvent(new Event('input'))");
    host.revokeAll();
    await read("byId('menu-refresh').click()");
    await waitFor(b, 'locked', "!byId('session-banner').hidden");
    await read("byId('session-signin').click();byId('reauth-forgot').click()");
    assert.equal(await read("byId('forgot-username').readOnly && byId('reauth').contains(byId('forgot-form'))"), true);
    await read("byId('forgot-back').click()");
    assert.equal(await read("document.activeElement.id"), 'reauth-password');
    const expiry = Math.floor(Date.now() / 1000) + 3600;
    host.setNextExpirySec(expiry);
    await read(`byId('reauth-forgot').click();byId('forgot-username').value='mina';
      byId('forgot-recovery-code').value='wrong-account';byId('forgot-new-password').value=byId('forgot-confirm-password').value='new-password';
      byId('forgot-form').requestSubmit()`);
    await waitFor(b, 'refuse different member', "byId('forgot-status').textContent.includes('doesn’t match')");
    assert.equal(await read("byId('message').disabled && byId('forgot-done').hidden"), true);
    await read("document.querySelector('[name=forgot-mode][value=redeem]').click();byId('forgot-reset-code').value='right-account';byId('forgot-form').requestSubmit()");
    await waitFor(b, 'code receipt', "!byId('forgot-done').hidden");
    assert.equal(await read("byId('message').disabled && byId('forgot-new-recovery').value"), 'new-code');
    await read("byId('forgot-continue').click()");
    await waitFor(b, 'draft restored', "!byId('reauth').open && !byId('message').disabled && byId('message').value==='Keep this draft'");
    assert.equal((await readIdbRecord(b)).expiresAt, expiry * 1000);
  } finally {
    await b.close().catch(() => {});
    host.server.close();
  }
});

test('Mac guest upgrade retires just the guest while recovery remains visible through Keychain failure', {timeout:90000}, async () => {
  const host = createMockHost();
  await new Promise(resolve => host.server.listen(0, '127.0.0.1', resolve));
  const b = await launchBrowser({label:'mac-upgrade', disableGpu:true});
  const read = code => b.evaluate(code);
  try {
    await b.send('Page.addScriptToEvaluateOnNewDocument', {source:`
      window.byId=id=>document.getElementById(id);
      window.__noiseDesktop={loadSession:async()=>null,clearSession:async()=>true,saveSession:async()=>false};
      window.calls=[];
      window.noiseMac={features:['upgradeGuest'],request:async(method,body)=>{
        calls.push([method,body]);
        if(method==='notificationState') return {offered:true,enabled:false};
        if(method==='upgradeGuest') return new Promise((resolve,reject)=>{
          window.finishUpgrade=()=>window.outcome==='throw'?reject(Error('Locked')):
            resolve({kept:window.outcome==='save',expiresAt:Date.now()+60000});
        });
      }};
    `});
    for (const outcome of ['launch','throw','save']) {
      const client='http://127.0.0.1:'+host.server.address().port+'/client/';
      await b.navigate('about:blank');
      await b.navigate(client+'#'+PIN+'.'+'G'.repeat(43));
      await read('window.outcome='+JSON.stringify(outcome));
      await waitFor(b,'guest invite',"byId('inv-card').dataset.state==='valid'");
      await read("byId('inv-name').value='Guest';byId('inv-name').dispatchEvent(new Event('input',{bubbles:true}));byId('inv-form').requestSubmit()");
      await waitFor(b,'guest ready',"calls.some(c=>c[0]==='signedIn') && !byId('panes').hidden");
      assert.deepEqual(await read("calls.find(c=>c[0]==='signedIn')[1].guestMemberId"),3);
      assert.ok(await read("import('./invites.mjs').then(async i=>!!(window.guest=await i.rememberedGuest()))"));
      await read(`byId('open-settings').click();byId('create-account').click();
        byId('account-username').value='TestMember';byId('account-password').value='testing-only';
        byId('account-form').requestSubmit()`);
      await waitFor(b,'recovery available while saving',"window.finishUpgrade && !byId('recovery-field').hidden && !byId('account-close').disabled");
      assert.deepEqual(await read(`(()=>{
        const payload=calls.find(c=>c[0]==='upgradeGuest')[1];
        return [Object.keys(payload).sort(),payload.token===guest.token,payload.memberId,
          payload.username,payload.pin===guest.pin,byId('recovery-code').value];
      })()`),[['memberId','pin','token','username'],true,3,'testmember',true,'sample-code']);
      await read('finishUpgrade()');
      await waitFor(b,'guest retirement',outcome==='save'?"!!localStorage.getItem('noise.mac.account.v1')":"byId('account-status').textContent.includes('next launch')");
      assert.equal(await read("import('./invites.mjs').then(async i=>!!await i.rememberedGuest())"),false);
      assert.equal(await read("byId('recovery-code').value"),'sample-code');
      assert.equal(await read("!!localStorage.getItem('noise.mac.account.v1')"),outcome==='save');
      assert.equal(await read("calls.filter(c=>c[0]==='upgradeGuest').length"),1);
    }
    assert.deepEqual(b.pageErrors,[]);
  } finally { await b.close(); host.server.close(); }
});

test('Mac Keychain recovery, notification permission, shortcut scope and update guard', { timeout: 60000 }, async () => {
  const host = createMockHost();
  await new Promise(resolve => host.server.listen(0, '127.0.0.1', resolve));
  const client = 'http://127.0.0.1:' + host.server.address().port + '/client/';
  const b = await launchBrowser({ label: 'mac-account', disableGpu: true });
  const read = code => b.evaluate(code);
  const click = selector => read("document.querySelector(" + JSON.stringify(selector) + ").click()");
  const converse = async () => {
    assert.equal(await read("!!document.querySelector('[data-kind=mac-notify]')"), false);
    await read("document.getElementById('message').value='Hello';document.getElementById('compose-form').requestSubmit()");
    await waitFor(b, 'notification offer after sending', "!!document.querySelector('[data-kind=mac-notify]')");
  };
  const login = async () => {
    await read("username.value='ari'; password.value='correct-pass-99'; login.requestSubmit()");
    await waitFor(b, 'Mac sign-in', "!document.getElementById('panes').hidden && document.querySelectorAll('#feed [data-seq]').length >= 2");
  };
  try {
    await b.send('Emulation.setDeviceMetricsOverride', { width: 1100, height: 800, deviceScaleFactor: 1.5, mobile: false });
    await b.send('Page.addScriptToEvaluateOnNewDocument', { source: `
      Object.defineProperty(navigator,'platform',{value:'MacIntel'});
      window.calls = [];
      window.__noiseDesktop = {
        loadSession: async retry => {
          calls.push(['load', retry]);
          if (location.search === '?locked' && !window.recovered) throw Error('Keychain unavailable');
          return window.stored;
        },
        saveSession: async s => {
          if (location.search === '?locked' && !window.recovered) {
            calls.push(['memory']); window.launchSession = s; return false;
          }
          calls.push(['save']); window.stored = s; return true;
        },
        clearSession: async token => { calls.push(['clear', token]); return true; },
        discardExpiredSession: async token => { calls.push(['discard', token]); }
      };
      window.noiseMac = {request: async (method, payload) => {
        calls.push([method, payload]);
        if (method === 'notificationState') return { offered: !!window.offered, enabled: !!window.allowed };
        if (method === 'requestNotifications') return window.allowed = !window.deny;
        if (method === 'notificationsOff') window.allowed = false;
        if (method === 'getHotkey') return {global:false};
        if (method === 'checkUpdate') return window.offer;
        if (method === 'installUpdate') return false;
      }};
    ` });
    await b.navigate(client);
    await clientSettled(b);
    const loads = () => read("calls.filter(c=>c[0]==='load').map(c=>c[1])");
    assert.deepEqual(await loads(), [false]);
    assert.ok(await read("document.getElementById('login-remember-field').hidden"));
    await click('#entry-server');
    assert.equal(await read("calls.some(c=>c[0]==='openLauncher')"), true);
    await login();
    const saved = await read('window.stored');
    assert.equal(saved.memberId, 1);
    assert.equal(saved.username, 'ari');
    assert.equal(saved.pin, PIN);
    assert.ok(saved.expiresAt > Date.now() && saved.expiresAt - saved.createdAt <= REMEMBER_SESSION_MS);
    assert.equal(await read("sessionStorage.getItem('noise.web.session.v1')"), null);
    assert.equal(await read("JSON.stringify(localStorage).includes(stored.token)"), false);
    assert.equal(await readIdbRecord(b), null);
    assert.equal(await read("calls.some(c=>c[0]==='requestNotifications')"), false);
    await converse();
    await click('[data-kind="mac-notify"] button:last-of-type');
    assert.equal(await read("calls.filter(c=>c[0]==='requestNotifications').length"), 1);
    await click('#open-settings');
    await click('[data-page="notif"]');
    assert.ok(await read("document.getElementById('notif-desktop').checked"));
    await click('#notif-desktop');
    await read("window.deny=true");
    await click('#notif-desktop');
    assert.equal(await read("document.getElementById('notif-desktop').checked"), false);
    assert.match(await read("document.getElementById('notif-desktop-state').textContent"), /System Settings/);
    await click('[data-page="desktop"]');
    assert.deepEqual(await read("['mac-controls','windows-controls','windows-get'].map(id=>document.getElementById(id).checkVisibility())"), [true,false,false]);
    await click('#mac-mute-settings');
    await waitFor(b, 'Mac scope loaded', "!document.getElementById('mac-mute-scope').disabled");
    assert.equal(await read("document.getElementById('mac-mute-scope').value"), 'local');
    await read("const scope = document.getElementById('mac-mute-scope');scope.value='global';scope.dispatchEvent(new Event('change'))");
    assert.deepEqual(await read("calls.find(c=>c[0]==='hotkey')?.[1]"), { key:'KeyM', modifiers:['command','shift'], global:true });
    await click('#binding-mute');
    await read("document.getElementById('binding-mute').dispatchEvent(new KeyboardEvent('keydown',{key:'Y',code:'KeyY',metaKey:true,shiftKey:true,bubbles:true}))");
    assert.equal(await read("calls.filter(c=>c[0]==='hotkey').at(-1)?.[1].global"), false, 'new key does not inherit background use');
    for (const theme of ['dark','paper','contrast']) {
      assert.equal(await read(`(() => {
        document.body.dataset.theme='${theme}';
        const scope=document.getElementById('mac-mute-scope');
        return scope.offsetWidth>0 && scope.closest('.kbrow-wrap').scrollWidth<=scope.closest('.kbrow-wrap').clientWidth;
      })()`), true, theme + ' mute scope fits');
    }
    await click('#settings-close');
    await read(`(async () => {
      const updates = await import('/client/pwa.mjs');
      window.activity = true;
      updates.setUpdateGuard(() => !window.activity, async () => !window.activity);
      window.offer = {version:'2.3.1'};
      document.getElementById('mac-check-updates').click();
    })()`);
    assert.equal(await read("!!document.getElementById('mac-update-reminder')"), false);
    await read("window.activity = false; import('/client/pwa.mjs').then(m=>m.renderUpdate())");
    assert.equal(await read("document.getElementById('mac-update-reminder').checkVisibility()"), true);
    assert.equal(await read("!!document.querySelector('#update-banner[open]')"), false);
    await click('#mac-review');
    assert.equal(await read("document.getElementById('update-mac').textContent"), 'Update and restart');
    await read("window.activity = true; document.getElementById('update-mac').click()");
    assert.equal(await read("calls.some(c=>c[0]==='installUpdate')"), false);
    await read("window.activity = false; import('/client/pwa.mjs').then(m=>m.renderUpdate())");
    await click('#mac-review');
    await click('#update-mac');
    assert.deepEqual(await read("calls.find(c=>c[0]==='installUpdate')?.[1]"), {version:'2.3.1'});
    await click('#update-skip');
    assert.equal(await read("localStorage.getItem('noise.update.skippedMac.v1')"), '2.3.1');
    assert.equal(await read("document.querySelector('[data-page=desktop] .update-dot').hidden"), false);
    assert.equal(await read("!!document.getElementById('mac-update-reminder')"), false);
    await b.navigate(client + '?locked');
    await clientSettled(b);
    assert.deepEqual(await read("[username.value,document.activeElement.id,document.getElementById('mac-options').hidden]"), ['ari','password',false]);
    await login();
    assert.equal(await read("calls.some(c=>c[0]==='save')"), false);
    assert.equal(await read("calls.some(c=>c[0]==='memory') && !!window.launchSession.token"), true);
    assert.equal(await read("sessionStorage.getItem('noise.web.session.v1')"), null);
    await converse();
    await click('[data-kind="mac-notify"] button:first-of-type');
    assert.equal(await read("calls.some(c=>c[0]==='requestNotifications')"), false);
    await b.navigate(client + '?locked');
    await clientSettled(b);
    await click('#mac-switch');
    assert.deepEqual(await loads(), [false]);
    assert.deepEqual(await read("[username.value,username.readOnly,document.activeElement.id]"), ['',false,'username']);
    await read("window.recovered=true;window.stored=" + JSON.stringify({...saved,memberId:2}));
    await click('#mac-retry');
    await waitFor(b, 'reject a mismatched account', "document.getElementById('login-status').textContent.includes('doesn’t match')");
    assert.deepEqual(await loads(), [false, true]);
    assert.ok(await read(SIGNED_OUT));
    await b.navigate(client + '?locked');
    await clientSettled(b);
    await read("window.recovered=true;window.stored=" + JSON.stringify(saved));
    await click('#mac-retry');
    await waitFor(b, 'Mac Keychain retry', "!document.getElementById('panes').hidden && document.getElementById('user-name').textContent === 'Ari'");
    assert.deepEqual(await loads(), [false, true]);
    assert.equal(await read("calls.some(c=>c[0]==='save')"), false);
    await click('#logout');
    await waitFor(b, 'token-scoped logout', SIGN_OUT_DONE);
    assert.equal(await read("calls.find(c=>c[0]==='clear')?.[1]"), saved.token);
  } finally {
    await b.close().catch(() => {});
    host.server.close();
  }
});
