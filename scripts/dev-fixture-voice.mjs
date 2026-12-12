// Room preview fixture, Host contract v3 (docs/ux-hillclimb/IMPLEMENTATION.md,
// WP7). A loopback stand-in for the host features WP7 needs, layered over the
// real host by the dev-ui proxy. Every reply is built from the real host's
// answer to the same browser session: room access, sessions, pins and
// membership are the host's own checks, made on each request.
//
// What the fixture adds, and how it maps to the contract:
//   presence           + voice_preview {version, preview_rev, members[{member_id,
//                        occupancy, muted?, speaking?}], stills[{track,
//                        generation}], allow_stills}; video tracks gain
//                        `viewers` (live receive peers, once per member) and
//                        the seeded title "Starfall" (a WP8 stand-in).
//   voice_preview      set_previews, set_muted (the occupancy's own client),
//                        put_still (the publisher's upload, one per 10 s),
//                        stills (+ preview_rev).
//   events wait        the host's `seq` unchanged, plus `preview_seq` for the
//                        fixture's own ordered log (`preview_since` in).
//   history            durable system rows in the room's chat: voice_join and
//                        voice_leave per occupancy, live and stream_end per
//                        publication, kind and detail in the message itself.
// Every preview op is answered only after the host's own presence answer for
// the same session and room: the join permission (`require_channel(..,
// "voice")`), the session and the pin are the host's checks.
import { createHash, createHmac, randomBytes, timingSafeEqual } from 'node:crypto';
import dgram from 'node:dgram';
import fs from 'node:fs';
import path from 'node:path';
import { STILL, validStill } from '../src/browser/voice-preview.mjs';

const LOG_KEEP = 1024;
// One accepted still per publication per 10 s (contract v3, C4).
export const STILL_UPLOAD_MS = 10_000;
// A replied object the proxy sends with this HTTP status (429 rate_limited).
export const fixtureStatus = new WeakMap();
// The separator between a system row's text and its signed payload.
const MARK = '⁣';

const err = (error) => ({ ok: false, error });
const pubKey = (channel, t) => channel + '/' + t.member_id + '/' + t.track + '/' + t.generation;
const roots = (presence) => (presence.tracks || []).filter((t) => t.kind === 'video' && t.rendition_of == null);
// The publication a watched track belongs to: a rendition counts for its source.
const rootOf = (presence, track) => {
  const t = (presence.tracks || []).find((x) => x.kind === 'video' && x.track === track.track && x.generation === track.generation) ??
    (presence.tracks || []).find((x) => x.kind === 'video' && x.track === track.track);
  if (!t) return null;
  return t.rendition_of == null ? t : roots(presence).find((r) => r.track === t.rendition_of && r.member_id === t.member_id) ?? null;
};

// ---------- System rows: durable, signed, idempotent ----------
const ROW_TEXT = { voice_join: 'joined', voice_leave: 'left', live: 'went live', stream_end: 'was live' };
// The stand-in for the host's system author: the workspace owner's account.
// The subject of the row is event.member_id.
const SYSTEM = 'jamie';
function rowKey(h) {
  if (h.voiceKey) return h.voiceKey;
  const file = h.tmp ? path.join(h.tmp, 'voice-fixture.key') : null;
  let key = null;
  try { if (file) key = fs.readFileSync(file); } catch {}
  if (!key || key.length !== 32) {
    key = randomBytes(32);
    try { if (file) fs.writeFileSync(file, key); } catch {}
  }
  return (h.voiceKey = key);
}
const sign = (h, payload) => createHmac('sha256', rowKey(h)).update(payload).digest('base64url');
export function encodeRow(h, kind, event) {
  const payload = Buffer.from(JSON.stringify({ kind, event })).toString('base64url');
  return ROW_TEXT[kind] + MARK + payload + MARK + sign(h, payload);
}
// The row as the client reads it, or null for an ordinary message (wrong
// author, no mark, a bad signature, an edited body).
export function decodeRow(h, msg) {
  if (typeof msg?.body !== 'string' || !msg.body.includes(MARK) || msg.author_id !== h.members?.[SYSTEM]?.member_id) return null;
  const [text, payload, tag, ...rest] = msg.body.split(MARK);
  if (rest.length || !payload || !tag) return null;
  const want = Buffer.from(sign(h, payload)), got = Buffer.from(tag);
  if (want.length !== got.length || !timingSafeEqual(want, got)) return null;
  try {
    const { kind, event } = JSON.parse(Buffer.from(payload, 'base64url').toString());
    if (ROW_TEXT[kind] !== text || !Number.isSafeInteger(event?.member_id)) return null;
    return { ...msg, body: text, kind, event, system: true };
  } catch { return null; }
}
// Idempotency key (room, member, occupancy, kind). For live and stream_end
// the occupancy is the publication (track/generation).
export const rowId = (channel, member, occupancy, kind) =>
  'voice-' + createHash('sha256').update([channel, member, occupancy, kind].join('/')).digest('hex').slice(0, 40);
async function writeRow(h, channel, member, occupancy, kind, event) {
  await h.api(SYSTEM, 'history', { op: 'send_message', channel_id: channel, client_message_id: rowId(channel, member, occupancy, kind),
    body: encodeRow(h, kind, { member_id: member, ...event }), upload_ids: [] });
}

// ---------- Watch relay: a live receive peer, observed ----------
// The host's answer names one ICE-lite host candidate. For a watch peer the
// fixture puts a loopback UDP relay in front of it: the peer is live from its
// first packet and closed once it has sent nothing for `idleMs` (a receiver
// sends RTCP feedback and consent checks all the time), or never started.
export function watchRelay({ idleMs = 3000, firstMs = 20000 } = {}) {
  const relays = new Set();
  const wrap = async (sdp, on) => {
    const m = /a=candidate:\S+ \d+ \S+ \d+ (\S+) (\d+) typ host/.exec(sdp || '');
    if (!m) return null;
    const ip = m[1], port = Number(m[2]);
    const down = dgram.createSocket(ip.includes(':') ? 'udp6' : 'udp4');
    try { await new Promise((resolve, reject) => { down.once('error', reject); down.bind(0, ip, resolve); }); }
    catch { try { down.close(); } catch {} return null; }
    const ups = new Map();
    let last = 0, live = false, done = false;
    const started = Date.now();
    const r = {
      finish() {
        if (done) return;
        done = true;
        clearInterval(timer);
        relays.delete(r);
        try { down.close(); } catch {}
        for (const up of ups.values()) try { up.close(); } catch {}
        on.closed();
      },
    };
    down.on('message', (msg, from) => {
      if (done) return;
      last = Date.now();
      if (!live) { live = true; on.alive(); }
      const k = from.address + ':' + from.port;
      let up = ups.get(k);
      if (!up) {
        up = dgram.createSocket(down.type);
        up.on('error', () => {});
        up.on('message', (back) => { if (!done) down.send(back, from.port, from.address); });
        up.bind(0, ip);
        ups.set(k, up);
      }
      up.send(msg, port, ip);
    });
    down.on('error', () => r.finish());
    const timer = setInterval(() => {
      const t = Date.now();
      if (live ? t - last > idleMs : t - started > firstMs) r.finish();
    }, 250);
    timer.unref?.();
    relays.add(r);
    return sdp.replaceAll(' ' + ip + ' ' + port + ' typ host', ' ' + ip + ' ' + down.address().port + ' typ host');
  };
  return { wrap, close: () => { for (const r of [...relays]) r.finish(); } };
}

export function voicePreviewFixture(h, { now = () => Date.now(), relay = null } = {}) {
  const consent = new Map();      // channel/member → bool (default: Mara in Lounge)
  const stills = new Map();       // pubKey → {track, generation, jpeg, captured_at}
  const uploads = new Map();      // pubKey → time of the last accepted upload
  const occupancy = new Map();    // channel/member → {id, clientId, startedAt, muted?, fallback?}
  const ended = new Map();        // channel/member → when the last occupancy ended
  const pubs = new Map();         // pubKey → {channel, member, track, generation, startedAt}
  const publishing = new Map();   // channel/member → when a video publish offer was accepted
  const viewers = new Map();      // pubKey → Map(member → Set(peer))
  const sessions = new Map();     // session → member_id (whoami, per session)
  const revs = new Map();         // channel → preview_rev
  const shapes = new Map();       // channel → {shape, at} of the newest presence snapshot
  const log = [];                 // [{fseq, channel}] fixture invalidations
  const waiters = new Set();
  // Ids that never repeat, also across a restart: counters seeded from the
  // wall clock in microseconds.
  let fseq = 0, armed = false, peers = 0, scenery = h.voiceScene ?? null;
  let occSeq = Math.floor(now() * 1000), revSeq = Math.floor(now() * 1000);

  const key = (channel, member) => channel + '/' + member;
  const permitted = (channel, member) => consent.get(key(channel, member)) ??
    (channel === h.channels?.lounge && member === h.members?.mara?.member_id);
  const rev = (channel) => { if (!revs.has(channel)) revs.set(channel, ++revSeq); return revs.get(channel); };
  const bump = (channel) => revs.set(channel, ++revSeq);
  const invalidate = (channel) => {
    bump(channel);
    log.push({ fseq: ++fseq, channel });
    if (log.length > LOG_KEEP) log.splice(0, log.length - LOG_KEEP);
    for (const wake of [...waiters]) wake();
  };
  const history = (channel, member, occ, kind, event) => {
    if (!armed || !h.api) return;
    writeRow(h, channel, member, occ, kind, event).catch(() => { /* No row: the owner cannot post (the room is gone). */ });
  };

  // Occupancy (C2): allocated when a join is observed, owned by the client
  // that joined, ended by its leave or by absence from the host's leases.
  const startOccupancy = (channel, member, clientId, fallback = false) => {
    const id = ++occSeq;
    occupancy.set(key(channel, member), { id, clientId, startedAt: now(), ...(fallback ? { fallback: true } : {}) });
    invalidate(channel);
    history(channel, member, id, 'voice_join', { occupancy: id });
  };
  const endOccupancy = (channel, member) => {
    const occ = occupancy.get(key(channel, member));
    if (!occ) return;
    occupancy.delete(key(channel, member));
    ended.set(key(channel, member), now());
    invalidate(channel);
    history(channel, member, occ.id, 'voice_leave', { occupancy: occ.id });
  };

  const viewerCount = (k) => [...(viewers.get(k)?.values() ?? [])].filter((set) => set.size).length;
  const sweep = () => {
    const t = now();
    // C4: an expired still's bytes are gone; a later upload is a new still.
    for (const [k, s] of stills) if (t - s.captured_at >= STILL.lifeMs) { stills.delete(k); invalidate(Number(k.split('/')[0])); }
  };

  // Every presence answer is a committed snapshot; `askedAt` is when it was
  // asked, so a reply that left the host before a join or leave was observed
  // does not undo it.
  const reconcile = (channel, presence, askedAt = now()) => {
    sweep();
    // preview_rev covers the whole answer: any change to what the host's
    // presence says (the publisher's own bandwidth allocation aside) bumps it.
    // A snapshot asked before the last one recorded is older: no bump. (The
    // fixture reads the host's snapshot and its own state separately; the
    // host stamps the rev in the same snapshot.)
    const shape = JSON.stringify({ ...presence, tracks: (presence.tracks || []).map(({ allocation, ...t }) => t) });
    const seen = shapes.get(channel);
    if (!seen || (askedAt >= seen.at && seen.shape !== shape)) { shapes.set(channel, { shape, at: askedAt }); bump(channel); }
    const voice = new Set(presence.voice_members || []);
    for (const member of voice) {
      const k = key(channel, member);
      if (occupancy.has(k) || (ended.get(k) ?? -Infinity) >= askedAt) continue;
      // A member in the room whose join was not observed (in the room before
      // the fixture started): an id without an owning client yet.
      startOccupancy(channel, member, null, true);
    }
    for (const [k, occ] of occupancy) {
      const [ch, member] = k.split('/').map(Number);
      if (ch === channel && !voice.has(member) && occ.startedAt < askedAt) endOccupancy(ch, member);
    }
    const live = new Set(roots(presence).map((t) => pubKey(channel, t)));
    for (const t of roots(presence)) {
      const k = pubKey(channel, t);
      if (pubs.has(k)) continue;
      const offered = publishing.get(key(channel, t.member_id));
      const startedAt = offered != null && askedAt - offered < 30_000 ? offered : askedAt;
      publishing.delete(key(channel, t.member_id));
      pubs.set(k, { channel, member: t.member_id, track: t.track, generation: t.generation, startedAt });
      history(channel, t.member_id, t.track + ':' + t.generation, 'live',
        { room_id: channel, track: t.track, generation: t.generation, ...(t.member_id === h.members?.mara?.member_id ? { title: 'Starfall' } : {}) });
    }
    for (const [k, pub] of pubs) {
      if (pub.channel !== channel || live.has(k) || askedAt < pub.startedAt) continue;
      pubs.delete(k);
      stills.delete(k);
      uploads.delete(k);
      viewers.delete(k);
      invalidate(channel);
      const endedAt = askedAt;
      history(channel, pub.member, pub.track + ':' + pub.generation, 'stream_end',
        { track: pub.track, generation: pub.generation, started_at_ms: pub.startedAt, ended_at_ms: endedAt, duration_ms: endedAt - pub.startedAt });
    }
    // A member with no media peer at all watches nothing.
    const present = new Set(presence.members || []);
    for (const [k, byMember] of viewers) if (k.startsWith(channel + '/')) for (const m of byMember.keys()) if (!present.has(m)) { byMember.delete(m); invalidate(channel); }
  };

  const whoami = async (session, request) => {
    if (sessions.has(session)) return { ok: true, result: { member_id: sessions.get(session) } };
    const who = await request('account', { op: 'whoami' });
    if (who.ok) sessions.set(session, who.result.member_id);
    return who;
  };

  // Harness scenes (dev only): drawn speaking and mute states for the bots,
  // which cannot speak. They override the bots' own reports.
  const scene = (member) => {
    const m = h.members || {};
    const s = h.voiceScene === 'join' ? { speaking: [m.mara], muted: [m.jules] }
      : h.voiceScene === 'grid' ? { speaking: [m.theo], muted: [m.jules] } : null;
    if (!s) return null;
    return { speaking: s.speaking.some((x) => x?.member_id === member), muted: s.muted.some((x) => x?.member_id === member) };
  };

  const liveStills = (channel, presence) => roots(presence).filter((p) => permitted(channel, p.member_id)).slice(0, 4)
    .map((p) => stills.get(pubKey(channel, p))).filter(Boolean);

  const previewFor = (channel, presence, me) => {
    const members = (presence.voice_members || []).slice(0, 128).map((member_id) => {
      const occ = occupancy.get(key(channel, member_id));
      const entry = { member_id, occupancy: occ?.id ?? null };
      const drawn = scene(member_id);
      // Unknown is omitted per field: a client that has not reported its
      // microphone has no `muted`; no audio level, no `speaking`.
      const muted = drawn ? drawn.muted : occ?.muted;
      if (typeof muted === 'boolean') entry.muted = muted;
      if (drawn) entry.speaking = drawn.speaking && !muted;
      return entry;
    });
    const refs = liveStills(channel, presence).map(({ track, generation }) => ({ track, generation }));
    return { version: 1, preview_rev: rev(channel), members, stills: refs, allow_stills: permitted(channel, me) };
  };

  // C5: a watch the host accepted becomes a viewer once its receive peer is
  // live, and stops counting when that peer closes; a member counts once.
  const watch = async (channel, member, session, k, answer) => {
    const peer = {id:++peers, session};
    const add = () => {
      if (!pubs.has(k)) return;
      if (!viewers.has(k)) viewers.set(k, new Map());
      const byMember = viewers.get(k);
      const before = viewerCount(k);
      if (!byMember.has(member)) byMember.set(member, new Set());
      byMember.get(member).add(peer);
      if (h.streaming || viewerCount(k) !== before) invalidate(channel);
    };
    const remove = () => {
      const byMember = viewers.get(k);
      if (!byMember?.get(member)?.delete(peer)) return;
      if (!byMember.get(member).size) { byMember.delete(member); invalidate(channel); }
      else if (h.streaming) invalidate(channel);
    };
    const sdp = relay ? await relay.wrap(answer.sdp, { alive: add, closed: remove }) : null;
    if (sdp) answer.sdp = sdp;
    // Without a relay the peer is not observed: it counts from the accepted
    // offer until the member has no media peer at all.
    else add();
  };

  // A harness scene change is a preview change in every room: a new rev,
  // and readers are told (dev only; the bots cannot speak).
  const sceneChanged = () => {
    if ((h.voiceScene ?? null) === scenery) return;
    scenery = h.voiceScene ?? null;
    for (const channel of new Set(Object.values(h.channels || {}))) invalidate(channel);
  };

  async function handle(body, request) {
    const { area, command } = body.request || {};
    if (!command || typeof command !== 'object') return null;
    sweep();
    sceneChanged();

    if (area === 'events' && command.op === 'wait') return events(body, command, request);

    if (area === 'account' && command.op === 'online_members') {
      const reply = await request(area, command);
      if (reply.ok && !reply.result?.superseded && typeof command.client_id === 'string') {
        const who = await whoami(body.session, request);
        if (who.ok) {
          const me = who.result.member_id;
          const room = Number.isSafeInteger(command.voice_channel) ? command.voice_channel : null;
          // This client left or moved: its occupancy ends.
          for (const [k, occ] of [...occupancy]) {
            const [ch, member] = k.split('/').map(Number);
            if (member === me && ch !== room && occ.clientId === command.client_id) endOccupancy(ch, member);
          }
          // A join (or another client of the member joining): a new id.
          const occ = room != null && occupancy.get(key(room, me));
          if (room != null && occ?.clientId !== command.client_id) {
            if (occ) endOccupancy(room, me);
            startOccupancy(room, me, command.client_id);
            occupancy.get(key(room,me)).session = body.session;
          }
        }
      }
      return reply;
    }

    if (area === 'rtc') {
      const reply = await request(area, command);
      if (!reply.ok || !Number.isSafeInteger(command.channel)) return reply;
      const tracks = Array.isArray(command.tracks) ? command.tracks : [];
      const who = await whoami(body.session, request);
      if (!who.ok) return reply;
      if (tracks.some((t) => t?.direction === 'publish' && t.kind === 'video')) publishing.set(key(command.channel, who.result.member_id), now());
      const watched = tracks.filter((t) => t?.direction === 'watch' && t.kind === 'video');
      if (watched.length) {
        const askedAt = now();
        const presence = await request('presence', { channel: command.channel });
        if (presence.ok) reconcile(command.channel, presence.result, askedAt);
        const ks = new Set(presence.ok ? watched.map((t) => rootOf(presence.result, t)).filter(Boolean).map((root) => pubKey(command.channel, root)) : []);
        for (const k of ks) await watch(command.channel, who.result.member_id, body.session, k, reply.result);
      }
      return reply;
    }

    if (area === 'history') {
      // Nobody else writes a system row: the mark is refused in any body.
      if ((command.op === 'send_message' || command.op === 'edit_message') && typeof command.body === 'string' && command.body.includes(MARK)) return err('invalid_request');
      if (command.op !== 'send_message' && command.op !== 'edit_message' && command.op !== 'sync') return null;
      const reply = await request(area, command);
      if (reply.ok && Array.isArray(reply.result?.messages))
        reply.result.messages = reply.result.messages.map((m) => decodeRow(h, m) ?? m);
      return reply;
    }

    if (area !== 'presence' && area !== 'voice_preview') return null;
    if (!Number.isSafeInteger(command.channel)) return err('invalid_request');
    const channel = command.channel;
    // The real host's answer for this session: the join permission, session and pin.
    const askedAt = now();
    const presence = await request('presence', { channel });
    if (!presence.ok) return presence;
    const who = await whoami(body.session, request);
    if (!who.ok) return who;
    const me = who.result.member_id;
    reconcile(channel, presence.result, askedAt);

    if (area === 'presence') {
      const tracks = presence.result.tracks.map((t) => {
        if (t.kind !== 'video' || t.rendition_of != null) return t;
        return { ...t, ...(t.member_id === h.members?.mara?.member_id ? { title: 'Starfall' } : {}), viewers: viewerCount(pubKey(channel, t)) };
      });
      return { ok: true, result: { ...presence.result, tracks, voice_preview: previewFor(channel, presence.result, me) } };
    }

    if (command.op === 'set_previews') {
      if (typeof command.enabled !== 'boolean') return err('invalid_request');
      const was = permitted(channel, me);
      consent.set(key(channel, me), command.enabled);
      if (!command.enabled) for (const [k] of stills) if (k.startsWith(channel + '/' + me + '/')) stills.delete(k);
      if (was !== command.enabled) invalidate(channel);
      return { ok: true, result: {} };
    }

    if (command.op === 'set_muted') {
      if (typeof command.muted !== 'boolean' || !Number.isSafeInteger(command.occupancy) || typeof command.client_id !== 'string') return err('invalid_request');
      const occ = occupancy.get(key(channel, me));
      // Only the client that joined writes; a write from an earlier
      // occupancy (an old tab, before a leave and rejoin) is refused. An
      // occupancy whose join was not observed is claimed by its first writer.
      if (!occ || occ.id !== command.occupancy || (occ.clientId != null && occ.clientId !== command.client_id)) return err('forbidden');
      if (occ.session && occ.session!==body.session) return err('forbidden');
      occ.clientId ??= command.client_id;
      occ.session ??= body.session;
      if (occ.muted !== command.muted) invalidate(channel);
      occ.muted = command.muted;
      return { ok: true, result: {} };
    }

    if (command.op === 'put_still') {
      const own = roots(presence.result).find((t) => t.member_id === me && t.track === command.track && t.generation === command.generation);
      if (!own || !permitted(channel, me)) return err('forbidden');
      if (!validStill(command.jpeg)) return err('invalid_request');
      const k = pubKey(channel, own), t = now();
      const last = uploads.get(k);
      if (last != null && t - last < STILL_UPLOAD_MS) {
        const limited = { ok: false, error: 'rate_limited', retry_after_ms: STILL_UPLOAD_MS - (t - last) };
        fixtureStatus.set(limited, 429);
        return limited;
      }
      uploads.set(k, t);
      const fresh = !stills.has(k);
      // One frame per publication; the host stamps the time itself.
      stills.set(k, { track: own.track, generation: own.generation, jpeg: command.jpeg, captured_at: t });
      if (fresh) invalidate(channel);
      return { ok: true, result: {} };
    }

    if (command.op === 'stills') {
      const out = liveStills(channel, presence.result)
        .map(({ track, generation, captured_at, jpeg }) => ({ track, generation, captured_at, jpeg }));
      return { ok: true, result: { preview_rev: rev(channel), stills: out } };
    }
    return err('invalid_request');
  }

  // C3: the host's cursor goes to the host unchanged; the fixture's own log
  // has its own cursor. Each replays an ordered prefix of its own stream for
  // the same cursor. A wake by the fixture still waits for the host's own
  // answer (session, pin, status) before replying.
  async function events(body, command, request) {
    const { preview_since, ...hostCommand } = command;
    const fSince = Number.isSafeInteger(preview_since) && preview_since >= 0 && preview_since <= fseq ? preview_since : null;
    let reply;
    if (fSince == null || hostCommand.timeout_ms === 0) reply = await request('events', hostCommand);
    // Preview events are waiting: the host's own, without waiting.
    else if (fseq > fSince) reply = await request('events', { ...hostCommand, timeout_ms: 0 });
    else {
      let wake;
      const woken = new Promise((resolve) => { wake = resolve; waiters.add(wake); });
      const ctrl = new AbortController();
      const poll = request('events', hostCommand, { signal: ctrl.signal }).catch((e) => (ctrl.signal.aborted ? null : Promise.reject(e)));
      reply = await Promise.race([poll, woken.then(() => null)]);
      waiters.delete(wake);
      if (!reply) {
        ctrl.abort();
        reply = await request('events', { ...hostCommand, timeout_ms: 0 });
      }
    }
    if (!reply.ok) return reply;
    const top = fseq;
    const out = [...(reply.result.events || [])];
    // The host's access changes reach every room's preview_rev.
    if (out.some((e) => e?.kind === 'channels' || e?.kind === 'members')) for (const channel of revs.keys()) bump(channel);
    if (fSince != null) {
      const pending = log.filter((e) => e.fseq > fSince && e.fseq <= top);
      // An old cursor whose invalidations were trimmed: refresh everything.
      if (fSince < top && (!log.length || log[0].fseq > fSince + 1)) out.push({ kind: 'channels' });
      for (const channel of new Set(pending.map((e) => e.channel))) {
        if (out.some((e) => e?.kind === 'presence' && e.channel_id === channel)) continue;
        // Only readers of the room are told; a reader who lost access gets
        // the host's own `channels` event and purges on its refresh.
        const allowed = await request('presence', { channel });
        if (allowed.ok) out.push({ kind: 'presence', channel_id: channel, preview: true });
      }
    }
    return { ok: true, result: { ...reply.result, preview_seq: top, events: out } };
  }

  // After setup: the rooms as they are now are the baseline, without rows;
  // the publications live then get their went-live row.
  handle.arm = async () => {
    for (const channel of Object.values(h.channels || {})) {
      try { reconcile(channel, await h.api(SYSTEM, 'presence', { channel })); } catch {}
    }
    armed = true;
    for (const pub of pubs.values())
      history(pub.channel, pub.member, pub.track + ':' + pub.generation, 'live',
        { room_id: pub.channel, track: pub.track, generation: pub.generation, ...(pub.member === h.members?.mara?.member_id ? { title: 'Starfall' } : {}) });
    // Stills expire on time even when nobody asks.
    const timer = setInterval(sweep, 1000);
    timer.unref?.();
  };
  // Dev harness: a scene change is a preview change.
  handle.invalidate = invalidate;
  handle.whoami = whoami;
  handle.state = { consent, stills, occupancy, pubs, viewers, log, revs, cursor: () => fseq };
  return handle;
}

// The one seeded history row: an earlier stream, as drawn, written as the
// system rows are. Every other room activity row comes from a real
// transition after arm().
export async function seedVoiceHistory(h, api) {
  const ended = Date.now() - 3 * 3600_000, started = ended - 72 * 60000;
  const theo = h.members.theo.member_id;
  await api(SYSTEM, 'history', { op: 'send_message', channel_id: h.channels.lounge, client_message_id: rowId(h.channels.lounge, theo, 'seed', 'stream_end'),
    body: encodeRow(h, 'stream_end', { member_id: theo, started_at_ms: started, ended_at_ms: ended, duration_ms: ended - started }), upload_ids: [] });
}
