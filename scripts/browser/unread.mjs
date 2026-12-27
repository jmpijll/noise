// Unread, mentions and notification levels (UX work package 4), headless,
// on the dev-ui harness: host read markers shared by two devices of one
// member (reading on A clears B within 2 s);
// closing a drawer or a voice room's chat never marks anything read;
// @mention counts (code, edits, deletes and own messages never count); levels
// and mutes change the sidebar and rail, survive a reload and reach the other
// device; the rail's DM badge; the unread bar's Mark read; a locked session
// hides private and DM counts (also after a locked reload) and a removed
// member's page drops every count. Then what the review of work package 4
// found: access lost on two devices and a lapsed lease
// take the counts and an open notification menu with them; a dialog over
// the feed reads nothing, nor does closing it; the voice chat's dot follows
// the host; a timed mute ends on time after a locked reload and leaves no
// timer behind; the mute durations stay on screen; a first DM notifies.
// And from its re-review: a real Esc key with a card, menu, picker or dialog
// open closes that and reads nothing, wherever focus is (the author's name,
// the composer), while the same Esc with nothing open reads. And from the
// third review: an open notification menu follows changes made elsewhere
// and a mute running out, keeping keyboard focus; notifications go on past
// the 100-mention cap. And from
// the fourth: a mention notifies exactly once whether a channel list or its
// chat event shows it first; a channel list newer only in its read states'
// sample times does not hold back a sidebar a refresh is drawing. And from
// the fifth: a DM whose lease lapses and is renewed, and a private channel
// whose access is taken and given back, notify nothing a second time. And
// from the eighth: a slow attachment download holds up neither the next
// message nor a reply. And from the ninth: nor a sign-in (its event polls
// and a new message come within 3 s), and two tabs of one profile download
// each file once.
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/unread.mjs [--binary path]
import assert from 'node:assert/strict';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, click, retryingApi } from './util.mjs';

const binaryArg = process.argv.indexOf('--binary');

// Event-driven waits: poll a condition on the page (or the host), never sleep.
const { until, waitFor } = poller(50);
const key = (b, k, opts = {}, target = 'document.activeElement') =>
  b.evaluate(`${target}.dispatchEvent(new KeyboardEvent('keydown', { key: ${JSON.stringify(k)}, bubbles: true, cancelable: true, ...${JSON.stringify(opts)} })); void 0`);
const size = (b, width, height, mobile = false) => b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
const post = (text) => `[...document.querySelectorAll('#feed .post')].find((p) => p.textContent.includes(${JSON.stringify(text)}))`;
// A sidebar row as the reader sees it: a channel's, or a DM's in the inbox.
const sideRow = (id) => `document.querySelector(':is(#channels, #inbox-list) button[data-id="${id}"]')`;
const row = (b, id) => b.evaluate(`(() => {
  const r = ${sideRow(id)};
  if (!r) return null;
  return { bold: r.classList.contains('has-unread'), muted: r.classList.contains('is-muted'), label: r.querySelector('.channel-muted')?.textContent ?? null,
    badge: r.querySelector('.channel-badge')?.textContent ?? null, said: r.querySelector('.channel-state')?.textContent ?? '' };
})()`);
const rowIs = (id, js) => `(() => { const r = ${sideRow(id)}; return !!r && (${js}); })()`;
// A condition that should come true; false (a failed check) if it does not.
const settles = (b, js, ms = 5000) => waitFor(b, 'settle', js, ms).then(() => true, () => false);
const noCount = (id) => `(() => { const r = ${sideRow(id)}; return !r || (!r.classList.contains('has-unread') && !r.querySelector('.channel-badge')); })()`;
const menuOpen = `${q('#notify-menu')}.matches(':popover-open')`;
const contextMenu = (id, x, y) => `${sideRow(id)}.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: ${x}, clientY: ${y} })); void 0`;
const rail = (b) => b.evaluate(`(() => { const d = ${q('#rail-dm-badge')}, t = document.querySelector('#server-list [data-local-server] .badge'); return { dms: d.hidden ? 0 : d.textContent, mentions: t ? t.textContent : 0 }; })()`);
const fakeMic = `Object.defineProperty(navigator.mediaDevices,'getUserMedia',{value:async()=>{
  const c=new AudioContext(),o=c.createOscillator(),g=c.createGain(),d=c.createMediaStreamDestination();
  g.gain.value=0;o.connect(g);g.connect(d);o.start();return d.stream;}});`;

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, binary: binaryArg > 0 ? process.argv[binaryArg + 1] : undefined, log: () => {} });
const browsers = [];
const hostApi = retryingApi(h);
const ch = h.channels;
const readOf = async (who, id) => (await hostApi(who, 'history', { op: 'read_state', channel_ids: [id] })).read[0] ?? null;
let sent = 0;
const say = (who, id, body) => hostApi(who, 'history', { op: 'send_message', channel_id: id, client_message_id: 'unread-' + process.pid + '-' + ++sent, body, upload_ids: [] });
async function open(label, who, { focus = true, width = 1440, height = 900 } = {}) {
  const b = await launchBrowser({ label: 'unread-' + label, disableGpu: true });
  browsers.push(b);
  await size(b, width, height);
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: fakeMic });
  // A device in the background never reads (the reading rule needs focus).
  if (!focus) await b.send('Page.addScriptToEvaluateOnNewDocument', { source: 'document.hasFocus = () => false;' });
  // Every noise:read and noise:unread the page fires, for the checks below.
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: `window.reads = []; window.unreadSeen = []; window.notifies = []; window.synced = [];
    addEventListener('noise:read', (e) => reads.push(e.detail)); addEventListener('noise:unread', (e) => unreadSeen.push(e.detail));
    addEventListener('noise:notify', (e) => notifies.push(e.detail)); addEventListener('noise:synced', (e) => synced.push(e.detail.channel));` });
  await b.navigate(h.signInUrl(who));
  await waitFor(b, label + ' signed in', "!document.querySelector('#panes').hidden && !!document.querySelector('#channels button[data-id]') && !!document.querySelector('#channels .channel-badge, #channels .has-unread')", 30000);
  return b;
}

const results = [];
const check = (name, ok, detail = '') => { results.push([name, ok]); console.log((ok ? 'ok   ' : 'FAIL ') + name + (ok ? '' : ' ' + detail)); };
try {
  // Both devices stay live and keep receiving read states.
  const B = await open('B', 'jamie', { focus: false });
  const A = await open('A', 'jamie');
  assert.equal(await B.evaluate("document.querySelector('#voice-transfer').hidden"), true, 'idle devices have no transfer prompt');
  // B shows #announcements (its own message, muted), so its other rows count.
  await click(B, `#channels button[data-id="${ch.announcements}"]`);

  // Seeded: #clips unread, #dev-builds with two @Jamie mentions, #lfg read,
  // #announcements muted, Mara's DM unread.
  for (const [name, b] of [['A', A], ['B', B]]) {
    assert.deepEqual(await row(b, ch.clips), { bold: true, muted: false, label: null, badge: null, said: ', unread' }, name + ' #clips');
    assert.deepEqual(await row(b, ch.devBuilds), { bold: true, muted: false, label: null, badge: '2', said: ', 2 mentions' }, name + ' #dev-builds');
    assert.deepEqual(await row(b, ch.lfg), { bold: false, muted: false, label: null, badge: null, said: '' }, name + ' #lfg');
    assert.deepEqual(await row(b, ch.announcements), { bold: false, muted: true, label: 'muted', badge: null, said: ', muted' }, name + ' #announcements');
    await waitFor(b, name + ' rail', `${q('#rail-dm-badge')}.textContent === '1' && document.querySelector('#server-list [aria-current] .badge')?.textContent === '2'`);
  }
  check('seeded unread, mention and muted rows and the rail on both devices', true);

  // 1. Reading #clips on A clears it on B within 2 s.
  const t0 = Date.now();
  await click(A, `#channels button[data-id="${ch.clips}"]`);
  await waitFor(A, 'A read #clips', `window.reads.some((r) => r.channel_id === ${ch.clips})`);
  await waitFor(B, 'B clears #clips', rowIs(ch.clips, "!r.classList.contains('has-unread')"), 5000);
  const cleared = Date.now() - t0;
  check('reading on A clears the count on B within 2 s (' + cleared + ' ms)', cleared < 2000, cleared + ' ms');
  assert.equal((await readOf('jamie', ch.clips)).unread, 0);

  // 2. Dismissing never reads. A drawer closed with Esc at phone width, with
  // a message waiting in the open channel and the window in the background
  // (so only a forced read could move the marker, and Esc forces one when
  // it is not closing something).
  await click(A, `#channels button[data-id="${ch.general}"]`);
  await waitFor(A, 'A on #general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  await A.evaluate('window.realHasFocus = document.hasFocus; document.hasFocus = () => false; window.reads.length = 0; void 0');
  const waiting = await say('theo', ch.general, 'still there @Jamie? (drawer check)');
  await waitFor(A, 'message shown', `!!${post('drawer check')}`);
  const markBefore = (await readOf('jamie', ch.general)).last_read_seq;
  assert.ok(markBefore < waiting.message.seq);
  await size(A, 390, 844, true);
  await waitFor(A, 'phone layout', "document.body.dataset.layout === 'phone'");
  await click(A, '#nav-toggle');
  await waitFor(A, 'drawer open', "document.body.dataset.navOpen === 'true'");
  await key(A, 'Escape', {}, 'document.body');
  await waitFor(A, 'drawer closed', "document.body.dataset.navOpen === 'false'");
  const drawerReads = await A.evaluate('window.reads.length');
  check('Esc that closes a drawer marks nothing read', drawerReads === 0 && (await readOf('jamie', ch.general)).last_read_seq === markBefore, JSON.stringify(await A.evaluate('window.reads')));
  await size(A, 1440, 900);
  await waitFor(A, 'wide again', "document.body.dataset.layout === 'wide'");
  await A.evaluate('document.hasFocus = window.realHasFocus; void 0');

  // A voice room's chat, closed, reads nothing; open, it reads; closing it
  // reads nothing either.
  await click(A, `#voice-room-${ch.lounge} [data-action=join-voice]`);
  await waitFor(A, 'in the Lounge', `!${q('#voice-chat-toggle')}.hidden && ${q('#voice-chat-toggle')}.getAttribute('aria-pressed') === 'false'`, 20000);
  await A.evaluate('window.reads.length = 0; void 0');
  const roomMsg = await say('theo', ch.lounge, 'room chat while the pane is closed');
  await waitFor(A, 'Lounge row bold while its chat is closed', rowIs(ch.lounge, "r.classList.contains('has-unread')"));
  check('a closed voice room chat stays unread', (await A.evaluate('window.reads.length')) === 0 && (await readOf('jamie', ch.lounge)).last_read_seq < roomMsg.message.seq);
  await click(A, '#voice-chat-toggle');
  await until('room chat read once open', async () => (await readOf('jamie', ch.lounge)).last_read_seq >= roomMsg.message.seq);
  await waitFor(B, 'B clears the Lounge', rowIs(ch.lounge, "!r.classList.contains('has-unread')"));
  await A.evaluate('document.hasFocus = () => false; window.reads.length = 0; void 0');
  const roomLater = await say('theo', ch.lounge, 'room chat while you look away');
  await waitFor(A, 'shown in the open chat', `!!${post('while you look away')}`);
  await click(A, '#voice-chat-close');
  await waitFor(A, 'chat closed', `${q('#voice-chat-toggle')}.getAttribute('aria-pressed') === 'false'`);
  await A.evaluate('document.hasFocus = window.realHasFocus; void 0');
  const closedReads = await A.evaluate('window.reads.length');
  check('closing a voice room chat marks nothing read', closedReads === 0 && (await readOf('jamie', ch.lounge)).last_read_seq < roomLater.message.seq, String(closedReads));
  await waitFor(A, 'Lounge bold again', rowIs(ch.lounge, "r.classList.contains('has-unread')"));
  // The Chat button's dot is the host's read state: read elsewhere, it goes.
  const roomUnseen = await say('theo', ch.lounge, 'room chat for the dot');
  const dotLit = await settles(A, `!${q('#voice-chat-unread')}.hidden`);
  await hostApi('jamie', 'history', { op: 'mark_read', channel_id: ch.lounge, seq: roomUnseen.message.seq });
  await waitFor(A, 'the Lounge read elsewhere', rowIs(ch.lounge, "!r.classList.contains('has-unread')"));
  const dotGone = await settles(A, `${q('#voice-chat-unread')}.hidden`);
  check('the voice chat dot follows the host read state (lit, then read elsewhere)', dotLit && dotGone, JSON.stringify({ dotLit, dotGone }));

  // 3. Mentions: only outside code, never one's own, following edits and deletes.
  await click(A, `#channels button[data-id="${ch.general}"]`);
  await waitFor(A, 'A on #general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  const plain = await say('theo', ch.lfg, '@Jamie starfall at 21:00?');
  const coded = await say('theo', ch.lfg, 'type `@Jamie` in the box');
  await say('jamie', ch.lfg, 'note to self @Jamie');
  for (const [name, b] of [['A', A], ['B', B]])
    await waitFor(b, name + ' #lfg: one mention', rowIs(ch.lfg, `r.querySelector('.channel-badge')?.textContent === '1'`));
  check('a mention in code and one of your own do not count (A and B)', true);
  await hostApi('theo', 'history', { op: 'edit_message', channel_id: ch.lfg, message_id: coded.message.message_id, body: 'type @Jamie in the box' });
  await waitFor(A, 'an edit adds a mention', rowIs(ch.lfg, `r.querySelector('.channel-badge')?.textContent === '2'`));
  await hostApi('theo', 'history', { op: 'delete_message', channel_id: ch.lfg, message_id: plain.message.message_id });
  for (const [name, b] of [['A', A], ['B', B]])
    await waitFor(b, name + ': a delete takes it away', rowIs(ch.lfg, `r.querySelector('.channel-badge')?.textContent === '1'`));
  await waitFor(A, 'rail mentions: dev-builds 2 + lfg 1', `document.querySelector('#server-list [aria-current] .badge')?.textContent === '3'`);
  check('edits add and deletes remove mentions; the rail sums them', true);

  // 4. Levels and mute from the menu (keyboard and context menu), on both
  // devices and after a reload.
  await A.evaluate(`${q('#channels')}.querySelector('button[data-id="${ch.lfg}"]').dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 200, clientY: 300 })); void 0`);
  await waitFor(A, 'menu from the row', `${q('#notify-menu')}.matches(':popover-open')`);
  assert.equal(await A.evaluate(`${q('#notify-menu [data-key=mute]')}.textContent`), 'Mute');
  await A.evaluate(`${q('#notify-menu [data-key=levels]')}.focus(); void 0`);
  await key(A, 'ArrowRight');
  const menu = await A.evaluate(`(() => { const m = ${q('#notify-menu')}; return { role: m.getAttribute('role'), label: m.getAttribute('aria-label'), head: m.querySelector('strong').textContent,
    radios: [...m.querySelectorAll('[role=menuitemradio]')].map((x) => [x.textContent, x.getAttribute('aria-checked')]), focus: document.activeElement.textContent,
    mute: m.querySelector('[aria-haspopup]')?.textContent, foot: m.querySelector('.menu-foot')?.textContent }; })()`);
  assert.deepEqual(menu, { role: 'menu', label: 'Notifications for #lfg', head: 'Notifications for #lfg', radios: [['All messages (default)', 'true'], ['Only @mentions', 'false'], ['Nothing', 'false']], focus: 'All messages (default)' });
  await key(A, 'ArrowDown');
  await key(A, 'ArrowDown');
  assert.equal(await A.evaluate('document.activeElement.textContent'), 'Nothing');
  await A.evaluate('document.activeElement.click(); void 0');
  for (const [name, b] of [['A', A], ['B', B]])
    await waitFor(b, name + ': nothing hides the mention', rowIs(ch.lfg, "!r.querySelector('.channel-badge') && !r.classList.contains('has-unread')"));
  assert.equal((await readOf('jamie', ch.lfg)).level, 'nothing');
  check('level Nothing hides the badge on both devices', true);
  // Only @mentions on #clips: a plain message stays quiet, a mention shows.
  await hostApi('jamie', 'history', { op: 'set_notifications', channel_id: ch.clips, level: 'mentions' });
  await say('rik', ch.clips, 'new clip, no ping');
  await until('host counts the clip', async () => (await readOf('jamie', ch.clips)).unread === 1);
  await waitFor(A, 'only mentions: still quiet', rowIs(ch.clips, "!r.classList.contains('has-unread')"));
  await say('rik', ch.clips, '@Jamie this one is for you');
  for (const [name, b] of [['A', A], ['B', B]])
    await waitFor(b, name + ': only mentions: bold with a count', rowIs(ch.clips, "r.classList.contains('has-unread') && r.querySelector('.channel-badge')?.textContent === '1'"));
  check('Only @mentions: bold and counted for a mention only', true);
  // Opened near the bottom of the window, the durations stay on screen,
  // and the menu has the mockup's width.
  await A.evaluate(contextMenu(ch.general, 200, 880));
  await waitFor(A, 'menu near the bottom', menuOpen);
  await A.evaluate(`[...${q('#notify-menu')}.querySelectorAll('button')].find((x) => x.hasAttribute('aria-haspopup')).focus(); void 0`);
  await key(A, 'ArrowRight');
  await waitFor(A, 'durations near the bottom', `${q('#notify-menu strong')}.textContent === 'Mute #general'`);
  // Layout boxes (offset*), not the opening animation's scaled one.
  const box = await A.evaluate(`(() => { const m = ${q('#notify-menu')}; return { top: m.offsetTop, bottom: m.offsetTop + m.offsetHeight, width: m.offsetWidth, vh: innerHeight }; })()`);
  check('the mute durations stay inside the viewport; the menu is 320 px wide', box.top >= 8 && box.bottom <= box.vh - 8 && box.width === 320, JSON.stringify(box));
  await A.evaluate(`${q('#notify-menu')}.hidePopover(); void 0`);
  // Mute #dev-builds for an hour from the channel menu, by keyboard (looking
  // away, so opening it reads nothing).
  await A.evaluate('document.hasFocus = () => false; void 0');
  await click(A, `#channels button[data-id="${ch.devBuilds}"]`);
  await waitFor(A, 'A on #dev-builds', `${q('#message')}.getAttribute('aria-label') === 'Message #dev-builds'`);
  assert.equal(await A.evaluate(`${q('#head-notifications')}.checkVisibility()`), false);
  await A.evaluate(`${sideRow(ch.devBuilds)}.focus(); ${contextMenu(ch.devBuilds, 200, 300)}`);
  await waitFor(A, 'channel menu', menuOpen);
  await A.evaluate(`[...${q('#notify-menu')}.querySelectorAll('button')].find((x) => x.hasAttribute('aria-haspopup')).focus(); void 0`);
  await key(A, 'ArrowRight');
  await waitFor(A, 'durations', `${q('#notify-menu strong')}.textContent === 'Mute #dev-builds'`);
  const durations = await A.evaluate(`[...${q('#notify-menu')}.querySelectorAll('button')].map((x) => x.textContent)`);
  assert.deepEqual(durations, ['Back', 'For 15 minutes', 'For 1 hour', 'For 8 hours', 'For 24 hours', 'Until I turn it back on']);
  await A.evaluate(`[...${q('#notify-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'For 1 hour').click(); void 0`);
  await waitFor(A, 'menu closed, focus back on the row', `!${q('#notify-menu')}.matches(':popover-open') && document.activeElement === ${sideRow(ch.devBuilds)}`);
  await waitFor(A, 'muted bell visible', `${q('#head-notifications')}.checkVisibility()`);
  await A.evaluate(`${q('#head-notifications')}.focus(); ${q('#head-notifications')}.click(); void 0`);
  await waitFor(A, 'muted bell menu', `${menuOpen} && ${q('#head-notifications')}.getAttribute('aria-expanded') === 'true'`);
  await A.evaluate(`${q('#notify-menu')}.hidePopover(); void 0`);
  await waitFor(A, 'focus back on muted bell', `document.activeElement === ${q('#head-notifications')}`);
  await click(A, `#channels button[data-id="${ch.general}"]`);
  await A.evaluate('document.hasFocus = window.realHasFocus; void 0');
  for (const [name, b] of [['A', A], ['B', B]])
    await waitFor(b, name + ': #dev-builds muted, mentions still counted', rowIs(ch.devBuilds, "r.classList.contains('is-muted') && r.querySelector('.channel-muted')?.textContent === 'muted' && r.querySelector('.channel-badge')?.textContent === '2' && r.classList.contains('has-unread')"));
  const dev = await readOf('jamie', ch.devBuilds);
  check('a one-hour mute: labelled and dimmed, mentions still counted, on both devices', dev.muted && dev.mute_left_ms > 3_500_000, JSON.stringify(dev));
  // Muted with level Nothing: no badge, no bold.
  await hostApi('jamie', 'history', { op: 'set_notifications', channel_id: ch.devBuilds, level: 'nothing' });
  await waitFor(B, 'muted + nothing on B', rowIs(ch.devBuilds, "r.classList.contains('is-muted') && !r.classList.contains('has-unread') && !r.querySelector('.channel-badge')"));
  // A reload keeps it all (it is the host's).
  await A.navigate(h.signInUrl('jamie'));
  await waitFor(A, 'reloaded', "!document.querySelector('#panes').hidden && !!document.querySelector('#channels .is-muted')", 30000);
  for (const [id, js] of [[ch.devBuilds, "r.classList.contains('is-muted') && !r.querySelector('.channel-badge')"], [ch.lfg, "!r.querySelector('.channel-badge')"], [ch.clips, "r.querySelector('.channel-badge')?.textContent === '1'"]])
    await waitFor(A, 'after reload ' + id, rowIs(id, js));
  check('levels and mutes survive a reload', true);
  await hostApi('jamie', 'history', { op: 'set_notifications', channel_id: ch.devBuilds, mute: 'off', level: 'default' });
  for (const [name, b] of [['A', A], ['B', B]])
    await waitFor(b, name + ': unmuted', rowIs(ch.devBuilds, "!r.classList.contains('is-muted') && r.querySelector('.channel-badge')?.textContent === '2'"));

  // 5. The rail's DM badge counts unread DMs.
  await waitFor(A, 'reloaded A has no call', `${q('#voice-transfer')}?.hidden === true`);
  // A page notifies only once its first refresh after the load has run
  // (before that every count is the saved view's). That refresh is the only
  // one that marks the sync time, so its mark is the readiness signal.
  await waitFor(A, 'reloaded A finished its first refresh', `!!(${q('#menu-refresh')}.dataset.synced || ${q('#menu-refresh')}.dataset.partial)`, 20000);
  const rikDm = (await hostApi('rik', 'account', { op: 'open_dm', member_id: h.members.jamie.member_id })).channel_id;
  await say('rik', rikDm, 'got a minute?');
  await waitFor(A, 'two unread DMs', `${q('#rail-dm-badge')}.textContent === '2' && ${q('#rail-dms')}.classList.contains('unread')`, 20000);
  const firstDm = await settles(A, `window.notifies.some((n) => n.channel_id === ${rikDm} && n.dm && n.kind === 'message')`);
  check('the first message of a new DM fires noise:notify', firstDm, JSON.stringify(await A.evaluate('window.notifies')));
  const mara = (await hostApi('mara', 'account', { op: 'open_dm', member_id: h.members.jamie.member_id })).channel_id;
  // DMs live in the inbox, not under the channels: the rail's mark opens it
  // over the current chat, and its row opens the conversation.
  check('DMs are not listed under the channels', await A.evaluate(`!${q('#channels')}.querySelector('button[data-id="${mara}"]')`));
  await click(A, '#rail-dms');
  await waitFor(A, 'the inbox open', `${q('#inbox')}.checkVisibility() && !${q('#channels')}.checkVisibility() && ${q('#rail-dms')}.getAttribute('aria-current') === 'page'`);
  await waitFor(A, 'Mara’s DM bold in the inbox', rowIs(mara, "r.classList.contains('has-unread')"));
  await click(A, `#inbox-list button[data-id="${mara}"]`);
  await waitFor(A, 'Mara’s DM selected in the inbox', rowIs(mara, "r.getAttribute('aria-current') === 'page'") + ` && ${q('#inbox')}.checkVisibility()`);
  await waitFor(A, 'one unread DM left', `${q('#rail-dm-badge')}.textContent === '1'`);
  await until('Mara’s DM read on the host', async () => (await readOf('jamie', mara)).unread === 0);
  const last = await A.evaluate('window.unreadSeen.at(-1)');
  check('the DM badge counts unread DMs; noise:unread carries real numbers', last.dms === 1 && last.mentions >= 1, JSON.stringify(last));

  // 6. The unread bar's Mark read moves the host marker; B follows.
  await click(A, `#channels button[data-id="${ch.general}"]`);
  await waitFor(A, 'A on #general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  check('opening a channel goes back to the channel list', await A.evaluate(`${q('#inbox')}.hidden && ${q('#channels')}.checkVisibility() && !${q('#rail-dms')}.hasAttribute('aria-current')`));
  await A.evaluate('document.hasFocus = () => false; void 0');
  // Consecutive posts collapse into short rows. Leave enough scroll range
  // to move the first unread completely above the feed.
  for (let i = 1; i <= 16; i++) await say('theo', ch.general, 'unread bar line ' + i + ' with some length to scroll past');
  await waitFor(A, 'all unread lines and the divider rendered', `!!${post('unread bar line 1 ')} && !!${post('unread bar line 16')} && !!${q('#feed .newline')}`);
  await size(A, 1440, 340);
  await A.evaluate('new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done(true))))');
  await A.evaluate(`(() => { const f = ${q('#feed')}, first = ${post('unread bar line 1 ')}; f.scrollTop += first.getBoundingClientRect().bottom - f.getBoundingClientRect().top + 8; f.dispatchEvent(new Event('scroll')); })()`);
  await waitFor(A, 'unread bar', `!${q('#unread-bar')}.hidden`);
  await waitFor(B, 'B: #general bold', rowIs(ch.general, "r.classList.contains('has-unread')"));
  await click(A, '#unread-read');
  const latest = (await readOf('jamie', ch.general)).latest_seq;
  await until('host marker at the latest', async () => (await readOf('jamie', ch.general)).last_read_seq === latest);
  await waitFor(B, 'B: #general read', rowIs(ch.general, "!r.classList.contains('has-unread')"));
  await waitFor(A, 'A cleared the unread bar and divider', `${q('#unread-bar')}.hidden && !${q('#feed .newline')}`);
  check('Mark read on the unread bar moves the host marker and clears B', true);
  await size(A, 1440, 900);

  // 7. Esc with something open over the feed closes that and does nothing
  // else, wherever focus is: a real Esc key (CDP, so the browser's own
  // close handling runs), focus on an author's name outside the popover, a
  // message waiting that arrived while it was open, the window in the
  // background (only Esc's forced read could move the marker). The profile
  // card, the notification menu from the bell and from a channel row's
  // context menu, a message's More menu, the emoji picker, the Unsent
  // dialog. With nothing open, the same Esc reads (the control).
  const realEsc = async (b) => {
    for (const type of ['rawKeyDown', 'keyUp']) await b.send('Input.dispatchKeyEvent', { type, key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 });
  };
  const author = `[...document.querySelectorAll('#feed .post-who')].pop()`;
  const focusAuthor = `${author}.focus({ preventScroll: true }); document.activeElement === ${author}`;
  const overlays = [
    ['the profile card', `${author}.click()`, `${q('#member-card')}.matches(':popover-open')`],
    ['the notification menu (bell)', `${q('#head-notifications')}.click()`, menuOpen],
    ['the notification menu (channel row context menu)', contextMenu(ch.general, 120, 200), menuOpen],
    ['a message\'s More menu', `${author}.closest('.post').querySelector('.hovbar [aria-label=More]').click()`, `${q('#message-menu')}.matches(':popover-open')`],
    ['the emoji picker', `${q('#emoji-btn')}.click()`, `${q('#emoji-popover')}.matches(':popover-open')`],
    // Opened as a reader would, on a real unsent item, by the composer's
    // Unsent button. (Noise never shows the list empty: the next refresh
    // closes an empty one, so an empty showModal() tested nothing.)
    ['the Unsent dialog', `${q('#unsent-open')}.click()`, `${q('#unsent-dialog')}.open && !!${q('#unsent-list .unsent-item')}`, unsentItem],
  ];
  // An attachment the host refuses (a control character in its name)
  // leaves its message unsent.
  async function unsentItem() {
    await A.evaluate(`(() => {
      const input = ${q('#attach-files')}, dt = new DataTransfer();
      dt.items.add(new File(['abc'], 'bad\\u0001name.txt', { type: 'text/plain' }));
      input.files = dt.files;
      input.dispatchEvent(new Event('change'));
    })()`);
    await waitFor(A, 'file attached', `${q('#draft-files')}.textContent.includes('name.txt')`);
    await A.evaluate(`(() => { const m = ${q('#message')}; m.focus(); m.value = 'left unsent'; m.dispatchEvent(new Event('input', { bubbles: true })); })()`);
    await key(A, 'Enter', {}, q('#message'));
    await waitFor(A, 'an unsent item', `!${q('#unsent-open')}.hidden && !!${post('left unsent')}?.querySelector('.sst.is-err')`, 30000);
  }
  const escapes = [];
  for (const [name, openIt, isOpen, setup] of overlays) {
    await setup?.();
    await A.evaluate('window.reads.length = 0; void 0');
    await A.evaluate(`${openIt}; void 0`);
    await waitFor(A, name + ' open', isOpen);
    const msg = await say('theo', ch.general, 'arrives over ' + name);
    await waitFor(A, 'shown under ' + name, `!!${post('arrives over ' + name)}`);
    const focused = await A.evaluate(focusAuthor);
    const stillOpen = await A.evaluate(isOpen);
    await realEsc(A);
    await waitFor(A, name + ' closed by Esc', `!(${isOpen})`);
    // Esc's read would be synchronous (noise:read) in the same key event.
    const reads = await A.evaluate('window.reads.length');
    const marker = (await readOf('jamie', ch.general)).last_read_seq;
    escapes.push({ name, focused: modal(name) || focused, stillOpen, reads, unread: marker < msg.message.seq });
  }
  function modal(name) { return name.includes('dialog'); }
  check('Esc with an overlay open (card, menus, picker, dialog) closes it and reads nothing, focus on the author outside it',
    escapes.every((x) => x.focused && x.stillOpen && x.reads === 0 && x.unread), JSON.stringify(escapes));
  // The unsent item goes (Discard, confirmed): what follows starts clean.
  await A.evaluate(`${q('#unsent-open')}.click(); void 0`);
  await waitFor(A, 'unsent list again', `${q('#unsent-dialog')}.open && !!${q('#unsent-list [data-recover="discard"]')}`);
  await click(A, '#unsent-list [data-recover="discard"]');
  await waitFor(A, 'confirm discard', `${q('#unsent-confirm')}.open`);
  await click(A, '#unsent-apply');
  await waitFor(A, 'unsent item discarded', `${q('#unsent-open')}.hidden && !${q('#unsent-dialog')}.open && !${post('left unsent')}`);
  // In the composer, replying, with the emoji picker open: Esc closes the
  // picker and keeps the reply; the next Esc cancels the reply. Neither reads.
  await A.evaluate(`${author}.closest('.post').querySelector('.hovbar [aria-label=Reply]').click(); void 0`);
  await waitFor(A, 'replying', `!${q('#reply-bar')}.hidden`);
  await A.evaluate(`${q('#emoji-btn')}.click(); void 0`);
  await waitFor(A, 'picker open over the reply', `${q('#emoji-popover')}.matches(':popover-open')`);
  await A.evaluate(`window.reads.length = 0; ${q('#message')}.focus(); void 0`);
  await realEsc(A);
  await waitFor(A, 'picker closed by Esc', `!${q('#emoji-popover')}.matches(':popover-open')`);
  const kept = await A.evaluate(`!${q('#reply-bar')}.hidden && document.activeElement === ${q('#message')}`);
  await realEsc(A);
  await waitFor(A, 'reply cancelled by the next Esc', `${q('#reply-bar')}.hidden`);
  check('in the composer, Esc closes the emoji picker and keeps the reply; the next Esc cancels the reply; nothing read', kept && (await A.evaluate('window.reads.length')) === 0, JSON.stringify({ kept, reads: await A.evaluate('window.reads') }));
  await A.evaluate(`window.reads.length = 0; ${focusAuthor}`);
  await realEsc(A);
  const latestNow = (await readOf('jamie', ch.general)).latest_seq;
  await until('Esc with nothing open reads', async () => (await readOf('jamie', ch.general)).last_read_seq >= latestNow);
  check('control: the same Esc with nothing open marks the channel read', (await A.evaluate('window.reads.length')) > 0);

  // 8. A dialog over the feed reads nothing, and closing it reads nothing
  // by itself; reading goes on once the reader is back at the feed (input,
  // or a message arriving while it can be read).
  await A.evaluate('delete document.hasFocus; void 0');
  const pinned = `(() => { const f = ${q('#feed')}; return f.scrollHeight - f.scrollTop - f.clientHeight < 4; })()`;
  await A.evaluate(`(() => { const f = ${q('#feed')}; f.scrollTop = f.scrollHeight; f.dispatchEvent(new Event('scroll')); })()`);
  await waitFor(A, '#general pinned to the bottom', pinned);
  // A state applied on A (each one publishes noise:unread).
  const nextState = async (send) => {
    const n = await A.evaluate('window.unreadSeen.length');
    await send();
    await waitFor(A, 'a state applied', `window.unreadSeen.length > ${n}`);
  };
  const settingsRound = async (label) => {
    await click(A, '#open-settings');
    await waitFor(A, 'Settings open', `${q('#settings-editor')}.open`);
    await A.evaluate('window.reads.length = 0; void 0');
    const behind = await say('theo', ch.general, label);
    await waitFor(A, 'shown behind Settings', `!!${post(label)}`);
    // A full event round while it stays open (a DM elsewhere).
    await nextState(() => say('mara', mara, 'elsewhere: ' + label));
    return behind;
  };
  const behind = await settingsRound('while Settings is open');
  const heldOpen = (await readOf('jamie', ch.general)).last_read_seq < behind.message.seq && (await A.evaluate('window.reads.length')) === 0;
  await A.evaluate(`${q('#settings-editor')}.close(); window.synced.length = 0; void 0`);
  await waitFor(A, 'Settings closed', `!${q('#settings-editor')}.open`);
  // After closing: a scroll and a refresh with a sync of #general.
  await A.evaluate(`${q('#feed')}.dispatchEvent(new Event('scroll')); window.dispatchEvent(new Event('noise:refresh')); void 0`);
  await waitFor(A, '#general synced after closing', `window.synced.includes(${ch.general})`, 20000);
  const heldClosed = (await readOf('jamie', ch.general)).last_read_seq < behind.message.seq && (await A.evaluate('window.reads.length')) === 0;
  check('a message arriving while Settings is open stays unread; closing it reads nothing', heldOpen && heldClosed, JSON.stringify({ heldOpen, heldClosed }));
  // Back at the feed: a click in it reads.
  await A.evaluate(`${q('#feed')}.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })); void 0`);
  await until('read once the reader is back', async () => (await readOf('jamie', ch.general)).last_read_seq >= behind.message.seq);
  // Or a message that arrives while it can be read.
  const behind2 = await settingsRound('Settings open again');
  await A.evaluate(`${q('#settings-editor')}.close(); void 0`);
  await waitFor(A, 'Settings closed again', `!${q('#settings-editor')}.open`);
  const after = await say('theo', ch.general, 'after Settings closed');
  await until('read on the next arrival', async () => (await readOf('jamie', ch.general)).last_read_seq >= after.message.seq);
  check('reading resumes after the dialog: on input, or on the next arrival', behind2.message.seq < after.message.seq);

  // 9. A timed mute that has ended leaves no timer behind (the page's clock
  // moves on two minutes; the host's has not).
  await A.evaluate(`window.muteTimers = 0; window.skew = 0;
    { const st = window.setTimeout; window.setTimeout = function (fn, ms, ...a) { if (String(new Error().stack).includes('scheduleMuteEnd')) window.muteTimers++; return st.call(this, fn, ms, ...a); }; }
    { const now = Date.now; Date.now = () => now() + window.skew; } void 0`);
  await hostApi('jamie', 'history', { op: 'set_notifications', channel_id: ch.lfg, mute: { minutes: 1 } });
  await waitFor(A, '#lfg muted for a minute', rowIs(ch.lfg, "r.classList.contains('is-muted')"));
  await A.evaluate('window.skew = 120000; window.muteTimers = 0; window.skewAt = performance.now(); void 0');
  await nextState(() => say('mara', mara, 'any new state reschedules the mute timer'));
  await waitFor(A, '#lfg mute over on this clock', rowIs(ch.lfg, "!r.classList.contains('is-muted')"));
  await waitFor(A, 'a second of page time', 'performance.now() - window.skewAt > 1000');
  const timers = await A.evaluate('window.muteTimers');
  check('an ended timed mute leaves no timer running', timers <= 1, timers + ' timers');
  await A.evaluate('window.skew = 0; void 0');
  await hostApi('jamie', 'history', { op: 'set_notifications', channel_id: ch.lfg, mute: 'off' });
  for (const b of [A, B]) await b.close().catch(() => {});
  browsers.length = 0;

  // 11. A third device of Jamie's in the background, on #general, for the
  // checks below. (#lfg at all messages again.)
  await hostApi('jamie', 'history', { op: 'set_notifications', channel_id: ch.lfg, level: 'all' });
  const G = await open('G', 'jamie', { focus: false });
  await click(G, `#channels button[data-id="${ch.general}"]`);
  await waitFor(G, 'G on #general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);

  // 12. An open notification menu follows the channel's state when it
  // changes elsewhere (the host, another device) and when a timed mute
  // runs out, with keyboard focus kept on the same item.
  await G.evaluate(`window.muteFns = []; window.skew = 0;
    { const st = window.setTimeout; window.setTimeout = function (fn, ms, ...a) { if (String(new Error().stack).includes('scheduleMuteEnd')) window.muteFns.push(fn); return st.call(this, fn, ms, ...a); }; }
    { const now = Date.now; Date.now = () => now() + window.skew; } void 0`);
  await until('G: the menu for #lfg', async () => { await G.evaluate(contextMenu(ch.lfg, 200, 300)); return G.evaluate(menuOpen); });
  const menuItem = (text) => `[...${q('#notify-menu')}.querySelectorAll('button')].find((x) => x.textContent.startsWith(${JSON.stringify(text)}))`;
  const focusedIs = (text) => `document.activeElement?.closest('#notify-menu') && document.activeElement.textContent.startsWith(${JSON.stringify(text)})`;
  await G.evaluate(`${menuItem('Notifications')}.click(); ${menuItem('Only @mentions')}.focus(); void 0`);
  await hostApi('jamie', 'history', { op: 'set_notifications', channel_id: ch.lfg, level: 'mentions' });
  const levelShown = await settles(G, `${menuOpen} && ${menuItem('Only @mentions')}?.getAttribute('aria-checked') === 'true' && ${menuItem('All messages')}?.getAttribute('aria-checked') === 'false' && ${focusedIs('Only @mentions')}`);
  await G.evaluate(`${menuItem('Back')}.click(); ${menuItem('Mute')}.focus(); void 0`);
  await hostApi('jamie', 'history', { op: 'set_notifications', channel_id: ch.lfg, mute: { minutes: 1 } });
  const mutedShown = await settles(G, `${menuOpen} && !!${menuItem('Unmute #lfg')} && !${menuItem('Mute')} && ${focusedIs('Unmute #lfg')}`);
  // The minute is up on this page's clock, and the mute timer fires.
  await G.evaluate('window.skew = 120000; for (const fn of window.muteFns.splice(0)) fn(); void 0');
  const endedShown = await settles(G, `${menuOpen} && !!${menuItem('Mute')} && !${menuItem('Unmute #')} && ${focusedIs('Mute')}`);
  check('an open notification menu follows a level and a mute set elsewhere and a mute running out, focus kept', levelShown && mutedShown && endedShown, JSON.stringify({ levelShown, mutedShown, endedShown, menu: await G.evaluate(`${q('#notify-menu')}.textContent`) }));
  await G.evaluate(`window.skew = 0; ${q('#notify-menu')}.hidePopover(); void 0`);
  await hostApi('jamie', 'history', { op: 'set_notifications', channel_id: ch.lfg, level: 'all', mute: 'off' });

  // 13. Past the cap: 101 mentions of Jamie in #clips (the count shows
  // 99+ and stays at the host's 100), at level all; the next mention and
  // the next message still notify.
  await hostApi('jamie', 'history', { op: 'set_notifications', channel_id: ch.clips, level: 'all' });
  for (let i = 0; i < 101; i++) await say('mara', ch.clips, '@Jamie cap ' + i);
  await waitFor(G, '#clips at the cap', rowIs(ch.clips, "r.querySelector('.channel-badge')?.textContent === '99+'"), 20000);
  await until('#clips counts capped', async () => (await readOf('jamie', ch.clips)).mentions === 100);
  await G.evaluate('window.notifies.length = 0; void 0');
  await say('mara', ch.clips, '@Jamie one past the cap');
  const pastMention = await settles(G, `window.notifies.some((n) => n.channel_id === ${ch.clips} && n.kind === 'mention')`);
  await G.evaluate('window.notifies.length = 0; void 0');
  await say('mara', ch.clips, 'a plain one past the cap');
  const pastMessage = await settles(G, `window.notifies.some((n) => n.channel_id === ${ch.clips} && n.kind === 'message')`);
  check('past the 100-mention cap, a new mention and a new message still notify', pastMention && pastMessage, JSON.stringify({ pastMention, pastMessage, notifies: await G.evaluate('window.notifies') }));

  // 14. Replies held on their way in (the request goes out, its answer
  // waits): chat events, or channel lists. Each held one is released by
  // index; `parsed` lists those the page has read.
  await G.evaluate(`(() => {
    const real = window.fetch;
    window.hold = { events: false, lists: false };
    window.held = { events: [], lists: [] };
    window.parsed = { events: [], lists: [] };
    window.fetch = function (url, init) {
      let req;
      try { req = JSON.parse(init?.body || '{}').request; } catch {}
      const kind = req?.area === 'events' ? 'events' : req?.area === 'account' && req?.command?.op === 'list_channels' ? 'lists' : null;
      if (!kind || !window.hold[kind]) return real.call(this, url, init);
      const at = window.held[kind].length;
      const reply = real.call(this, url, init).then((r) => {
        const json = r.json.bind(r);
        r.json = () => json().then((d) => { window.parsed[kind].push(at); return d; });
        return r;
      });
      return new Promise((go) => window.held[kind].push(() => go(reply)));
    };
  })()`);
  const release = (kind, at) => G.evaluate(`window.held.${kind}[${at}](); void 0`);
  const mentionsOf = async () => (await readOf('jamie', ch.lfg)).mentions;
  // (a) The list first: the chat event is held while a refresh's list
  // paints the new mention; released, the event changes nothing more.
  await G.evaluate('window.notifies.length = 0; window.hold.events = true; void 0');
  await waitFor(G, 'an event wait held', 'window.held.events.length > 0');
  const before = await mentionsOf();
  await say('theo', ch.lfg, '@Jamie list first');
  await until('the host counts it', async () => (await mentionsOf()) > before);
  await G.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
  await waitFor(G, 'the list paints the mention', rowIs(ch.lfg, `r.querySelector('.channel-badge')?.textContent === '${before + 1}'`));
  const byList = await G.evaluate('window.notifies.length');
  await G.evaluate('window.hold.events = false; void 0');
  await release('events', 0);
  await waitFor(G, 'the held event read', 'window.parsed.events.includes(0)');
  // Time for a second notification, if one were coming.
  await settles(G, `window.notifies.filter((n) => n.channel_id === ${ch.lfg}).length > 1`, 3000);
  const listFirst = await G.evaluate(`window.notifies.filter((n) => n.channel_id === ${ch.lfg}).length`);
  // (b) The event first: a refresh's list is held while the chat event
  // notifies; released, the list changes nothing more.
  await G.evaluate('window.notifies.length = 0; window.hold.lists = true; void 0');
  const before2 = await mentionsOf();
  await say('theo', ch.lfg, '@Jamie event first');
  await until('the host counts it', async () => (await mentionsOf()) > before2);
  await G.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
  await waitFor(G, 'a list held', 'window.held.lists.length > 0');
  await waitFor(G, 'the event notifies', `window.notifies.some((n) => n.channel_id === ${ch.lfg})`);
  await G.evaluate('window.hold.lists = false; void 0');
  const heldLists = await G.evaluate('window.held.lists.length');
  for (let i = 0; i < heldLists; i++) await release('lists', i);
  await waitFor(G, 'the held lists read', `window.parsed.lists.length === ${heldLists}`);
  await settles(G, `window.notifies.filter((n) => n.channel_id === ${ch.lfg}).length > 1`, 3000);
  const eventFirst = await G.evaluate(`window.notifies.filter((n) => n.channel_id === ${ch.lfg}).length`);
  check('a mention notifies once whether a channel list or its event shows it first', byList === 1 && listFirst === 1 && eventFirst === 1, JSON.stringify({ byList, listFirst, eventFirst }));

  // 15. Two channel lists in flight at once (a refresh's, and the access
  // check a second refresh request sends), the newer applied first: they
  // differ only in their read states' sample times, so the refresh draws
  // its sidebar (the new channel) on its own pass, before the follow-up
  // refresh's list comes back.
  await G.evaluate('window.hold.lists = true; window.held.lists = []; window.parsed.lists = []; void 0');
  const fresh = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'fresh-' + process.pid, kind: 'text', private: false })).channel_id;
  await waitFor(G, "the refresh's list held", 'window.held.lists.length >= 1');
  await G.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
  await waitFor(G, "the access check's list held", 'window.held.lists.length >= 2');
  await release('lists', 1);
  await waitFor(G, 'the newer list read', 'window.parsed.lists.includes(1)');
  await release('lists', 0);
  await waitFor(G, 'the older list read', 'window.parsed.lists.includes(0)');
  // The follow-up refresh's list is held: what shows now, the first pass drew.
  await waitFor(G, "the follow-up refresh's list held", 'window.held.lists.length >= 3', 30000);
  const drawnFirst = await G.evaluate(`!!${q('#channels')}.querySelector('button[data-id="${fresh}"]')`);
  await G.evaluate('window.hold.lists = false; for (const go of window.held.lists) go(); void 0');
  await waitFor(G, 'the new channel', `!!${q('#channels')}.querySelector('button[data-id="${fresh}"]')`);
  check('lists that differ only in sample times: the refresh draws the new channel on its own pass', drawnFirst, JSON.stringify({ drawnFirst }));

  // 16. A DM's lease lapses (the store's signal, as its sweep or another
  // tab of this profile sends it) while one message in it is unread and
  // notified; the next refresh's permission check renews it and its read
  // state comes back, the same message still unread: no second
  // notification. A new message then notifies once.
  const leaseDm = (await hostApi('rik', 'account', { op: 'open_dm', member_id: h.members.jamie.member_id })).channel_id;
  const dmNotifies = `window.notifies.filter((n) => n.channel_id === ${leaseDm}).length`;
  await G.evaluate(`window.notifies.length = 0; window.lapsed = []; window.readBack = 0;
    addEventListener('noise:invalidated', (e) => window.lapsed.push(e.detail));
    { const real = window.fetch; window.fetch = function (url, init) {
      let req; try { req = JSON.parse(init?.body || '{}').request; } catch {}
      const p = real.call(this, url, init);
      if (req?.area !== 'history' || req?.command?.op !== 'read_state' || !req.command.channel_ids?.includes(${leaseDm})) return p;
      return p.then((r) => { const json = r.json.bind(r); r.json = () => json().then((d) => { window.readBack++; return d; }); return r; });
    }; } void 0`);
  await say('rik', leaseDm, 'one before the lapse');
  await waitFor(G, 'the DM notifies', `${dmNotifies} === 1`);
  const unreadBefore = (await readOf('jamie', leaseDm)).unread;
  await G.evaluate(`new Promise((res) => { const r = indexedDB.open('noise-offline-v1'); r.onsuccess = () => { const t = r.result.transaction('profiles').objectStore('profiles').getAll();
    t.onsuccess = () => { for (const x of t.result) new BroadcastChannel('noise-rows-v1:' + x.p).postMessage({ p: x.p, invalidate: ${leaseDm}, reason: 'lease' }); res(); }; }; })`);
  await waitFor(G, 'the lease lapsed', `window.lapsed.some((d) => d.channel === ${leaseDm} && d.reason === 'lease')`);
  await G.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
  await waitFor(G, 'the renewed read state', 'window.readBack > 0', 30000);
  await settles(G, `${dmNotifies} > 1`, 3000);
  const afterRenewal = await G.evaluate(dmNotifies);
  const unreadAfter = (await readOf('jamie', leaseDm)).unread;
  await say('rik', leaseDm, 'one after the renewal');
  const newOne = await settles(G, `${dmNotifies} === 2`);
  check('a DM lease lapsed and renewed: its unread message does not notify again, a new one does', afterRenewal === 1 && unreadAfter === unreadBefore && newOne, JSON.stringify({ afterRenewal, unreadBefore, unreadAfter, newOne, notifies: await G.evaluate('window.notifies') }));

  // 17. A file arrives in #general by its event and its download is held
  // (every download_chunk waits): a plain message after it shows in the
  // feed, and a reply from this page reaches the host, while it waits. Then
  // the file comes in: once its download is answered, the store announces
  // the row (to this tab and the profile's others) and the feed draws it,
  // with no sync needed.
  await click(G, `#channels button[data-id="${ch.general}"]`);
  await waitFor(G, 'G on #general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  await G.evaluate(`{ const real = window.fetch; window.heldChunks = []; window.sentOk = [];
    const post = BroadcastChannel.prototype.postMessage;
    BroadcastChannel.prototype.postMessage = function (note) {
      if (this.name.startsWith('noise-rows-v1:') && note?.channel != null) window.afterRelease?.push('rows ' + note.channel + ' ' + (note.removed ? 'removed' : note.seqs?.length));
      return post.call(this, note);
    };
    window.fetch = function (url, init) {
      let req; try { req = JSON.parse(init?.body || '{}').request; } catch {}
      { const file = RegExp('/api/v1/attachments/[^/]+/([^/?]+)').exec(String(url?.url ?? url)); if (file) req = { area: 'history', command: { op: 'download_chunk', attachment_id: decodeURIComponent(file[1]), offset: 0 } }; }
      window.afterRelease?.push(req?.command?.op);
      if (req?.command?.op === 'download_chunk' && window.heldChunks)
        return new Promise((go) => window.heldChunks.push(go)).then(() => real.call(this, url, init))
          .then((r) => { window.afterRelease?.push('download answered'); return r; });
      const p = real.call(this, url, init);
      if (req?.command?.op !== 'send_message') return p;
      return p.then((r) => { const json = r.json.bind(r); r.json = () => json().then((d) => { if (d?.ok) window.sentOk.push(d.result?.message?.body); return d; }); return r; });
    }; } void 0`);
  const file = Buffer.from('slow file ' + process.pid);
  const staged = await hostApi('theo', 'history', { op: 'start_upload', channel_id: ch.general, client_upload_id: 'slow-' + process.pid, filename: 'slow.txt', content_type: 'text/plain', size_bytes: file.length, inline: false });
  await hostApi('theo', 'history', { op: 'upload_chunk', channel_id: ch.general, upload_id: staged.upload_id, offset: 0, data_b64: file.toString('base64') });
  await hostApi('theo', 'history', { op: 'send_message', channel_id: ch.general, client_message_id: 'slow-msg-' + process.pid, body: 'the file', upload_ids: [staged.upload_id] });
  await waitFor(G, 'the download held', 'window.heldChunks.length > 0');
  await say('theo', ch.general, 'text after the file');
  const textIn = await settles(G, `${q('#feed')}.textContent.includes('text after the file')`);
  await G.evaluate(`(() => { const m = ${q('#message')}; m.value = 'my reply while it loads'; m.dispatchEvent(new Event('input', { bubbles: true })); ${q('#compose-form')}.requestSubmit(); })()`);
  const replyOut = await settles(G, "window.sentOk.includes('my reply while it loads')");
  const stillHeld = await G.evaluate('window.heldChunks.length > 0');
  // The requests sent from the release until the file is drawn.
  await G.evaluate(`window.afterRelease = []; window.drawnAfter = null;
    new MutationObserver((_, o) => { if (${q('#feed a[download="slow.txt"]')}) { window.drawnAfter = [...window.afterRelease]; o.disconnect(); } })
      .observe(${q('#feed')}, { childList: true, subtree: true });
    { const go = window.heldChunks; window.heldChunks = null; for (const f of go) f(); } void 0`);
  const fileIn = await settles(G, 'window.drawnAfter !== null', 15000);
  const drawnAfter = await G.evaluate('window.drawnAfter');
  const landed = drawnAfter?.lastIndexOf('download answered') ?? -1;
  const byDownload = fileIn && landed >= 0 && drawnAfter.slice(landed).includes('rows ' + ch.general + ' 1');
  check('a held attachment download holds up neither the next message nor a reply; the file is drawn when it lands', textIn && replyOut && stillHeld && fileIn && byDownload, JSON.stringify({ textIn, replyOut, stillHeld, fileIn, drawnAfter }));

  // 18. Sign-in with a file still to download: a clean profile (Rik, a new
  // browser) whose #general holds slow.txt uncached, every download_chunk
  // held. The event polls start and another member's new message shows
  // within 3 s, while the download still waits (it is never awaited by the
  // sign-in, its refresh or the event loop).
  const heldFetch = `window.heldChunks = []; window.chunkLog = []; window.polls = 0;
    { const real = window.fetch;
      window.fetch = function (url, init) {
        let req; try { req = JSON.parse(init?.body || '{}').request; } catch {}
        { const file = RegExp('/api/v1/attachments/[^/]+/([^/?]+)').exec(String(url?.url ?? url)); if (file) req = { area: 'history', command: { op: 'download_chunk', attachment_id: decodeURIComponent(file[1]), offset: 0 } }; }
        if (req?.area === 'events' && req.command?.op === 'wait') window.polls++;
        if (req?.command?.op !== 'download_chunk') return real.call(this, url, init);
        window.chunkLog.push(req.command.attachment_id + '@' + req.command.offset);
        if (!window.heldChunks) return real.call(this, url, init);
        return new Promise((go) => window.heldChunks.push(go)).then(() => real.call(this, url, init));
      }; }`;
  const releaseChunks = '{ const go = window.heldChunks; window.heldChunks = null; for (const f of go || []) f(); } void 0';
  {
    const S = await launchBrowser({ label: 'unread-S', disableGpu: true });
    browsers.push(S);
    await size(S, 1440, 900);
    await S.send('Page.addScriptToEvaluateOnNewDocument', { source: heldFetch });
    await S.navigate(h.signInUrl('rik'));
    await waitFor(S, 'Rik signed in, a download held', `!document.querySelector('#panes').hidden && window.heldChunks.length > 0 && !!${q(`#channels button[data-id="${ch.general}"]`)}`, 30000);
    await click(S, `#channels button[data-id="${ch.general}"]`);
    await say('theo', ch.general, 'news while Rik signs in');
    const by = Date.now() + 3000;
    const polled = await settles(S, 'window.polls > 0', Math.max(100, by - Date.now()));
    const newsIn = await settles(S, `${q('#feed')}.textContent.includes('news while Rik signs in')`, Math.max(100, by - Date.now()));
    const stillHeld = await S.evaluate('window.heldChunks.length > 0');
    const polls = await S.evaluate('window.polls');
    await S.evaluate(releaseChunks);
    check('sign-in with a held download: event polls start and a new message shows within 3 s', polled && newsIn && stillHeld, JSON.stringify({ polled, polls, newsIn, stillHeld }));
    await S.close().catch(() => {});
  }

  // 19. Two tabs of one clean profile (Mara, a new browser) fetch each file
  // once: every download_chunk is held in both while the second tab signs
  // in, then released. No attachment is requested by both tabs (or twice by
  // one), and both draw slow.txt.
  {
    const T = await launchBrowser({ label: 'unread-T', disableGpu: true });
    browsers.push(T);
    await size(T, 1440, 900);
    await T.send('Page.addScriptToEvaluateOnNewDocument', { source: heldFetch });
    await T.navigate(h.signInUrl('mara'));
    await waitFor(T, 'Mara signed in, a download held', "!document.querySelector('#panes').hidden && window.heldChunks.length > 0", 30000);
    const { targetId } = await T.send('Target.createTarget', { url: 'about:blank', background: true }, { sessionId: null });
    const { sessionId } = await T.send('Target.attachToTarget', { targetId, flatten: true }, { sessionId: null });
    const tab = {
      evaluate: async (expression) => {
        const r = await T.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true, userGesture: true }, { sessionId });
        if (r.exceptionDetails) throw Error('[tab] ' + (r.exceptionDetails.exception?.description || r.exceptionDetails.text));
        return r.result?.value;
      },
    };
    await T.send('Page.enable', {}, { sessionId });
    await T.send('Page.addScriptToEvaluateOnNewDocument', { source: heldFetch }, { sessionId });
    await T.send('Page.navigate', { url: h.signInUrl('mara') }, { sessionId });
    await waitFor(tab, 'the second tab signed in', `!document.querySelector('#panes').hidden && !!${q(`#channels button[data-id="${ch.general}"]`)}`, 30000);
    // Its own backfill has had its turn: something held, or nothing left to it.
    await settles(tab, 'window.heldChunks.length > 0', 3000);
    for (const b of [T, tab]) await b.evaluate(releaseChunks);
    for (const b of [T, tab]) await click(b, `#channels button[data-id="${ch.general}"]`);
    const firstDraws = await settles(T, `!!${q('#feed a[download="slow.txt"]')}`, 15000);
    const secondDraws = await settles(tab, `!!${q('#feed a[download="slow.txt"]')}`, 15000);
    const logs = [await T.evaluate('window.chunkLog'), await tab.evaluate('window.chunkLog')];
    const all = logs.flat();
    const twice = all.filter((k, i) => all.indexOf(k) !== i);
    check('two tabs of one profile download each file once, and both show it', firstDraws && secondDraws && twice.length === 0 && all.length > 0, JSON.stringify({ firstDraws, secondDraws, twice, logs }));
    await T.send('Target.closeTarget', { targetId }, { sessionId: null }).catch(() => {});
    await T.close().catch(() => {});
  }
  await G.close().catch(() => {});
  browsers.length = 0;

  // 10. Jules loses Mods only with two devices open, E and F
  // with the channel's notification menu open: both drop its count, the
  // menu closes. Given back, both count it again; the store's lapsed-lease
  // signal then drops it.
  await say('jamie', ch.mods, '@Jules mods-only ping');
  const E = await open('E', 'jules', { focus: false });
  const F = await open('F', 'jules', { focus: false });
  assert.equal(await E.evaluate("document.querySelector('#voice-transfer').hidden"), true, 'idle devices have no transfer prompt');
  for (const [name, b] of [['E', E], ['F', F]])
    await waitFor(b, name + ': #Mods counted', rowIs(ch.mods, "r.querySelector('.channel-badge')?.textContent === '1'"));
  // A mention while F is open notifies once; taken away and given back,
  // nothing old notifies again (checked below), a new mention does.
  const modsNotifies = `window.notifies.filter((n) => n.channel_id === ${ch.mods}).length`;
  await say('jamie', ch.mods, '@Jules a second ping');
  await waitFor(F, 'F: the mention notifies', `${modsNotifies} === 1`);
  await waitFor(F, 'F: #Mods counted twice', rowIs(ch.mods, "r.querySelector('.channel-badge')?.textContent === '2'"));
  await until('F: the menu for Mods only', async () => { await F.evaluate(contextMenu(ch.mods, 200, 300)); return F.evaluate(menuOpen); });
  const modsRole = (await hostApi('jamie', 'account', { op: 'list_roles' })).roles.find((r) => r.name === 'Mods').role_id;
  await hostApi('jamie', 'account', { op: 'unassign_role', role_id: modsRole, member_id: h.members.jules.member_id });
  const menuGone = await settles(F, `!${menuOpen}`);
  const fDrop = await settles(F, noCount(ch.mods));
  const eDrop = await settles(E, noCount(ch.mods));
  check('access lost: the count goes on both devices and the open menu closes', menuGone && fDrop && eDrop, JSON.stringify({ menuGone, fDrop, eDrop }));
  await hostApi('jamie', 'account', { op: 'assign_role', role_id: modsRole, member_id: h.members.jules.member_id });
  // (Unread again from the baseline; the mention went with the access.)
  const fBack = await settles(F, rowIs(ch.mods, "r.classList.contains('has-unread')"), 10000);
  const eBack = await settles(E, rowIs(ch.mods, "r.classList.contains('has-unread')"), 10000);
  await settles(F, `${modsNotifies} > 1`, 3000);
  const regrantQuiet = (await F.evaluate(modsNotifies)) === 1;
  await say('jamie', ch.mods, '@Jules after the re-grant');
  const regrantNew = await settles(F, `${modsNotifies} === 2`);
  check('access taken and given back: nothing old notifies again, a new mention does', regrantQuiet && regrantNew, JSON.stringify(await F.evaluate('window.notifies')));
  // The store's lapsed-lease signal (as a tab of this profile sends it).
  await F.evaluate(`new Promise((res) => { const r = indexedDB.open('noise-offline-v1'); r.onsuccess = () => { const t = r.result.transaction('profiles').objectStore('profiles').getAll();
    t.onsuccess = () => { for (const x of t.result) new BroadcastChannel('noise-rows-v1:' + x.p).postMessage({ p: x.p, invalidate: ${ch.mods}, reason: 'lease' }); res(); }; }; })`);
  const leaseDrop = await settles(F, noCount(ch.mods));
  check('given back, both count it again; a lapsed lease drops the count', fBack && eBack && leaseDrop, JSON.stringify({ fBack, eBack, leaseDrop }));
  for (const b of [E, F]) await b.close().catch(() => {});
  browsers.length = 0;

  // 7a. A locked session: Jules (Mods only is private) on device C. Before:
  // the private room, a DM and #clips show counts.
  const mods = ch.mods;
  await say('jamie', mods, 'mods: @Jules check the reports');
  const julesDm = (await hostApi('mara', 'account', { op: 'open_dm', member_id: h.members.jules.member_id })).channel_id;
  await say('mara', julesDm, 'psst');
  // A one-minute mute on #general, to end on time after a locked reload.
  await hostApi('jules', 'history', { op: 'set_notifications', channel_id: ch.general, mute: { minutes: 1 } });
  const C = await open('C', 'jules', { focus: false });
  await waitFor(C, 'C: #general muted', rowIs(ch.general, "r.classList.contains('is-muted')"));
  await waitFor(C, 'the mute saved', `new Promise((res) => { const r = indexedDB.open('noise-offline-v1'); r.onsuccess = () => { const t = r.result.transaction('profiles').objectStore('profiles').getAll();
    t.onsuccess = () => res(t.result.some((x) => (x.view?.read || []).some((s) => s.channel_id === ${ch.general} && s.muted))); }; r.onerror = () => res(false); })`);
  await waitFor(C, 'C counts', rowIs(mods, "r.classList.contains('has-unread')") + ' && ' + rowIs(julesDm, "r.classList.contains('has-unread')") + ` && ${q('#rail-dm-badge')}.textContent === '1'`);
  await hostApi('jules', 'account', { op: 'sign_out' });
  await C.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
  await waitFor(C, 'locked', `${q('#session-banner')}?.hidden === false`, 20000);
  const lockedView = async () => ({ mods: await row(C, mods), dm: await row(C, julesDm), clips: await row(C, ch.clips), rail: await rail(C) });
  let lv = await lockedView();
  check('locked: private channel and DM counts hidden, public ones kept', !lv.mods?.bold && !lv.mods?.badge && !lv.dm?.bold && lv.rail.dms === 0 && lv.clips?.bold, JSON.stringify(lv));
  // A locked reload draws from the saved view: still nothing private. The
  // page's clock is two minutes on: the one-minute mute has ended.
  await C.send('Page.addScriptToEvaluateOnNewDocument', { source: '{ const now = Date.now; Date.now = () => now() + 120000; }' });
  await C.navigate(h.origin + '/client/');
  await waitFor(C, 'locked reload', `!document.querySelector('#panes').hidden && ${q('#session-banner')}?.hidden === false && !!${q('#channels')}.querySelector('button[data-id="${ch.clips}"]')`, 30000);
  await waitFor(C, 'public counts from the saved view', rowIs(ch.clips, "r.classList.contains('has-unread')"), 10000);
  lv = await lockedView();
  check('locked reload: public counts from the saved view, nothing private', !lv.mods?.bold && !lv.mods?.badge && !lv.dm?.bold && lv.rail.dms === 0 && lv.clips?.bold, JSON.stringify(lv));
  const general = await row(C, ch.general);
  check('locked reload: a timed mute that has ended shows unmuted', general && !general.muted, JSON.stringify(general));
  const saved = JSON.parse(await C.evaluate(`new Promise((res) => { const r = indexedDB.open('noise-offline-v1'); r.onsuccess = () => { const t = r.result.transaction('profiles').objectStore('profiles').getAll(); t.onsuccess = () => res(JSON.stringify(t.result.map((x) => [...(x.view?.list?.read_state || []), ...(x.view?.read || [])].map((s) => s.channel_id)))); }; r.onerror = () => res('[]'); })`)).flat();
  check('the saved view holds public read states only, none of a private channel or DM', saved.includes(ch.clips) && !saved.includes(mods) && !saved.includes(julesDm), JSON.stringify(saved));
  await C.close().catch(() => {});
  browsers.length = 0;

  // 7b. A removed member's page leaves with every count.
  await say('rik', ch.clips, 'for theo');
  const D = await open('D', 'theo', { focus: false });
  await waitFor(D, 'D counts', rowIs(ch.clips, "r.classList.contains('has-unread')"));
  await hostApi('jamie', 'account', { op: 'kick_member', member_id: h.members.theo.member_id });
  await D.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
  await waitFor(D, 'sign-in screen', "!document.querySelector('#entry').hidden && document.querySelector('#panes').hidden", 20000);
  const gone = await D.evaluate(`({ rows: document.querySelectorAll('#channels button').length, last: window.unreadSeen.at(-1), dm: ${q('#rail-dm-badge')}.hidden })`);
  check('removed: the page leaves, the sidebar and rail counts go', gone.rows === 0 && gone.last.dms === 0 && gone.last.mentions === 0 && gone.dm, JSON.stringify(gone));
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  await h.close();
}
const failed = results.filter(([, ok]) => !ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed`);
if (failed.length) process.exit(1);
