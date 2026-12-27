// Focused regression tests for RC17 moderator voice moves:
//   1. Pure-Node RoomMedia state-machine tests (immediate move before
//      destination loads, muted/listen-only preservation, explicit cancel,
//      chained moves, disconnect, failure recovery, cross-room share block).
//   2. End-to-end headless Chromium test running the real shipping browser
//      client (index.html + app.mjs + room-media.mjs + offline.mjs) against
//      a synthetic Noise HTTP host with real heartbeat/voice-lease semantics.
//
// Run: node --test scripts/test-moderator-move.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import { once } from 'node:events';
import { RoomMedia } from '../src/browser/room-media.mjs';
import { launchBrowser } from './browser/cdp.mjs';

const BROWSER_DIR = new URL('../src/browser/', import.meta.url);
const ASSETS_DIR = new URL('../assets/', import.meta.url);
const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.woff2': 'font/woff2',
  '.json': 'application/json; charset=utf-8',
};

function makeElement(tag = 'div') {
  const classes = new Set();
  const attrs = new Map();
  const el = {
    tagName: tag.toUpperCase(),
    textContent: '',
    hidden: false,
    title: '',
    tabIndex: 0,
    dataset: {},
    style: {},
    children: [],
    childNodes: [],
    className: '',
    isConnected: true,
    classList: {
      add: (...names) => names.forEach((n) => classes.add(n)),
      remove: (...names) => names.forEach((n) => classes.delete(n)),
      toggle: (name, force) => {
        const next = force === undefined ? !classes.has(name) : Boolean(force);
        if (next) classes.add(name);
        else classes.delete(name);
        return next;
      },
      contains: (name) => classes.has(name),
    },
    getAttribute: (k) => (attrs.has(k) ? attrs.get(k) : null),
    setAttribute: (k, v) => attrs.set(k, String(v)),
    removeAttribute: (k) => attrs.delete(k),
    append: (...nodes) => {
      for (const n of nodes) {
        el.children.push(n);
        el.childNodes.push(n);
      }
    },
    prepend: (...nodes) => {
      el.children.unshift(...nodes);
      el.childNodes.unshift(...nodes);
    },
    replaceChildren: (...nodes) => {
      el.children = [...nodes];
      el.childNodes = [...nodes];
    },
    querySelector: (sel) => {
      const action = sel.match(/^\[data-action=["']?([^"'\]]+)["']?\]$/)?.[1];
      const cls = sel.startsWith('.') ? sel.slice(1) : null;
      const walk = (node) => {
        for (const child of node.children || []) {
          if (action && child.dataset?.action === action) return child;
          if (cls && (child.className?.split(/\s+/).includes(cls) || child.classList?.contains(cls))) return child;
          if (!action && !cls && child.tagName?.toLowerCase() === sel.toLowerCase()) return child;
          const nested = walk(child);
          if (nested) return nested;
        }
        return null;
      };
      return walk(el);
    },
    querySelectorAll: () => [],
    closest: () => null,
    contains: () => false,
    addEventListener: () => {},
    removeEventListener: () => {},
    remove: () => {},
    focus: () => {},
    click: () => el.onclick?.(),
  };
  return el;
}

async function withFakeDom(fn) {
  const prevDoc = globalThis.document;
  globalThis.document = {
    activeElement: null,
    body: { dataset: { layout: 'desktop', shortcutHints: 'off' } },
    createElement: (tag) => makeElement(tag),
    createElementNS: (_ns, tag) => makeElement(tag),
    createTextNode: (text) => ({ nodeType: 3, textContent: String(text) }),
    getElementById: () => null,
    querySelector: () => null,
    querySelectorAll: () => [],
  };
  try {
    return await fn();
  } finally {
    globalThis.document = prevDoc;
  }
}

function makeRoomMediaFixture() {
  const m = Object.create(RoomMedia.prototype);
  m.store = { host: async () => ({ tracks: [] }), pin: 'pin-1' };
  m.memberId = 11;
  m.life = new AbortController();
  m.rooms = new Map([
    [2, { channel: 2, name: 'Lounge', unavailable: false, occupants: [11], tracks: [], controls: makeElement('div'), members: new Map([[11, 'Viewer']]) }],
  ]);
  m.watching = new Map();
  m.selectedRoom = 2;
  m.hostDown = false;
  m.networkOffline = false;
  m.offlineGraceTimer = null;
  m.offlineGraceMs = 5000;
  m.interruptedCall = null;
  m.pendingMove = null;
  m.failedMove = null;
  m.pendingMoveTimer = null;
  m.pendingMoveTimeoutMs = 15000;
  m.premuted = false;
  m.deafened = false;
  m.stateBar = makeElement('div');
  m.voiceBar = makeElement('div');
  m.stage = makeElement('section');
  m.callDock = makeElement('div');
  m.joinArea = makeElement('div');
  m.tiles = makeElement('div');
  m.viewerBar = makeElement('div');
  m.notice = makeElement('p');
  m.outputs = makeElement('div');
  m.mount = makeElement('div');
  m.focusFirst = () => false;
  m.rescueFocus = () => {};
  m.blocked = new Set();
  m.memberPipes = new Map();
  m.announcements = [];
  m.cues = [];
  m.roomChanges = 0;
  m.refreshRequests = 0;
  m.openedRooms = [];
  m.captured = [];
  m.listened = [];
  m.announce = (msg) => m.announcements.push(msg);
  m.cue = (kind) => m.cues.push(kind);
  m.redraw = () => { m.drawIssue(); };
  m.drawStage = () => { m.drawIssue(); };
  m.drawRoom = () => {};
  // W238 draws the call bar as soon as a join starts; it needs a real page
  // (the browser test below covers it).
  m.drawCall = () => {};
  m.paintStatus = () => {};
  m.syncMics = () => {};
  m.stopSpeakingMonitor = () => {};
  m.stopPreview = () => {};
  m.publishMuteState = () => {};
  m.reportDecoders = () => {};
  m.reportDesktopVoice = () => {};
  m.onStateChange = () => {};
  m.onRoomChange = () => { m.roomChanges++; };
  m.onRequestRefresh = () => { m.refreshRequests++; };
  m.openRoom = (id) => { m.openedRooms.push(id); m.selectedRoom = id; };
  m.capture = (call) => { m.captured.push({ channel: call.channel, muted: call.muted, followingMove: call.followingMove }); };
  m.listen = (call) => { call.listening = true; m.listened.push({ channel: call.channel, muted: call.muted, followingMove: call.followingMove }); };
  m.screenShare = { active: null, observe: () => {}, stop: () => { m.screenShare.stopped = (m.screenShare.stopped || 0) + 1; m.screenShare.active = null; }, bindDock: () => {}, setNetworkOffline: () => {} };
  m.call = {
    channel: 2,
    name: 'Lounge',
    connected: true,
    listening: false,
    muted: false,
    voiceId: 'voice-initial',
    publisher: { close() {} },
    publisherUp: true,
    net: '',
    attempt: 0,
    life: new AbortController(),
    settled: { done: () => {} },
    listeners: new Map(),
  };
  return m;
}

test('RoomMedia: immediate move waits for destination without intermediate leave and preserves mute/listening', async () => {
  await withFakeDom(async () => {
    const m = makeRoomMediaFixture();
    try {
      m.call.muted = true;
      assert.equal(m.followMove(2, 5, { refreshBaseline: 3 }), true);
      assert.equal(m.call, null);
      assert.equal(m.roomChanges, 0, 'must not trigger intermediate leave heartbeat');
      assert.equal(m.left, undefined, 'move must not set leave fence');
      assert.equal(m.refreshRequests, 1, 'must request room list refresh');
      assert.ok(m.pendingMove && m.pendingMove.to === 5 && m.pendingMove.muted === true && m.pendingMove.mode === 'mic');
      assert.ok(m.voiceBar.querySelector('[data-action="cancel-move"]'), 'pending move card offers Cancel');
      assert.equal(m.stateBar.dataset.issue, 'move-pending');

      // An older in-flight refresh (pass <= refreshBaseline) must not prematurely fail pendingMove.
      m.handleOnlineValidated([2], { authoritative: true, pass: 3 });
      assert.ok(m.pendingMove, 'stale refresh pass must keep pendingMove alive');
      assert.equal(m.failedMove, null);

      // Destination room 5 arrives in renderRoom (does not complete mid-refresh)
      // and completes cleanly once handleOnlineValidated validates the pass.
      m.renderRoom(makeElement('div'), { channel_id: 5, name: 'Studio' }, { voice_members: [11], tracks: [] }, new Map([[11, 'Viewer']]));
      assert.equal(m.call, null, 'renderRoom must not complete pending move mid-refresh');
      assert.ok(m.pendingMove, 'pendingMove waits for handleOnlineValidated');
      m.handleOnlineValidated([2, 5], { authoritative: true, pass: 4 });
      assert.equal(m.pendingMove, null);
      assert.equal(m.call?.channel, 5);
      assert.equal(m.call?.muted, true, 'must preserve mic muted state');
      assert.ok(!m.call?.listening);
      assert.equal(m.call?.followingMove, true);
      assert.deepEqual(m.openedRooms, [5]);
      assert.equal(m.captured.length, 1);
      assert.equal(m.captured[0].muted, true);
      assert.equal(m.listened.length, 0);
      assert.equal(m.roomChanges, 0, 'still no empty leave heartbeat before claim');
    } finally {
      m.close();
    }

    // A microphone chosen for this call only comes along, also on a second move.
    const mInput = makeRoomMediaFixture();
    try {
      mInput.call.mic = { value: 'call-only' };
      assert.equal(mInput.followMove(2, 5, { refreshBaseline: 1 }), true);
      assert.equal(mInput.followMove(5, 6, { refreshBaseline: 1 }), true);
      mInput.renderRoom(makeElement('div'), { channel_id: 6, name: 'Studio' }, { voice_members: [11], tracks: [] }, new Map([[11, 'Viewer']]));
      mInput.handleOnlineValidated([2, 6], { authoritative: true, pass: 2 });
      assert.equal(mInput.call?.mic.value, 'call-only');
    } finally {
      mInput.close();
    }

    // Listen-only caller moved immediately stays Listen-only and never opens microphone.
    const mListen = makeRoomMediaFixture();
    try {
      mListen.call.listening = true;
      mListen.call.muted = false;
      assert.equal(mListen.followMove(2, 6, { refreshBaseline: 1 }), true);
      assert.equal(mListen.roomChanges, 0);
      mListen.renderRoom(makeElement('div'), { channel_id: 6, name: 'Quiet Room' }, { voice_members: [11], tracks: [] }, new Map([[11, 'Viewer']]));
      mListen.handleOnlineValidated([2, 6], { authoritative: true, pass: 2 });
      assert.equal(mListen.call?.channel, 6);
      assert.equal(mListen.call?.listening, true);
      assert.equal(mListen.captured.length, 0, 'Listen-only move must never open microphone');
      assert.equal(mListen.listened.length, 1);
      assert.equal(mListen.listened[0].followingMove, true);
    } finally {
      mListen.close();
    }

    // The new room is listed before this member's rights in it are read:
    // ask once, keep waiting, and never call it a refusal.
    const mUnsure = makeRoomMediaFixture();
    try {
      let known = false;
      mUnsure.joinUnsure = () => !known;
      mUnsure.joinBlocked = () => (known ? null : 'You can’t see this voice channel any more.');
      mUnsure.renderRoom(makeElement('div'), { channel_id: 8, name: 'New Room' }, { voice_members: [11], tracks: [] }, new Map([[11, 'Viewer']]));
      assert.equal(mUnsure.followMove(2, 8, { refreshBaseline: 1 }), true);
      assert.equal(mUnsure.failedMove, null, 'unknown rights are not a refusal');
      assert.equal(mUnsure.pendingMove?.to, 8);
      const asked = mUnsure.refreshRequests;
      assert.ok(asked >= 1, 'asks for the rights');
      mUnsure.handleOnlineValidated([2, 8], { authoritative: true, pass: 2 });
      assert.equal(mUnsure.pendingMove?.to, 8, 'keeps waiting');
      assert.equal(mUnsure.refreshRequests, asked, 'asks once');
      assert.equal(mUnsure.roomChanges, 0, 'the server slot is kept');
      known = true;
      mUnsure.handleOnlineValidated([2, 8], { authoritative: true, pass: 3 });
      assert.equal(mUnsure.pendingMove, null);
      assert.equal(mUnsure.call?.channel, 8);
    } finally {
      mUnsure.close();
    }

    // Slow destination load timer offers Try again + Cancel without releasing the server slot,
    // and still completes automatically when the room arrives.
    const mSlow = makeRoomMediaFixture();
    try {
      mSlow.pendingMoveTimeoutMs = 20;
      assert.equal(mSlow.followMove(2, 7, { refreshBaseline: 1 }), true);
      await new Promise((r) => setTimeout(r, 40));
      assert.ok(mSlow.pendingMove?.slow, 'timer marks move as slow without clearing pendingMove');
      assert.equal(mSlow.roomChanges, 0, 'slow timeout must not release server slot');
      assert.ok(mSlow.voiceBar.querySelector('[data-action="retry-move"]'));
      assert.ok(mSlow.voiceBar.querySelector('[data-action="cancel-move"]'));
      mSlow.renderRoom(makeElement('div'), { channel_id: 7, name: 'Busy Room' }, { voice_members: [11], tracks: [] }, new Map([[11, 'Viewer']]));
      mSlow.handleOnlineValidated([2, 7], { authoritative: true, pass: 2 });
      assert.equal(mSlow.pendingMove, null);
      assert.equal(mSlow.call?.channel, 7);
      assert.equal(mSlow.roomChanges, 0);
    } finally {
      mSlow.close();
    }
  });
});

test('RoomMedia: explicit cancel, chained moves, disconnect, and stale events never resurrect calls', async () => {
  await withFakeDom(async () => {
    // 1. Explicit cancel releases server slot and ignores later destination arrival.
    const m = makeRoomMediaFixture();
    try {
      m.followMove(2, 5, { refreshBaseline: 1 });
      const cancelBtn = m.voiceBar.querySelector('[data-action="cancel-move"]');
      assert.ok(cancelBtn);
      cancelBtn.click();
      assert.equal(m.pendingMove, null);
      assert.equal(m.roomChanges, 1, 'explicit cancel must release voice slot on server');
      assert.equal(m.left?.channel, 5);

      m.renderRoom(makeElement('div'), { channel_id: 5, name: 'Studio' }, { voice_members: [], tracks: [] }, new Map());
      m.handleOnlineValidated([2, 5], { authoritative: true, pass: 2 });
      assert.equal(m.call, null, 'cancelled move must not resurrect when destination arrives');
      assert.equal(m.captured.length, 0);
      assert.equal(m.followMove(2, 5), false, 'stale duplicate move after cancel is ignored');
    } finally {
      m.close();
    }

    // 2. Chained move 2 -> 5 -> 6 before 5 arrives joins only 6, never 5.
    const mChain = makeRoomMediaFixture();
    try {
      mChain.call.muted = true;
      assert.equal(mChain.followMove(2, 5), true);
      assert.equal(mChain.followMove(5, 6), true);
      assert.equal(mChain.pendingMove?.to, 6);
      mChain.renderRoom(makeElement('div'), { channel_id: 5, name: 'Middle' }, { voice_members: [], tracks: [] }, new Map());
      mChain.handleOnlineValidated([2, 5], { authoritative: false, pass: 2 });
      assert.equal(mChain.call, null, 'intermediate room 5 must not capture chained move');
      mChain.renderRoom(makeElement('div'), { channel_id: 6, name: 'Final' }, { voice_members: [11], tracks: [] }, new Map());
      mChain.handleOnlineValidated([2, 5, 6], { authoritative: true, pass: 3 });
      assert.equal(mChain.call?.channel, 6);
      assert.equal(mChain.call?.muted, true);
    } finally {
      mChain.close();
    }

    // 3. Moderator disconnect while move is pending cancels cleanly and prevents resurrection.
    const mDisc = makeRoomMediaFixture();
    try {
      mDisc.followMove(2, 5);
      mDisc.followDisconnect(5);
      assert.equal(mDisc.pendingMove, null);
      mDisc.renderRoom(makeElement('div'), { channel_id: 5, name: 'Studio' }, { voice_members: [], tracks: [] }, new Map());
      mDisc.handleOnlineValidated([2, 5], { authoritative: true, pass: 2 });
      assert.equal(mDisc.call, null, 'disconnect during pending move must prevent resurrection');
    } finally {
      mDisc.close();
    }
  });
});

test('RoomMedia: failed move shows recovery action, blocks cross-room sharing, and never auto-resurrects after offline', async () => {
  await withFakeDom(async () => {
    // 1. Authoritative refresh without destination fails move with Dismiss recovery and no later resurrection.
    const mMissing = makeRoomMediaFixture();
    try {
      mMissing.followMove(2, 99, { refreshBaseline: 1 });
      mMissing.handleOnlineValidated([2], { authoritative: true, pass: 2 });
      assert.equal(mMissing.pendingMove, null);
      assert.ok(mMissing.failedMove && mMissing.failedMove.to === 99 && mMissing.failedMove.canRetry === false);
      assert.ok(mMissing.voiceBar.querySelector('[data-action="dismiss-move"]'));
      assert.equal(mMissing.stateBar.dataset.issue, 'move-failed');
      assert.equal(mMissing.roomChanges, 1, 'failed move releases server slot');
      // Later arrival of room 99 must not auto-resurrect.
      mMissing.renderRoom(makeElement('div'), { channel_id: 99, name: 'Late' }, { voice_members: [], tracks: [] }, new Map());
      mMissing.handleOnlineValidated([2, 99], { authoritative: true, pass: 3 });
      assert.equal(mMissing.call, null);
    } finally {
      mMissing.close();
    }

    // 2. Cross-room share in another room blocks move and offers Try again once stopped.
    const mShare = makeRoomMediaFixture();
    try {
      let sharingElsewhere = true;
      mShare.joinBlocked = (ch, opts) => (!opts?.accessOnly && sharingElsewhere && ch === 5 ? 'Stop sharing before joining a different call.' : null);
      mShare.rooms.set(5, { channel: 5, name: 'Studio', unavailable: false, occupants: [], tracks: [], controls: makeElement('div'), members: new Map() });
      mShare.call.muted = true;
      mShare.followMove(2, 5);
      assert.equal(mShare.call, null, 'cross-room share must block joining destination');
      assert.ok(mShare.failedMove && mShare.failedMove.canRetry === true);
      assert.ok(mShare.voiceBar.querySelector('[data-action="retry-move"]'));

      sharingElsewhere = false;
      mShare.voiceBar.querySelector('[data-action="retry-move"]').click();
      assert.equal(mShare.failedMove, null);
      assert.equal(mShare.call?.channel, 5);
      assert.equal(mShare.call?.muted, true, 'retry preserves muted state');
    } finally {
      mShare.close();
    }

    // 3. Claim rejection on followingMove surfaces non-repetitive recovery card;
    //    ordinary non-move claim rejection still triggers immediate onRoomChange refresh.
    const mClaim = makeRoomMediaFixture();
    try {
      mClaim.onClaimVoice = async () => false;
      mClaim.rooms.set(5, { channel: 5, name: 'Studio', unavailable: false, occupants: [], tracks: [], controls: makeElement('div'), members: new Map() });
      mClaim.followMove(2, 5);
      assert.equal(mClaim.call?.channel, 5);
      const ok = await mClaim.claimVoice(mClaim.call, false);
      assert.equal(ok, false);
      assert.equal(mClaim.call, null);
      assert.ok(mClaim.failedMove && mClaim.failedMove.to === 5 && mClaim.failedMove.canRetry === true);
      assert.ok(!mClaim.failedMove.reason.includes('Couldn’t move'), 'failure reason must not repeat banner title');
      assert.ok(mClaim.voiceBar.querySelector('[data-action="retry-move"]'));
      assert.equal(mClaim.roomChanges, 0, 'failed move claim does not send empty leave heartbeat');

      // Non-move claim rejection triggers immediate room refresh.
      mClaim.call = { channel: 5, name: 'Studio', connected: false, listening: false, muted: false, followingMove: false, life: new AbortController(), settled: { done: () => {} }, listeners: new Map() };
      assert.equal(await mClaim.claimVoice(mClaim.call, false), false);
      assert.equal(mClaim.roomChanges, 1, 'ordinary rejected join must still trigger immediate refresh');
    } finally {
      mClaim.close();
    }

    // 4. Offline grace expiry fails pendingMove so reconnect never auto-opens microphone.
    const mOffline = makeRoomMediaFixture();
    try {
      mOffline.followMove(2, 5, { refreshBaseline: 1 });
      mOffline.handleOffline();
      assert.ok(mOffline.offlineGraceTimer);
      clearTimeout(mOffline.offlineGraceTimer);
      mOffline.expireOfflineGrace();
      assert.equal(mOffline.pendingMove, null);
      assert.ok(mOffline.failedMove && mOffline.failedMove.canRetry === true);
      mOffline.renderRoom(makeElement('div'), { channel_id: 5, name: 'Studio' }, { voice_members: [], tracks: [] }, new Map());
      mOffline.handleOnlineValidated([2, 5], { authoritative: true, pass: 2 });
      assert.equal(mOffline.call, null, 'online recovery must not auto-open mic after offline-failed move');
    } finally {
      mOffline.close();
    }
  });
});

// ---------------------------------------------------------------------------
// Suite 2: Synthetic HTTP Noise host + actual receiving browser client in CDP
// ---------------------------------------------------------------------------
function startSyntheticHost() {
  const PIN = 'a'.repeat(64);
  const TOKEN = 'viewer-session-token-1234567890abcdef';
  const state = {
    seq: 1,
    previewSeq: 1,
    nextVoiceId: 1,
    channels: [
      { channel_id: 1, name: 'general', kind: 'text', private: false, accessible: true, position: 0, section_id: null },
      { channel_id: 2, name: 'Lounge', kind: 'voice', private: false, accessible: true, position: 1, section_id: null },
      { channel_id: 3, name: 'Squad up', kind: 'voice', private: false, accessible: true, position: 2, section_id: null },
    ],
    members: [
      { member_id: 1, display_name: 'Owner', rank: 'owner', avatar_hash: null, avatar_image: false, role_id: null, role_name: 'Owners' },
      { member_id: 11, display_name: 'Viewer', rank: 'member', avatar_hash: null, avatar_image: false, role_id: null, role_name: 'Members' },
    ],
    // Mirrors workspace_presence + active_member_clients for Viewer (member 11).
    lease: null, // { client_id, channel_id, voice_id, mode }
    mics: new Map(), // channel_id -> Set<member_id>
    heartbeats: [], // every online_members call received from Viewer
    rtcOffers: [],
    events: [],
    waiters: [],
    holdListChannels: null, // optional gate { promise, resolve } to delay list_channels
  };

  const pushEvents = (...evs) => {
    for (const ev of evs) {
      state.seq += 1;
      state.events.push({ seq: state.seq, ev });
    }
    const pending = state.waiters.splice(0);
    for (const wake of pending) wake();
  };

  const addVoiceRoom = (id, name) => {
    if (!state.channels.some((c) => c.channel_id === id)) {
      state.channels.push({ channel_id: id, name, kind: 'voice', private: false, accessible: true, position: state.channels.length, section_id: null });
    }
  };

  const moveViewer = (to, { createRoomName = null, delayRoomAdd = false, emitModeration = true } = {}) => {
    const from = state.lease?.channel_id;
    assert.ok(Number.isSafeInteger(from), `expected Viewer in voice before move, lease=${JSON.stringify(state.lease)}`);
    if (createRoomName && !delayRoomAdd) addVoiceRoom(to, createRoomName);
    state.lease = { ...state.lease, channel_id: to };
    state.mics.get(from)?.delete(11);
    pushEvents(
      ...(createRoomName && !delayRoomAdd ? [{ kind: 'channels' }] : []),
      { kind: 'presence', channel_id: from },
      { kind: 'presence', channel_id: to },
      ...(emitModeration ? [{ kind: 'moderation', member_id: 11, actor_id: 1, action: 'voice_moved', channel_id: from, target_channel_id: to }] : []),
    );
    return { from, to };
  };

  const presenceFor = (ch) => {
    const occupants = [];
    if (state.lease?.channel_id === ch) occupants.push(11);
    const tracks = [];
    if (state.mics.get(ch)?.has(11)) {
      tracks.push({ member_id: 11, track: 1, generation: 1, kind: 'audio', codec: 'opus', audio_kind: 'microphone' });
    }
    return {
      channel: ch,
      rev: state.seq,
      members: occupants,
      voice_members: occupants,
      tracks,
      streaming_version: 1,
      server_muted_members: [],
      voice_preview: { version: 1, allow_stills: false, members: occupants.map((id) => ({ member_id: id, muted: state.lease?.mode !== 'mic', speaking: false, server_muted: false, occupancy: 1 })) },
    };
  };

  const handleApi = async (area, cmd) => {
    if (area === 'account') {
      switch (cmd.op) {
        case 'whoami':
          return {
            member_id: 11,
            display_name: 'Viewer',
            rank: 'member',
            server_muted: false,
            server_name: 'After Hours',
            server_pin: PIN,
            has_account: false,
          };
        case 'list_channels':
          if (state.holdListChannels && (!state.holdListChannels.when || state.holdListChannels.when())) {
            await state.holdListChannels.promise;
          }
          return {
            channels: state.channels.map((c) => ({ ...c })),
            sections: [],
            dms: [],
            server: { name: 'After Hours', icon_hash: null },
          };
        case 'list_members':
          return { members: state.members.map((m) => ({ ...m })) };
        case 'my_permissions': {
          const perms = ['view_channels', 'send_messages', 'connect_voice', 'speak', 'stream'];
          const channels = {};
          for (const c of state.channels) channels[String(c.channel_id)] = perms;
          return { server: perms, channels, is_owner: false, highest_role_position: 0 };
        }
        case 'online_members': {
          const ch = cmd.voice_channel ?? null;
          const voice = cmd.voice ?? null;
          state.heartbeats.push({
            client_id: cmd.client_id,
            voice_channel: ch,
            voice: voice ? { ...voice } : null,
            at: Date.now(),
          });
          const mine = state.lease && state.lease.client_id === cmd.client_id;
          let superseded = false;
          let voiceId = null;
          let movedTo = null;
          if (voice) {
            if (voice.renew) {
              superseded = !mine || state.lease.voice_id !== voice.renew || state.lease.channel_id !== ch;
              if (superseded && mine && state.lease.voice_id === voice.renew && state.lease.channel_id !== ch) {
                movedTo = state.lease.channel_id;
              }
            }
            if (!superseded) {
              const keepId = mine && state.lease.channel_id === ch && !!voice.renew;
              voiceId = keepId ? state.lease.voice_id : `v-${state.nextVoiceId++}`;
              state.lease = { client_id: cmd.client_id, channel_id: ch, voice_id: voiceId, mode: voice.mode };
            }
          } else if (ch == null && mine) {
            // Mirrors workspace_presence.rs:249-251: an empty heartbeat releases the voice slot!
            state.mics.get(state.lease.channel_id)?.delete(11);
            state.lease = null;
          }
          return {
            members: state.members,
            superseded,
            evicted_other: false,
            voice_id: voiceId,
            voice_elsewhere: null,
            voice_moved_to: movedTo,
            voice_changed: false,
          };
        }
        case 'list_voice_invites':
          return { invites: [] };
        case 'list_roles':
          return { roles: [] };
        case 'list_emojis':
          return { emojis: [] };
        case 'list_soundboard':
          return { clips: [] };
        case 'get_notifications':
          return { server: 'all', channels: {} };
        case 'set_notifications':
          return { ok: true };
        case 'check_channel': {
          const ch = state.channels.find((c) => c.channel_id === cmd.channel_id);
          if (!ch) { const err = new Error('not_found'); err.code = 'not_found'; throw err; }
          return { member_id: 11, channel_id: ch.channel_id, private: !!ch.private, accessible: true };
        }
        default:
          return {};
      }
    }
    if (area === 'history') {
      const policy = { retention_secs: null, max_messages: 10000, max_chunk_bytes: 65536 };
      if (cmd.op === 'read_state') return { read: [] };
      if (cmd.op === 'sync') {
        return {
          channel_id: cmd.channel_id,
          server_time_ms: Date.now(),
          messages: [],
          updates: [],
          deletions: [],
          has_more: false,
          has_more_deletions: false,
          next_after_seq: Number(cmd.after_seq || 0),
          next_change_seq: 0,
          current_change_seq: 0,
          policy,
        };
      }
      if (cmd.op === 'list_pins') return { pins: [] };
      if (cmd.op === 'get_policy') return policy;
      return {};
    }
    if (area === 'presence') {
      if (!state.channels.some((c) => c.channel_id === cmd.channel)) {
        const err = new Error('not_found');
        err.code = 'not_found';
        throw err;
      }
      return presenceFor(cmd.channel);
    }
    if (area === 'voice_preview') return { ok: true };
    if (area === 'rtc') {
      state.rtcOffers.push({ channel: cmd.channel, voice_id: cmd.voice_id ?? null, tracks: cmd.tracks });
      const pubMic = (cmd.tracks || []).some((t) => t.direction === 'publish' && t.audio_source?.kind === 'microphone');
      if (pubMic) {
        if (!state.lease || state.lease.channel_id !== cmd.channel || state.lease.voice_id !== cmd.voice_id) {
          const err = new Error('forbidden');
          err.code = 'forbidden';
          throw err;
        }
        if (!state.mics.has(cmd.channel)) state.mics.set(cmd.channel, new Set());
        state.mics.get(cmd.channel).add(11);
      }
      return { sdp: 'v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n' };
    }
    if (area === 'events' && cmd.op === 'wait') {
      const since = Number(cmd.since || 0);
      const collect = () => state.events.filter((x) => x.seq > since).map((x) => x.ev);
      let ready = collect();
      if (!ready.length) {
        await new Promise((resolve) => {
          const timer = setTimeout(() => {
            const idx = state.waiters.indexOf(wake);
            if (idx >= 0) state.waiters.splice(idx, 1);
            resolve();
          }, Math.min(cmd.timeout_ms || 1000, 1000));
          const wake = () => { clearTimeout(timer); resolve(); };
          state.waiters.push(wake);
        });
        ready = collect();
      }
      return { seq: state.seq, preview_seq: state.previewSeq, events: ready };
    }
    return {};
  };

  const server = http.createServer(async (req, res) => {
    const pathname = new URL(req.url, 'http://127.0.0.1').pathname;
    if (pathname === '/api/v1/request' && req.method === 'POST') {
      const chunks = [];
      for await (const c of req) chunks.push(c);
      const body = JSON.parse(Buffer.concat(chunks).toString('utf8'));
      try {
        const result = await handleApi(body.request.area, body.request.command);
        res.writeHead(200, { 'Content-Type': 'application/json', 'X-Noise-Server-Pin': PIN });
        res.end(JSON.stringify({ ok: true, result }));
      } catch (err) {
        res.writeHead(200, { 'Content-Type': 'application/json', 'X-Noise-Server-Pin': PIN });
        res.end(JSON.stringify({ ok: false, error: err.code || err.message }));
      }
      return;
    }
    if (pathname === '/client/version.json') {
      res.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' });
      res.end(JSON.stringify({ build: 'test-build', windows: '2.0.0-rc.17' }));
      return;
    }
    if (pathname === '/client/' || pathname === '/client/index.html') {
      const html = fs.readFileSync(new URL('index.html', BROWSER_DIR), 'utf8')
        .replace('name="noise-build" content=""', 'name="noise-build" content="test-build"')
        .replace('name="noise-test-hooks" content="off"', 'name="noise-test-hooks" content="on"');
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(html);
      return;
    }
    if (pathname === '/offline.mjs') {
      res.writeHead(200, { 'Content-Type': 'text/javascript; charset=utf-8' });
      res.end(fs.readFileSync(new URL('offline.mjs', BROWSER_DIR)));
      return;
    }
    const clientFile = pathname.match(/^\/client\/([a-z0-9._/-]+\.(?:mjs|js|css|svg|png|woff2|json))$/i)?.[1];
    if (clientFile && !clientFile.includes('..')) {
      const ext = clientFile.slice(clientFile.lastIndexOf('.'));
      for (const base of [BROWSER_DIR, ASSETS_DIR]) {
        const target = new URL(clientFile, base);
        if (fs.existsSync(target) && fs.statSync(target).isFile()) {
          res.writeHead(200, { 'Content-Type': MIME[ext] || 'application/octet-stream' });
          res.end(fs.readFileSync(target));
          return;
        }
      }
    }
    res.writeHead(404);
    res.end();
  });

  return {
    PIN,
    TOKEN,
    state,
    addVoiceRoom,
    moveViewer,
    pushEvents,
    async listen() {
      server.listen(0, '127.0.0.1');
      await once(server, 'listening');
      return `http://127.0.0.1:${server.address().port}`;
    },
    async close() {
      const pending = state.waiters.splice(0);
      for (const wake of pending) wake();
      await new Promise((r) => server.close(r));
    },
  };
}

test('Actual browser client: immediate & delayed moves, muted/listen preservation, explicit cancel, superseded race, and failure recovery', { timeout: 60000 }, async () => {
  const host = startSyntheticHost();
  const baseUrl = await host.listen();
  const page = await launchBrowser({ label: 'moderator-move', disableGpu: true, headless: true });

  const waitFor = async (label, expr, timeoutMs = 15000) => {
    const start = Date.now();
    while (Date.now() - start < timeoutMs) {
      const ok = await page.evaluate(expr).catch(() => false);
      if (ok) return;
      await new Promise((r) => setTimeout(r, 40));
    }
    assert.fail(`Timed out waiting for ${label}: ${expr}; pageErrors=${JSON.stringify(page.pageErrors.slice(-3))}`);
  };

  try {
    await page.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
    await page.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `
        window.__noiseTest = { periodicRefresh: false };
        window.__micRequests = 0;
        Object.defineProperty(navigator, 'serviceWorker', { value: undefined });
        // Pre-seed guest session so app.mjs signs in directly against the synthetic host.
        sessionStorage.setItem('noise.web.session.v1', JSON.stringify({ token: ${JSON.stringify(host.TOKEN)}, pin: ${JSON.stringify(host.PIN)} }));
        // Synthetic microphone track (silent WebAudio stream) with counter.
        const fakeMediaDevices = {
          enumerateDevices: async () => [{ kind: 'audioinput', deviceId: 'synthetic-mic', groupId: 'g1', label: 'Synthetic Mic' }],
          getUserMedia: async () => {
            window.__micRequests++;
            const ctx = new AudioContext({ sampleRate: 48000 });
            const dest = ctx.createMediaStreamDestination();
            const track = dest.stream.getAudioTracks()[0];
            track.getSettings = () => ({ deviceId: 'synthetic-mic', groupId: 'g1' });
            const origStop = track.stop.bind(track);
            track.stop = () => { origStop(); ctx.close().catch(() => {}); };
            return dest.stream;
          },
          addEventListener() {},
          removeEventListener() {},
        };
        Object.defineProperty(navigator, 'mediaDevices', { value: fakeMediaDevices, configurable: true });
        // Lightweight synthetic RTCPeerConnection so Peer.start completes real /api/v1/request rtc handshakes.
        class FakeRTCPeerConnection {
          constructor() {
            this.connectionState = 'new';
            this.iceConnectionState = 'new';
            this.iceGatheringState = 'complete';
            this.localDescription = null;
            this.remoteDescription = null;
            this._tx = [];
            this.onconnectionstatechange = null;
            this.oniceconnectionstatechange = null;
            this.onicegatheringstatechange = null;
            this.ontrack = null;
          }
          addTransceiver(trackOrKind, init = {}) {
            const idx = this._tx.length;
            const tx = {
              mid: String(idx),
              direction: init.direction || 'recvonly',
              sender: { track: typeof trackOrKind === 'string' ? null : trackOrKind, getParameters: () => ({ encodings: [{}] }), setParameters: async () => {} },
              receiver: { track: { kind: typeof trackOrKind === 'string' ? trackOrKind : trackOrKind.kind } },
              setCodecPreferences() {},
            };
            this._tx.push(tx);
            return tx;
          }
          async createOffer() { return { type: 'offer', sdp: 'v=0\\r\\no=- 0 0 IN IP4 127.0.0.1\\r\\ns=-\\r\\nt=0 0\\r\\n' }; }
          async setLocalDescription(desc) { this.localDescription = desc; }
          async setRemoteDescription(desc) {
            this.remoteDescription = desc;
            queueMicrotask(() => {
              if (this.connectionState === 'closed') return;
              this.connectionState = 'connected';
              this.iceConnectionState = 'connected';
              this.onconnectionstatechange?.();
              this.oniceconnectionstatechange?.();
            });
          }
          async getStats() { return new Map(); }
          close() { this.connectionState = 'closed'; this.iceConnectionState = 'closed'; }
        }
        FakeRTCPeerConnection.getCapabilities = () => ({ codecs: [{ mimeType: 'audio/opus', clockRate: 48000, channels: 2 }] });
        window.RTCRtpSender = window.RTCRtpSender || {};
        window.RTCRtpSender.getCapabilities = () => ({ codecs: [{ mimeType: 'audio/opus', clockRate: 48000, channels: 2 }] });
        window.RTCRtpReceiver = window.RTCRtpReceiver || {};
        window.RTCRtpReceiver.getCapabilities = () => ({ codecs: [{ mimeType: 'audio/opus', clockRate: 48000, channels: 2 }] });
        window.RTCPeerConnection = FakeRTCPeerConnection;
      `,
    });

    await page.navigate(baseUrl + '/client/');
    await waitFor('client signed in and rooms rendered', "!!document.querySelector('#voice-room-2 .voice-channel') && !document.querySelector('#panes')?.hidden");

    // Helper to join room 2 with mic or listen only via the real UI.
    // W238: a press on the room joins with the last choice; the first one on a
    // device asks on a card. This mock host keeps no read states, so there is
    // no room menu here: Listen only is picked as the saved last choice.
    const joinRoom2 = async (mode) => {
      const room = "document.querySelector('#voice-room-2 .voice-channel')";
      if (mode === 'listen') {
        await page.evaluate(`localStorage.setItem('noise.voice.join.v1', 'listen'); ${room}.click()`);
      } else {
        await page.evaluate(`${room}.click()`);
        await waitFor('first-time card', "!!document.querySelector('.join-prompt [data-action=confirm-voice]')");
        await page.evaluate("document.querySelector('.join-prompt [data-action=confirm-voice]').click()");
      }
      if (mode === 'listen') {
        await waitFor('listening in Lounge', "document.querySelector('#voice-dock')?.textContent.includes('Listening only') && document.querySelector('#voice-dock')?.textContent.includes('Lounge')");
      } else {
        await waitFor('connected in Lounge', "document.querySelector('#voice-dock')?.textContent.includes('Voice connected') && document.querySelector('#voice-dock')?.textContent.includes('Lounge')");
      }
    };

    // --- Scenario 1: Immediate move to brand-new room before client knows about it (unmuted mic) ---
    await joinRoom2('mic');
    assert.equal(host.state.lease?.channel_id, 2);
    const hbBefore1 = host.state.heartbeats.length;
    host.moveViewer(5, { createRoomName: 'Instant Room' });
    await waitFor('connected in Instant Room', "document.querySelector('#voice-dock')?.textContent.includes('Voice connected') && document.querySelector('#voice-dock')?.textContent.includes('Instant Room')");
    const hbs1 = host.state.heartbeats.slice(hbBefore1);
    assert.equal(hbs1.some((h) => h.voice_channel === null), false, `must send ZERO intermediate leave heartbeats during immediate move; got ${JSON.stringify(hbs1)}`);
    assert.ok(hbs1.some((h) => h.voice_channel === 5 && h.voice?.mode === 'mic'), `must claim room 5 with mic mode; got ${JSON.stringify(hbs1)}`);
    assert.equal(host.state.lease?.channel_id, 5);
    assert.ok(host.state.mics.get(5)?.has(11), 'must publish mic in room 5');

    // --- Scenario 2: Delayed move (destination room 3 already known) sends ZERO empty leave heartbeats ---
    const hbBefore2 = host.state.heartbeats.length;
    host.moveViewer(3);
    await waitFor('connected in Squad up', "document.querySelector('#voice-dock')?.textContent.includes('Voice connected') && document.querySelector('#voice-dock')?.textContent.includes('Squad up')");
    const hbs2 = host.state.heartbeats.slice(hbBefore2);
    assert.equal(hbs2.some((h) => h.voice_channel === null), false, `delayed move must send ZERO empty leave heartbeats; got ${JSON.stringify(hbs2)}`);
    assert.equal(host.state.lease?.channel_id, 3);

    // --- Scenario 3: Immediate move preserves mic muted state ---
    await page.evaluate("document.querySelector('[data-action=dock-mute]')?.click()");
    await waitFor('mic muted', "document.querySelector('[data-action=dock-mute]')?.getAttribute('aria-pressed') === 'true'");
    const hbBefore3 = host.state.heartbeats.length;
    host.moveViewer(6, { createRoomName: 'Muted Studio' });
    await waitFor('connected in Muted Studio', "document.querySelector('#voice-dock')?.textContent.includes('Voice connected') && document.querySelector('#voice-dock')?.textContent.includes('Muted Studio')");
    assert.equal(await page.evaluate("document.querySelector('[data-action=dock-mute]')?.getAttribute('aria-pressed')"), 'true', 'mute state must survive immediate move');
    const hbs3 = host.state.heartbeats.slice(hbBefore3);
    assert.equal(hbs3.some((h) => h.voice_channel === null), false, `muted immediate move must send ZERO empty leave heartbeats; got ${JSON.stringify(hbs3)}`);
    assert.ok(hbs3.some((h) => h.voice_channel === 6 && h.voice?.mode === 'muted'), `must claim room 6 muted; got ${JSON.stringify(hbs3)}`);

    // --- Scenario 4: Presence event & superseded renewal arrive BEFORE voice_moved (with extra refresh in between) ---
    const hbBefore4 = host.state.heartbeats.length;
    // Server moves lease to room 7 (not yet in list_channels) and emits presence ONLY (no voice_moved event yet!).
    const { from: raceFrom } = host.moveViewer(7, { createRoomName: 'Race Recovery Room', delayRoomAdd: true, emitModeration: false });
    let releaseRaceList;
    // Hold list_channels only AFTER the renewal sees voice_moved_to: 7 so pendingMove stays open for an extra refresh.
    const movedToSeen = () => host.state.heartbeats.slice(hbBefore4).some((h) => h.voice_channel === raceFrom);
    host.state.holdListChannels = {
      when: movedToSeen,
      promise: new Promise((r) => { releaseRaceList = r; }),
    };
    // Wait until the presence-driven renewal receives superseded + voice_moved_to: 7 and enters pendingMove.
    await waitFor('pending move started straight from voice_moved_to reply', "!!document.querySelector('#voice-dock [data-action=cancel-move]')");
    assert.equal(await page.evaluate("document.querySelector('#status-message')?.textContent.includes('This call has ended') || false"), false, 'must not show false call-ended toast');
    // Fire another refresh while waiting for room 7 before voice_moved arrives: must send ZERO empty heartbeats!
    await page.evaluate("window.dispatchEvent(new Event('noise:refresh'))");
    await new Promise((r) => setTimeout(r, 80));
    assert.equal(host.state.heartbeats.slice(hbBefore4).some((h) => h.voice_channel === null), false, `must send ZERO empty leave heartbeats between superseded reply and move event; got ${JSON.stringify(host.state.heartbeats.slice(hbBefore4))}`);
    // Now add room 7, release list_channels, and deliver the delayed voice_moved event too.
    host.addVoiceRoom(7, 'Race Recovery Room');
    host.state.holdListChannels = null;
    releaseRaceList();
    host.pushEvents({ kind: 'channels' }, { kind: 'moderation', member_id: 11, actor_id: 1, action: 'voice_moved', channel_id: raceFrom, target_channel_id: 7 });
    await waitFor('recovered into Race Recovery Room', "document.querySelector('#voice-dock')?.textContent.includes('Voice connected') && document.querySelector('#voice-dock')?.textContent.includes('Race Recovery Room')");
    assert.equal(host.state.heartbeats.slice(hbBefore4).some((h) => h.voice_channel === null), false, 'still ZERO empty leave heartbeats through full race');
    assert.equal(host.state.lease?.channel_id, 7);

    // Leave voice cleanly before testing Listen-only move.
    await page.evaluate("document.querySelector('[data-action=dock-leave]')?.click()");
    await waitFor('left voice', "!document.querySelector('#voice-dock')?.textContent.includes('Voice connected')");

    // --- Scenario 5: Immediate move preserves Listen-only and never calls getUserMedia ---
    const micBeforeListen = await page.evaluate('window.__micRequests');
    await joinRoom2('listen');
    const hbBefore5 = host.state.heartbeats.length;
    host.moveViewer(8, { createRoomName: 'Listener Hall' });
    await waitFor('listening in Listener Hall', "document.querySelector('#voice-dock')?.textContent.includes('Listening only') && document.querySelector('#voice-dock')?.textContent.includes('Listener Hall')");
    assert.equal(await page.evaluate('window.__micRequests'), micBeforeListen, 'Listen-only move must never call getUserMedia');
    const hbs5 = host.state.heartbeats.slice(hbBefore5);
    assert.equal(hbs5.some((h) => h.voice_channel === null), false, `Listen-only immediate move must send ZERO empty leave heartbeats; got ${JSON.stringify(hbs5)}`);
    assert.ok(hbs5.some((h) => h.voice_channel === 8 && h.voice?.mode === 'listen'), `must claim room 8 as listen; got ${JSON.stringify(hbs5)}`);

    // --- Scenario 6: Explicit user cancel while destination is loading releases slot & prevents stale resurrection ---
    let releaseList;
    host.state.holdListChannels = { promise: new Promise((r) => { releaseList = r; }) };
    const hbBefore6 = host.state.heartbeats.length;
    host.moveViewer(9, { createRoomName: 'Cancelled Room', delayRoomAdd: true });
    await waitFor('pending move cancel button', "!!document.querySelector('#voice-dock [data-action=cancel-move]')");
    assert.equal(host.state.heartbeats.slice(hbBefore6).some((h) => h.voice_channel === null), false, 'no leave before explicit cancel');
    await page.evaluate("document.querySelector('#voice-dock [data-action=cancel-move]').click()");
    await waitFor('pending move card removed', "!document.querySelector('#voice-dock [data-action=cancel-move]')");
    // Now add room 9 and release list_channels -> must NOT resurrect the cancelled move!
    host.addVoiceRoom(9, 'Cancelled Room');
    host.state.holdListChannels = null;
    releaseList();
    host.pushEvents({ kind: 'channels' });
    await waitFor('Cancelled Room rendered in sidebar', "!!document.querySelector('#voice-room-9')");
    await new Promise((r) => setTimeout(r, 250));
    assert.equal(host.state.lease, null, 'explicit cancel must release server lease and never resurrect');
    assert.equal(await page.evaluate("document.querySelector('#voice-dock')?.textContent.includes('Cancelled Room')"), false, 'cancelled room must not be joined');

    // --- Scenario 7: Missing/inaccessible destination shows clear recovery UI (desktop + phone) and releases server slot ---
    await joinRoom2('listen');
    host.moveViewer(99, { delayRoomAdd: true }); // room 99 is never added to host.state.channels
    await waitFor('failed move recovery card', "!!document.querySelector('#voice-dock [data-action=dismiss-move]')");
    assert.equal(await page.evaluate("document.querySelector('#voice-dock')?.textContent.includes('Couldn’t move')"), true);
    assert.equal(host.state.lease, null, 'failed move must release server lease');
    // Verify the recovery banner stays visible and unclipped on phone layout as well.
    await page.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
    await waitFor('phone layout', "document.body.dataset.layout === 'phone'");
    const phoneCard = await page.evaluate(`(() => {
      const btn = document.querySelector('.call-state [data-action=dismiss-move]');
      if (!btn || !btn.checkVisibility()) return null;
      const r = btn.getBoundingClientRect();
      return { width: r.width, height: r.height, left: r.left, right: r.right, top: r.top, bottom: r.bottom, vw: innerWidth, vh: innerHeight };
    })()`);
    assert.ok(phoneCard && phoneCard.width > 40 && phoneCard.height >= 40 && phoneCard.left >= 0 && phoneCard.right <= phoneCard.vw && phoneCard.bottom <= phoneCard.vh, `phone recovery button clipped: ${JSON.stringify(phoneCard)}`);
    await page.evaluate("document.querySelector('.call-state [data-action=dismiss-move]').click()");
    await waitFor('recovery card dismissed', "!document.querySelector('[data-action=dismiss-move]')");
  } finally {
    await page.close().catch(() => {});
    await host.close().catch(() => {});
  }
});
