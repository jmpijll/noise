// Invitation delivery and DM actions against an in-memory host and card stack.
// Run with node --test scripts/test-voice-invites.mjs.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createManagement } from '../src/browser/management.mjs';
import { RoomMedia } from '../src/browser/room-media.mjs';

test('a stream needs an original video and a separate voice roster to establish streaming only', () => {
  const video = { kind: 'video', member_id: 2 };
  const room = { channel: 7, name: 'Lounge', occupants: [], tracks: [video] };
  const media = Object.assign(Object.create(RoomMedia.prototype), { memberId: 1, rooms: new Map([[7, room]]) });
  const info = () => media.memberVoiceInfo(2);
  assert.equal(info(), null);
  room.separateVoice = true;
  room.tracks = [{ ...video, rendition_of: 5 }];
  assert.equal(info(), null);
  room.tracks = [video];
  assert.equal(info().isStreamOnly, true);
  room.occupants.push(2);
  assert.equal(info().isStreaming, true);
  assert.ok(!info().isStreamOnly);
  assert.equal(info().isListening, false);
  assert.equal(info().isMuted, false);
  assert.equal(info().micUnknown, true);
  room.preview = { members: [{ member_id: 2, muted: true }] };
  assert.equal(info().isMuted, true);
  assert.equal(info().micUnknown, false);
  room.serverMuted = [2];
  assert.equal(info().serverMuted, true);
});

test('profile invitations recheck both people and never offer call moderation for a stream alone', async () => {
  const sent = [];
  const room = { channel_id: 7, kind: 'voice', name: 'Studio' };
  const target = { member_id: 2, display_name: 'Nova' };
  let info = { channelId: 7, isStreamOnly: true };
  const media = { call: { connected: true, channel: 7 }, memberVoiceInfo: () => info };
  const management = createManagement({
    me: () => ({ member_id: 1, rank: 'owner' }), members: () => [target], channels: () => [room],
    media: () => media, status() {}, store: () => ({ host: async (_, command) => { sent.push(command); } }),
  });
  const entries = () => management.memberEntries(2);
  const invite = entries().find(x => x.key === 'invite-voice');
  assert.equal(invite.channelId, 7);
  assert.ok(!entries().some(x => ['move', 'disconnect', 'server-mute'].includes(x.key)));
  media.call.channel = 8;
  await invite.run();
  media.call.channel = 7;
  media.call.connected = false;
  await invite.run();
  media.call.connected = true;
  info = { channelId: 7 };
  await invite.run();
  assert.ok(!entries().some(x => x.key === 'invite-voice'));
  assert.deepEqual(sent, []);
  info = { channelId: 9 };
  await entries().find(x => x.key === 'invite-voice').run();
  assert.deepEqual(sent, [{ op: 'invite_to_voice', channel_id: 7, member_ids: [2] }]);
});

function fixture(t) {
  const cards = new Set(), receipts = new Map(), joins = [];
  const room = { channel_id: 7, name: 'Lounge', accessible: true, kind: 'voice' };
  const invite = { invite_id: 100, channel_id: 7, inviter_id: 2, inviter_name: 'Mara', expires_at_ms: Date.now() + 60000 };
  const event = { invite_id: invite.invite_id, room_id: room.channel_id, expires_at_ms: invite.expires_at_ms };
  const node = () => ({
    dataset: {}, style: {}, children: [], setAttribute() {}, contains: () => false,
    append(...items) { this.children.push(...items); },
    remove() { cards.delete(this); },
  });
  const env = {
    document: {
      createElement: node, createElementNS: node, createTextNode: String, querySelectorAll: () => [],
      getElementById: () => null,
      querySelector: () => ({ prepend: (card) => cards.add(card) }),
    },
    navigator: { onLine: true },
    sessionStorage: { getItem: (key) => receipts.get(key), setItem: (key, val) => receipts.set(key, val) },
  };
  const sessions = [];
  t.after(() => sessions.forEach((session) => session.reset()));
  for (const [key, value] of Object.entries(env)) {
    const old = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, value });
    t.after(() => old ? Object.defineProperty(globalThis, key, old) : delete globalThis[key]);
  }
  const data = { alerts: 0, pending: [invite], cards, joins, room, event, invite };
  const store = {
    async host(area, command) {
      assert.equal(area, 'account');
      if (command.op === 'decline_voice_invite') {
        data.pending = data.pending.filter((i) => i.invite_id !== command.invite_id);
        return { declined: true };
      }
      assert.equal(command.op, 'list_voice_invites');
      return { invites: data.pending };
    },
  };
  const ctx = {
    store: () => store, channels: () => [room], members: () => [], badge: node,
    media: () => ({}), joinVoice: (id) => joins.push(id), status: (text) => { data.status = text; },
    onVoiceInvite: () => data.alerts++,
  };
  data.open = () => {
    const mgmt = createManagement(ctx);
    sessions.push(mgmt);
    return mgmt;
  };
  return data;
}

test('one live popup through duplicate delivery and reload, with Join preserved in DM', async (t) => {
  const f = fixture(t);
  const first = f.open();
  await first.loadPendingVoiceInvites();
  await first.loadPendingVoiceInvites();
  assert.equal(f.cards.size, 1);
  assert.equal(first.inviteState(f.event, true), 'Sent');
  assert.equal(first.inviteState(f.event, false), '');
  first.reset();
  const restored = f.open();
  await restored.loadPendingVoiceInvites();
  assert.equal(f.cards.size, 0);
  assert.equal(f.alerts, 1);
  assert.equal(restored.inviteState(f.event, false), '');
  await restored.joinInvitation(f.event.invite_id);
  assert.deepEqual(f.joins, [7]);
});

test('offline delivery is quiet, dismissal removes Join, and a new invite gets its own alert', async (t) => {
  const f = fixture(t);
  const mgmt = f.open();
  f.invite.offline = true;
  await mgmt.loadPendingVoiceInvites();
  assert.equal(f.alerts, 0);
  const card = [...f.cards][0];
  const dismiss = card.children.at(-1).children.find((b) => b.dataset.action === 'vi-dismiss');
  await dismiss.onclick();
  await mgmt.loadPendingVoiceInvites();
  assert.equal(f.cards.size, 0);
  assert.equal(mgmt.inviteState(f.event, false), 'No longer active');
  f.pending = [{ ...f.invite, offline: false, invite_id: 101 }];
  await mgmt.loadPendingVoiceInvites();
  assert.equal(f.alerts, 1);
  assert.equal(mgmt.inviteState(f.event, false), 'No longer active');
});

test('expired, inaccessible or withdrawn invitations cannot be followed', async (t) => {
  const f = fixture(t);
  const mgmt = f.open();
  f.pending = [{ ...f.invite, expires_at_ms: Date.now() - 10 }];
  await mgmt.loadPendingVoiceInvites();
  assert.equal(mgmt.inviteState({ ...f.event, expires_at_ms: Date.now() - 10 }, false), 'Expired');
  assert.equal(f.cards.size, 0);
  f.room.accessible = false;
  f.pending = [f.invite];
  await mgmt.loadPendingVoiceInvites();
  assert.equal(mgmt.inviteState(f.event, false), 'Unavailable');
  assert.equal(f.cards.size, 0);
  f.room.accessible = true;
  await mgmt.loadPendingVoiceInvites();
  assert.equal(f.cards.size, 1);
  f.pending = [];
  await mgmt.joinInvitation(f.event.invite_id);
  assert.equal(f.cards.size, 0);
  assert.deepEqual(f.joins, []);
  assert.match(f.status, /no longer available/);
});
