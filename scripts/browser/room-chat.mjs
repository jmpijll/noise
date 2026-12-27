// The owner's rc.7 game-night feedback on chat, the sidebar and menus (rc.8
// P8-C), headless on the host itself (dev-ui with the voice fixture, which
// writes join and leave rows as an older host did):
//   1. a voice room's chat shows no joins or leaves, only its streams;
//   2. system rows never overlap (each other, or their own text, time and
//      Watch) in the room's chat at its minimum, a narrow and a wide width,
//      and carry no box;
//   3. the empty room's card: one height for every button, Join voice and its
//      key on one line, who was here lately;
//   4. a member menu left open stays open and does not fade again while the
//      voice rooms redraw (presence changes); a moderator sees one line, not
//      a row of disabled actions, for a member above them;
//   5. dragging members between voice rooms: the owner by mouse and by touch;
//      a moderator dragging the owner is refused and told why; a member
//      without Move members cannot drag at all;
//   6. Copy image puts an image/png on the clipboard (menu, Ctrl C on the
//      focused picture, the viewer's Copy), never a link.
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/room-chat.mjs [--binary path] [--shots dir]
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { encodeRow, rowId } from '../dev-fixture-voice.mjs';
import { q, poller, wait } from './util.mjs';

const arg = (name) => { const i = process.argv.indexOf(name); return i > 0 ? process.argv[i + 1] : undefined; };
const binary = arg('--binary');
const shotsDir = arg('--shots') || path.join(os.tmpdir(), 'noise-room-chat-shots');
fs.mkdirSync(shotsDir, { recursive: true });
const { until, waitFor } = poller(50);
const results = [];
const check = (name, ok, detail = '') => { results.push([name, !!ok]); console.log((ok ? 'ok   ' : 'FAIL ') + name + (ok ? '' : ' ' + (typeof detail === 'string' ? detail : JSON.stringify(detail)))); };
const size = (b, width, height, mobile = false) => b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
const mouse = (b, type, x, y, extra = {}) => b.send('Input.dispatchMouseEvent', { type, x, y, button: 'left', clickCount: 1, ...extra });
const isOpen = (id) => `${q('#' + id)}.matches(':popover-open')`;
// The centre of an element, once scrolled into view and settled.
const center = (b, js) => b.evaluate(`(async () => { const find = () => ${js}; find().scrollIntoView({ block: 'center' });
  for (let i = 0; i < 3; i++) await new Promise((r) => requestAnimationFrame(r));
  const r = find().getBoundingClientRect(); return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) }; })()`);
async function shot(b, name, js, pad = 12) {
  const r = await b.evaluate(`(() => { const r = (${js}).getBoundingClientRect(); return { x: r.left, y: r.top, w: r.width, h: r.height }; })()`);
  const clip = { x: Math.max(0, r.x - pad), y: Math.max(0, r.y - pad), width: Math.ceil(r.w + 2 * pad), height: Math.ceil(r.h + 2 * pad), scale: 1 };
  const { data } = await b.send('Page.captureScreenshot', { format: 'png', clip });
  const file = path.join(shotsDir, name + '.png');
  fs.writeFileSync(file, Buffer.from(data, 'base64'));
  console.log('     shot ' + file);
}
// Clipboard writes land in window.clip: each item's types and its blobs'
// types and sizes (no permission prompt headless).
const CLIPBOARD_STUB = `window.clip = null; try { Object.defineProperty(navigator, 'clipboard', { value: {
  writeText: async (t) => { window.clip = { text: t }; },
  write: async (items) => { window.clip = { items: await Promise.all(items.map(async (it) => ({ types: [...it.types], blobs: await Promise.all(it.types.map(async (t) => { const b = await it.getType(t); return { type: b.type, size: b.size }; })) }))) }; },
} }); } catch {}`;

async function open(h, label, who, width = 1440, height = 900) {
  const b = await launchBrowser({ label, disableGpu: true });
  await size(b, width, height);
  await b.send('Emulation.setFocusEmulationEnabled', { enabled: true });
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: CLIPBOARD_STUB });
  await b.navigate(h.signInUrl(who));
  await waitFor(b, label + ' signed in', "!document.querySelector('#panes').hidden && !!document.querySelector('#channels button[data-id]')", 30000);
  return b;
}

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, fixture: 'voice', sessionFile: false, binary, log: () => {} });
const ch = h.channels, id = (who) => h.members[who].member_id;
const lounge = ch.lounge, squad = ch.squad;
let n = 0;
// A presence lease in a room (a page's heartbeat), as `who`, through the
// dev proxy as a page sends it (the voice fixture follows the occupancy).
const beat = async (who, room) => {
  const resp = await fetch(h.origin + '/api/v1/request', { method: 'POST', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ session: h.members[who].token, request: { area: 'account', command: { op: 'online_members', client_id: 'rc8-' + who, voice_channel: room, takeover: true } } }) });
  const data = await resp.json();
  if (!data.ok) throw Error('online_members: ' + data.error);
};
const inRoom = async (room, who) => ((await h.api('jamie', 'presence', { channel: room })).voice_members || []).includes(id(who));
// A room activity row as the fixture writes them (an older host's kinds too).
const row = (kind, who, occ, event) => h.api('jamie', 'history', { op: 'send_message', channel_id: lounge, client_message_id: rowId(lounge, id(who), occ, kind),
  body: encodeRow(h, kind, { member_id: id(who), ...event }), upload_ids: [] });
// Room rows as an older host wrote them: in its own history with their
// kind, by the member (or no one), not the fixture's signed messages.
const oldHostRows = (rows) => {
  const db = new DatabaseSync(path.join(h.state, 'noise.sqlite3'));
  try {
    db.exec('PRAGMA busy_timeout = 5000; BEGIN IMMEDIATE');
    const insert = db.prepare(`INSERT INTO history_messages (channel_id, seq, author_id, client_message_id, payload_hash, body, body_bytes, created_at_ms, kind, meta)
      SELECT ?1, next_seq, ?2, ?3, '', ?4, length(?4), ?5, ?6, ?7 FROM history_channel_state WHERE channel_id = ?1`);
    for (const [kind, author] of rows) {
      const text = kind === 'voice_join' ? 'joined' : 'left';
      insert.run(lounge, author, 'old-host-' + n++, text, Date.now(), kind, JSON.stringify({ member_id: author ?? id('rik'), occupancy: 990 + n }));
      db.prepare('UPDATE history_channel_state SET next_seq = next_seq + 1 WHERE channel_id = ?').run(lounge);
    }
    db.exec('COMMIT');
  } finally { db.close(); }
};
const browsers = [];
try {
  // ---- Seeds: Lounge's chat as a game night leaves it.
  const now = Date.now();
  await row('voice_join', 'mara', 'o1', { occupancy: 901 });
  await row('live', 'mara', '7:1', { room_id: lounge, track: 7, generation: 1 });
  await row('stream_end', 'mara', '7:1', { track: 7, generation: 1, started_at_ms: now - 14 * 60000, ended_at_ms: now - 60000, duration_ms: 13 * 60000 });
  await row('voice_leave', 'mara', 'o1', { occupancy: 901 });
  await row('live', 'theo', '8:2', { room_id: lounge, track: 8, generation: 2 });
  await row('stream_end', 'theo', '8:2', { track: 8, generation: 2, started_at_ms: now - 50000, ended_at_ms: now - 24000, duration_ms: 26000 });
  await h.api('rik', 'history', { op: 'send_message', channel_id: lounge, client_message_id: 'rc8-gg-' + n++, body: 'gg, that last fight was close', upload_ids: [] });
  await row('voice_join', 'jules', 'o2', { occupancy: 902 });
  await row('live', 'rik', '9:3', { room_id: lounge, track: 9, generation: 3 });
  await h.api('theo', 'history', { op: 'send_message', channel_id: squad, client_message_id: 'rc8-squad-' + n++, body: 'squad up later?', upload_ids: [] });

  const A = await open(h, 'rc8-owner', 'jamie');
  browsers.push(A);

  // ---- 1 + 2. Lounge's chat: no joins or leaves; rows that never overlap.
  await A.evaluate(`${q('#channels')}.querySelector('button[data-id="${lounge}"]').click()`);
  await waitFor(A, 'Lounge open', `${q('#channel-name')}.textContent === 'Lounge'`);
  await waitFor(A, 'voice chat toggle', `!${q('#voice-chat-toggle')}.hidden`);
  await A.evaluate(`${q('#voice-chat-toggle')}.click()`);
  // rc.11: stream activity is hidden until Appearance › Stream activity in
  // chat is on; the room's messages show either way.
  await waitFor(A, 'Lounge messages', `${q('#feed')}.textContent.includes('gg, that last fight was close')`, 20000);
  const hidden = await A.evaluate(`({ rows: document.querySelectorAll('#feed .ev[data-kind="live"], #feed .ev[data-kind="stream_end"]').length,
    off: !${q('#chat-live-rows')}.checked, newline: !!document.querySelector('#feed .newline') })`);
  check('0. went live / was live rows are hidden by default; messages still show', hidden.rows === 0 && hidden.off, hidden);
  await A.evaluate(`${q('#chat-live-rows')}.click()`);
  check('0b. the switch is kept on this device', await A.evaluate("localStorage.getItem('noise.chat.stream-activity.v1') === 'on'"));
  await waitFor(A, 'activity rows', `document.querySelectorAll('#feed .ev[data-kind="stream_end"]').length >= 2 && !!${q('#feed .ev[data-kind="live"]')}`, 20000);
  const kinds = await A.evaluate(`({ quiet: document.querySelectorAll('#feed [data-kind="voice_join"], #feed [data-kind="voice_leave"]').length,
    words: [...document.querySelectorAll('#feed .ev')].filter((r) => / (joined|left)$/.test(r.querySelector('.ev-text').textContent.trim())).length,
    rows: [...document.querySelectorAll('#feed .ev')].map((r) => r.dataset.kind) })`);
  check('1. no join or leave rows in a voice room’s chat (an older host’s rows hidden); went live / was live stay',
    kinds.quiet === 0 && kinds.words === 0 && kinds.rows.filter((k) => k === 'live').length >= 3 && kinds.rows.filter((k) => k === 'stream_end').length >= 2, kinds);
  const boxed = await A.evaluate(`[...document.querySelectorAll('#feed .ev')].map((r) => { const s = getComputedStyle(r); return [s.borderTopStyle, s.borderTopWidth, s.backgroundColor]; })`);
  check('2. system rows carry no box (no border, no background)', boxed.every(([style, width, bg]) => (style === 'none' || width === '0px') && /rgba\(0, 0, 0, 0\)|transparent/.test(bg)), boxed);
  // The newest go-live as a stream still on: its Watch shown (the layout's
  // hardest case: the text, the time and Watch on one row).
  await A.evaluate(`(() => { const r = [...document.querySelectorAll('#feed .ev[data-kind="live"]')].at(-1); r.classList.remove('past'); r.querySelector('.ev-watch').hidden = false; r.querySelector('.ev-watch').style.setProperty('display', 'inline-flex', 'important'); })()`);
  const overlap = `(() => {
    const feed = document.querySelector('#feed'), bad = [], box = (e) => e.getBoundingClientRect();
    const rows = [...feed.children].filter((n) => n.checkVisibility());
    for (let i = 1; i < rows.length; i++) { const a = box(rows[i - 1]), b = box(rows[i]); if (a.bottom > b.top + 0.5) bad.push(['rows', rows[i - 1].className, rows[i].className, a.bottom, b.top]); }
    for (const ev of feed.querySelectorAll('.ev')) {
      const r = box(ev), t = ev.querySelector('.ev-text'), m = ev.querySelector('.ev-meta');
      for (const p of [t, m, ...m.children]) {
        if (!p.checkVisibility()) continue;
        const pr = box(p);
        if (pr.top < r.top - 0.5 || pr.bottom > r.bottom + 0.5 || pr.left < r.left - 0.5 || pr.right > r.right + 0.5) bad.push(['outside', ev.dataset.kind, p.className]);
      }
      const tr = box(t), mr = box(m);
      if (tr.left < mr.right && mr.left < tr.right && tr.top < mr.bottom && mr.top < tr.bottom) bad.push(['text/meta', ev.dataset.kind, t.textContent]);
      if (t.scrollWidth > t.clientWidth + 1) bad.push(['cut', ev.dataset.kind, t.textContent]);
    }
    return { rows: rows.length, width: Math.round(box(document.querySelector('#chat-panel')).width), bad };
  })()`;
  for (const [w, name] of [[280, 'min'], [320, 'narrow'], [640, 'wide']]) {
    await A.evaluate(`${q('#chat-panel')}.style.setProperty('--chat-panel-w', '${w}px')`);
    await wait(250);
    const o = await A.evaluate(overlap);
    check(`2. at ${name} width (${w} px) no row overlaps another or its own text, time and Watch`, o.bad.length === 0 && o.width === w && o.rows > 5, o);
    await A.evaluate(`${q('#feed')}.scrollTop = ${q('#feed')}.scrollHeight`);
    await wait(100);
    await shot(A, 'event-rows-' + name, q('#chat-panel'), 0);
  }
  await A.evaluate(`${q('#chat-panel')}.style.removeProperty('--chat-panel-w')`);
  // Unread: hidden rows light nothing; a message does, and the NEW divider
  // sits on a row that shows (never a hidden one). The hidden rows are an
  // older host's own (kind voice_leave / voice_join in its history, by
  // another member and by none), written into the host's store, so the
  // host's read state is what is checked, from a fresh page.
  await A.evaluate(`${q('#voice-chat-toggle')}.click()`);
  await waitFor(A, 'voice chat read', `${q('#voice-chat-unread')}.hidden`, 10000);
  oldHostRows([['voice_leave', id('jules')], ['voice_join', null]]);
  await A.navigate(h.signInUrl('jamie'));
  await waitFor(A, 'signed in again', "!document.querySelector('#panes').hidden && !!document.querySelector('#channels button[data-id]')", 30000);
  if (await A.evaluate(`${q('#channel-name')}.textContent !== 'Lounge'`)) await A.evaluate(`${q('#channels')}.querySelector('button[data-id="${lounge}"]').click()`);
  await waitFor(A, 'Lounge again', `${q('#channel-name')}.textContent === 'Lounge' && !${q('#voice-chat-toggle')}.hidden`, 20000);
  await wait(1500);
  const hostRead = (await h.api('jamie', 'history', { op: 'read_state', channel_ids: [lounge] })).read?.[0] || {};
  const afterLeave = await A.evaluate(`${q('#voice-chat-unread')}.hidden && !${q('#channels')}.querySelector('button[data-id="${lounge}"]').classList.contains('has-unread')`) && hostRead.unread === 0;
  await h.api('mara', 'history', { op: 'send_message', channel_id: lounge, client_message_id: 'rc8-new-' + n++, body: 'back in a sec', upload_ids: [] });
  await waitFor(A, 'voice chat unread dot', `!${q('#voice-chat-unread')}.hidden`, 20000);
  await A.evaluate(`${q('#voice-chat-toggle')}.click()`);
  await waitFor(A, 'NEW divider', `!!${q('#feed .newline')}`, 20000);
  const divider = await A.evaluate(`(() => { const d = ${q('#feed .newline')}, next = d.nextElementSibling;
    return { next: next?.textContent || '', kind: next?.dataset.kind || '', shows: !!next?.checkVisibility(), last: [...document.querySelectorAll('#feed .post')].at(-1)?.textContent.includes('back in a sec') }; })()`);
  check('1. an older host’s join and leave rows (another member’s, no one’s) light no unread dot; a message does; NEW sits on a row that shows',
    afterLeave && divider.shows && !['voice_join', 'voice_leave'].includes(divider.kind) && divider.last, { afterLeave, hostRead, divider });
  await A.evaluate(`${q('#voice-chat-toggle')}.click()`);

  // ---- 3. The empty room's card (Squad up), with who was here lately.
  await A.evaluate(`${q('#channels')}.querySelector('button[data-id="${squad}"]').click()`);
  // The first press on a room asks how to join (W238): Close shows the room
  // itself.
  await waitFor(A, 'join prompt', `!!${q('.join-prompt [data-action=close-join]')}`, 20000);
  await A.evaluate(`${q('.join-prompt [data-action=close-join]')}.click()`);
  await waitFor(A, 'quiet card', `!!${q('.quiet-room')}?.checkVisibility()`, 20000);
  await waitFor(A, 'recently here', `${q('.quiet-room .quiet-recent')}?.textContent.includes('Theo')`, 20000);
  const card = (label) => A.evaluate(`(() => {
    const c = ${q('.quiet-room')}, buttons = [...c.querySelectorAll('.quiet-actions > button')].filter((x) => x.checkVisibility());
    const join = c.querySelector('.btn-accent'), kbd = join.querySelector('kbd'), word = join.querySelector('.vc-label'), lh = parseFloat(getComputedStyle(join).fontSize) * 1.6;
    const inside = buttons.every((x) => { const r = x.getBoundingClientRect(), cr = c.getBoundingClientRect(); return r.left >= cr.left - 0.5 && r.right <= cr.right + 0.5; });
    return { label: ${JSON.stringify(label)}, heights: [...new Set(buttons.map((x) => Math.round(x.getBoundingClientRect().height)))], kbdOneLine: kbd.getBoundingClientRect().height < lh,
      joinOneLine: word.getClientRects().length === 1 && word.getBoundingClientRect().height < lh && word.scrollWidth <= word.clientWidth + 1,
      inside, labels: buttons.map((x) => x.textContent.trim()), recent: c.querySelector('.quiet-recent').textContent,
      // Join voice the full row; the rest share the row below equally.
      fill: Math.abs(join.getBoundingClientRect().width - c.querySelector('.quiet-actions').getBoundingClientRect().width) < 1
        && new Set(buttons.slice(1).map((x) => Math.round(x.getBoundingClientRect().width))).size === 1 };
  })()`);
  const wide = await card('1440');
  check('3. the empty room: buttons of one height filling the card, Join voice and Enter on one line, who was here lately',
    wide.heights.length === 1 && wide.fill && wide.kbdOneLine && wide.joinOneLine && wide.inside && wide.labels[0].startsWith('Join voice') && /^Recently here: Theo · /.test(wide.recent), wide);
  await shot(A, 'empty-voice-card', q('.quiet-room'));
  await size(A, 390, 844, true);
  await wait(400);
  await waitFor(A, 'quiet card on a phone', `!!${q('.quiet-room')}?.checkVisibility()`, 10000);
  const phone = await card('390');
  check('3. the same on a phone (390 px)', phone.heights.length === 1 && phone.fill && phone.kbdOneLine && phone.joinOneLine && phone.inside, phone);
  await shot(A, 'empty-voice-card-phone', q('.quiet-room'));
  await size(A, 1440, 900);
  await wait(400);

  // ---- 4. A member menu left open while the rooms redraw.
  await beat('mara', lounge);
  const maraRow = `#voice-room-${lounge} .room-member[data-member-id="${id('mara')}"]`;
  await waitFor(A, 'Mara in Lounge', `!!${q(maraRow)}`, 20000);
  let at = await center(A, q(maraRow));
  await mouse(A, 'mouseMoved', at.x, at.y, { button: 'none' });
  await mouse(A, 'mousePressed', at.x, at.y, { button: 'right' });
  await mouse(A, 'mouseReleased', at.x, at.y, { button: 'right' });
  await waitFor(A, 'member menu', isOpen('context-menu'));
  await wait(400);
  await A.evaluate(`(() => { ${q(maraRow)}.__first = true; window.menuSamples = []; const m = ${q('#context-menu')};
    const tick = () => { window.menuSamples.push([m.matches(':popover-open'), Number(getComputedStyle(m).opacity)]); if (!window.menuSamplesDone) requestAnimationFrame(tick); };
    requestAnimationFrame(tick); })()`);
  for (const [who, room] of [['theo', lounge], ['theo', null], ['rik', lounge], ['rik', null]]) { await beat(who, room); await wait(700); }
  await A.evaluate('window.menuSamplesDone = true');
  const stable = await A.evaluate(`({ redrawn: !${q(maraRow)}?.__first, samples: window.menuSamples.length, closed: window.menuSamples.filter(([o]) => !o).length,
    minOpacity: Math.min(...window.menuSamples.map(([, o]) => o)), open: ${isOpen('context-menu')} })`);
  check('4. a member menu left open stays open and does not fade out and in while the voice rooms redraw', stable.redrawn && stable.samples > 20 && stable.closed === 0 && stable.minOpacity > 0.98 && stable.open, stable);
  await A.evaluate(`${q('#context-menu')}.hidePopover()`);

  // ---- 5. Drag members between rooms.
  const squadRoom = `#voice-room-${squad} .voice-channel`, loungeRoom = `#voice-room-${lounge} .voice-channel`;
  // The owner, by mouse: Mara to Squad up.
  at = await center(A, q(maraRow));
  const to = await center(A, q(squadRoom));
  await mouse(A, 'mouseMoved', at.x, at.y, { button: 'none' });
  await mouse(A, 'mousePressed', at.x, at.y);
  for (let i = 1; i <= 8; i++) await mouse(A, 'mouseMoved', at.x + (to.x - at.x) * i / 8, at.y + (to.y - at.y) * i / 8, { buttons: 1 });
  const mid = await A.evaluate(`({ ghost: ${q('.occupant-ghost')}?.textContent || '', refused: !!${q('.occupant-ghost.is-refused')},
    over: ${q('#voice-room-' + squad)}.classList.contains('drop-over'), target: ${q('#voice-room-' + squad)}.classList.contains('drop-target'), from: ${q('#voice-room-' + lounge)}.classList.contains('drop-target') })`);
  check('5. dragging a member lifts them; the other room is a target and lights up under the pointer', mid.ghost.includes('Mara') && !mid.refused && mid.over && mid.target && !mid.from, mid);
  await shot(A, 'drag-member', q('#channels'), 4);
  await mouse(A, 'mouseReleased', to.x, to.y);
  await until('Mara moved to Squad up', () => inRoom(squad, 'mara'), 15000);
  const after = await A.evaluate(`({ ghost: !!${q('.occupant-ghost')}, marks: document.querySelectorAll('#channels .drop-target, #channels .drop-over').length, channel: ${q('#channel-name')}.textContent })`);
  check('5. dropping moves them (the host’s move); nothing of the drag stays, the open channel does not change', !after.ghost && after.marks === 0 && after.channel === 'Squad up', after);
  // The owner, by touch: held, then carried back to Lounge.
  const maraInSquad = `#voice-room-${squad} .room-member[data-member-id="${id('mara')}"]`;
  // Mara's page follows the move (its next heartbeat names the new room).
  await beat('mara', squad);
  await waitFor(A, 'Mara listed in Squad up', `!!${q(maraInSquad)}`, 15000);
  await A.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 1 });
  at = await center(A, q(maraInSquad));
  const back = await center(A, q(loungeRoom));
  await A.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: at.x, y: at.y }] });
  await wait(650);
  for (let i = 1; i <= 8; i++) await A.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: at.x + (back.x - at.x) * i / 8, y: at.y + (back.y - at.y) * i / 8 }] });
  const touchMid = await A.evaluate(`({ ghost: !!${q('.occupant-ghost')}, over: ${q('#voice-room-' + lounge)}.classList.contains('drop-over') })`);
  await A.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  await until('Mara moved back by touch', () => inRoom(lounge, 'mara'), 15000);
  await beat('mara', lounge);
  await wait(800);
  const touchAfter = await A.evaluate(`({ menu: ${isOpen('context-menu')}, ghost: !!${q('.occupant-ghost')} })`);
  check('5. by touch: held, carried and dropped; no menu opens after it', touchMid.ghost && touchMid.over && !touchAfter.menu && !touchAfter.ghost, { touchMid, touchAfter });
  await A.send('Emulation.setTouchEmulationEnabled', { enabled: false });
  // The window losing focus mid-drag (Alt Tab): the drag ends, nothing of it
  // stays, and the release that follows moves no one.
  at = await center(A, q(maraRow));
  await mouse(A, 'mouseMoved', at.x, at.y, { button: 'none' });
  await mouse(A, 'mousePressed', at.x, at.y);
  for (let i = 1; i <= 8; i++) await mouse(A, 'mouseMoved', at.x + (to.x - at.x) * i / 8, at.y + (to.y - at.y) * i / 8, { buttons: 1 });
  const lifted = await A.evaluate(`!!${q('.occupant-ghost')}`);
  await A.evaluate(`window.dispatchEvent(new Event('blur'))`);
  const blurred = await A.evaluate(`({ ghost: !!${q('.occupant-ghost')}, moving: document.body.classList.contains('is-moving-member'), marks: document.querySelectorAll('#channels :is(.drop-target, .drop-over, .is-dragging)').length })`);
  await mouse(A, 'mouseReleased', to.x, to.y);
  await wait(1500);
  check('5. the window losing focus mid-drag ends it: no ghost, cursor or marks left, and the release moves no one',
    lifted && !blurred.ghost && !blurred.moving && blurred.marks === 0 && await inRoom(lounge, 'mara'), { lifted, blurred });
  // ---- 6. Copy image: the picture, as image/png.
  await A.evaluate(`${q('#channels')}.querySelector('button[data-id="${ch.general}"]').click()`);
  const pic = `[...document.querySelectorAll('#feed .post')].find((p) => p.textContent.includes("here's the frame-time graph"))?.querySelector('img.post-image')`;
  await waitFor(A, 'the image', `!!(${pic})?.complete && (${pic}).naturalWidth > 0`, 30000);
  const clipped = () => A.evaluate('window.clip');
  at = await center(A, pic);
  await mouse(A, 'mouseMoved', at.x, at.y, { button: 'none' });
  await mouse(A, 'mousePressed', at.x, at.y, { button: 'right' });
  await mouse(A, 'mouseReleased', at.x, at.y, { button: 'right' });
  await waitFor(A, 'image menu', isOpen('context-menu'));
  const c = await center(A, `${q('#context-menu')}.querySelector('[data-key="copy-image"]')`);
  await mouse(A, 'mousePressed', c.x, c.y);
  await mouse(A, 'mouseReleased', c.x, c.y);
  await until('clipboard written', async () => (await clipped()) != null, 10000);
  const menuClip = await clipped();
  const isPng = (x) => !!x?.items && x.items.length === 1 && x.items[0].types.join() === 'image/png' && x.items[0].blobs[0].type === 'image/png' && x.items[0].blobs[0].size > 0;
  check('6. Copy image in the picture’s menu writes an image/png ClipboardItem, not a link', isPng(menuClip), menuClip);
  await A.evaluate('window.clip = null');
  await A.evaluate(`(${pic}).focus()`);
  await A.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'c', code: 'KeyC', modifiers: 2, windowsVirtualKeyCode: 67, nativeVirtualKeyCode: 67 });
  await A.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'c', code: 'KeyC', modifiers: 2, windowsVirtualKeyCode: 67, nativeVirtualKeyCode: 67 });
  await until('clipboard written (Ctrl C)', async () => (await clipped()) != null, 10000);
  const keyClip = await clipped();
  check('6. Ctrl C on the focused picture copies the picture (image/png)', isPng(keyClip), keyClip);
  await A.evaluate('window.clip = null');
  await A.evaluate(`(${pic}).click()`);
  await waitFor(A, 'viewer', `${q('#image-lightbox')}.open && !${q('#lightbox-copy')}.hidden`);
  await A.evaluate(`${q('#lightbox-copy')}.click()`);
  await until('clipboard written (viewer)', async () => (await clipped()) != null, 10000);
  const viewerClip = await clipped();
  check('6. the viewer’s Copy copies the picture (image/png)', isPng(viewerClip), viewerClip);
  await A.evaluate(`${q('#image-lightbox')}.close()`);

  // The moderator's page, with the owner in Lounge (the owner's own page
  // is done: a second lease of the owner's takes theirs over).
  const B = await open(h, 'rc8-mod', 'jules');
  browsers.push(B);
  await beat('jamie', lounge);
  const jamieRow = `#voice-room-${lounge} .room-member[data-member-id="${id('jamie')}"]`;
  await waitFor(B, 'Jamie in Lounge (moderator)', `!!${q(jamieRow)}`, 20000);
  const menuOn = async (b, sel) => {
    const p = await center(b, q(sel));
    await mouse(b, 'mouseMoved', p.x, p.y, { button: 'none' });
    await mouse(b, 'mousePressed', p.x, p.y, { button: 'right' });
    await mouse(b, 'mouseReleased', p.x, p.y, { button: 'right' });
    await waitFor(b, 'member menu', isOpen('context-menu'));
    await wait(300);
    const read = () => b.evaluate(`({ keys: [...${q('#context-menu')}.querySelectorAll('[data-key]')].map((x) => x.dataset.key), disabled: ${q('#context-menu')}.querySelectorAll('[aria-disabled="true"]').length,
      note: ${q('#context-menu .menu-foot')}?.textContent || '' })`);
    // W210: the moderation actions, or why there are none, are under Moderate.
    const top = await read();
    if (!top.keys.includes('moderate')) return top;
    const at = await center(b, `${q('#context-menu')}.querySelector('[data-key=moderate]')`);
    await mouse(b, 'mousePressed', at.x, at.y);
    await mouse(b, 'mouseReleased', at.x, at.y);
    await waitFor(b, 'Moderate menu', `${isOpen('context-menu')} && !${q('#context-menu [data-key=moderate]')}`);
    await wait(300);
    const inside = await read();
    return { keys: [...top.keys, ...inside.keys], disabled: top.disabled + inside.disabled, note: inside.note };
  };
  const onOwner = await menuOn(B, jamieRow);
  check('5 (06). a moderator’s menu on the owner: no disabled moderation actions, one line says why',
    !onOwner.keys.some((k) => ['server-mute', 'move', 'disconnect', 'kick', 'ban'].includes(k)) && onOwner.disabled === 0 && onOwner.note === 'Nobody can act on the server owner.', onOwner);
  await shot(B, 'member-menu-owner', q('#context-menu'));
  await B.evaluate(`${q('#context-menu')}.hidePopover()`);
  const onMember = await menuOn(B, maraRow);
  check('5 (06). a moderator’s menu on a member: server mute, move, disconnect, kick and ban, none disabled',
    ['server-mute', 'move', 'disconnect', 'kick', 'ban'].every((k) => onMember.keys.includes(k)) && onMember.disabled === 0 && !onMember.note, onMember);
  await shot(B, 'member-menu-member', q('#context-menu'));
  await B.evaluate(`${q('#context-menu')}.hidePopover()`);

  // The moderator drags the owner: refused, and told why.
  await waitFor(B, 'Jamie still listed (moderator)', `!!${q(jamieRow)}`, 15000);
  at = await center(B, q(jamieRow));
  const toB = await center(B, q(squadRoom));
  await mouse(B, 'mouseMoved', at.x, at.y, { button: 'none' });
  await mouse(B, 'mousePressed', at.x, at.y);
  for (let i = 1; i <= 8; i++) await mouse(B, 'mouseMoved', at.x + (toB.x - at.x) * i / 8, at.y + (toB.y - at.y) * i / 8, { buttons: 1 });
  const refusedMid = await B.evaluate(`({ refused: !!${q('.occupant-ghost.is-refused')}, marked: ${q('#voice-room-' + squad)}.classList.contains('drop-refused') && ${q('#voice-room-' + squad)}.classList.contains('drop-over') })`);
  await mouse(B, 'mouseReleased', toB.x, toB.y);
  await wait(800);
  const refused = { ...refusedMid, notice: await B.evaluate(`${q('#channel-description')}.textContent`), still: await inRoom(lounge, 'jamie') };
  check('5. a moderator dragging the owner: refused on the way, told why on the drop, nothing moves', refused.refused && refused.marked && refused.notice === 'Nobody can act on the server owner.' && refused.still, refused);
  // A member without Move members: nothing to drag.
  const C = await open(h, 'rc8-member', 'mara');
  browsers.push(C);
  await beat('theo', lounge);
  const theoRow = `#voice-room-${lounge} .room-member[data-member-id="${id('theo')}"]`;
  await waitFor(C, 'Theo in Lounge (member)', `!!${q(theoRow)}`, 20000);
  at = await center(C, q(theoRow));
  const toC = await center(C, q(squadRoom));
  await mouse(C, 'mouseMoved', at.x, at.y, { button: 'none' });
  await mouse(C, 'mousePressed', at.x, at.y);
  for (let i = 1; i <= 8; i++) await mouse(C, 'mouseMoved', at.x + (toC.x - at.x) * i / 8, at.y + (toC.y - at.y) * i / 8, { buttons: 1 });
  const noDrag = await C.evaluate(`({ movable: document.querySelectorAll('#channels [data-movable]').length, ghost: !!${q('.occupant-ghost')}, marks: document.querySelectorAll('#channels .drop-target, #channels .drop-refused').length })`);
  await mouse(C, 'mouseReleased', toC.x, toC.y);
  await wait(500);
  check('5. a member without Move members cannot drag anyone', noDrag.movable === 0 && !noDrag.ghost && noDrag.marks === 0 && await inRoom(lounge, 'theo'), noDrag);

  for (const b of browsers) check('no page errors (' + b.label + ')', b.pageErrors.length === 0, b.pageErrors);
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  await h.close().catch(() => {});
}
const failed = results.filter(([, ok]) => !ok);
console.log(failed.length ? `room-chat: ${failed.length} of ${results.length} checks failed` : `room-chat: ok (${results.length} checks)`);
process.exit(failed.length ? 1 : 0);
