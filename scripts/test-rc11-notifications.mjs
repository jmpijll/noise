// rc.11: cue styles, the first join after you connect, invite and stream
// activity wiring. Run: node --test scripts/test-rc11-notifications.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { cueTones, cueStyles, cueStyleOf, cueGroups, playChime } from '../src/browser/extras.mjs';
import { RoomMedia } from '../src/browser/room-media.mjs';
import { arrival, isActivityRow, isUnreadRow } from '../src/browser/chat.mjs';

const kinds = Object.values(cueGroups).flatMap((g) => Object.keys(g));
const length = (tones) => Math.max(...tones.map((n) => n.t + n.d));
const source = (file) => readFileSync(new URL('../src/browser/' + file, import.meta.url), 'utf8');

test('Clear is the default style and an unknown one falls back to it', () => {
  assert.deepEqual(Object.keys(cueStyles), ['clear', 'bell', 'classic']);
  assert.equal(cueStyleOf({}), 'clear');
  assert.equal(cueStyleOf({ cueStyle: 'bell' }), 'bell');
  assert.equal(cueStyleOf({ cueStyle: 'loud' }), 'clear');
  assert.equal(cueStyleOf(null), 'clear');
});

test('Classic keeps the earlier tones; Clear and Bell are longer and louder with the same melody', () => {
  for (const kind of kinds) {
    const classic = cueTones(kind, 'classic');
    assert.ok(classic?.length, kind);
    assert.ok(classic.every((n) => !n.partials && !n.type), kind);
    for (const style of ['clear', 'bell']) {
      const tones = cueTones(kind, style);
      if (kind === 'press' || kind === 'release') {
        // Push to talk edges stay short in every style.
        assert.ok(length(tones) < .1, kind + ' ' + style);
        continue;
      }
      if (kind !== 'invite') assert.deepEqual(tones.map((n) => n.f), classic.map((n) => n.f), kind + ' melody ' + style);
      assert.ok(length(tones) >= length(classic) * 1.6, kind + ' longer in ' + style);
      assert.ok(Math.max(...tones.map((n) => n.g)) > Math.max(...classic.map((n) => n.g)), kind + ' louder in ' + style);
      assert.ok(tones.every((n) => n.g <= .11), kind + ' capped in ' + style);
    }
  }
  assert.equal(cueTones('nothing', 'clear'), null);
});

test('a voice invite rings its phrase twice in the longer styles', () => {
  for (const style of ['clear', 'bell']) {
    const ring = cueTones('invite', style);
    assert.equal(ring.length, 6);
    assert.deepEqual(ring.slice(0, 3).map((n) => n.f), ring.slice(3).map((n) => n.f));
    assert.ok(length(ring) > 1, style);
  }
});

// playChime keeps one context: one recorder for the whole file.
const heard = { scheduled: [], valued: [], gains: [] };
globalThis.AudioContext = class {
  constructor() { this.state = 'running'; this.currentTime = 0; this.destination = {}; }
  createGain() { return { gain: { setValueAtTime() {}, linearRampToValueAtTime(g) { heard.gains.push(g); }, exponentialRampToValueAtTime() {} }, connect: (n) => n }; }
  createOscillator() {
    const frequency = { setValueAtTime(f) { heard.scheduled.push(f); } };
    Object.defineProperty(frequency, 'value', { set(f) { heard.valued.push(f); } });
    return { frequency, connect: (g) => g, start() {}, stop() {} };
  }
};
const clear = () => { for (const list of Object.values(heard)) list.length = 0; };

test('overtones are values, notes are scheduled, every voice follows the volume', async () => {
  clear();
  await playChime('memberJoin', true, '', 100, 'clear');
  assert.deepEqual(heard.scheduled, [440, 659.25]);
  assert.deepEqual(heard.valued, [880, 1318.5]);
  const full = heard.gains.splice(0);
  await playChime('memberJoin', true, '', 50, 'clear');
  assert.deepEqual(heard.gains.splice(0), full.map((g) => g / 2));
  clear();
  await playChime('memberJoin', true, '', 100, 'classic');
  assert.deepEqual([heard.scheduled, heard.valued], [[440, 659.25], []]);
});

test('the cue plays in the chosen style', async () => {
  clear();
  RoomMedia.prototype.cue.call({ preferences: { cueStyle: 'bell' } }, 'memberJoin');
  await new Promise((r) => setTimeout(r));
  // Bell: two notes, each with two inharmonic overtones.
  assert.deepEqual(heard.scheduled, [440, 659.25]);
  assert.deepEqual(heard.valued, [440 * 2.76, 440 * 5.4, 659.25 * 2.76, 659.25 * 5.4]);
});

test('the first person to join after you connect is heard', () => {
  const events = [];
  const call = { channel: 4, connected: false, net: 'connecting' };
  const media = { call, memberId: 1, cue: (k) => events.push(k), rooms: new Map() };
  const observe = (ids) => RoomMedia.prototype.observeSounds.call(media, 4, { voice_members: ids, tracks: [] });
  // The presence that lists you arrives while the media path connects.
  observe([1, 2]);
  assert.deepEqual(events, []);
  call.connected = true;
  call.net = '';
  RoomMedia.prototype.connectedSound.call(media, call);
  assert.deepEqual(events, ['join']);
  observe([1, 2, 3]);
  assert.deepEqual(events, ['join', 'memberJoin']);
});

test('a room drawn before you connected is the baseline when no presence came meanwhile', () => {
  const events = [];
  const call = { channel: 4, connected: true, net: '' };
  const media = { call, memberId: 1, cue: (k) => events.push(k),
    rooms: new Map([[4, { occupants: [1], tracks: [] }]]) };
  RoomMedia.prototype.connectedSound.call(media, call);
  RoomMedia.prototype.observeSounds.call(media, 4, { voice_members: [1, 5], tracks: [] });
  assert.deepEqual(events, ['join', 'memberJoin']);
  // A catalogue without you yet: the next presence is the baseline.
  const other = { channel: 4, connected: true, net: '' };
  const later = { call: other, memberId: 1, cue: (k) => events.push(k), rooms: new Map([[4, { occupants: [5], tracks: [] }]]) };
  events.length = 0;
  RoomMedia.prototype.connectedSound.call(later, other);
  RoomMedia.prototype.observeSounds.call(later, 4, { voice_members: [1, 5], tracks: [] });
  RoomMedia.prototype.observeSounds.call(later, 4, { voice_members: [1, 5, 6], tracks: [] });
  assert.deepEqual(events, ['join', 'memberJoin']);
});

test('a reconnect still keeps quiet about who came meanwhile', () => {
  const events = [];
  const call = { channel: 4, connected: false, net: '', joinedOnce: true, cueRoster: null };
  const media = { call, memberId: 1, cue: (k) => events.push(k) };
  RoomMedia.prototype.observeSounds.call(media, 4, { voice_members: [1, 2], tracks: [] });
  assert.equal(call.cueRoster, null);
  assert.deepEqual(events, []);
});

test('only the invite row stays quiet, even if a real DM follows immediately or arrives with it', () => {
  const dm = { channel_id: 8, level: 'all', unread: 1, last_read_seq: 6, last_other_seq: 7 };
  const invite = { ...dm, last_other_is_voice_invite: true };
  const arrival1 = arrival(null, invite, 6);
  assert.deepEqual(arrival1, { kind: null, notified: 7 });
  assert.deepEqual(arrival(invite, { ...dm, last_other_seq: 8, unread: 2 }, arrival1.notified), { kind: 'message', notified: 8 });
  assert.equal(arrival(null, { ...invite, last_mention_seq: 7 }, 6).kind, 'mention');
  assert.equal(arrival(null, dm, 6).kind, 'message');

  // Mixed real message (seq 7) + voice invite (seq 8) in one read state: must notify instead of silently advancing past both.
  const mixed = { channel_id: 8, level: 'all', unread: 2, last_read_seq: 6, last_other_seq: 8, last_other_is_voice_invite: true };
  assert.deepEqual(arrival(null, mixed, 6), { kind: 'message', notified: 8 });

  // Single invite after own message (seq 7 own, seq 8 invite -> unread 1): stays quiet.
  const afterOwn = { channel_id: 8, level: 'all', unread: 1, last_read_seq: 6, last_other_seq: 8, last_other_is_voice_invite: true };
  assert.deepEqual(arrival(null, afterOwn, 6), { kind: null, notified: 8 });

  // Earlier unread message already notified (seq 7, unread 1):
  const prev = { channel_id: 8, level: 'all', unread: 1, last_read_seq: 6, last_other_seq: 7 };
  // Followed by ONLY a voice invite (seq 8, unread 2): stays quiet.
  assert.deepEqual(arrival(prev, { ...prev, last_other_seq: 8, unread: 2, last_other_is_voice_invite: true }, 7), { kind: null, notified: 8 });
  // Followed by own message (seq 8) + voice invite (seq 9, unread 2): stays quiet.
  assert.deepEqual(arrival(prev, { ...prev, last_other_seq: 9, unread: 2, last_other_is_voice_invite: true }, 7), { kind: null, notified: 9 });
  // Followed by a second real message (seq 8) + voice invite (seq 9, unread 3): notifies!
  assert.deepEqual(arrival(prev, { ...prev, last_other_seq: 9, unread: 3, last_other_is_voice_invite: true }, 7), { kind: 'message', notified: 9 });

  // At the unread cap (100): single invite stays quiet; mixed real message + invite notifies.
  const capHeld = { channel_id: 8, level: 'all', unread: 100, last_read_seq: 10, last_other_seq: 200 };
  assert.deepEqual(arrival(capHeld, { ...capHeld, last_other_seq: 201, last_other_is_voice_invite: true }, 200), { kind: null, notified: 201 });
  assert.deepEqual(arrival(capHeld, { ...capHeld, last_other_seq: 202, last_other_is_voice_invite: true }, 200), { kind: 'message', notified: 202 });

  // Respects muted / mentions / nothing even when mixed.
  assert.deepEqual(arrival(null, { ...mixed, muted: true }, 6), { kind: null, notified: 8 });
  assert.deepEqual(arrival(null, { ...mixed, level: 'mentions' }, 6), { kind: null, notified: 8 });
  assert.deepEqual(arrival(null, { ...mixed, level: 'nothing' }, 6), { kind: null, notified: 8 });
});

test('live/stream_end and other activity rows never count as unread or carry NEW dividers', () => {
  for (const kind of ['join', 'voice_join', 'voice_leave', 'live', 'stream_end']) {
    assert.equal(isActivityRow({ kind, author_id: null }), true, kind);
    assert.equal(isUnreadRow({ kind, author_id: null }, 1), false, kind + ' system author');
    assert.equal(isUnreadRow({ kind, author_id: 2 }, 1), false, kind + ' other author');
  }
  assert.equal(isActivityRow({ author_id: 2, body: 'hi' }), false);
  assert.equal(isUnreadRow({ author_id: 2, body: 'hi' }, 1), true);
  assert.equal(isUnreadRow({ author_id: 1, body: 'hi' }, 1), false);
  assert.equal(isUnreadRow({ kind: 'pin', author_id: 2 }, 1), true);
  assert.equal(isUnreadRow({ kind: 'voice_invite', author_id: 2 }, 1), true);
  const app = source('app.mjs');
  assert.match(app, /const unreadAfter = \(m, seq\) => m\.seq > seq && isUnreadRow\(m, me\) && !quietRow\(m\)/);
  assert.match(app, /other: !own && !isActivityRow\(m\)/);
  assert.match(app, /const channelHasUnread = \(c\) => \{ const s = stateOf\(c\.channel_id\); return !!s && \(s\.unread > 0 \|\| s\.mentions > 0\); \};/);
  assert.match(app, /arrival\(notifiedBaseline\.get\(id\) \?\? null, stateOf\(id\), through\)/);
});

test('invites notify by name; their DM row stays quiet; stream activity is opt-in', () => {
  const app = source('app.mjs');
  assert.match(app, /systemNotification\(invite\.who \+ ' invites you to ' \+ invite\.room, invite\.channel_id/);
  assert.match(app, /onVoiceInvite: \(invite\) => notifyVoiceInvite\(invite\)/);
  assert.match(app, /view\.muted \|\| view\.level === 'nothing'/);
  assert.match(app, /const quietRow = \(m\) => m\.kind === 'voice_join' \|\| m\.kind === 'voice_leave' \|\| \(!liveRowsShown && streamRow\(m\)\)/);
  assert.match(app, /const streamRow = \(m\) => m\.kind === 'live' \|\| m\.kind === 'stream_end'/);
  assert.match(app, /liveRowsShown = localStorage\.getItem\(LIVE_ROWS_KEY\) === 'on'/);
  const mgmt = source('management.mjs');
  assert.match(mgmt, /ctx\.onVoiceInvite\?\.\(\{ invite_id: ev\.invite_id, channel_id: ev\.channel_id, inviter_id: ev\.inviter_id, who, room \}\)/);
  const html = source('index.html');
  assert.match(html, /id="cue-style-play" aria-label="Preview sound style"/);
  assert.match(source('settings.mjs'), /on\('cue-style-play', 'click',[\s\S]{1,60}playChime\('memberJoin', true, media.outputId, this.prefs.cueVolume, cueStyleOf\(this.prefs\)\)/);
  assert.match(html, /<select id="cue-style"[^>]*><option value="clear">Clear<\/option><option value="bell">Bell<\/option><option value="classic">Classic<\/option><\/select>/);
  assert.match(html, /<input id="chat-live-rows" type="checkbox" class="sw" role="switch"[^>]*>/);
  assert.doesNotMatch(html, /id="chat-live-rows"[^>]*checked/);
});

test('voice invites silence OS notification audio when the custom invite cue played', () => {
  assert.equal(RoomMedia.prototype.cue.call({ preferences: { cueStyle: 'clear' } }, 'invite'), true);
  assert.equal(RoomMedia.prototype.cue.call({ deafened: true, preferences: { cueStyle: 'clear' } }, 'invite'), false);
  assert.equal(RoomMedia.prototype.cue.call({ preferences: { cueChoices: { invite: false } } }, 'invite'), false);
  const app = source('app.mjs');
  assert.match(app, /const played = interactionCue\('invite'\);/);
  assert.match(app, /systemNotification\(invite\.who \+ ' invites you to ' \+ invite\.room, invite\.channel_id, 'noise:invite:' \+ invite\.invite_id, \{ silent: played, kind: 'invite' \}\);/);
  assert.match(app, /desktop\.notify\(\{ title: serverProfile\.name \|\| 'Noise', body, channelId, silent, kind \}\);/);
});
