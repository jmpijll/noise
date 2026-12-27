// Host contract v3 for room previews (WP7): the fixture against a stub host
// (unit), then the same contract through the dev-ui proxy against the real
// host (conformance). Run: node --test --test-isolation=none scripts/test-voice-preview.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
// A namespace import, so the same file also runs (and fails per test) against
// an older fixture that lacks an export.
import * as fixtureModule from './dev-fixture-voice.mjs';
const { voicePreviewFixture, fixtureStatus = new WeakMap(), decodeRow = () => null, rowId = () => '', STILL_UPLOAD_MS = 10_000 } = fixtureModule;
import { STILL, formatDuration, jpegSize, publishStills, validStill } from '../src/browser/voice-preview.mjs';

// A structurally complete JPEG of the given frame size: SOI, (COM), SOF0,
// SOS with entropy-coded data (a stuffed FF00 and a restart marker), EOI.
const SOS = [0xff, 0xda, 0x00, 0x08, 1, 1, 0x00, 0x00, 0x3f, 0x00, 0x12, 0xff, 0x00, 0x34, 0xff, 0xd0, 0x56];
const sof = (width, height) => [0xff, 0xc0, 0x00, 0x0b, 8, height >> 8, height & 255, width >> 8, width & 255, 1, 1, 0x11, 0];
export function jpeg(width, height, pad = 0) {
  const com = pad ? [0xff, 0xfe, (pad + 2) >> 8, (pad + 2) & 255, ...new Array(pad).fill(32)] : [];
  return Buffer.from([0xff, 0xd8, ...com, ...sof(width, height), ...SOS, 0xff, 0xd9]).toString('base64');
}

// ---------- Unit: the fixture over a stub host ----------
// Sessions are member ids as strings. Lounge = 2; member 2 (Mara) publishes
// video track 11/7 there (a rendition 12/1 of it too), member 3 track 13/1;
// member 4 has no access to anything. Member 1 is the owner (the system
// rows' stand-in author).
function stub() {
  let t = 1_000_000, hostSeq = 5;
  const voice = new Set([2, 3]);
  const tracks = [{ kind: 'video', track: 11, generation: 7, member_id: 2 }, { kind: 'video', track: 12, generation: 1, member_id: 2, rendition_of: 11 },
    { kind: 'video', track: 13, generation: 1, member_id: 3 }];
  const access = new Map([[2, new Set([1, 2, 3])], [9, new Set([1])]]);
  const rtc = new Set();          // members with a media peer (the host's `members` = voice ∪ rtc)
  const api = [];                 // history writes, as the host stores them
  const calls = [];               // host requests the fixture made
  const peers = [];               // observed watch peers (the relay stand-in)
  const s = { longPoll: false, eventsError: null, hostEvents: [] };
  const presence = (channel) => ({ voice_members: [...voice], members: [...new Set([...voice, ...rtc])], tracks: channel === 2 ? tracks.map((x) => ({ ...x })) : [] });
  const h = {
    channels: { lounge: 2, mods: 9 },
    members: { jamie: { member_id: 1 }, mara: { member_id: 2 }, jules: { member_id: 3 }, obi: { member_id: 4 } },
    api: async (who, area, command) => {
      if (area === 'presence') return presence(command.channel);
      const prior = api.find((r) => r.command.client_message_id === command.client_message_id && r.command.channel_id === command.channel_id);
      if (prior) return { message: prior.message };
      const message = { message_id: api.length + 1, author_id: h.members[who].member_id, body: command.body, seq: api.length + 1 };
      api.push({ who, area, command, message });
      return { message };
    },
  };
  const relay = { wrap: async (sdp, on) => { peers.push(on); return sdp + ' (relayed)'; } };
  const make = () => voicePreviewFixture(h, { now: () => t, relay });
  let fixture = make();
  const host = async (session, a, c, opts = {}) => {
    calls.push({ a, c });
    const me = Number(session);
    if (!h.members[Object.keys(h.members).find((k) => h.members[k].member_id === me)]) return { ok: false, error: 'unauthenticated' };
    if (a === 'account' && c.op === 'whoami') return { ok: true, result: { member_id: me } };
    if (a === 'account' && c.op === 'online_members') return { ok: true, result: { members: [], superseded: false } };
    if (a === 'events') {
      if (s.longPoll && c.timeout_ms !== 0) return new Promise((_, reject) => opts.signal?.addEventListener('abort', () => reject(opts.signal.reason)));
      if (s.eventsError) return { ok: false, error: s.eventsError };
      return { ok: true, result: { seq: hostSeq, events: s.hostEvents } };
    }
    if (a === 'rtc') { if (!access.get(c.channel)?.has(me)) return { ok: false, error: 'forbidden' }; rtc.add(me); return { ok: true, result: { sdp: 'v=0' } }; }
    if (a === 'presence') {
      if (!access.get(c.channel)?.has(me)) return { ok: false, error: 'forbidden' };
      return { ok: true, result: presence(c.channel) };
    }
    if (a === 'history' && c.op === 'sync') return { ok: true, result: { messages: api.filter((r) => r.command.channel_id === c.channel_id).map((r) => ({ ...r.message })) } };
    if (a === 'history') return { ok: true, result: {} };
    return { ok: false, error: 'invalid_request' };
  };
  const rpc = (session, area, command) => fixture({ session: String(session), request: { area, command } }, (a, c, o) => host(session, a, c, o));
  Object.defineProperty(s, 'fixture', { get: () => fixture });
  return Object.assign(s, { h, restart: () => { fixture = make(); }, rpc, voice, tracks, access, api, calls, rtc, peers,
    tick: (ms) => { t += ms; }, now: () => t, hostAdvance: () => hostSeq++ });
}
const preview = async (s, session = 1) => (await s.rpc(session, 'presence', { channel: 2 })).result.voice_preview;
const wait = async (s, since, preview_since, session = 1) => (await s.rpc(session, 'events', { op: 'wait', since, timeout_ms: 10000, ...(preview_since != null ? { preview_since } : {}) })).result;
const join = (s, session, client, channel = 2) => s.rpc(session, 'account', { op: 'online_members', client_id: client, voice_channel: channel });
const occOf = async (s, member) => (await preview(s)).members.find((m) => m.member_id === member)?.occupancy;

test('unit: events — the host cursor is the host’s; the preview cursor replays an ordered prefix', async () => {
  const s = stub();
  const start = await wait(s, 0);
  assert.equal(start.seq, 5, 'the host’s seq, unchanged');
  assert.ok(Number.isSafeInteger(start.preview_seq));
  assert.ok(s.calls.filter((c) => c.a === 'events').every((c) => !('preview_since' in c.c)), 'preview_since never reaches the host');
  await s.rpc(2, 'voice_preview', { op: 'set_previews', channel: 2, enabled: false });
  const first = await wait(s, 5, start.preview_seq);
  assert.deepEqual(first.events, [{ kind: 'presence', channel_id: 2, preview: true }]);
  assert.equal(first.seq, 5);
  assert.ok(first.preview_seq > start.preview_seq);
  // More happens; the same cursors asked again: the first answer's events
  // are an ordered prefix of the second's.
  await s.rpc(1, 'voice_preview', { op: 'set_previews', channel: 9, enabled: true });
  const again = await wait(s, 5, start.preview_seq);
  assert.deepEqual(again.events.slice(0, first.events.length), first.events);
  assert.deepEqual(again.events.slice(first.events.length), [{ kind: 'presence', channel_id: 9, preview: true }]);
  // Another session at the same cursor (no per-session consumption), told
  // only about the rooms it can read.
  assert.deepEqual((await wait(s, 5, start.preview_seq, 3)).events, first.events);
  assert.deepEqual((await wait(s, 5, again.preview_seq)).events, []);
  // Without a preview cursor: no preview events, and a cursor to start from.
  const none = await wait(s, 5);
  assert.deepEqual(none.events, []);
  assert.equal(none.preview_seq, again.preview_seq);
});

test('unit: events — a fixture wake waits for the host’s own answer (session and status)', async () => {
  const s = stub();
  const start = await wait(s, 0);
  s.longPoll = true;
  const pending = s.rpc(1, 'events', { op: 'wait', since: 5, timeout_ms: 10000, preview_since: start.preview_seq });
  await new Promise((r) => setImmediate(r));
  s.eventsError = 'unauthenticated';
  await s.rpc(2, 'voice_preview', { op: 'set_previews', channel: 2, enabled: false });
  assert.deepEqual(await pending, { ok: false, error: 'unauthenticated' }, 'the host’s refusal, not a synthetic reply');
  assert.ok(s.calls.some((c) => c.a === 'events' && c.c.timeout_ms === 0), 'the host was asked after the wake');
  s.eventsError = null;
  // Pending preview events with the host still long-polling: the host is
  // asked without waiting.
  const r = await s.rpc(1, 'events', { op: 'wait', since: 5, timeout_ms: 10000, preview_since: start.preview_seq });
  assert.equal(r.ok, true);
  assert.deepEqual(r.result.events, [{ kind: 'presence', channel_id: 2, preview: true }]);
  // A live wait, woken: the host's answer (now accepted) with the event.
  const next = s.rpc(1, 'events', { op: 'wait', since: 5, timeout_ms: 10000, preview_since: r.result.preview_seq });
  await new Promise((r) => setImmediate(r));
  await s.rpc(2, 'voice_preview', { op: 'set_previews', channel: 2, enabled: true });
  const w = await next;
  assert.equal(w.ok, true);
  assert.deepEqual(w.result.events, [{ kind: 'presence', channel_id: 2, preview: true }]);
  assert.ok(w.result.preview_seq > r.result.preview_seq);
});

test('unit: events — readers without access are not told; a trimmed cursor gets `channels`', async () => {
  const s = stub();
  const start = await wait(s, 0);
  await s.rpc(2, 'voice_preview', { op: 'set_previews', channel: 2, enabled: false });
  s.access.get(2).delete(3);
  assert.deepEqual((await wait(s, 5, start.preview_seq, 3)).events, []);
  for (let i = 0; i < 1100; i++) await s.rpc(2, 'voice_preview', { op: 'set_previews', channel: 2, enabled: i % 2 === 0 });
  const events = (await wait(s, 5, start.preview_seq)).events;
  assert.ok(events.some((e) => e.kind === 'channels'), JSON.stringify(events));
});

test('unit: C1 — preview_rev rises with every change, in presence and stills alike; access changes bump it', async () => {
  const s = stub();
  const revs = [(await preview(s)).preview_rev];
  const step = async (label, change) => {
    await change();
    const p = await preview(s);
    assert.ok(p.preview_rev > revs.at(-1), label + ': ' + p.preview_rev + ' after ' + revs.at(-1));
    revs.push(p.preview_rev);
  };
  assert.equal((await preview(s)).preview_rev, revs[0], 'no change, same rev');
  await step('consent', () => s.rpc(2, 'voice_preview', { op: 'set_previews', channel: 2, enabled: false }));
  await step('consent back', () => s.rpc(2, 'voice_preview', { op: 'set_previews', channel: 2, enabled: true }));
  await step('a still', () => s.rpc(2, 'voice_preview', { op: 'put_still', channel: 2, track: 11, generation: 7, jpeg: jpeg(320, 180) }));
  await step('a new generation', async () => { s.tick(1); s.tracks[0].generation = 8; });
  await step('access (the host’s `channels` event)', async () => { s.hostEvents = [{ kind: 'channels' }]; await wait(s, 5, 0); s.hostEvents = []; });
  await step('a join', async () => { s.tick(1); s.voice.add(1); await join(s, 1, 'tab-1'); });
  await step('a harness scene (dev: drawn speaking)', async () => { s.h.voiceScene = 'grid'; });
  assert.equal((await preview(s)).members.find((m) => m.member_id === 3).speaking, false, 'the scene is applied');
  const stills = (await s.rpc(1, 'voice_preview', { op: 'stills', channel: 2 })).result;
  assert.equal(stills.preview_rev, revs.at(-1), 'stills carry the same rev');
  // The generation change withdrew the old still: a newer answer without the ref.
  assert.deepEqual((await preview(s)).stills, []);
});

test('unit: C2 — an occupancy id per observed join, owned by its client; a rebind or rejoin is a new id', async () => {
  const s = stub();
  s.voice.delete(2);
  await preview(s); s.tick(1);
  s.voice.add(2);
  await join(s, 2, 'tab-a');
  const e1 = await occOf(s, 2);
  assert.ok(Number.isSafeInteger(e1));
  const mute = (occupancy, client_id, muted = true, session = 2) => s.rpc(session, 'voice_preview', { op: 'set_muted', channel: 2, muted, occupancy, client_id });
  assert.equal((await mute(e1, 'tab-b')).error, 'forbidden', 'another client of the same member');
  assert.equal((await mute(e1, 'tab-a', true, 3)).error, 'forbidden', 'another member');
  assert.equal((await mute(e1, 'tab-a')).ok, true, 'the joining client');
  // The heartbeat of the same client in the same room keeps the id.
  await join(s, 2, 'tab-a');
  assert.equal(await occOf(s, 2), e1);
  // A rebind (another client joins): a new id, without the old report.
  s.tick(1);
  await join(s, 2, 'tab-b');
  const e2 = await occOf(s, 2);
  assert.notEqual(e2, e1);
  assert.equal('muted' in (await preview(s)).members.find((m) => m.member_id === 2), false);
  assert.equal((await mute(e1, 'tab-a', false)).error, 'forbidden', 'the old occupancy cannot write');
  assert.equal((await mute(e2, 'tab-a')).error, 'forbidden', 'nor the old client');
  assert.equal((await mute(e2, 'tab-b')).ok, true);
  // Leave (the client reports no room) and rejoin: a new id again.
  s.tick(1);
  await join(s, 2, 'tab-b', null);
  s.voice.delete(2); s.tick(1); await preview(s);
  s.tick(1); s.voice.add(2); await join(s, 2, 'tab-b');
  const e3 = await occOf(s, 2);
  assert.ok(e3 > e2 && e2 > e1, [e1, e2, e3].join(' '));
  // Lease expiry (absence from the host's voice members) ends it too.
  s.voice.delete(2); s.tick(1); await preview(s);
  assert.equal(s.fixture.state.occupancy.has('2/2'), false);
  // Ids are unique across a restart (wall-clock-seeded counter).
  s.tick(1); s.restart(); s.voice.add(2); await join(s, 2, 'tab-c');
  assert.ok((await occOf(s, 2)) > e3);
});

test('unit: C2 — a member whose join was not observed gets an id with no owner; the first writer claims it', async () => {
  const s = stub();
  const occ = await occOf(s, 3);
  assert.ok(Number.isSafeInteger(occ));
  assert.equal((await s.rpc(3, 'voice_preview', { op: 'set_muted', channel: 2, muted: true, occupancy: occ, client_id: 'x' })).ok, true);
  assert.equal((await s.rpc(3, 'voice_preview', { op: 'set_muted', channel: 2, muted: false, occupancy: occ, client_id: 'y' })).error, 'forbidden');
});

test('unit: members — unknown fields are omitted, not guessed', async () => {
  const s = stub();
  const members = (await preview(s)).members;
  assert.deepEqual(members.map((m) => Object.keys(m).sort()), [['member_id', 'occupancy'], ['member_id', 'occupancy']]);
  const occ = members[0].occupancy;
  await s.rpc(2, 'voice_preview', { op: 'set_muted', channel: 2, muted: false, occupancy: occ, client_id: 'c' });
  assert.deepEqual((await preview(s)).members[0], { member_id: 2, occupancy: occ, muted: false });
});

test('unit: C4 — put_still: own live publication, consent, one complete JPEG; the host stamps the time', async () => {
  const s = stub();
  const put = (session, jpg, track = 11, generation = 7) => s.rpc(session, 'voice_preview', { op: 'put_still', channel: 2, track, generation, jpeg: jpg });
  const good = jpeg(320, 180);
  assert.equal((await put(1, good)).error, 'forbidden', 'not the publisher');
  assert.equal((await put(3, good, 13, 1)).error, 'forbidden', 'publisher without consent');
  assert.equal((await put(2, good, 11, 6)).error, 'forbidden', 'an ended generation');
  assert.equal((await put(2, jpeg(640, 360))).error, 'invalid_request', 'too large a frame');
  assert.equal((await put(2, Buffer.from('not a jpeg at all').toString('base64'))).error, 'invalid_request');
  assert.equal((await put(2, jpeg(320, 180, STILL.bytes))).error, 'invalid_request', 'too many bytes');
  assert.equal((await put(2, good + '==')).error, 'invalid_request', 'bad base64');
  const noScan = Buffer.from([0xff, 0xd8, ...sof(320, 180), 0xff, 0xd9]).toString('base64');
  assert.equal((await put(2, noScan)).error, 'invalid_request', 'no scan');
  assert.equal((await s.rpc(2, 'voice_preview', { op: 'put_still', channel: 2, track: 11, generation: 7, jpeg: good, captured_at: 1 })).ok, true);
  const [still] = (await s.rpc(1, 'voice_preview', { op: 'stills', channel: 2 })).result.stills;
  assert.deepEqual(still, { track: 11, generation: 7, captured_at: s.now(), jpeg: good });
  assert.deepEqual((await preview(s)).stills, [{ track: 11, generation: 7 }]);
});

test('unit: C4 — one accepted upload per publication per 10 s, else 429 rate_limited with retry_after_ms', async () => {
  const s = stub();
  const put = () => s.rpc(2, 'voice_preview', { op: 'put_still', channel: 2, track: 11, generation: 7, jpeg: jpeg(320, 180) });
  assert.equal((await put()).ok, true);
  s.tick(4000);
  const limited = await put();
  assert.deepEqual(limited, { ok: false, error: 'rate_limited', retry_after_ms: STILL_UPLOAD_MS - 4000 });
  assert.equal(fixtureStatus.get(limited), 429);
  assert.equal(s.fixture.state.stills.get('2/2/11/7').captured_at, s.now() - 4000, 'the refused upload stored nothing');
  s.tick(STILL_UPLOAD_MS - 4000);
  assert.equal((await put()).ok, true);
  assert.equal(s.fixture.state.stills.size, 1, 'one frame per publication');
});

test('unit: consent removal withdraws the stills at once and says so in presence', async () => {
  const s = stub();
  await s.rpc(2, 'voice_preview', { op: 'put_still', channel: 2, track: 11, generation: 7, jpeg: jpeg(320, 180) });
  assert.equal((await preview(s, 2)).allow_stills, true);
  await s.rpc(2, 'voice_preview', { op: 'set_previews', channel: 2, enabled: false });
  assert.deepEqual((await s.rpc(1, 'voice_preview', { op: 'stills', channel: 2 })).result.stills, []);
  assert.deepEqual((await preview(s)).stills, []);
  assert.equal((await preview(s, 2)).allow_stills, false);
  // Re-enabling does not bring the withdrawn picture back.
  await s.rpc(2, 'voice_preview', { op: 'set_previews', channel: 2, enabled: true });
  assert.deepEqual((await s.rpc(1, 'voice_preview', { op: 'stills', channel: 2 })).result.stills, []);
});

test('unit: C4 — at 40 s the still’s bytes are evicted; a later upload is a new still', async () => {
  const s = stub();
  const put = () => s.rpc(2, 'voice_preview', { op: 'put_still', channel: 2, track: 11, generation: 7, jpeg: jpeg(320, 180) });
  await put();
  s.tick(STILL.lifeMs - 1);
  assert.equal((await s.rpc(1, 'voice_preview', { op: 'stills', channel: 2 })).result.stills.length, 1);
  const before = s.fixture.state.cursor();
  s.tick(1);
  assert.deepEqual((await s.rpc(1, 'voice_preview', { op: 'stills', channel: 2 })).result.stills, []);
  assert.equal(s.fixture.state.stills.size, 0, 'the bytes are gone');
  assert.ok(s.fixture.state.cursor() > before, 'readers are told');
  assert.deepEqual((await preview(s)).stills, []);
  const told = s.fixture.state.cursor();
  await put();
  assert.ok(s.fixture.state.cursor() > told, 'a new still, announced');
  assert.equal((await s.rpc(1, 'voice_preview', { op: 'stills', channel: 2 })).result.stills[0].captured_at, s.now());
});

test('unit: access is the host’s join permission, on every request — revoked readers get nothing', async () => {
  const s = stub();
  await s.rpc(2, 'voice_preview', { op: 'put_still', channel: 2, track: 11, generation: 7, jpeg: jpeg(320, 180) });
  s.access.get(2).delete(1);
  for (const [area, command] of [['presence', { channel: 2 }], ['voice_preview', { op: 'stills', channel: 2 }], ['voice_preview', { op: 'set_previews', channel: 2, enabled: true }],
    ['voice_preview', { op: 'set_muted', channel: 2, muted: true, occupancy: 1, client_id: 'x' }], ['voice_preview', { op: 'put_still', channel: 2, track: 11, generation: 7, jpeg: jpeg(320, 180) }]])
    assert.deepEqual(await s.rpc(1, area, command), { ok: false, error: 'forbidden' }, command.op ?? area);
  assert.deepEqual(await s.rpc(4, 'voice_preview', { op: 'stills', channel: 2 }), { ok: false, error: 'forbidden' }, 'a member without access');
  assert.deepEqual(await s.rpc(99, 'voice_preview', { op: 'stills', channel: 2 }), { ok: false, error: 'unauthenticated' }, 'no session');
  assert.deepEqual(await s.rpc(1, 'voice_preview', { op: 'stills', channel: 'x' }), { ok: false, error: 'invalid_request' });
});

test('unit: C5 — a viewer is a live receive peer, once per member, across renditions; Stop watching in the call drops it', async () => {
  const s = stub();
  const viewers = async () => (await s.rpc(1, 'presence', { channel: 2 })).result.tracks.find((t) => t.track === 11).viewers;
  const offer = async (session, track = 11, generation = 7) => {
    const r = await s.rpc(session, 'rtc', { op: 'offer', channel: 2, tracks: [{ direction: 'watch', kind: 'video', track, generation }] });
    assert.equal(r.result.sdp, 'v=0 (relayed)', 'the answer goes through the relay');
    return s.peers.at(-1);
  };
  await preview(s);
  assert.equal(await viewers(), 0);
  const a = await offer(1);
  assert.equal(await viewers(), 0, 'an accepted offer is not yet a live peer');
  a.alive();
  assert.equal(await viewers(), 1);
  const b1 = await offer(3), b2 = await offer(3, 12, 1);   // member 3: the source and a rendition
  b1.alive(); b2.alive();
  assert.equal(await viewers(), 2, 'once per member, renditions counted for their source');
  b1.closed();
  assert.equal(await viewers(), 2, 'member 3 still watches the rendition');
  b2.closed();
  assert.equal(s.voice.has(3) && s.rtc.has(3), true, 'member 3 is still in the call');
  assert.equal(await viewers(), 1, 'the last matching watch closed');
  a.closed();
  assert.equal(await viewers(), 0);
});

test('unit: C6 — durable system rows: (room, member, occupancy, kind) once, kind and detail in the message, readable after a restart', async () => {
  const s = stub();
  await preview(s);
  assert.equal(s.api.length, 0, 'nothing before arm()');
  await s.fixture.arm();
  await new Promise((r) => setImmediate(r));
  const kinds = () => s.api.map((r) => decodeRow(s.h, r.message)?.kind);
  assert.deepEqual(kinds(), ['live', 'live'], 'the publications live at arm() get their went-live row; the occupants none');
  s.tick(1); s.voice.add(1); await join(s, 1, 'tab-1');
  const occ = await occOf(s, 1);
  s.tick(1); await join(s, 1, 'tab-1', null);
  s.voice.delete(1); s.tick(1); await preview(s);
  const start = s.fixture.state.pubs.get('2/2/11/7').startedAt;
  s.tracks.splice(0, 2); s.tick(42_000); await preview(s);
  await preview(s);
  await new Promise((r) => setImmediate(r));
  assert.deepEqual(kinds(), ['live', 'live', 'voice_join', 'voice_leave', 'stream_end']);
  assert.ok(s.api.every((r) => r.who === 'jamie'), 'written as the system (owner stand-in), whatever the member may post');
  const ids = s.api.map((r) => r.command.client_message_id);
  assert.equal(new Set(ids).size, ids.length);
  assert.equal(ids[2], rowId(2, 1, occ, 'voice_join'));
  assert.equal(ids[4], rowId(2, 2, '11:7', 'stream_end'));
  const end = decodeRow(s.h, s.api[4].message);
  assert.equal(end.event.member_id, 2);
  assert.equal(end.event.duration_ms, end.event.ended_at_ms - end.event.started_at_ms);
  assert.equal(end.event.started_at_ms, start);
  // A refreshed reader, and a reader after a restart, read the same rows.
  const read = async () => (await s.rpc(3, 'history', { op: 'sync', channel_id: 2 })).result.messages.map((m) => [m.kind, m.event?.member_id, m.event?.duration_ms ?? null]);
  const first = await read();
  s.restart();
  assert.deepEqual(await read(), first);
  assert.equal(first.length, 5);
  // Nobody forges one: a body carrying the mark is refused; a changed body
  // or another author is an ordinary message.
  assert.equal((await s.rpc(3, 'history', { op: 'send_message', channel_id: 2, client_message_id: 'x', body: s.api[4].message.body, upload_ids: [] })).error, 'invalid_request');
  assert.equal(decodeRow(s.h, { ...s.api[4].message, author_id: 3 }), null);
  assert.equal(decodeRow(s.h, { ...s.api[4].message, body: s.api[4].message.body.replace('was live', 'joined') }), null);
});

test('unit: the shared helpers — a complete JPEG and nothing less', () => {
  const b = (...parts) => Buffer.from(parts.flat());
  assert.deepEqual(jpegSize(Buffer.from(jpeg(320, 180), 'base64')), { width: 320, height: 180 });
  const SOI = [0xff, 0xd8], EOI = [0xff, 0xd9];
  assert.equal(jpegSize(b(SOI, sof(320, 180), EOI)), null, 'no scan');
  assert.equal(jpegSize(b(SOI, SOS, sof(320, 180), EOI)), null, 'a scan before the frame header');
  assert.equal(jpegSize(b(SOI, sof(320, 180), SOS)), null, 'no EOI');
  assert.equal(jpegSize(b(SOI, sof(320, 180), SOS, EOI, [0])), null, 'bytes after EOI');
  assert.equal(jpegSize(b(SOI, sof(320, 180), sof(320, 180), SOS, EOI)), null, 'two frame headers');
  assert.equal(jpegSize(b(SOI, sof(320, 180), [0xff, 0xd0], SOS, EOI)), null, 'a restart marker outside a scan');
  assert.equal(jpegSize(b(SOI, sof(320, 180), SOS.slice(0, 10), [0xff, 0xd9, 0x11], EOI)), null, 'EOI inside the data is not last');
  assert.deepEqual(jpegSize(b(SOI, sof(320, 180), SOS, SOS, EOI)), { width: 320, height: 180 }, 'progressive: several scans');
  // C4 (backend round): a scan with no entropy-coded data (the 27-byte
  // image), and a frame header other than SOF0 or SOF2.
  assert.equal(jpegSize(b(SOI, sof(320, 180), SOS.slice(0, 10), EOI)), null, 'SOS directly followed by EOI');
  // Only marker fill or only a restart marker is no entropy-coded data; a
  // stuffed FF00 alone is one byte of it.
  assert.equal(jpegSize(b(SOI, sof(320, 180), SOS.slice(0, 10), [0xff], EOI)), null, 'a scan of one fill byte');
  assert.equal(jpegSize(b(SOI, sof(320, 180), SOS.slice(0, 10), [0xff, 0xd0], EOI)), null, 'a scan of only RST0');
  assert.deepEqual(jpegSize(b(SOI, sof(320, 180), SOS.slice(0, 10), [0xff, 0x00], EOI)), { width: 320, height: 180 }, 'a stuffed FF00 is data');
  const sof1 = sof(320, 180); sof1[1] = 0xc1;
  assert.equal(jpegSize(b(SOI, sof1, SOS, EOI)), null, 'an extended-sequential frame (SOF1)');
  const sof2 = sof(320, 180); sof2[1] = 0xc2;
  assert.deepEqual(jpegSize(b(SOI, sof2, SOS, SOS, EOI)), { width: 320, height: 180 }, 'progressive (SOF2)');
  // The real fixtures the host's tests use.
  for (const name of ['baseline', 'progressive']) {
    const real = fs.readFileSync(new URL(`../tests/fixtures/stills/${name}.jpg`, import.meta.url));
    assert.ok(validStill(real.toString('base64')), name);
  }
  assert.equal(validStill(jpeg(321, 180)), null);
  assert.ok(validStill(jpeg(320, 180)));
  assert.deepEqual([42_000, 42 * 60000, 72 * 60000, 3_600_000].map(formatDuration), ['42 s', '42 min', '1 h 12 min', '1 h']);
});

test('unit: publishStills stops scheduling once its track ends', async () => {
  const prevDoc = globalThis.document;
  const prevSetTimeout = globalThis.setTimeout;
  let scheduled = 0;
  globalThis.document = { createElement: () => ({ width: 0, height: 0 }) };
  globalThis.setTimeout = (...args) => { scheduled++; return prevSetTimeout(...args); };
  try {
    const stop = publishStills({ readyState: 'ended' }, async () => {}, { everyMs: 50 });
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(scheduled, 0, 'an ended track must not schedule further still captures');
    stop();
  } finally {
    globalThis.document = prevDoc;
    globalThis.setTimeout = prevSetTimeout;
  }
});

// ---------- Conformance: the proxy and the real host ----------
// The same subtests run twice: through the dev-ui proxy with the fixture over
// a stock host (NOISE_VOICE_PREVIEW=0), and against the host's own room
// previews (NOISE_VOICE_PREVIEW=1 — on unless =0 — no fixture; `node --test
// --test-name-pattern "real host's own"` runs only that one).
for (const source of ['fixture', 'host']) {
const real = source === 'host';
test(real ? "conformance: the real host's own room previews (NOISE_VOICE_PREVIEW=1)" : 'conformance: through the dev-ui proxy against the real host', { timeout: 300_000 }, async (t) => {
  const { installCleanup, startDevUi } = await import('./dev-ui.mjs');
  installCleanup();
  const h = await startDevUi({ port: 0, seed: 'demo', voice: true, sessionFile: false, log: () => {},
    ...(real ? { preview: 'host' } : { fixture: 'voice' }) });
  try {
    const post = async (base, who, area, command, headers = {}) => {
      const r = await fetch(base + '/api/v1/request', { method: 'POST', headers: { 'Content-Type': 'application/json', ...headers },
        body: JSON.stringify({ session: h.members[who]?.token ?? who, request: { area, command } }) });
      return { status: r.status, cache: r.headers.get('cache-control'), retry: r.headers.get('retry-after'), body: await r.json().catch(() => null) };
    };
    const via = (who, area, command, headers) => post(h.origin, who, area, command, headers);
    const direct = (who, area, command, headers) => post(h.hostBase, who, area, command, headers);
    const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
    const lounge = h.channels.lounge, mods = h.channels.mods;
    const mara = h.members.mara.member_id, theo = h.members.theo.member_id;
    // Mara's bot is live in the Lounge.
    let own;
    for (let i = 0; i < 100 && !own; i++) {
      own = (await via('jamie', 'presence', { channel: lounge })).body.result.tracks.find((x) => x.kind === 'video' && x.member_id === mara && x.rendition_of == null);
      if (!own) await sleep(200);
    }
    assert.ok(own, 'Mara is live');
    // Mara's bot uploads too: wait out its rate limit.
    const putOk = async (jpg) => {
      for (let i = 0; i < 3; i++) {
        const r = await via('mara', 'voice_preview', { op: 'put_still', channel: lounge, track: own.track, generation: own.generation, jpeg: jpg });
        if (r.body.error !== 'rate_limited') return r;
        await sleep(r.body.retry_after_ms + 50);
      }
      throw Error('still rate limited');
    };

    await t.test('presence: v3 metadata (preview_rev), no-store', async () => {
      const r = await via('jamie', 'presence', { channel: lounge });
      assert.equal(r.status, 200); assert.equal(r.cache, 'no-store');
      const vp = r.body.result.voice_preview;
      assert.equal(vp.version, 1);
      assert.ok(Number.isSafeInteger(vp.preview_rev));
      assert.ok(vp.members.every((m) => Number.isSafeInteger(m.member_id) && 'occupancy' in m));
      assert.ok(Number.isSafeInteger(own.viewers));
    });
    await t.test('put_still: the publisher’s own complete JPEG within limits, one per 10 s', async () => {
      const put = (who, jpg, track = own.track) => via(who, 'voice_preview', { op: 'put_still', channel: lounge, track, generation: own.generation, jpeg: jpg });
      assert.equal((await put('jamie', jpeg(320, 180))).body.error, 'forbidden');
      assert.equal((await put('mara', jpeg(640, 360))).body.error, 'invalid_request');
      assert.equal((await put('mara', 'AAAA')).body.error, 'invalid_request');
      assert.equal((await put('mara', Buffer.from([0xff, 0xd8, ...sof(320, 180), 0xff, 0xd9]).toString('base64'))).body.error, 'invalid_request', 'no scan');
      assert.equal((await put('mara', jpeg(320, 180), own.track + 999)).body.error, 'forbidden');
      assert.equal((await putOk(jpeg(320, 180))).body.ok, true);
      const again = await put('mara', jpeg(320, 180));
      assert.deepEqual([again.status, again.body.error], [429, 'rate_limited']);
      assert.ok(again.body.retry_after_ms > 0 && again.body.retry_after_ms <= 10_000 && Number(again.retry) >= 1, JSON.stringify(again));
      const r = await via('jamie', 'voice_preview', { op: 'stills', channel: lounge });
      assert.equal(r.cache, 'no-store');
      assert.ok(Number.isSafeInteger(r.body.result.preview_rev));
      assert.ok(r.body.result.stills.some((x) => x.track === own.track && x.jpeg === jpeg(320, 180)));
    });
    await t.test('consent changed mid-capture: the rev rises, the next upload is refused and the still is gone', async () => {
      const before = (await via('jamie', 'presence', { channel: lounge })).body.result.voice_preview.preview_rev;
      assert.equal((await via('mara', 'voice_preview', { op: 'set_previews', channel: lounge, enabled: false })).body.ok, true);
      const after = await via('jamie', 'presence', { channel: lounge });
      assert.ok(after.body.result.voice_preview.preview_rev > before);
      assert.deepEqual(after.body.result.voice_preview.stills, []);
      assert.deepEqual((await via('jamie', 'voice_preview', { op: 'stills', channel: lounge })).body.result.stills, []);
      assert.equal((await via('mara', 'voice_preview', { op: 'put_still', channel: lounge, track: own.track, generation: own.generation, jpeg: jpeg(320, 180) })).body.error, 'forbidden');
      assert.equal((await via('mara', 'voice_preview', { op: 'set_previews', channel: lounge, enabled: true })).body.ok, true);
    });
    await t.test('a non-member of a private room is refused exactly as the host refuses presence', async () => {
      const host = await direct('mara', 'presence', { channel: mods });
      assert.equal(host.body.ok, false);
      for (const command of [{ channel: mods }, { op: 'stills', channel: mods }, { op: 'set_previews', channel: mods, enabled: true },
        { op: 'set_muted', channel: mods, muted: true, occupancy: 1, client_id: 'x' }, { op: 'put_still', channel: mods, track: 1, generation: 1, jpeg: jpeg(320, 180) }]) {
        const r = await via('mara', command.op ? 'voice_preview' : 'presence', command);
        assert.deepEqual([r.status, r.body], [host.status, host.body], command.op ?? 'presence');
      }
    });
    await t.test('no session: the host’s own refusal', async () => {
      const host = await direct('not-a-session', 'presence', { channel: lounge });
      assert.equal(host.body.ok, false);
      const r = await via('not-a-session', 'voice_preview', { op: 'stills', channel: lounge });
      assert.deepEqual([r.status, r.body], [host.status, host.body]);
    });
    await t.test('wrong pin: 409 server_identity_changed, as the host answers', async () => {
      const pin = { 'X-Noise-Server-Pin': 'f'.repeat(64) };
      const host = await direct('jamie', 'presence', { channel: lounge }, pin);
      assert.equal(host.status, 409);
      for (const [area, command] of [['presence', { channel: lounge }], ['voice_preview', { op: 'stills', channel: lounge }], ['events', { op: 'wait', since: 1, timeout_ms: 0, preview_since: 0 }]]) {
        const r = await via('jamie', area, command, pin);
        assert.deepEqual([r.status, r.body?.error], [409, 'server_identity_changed'], area);
      }
    });
    await t.test('events: the host’s seq passes unchanged; preview_seq is separate and preview_since never reaches the host', async () => {
      const host = (await direct('jamie', 'events', { op: 'wait', since: 0, timeout_ms: 0 })).body.result.seq;
      const r = await via('jamie', 'events', { op: 'wait', since: 0, timeout_ms: 0 });
      assert.ok(r.body.ok && r.body.result.seq >= host && r.body.result.seq < host + 1000, JSON.stringify([host, r.body.result.seq]));
      assert.ok(Number.isSafeInteger(r.body.result.preview_seq));
      // The host refuses unknown fields: an accepted wait proves the strip.
      const w = await via('jamie', 'events', { op: 'wait', since: r.body.result.seq, timeout_ms: 0, preview_since: r.body.result.preview_seq });
      assert.equal(w.body.ok, true, JSON.stringify(w.body));
    });
    await t.test('a stale occupancy cannot write mute state', async () => {
      const m = (await via('jamie', 'presence', { channel: lounge })).body.result.voice_preview.members.find((x) => x.member_id === mara);
      const r = await via('mara', 'voice_preview', { op: 'set_muted', channel: lounge, muted: true, occupancy: m.occupancy + 1000, client_id: 'old-tab' });
      assert.equal(r.body.error, 'forbidden');
    });
    if (real) await t.test('history: durable system rows written by the host itself', async () => {
      const rows = async () => (await direct('jamie', 'history', { op: 'sync', channel_id: lounge, after_seq: 0 })).body.result.messages;
      let messages = [];
      for (let i = 0; i < 50; i++) {
        messages = await rows();
        if (messages.some((m) => m.kind === 'live' && m.event?.member_id === mara)) break;
        await sleep(200);
      }
      const live = messages.find((m) => m.kind === 'live' && m.event?.member_id === mara);
      assert.ok(live && live.event.room_id === lounge && live.event.track === own.track && live.event.generation === own.generation, 'Mara’s went-live row in the Lounge');
      // Since rc.8 the host writes streams only: no join or leave rows.
      assert.deepEqual(messages.filter((m) => m.kind === 'voice_join' || m.kind === 'voice_leave'), [], 'no join or leave rows');
      assert.equal(live.author_id ?? null, null, 'the system author');
      // A member's message never becomes an activity row.
      const sent = await via('mara', 'history', { op: 'send_message', channel_id: lounge, client_message_id: 'not-a-row', body: live.body, upload_ids: [] });
      assert.equal(sent.body.ok, true);
      assert.equal(sent.body.result.message.kind ?? null, null);
      // The proxy passes the host's rows through unchanged.
      const proxied = (await via('jamie', 'history', { op: 'sync', channel_id: lounge, after_seq: 0 })).body.result.messages;
      assert.deepEqual(proxied.find((m) => m.message_id === live.message_id), live);
    });
    if (!real) await t.test('history: durable system rows, decoded through the proxy; the host stores them as messages', async () => {
      const rows = async (fn) => (await fn('jamie', 'history', { op: 'sync', channel_id: lounge, after_seq: 0 })).body.result.messages;
      const proxied = await rows(via);
      const seed = proxied.find((m) => m.kind === 'stream_end' && m.event?.member_id === theo);
      assert.ok(seed, JSON.stringify(proxied.map((m) => [m.kind, m.body])));
      assert.equal(seed.event.duration_ms, 72 * 60000);
      assert.equal(seed.event.duration_ms, seed.event.ended_at_ms - seed.event.started_at_ms);
      const live = proxied.find((m) => m.kind === 'live' && m.event?.member_id === mara);
      assert.ok(live && live.event.room_id === lounge && live.event.track === own.track && live.event.generation === own.generation, 'Mara’s went-live row in the Lounge');
      // The same rows are plain durable messages in the host (no side table).
      const stored = await rows(direct);
      assert.ok(stored.some((m) => m.message_id === seed.message_id && m.body.startsWith('was live⁣')));
      // Nobody forges a row through the proxy.
      const forged = await via('mara', 'history', { op: 'send_message', channel_id: lounge, client_message_id: 'forge', body: seed.body + '⁣', upload_ids: [] });
      assert.equal(forged.body.error, 'invalid_request');
    });
    await t.test('viewers: Stop watching while still in the call drops the count', { timeout: 120_000 }, async () => {
      const { launchBrowser } = await import('./browser/cdp.mjs');
      const viewers = async () => (await via('jamie', 'presence', { channel: lounge })).body.result.tracks.find((x) => x.track === own.track && x.generation === own.generation)?.viewers;
      const waitFor = async (what, fn, ms = 30_000) => {
        const end = Date.now() + ms;
        for (;;) { const v = await fn(); if (v) return v; if (Date.now() > end) throw Error('timed out: ' + what); await sleep(250); }
      };
      const base = await viewers();
      const b = await launchBrowser({ label: 'conf', disableGpu: true, profileRoot: h.profiles });
      try {
        const js = async (expr) => (await b.evaluate(expr));
        await b.navigate(h.signInUrl());
        const btn = `document.querySelector('#voice-room-${lounge} .voice-channel')`;
        await waitFor('room button', () => js(`!!${btn} && !${btn}.disabled`));
        await js(`${btn}.click()`);
        await waitFor('join prompt', () => js(`!!document.querySelector('.join-prompt')`));
        await js(`(document.querySelector('.join-prompt [data-action=confirm-voice]') || (document.querySelector('.join-options > :nth-child(1)')?.click(), document.querySelector('.join-actions button:last-child')))?.click()`);
        await waitFor('voice connected', () => js(`!!document.querySelector('#voice-dock')?.textContent.includes('Voice connected')`));
        await js(`document.querySelector('.voice-participant[data-member-id="${mara}"] .tile-watch').click()`);
        await waitFor('the picture', () => js(`document.querySelector('.media-tile video')?.videoWidth > 0`));
        await waitFor('counted', async () => (await viewers()) === base + 1);
        await js(`document.querySelector('[data-stream-action=stop]').click()`);
        await waitFor('uncounted', async () => (await viewers()) === base, 15_000);
        const vp = (await via('jamie', 'presence', { channel: lounge })).body.result;
        assert.ok(vp.voice_members.includes(h.members.jamie.member_id), 'Jamie is still in the call');
        await js(`document.querySelector('.dock-leave')?.click()`);
      } finally { await b.close(); }
    });
  } finally { await h.close(); }
});
}
