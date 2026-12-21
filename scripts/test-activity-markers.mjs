// Focused browser regression tests for:
// 1. Live / stream_end activity rows never carrying NEW dividers, unread bar
//    counts, pending-message jump counts, or bogus "Mark as read" menu items,
//    even when Settings › Appearance › Stream activity in chat is enabled.
// 2. Mixed DM messages and voice invites firing message notifications instead
//    of silently advancing past both, while pure single voice invites stay quiet.
//
// Run: node --test scripts/test-activity-markers.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { launchBrowser } from './browser/cdp.mjs';

const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const PIN = 'c'.repeat(64);

function createActivityMockHost() {
  const SERVER_INFO = { name: 'Atelier', icon_hash: null };
  const ME = {
    member_id: 1,
    display_name: 'Ari',
    username: 'ari',
    rank: 'owner',
    server_pin: PIN,
    server_version: '2.0.0-rc.17',
    server: SERVER_INFO,
  };
  const TOKEN = 'tok_activity_' + 'a'.repeat(32);
  const now = Date.now();

  // Channel 1: read up to seq 25; seq 26 is live, seq 27 is stream_end (unread === 0).
  const ch1Messages = Array.from({ length: 25 }, (_, i) => ({
    seq: i + 1,
    message_id: `c1m${i + 1}`,
    channel_id: 1,
    author_id: 2,
    created_at_ms: now - (40 - i) * 60_000,
    body: `History line ${i + 1} in activity-only channel.`,
    attachments: [],
    reactions: [],
  }));
  ch1Messages.push(
    {
      seq: 26,
      message_id: 'c1live26',
      channel_id: 1,
      author_id: null,
      kind: 'live',
      created_at_ms: now - 5 * 60_000,
      body: 'went live',
      event: { member_id: 2, room_id: 3, track: 1, generation: 1 },
      attachments: [],
      reactions: [],
    },
    {
      seq: 27,
      message_id: 'c1end27',
      channel_id: 1,
      author_id: null,
      kind: 'stream_end',
      created_at_ms: now - 2 * 60_000,
      body: 'was live',
      event: { member_id: 2, room_id: 3, track: 1, generation: 1, duration_ms: 180_000 },
      attachments: [],
      reactions: [],
    },
  );

  // Channel 2: read up to seq 2; seq 3 is live, seq 4 is stream_end, seq 5 is a real unread message,
  // followed by 24 more older-ish read messages? No, put 24 read messages BEFORE seq 26/27/28 so #feed is scrollable,
  // with unread seq 27 (real) at top when scrolled down OR read up to 2 -> 24 unread? Let's keep seq 1..2 read,
  // seq 3 live, seq 4 stream_end, seq 5 real unread, and seq 6..28 own messages so #unread-bar can show above viewport!
  const ch2Messages = [
    { seq: 1, message_id: 'c2m1', channel_id: 2, author_id: 2, created_at_ms: now - 35 * 60_000, body: 'Earlier read message 1', attachments: [], reactions: [] },
    { seq: 2, message_id: 'c2m2', channel_id: 2, author_id: 1, created_at_ms: now - 34 * 60_000, body: 'Earlier read message 2', attachments: [], reactions: [] },
    {
      seq: 3, message_id: 'c2live3', channel_id: 2, author_id: null, kind: 'live',
      created_at_ms: now - 33 * 60_000, body: 'went live',
      event: { member_id: 2, room_id: 3, track: 2, generation: 1 }, attachments: [], reactions: [],
    },
    {
      seq: 4, message_id: 'c2end4', channel_id: 2, author_id: null, kind: 'stream_end',
      created_at_ms: now - 32 * 60_000, body: 'was live',
      event: { member_id: 2, room_id: 3, track: 2, generation: 1, duration_ms: 60_000 }, attachments: [], reactions: [],
    },
    { seq: 5, message_id: 'c2m5', channel_id: 2, author_id: 2, created_at_ms: now - 31 * 60_000, body: 'First actual unread message', attachments: [], reactions: [] },
  ];
  for (let s = 6; s <= 28; s++) {
    ch2Messages.push({
      seq: s,
      message_id: `c2m${s}`,
      channel_id: 2,
      author_id: 1,
      created_at_ms: now - (36 - s) * 60_000,
      body: `Own follow-up line ${s} to make the feed genuinely scrollable past the unread message.`,
      attachments: [],
      reactions: [],
    });
  }

  const readStates = new Map([
    [1, {
      channel_id: 1, last_read_seq: 25, latest_seq: 27, latest_main_seq: 27,
      unread: 0, mentions: 0, level: 'all', muted: false, mute_left_ms: null,
      version: 1, change_seq: 27, last_other_seq: 25, last_mention_seq: 0, sampled_ms: now,
    }],
    [2, {
      channel_id: 2, last_read_seq: 2, latest_seq: 28, latest_main_seq: 28,
      unread: 1, mentions: 0, level: 'all', muted: false, mute_left_ms: null,
      version: 1, change_seq: 28, last_other_seq: 5, last_mention_seq: 0, sampled_ms: now,
    }],
    [10, {
      channel_id: 10, last_read_seq: 6, latest_seq: 6, latest_main_seq: 6,
      unread: 0, mentions: 0, level: 'all', muted: false, mute_left_ms: null,
      version: 1, change_seq: 6, last_other_seq: 6, last_mention_seq: 0, sampled_ms: now,
    }],
  ]);

  let eventSeq = 1;
  const queuedEvents = [];
  const markReadCalls = [];

  const CHANNELS = {
    channels: [
      { channel_id: 1, name: 'activity-only', kind: 'text', private: false, accessible: true, topic: '', position: 0 },
      { channel_id: 2, name: 'mixed-unread', kind: 'text', private: false, accessible: true, topic: '', position: 1 },
      { channel_id: 3, name: 'lounge', kind: 'voice', private: false, accessible: true, topic: '', position: 2 },
    ],
    dms: [
      { channel_id: 10, name: 'Mara', peer_id: 2, last_activity_ms: now - 60_000 },
    ],
    sections: [],
    server: SERVER_INFO,
    read_state: [...readStates.values()],
  };

  const MEMBERS = {
    members: [
      { member_id: 1, display_name: 'Ari', username: 'ari', rank: 'owner', joined_at: 1700000000, portrait: 0 },
      { member_id: 2, display_name: 'Mara', username: 'mara', rank: 'member', joined_at: 1700000000, portrait: 1 },
    ],
  };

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
      const chunks = [];
      for await (const c of req) chunks.push(c);
      const body = JSON.parse(Buffer.concat(chunks).toString('utf8'));
      const area = body.request?.area;
      const cmd = body.request?.command || {};
      const ok = (result) => {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: true, result }));
      };
      if (body.session !== TOKEN) {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        return res.end(JSON.stringify({ ok: false, error: 'unauthenticated' }));
      }
      if (area === 'account' && cmd.op === 'whoami') return ok(ME);
      if (area === 'account' && cmd.op === 'list_channels') {
        return ok({ ...CHANNELS, read_state: [...readStates.values()] });
      }
      if (area === 'account' && cmd.op === 'check_channel') {
        return ok({ member_id: 1, channel_id: cmd.channel_id, private: false });
      }
      if (area === 'account' && cmd.op === 'list_members') return ok(MEMBERS);
      if (area === 'account' && cmd.op === 'my_permissions') {
        const perms = ['view_channels', 'send_messages', 'connect_voice', 'speak', 'stream'];
        return ok({ is_owner: true, highest_role_position: 1, server: perms, channels: { '1': perms, '2': perms, '3': perms, '10': perms } });
      }
      if (area === 'account' && cmd.op === 'list_roles') return ok({ roles: [] });
      if (area === 'account' && cmd.op === 'list_emojis') return ok({ emojis: [] });
      if (area === 'account' && cmd.op === 'list_soundboard') return ok({ clips: [] });
      if (area === 'account' && (cmd.op === 'pending_voice_invites' || cmd.op === 'list_voice_invites')) return ok({ invites: [] });
      if (area === 'account' && cmd.op === 'online_members') {
        return ok({ members: [{ member_id: 1, display_name: 'Ari', rank: 'owner' }, { member_id: 2, display_name: 'Mara', rank: 'member' }] });
      }
      if (area === 'history' && cmd.op === 'read_state') {
        return ok({ read: [...readStates.values()] });
      }
      if (area === 'history' && cmd.op === 'mark_read') {
        markReadCalls.push({ channel_id: cmd.channel_id, seq: cmd.seq });
        const st = readStates.get(cmd.channel_id);
        if (st && cmd.seq > st.last_read_seq) {
          const next = {
            ...st,
            last_read_seq: Math.min(cmd.seq, st.latest_seq),
            unread: cmd.seq >= st.last_other_seq ? 0 : st.unread,
            version: st.version + 1,
            sampled_ms: Date.now(),
          };
          readStates.set(cmd.channel_id, next);
          return ok({ read: next });
        }
        return ok({ read: st });
      }
      if (area === 'history' && cmd.op === 'sync') {
        const list = cmd.channel_id === 1 ? ch1Messages : cmd.channel_id === 2 ? ch2Messages : [];
        const after = cmd.after_seq ?? 0;
        const msgs = list.filter((m) => m.seq > after);
        const maxSeq = list.length ? list[list.length - 1].seq : 0;
        return ok({
          channel_id: cmd.channel_id,
          server_time_ms: Date.now(),
          messages: msgs,
          updates: [],
          deletions: [],
          policy: { retention_secs: null, max_file_bytes: 8388608, max_attachments_per_message: 4 },
          next_after_seq: maxSeq,
          next_change_seq: maxSeq,
          current_change_seq: maxSeq,
          has_more: false,
          has_more_deletions: false,
        });
      }
      if (area === 'history' && cmd.op === 'get_policy') return ok({ max_bytes: 8388608, allowed_types: [] });
      if (area === 'presence') return ok({ tracks: [], members: [], voice_members: [], streaming_version: 1 });
      if (area === 'events' && cmd.op === 'wait') {
        if (!queuedEvents.length) await new Promise((r) => setTimeout(r, 80));
        const evs = queuedEvents.splice(0);
        return ok({ seq: eventSeq, events: evs });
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
    token: TOKEN,
    readStates,
    markReadCalls,
    pushCh1Activity(kind) {
      const seq = ch1Messages[ch1Messages.length - 1].seq + 1;
      ch1Messages.push({
        seq,
        message_id: `c1_${kind}_${seq}`,
        channel_id: 1,
        author_id: null,
        kind,
        created_at_ms: Date.now(),
        body: kind === 'live' ? 'went live' : 'was live',
        event: { member_id: 2, room_id: 3, track: 9, generation: 2, ...(kind === 'stream_end' ? { duration_ms: 90_000 } : {}) },
        attachments: [],
        reactions: [],
      });
      const st = {
        ...readStates.get(1),
        latest_seq: seq,
        latest_main_seq: seq,
        change_seq: seq,
        sampled_ms: Date.now(),
      };
      readStates.set(1, st);
      eventSeq++;
      queuedEvents.push({ kind: 'chat', channel_id: 1, read: st });
    },
    pushDmRead(patch) {
      const prev = readStates.get(10);
      const next = {
        ...prev,
        ...patch,
        sampled_ms: Date.now(),
      };
      if (!patch.last_other_is_voice_invite) delete next.last_other_is_voice_invite;
      readStates.set(10, next);
      eventSeq++;
      queuedEvents.push({ kind: 'chat', channel_id: 10, read: next });
    },
  };
}

const waitFor = async (b, desc, expr, timeout = 15000) => {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    if (await b.evaluate(expr).catch(() => false)) return;
    await new Promise((r) => setTimeout(r, 40));
  }
  throw new Error('Timeout waiting for ' + desc + ' | ' + b.pageErrors.slice(-3).join(' | '));
};

test('live/stream_end activity dividers, read markers, and mixed message+invite notifications', { timeout: 60000 }, async () => {
  const host = createActivityMockHost();
  await new Promise((r) => host.server.listen(0, '127.0.0.1', r));
  const origin = `http://127.0.0.1:${host.server.address().port}`;
  const b = await launchBrowser({ label: 'activity-markers', disableGpu: true });
  try {
    await b.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
    await b.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `(() => {
        window.__notifies = [];
        window.addEventListener('noise:notify', (e) => { window.__notifies.push(e.detail); });
        localStorage.setItem('noise.chat.stream-activity.v1', 'on');
        sessionStorage.setItem('noise.web.session.v1', ${JSON.stringify(JSON.stringify({ token: host.token, pin: PIN }))});
      })();`,
    });
    await b.navigate(origin + '/client/');
    await waitFor(
      b,
      'activity-only channel rendered with stream activity visible',
      "!document.getElementById('panes').hidden && document.querySelectorAll('#feed .ev[data-kind=\"live\"], #feed .ev[data-kind=\"stream_end\"]').length === 2",
    );

    // 1. Channel 1 has live + stream_end after last_read_seq=25 (unread=0):
    //    NO NEW divider, NO unread bar, NO bogus "Mark as read" in channel menu.
    const ch1State = await b.evaluate(`({
      newline: !!document.querySelector('#feed .newline'),
      unreadBarHidden: document.getElementById('unread-bar').hidden,
      jumpHidden: document.getElementById('jump-present').hidden,
      liveOn: document.getElementById('chat-live-rows').checked,
    })`);
    assert.deepEqual(ch1State, { newline: false, unreadBarHidden: true, jumpHidden: true, liveOn: true });

    // Right-click #activity-only -> "Mark as read" must NOT be shown when only live/stream_end followed last_read_seq.
    await b.evaluate(`(() => {
      const btn = document.querySelector('#channels button[data-id="1"]');
      btn.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 80, clientY: 160 }));
    })()`);
    await waitFor(b, 'channel menu open', "document.getElementById('notify-menu').matches(':popover-open')");
    const menu1Labels = await b.evaluate(`[...document.querySelectorAll('#notify-menu button')].map((x) => x.textContent)`);
    assert.equal(menu1Labels.includes('Mark as read'), false, 'activity-only channel must not offer Mark as read: ' + JSON.stringify(menu1Labels));
    await b.evaluate(`document.getElementById('notify-menu').hidePopover()`);

    // Scroll up in #activity-only and receive live + stream_end rows -> jump-present must NOT count them as new messages, and NO NEW divider!
    await b.evaluate(`(() => {
      const f = document.getElementById('feed');
      f.scrollTop = 0;
      f.dispatchEvent(new Event('scroll'));
    })()`);
    await new Promise((r) => setTimeout(r, 120));
    host.pushCh1Activity('live');
    host.pushCh1Activity('stream_end');
    await waitFor(b, 'new live+stream_end rendered', "document.querySelectorAll('#feed .ev[data-kind=\"live\"], #feed .ev[data-kind=\"stream_end\"]').length === 4");
    const afterActivity = await b.evaluate(`({
      newline: !!document.querySelector('#feed .newline'),
      jumpHidden: document.getElementById('jump-present').hidden,
      jumpText: document.getElementById('jump-present-text').textContent,
      unreadBarHidden: document.getElementById('unread-bar').hidden,
    })`);
    assert.equal(afterActivity.newline, false, 'live/stream_end arrival never inserts NEW divider');
    assert.equal(afterActivity.jumpHidden, true, 'live/stream_end arrival while scrolled up does not show pending messages pill');
    assert.equal(afterActivity.unreadBarHidden, true, 'live/stream_end arrival never shows unread bar');

    // 2. Open #mixed-unread (channel 2): live (seq 3) and stream_end (seq 4) sit between last_read_seq=2 and real unread seq 5.
    //    Right-click BEFORE opening: channel 2 DOES have unread=1 so "Mark as read" IS offered.
    await b.evaluate(`(() => {
      const btn = document.querySelector('#channels button[data-id="2"]');
      btn.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 80, clientY: 200 }));
    })()`);
    await waitFor(b, 'channel 2 menu open', "document.getElementById('notify-menu').matches(':popover-open')");
    const menu2Labels = await b.evaluate(`[...document.querySelectorAll('#notify-menu button')].map((x) => x.textContent)`);
    assert.equal(menu2Labels.includes('Mark as read'), true, 'channel with real unread still offers Mark as read');
    await b.evaluate(`document.getElementById('notify-menu').hidePopover()`);

    await b.evaluate(`document.querySelector('#channels button[data-id="2"]').click()`);
    await waitFor(b, 'mixed-unread rendered with NEW divider', "document.getElementById('channel-name').textContent === 'mixed-unread' && !!document.querySelector('#feed .newline')");

    const ch2Divider = await b.evaluate(`(() => {
      const d = document.querySelector('#feed .newline');
      const next = d?.nextElementSibling;
      return {
        nextSeq: Number(next?.dataset.seq),
        nextKind: next?.dataset.kind || '',
        nextText: next?.textContent || '',
        activityCount: document.querySelectorAll('#feed .ev[data-kind="live"], #feed .ev[data-kind="stream_end"]').length,
      };
    })()`);
    assert.equal(ch2Divider.activityCount, 2, 'live and stream_end rows are visible');
    assert.equal(ch2Divider.nextSeq, 5, 'NEW divider sits before real unread message (seq 5), not live/stream_end (seq 3/4)');
    assert.equal(ch2Divider.nextKind, '');
    assert.match(ch2Divider.nextText, /First actual unread message/);

    // Scroll to bottom -> unread-bar (if shown while seq 5 is scrolled above viewport) must count ONLY 1 new message (not 3)!
    // First lock focus away so markRead does not immediately clear unread on scroll, or check unread-bar text before markRead.
    // Actually on channel 2, opening scrolled to the NEW divider (not bottom), so unread=1 is still unread.
    // Toggle #chat-live-rows OFF then ON and confirm NEW divider stays on seq 5!
    await b.evaluate(`document.getElementById('chat-live-rows').click()`);
    await waitFor(b, 'activity hidden', "document.querySelectorAll('#feed .ev[data-kind=\"live\"], #feed .ev[data-kind=\"stream_end\"]').length === 0");
    assert.equal(await b.evaluate(`Number(document.querySelector('#feed .newline')?.nextElementSibling?.dataset.seq)`), 5);
    await b.evaluate(`document.getElementById('chat-live-rows').click()`);
    await waitFor(b, 'activity shown again', "document.querySelectorAll('#feed .ev[data-kind=\"live\"], #feed .ev[data-kind=\"stream_end\"]').length === 2");
    assert.equal(await b.evaluate(`Number(document.querySelector('#feed .newline')?.nextElementSibling?.dataset.seq)`), 5, 'toggling stream activity keeps NEW divider on real message');

    // 3. Mixed DM message + voice invite notification ordering in real app.mjs event loop:
    //    (a) Single voice invite at seq 7 (unread 1): stays quiet.
    await b.evaluate(`window.__notifies.length = 0`);
    host.pushDmRead({ latest_seq: 7, latest_main_seq: 7, change_seq: 7, last_other_seq: 7, unread: 1, last_other_is_voice_invite: true });
    await new Promise((r) => setTimeout(r, 350));
    assert.deepEqual(await b.evaluate(`window.__notifies`), [], 'pure voice invite stays quiet on DM message notifications');

    //    (b) Mixed real message (seq 8) + voice invite (seq 9) in ONE read state (unread 3, delta +2): MUST notify 'message'!
    host.pushDmRead({ latest_seq: 9, latest_main_seq: 9, change_seq: 9, last_other_seq: 9, unread: 3, last_other_is_voice_invite: true });
    await waitFor(b, 'mixed message+invite notified', "window.__notifies.length === 1");
    const n1 = await b.evaluate(`window.__notifies[0]`);
    assert.equal(n1.channel_id, 10);
    assert.equal(n1.kind, 'message');

    //    (c) Followed by own message (seq 10) + voice invite (seq 11) (unread 4, delta +1): stays quiet!
    host.pushDmRead({ latest_seq: 11, latest_main_seq: 11, change_seq: 11, last_other_seq: 11, unread: 4, last_other_is_voice_invite: true });
    await new Promise((r) => setTimeout(r, 350));
    assert.equal(await b.evaluate(`window.__notifies.length`), 1, 'own message + single voice invite does not falsely notify');

    //    (d) Followed immediately by a real DM (seq 12, unread 5): notifies 'message'!
    host.pushDmRead({ latest_seq: 12, latest_main_seq: 12, change_seq: 12, last_other_seq: 12, unread: 5, last_other_is_voice_invite: false });
    await waitFor(b, 'subsequent real DM notified', "window.__notifies.length === 2");
    assert.equal(await b.evaluate(`window.__notifies[1].kind`), 'message');
  } finally {
    await b.close().catch(() => {});
    host.server.close();
  }
});
