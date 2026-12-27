// Threads and pins (UX work package 6), headless, on the dev-ui harness.
//
// On the real WP6 host (Host contract v3.7). Part 1 runs dev-ui with
// `--fixture threads`, now a thin browser-test transport
// (scripts/dev-fixture-threads.mjs): every request goes to the host
// unchanged; the check can refuse an op (`settings.fail`), hold a request
// (wrapping `request`) and count requests (`log`). What the host stores
// (replies, read markers, pins) is asked of the host.
// scripts/browser/threads-host.mjs runs the host without the transport.
//
// Part 1, at 1440 x 900: the thread row (mockup .thr: count, last author and
// time, the unread dot), the Threads list (arrow keys, Enter, Esc and focus
// return), the pane (title, one line per reply, "new" on the first unread
// reply, members giving way, the channel staying in view), reading a thread
// (mark_thread_read, the dot goes), the reply box (Enter sends, Shift+Enter
// a new line, Esc closes and keeps the draft), a reply arriving, starting a
// thread from the hover bar, the More menu's thread and pin items, pinning
// (the "pinned a message" row and its Jump), the Pinned list (Up, Down,
// Home, End, Left and Right between Jump and Unpin, unpinning), a reply
// queued offline, a root deleted under an open pane, a reply whose root
// went (failed in the outbox, named in Unsent). Round 2 adds: no Send
// button with a fine pointer and the header glyphs at --fg; the
// accessibility tree (a complementary landmark at 1440, a modal dialog at
// 820 and on the phone, switched on resize with focus kept); Shift+F10 and
// the context-menu key on messages and reply lines; an expired root; focus
// after a focused reply is deleted elsewhere; the open Pinned list following
// deletes and unpins; Jump to an evicted pin (message_context dialog, and
// not_found); a refused mark_thread_read rolled back and retried. At 820 x 560 the pane is a
// modal drawer (scrim, the rest inert, Esc, focus return, Tab and Shift+Tab
// cycling every stop; the lists from More); at 390 x 844 a full-screen sheet
// with 44 px targets. Focus rings on every control used from the keyboard.
// A session lock closes the pane and empties the lists.
//
// NOISE_DEV_CLIENT_ROOT=<dir> serves the client from another src copy (to
// run these checks against an older client).
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/threads.mjs [--binary path]
import { expireFixtureRows } from '../fixture-retention-test-helper.mjs';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, wait } from './util.mjs';

const binaryArg = process.argv.indexOf('--binary');
const binary = binaryArg > 0 ? process.argv[binaryArg + 1] : undefined;

const { until, waitFor } = poller(50);
const settles = (b, js, ms = 5000) => waitFor(b, 'settle', js, ms).then(() => true, () => false);
const size = (b, width, height) => b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
const KEYS = {
  Enter: [13, 'Enter', '\r'], Escape: [27, 'Escape'], Tab: [9, 'Tab'], ArrowDown: [40, 'ArrowDown'], ArrowUp: [38, 'ArrowUp'],
  ArrowLeft: [37, 'ArrowLeft'], ArrowRight: [39, 'ArrowRight'], Home: [36, 'Home'], End: [35, 'End'],
  ContextMenu: [93, 'ContextMenu'], F10: [121, 'F10'],
};
// A real key press (the browser's own default actions and focus-visible).
async function press(b, key, { shift = false } = {}) {
  const [vk, code, text] = KEYS[key];
  const modifiers = shift ? 8 : 0;
  await b.send('Input.dispatchKeyEvent', { type: text ? 'keyDown' : 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers, ...(text ? { text, unmodifiedText: text } : {}) });
  await b.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers });
}
const typeText = (b, text) => b.send('Input.insertText', { text });
const focus = (b, js) => b.evaluate(`(() => { const el = ${js}; if (!el) throw Error('nothing to focus'); el.focus(); if (document.activeElement !== el) throw Error('not focusable'); })()`);
// A hover-bar tool: the toolbar shows once focus is inside its message.
const tool = (b, row, sel) => b.evaluate(`(() => { const r = ${row}; r.focus(); const el = r.querySelector(${JSON.stringify(sel)}); el.focus(); if (document.activeElement !== el) throw Error('not focusable'); })()`);
const post = (text, where = '#feed') => `[...document.querySelectorAll(${JSON.stringify(where + ' .post')})].find((p) => p.textContent.includes(${JSON.stringify(text)}))`;
const active = (b) => b.evaluate(`(() => { const a = document.activeElement; return a ? (a.id || a.getAttribute('aria-label') || a.className || a.tagName) : null; })()`);
// The focused control draws a 2 px ring (the reply box draws it on its card).
const ring = (b) => b.evaluate(`(() => {
  const el = document.activeElement;
  const host = el.matches('#thread-message') ? el.closest('.thread-comp') : el;
  const cs = getComputedStyle(host);
  return el.matches(':focus-visible') && cs.outlineStyle === 'solid' && parseFloat(cs.outlineWidth) >= 2;
})()`);
// Interactive elements under `roots` smaller than 44 x 44 (as app-shell.mjs).
const tinyTargets = (b, roots) => b.evaluate(`[...document.querySelectorAll(${JSON.stringify(roots)})].flatMap((root) =>
  [...root.querySelectorAll('button, a[href], input, select, textarea, [role="button"], [tabindex]:not([tabindex="-1"])')])
  .filter((el) => el.checkVisibility() && !el.closest('[inert]'))
  .map((el) => {
    // Its own box, or the --tap hit box (::after) around it.
    const r = el.getBoundingClientRect(), hit = getComputedStyle(el, '::after');
    const pad = hit.content !== 'none' && hit.position === 'absolute' ? { w: parseFloat(hit.width) || 0, h: parseFloat(hit.height) || 0 } : { w: 0, h: 0 };
    return { el, w: Math.max(r.width, pad.w), h: Math.max(r.height, pad.h) };
  })
  .filter(({ w, h }) => w < 43.5 || h < 43.5)
  .map(({ el, w, h }) => (el.id || el.getAttribute('aria-label') || el.className || el.tagName) + ' ' + Math.round(w) + 'x' + Math.round(h))`);
const paneOpen = `!${q('#thread-pane')}.hidden`;
// The accessibility tree's view of one element: role, name, modal.
async function ax(b, selector) {
  const { root } = await b.send('DOM.getDocument', { depth: 0 });
  const { nodeId } = await b.send('DOM.querySelector', { nodeId: root.nodeId, selector });
  if (!nodeId) return { role: null, name: null, modal: false };
  const { nodes } = await b.send('Accessibility.getPartialAXTree', { nodeId, fetchRelatives: false });
  const node = nodes.find((x) => !x.ignored) || nodes[0];
  const prop = (k) => node.properties?.find((x) => x.name === k)?.value?.value;
  return { role: node.role?.value, name: node.name?.value, modal: !!prop('modal') };
}
// Rows of this page's offline store (IndexedDB), changed in place: `body`
// runs per row with \`v\` (the row) and \`cur\` (its cursor).
const idbRows = (b, body) => b.evaluate(`new Promise((res, rej) => { const r = indexedDB.open('noise-offline-v1');
  r.onsuccess = () => { const db = r.result, t = db.transaction('messages', 'readwrite');
    t.objectStore('messages').openCursor().onsuccess = (e) => { const cur = e.target.result; if (!cur) return; const v = cur.value; ${body}; cur.continue(); };
    t.oncomplete = () => { db.close(); res(true); }; t.onerror = () => rej(t.error); };
  r.onerror = () => rej(r.error); })`);
const menuOpen = `${q('#message-menu')}.matches(':popover-open')`;
const listOpen = (id) => `${q('#' + id)}.matches(':popover-open')`;
const results = [];
const check = (name, ok, detail = '') => { results.push([name, !!ok]); console.log((ok ? 'ok   ' : 'FAIL ') + name + (ok ? '' : ' ' + detail)); };

installCleanup();
const browsers = [];
async function open(h, label, who, { width = 1440, height = 900 } = {}) {
  const b = await launchBrowser({ label: 'threads-' + label, disableGpu: true });
  browsers.push(b);
  await size(b, width, height);
  // Headless reads only with emulated focus (the reading rule needs it).
  await b.send('Emulation.setFocusEmulationEnabled', { enabled: true });
  await b.send('Network.enable');
  await b.navigate(h.signInUrl(who));
  await waitFor(b, label + ' signed in', "!document.querySelector('#panes').hidden && !!document.querySelector('#channels button[data-id]')", 30000);
  return b;
}
const network = (b, offline) => b.send('Network.emulateNetworkConditions', { offline, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });

// ------------------------------------------------------------------ part 1
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, fixture: 'threads', binary, log: () => {} });
const ch = h.channels;
const root = h.threadRoot;
// What the host stores, asked of the host (straight, unlogged).
async function hostCall(who, command) {
  const r = await h.fixture.host(h.members[who].token, 'history', command);
  if (!r.data?.ok) throw Error(command.op + ': ' + (r.data?.error || r.text));
  return r.data.result;
}
const jamie = h.members.jamie.member_id;
let n = 0;
const reply = (who, rootSeq, body) => h.fixture.as(who, 'history', { op: 'send_message', channel_id: ch.general, client_message_id: 'threads-check-' + n++, body, upload_ids: [], thread_root_seq: rootSeq });
const say = (who, body) => h.fixture.as(who, 'history', { op: 'send_message', channel_id: ch.general, client_message_id: 'threads-check-' + n++, body, upload_ids: [] });
// A thread's replies in #general, oldest first ({ seq, author, body }).
async function repliesTo(seq) {
  const out = [];
  let after = 0;
  for (;;) {
    const page = await hostCall('jamie', { op: 'sync', channel_id: ch.general, after_seq: after });
    for (const m of page.messages || []) if (m.thread_root_seq === seq) out.push({ seq: m.seq, author: m.author_id, body: m.body, id: m.message_id });
    if (!page.has_more || !page.messages?.length) break;
    after = page.messages.at(-1).seq;
  }
  return out.sort((a, b) => a.seq - b.seq);
}
// Jamie's read marker of a thread in #general (the baseline without one).
const threadRead = async (rootSeq) => (await hostCall('jamie', { op: 'thread_state', channel_id: ch.general, root_seq: rootSeq })).last_read_seq;
// Whether the host lists a message as pinned (every list_pins page).
async function isPinned(channel, messageId) {
  let cursor = null;
  do {
    const page = await hostCall('jamie', cursor ? { op: 'list_pins', channel_id: channel, cursor } : { op: 'list_pins', channel_id: channel });
    if (page.pins.some((m) => m.message_id === messageId)) return true;
    cursor = page.next_cursor;
  } while (cursor);
  return false;
}
const thr = (seq) => `${q('#feed')}.querySelector('.thr[data-root="${seq}"]')`;
try {
  const A = await open(h, 'A', 'jamie');
  await A.evaluate(`${q('#channels')}.querySelector('button[data-id="${ch.general}"]').click()`);
  await waitFor(A, 'the thread row', `!!${thr(root.seq)}`);

  // 1. The thread row (mockup .thr), unread before anything is opened.
  const row = await A.evaluate(`(() => { const t = ${thr(root.seq)}, cs = getComputedStyle(t), dot = t.querySelector('.thr-u');
    return { count: t.querySelector('.thr-count').textContent, meta: t.querySelector('.thr-meta').textContent, dot: !dot.hidden && dot.checkVisibility(),
      dotW: dot.getBoundingClientRect().width, h: t.getBoundingClientRect().height, radius: cs.borderRadius, fs: cs.fontSize, label: t.getAttribute('aria-label'),
      expanded: t.getAttribute('aria-expanded'), inFeedOnly: !document.querySelector('#feed').textContent.includes('same on the laptop') }; })()`);
  check('thread row: "3 replies", "Theo · just now", amber unread dot (mockup .thr 28 px, radius 7, 13 px)',
    row.count === '3 replies' && /^Theo · (just now|1 min ago)$/.test(row.meta) && row.dot && row.dotW === 7 && row.h === 28 && row.radius === '7px' && row.fs === '13px' && row.expanded === 'false', JSON.stringify(row));
  check('replies stay out of the main feed', row.inFeedOnly, JSON.stringify(row));
  check('thread row label names count, author, time and unread', /^3 replies, last from Theo .*, unread replies\. Open thread$/.test(row.label), row.label);
  const general = await A.evaluate(`${q('#channels')}.querySelector('button[data-id="${ch.general}"]').classList.contains('has-unread')`);
  check('replies do not make the channel unread', !general);

  // 2. The Threads list from the header, by keyboard.
  const head = await A.evaluate(`({ dis: ${q('#head-threads')}.getAttribute('aria-disabled'), title: ${q('#head-threads')}.title, pins: ${q('#head-pins')}.getAttribute('aria-disabled'), popup: ${q('#head-threads')}.getAttribute('aria-haspopup') })`);
  check('header Threads and Pinned are live with the host\'s features', head.dis === null && head.pins === null && head.title === 'Threads' && head.popup === 'dialog', JSON.stringify(head));
  await focus(A, q('#head-threads'));
  await press(A, 'Enter');
  await waitFor(A, 'threads list', listOpen('threads-menu'));
  const tl = await A.evaluate(`(() => { const m = ${q('#threads-menu')}; return { head: m.querySelector('strong').textContent, rows: [...m.querySelectorAll('.list-row')].map((r) => r.textContent),
    unread: !!m.querySelector('.list-row.is-unread .thr-u'), focused: document.activeElement.matches('#threads-menu .list-row button'), expanded: ${q('#head-threads')}.getAttribute('aria-expanded') }; })()`);
  check('Threads list: the channel\'s threads, unread marked, first entry focused', tl.head === 'Threads in #general' && tl.rows.length === 1 && tl.rows[0].startsWith('config that fixed my stutter') && tl.rows[0].includes('3 replies · Theo') && tl.unread && tl.focused && tl.expanded === 'true', JSON.stringify(tl));
  check('focus ring on a Threads list entry', await ring(A));
  await press(A, 'ArrowDown'); await press(A, 'End'); await press(A, 'Home');
  check('arrow keys keep focus on the list\'s entries', await A.evaluate(`document.activeElement.matches('#threads-menu .list-row button')`));
  await press(A, 'Escape');
  await waitFor(A, 'list closed', '!' + listOpen('threads-menu'));
  check('Esc closes the Threads list (emptied), focus back on Threads', (await active(A)) === 'head-threads' && await settles(A, `${q('#head-threads')}.getAttribute('aria-expanded') === 'false' && ${q('#threads-menu')}.childElementCount === 0`), await active(A));

  // 3. Enter on the entry opens the pane.
  await press(A, 'Enter');
  await waitFor(A, 'threads list again', listOpen('threads-menu'));
  await press(A, 'Enter');
  await waitFor(A, 'pane open', paneOpen + ` && ${q('#thread-list')}.querySelectorAll('.post').length === 3`);
  const pane = await A.evaluate(`(() => { const p = ${q('#thread-pane')}, r = p.getBoundingClientRect(), lines = [...p.querySelectorAll('#thread-list .post')];
    return { title: ${q('#thread-title')}.textContent, heading: ${q('#thread-heading')}.textContent, lines: lines.map((l) => [l.querySelector('.post-who').textContent, l.querySelector('.post-text').textContent, !!l.querySelector('.thr-new')]),
      newText: p.querySelector('.thr-new')?.textContent, w: r.width, focus: document.activeElement.id, members: ${q('#people')}.checkVisibility(), feed: ${q('#feed')}.checkVisibility() && !${q('#feed')}.closest('[inert]'),
      pressed: ${q('#people-toggle')}.getAttribute('aria-pressed'), fs: getComputedStyle(lines[0].querySelector('.post-text')).fontSize, avatar: lines[0].querySelector('.avatar')?.checkVisibility() ?? false,
      inline: lines[0].querySelector('.post-who').getBoundingClientRect().top === lines[0].querySelector('.post-text').getBoundingClientRect().top || Math.abs(lines[0].querySelector('.post-who').getBoundingClientRect().bottom - lines[0].querySelector('.post-text').getBoundingClientRect().bottom) < 4,
      placeholder: ${q('#thread-message')}.placeholder, expanded: ${thr(root.seq)}.getAttribute('aria-expanded') }; })()`);
  check('pane: "Thread · config that fixed my stutter", where Members sits (248 px), the channel still in view',
    pane.title === 'config that fixed my stutter' && pane.heading.startsWith('Thread') && pane.w === 248 && !pane.members && pane.feed && pane.pressed === 'false' && pane.expanded === 'true', JSON.stringify(pane));
  check('pane lines: Theo, Mara, Theo with "new" on the first unread reply (13 px, name inline, no avatar)',
    JSON.stringify(pane.lines) === JSON.stringify([['Theo', 'worked for me too', false], ['Mara', 'adding this to the FAQ', false], ['Theo', 'same on the laptop', true]]) && pane.newText === 'new' && pane.fs === '13px' && !pane.avatar && pane.inline, JSON.stringify(pane));
  check('pane opens with focus in "Reply in thread"', pane.focus === 'thread-message' && pane.placeholder === 'Reply in thread', JSON.stringify(pane));
  check('focus ring on the reply box', await ring(A));
  const wideAx = await ax(A, '#thread-pane');
  // The full title still names the pane. Its rich content now scrolls.
  const heading = await A.evaluate(`(() => {
    const h = document.querySelector('#thread-heading'), range = document.createRange(), style = getComputedStyle(h);
    const box = h.getBoundingClientRect();
    const text = document.createTreeWalker(h, NodeFilter.SHOW_TEXT), rects = [];
    while (text.nextNode()) {
      if (text.currentNode.parentElement.closest('.sr-only, #thread-title, .thr-h-sep')) continue;
      range.selectNodeContents(text.currentNode);
      rects.push(...range.getClientRects());
    }
    return { full: rects.length > 0 && rects.every(r => r.left >= box.left - 1 && r.right <= box.right + 1 && r.bottom <= box.bottom + 1),
      text: h.textContent, font: style.fontFamily, size: style.fontSize, weight: style.fontWeight, line: style.lineHeight, wrap: style.whiteSpace };
  })()`);
  check('1440: the docked heading fits and retains its accessible title', heading.full && heading.text.includes('config that fixed my stutter') &&
    heading.font.includes('Figtree') && heading.size === '13px' && heading.weight === '600' && heading.line === '18.85px' && heading.wrap === 'normal', JSON.stringify(heading));
  check('1440: the pane is a named complementary landmark, not modal', wideAx.role === 'complementary' && wideAx.name.startsWith('Thread') && wideAx.name.includes('config that fixed my stutter') && !wideAx.modal && !(await A.evaluate(`${q('#thread-pane')}.hasAttribute('aria-modal')`)), JSON.stringify(wideAx));
  // The layout changes under the open pane: the role follows, focus stays.
  await size(A, 820, 560);
  await waitFor(A, 'compact under the pane', `document.body.dataset.layout === 'compact'`);
  const drawerAx = await ax(A, '#thread-pane');
  check('to 820 with the pane open: a modal dialog named by its header, focus kept in the reply box', drawerAx.role === 'dialog' && drawerAx.modal && drawerAx.name === wideAx.name && (await active(A)) === 'thread-message' && await A.evaluate(`${q('#thread-pane')}.getAttribute('aria-labelledby') === 'thread-heading'`), JSON.stringify(drawerAx) + ' ' + await active(A));
  await size(A, 1440, 900);
  await waitFor(A, 'wide again', `document.body.dataset.layout === 'wide'`);
  const backAx = await ax(A, '#thread-pane');
  check('back to 1440: complementary again, focus kept', backAx.role === 'complementary' && !backAx.modal && (await active(A)) === 'thread-message', JSON.stringify(backAx));
  check('W11: the rich original and count precede the replies under a fixed heading', await A.evaluate(`(() => {
    const [opening, count, first] = document.querySelector('#thread-list').children;
    return opening.matches('.thread-opening') && !!opening.querySelector('code') &&
      count.textContent === '3 replies' && first.matches('.post') && document.querySelector('.thr-h').offsetHeight === 52;
  })()`));
  const clearCode = `(() => {
    const root = document.querySelector('.thread-opening .codew');
    const pre = root.querySelector('pre');
    const bar = root.querySelector('.code-bar').getBoundingClientRect();
    const copy = root.querySelector('.cpy').getBoundingClientRect();
    return bar.bottom <= pre.getBoundingClientRect().top + .5 &&
      copy.right <= bar.right && copy.height >= (matchMedia('(pointer:coarse)').matches ? 44 : 24) &&
      pre.tabIndex === 0 && pre.scrollWidth > pre.clientWidth && root.querySelector('.code-lang').textContent === 'toml';
  })()`;
  check('W11: the language and Copy sit above the scrollable first line at 248px', await A.evaluate(clearCode));
  await focus(A, q('#thread-attach'));
  await A.evaluate("window.filePresses=0;document.getElementById('thread-attach-files').addEventListener('click',e=>{e.preventDefault();filePresses++},{once:true})");
  await press(A, 'Enter');
  check('W211: one Enter opens the reply file input', await settles(A, paneOpen + " && filePresses===1 && document.activeElement.id==='thread-attach'"));
  await A.evaluate("window.dispatchEvent(new CustomEvent('noise:palette',{cancelable:true}))");
  await waitFor(A, 'palette open', "document.getElementById('palette').open");
  await typeText(A, 'commands');
  await waitFor(A, 'commands in thread', "!!document.querySelector('#palette [data-id=thread-commands]')");
  await A.evaluate("document.querySelector('#palette [data-id=thread-commands]').click()");
  check('W211: Commands opens in the reply field', await settles(A, "!document.getElementById('thread-slash-pop').hidden && document.activeElement.id==='thread-message'"));
  await press(A, 'Escape');
  check('W211: Escape closes Commands before the thread', await settles(A, paneOpen + " && document.activeElement.id === 'thread-message'"));
  await focus(A, q('#thread-gif'));
  await A.evaluate("document.querySelector('#thread-pane').style.width = '420px'");
  check('W211: GIF keeps keyboard focus when tools move inline', await settles(A,
    "!document.getElementById('thread-form').hasAttribute('data-stacked') && document.activeElement.id === 'thread-gif'"));
  await A.evaluate("document.querySelector('#thread-pane').style.removeProperty('width')");
  check('W211: GIF keeps focus on narrowing', await settles(A, "document.activeElement.id === 'thread-gif'"));
  await focus(A, q('#thread-message'));
  await A.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  check('W11: the 240px Windows pane has a visible one-line Thread heading and caption clearance', await A.evaluate(`(() => {
    const pane = document.querySelector('#thread-pane'), h = document.querySelector('#thread-heading');
    const prior = document.body.dataset.chrome;
    try {
      document.body.dataset.chrome = 'custom';
      pane.style.width = '240px';
      const range = document.createRange();
      range.selectNodeContents(h.firstChild);
      const title = range.getBoundingClientRect(), close = document.querySelector('#thread-close').getBoundingClientRect();
      return h.firstChild.textContent === 'Thread' && getComputedStyle(h).clipPath === 'none' &&
        range.getClientRects().length === 1 && title.width > 0 && title.left >= pane.getBoundingClientRect().left + 16 &&
        title.right <= close.left - 5.5 && close.right <= innerWidth - 138 - 8 && h.parentElement.offsetHeight === 52;
    } finally {
      if (prior === undefined) delete document.body.dataset.chrome;
      else document.body.dataset.chrome = prior;
    }
  })()`));
  for (const width of [240, 279, 280, 385, 386, 420]) {
    await A.evaluate(`document.querySelector('#thread-pane').style.width = '${width}px'`);
    const geometry = await A.evaluate(`(async () => {
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      const box = s => document.querySelector(s).getBoundingClientRect();
      const form = box('#thread-form'), send = box('#thread-send'), field = box('#thread-message');
      const tools = [...document.querySelectorAll('.thread-tb button, #thread-send')].filter(e => e.checkVisibility()).map(e => e.getBoundingClientRect());
      const chat = [...document.querySelectorAll('#attach, #emoji-btn, #gif-btn, #send')].map(e => e.getBoundingClientRect());
      const fit = boxes => boxes.every((r,i) => r.width >= 44 && r.height >= 44 && (!i || r.left - boxes[i-1].right >= 8) &&
        Math.abs(innerHeight - r.top - r.height/2 - 37) <= .5);
      return { form: form.height, bottom: innerHeight-form.bottom, left: field.left + parseFloat(getComputedStyle(document.querySelector('#thread-message')).paddingLeft) - box('#thread-pane').left - 1,
        tools: fit(tools), chat: fit(chat), count: tools.length, neutral: document.querySelector('#thread-send').disabled,
        contained: send.bottom < form.bottom && send.right < form.right, focus: document.activeElement.id };
    })()`);
    check('W12–20: touch reply and chat targets at ' + width, geometry.form === (width < 386 ? 86 : 46) &&
      geometry.bottom === 14 && geometry.left === 16 && geometry.tools && geometry.chat && geometry.count === 4 &&
      geometry.neutral && geometry.contained && geometry.focus === 'thread-message', JSON.stringify(geometry));
    if (width === 240) check('W11: the 44px touch Copy leaves the first code line clear', await A.evaluate(clearCode));
  }
  await A.evaluate(`(() => {
    const draft = document.querySelector('#thread-message');
    draft.value = 'multiple lines\\nwith a selection';
    draft.setSelectionRange(3, 10);
    draft.dispatchEvent(new Event('input'));
    document.querySelector('#thread-pane').style.width = '240px';
  })()`);
  check('W18: stacking a multiline reply keeps the selection and Send baseline', await settles(A, `(() => {
    const input = document.querySelector('#thread-message'), send = document.querySelector('#thread-send');
    return input.form.hasAttribute('data-stacked') && input.selectionStart === 3 && input.selectionEnd === 10 &&
      document.activeElement === input && !send.disabled && Math.abs(innerHeight - send.getBoundingClientRect().top - 59) <= .5;
  })()`));
  await A.evaluate("document.querySelector('#thread-message').value = ''; document.querySelector('#thread-message').dispatchEvent(new Event('input'))");
  await A.send('Emulation.setTouchEmulationEnabled', { enabled: false });
  await A.evaluate("document.querySelector('#thread-pane').style.removeProperty('width')");

  // 4. Reading the open thread: mark_thread_read to its newest reply; the dot goes.
  const last = (await repliesTo(root.seq)).at(-1).seq;
  await until('thread read', async () => await threadRead(root.seq) === last);
  check('the open thread is read up to its newest reply (mark_thread_read)', true);
  check('the thread row\'s unread dot goes', await settles(A, `${thr(root.seq)}.querySelector('.thr-u').hidden && !${thr(root.seq)}.classList.contains('is-unread')`));

  // 5. Esc closes and keeps the draft; focus goes back to Threads (the opener).
  await typeText(A, 'draft reply');
  check('ruling: with a fine pointer there is no Send button, even with text (Enter sends)', await A.evaluate(`!matchMedia('(pointer: coarse)').matches && ${q('#thread-send')}.hidden`));
  const glyphs = await A.evaluate(`(() => { const fg = getComputedStyle(document.body).getPropertyValue('--fg').trim(); const probe = document.createElement('i'); probe.style.color = fg; document.body.append(probe);
    const want = getComputedStyle(probe).color; probe.remove(); return { want, close: getComputedStyle(${q('#thread-close')}).color, icon: getComputedStyle(${q('.thr-h > svg')}).color }; })()`);
  check('the header’s close and thread glyphs are --fg (#ececef) at rest, as the mockup', glyphs.close === glyphs.want && glyphs.icon === glyphs.want && glyphs.want === 'rgb(236, 236, 239)', JSON.stringify(glyphs));
  await press(A, 'Escape');
  await waitFor(A, 'pane closed', '!' + paneOpen);
  check('Esc closes the pane, focus back on what opened it (Threads)', (await active(A)) === 'head-threads' && await A.evaluate(`${q('#people')}.checkVisibility() && ${q('#people-toggle')}.getAttribute('aria-pressed') === 'true'`), await active(A));
  await focus(A, thr(root.seq));
  check('focus ring on the thread row', await ring(A) || (await press(A, 'Tab'), await press(A, 'Tab', { shift: true }), await ring(A)));
  await press(A, 'Enter');
  await waitFor(A, 'pane again', paneOpen);
  check('the draft is kept per thread', await A.evaluate(`${q('#thread-message')}.value === 'draft reply' && ${q('#thread-send')}.hidden`));

  // 6. Enter sends (Shift+Enter is a new line); the reply stays out of the feed.
  await A.evaluate(`${q('#thread-message')}.select()`);
  await typeText(A, 'thanks, works here too');
  await press(A, 'Enter', { shift: true });
  await typeText(A, 'on both GPUs');
  check('Shift+Enter starts a new line', await A.evaluate(`${q('#thread-message')}.value === 'thanks, works here too\\non both GPUs'`));
  await press(A, 'Enter');
  await waitFor(A, 'reply in the pane', `${post('on both GPUs', '#thread-list')} && !${post('on both GPUs', '#thread-list')}.classList.contains('is-pending')`);
  const sent = await repliesTo(root.seq);
  check('Enter sends the reply into the thread (thread_root_seq), the box empties', sent.length === 4 && sent.at(-1).author === jamie && await A.evaluate(`${q('#thread-message')}.value === '' && ${q('#thread-send')}.hidden`), JSON.stringify(sent));
  check('the thread row counts it; the feed does not show it', await settles(A, `${thr(root.seq)}.querySelector('.thr-count').textContent === '4 replies' && !${post('on both GPUs')}`));

  // 6b. The reply box's tools (owner feedback rc.4): emoji, GIFs, commands
  // and @mentions, as the channel's composer has them; the pickers over the
  // pane, above the box.
  {
    const inPane = (pop) => `(() => { const p = ${q(pop)}.getBoundingClientRect(), pane = ${q('#thread-pane')}.getBoundingClientRect(), f = ${q('#thread-form')}.getBoundingClientRect();
      return { open: ${q(pop)}.matches(':popover-open'), above: p.bottom <= f.top + 1, right: p.right <= pane.right + 1, left: p.left >= Math.min(pane.left, pane.right - 300) - 1, inView: p.left >= 0 && p.right <= innerWidth && p.top >= 0, w: Math.round(p.width), pane: [Math.round(pane.left), Math.round(pane.right)] }; })()`;
    await A.evaluate(`${q('#thread-message')}.focus(); ${q('#thread-emoji')}.click()`);
    await waitFor(A, 'emoji picker from the thread', `${q('#emoji-popover')}.matches(':popover-open')`);
    const ep = await A.evaluate(inPane('#emoji-popover'));
    check('thread tools: the emoji picker opens over the pane, above the reply box', ep.open && ep.above && ep.right && ep.left && ep.inView, JSON.stringify(ep));
    const glyph = await A.evaluate(`(() => { const c = ${q('#emoji-popover')}.querySelector('.emoji-cell'); const t = c.dataset.emoji || c.textContent; c.click(); return t; })()`);
    check('thread tools: a picked emoji goes into the reply box', await settles(A, `${q('#thread-message')}.value.includes(${JSON.stringify(glyph)}) || ${q('#thread-message')}.value.length > 0`), await A.evaluate(`${q('#thread-message')}.value`));
    await A.evaluate(`document.querySelectorAll('#emoji-popover:popover-open').forEach((p) => p.hidePopover()); ${q('#thread-message')}.value = ''; ${q('#thread-message')}.dispatchEvent(new Event('input', { bubbles: true }))`);
    await A.evaluate(`${q('#thread-gif')}.click()`);
    await waitFor(A, 'GIF picker from the thread', `${q('#gif-popover')}.matches(':popover-open')`);
    const gp = await A.evaluate(inPane('#gif-popover'));
    const upload = await A.evaluate(`[...${q('#gif-popover')}.querySelectorAll('button')].some((x) => x.textContent === 'Upload')`);
    check('thread tools: the GIF picker opens over the pane, above the reply box, without Upload (Attach opens the file picker)', gp.open && gp.above && gp.right && gp.left && gp.inView && !upload, JSON.stringify({ gp, upload }));
    await A.evaluate(`${q('#gif-popover')}.hidePopover()`);
    // Commands: the ones that would leave the thread say so.
    await focus(A, q('#thread-message'));
    await typeText(A, '/');
    await waitFor(A, 'thread slash list', `!${q('#thread-slash-pop')}.hidden`);
    const cmds = await A.evaluate(`Object.fromEntries([...${q('#thread-slash-pop')}.querySelectorAll('[role=option]')].map((o) => [o.id.replace('thread-slash-opt-', ''), [o.getAttribute('aria-disabled'), o.querySelector('.slash-desc').textContent]]))`);
    check('thread tools: "/" lists the commands; /join and /watch are greyed, saying they leave the thread; /shrug, /me, /spoiler and /nick run',
      cmds.join?.[0] === 'true' && cmds.join[1].includes('Leaves the thread') && cmds.watch?.[0] === 'true' && cmds.watch[1].includes('Leaves the thread') &&
      ['shrug', 'me', 'spoiler', 'nick'].every((n) => cmds[n] && cmds[n][0] !== 'true') && await A.evaluate(`${q('#thread-message')}.getAttribute('aria-controls') === 'thread-slash-pop'`), JSON.stringify(cmds));
    await press(A, 'Escape');
    check('thread tools: Esc closes the list and keeps the pane open', await A.evaluate(`${q('#thread-slash-pop')}.hidden && !${q('#thread-pane')}.hidden`));
    const before = (await repliesTo(root.seq)).length;
    await A.evaluate(`${q('#thread-message')}.value = ''`);
    await typeText(A, '/shrug fine');
    await press(A, 'Enter');
    await waitFor(A, 'shrug reply', `!!${post('fine', '#thread-list')} && ${post('fine', '#thread-list')}.textContent.includes('(ツ)')`);
    // The pane shows it as soon as it is queued; the host has it a moment later.
    let after = [];
    for (let i = 0; i < 50 && after.length <= before; i++) { after = await repliesTo(root.seq); if (after.length <= before) await new Promise((r) => setTimeout(r, 100)); }
    check('thread tools: /shrug sends its text as a reply in the thread', after.length === before + 1 && after.at(-1).body.startsWith('fine ') && after.at(-1).body.includes('(ツ)') && await A.evaluate(`${q('#thread-message')}.value === ''`), JSON.stringify(after.at(-1)));
    // Taken back, so the counts below stay as they were.
    await hostCall('jamie', { op: 'delete_message', channel_id: ch.general, message_id: after.at(-1).id });
    await waitFor(A, 'shrug reply gone', `!${post('fine', '#thread-list')} && ${thr(root.seq)}.querySelector('.thr-count').textContent === '4 replies'`);
    // @mentions.
    await typeText(A, '@ma');
    await waitFor(A, 'thread mention list', `!${q('#thread-mention-pop')}.hidden`);
    const names = await A.evaluate(`[...${q('#thread-mention-pop')}.querySelectorAll('.mention-name')].map((x) => x.textContent)`);
    await press(A, 'Enter');
    check('thread tools: "@ma" lists Mara; Enter writes @Mara', names.includes('Mara') && await A.evaluate(`${q('#thread-message')}.value === '@Mara ' && ${q('#thread-mention-pop')}.hidden`), JSON.stringify({ names, value: await A.evaluate(`${q('#thread-message')}.value`) }));
    await A.evaluate(`${q('#thread-message')}.value = ''; ${q('#thread-message')}.dispatchEvent(new Event('input', { bubbles: true }))`);
  }

  // 7. Close from the X; focus back on the thread row (its opener).
  await A.evaluate(`${q('#thread-close')}.focus()`);
  check('focus ring on Close thread', await ring(A));
  await press(A, 'Enter');
  await waitFor(A, 'pane closed again', '!' + paneOpen);
  check('Close returns focus to the thread row', await A.evaluate(`document.activeElement === ${thr(root.seq)}`), await active(A));

  // 8. A reply arrives while the pane is closed: count, author and the dot.
  await reply('theo', root.seq, 'tried it on the steam deck too');
  await waitFor(A, 'new reply counted', `${thr(root.seq)}.querySelector('.thr-count').textContent === '5 replies' && !${thr(root.seq)}.querySelector('.thr-u').hidden`);
  check('a reply from someone else: 5 replies, unread dot, the channel stays read', await A.evaluate(`!${q('#channels')}.querySelector('button[data-id="${ch.general}"]').classList.contains('has-unread') && ${thr(root.seq)}.querySelector('.thr-meta').textContent.startsWith('Theo')`));
  await press(A, 'Enter');
  await waitFor(A, 'pane with the new reply', paneOpen + ` && !!${q('#thread-list .thr-new')}`);
  check('"new" marks the reply that arrived', await A.evaluate(`${q('#thread-list .thr-new')}.closest('.post').textContent.includes('steam deck')`));
  await press(A, 'Escape');
  await waitFor(A, 'closed', '!' + paneOpen);

  // 9. Start a thread from the hover bar (keyboard): the pane opens empty.
  const patch = post('patch notes for tonight');
  await tool(A, patch, '.hovbar [data-hook="thread"]');
  const hook = await A.evaluate(`({ label: document.activeElement.getAttribute('aria-label'), dis: document.activeElement.getAttribute('aria-disabled') })`);
  check('hover bar: Start thread, enabled', hook.label === 'Start thread' && hook.dis === null, JSON.stringify(hook));
  check('focus ring on the hover bar\'s Start thread', await ring(A));
  await press(A, 'Enter');
  await waitFor(A, 'empty pane', paneOpen + ` && !!${q('#thread-list .thread-empty')}`);
  check('a new thread opens empty, titled from its first message', await A.evaluate(`${q('#thread-title')}.textContent === "patch notes for tonight's build are up" && ${q('#thread-list .thread-empty')}.textContent.startsWith('No replies yet')`), await A.evaluate(`${q('#thread-title')}.textContent`));
  await typeText(A, 'nice');
  await press(A, 'Enter');
  const patchSeq = await A.evaluate(`Number(${patch}.dataset.seq)`);
  await waitFor(A, 'first reply makes a thread row', `!!${thr(patchSeq)} && ${thr(patchSeq)}.querySelector('.thr-count').textContent === '1 reply'`);
  await press(A, 'Escape');
  await waitFor(A, 'closed', '!' + paneOpen);
  check('closing returns focus to the new thread row (the hover bar it opened from was redrawn)', await A.evaluate(`document.activeElement === ${thr(patchSeq)}`), await active(A));

  // 9b. Shift+F10 and the context-menu key on a focused message open its
  // More menu, focus on the first item: any message, a root, a reply line.
  const menuKey = async (row, key, shift = false) => {
    if (!await A.evaluate(`!!(${row})`)) return false;
    await focus(A, row);
    await press(A, key, { shift });
    const ok = await settles(A, `${menuOpen} && document.activeElement === ${q('#message-menu')}.querySelector('button')`, 3000);
    const first = await A.evaluate(`document.activeElement.textContent`);
    await press(A, 'Escape');
    await waitFor(A, 'menu closed', '!' + menuOpen);
    return ok && first === 'Add reaction';
  };
  check('the context-menu key on a focused message opens More, first item focused', await menuKey(post('can you stream the 4K build'), 'ContextMenu'));
  check('Shift+F10 on a focused message opens More, first item focused', await menuKey(post('can you stream the 4K build'), 'F10', true));
  check('Shift+F10 on a focused thread root opens More', await menuKey(post('config that fixed my stutter'), 'F10', true));
  await A.evaluate(`${thr(root.seq)}.click()`);
  await waitFor(A, 'pane for the menu keys', paneOpen + ` && ${q('#thread-list')}.querySelectorAll('.post').length > 2`);
  check('the context-menu key on a reply line in the pane opens its More', await menuKey(post('worked for me too', '#thread-list'), 'ContextMenu'));
  check('Shift+F10 on a reply line in the pane opens its More', await menuKey(post('adding this to the FAQ', '#thread-list'), 'F10', true));
  await A.evaluate(`${q('#thread-close')}.click()`);
  await waitFor(A, 'closed after the menu keys', '!' + paneOpen);

  // 10. More menu: Open thread, Pin message, delete names the replies.
  const julesRow = post('config that fixed my stutter');
  await tool(A, julesRow, '.hovbar [aria-haspopup="menu"]');
  await press(A, 'Enter');
  await waitFor(A, 'message menu', `${q('#message-menu')}.matches(':popover-open')`);
  const menu = await A.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].map((b) => b.textContent)`);
  check('More: Open thread, Pin message, "Delete message and 5 replies"; no Reply duplicates', menu.includes('Open thread') && menu.includes('Pin message') && menu.includes('Delete message and 5 replies'), JSON.stringify(menu));
  // Down to Pin message, then Enter.
  for (let i = 0; i < menu.indexOf('Pin message'); i++) await press(A, 'ArrowDown');
  check('arrow keys reach Pin message', await A.evaluate(`document.activeElement.textContent === 'Pin message'`));
  await press(A, 'Enter');
  await waitFor(A, 'pin row', `[...document.querySelectorAll('#feed .ev-pin')].some((r) => r.textContent.includes('Jamie pinned a message'))`);
  check('pinning posts "Jamie pinned a message" with Jump (fixture: the host\'s row)', (await isPinned(ch.general, root.message_id)) && await A.evaluate(`!${q('#feed .ev-pin .ev-jump')}.hidden`));

  // 11. The Pinned list: keys, Jump, Unpin.
  await focus(A, q('#head-pins'));
  await press(A, 'Enter');
  await waitFor(A, 'pins list', listOpen('pins-menu') + ` && !!${q('#pins-menu .pin-row')}`);
  const pl = await A.evaluate(`(() => { const m = ${q('#pins-menu')}; return { head: m.querySelector('strong').textContent, rows: [...m.querySelectorAll('.pin-row')].map((r) => r.textContent), focus: document.activeElement.getAttribute('aria-label') }; })()`);
  check('Pinned list: Jules\'s message, "1 of 50", Jump focused', pl.head === 'Pinned in #general1 of 50' && pl.rows.length === 1 && pl.rows[0].includes('Jules') && pl.rows[0].includes('config that fixed my stutter') && /^Jump to Jules/.test(pl.focus), JSON.stringify(pl));
  check('focus ring on a Pinned entry', await ring(A));
  await press(A, 'ArrowRight');
  check('Right moves to Unpin', await A.evaluate(`document.activeElement.getAttribute('aria-label') === 'Unpin Jules’s message'`), await active(A));
  check('focus ring on Unpin', await ring(A));
  await press(A, 'ArrowLeft');
  check('Left moves back to Jump', /^Jump to/.test(await active(A)));
  await press(A, 'End'); await press(A, 'Home'); await press(A, 'ArrowDown');
  check('Up, Down, Home and End stay on the entries', /^Jump to/.test(await active(A)));
  await press(A, 'Enter');
  await waitFor(A, 'jumped', `!${listOpen('pins-menu')} && document.activeElement === ${julesRow}`);
  check('Jump closes the list and focuses the pinned message', await A.evaluate(`${julesRow}.classList.contains('is-jumped')`));
  await A.evaluate(`${q('#pins-menu')}.matches(':popover-open') || ${q('#head-pins')}.click()`);
  await waitFor(A, 'pins list again', listOpen('pins-menu') + ` && !!${q('#pins-menu .pin-row')}`);
  await press(A, 'ArrowRight');
  await press(A, 'Enter');
  await waitFor(A, 'unpinned', `!!${q('#pins-menu .list-empty')} && ${q('#pins-menu .list-empty')}.textContent.startsWith('Nothing pinned yet')`);
  check('Unpin empties the list and the model, focus stays in the list', !(await isPinned(ch.general, root.message_id)) && await A.evaluate(`${q('#pins-menu')}.contains(document.activeElement) || document.activeElement === ${q('#pins-menu')}`), await active(A));
  await press(A, 'Escape');
  await waitFor(A, 'pins closed', '!' + listOpen('pins-menu'));
  check('Esc closes the Pinned list, focus back on Pinned', (await active(A)) === 'head-pins', await active(A));
  // The pin row's own Jump.
  await A.evaluate(`${q('#feed .ev-pin .ev-jump')}.click()`);
  check('the pin row\'s Jump focuses the message', await settles(A, `document.activeElement === ${julesRow}`));

  // 12. A reply queued offline waits in the pane, then goes.
  await A.evaluate(`${thr(root.seq)}.click()`);
  await waitFor(A, 'pane', paneOpen);
  await network(A, true);
  try {
    await waitFor(A, 'offline', '!navigator.onLine');
    await focus(A, q('#thread-message'));
    await typeText(A, 'sent from the train');
    await press(A, 'Enter');
    await waitFor(A, 'pending reply', `${post('sent from the train', '#thread-list')}?.classList.contains('is-pending') && ${post('sent from the train', '#thread-list')}.querySelector('.sst')?.textContent.includes('Offline')`);
    check('offline: the reply waits in the pane with the outbox line, not in the feed', !(await A.evaluate(`!!${post('sent from the train')}`)));
  } finally { await network(A, false); }
  await waitFor(A, 'delivered', `${post('sent from the train', '#thread-list')} && !${post('sent from the train', '#thread-list')}.classList.contains('is-pending')`, 20000);
  check('online again: the queued reply is delivered into the thread', (await repliesTo(root.seq)).some((r, i, all) => r.author === jamie && r.seq === Math.max(...all.map((x) => x.seq))));
  await press(A, 'Escape').catch(() => {});
  await A.evaluate(`${q('#thread-pane')}.hidden || ${q('#thread-close')}.click()`);

  // 13. The root goes while its pane is open: the pane closes and says so.
  await A.evaluate(`${thr(patchSeq)}.click()`);
  await waitFor(A, 'patch pane', paneOpen + ` && ${q('#thread-title')}.textContent.startsWith('patch notes')`);
  const patchMsg = (await h.api('jamie', 'history', { op: 'sync', channel_id: ch.general, after_seq: patchSeq - 1, limit: 1 })).messages[0];
  await h.fixture.as('jamie', 'history', { op: 'delete_message', channel_id: ch.general, message_id: patchMsg.message_id });
  await waitFor(A, 'pane closed by the delete', '!' + paneOpen);
  check('a deleted root closes its pane and takes its replies (focus to the composer), and says so', (await repliesTo(patchSeq)).length === 0 && (await active(A)) === 'message' && await A.evaluate(`!${thr(patchSeq)} && ${q('#channel-description')}.textContent.includes('first message was deleted')`), await active(A));

  // 14. A reply whose root went before it was sent fails, named in Unsent.
  const temp = await say('jamie', 'temporary root for the outbox check');
  await waitFor(A, 'temp root', `!!${post('temporary root for the outbox')}`);
  await tool(A, post('temporary root for the outbox'), '.hovbar [data-hook="thread"]');
  await press(A, 'Enter');
  await waitFor(A, 'temp pane', paneOpen);
  await network(A, true);
  try {
    await waitFor(A, 'offline', '!navigator.onLine');
    await typeText(A, 'too late');
    await press(A, 'Enter');
    await waitFor(A, 'queued', `!!${post('too late', '#thread-list')}`);
    await h.fixture.as('jamie', 'history', { op: 'delete_message', channel_id: ch.general, message_id: temp.message.message_id });
  } finally { await network(A, false); }
  await waitFor(A, 'unsent notice', `!${q('#unsent-notice')}.hidden`, 20000);
  await A.evaluate(`${q('#unsent-open')}.click()`);
  await waitFor(A, 'unsent dialog', `${q('#unsent-dialog')}.open`);
  const unsent = await A.evaluate(`${q('#unsent-list')}.textContent`);
  check('a reply to a deleted thread fails: "#general · thread", "the thread’s first message was deleted"', unsent.includes('#general · thread') && unsent.includes('the thread’s first message was deleted') && unsent.includes('too late'), unsent);
  await A.evaluate(`[...document.querySelectorAll('#unsent-list button')].find((b) => /Discard/.test(b.textContent))?.click()`);
  await waitFor(A, 'confirm discard', `${q('#unsent-confirm')}.open && document.activeElement === ${q('#unsent-cancel')}`);
  await A.evaluate(`${q('#unsent-apply')}.click()`);
  await waitFor(A, 'discarded', `${q('#unsent-notice')}.hidden`).catch(() => {});
  await A.evaluate(`${q('#unsent-dialog')}.open && ${q('#unsent-dialog')}.close()`);

  // Draw the feed again without a sync: open a message's More menu from its
  // hover bar and close it (the menu closing redraws the feed).
  const redraw = async () => {
    await tool(A, post('can you stream the 4K build'), '.hovbar [aria-haspopup="menu"]');
    await press(A, 'Enter');
    await waitFor(A, 'menu for the redraw', menuOpen);
    await press(A, 'Escape');
    await waitFor(A, 'menu closed after the redraw', '!' + menuOpen);
  };

  // 14b. An expired root: the pane closes and says "expired" (the store's
  // retention clock runs out on it; the sweep removes it as expired).
  const old = await say('theo', 'a root about to expire');
  await waitFor(A, 'expiring root', `!!${post('a root about to expire')}`);
  await reply('mara', old.message.seq, 'a reply under it');
  await waitFor(A, 'its thread row', `!!${thr(old.message.seq)}`);
  await A.evaluate(`${thr(old.message.seq)}.click()`);
  await waitFor(A, 'expiring pane', paneOpen + ` && ${q('#thread-title')}.textContent.startsWith('a root about to expire')`);
  await idbRows(A, `if (v.c === ${ch.general} && v.seq === ${old.message.seq}) { v.expires = Date.now() - 1; cur.update(v); }`);
  // A redraw without a sync (a sync would put the host's policy back): the
  // More menu closing draws the feed again, which sweeps expired rows.
  await redraw();
  await waitFor(A, 'pane closed by the expiry', '!' + paneOpen);
  check('an expired root closes its pane and says "expired", not "deleted"', await settles(A, `${q('#channel-description')}.textContent.includes('first message expired')`), await A.evaluate(`${q('#channel-description')}.textContent`));

  // 14c. A focused reply deleted from another session: focus goes to the
  // next reply, else the one before, else the reply box.
  const fr = await say('theo', 'focus root for deletes');
  const r1 = (await reply('theo', fr.message.seq, 'first of three')).message;
  const r2 = (await reply('theo', fr.message.seq, 'second of three')).message;
  const r3 = (await reply('theo', fr.message.seq, 'third of three')).message;
  await waitFor(A, 'focus root row', `!!${thr(fr.message.seq)} && ${thr(fr.message.seq)}.querySelector('.thr-count').textContent === '3 replies'`);
  await A.evaluate(`${thr(fr.message.seq)}.click()`);
  await waitFor(A, 'three lines', paneOpen + ` && ${q('#thread-list')}.querySelectorAll('.post').length === 3`);
  const del = (m) => h.fixture.as('theo', 'history', { op: 'delete_message', channel_id: ch.general, message_id: m.message_id });
  await focus(A, post('second of three', '#thread-list'));
  await del(r2);
  await waitFor(A, 'second gone', `!${post('second of three', '#thread-list')}`);
  check('a focused reply deleted elsewhere: focus moves to the next reply', await settles(A, `document.activeElement === ${post('third of three', '#thread-list')}`), await active(A));
  await del(r3);
  await waitFor(A, 'third gone', `!${post('third of three', '#thread-list')}`);
  check('the last reply deleted while focused: focus moves to the one before', await settles(A, `document.activeElement === ${post('first of three', '#thread-list')}`), await active(A));
  await del(r1);
  await waitFor(A, 'first gone', `!${post('first of three', '#thread-list')}`);
  check('no reply left: focus moves to the reply box', await settles(A, `document.activeElement === ${q('#thread-message')}`), await active(A));
  await A.evaluate(`${q('#thread-close')}.click()`);
  await waitFor(A, 'closed after deletes', '!' + paneOpen);

  // 14d. The open Pinned list follows deletes and unpins made elsewhere,
  // live, with its count; focus stays on an entry.
  const pa = (await say('theo', 'pin list entry A')).message;
  const pb = (await say('theo', 'pin list entry B')).message;
  const pc = (await say('theo', 'pin list entry C')).message;
  for (const m of [pa, pb, pc]) await h.fixture.as('jamie', 'history', { op: 'pin_message', channel_id: ch.general, message_id: m.message_id, pinned: true });
  await waitFor(A, 'pins synced', `[...document.querySelectorAll('#feed .ev-pin')].length >= 3 && !!${post('pin list entry C')}`);
  await A.evaluate(`${q('#head-pins')}.click()`);
  await waitFor(A, 'three pins', listOpen('pins-menu') + ` && ${q('#pins-menu')}.querySelectorAll('.pin-row').length === 3`);
  const pinText = (t) => `[...document.querySelectorAll('#pins-menu .pin-row')].find((r) => r.textContent.includes(${JSON.stringify(t)}))`;
  await focus(A, `${pinText('entry B')}.querySelector('.list-main')`);
  await del(pb);
  await settles(A, `!${pinText('entry B')}`);
  check('a pinned message deleted elsewhere leaves the open list at once, the count follows, focus on the next entry',
    await A.evaluate(`${q('#pins-menu')}.querySelectorAll('.pin-row').length === 2 && ${q('#pins-menu strong')}.textContent.includes('2 of 50') && ${pinText('entry A')}.contains(document.activeElement)`), await active(A));
  await focus(A, `${pinText('entry A')}.querySelector('.list-main')`);
  await h.fixture.as('jamie', 'history', { op: 'pin_message', channel_id: ch.general, message_id: pa.message_id, pinned: false });
  await settles(A, `!${pinText('entry A')}`, 10000);
  check('an unpin made elsewhere leaves the open list, focus on the entry before', await A.evaluate(`${q('#pins-menu')}.querySelectorAll('.pin-row').length === 1 && ${pinText('entry C')}.contains(document.activeElement)`), await active(A));
  await press(A, 'Escape');
  await waitFor(A, 'pins closed', '!' + listOpen('pins-menu'));

  // 14e. Jump to a pin older than this device keeps: the host's context
  // (message_context) in a dialog; "no longer available" only on not_found.
  const oldSeq = (await say('theo', 'an old pinned message')).message.seq;
  const oldMsg = (await h.api('jamie', 'history', { op: 'sync', channel_id: ch.general, after_seq: oldSeq - 1, limit: 1 })).messages[0];
  await h.fixture.as('jamie', 'history', { op: 'pin_message', channel_id: ch.general, message_id: oldMsg.message_id, pinned: true });
  await waitFor(A, 'it and its pin row synced', `!!${q('#feed')}.querySelector('[data-seq="${oldSeq}"]') && [...document.querySelectorAll('#feed .ev-pin')].length >= 4`, 10000);
  // Evicted from this device (as its cache limit would), drawn again
  // without a sync: the More menu closing redraws the feed.
  await idbRows(A, `if (v.c === ${ch.general} && v.seq === ${oldSeq}) cur.delete()`);
  await redraw();
  await waitFor(A, 'evicted from the feed', `!${q('#feed')}.querySelector('[data-seq="${oldSeq}"]')`);
  const contexts = () => h.fixture.log.filter((x) => x.op === 'message_context').length;
  const requestBeforeContext = h.fixture.request;
  let releaseContext, contextStarted = false;
  const contextGate = new Promise((resolve) => { releaseContext = resolve; });
  h.fixture.request = async (body, headers) => {
    if (body?.request?.command?.op === 'message_context') { contextStarted = true; await contextGate; }
    return requestBeforeContext(body, headers);
  };
  try {
    const opener = `[...document.querySelectorAll('#feed .ev-pin .ev-jump')].at(-1)`;
    await focus(A, opener);
    await press(A, 'Enter');
    await until('context held', () => contextStarted, 5000);
    await focus(A, q('#message'));
    releaseContext();
    await waitFor(A, 'delayed context opened', `${q('#context-dialog')}.open`);
    await press(A, 'Escape');
    await waitFor(A, 'delayed context closed', `!${q('#context-dialog')}.open`);
    check('delayed context returns focus to the initiating Jump', await settles(A, `document.activeElement === ${opener}`));
  } finally { releaseContext(); h.fixture.request = requestBeforeContext; }
  h.fixture.request = async (body, headers) => {
    const result = await requestBeforeContext(body, headers);
    if (body?.request?.command?.op === 'message_context' && result.data?.ok) result.data.result.messages = [];
    return result;
  };
  try {
    await A.evaluate(`[...document.querySelectorAll('#feed .ev-pin .ev-jump')].at(-1).click()`);
    check('context response missing its target is a distinct error', await settles(A, `${q('#channel-description')}.textContent.includes('Couldn’t load that message')`));
  } finally { h.fixture.request = requestBeforeContext; }
  const ctxBefore = contexts();
  await focus(A, q('#head-pins'));
  await press(A, 'Enter');
  await waitFor(A, 'the evicted pin listed', listOpen('pins-menu') + ` && !!${pinText(oldMsg.body.slice(0, 20))}`);
  await focus(A, `${pinText(oldMsg.body.slice(0, 20))}.querySelector('.list-main')`);
  await press(A, 'Enter');
  await settles(A, `!!${q('#context-dialog')}?.open && !!${q('#context-list [aria-current="true"]')}`);
  const ctx = await A.evaluate(`({ head: ${q('#context-heading')}?.textContent, target: ${q('#context-list [aria-current="true"]')}?.textContent ?? '', focused: document.activeElement === ${q('#context-list [aria-current="true"]')}, rows: ${q('#context-list')}?.querySelectorAll('.post, .ev').length, actions: !!${q('#context-list .hovbar')} })`);
  check('Jump to a pin the device no longer holds loads it from the host (message_context) and shows it in context, focused',
    contexts() === ctxBefore + 1 && ctx.head === 'Message in #general' && ctx.target.includes(oldMsg.body.slice(0, 20)) && ctx.focused && ctx.rows > 1 && !ctx.actions, JSON.stringify(ctx));
  check('context rows have no interactive descendants', await A.evaluate(`!${q('#context-list')}.querySelector('button, a[href], input, select, textarea, [tabindex]:not([tabindex="-1"])')`));
  const { root: documentNode } = await A.send('DOM.getDocument', { depth: 0 });
  const { nodeId: listNode } = await A.send('DOM.querySelector', { nodeId: documentNode.nodeId, selector: '#context-list' });
  const { nodes: contextNodes } = await A.send('Accessibility.queryAXTree', { nodeId: listNode });
  const exposed = contextNodes.filter(n => !n.ignored);
  const actionable = exposed.filter(n => ['button', 'link', 'textbox', 'checkbox', 'combobox'].includes(n.role?.value) ||
    (n.role?.value !== 'article' && n.properties?.some(p => p.name === 'focusable' && p.value.value)));
  check('context AX tree exposes message text without actionable descendants',
    exposed.some(n => n.role?.value === 'StaticText' && n.name?.value.includes(oldMsg.body)) && !actionable.length,
    JSON.stringify(actionable.map(n => [n.role?.value, n.name?.value])));
  const ctxAx = await ax(A, '#context-dialog');
  check('the context dialog is a modal dialog named by its heading', ctxAx.role === 'dialog' && ctxAx.modal && ctxAx.name === 'Message in #general', JSON.stringify(ctxAx));
  await press(A, 'Escape');
  await waitFor(A, 'context closed', `!${q('#context-dialog')}?.open`);
  check('Esc closes it, emptied, focus back on Pinned', (await active(A)) === 'head-pins' && await settles(A, `${q('#context-list')}.childElementCount === 0`), await active(A));
  await h.fixture.as('theo', 'history', { op: 'delete_message', channel_id: ch.general, message_id: oldMsg.message_id });
  await A.evaluate(`[...document.querySelectorAll('#feed .ev-pin .ev-jump')].at(-1).click()`);
  check('its pin row\'s Jump, the message deleted on the host: "no longer available" from the host\'s not_found',
    await settles(A, `${q('#channel-description')}.textContent.includes('That message is no longer available')`) && contexts() === ctxBefore + 2, await A.evaluate(`${q('#channel-description')}.textContent`));

  // A stale list_pins response is the only copy of this evicted pin. A Jump
  // from that list must leave the user on a surviving entry after not_found.
  const evictPin = async (m) => {
    await idbRows(A, `if (v.c === ${ch.general} && v.seq === ${m.seq}) cur.delete()`);
    await redraw();
    await waitFor(A, 'pin evicted', `!${q('#feed')}.querySelector('[data-seq="${m.seq}"]')`);
    await A.evaluate(`${q('#head-pins')}.click()`);
    await waitFor(A, 'evicted pin in open list', listOpen('pins-menu') + ` && !!${pinText(m.body)}`);
    await focus(A, `${pinText(m.body)}.querySelector('.list-main')`);
  };
  await evictPin(pc);
  h.fixture.request = async (body, headers) => body?.request?.command?.op === 'message_context'
    ? { status: 200, data: { ok: false, error: 'not_found' } } : requestBeforeContext(body, headers);
  try {
    await press(A, 'Enter');
    check('not_found from Jump removes an evicted pin and focuses the empty open list',
      await settles(A, listOpen('pins-menu') + ` && !${pinText(pc.body)} && ${q('#pins-menu strong')}.textContent.includes('0 of 50') && document.activeElement === ${q('#pins-menu')}`));
  } finally { h.fixture.request = requestBeforeContext; }
  await A.evaluate(`${q('#pins-menu')}.hidePopover()`);
  await waitFor(A, 'pins cleared', `${q('#pins-menu')}.childElementCount === 0`);

  // Inject only the wire event into a successful wait. The host still lists
  // this pin, so neither a refresh nor a local retention timer can pass this.
  const deliverExpiry = async (seqs, pins_removed, thread_roots_changed) => {
    const page = await h.api('jamie', 'history', { op: 'sync', channel_id: ch.general, after_seq: 0, limit: 1 });
    const change_seq = page.current_change_seq + 1;
    let delivered = false;
    h.fixture.request = async (body, headers) => {
      const result = await requestBeforeContext(body, headers);
      if (!delivered && body?.session === h.members.jamie.token && body.request.area === 'events' && result.data?.ok) {
        result.data.result.events.push({ kind: 'expired', channel_id: ch.general, change_seq, seqs, pins_removed, thread_roots_changed });
        delivered = true;
      }
      return result;
    };
    try { await until('expiry delivered through wait', () => delivered, 25000); }
    finally { h.fixture.request = requestBeforeContext; }
  };
  await evictPin(pc);
  const contextAtExpiry = contexts();
  await deliverExpiry([pc.seq], [pc.seq], []);
  check('idle expiry alone removes an evicted pin, updates the count and focuses the open list',
    contexts() === contextAtExpiry && await settles(A, listOpen('pins-menu') + ` && !${pinText(pc.body)} && ${q('#pins-menu strong')}.textContent.includes('0 of 50') && document.activeElement === ${q('#pins-menu')}`));
  await A.evaluate(`${q('#pins-menu')}.hidePopover()`);

  const expRoot = (await say('theo', 'remote retention root')).message;
  const firstLeft = (await reply('mara', expRoot.seq, 'first retained reply')).message;
  const expReply = (await reply('theo', expRoot.seq, 'remote retention latest')).message;
  await waitFor(A, 'retention root synced', `${thr(expRoot.seq)}?.textContent.includes('2 replies')`);
  await A.evaluate(`${thr(expRoot.seq)}.click()`);
  await waitFor(A, 'latest shown in open pane', `!!${post(expReply.body, '#thread-list')}`);
  await deliverExpiry([expReply.seq], [], [{ root_seq: expRoot.seq, thread: {
    reply_count: 1, last_reply_seq: firstLeft.seq, last_reply_at_ms: firstLeft.created_at_ms, last_author_id: firstLeft.author_id,
  } }]);
  check('remote reply expiry updates the feed summary and the open pane',
    await settles(A, `${thr(expRoot.seq)}?.textContent.includes('1 reply') && ${thr(expRoot.seq)}.textContent.includes('Mara') && !${post(expReply.body, '#thread-list')} && !!${post(firstLeft.body, '#thread-list')}`));
  await deliverExpiry([expRoot.seq, firstLeft.seq], [], []);
  check('remote root expiry removes the feed row and closes the pane with the expiry reason',
    await settles(A, `!${post(expRoot.body)} && ${q('#thread-pane')}.hidden && ${q('#channel-description')}.textContent.includes('first message expired')`));
  await A.evaluate(`${q('#thread-close')}.click()`);

  // 14f. A failed mark_thread_read is not kept: the dot comes back and the
  // mark is tried again (backoff); closing and reopening marks at once.
  const marks = () => h.fixture.log.filter((x) => x.op === 'mark_thread_read').length;
  await reply('theo', root.seq, 'one more for the failed mark');
  await waitFor(A, 'unread again', `!${thr(root.seq)}.querySelector('.thr-u').hidden`);
  h.fixture.settings.fail.mark_thread_read = 1;
  let before = marks();
  await A.evaluate(`${thr(root.seq)}.click()`);
  await waitFor(A, 'pane for the failed mark', paneOpen);
  await until('the first mark (refused)', () => marks() >= before + 1);
  check('a refused mark rolls back: the unread dot shows again', await settles(A, `!${thr(root.seq)}.querySelector('.thr-u').hidden`, 900));
  const lastNow = async () => (await repliesTo(root.seq)).at(-1).seq;
  await until('the retry marks it', async () => await threadRead(root.seq) === await lastNow(), 6000).catch(() => {});
  check('the mark is tried again while the pane is open, and the dot goes', marks() >= before + 2 && await settles(A, `${thr(root.seq)}.querySelector('.thr-u').hidden`));
  await A.evaluate(`${q('#thread-close')}.click()`);
  await waitFor(A, 'closed', '!' + paneOpen);
  await reply('theo', root.seq, 'and another');
  await waitFor(A, 'unread once more', `!${thr(root.seq)}.querySelector('.thr-u').hidden`);
  h.fixture.settings.fail.mark_thread_read = 5;
  before = marks();
  await A.evaluate(`${thr(root.seq)}.click()`);
  await waitFor(A, 'pane, refused again', paneOpen);
  await until('refused', () => marks() >= before + 1);
  await A.evaluate(`${q('#thread-close')}.click()`);
  await waitFor(A, 'closed', '!' + paneOpen);
  h.fixture.settings.fail.mark_thread_read = 0;
  before = marks();
  const reopened = Date.now();
  await A.evaluate(`${thr(root.seq)}.click()`);
  await until('reopen marks', async () => await threadRead(root.seq) === await lastNow(), 3000).catch(() => {});
  check('reopening marks at once (the failed read was not kept as done)', Date.now() - reopened < 900 && marks() >= before + 1, String(Date.now() - reopened));
  await A.evaluate(`${q('#thread-close')}.click()`);
  await waitFor(A, 'closed', '!' + paneOpen);

  // A mark held in flight must not drain another pending mark after close.
  const originalRequest = h.fixture.request;
  let releaseMark, markCalls = 0;
  const heldMark = new Promise((resolve) => { releaseMark = resolve; });
  h.fixture.request = async (body, headers) => {
    if (body?.request?.command?.op === 'mark_thread_read') {
      markCalls++;
      if (markCalls === 1) await heldMark;
    }
    return originalRequest(body, headers);
  };
  try {
    await reply('theo', root.seq, 'held mark first');
    await waitFor(A, 'held reply in thread row', `${thr(root.seq)}?.classList.contains('is-unread')`);
    await A.evaluate(`${thr(root.seq)}.click()`);
    await until('first mark held', () => markCalls === 1, 10000);
    await reply('theo', root.seq, 'held mark second');
    await waitFor(A, 'second held reply displayed', `!!${post('held mark second', '#thread-list')}`);
    await A.evaluate(`${q('#thread-close')}.click()`);
    releaseMark();
    await new Promise((resolve) => setTimeout(resolve, 600));
    check('closing a pane cancels pending marks after an in-flight mark', markCalls === 1, String(markCalls));
  } finally { releaseMark(); h.fixture.request = originalRequest; }

  const otherRoot = (await say('theo', 'direct switch destination')).message;
  const destination = (await reply('theo', otherRoot.seq, 'destination unread')).message;
  const firstHeld = (await reply('theo', root.seq, 'switch first held')).message;
  await waitFor(A, 'both switchable threads', `!!${thr(otherRoot.seq)} && ${thr(root.seq)}?.classList.contains('is-unread')`);
  let releaseSwitch;
  const switchGate = new Promise(resolve => { releaseSwitch = resolve; });
  const switchCalls = [];
  h.fixture.request = async (body, headers) => {
    const cmd = body?.request?.command;
    if (cmd?.op === 'mark_thread_read') {
      switchCalls.push([cmd.root_seq, cmd.seq]);
      if (cmd.root_seq === root.seq && switchCalls.length === 1) await switchGate;
    }
    return originalRequest(body, headers);
  };
  try {
    await A.evaluate(`${thr(root.seq)}.click()`);
    await until('first mark held across switch', () => switchCalls.length > 0);
    await reply('theo', root.seq, 'switch second rendered');
    await waitFor(A, 'second reply rendered before switch', `!!${post('switch second rendered', '#thread-list')}`);
    await A.evaluate(`${thr(otherRoot.seq)}.click()`);
    await waitFor(A, 'destination pane rendered', `!!${post('destination unread', '#thread-list')}`);
    releaseSwitch();
    await until('destination read', async () => await threadRead(otherRoot.seq) === destination.seq);
    check('switching roots discards the queued mark for the previous root',
      JSON.stringify(switchCalls) === JSON.stringify([[root.seq, firstHeld.seq], [otherRoot.seq, destination.seq]]), JSON.stringify(switchCalls));
  } finally { releaseSwitch(); h.fixture.request = originalRequest; }
  await A.evaluate(`${q('#thread-close')}.click()`);

  const staleRoot = (await say('theo', 'delayed expiry root')).message;
  const remaining = (await reply('theo', staleRoot.seq, 'will be deleted')).message;
  const expired = (await reply('theo', staleRoot.seq, 'will expire first')).message;
  await waitFor(A, 'two replies before retention', `${thr(staleRoot.seq)}?.textContent.includes('2 replies')`);
  let releaseExpiry, waiting = false, heldCursor, consumed = false;
  const expiryGate = new Promise(resolve => { releaseExpiry = resolve; });
  h.fixture.request = async (body, headers) => {
    const reader = body?.session === h.members.jamie.token && body.request.area === 'events';
    if (reader) {
      waiting = true;
      if (heldCursor !== undefined && body.request.command.since === heldCursor) consumed = true;
    }
    const result = await originalRequest(body, headers);
    if (reader && result.data?.result?.events.some(e => e.kind === 'expired' && e.seqs.includes(expired.seq))) {
      heldCursor = result.data.result.seq;
      await expiryGate;
    }
    return result;
  };
  try {
    await until('event wait intercepted', () => waiting);
    await expireFixtureRows(h, ch.general, [expired.seq]);
    await until('committed expiry held', () => heldCursor !== undefined);
    await h.fixture.as('theo', 'history', { op: 'delete_message', channel_id: ch.general, message_id: remaining.message_id });
    await A.evaluate('window.dispatchEvent(new Event("noise:refresh")); void 0');
    await waitFor(A, 'later sync removed the summary', `!${thr(staleRoot.seq)}`);
    releaseExpiry();
    await until('client consumed delayed expiry', () => consumed);
    check('delayed expiry cannot restore the reply count cleared by a later sync', await A.evaluate(`!${thr(staleRoot.seq)}`));
  } finally { releaseExpiry(); h.fixture.request = originalRequest; }

  // A chat event can carry newer thread state before its sync is rendered.
  await A.evaluate(`${thr(root.seq)}.click()`);
  await waitFor(A, 'pane before held sync', paneOpen);
  await until('initial mark completed', async () => await threadRead(root.seq) === await lastNow());
  const renderedBefore = lastNow();
  let releaseSync, syncHeld = false;
  const syncGate = new Promise((resolve) => { releaseSync = resolve; });
  const savedRequest = h.fixture.request;
  h.fixture.request = async (body, headers) => {
    if (body?.session === h.members.jamie.token && body?.request?.command?.op === 'sync' && body.request.command.channel_id === ch.general) {
      syncHeld = true;
      await syncGate;
    }
    return savedRequest(body, headers);
  };
  const logBeforeSync = h.fixture.log.length;
  try {
    await reply('theo', root.seq, 'reply behind held sync');
    await until('sync held after chat', () => syncHeld);
    await wait(800);
    const sent = h.fixture.log.slice(logBeforeSync).filter((x) => x.op === 'mark_thread_read' && x.root_seq === root.seq);
    check('chat before sync never marks beyond the rendered reply', sent.every((x) => x.seq <= renderedBefore) && !(await A.evaluate(`!!${post('reply behind held sync', '#thread-list')}`)), JSON.stringify(sent));
  } finally { releaseSync(); h.fixture.request = savedRequest; }
  await waitFor(A, 'reply after sync release', `!!${post('reply behind held sync', '#thread-list')}`);
  await A.evaluate(`${q('#thread-close')}.click()`);

  // 14h. Search (work package 5) with threads (WP6+WP11 merge final-review
  // fixes 1 and 2): a main-feed result older than this device keeps opens
  // in a window of main-feed neighbours only (a thread's replies between
  // them neither take the host's context slots nor show in the feed); a
  // reply's result opens its thread pane on the reply, kept here or not,
  // never the feed.
  {
    const searchOpen = `document.body.dataset.search === 'open'`;
    const searchKey = (k) => A.evaluate(`${q('#search-input')}.dispatchEvent(new KeyboardEvent('keydown', { key: ${JSON.stringify(k)}, bubbles: true, cancelable: true })); void 0`);
    const searchFor = async (text) => {
      await A.evaluate(`document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', ctrlKey: true, bubbles: true, cancelable: true })); void 0`);
      await waitFor(A, 'search open', searchOpen);
      await A.evaluate(`(() => { const i = ${q('#search-input')}; i.focus(); i.value = ${JSON.stringify(text)}; i.setSelectionRange(i.value.length, i.value.length); i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
      await searchKey('Enter');
      await waitFor(A, text + ' found', `!${q('#search-pane .res-note')}.textContent.includes('Searching') && document.querySelectorAll('#search-pane .rcard').length === 1 && ${q('#search-pane .rcard')}.textContent.includes(${JSON.stringify(text)})`);
    };
    const stored = (seq) => A.evaluate(`new Promise((res, rej) => { const r = indexedDB.open('noise-offline-v1');
      r.onsuccess = () => { const db = r.result, g = db.transaction('messages').objectStore('messages').getAll();
        g.onsuccess = () => { db.close(); res(g.result.some((m) => m.c === ${ch.general} && m.seq === ${seq})); }; g.onerror = () => rej(g.error); };
      r.onerror = () => rej(r.error); })`);
    // Drop #general's stored rows from..to, as the cache limit does, and
    // tell the page as another tab would (offline.mjs announceRows).
    const evict = (from, to) => A.evaluate(`new Promise((res, rej) => { const r = indexedDB.open('noise-offline-v1');
      r.onsuccess = () => { const db = r.result, tx = db.transaction(['messages'], 'readwrite'), st = tx.objectStore('messages'), g = st.getAll();
        let gone = [];
        g.onsuccess = () => { gone = g.result.filter((m) => m.c === ${ch.general} && m.seq >= ${from} && m.seq <= ${to}); for (const m of gone) st.delete([m.p, m.c, m.seq]); };
        tx.oncomplete = () => { db.close(); const p = gone[0]?.p;
          if (p) { const bc = new BroadcastChannel('noise-rows-v1:' + p); bc.postMessage({ p, channel: ${ch.general}, seqs: gone.map((m) => m.seq), removed: true }); bc.close(); }
          res(gone.length); };
        tx.onerror = () => rej(tx.error); };
      r.onerror = () => rej(r.error); })`);
    const contextAsks = () => h.fixture.log.filter((x) => x.op === 'context');
    const leaveWindow = async () => {
      if (await A.evaluate(paneOpen)) await A.evaluate(`${q('#thread-close')}.click()`);
      if (await A.evaluate(searchOpen)) await searchKey('Escape');
      await waitFor(A, 'search closed', `!(${searchOpen})`);
      if (await A.evaluate(`!!${q('#feed .feed-window-btn')}`)) await A.evaluate(`${q('#feed .feed-window-btn')}.click()`);
      else if (await A.evaluate(`!!${q('#feed [data-window]')}`)) await A.evaluate(`document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })); void 0`);
      await waitFor(A, 'window gone', `!${q('#feed [data-window]')} && ${q('#thread-pane')}.hidden`);
    };
    // Each case on its own: a failure is reported and the next goes on.
    const item = async (name, fn) => {
      try { await fn(); } catch (e) { check(name, false, e.message); }
      await leaveWindow().catch(() => {});
    };

    // A reply this device keeps: the feed shows its root meanwhile; Enter
    // opens the pane on the reply.
    const kept = 'a reply search hit kept here: the feed shows its root (never the reply), Enter opens its thread on the reply, marked and focused';
    await item(kept, async () => {
      const cobalt = (await reply('mara', root.seq, 'cobalt thread reply')).message;
      await until('cobalt kept', () => stored(cobalt.seq));
      await searchFor('cobalt');
      await searchKey('ArrowDown');
      await waitFor(A, 'cobalt picked', `${q('#feed .post.is-jumped')}?.dataset.seq === '${root.seq}'`);
      const picked = await A.evaluate(`({ inFeed: !!${post('cobalt thread reply')}, bar: ${q('#search-ctxbar')}.hidden ? null : ${q('#search-ctxbar')}.textContent })`);
      await searchKey('Enter');
      await waitFor(A, 'cobalt thread open', `!(${searchOpen}) && ${paneOpen} && !!${q(`#thread-list .post[data-seq="${cobalt.seq}"]`)}`);
      const landed = await A.evaluate(`(() => { const r = ${q(`#thread-list .post[data-seq="${cobalt.seq}"]`)};
        return { title: ${q('#thread-title')}.textContent, jumped: r.classList.contains('is-jumped'), focused: document.activeElement === r, inFeed: !!${post('cobalt thread reply')} }; })()`);
      check(kept, !picked.inFeed && !!picked.bar && landed.title === 'config that fixed my stutter' && landed.jumped && landed.focused && !landed.inFeed, JSON.stringify({ picked, landed }));
    });

    // A thread this device no longer keeps (root and replies): the host's
    // context for the reply is its thread; the pane opens on the reply.
    const notKept = 'a reply search hit older than this device keeps: the host\'s context is its thread, the feed shows only its root, Enter opens its pane on the reply';
    await item(notKept, async () => {
      const saffron = (await say('theo', 'saffron root message')).message;
      const one = (await reply('mara', saffron.seq, 'saffron reply one')).message;
      const two = (await reply('jamie', saffron.seq, 'saffron reply two')).message;
      for (let i = 1; i <= 2; i++) await say('theo', 'after saffron ' + i);
      await until('saffron kept', () => stored(two.seq));
      await evict(saffron.seq, two.seq);
      await until('saffron evicted', async () => !(await stored(saffron.seq)) && !(await stored(two.seq)));
      await redraw();
      await waitFor(A, 'saffron gone from the feed', `!${post('saffron root message')}`);
      const asked = contextAsks().length;
      await searchFor('saffron reply two');
      await searchKey('ArrowDown');
      await waitFor(A, 'saffron picked', `${q('#feed .post.is-jumped')}?.dataset.seq === '${saffron.seq}'`);
      const pickedOld = await A.evaluate(`({ replyInFeed: !!${post('saffron reply')}, window: ${q('#feed .post.is-jumped')}.hasAttribute('data-window') })`);
      await searchKey('Enter');
      await waitFor(A, 'saffron thread open', `!(${searchOpen}) && ${paneOpen} && !!${q(`#thread-list .post[data-seq="${two.seq}"]`)}`);
      const landedOld = await A.evaluate(`(() => { const r = ${q(`#thread-list .post[data-seq="${two.seq}"]`)};
        return { title: ${q('#thread-title')}.textContent, lines: [...document.querySelectorAll('#thread-list .post')].map((p) => Number(p.dataset.seq)),
          jumped: r.classList.contains('is-jumped'), focused: document.activeElement === r, replyInFeed: !!${post('saffron reply')} }; })()`);
      const ask = contextAsks().slice(asked);
      check(notKept,
        ask.some((x) => x.seq === two.seq) && !pickedOld.replyInFeed && pickedOld.window && landedOld.title === 'saffron root message'
          && JSON.stringify(landedOld.lines) === JSON.stringify([one.seq, two.seq]) && landedOld.jumped && landedOld.focused && !landedOld.replyInFeed,
        JSON.stringify({ ask, pickedOld, landedOld }));
      await leaveWindow();
      check('the pane from a window root goes quietly with the window', await A.evaluate(`!${q('#channel-description')}.textContent.includes('no longer available')`));
    });

    // A main-feed hit older than this device keeps, with more of a thread's
    // replies after it than the host's context takes (15 a side): its
    // window holds its main-feed neighbours, the replies stay out.
    const mainHit = 'a main-feed hit older than this device keeps: its window holds main-feed neighbours on both sides, no thread reply takes their place or shows in the feed';
    await item(mainHit, async () => {
      const ivoryRoot = (await say('theo', 'ivory thread root')).message;
      const ivoryBefore = (await say('theo', 'ivory neighbour before')).message;
      const ivory = (await say('theo', 'ivory target line')).message;
      for (let i = 1; i <= 16; i++) await reply('mara', ivoryRoot.seq, 'ivory reply ' + i);
      const ivoryAfter = (await say('theo', 'ivory neighbour after')).message;
      for (let i = 1; i <= 2; i++) await say('theo', 'after ivory ' + i);
      await until('ivory kept', () => stored(ivoryAfter.seq));
      await evict(ivoryRoot.seq, ivoryAfter.seq);
      await until('ivory evicted', async () => !(await stored(ivory.seq)) && !(await stored(ivoryAfter.seq)));
      await redraw();
      await waitFor(A, 'ivory gone from the feed', `!${post('ivory target line')}`);
      await searchFor('ivory target');
      await searchKey('ArrowDown');
      await waitFor(A, 'ivory window', `(${q('#feed .post.is-jumped')}?.textContent.includes('ivory target line') ?? false) && ${q('#feed .post.is-jumped')}.hasAttribute('data-window')`);
      const ivoryWin = await A.evaluate(`({ rows: [...document.querySelectorAll('#feed [data-window]')].map((r) => r.textContent),
        feed: [...document.querySelectorAll('#feed .post')].slice(-12).map((r) => (r.hasAttribute('data-window') ? 'W ' : 'K ') + r.dataset.seq + ' ' + r.querySelector('.post-text')?.textContent),
        replies: [...document.querySelectorAll('#feed .post')].filter((p) => p.textContent.includes('ivory reply')).length })`);
      check(mainHit,
        ivoryWin.replies === 0 && ivoryWin.rows.some((t) => t.includes('ivory neighbour before')) && ivoryWin.rows.some((t) => t.includes('ivory neighbour after'))
          && ivoryWin.rows.some((t) => t.includes('ivory thread root')), JSON.stringify(ivoryWin));
    });
  }

  // 15. 820 x 560: a modal drawer like Members.
  await size(A, 820, 560);
  await waitFor(A, 'compact', `document.body.dataset.layout === 'compact'`);
  await A.evaluate(`${thr(root.seq)}.scrollIntoView({ block: 'center' })`);
  await focus(A, thr(root.seq));
  await press(A, 'Enter');
  await waitFor(A, 'drawer', paneOpen);
  const drawer = await A.evaluate(`(() => { const p = ${q('#thread-pane')}, r = p.getBoundingClientRect(), s = ${q('#thread-scrim')};
    // The conversation wrapper can make the whole stage inert.
    return { pos: getComputedStyle(p).position, w: r.width, right: Math.round(r.right), scrim: s.checkVisibility(), head: ${q('#channel-head')}.inert, stage: !!${q('#stage-split')}.closest('[inert]'), nav: ${q('#navigation')}.inert, focus: document.activeElement.id }; })()`);
  check('820: the pane is a drawer (360 px, scrim), the rest inert, focus inside', drawer.pos === 'absolute' && drawer.w === 360 && drawer.right === 820 && drawer.scrim && drawer.head && drawer.stage && drawer.nav && drawer.focus === 'thread-message', JSON.stringify(drawer));
  const drawerTree = await ax(A, '#thread-pane');
  check('820: the drawer is a modal dialog (aria-modal) named by the pane header', drawerTree.role === 'dialog' && drawerTree.modal && drawerTree.name.includes('config that fixed my stutter'), JSON.stringify(drawerTree));
  // Tab and Shift+Tab cycle the drawer's stops fully, both ways: from the
  // reply box round every stop (a line's toolbar shows as focus enters it)
  // and back to the reply box, never leaving the drawer.
  const here = `(() => { const a = document.activeElement; return ${q('#thread-pane')}.contains(a) ? (a.id || a.getAttribute('aria-label') || a.className) + '|' + [...${q('#thread-pane')}.querySelectorAll('*')].indexOf(a) : 'OUT:' + a.tagName; })()`;
  const walk = async (shift) => {
    await focus(A, q('#thread-message'));
    const start = await A.evaluate(here), seen = [];
    for (let i = 0; i < 120; i++) {
      await press(A, 'Tab', { shift });
      const at = await A.evaluate(here);
      seen.push(at);
      if (at === start || at.startsWith('OUT')) break;
    }
    return { start, seen };
  };
  const fwd = await walk(false);
  // The reply box's tools (emoji, GIF, commands; rc.4) come after it.
  const TOOLS = ['thread-attach', 'thread-emoji', 'thread-gif'];
  check('820: Tab cycles every stop in the drawer and wraps back to the reply box (forward)', fwd.seen.at(-1) === fwd.start && !fwd.seen.some((x) => x.startsWith('OUT')) && TOOLS.every((t, i) => fwd.seen[i].startsWith(t)) && fwd.seen[3].startsWith('thread-close') && fwd.seen.some((x) => x.startsWith('More')) && fwd.seen.length > 8, JSON.stringify(fwd));
  const back = await walk(true);
  check('820: Shift+Tab cycles every stop in the drawer and wraps back to the reply box (backward)', back.seen.at(-1) === back.start && !back.seen.some((x) => x.startsWith('OUT')) && back.seen.at(-5).startsWith('thread-close') && [...TOOLS].reverse().every((t, i) => back.seen.at(-4 + i).startsWith(t)) && back.seen.filter((x) => x.startsWith('post-who')).length === fwd.seen.filter((x) => x.startsWith('post-who')).length, JSON.stringify(back));
  await focus(A, q('#thread-message'));
  await press(A, 'Escape');
  await waitFor(A, 'drawer closed', '!' + paneOpen);
  check('820: Esc closes the drawer, inert lifted, focus back on the thread row', await A.evaluate(`!${q('#channel-head')}.inert && !${q('#stage-split')}.closest('[inert]') && document.activeElement === ${thr(root.seq)}`), await active(A));
  // The lists from More (the header folds them there).
  await focus(A, q('#head-more'));
  await press(A, 'Enter');
  await waitFor(A, 'More', `${q('#head-menu')}.matches(':popover-open')`);
  const more = await A.evaluate(`[...${q('#head-menu')}.querySelectorAll('button')].map((b) => [b.textContent, b.getAttribute('aria-disabled')])`);
  check('820: More lists Threads and Pinned messages, enabled', more.some(([t, d]) => t === 'Threads' && d === null) && more.some(([t, d]) => t === 'Pinned messages' && d === null), JSON.stringify(more));
  await A.evaluate(`[...${q('#head-menu')}.querySelectorAll('button')].find((b) => b.textContent === 'Threads').focus()`);
  await press(A, 'Enter');
  await waitFor(A, 'threads list under More', listOpen('threads-menu'));
  await press(A, 'Enter');
  await waitFor(A, 'drawer from the list', paneOpen);
  await press(A, 'Escape');
  await waitFor(A, 'drawer closed', '!' + paneOpen);
  check('820: a thread opened from More\'s list returns focus to More', (await active(A)) === 'head-more', await active(A));

  // 16. 390 x 844, a touch phone: a full-screen sheet; 44 px targets.
  await A.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
  await A.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await waitFor(A, 'phone', `document.body.dataset.layout === 'phone'`);
  await A.evaluate(`${thr(root.seq)}.scrollIntoView({ block: 'center' })`);
  check('phone: the thread row is a 44 px target', await A.evaluate(`${thr(root.seq)}.getBoundingClientRect().height >= 44`));
  await A.evaluate(`${thr(root.seq)}.click()`);
  await waitFor(A, 'sheet', paneOpen);
  await A.evaluate(`${q('#thread-message')}.value = 'x'; ${q('#thread-message')}.dispatchEvent(new Event('input'))`);
  check('phone (coarse pointer): Send shows once there is text', await A.evaluate(`matchMedia('(pointer: coarse)').matches && !${q('#thread-send')}.hidden`));
  const sheetTree = await ax(A, '#thread-pane');
  check('phone: the sheet is a modal dialog named by the pane header', sheetTree.role === 'dialog' && sheetTree.modal && sheetTree.name.startsWith('Thread'), JSON.stringify(sheetTree));
  const sheet = await A.evaluate(`(() => { const r = ${q('#thread-pane')}.getBoundingClientRect(); return [r.left, r.top, r.width, r.height]; })()`);
  check('phone: the pane is a full-screen sheet', JSON.stringify(sheet) === JSON.stringify([0, 0, 390, 844]), JSON.stringify(sheet));
  // WebKit can pan and shrink just the visual viewport for a keyboard.
  // Resizing the whole device here would let a layout-sized sheet pass.
  const keyboardSheet = await A.evaluate(`(async () => {
    const vv = visualViewport;
    const settle = () => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    try {
      Object.defineProperty(vv, 'height', { configurable: true, value: 480 });
      Object.defineProperty(vv, 'offsetTop', { configurable: true, value: 80 });
      vv.dispatchEvent(new Event('resize'));
      await settle();
      const pane = document.querySelector('#thread-pane').getBoundingClientRect();
      const send = document.querySelector('#thread-send').getBoundingClientRect();
      return { top: pane.top, bottom: pane.bottom, send: send.bottom };
    } finally {
      delete vv.height;
      delete vv.offsetTop;
      vv.dispatchEvent(new Event('resize'));
      await settle();
    }
  })()`);
  check('phone: thread replies follow the keyboard viewport', keyboardSheet.top === 80 &&
    keyboardSheet.bottom === 560 && keyboardSheet.send <= 560 && keyboardSheet.send > 480, JSON.stringify(keyboardSheet));
  const tiny = await tinyTargets(A, '#thread-pane');
  check('phone: every control in the sheet is a 44 px target', tiny.length === 0, JSON.stringify(tiny));
  const touchActions = await A.evaluate(`(() => {
    const rows = [...document.querySelectorAll('#thread-list .post')];
    const visible = () => rows.filter(r => r.querySelector('.post-more')?.checkVisibility());
    const resting = document.activeElement.id === 'thread-message' && !visible().length;
    const fits = rows.every(row => {
      row.focus();
      const action = row.querySelector('.post-more').getBoundingClientRect(), box = row.getBoundingClientRect();
      return visible().length === 1 && visible()[0] === row && action.height >= 44 && action.width >= 44 && action.top >= box.top && action.bottom <= box.bottom + 1;
    });
    document.querySelector('#thread-message').focus();
    return { resting, fits };
  })()`);
  check('phone: reply actions are hidden at rest and only the focused line exposes its 44 px target', touchActions.resting && touchActions.fits, JSON.stringify(touchActions));
  await A.evaluate(`${q('#thread-message')}.value = ''; ${q('#thread-message')}.dispatchEvent(new Event('input'))`);
  await A.evaluate(`${q('#thread-close')}.click()`);
  await waitFor(A, 'sheet closed', '!' + paneOpen);
  await A.evaluate("document.querySelector('#head-threads').click()");
  await waitFor(A, 'phone threads list', listOpen('threads-menu'));
  await A.evaluate(`document.querySelector('#threads-menu [data-key="t:${root.seq}"] button').click()`);
  await waitFor(A, 'phone thread from list', paneOpen);
  await A.evaluate("document.querySelector('#thread-close').click()");
  check('W96: closing a phone thread returns to its row in the bottom sheet', await settles(A,
    `document.activeElement.matches('#threads-menu [data-key="t:${root.seq}"] button') && Math.abs(document.querySelector('#threads-menu').getBoundingClientRect().bottom - innerHeight) <= 1`));
  await A.evaluate("document.querySelector('#threads-menu .list-close').click()");
  // A pin to measure (as Jamie, through the fixture; its row syncs here).
  const pinRows = await A.evaluate(`document.querySelectorAll('#feed .ev-pin').length`);
  await h.fixture.as('jamie', 'history', { op: 'pin_message', channel_id: ch.general, message_id: root.message_id, pinned: true });
  await waitFor(A, 'pin row synced', `document.querySelectorAll('#feed .ev-pin').length > ${pinRows}`, 10000);
  await A.evaluate(`${q('#head-more')}.click()`);
  await waitFor(A, 'More', `${q('#head-menu')}.matches(':popover-open')`);
  await A.evaluate(`[...${q('#head-menu')}.querySelectorAll('button')].find((b) => b.textContent === 'Pinned messages').click()`);
  // (measured once the opening scale transition has settled)
  await waitFor(A, 'pins on the phone', listOpen('pins-menu') + ` && !!${q('#pins-menu .pin-row')} && getComputedStyle(${q('#pins-menu')}).transform === 'none'`);
  const tinyPins = await tinyTargets(A, '#pins-menu');
  check('phone: Pinned entries and Unpin are 44 px targets', tinyPins.length === 0, JSON.stringify(tinyPins));
  check('W96: Pinned sits at the bottom of the visible phone viewport', await A.evaluate(
    "Math.abs(document.querySelector('#pins-menu').getBoundingClientRect().bottom - innerHeight) <= 1"));
  await A.evaluate(`document.querySelector('#pins-menu [data-key="p:${root.message_id}"] .list-act').click()`);
  await waitFor(A, 'Undo after unpin', "!!document.querySelector('#pins-menu .pin-undo button')");
  await until('unpin reaches host', async () => !(await isPinned(ch.general, root.message_id)));
  await A.evaluate("document.querySelector('#pins-menu .pin-undo button').click()");
  await until('pin restored', async () => await isPinned(ch.general, root.message_id));
  check('W96: Undo restores the original pin', await settles(A,
    `!!document.querySelector('#pins-menu [data-key="p:${root.message_id}"]') && !document.querySelector('#pins-menu .pin-undo')`));
  await A.evaluate(`${q('#pins-menu')}.hidePopover()`);

  // 17. A session lock closes the pane and empties the lists (decision 11).
  await A.send('Emulation.setTouchEmulationEnabled', { enabled: false });
  await size(A, 1440, 900);
  await waitFor(A, 'wide', `document.body.dataset.layout === 'wide'`);
  await A.evaluate(`${thr(root.seq)}.click()`);
  await waitFor(A, 'pane before lock', paneOpen);
  await A.evaluate(`${q('#head-pins')}.click()`);
  await waitFor(A, 'pins before lock', listOpen('pins-menu'));
  await h.api('jamie', 'account', { op: 'sign_out' });
  await A.evaluate(`window.dispatchEvent(new Event('noise:refresh')); void 0`);
  await waitFor(A, 'locked', `${q('#session-banner')}?.hidden === false`, 20000);
  check('a session lock closes the pane and empties the lists', await A.evaluate(`${q('#thread-pane')}.hidden && ${q('#thread-list')}.childElementCount === 0 && ${q('#pins-menu')}.childElementCount === 0 && !${q('#pins-menu')}.matches(':popover-open')`));
  check('part 1: no page errors', A.pageErrors.length === 0, JSON.stringify(A.pageErrors));
} finally {
  for (const b of browsers.splice(0)) await b.close().catch(() => {});
  await h.close();
}

const failed = results.filter(([, ok]) => !ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed`);
if (failed.length) process.exit(1);
