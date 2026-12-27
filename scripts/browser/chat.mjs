// Text chat check (UX work package 3): grouping and the gutter time, safe
// markdown (no markup or script from message text), code blocks, mentions,
// the go-live row and its Watch button, the hover toolbar from the keyboard,
// the More menu, replies and jumping to the original, the NEW divider, the
// unread and jump-to-present bars, Esc to mark read, the Send button state,
// slash commands, the empty channel and message density; feed updates that
// keep an open editor, menu, focus, scroll and images; spoilers without
// previews (also with text right after the closing ||); the Unsent list and
// Send text only; one send per queue operation (no duplicate when an
// earlier send's sync finishes); per-channel slash drafts across /join,
// /nick and channel switches, and refused /join and /watch keeping the
// command; edits and reactions to old messages; the jump bar for a channel's
// first unread messages; "was live" on phones after a stream ends; Seen in
// Server following edits frame by frame; a whole-document leak scan after
// concealing edits and deletes with every surface open; channel and session
// teardowns (revoked access, a lapsed lease, sign-out and a session lock in
// another tab, retention expiry) and favorites per profile. Runs against the
// dev-ui harness with its voice members (Mara streams):
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/chat.mjs [--binary path]
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, click, retryingApi, wait } from './util.mjs';

const binaryArg = process.argv.indexOf('--binary');

const { until, waitFor } = poller(150);
// A second tab signing in. On a busy PC this has taken 40 s; a request past
// the client's own 15 s limit leaves the sign-in form with a message, so say
// what the tab shows when it fails.
const tabSignedIn = (run, expression) => until('second tab signed in', () => run(expression), 90000).catch(async (e) => {
  throw Error(e.message + ' — the tab shows: ' + await run("JSON.stringify({ path: location.pathname, panesHidden: document.querySelector('#panes')?.hidden, composer: document.querySelector('#message')?.getAttribute('aria-label'), rows: document.querySelectorAll('#feed .post').length, text: document.body.innerText.replace(/\\s+/g, ' ').slice(0, 300) })").catch(() => 'nothing'));
});
const size = (b, width, height) => b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
// The feed row whose text includes `text` (a JS expression).
const post = (text) => `[...document.querySelectorAll('#feed .post')].find((p) => p.textContent.includes(${JSON.stringify(text)}))`;
// The feed row of a message, by id (for text that is inside a spoiler).
const rowOf = (id) => `document.querySelector('#feed [data-key="m:${id}"]')`;
const key = (b, k, opts = {}, target = 'document.activeElement') =>
  b.evaluate(`${target}.dispatchEvent(new KeyboardEvent('keydown', { key: ${JSON.stringify(k)}, bubbles: true, cancelable: true, ...${JSON.stringify(opts)} })); void 0`);
// Dispatch a keydown; true when a handler prevented its default.
const prevented = (b, k, opts = {}, target = 'document.activeElement') =>
  b.evaluate(`!${target}.dispatchEvent(new KeyboardEvent('keydown', { key: ${JSON.stringify(k)}, bubbles: true, cancelable: true, ...${JSON.stringify(opts)} }))`);
const chan = (id) => `#channels button[data-id="${id}"]`;
const composer = (b) => b.evaluate(q('#message') + '.value');
const statusText = (b) => b.evaluate(q('#channel-description') + '.textContent');
// Hold every host request whose command op is `op` until window.release[op]().
const holdOp = (b, op) => b.evaluate(`(() => {
  window.release ??= {};
  window.realFetch ??= window.fetch;
  let open;
  const gate = new Promise((r) => (open = r));
  window.release[${JSON.stringify(op)}] = open;
  window.fetch = function (url, init) {
    try { if (JSON.parse(init?.body || '{}').request?.command?.op === ${JSON.stringify(op)}) return gate.then(() => window.realFetch(url, init)); } catch {}
    return window.realFetch(url, init);
  };
})()`);
async function openCommands(b) {
  await b.evaluate("window.dispatchEvent(new CustomEvent('noise:palette',{cancelable:true}))");
  await waitFor(b, 'palette open', q('#palette') + '.open');
  await b.evaluate("(()=>{ const f=document.getElementById('palette-input'); f.value='commands'; f.dispatchEvent(new Event('input',{bubbles:true})); })()");
  await waitFor(b, 'commands action', q('#palette [data-id=commands]'));
  await click(b, '#palette [data-id=commands]');
  await waitFor(b, 'commands open', '!' + q('#slash-pop') + '.hidden');
}
const type = (b, text) => b.evaluate(`(() => { const m = ${q('#message')}; m.focus(); m.value = ${JSON.stringify(text)}; m.dispatchEvent(new Event('input', { bubbles: true })); })()`);

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: true, sessionFile: false, binary: binaryArg > 0 ? process.argv[binaryArg + 1] : undefined, log: () => {} });
const browsers = [];
const hostApi = retryingApi(h);
const general = h.channels.general;
// The whole channel from the host, page by page (inline images make pages short).
const history = async () => {
  const all = [];
  for (let after = 0; ;) {
    const page = await hostApi('jamie', 'history', { op: 'sync', channel_id: general, after_seq: after });
    all.push(...page.messages);
    if (!page.has_more || page.next_after_seq <= after) return all;
    after = page.next_after_seq;
  }
};
try {
  const b = await launchBrowser({ label: 'chat', disableGpu: true });
  browsers.push(b);
  await size(b, 1440, 900);
  // rc.11: go-live rows show only with Stream activity in chat on.
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: "try { localStorage.setItem('noise.chat.stream-activity.v1', 'on'); } catch {}" });
  await b.navigate(h.signInUrl('jamie'));
  await waitFor(b, 'signed in', "!document.querySelector('#panes').hidden && document.querySelector('#feed').textContent.includes('joining after Mara')", 30000);

  // Grouping: Mara's two lines share one header; the second shows its time in the gutter.
  assert.equal(await b.evaluate(`${post("here's the frame-time graph")}.classList.contains('is-cont')`), true);
  assert.equal(await b.evaluate(`!!${post("here's the frame-time graph")}.querySelector(':scope > time.gut[datetime]')`), true);
  assert.equal(await b.evaluate(`${post('patch notes')}.querySelector('.post-who').textContent`), 'Mara');
  // Jules is a moderator: a Mod chip; the owner gets none.
  assert.equal(await b.evaluate(`${post('config that fixed')}.querySelector('.role')?.textContent`), 'Mod');
  assert.equal(await b.evaluate(`${post('joining after Mara')}.querySelector('.role')`), null);
  // Fenced code: language label, Copy, colouring; text is unchanged.
  const code = await b.evaluate(`(() => { const p = ${post('config that fixed')}; return { lang: p.querySelector('.code-lang')?.textContent, copy: !!p.querySelector('.codew button.cpy'), text: p.querySelector('pre.code').textContent, kinds: [...p.querySelectorAll('pre.code span')].map((s) => s.className) }; })()`);
  assert.equal(code.lang, 'toml');
  assert.ok(code.copy);
  assert.equal(code.text, '# Settings → Streaming (browser)\ncodec = "auto"  # hardware AV1, then H.264, VP9, VP8\nfps   = 60');
  assert.ok(code.kinds.includes('cm') && code.kinds.includes('s') && code.kinds.includes('n'));
  // Theo mentions Jamie: highlighted row, an @ chip, and (edited).
  const mention = await b.evaluate(`(() => { const p = ${post('can you stream the 4K build')}; return { row: p.classList.contains('is-mention'), chip: p.querySelector('.men.is-me')?.textContent, edited: p.querySelector('.edited')?.textContent }; })()`);
  assert.deepEqual(mention, { row: true, chip: '@Jamie', edited: '(edited)' });
  // Inline code in Jamie's reply.
  assert.equal(await b.evaluate(`${post('joining after Mara')}.querySelectorAll('.post-text code.md-code').length`), 3);

  // NEW sits at the first message after the seeded read marker (Jules).
  assert.equal(await b.evaluate(`${q('#feed .newline')}.nextElementSibling.textContent.includes('config that fixed')`), true);

  // A6 (audit): an inline image over the auto-load limit (or one that is not
  // on this device while offline) shows its Show button / "Not downloaded yet"
  // at full strength with no endless shimmer; Show then loads it.
  const waiting = await b.evaluate(`(async () => {
    const { AttachmentList, AUTO_IMAGE_BYTES } = await import('/client/attachments.mjs');
    const list = new AttachmentList(), host = document.createElement('div');
    host.id = 'a6-host'; host.style.cssText = 'position:fixed;left:0;top:0;z-index:99;background:#000';
    document.body.append(host);
    const png = Uint8Array.from(atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=='), (c) => c.charCodeAt(0));
    const file = { filename: 'big.png', content_type: 'image/png', size_bytes: AUTO_IMAGE_BYTES + 1, inline: true, width: 4000, height: 3000, attachment_id: 'a6' };
    const big = list.row(file, { key: 'a6|big', fetch: async () => new Blob([png], { type: 'image/png' }) });
    const offline = list.row({ ...file, size_bytes: 1000, attachment_id: 'a6o' }, { key: 'a6|off', fetch: null });
    host.append(big, offline);
    const look = (row) => {
      const ph = row.querySelector('.media-placeholder'), state = ph.querySelector('.attachment-state');
      return { loading: row.classList.contains('is-loading'), opacity: getComputedStyle(state).opacity, shimmer: getComputedStyle(ph, '::after').display, text: state.textContent };
    };
    const before = { big: look(big), offline: look(offline) };
    big.querySelector('.attachment-fetch').click();
    const start = performance.now();
    while (!big.querySelector('img.post-image') && performance.now() - start < 3000) await new Promise((r) => setTimeout(r, 25));
    const after = { image: !!big.querySelector('img.post-image'), loading: big.classList.contains('is-loading') };
    list.clear(); host.remove();
    return { before, after };
  })()`);
  assert.deepEqual(waiting.before.big, { loading: false, opacity: '1', shimmer: 'none', text: 'Show' });
  assert.deepEqual(waiting.before.offline, { loading: true, opacity: '1', shimmer: 'none', text: 'Not downloaded yet' });
  assert.deepEqual(waiting.after, { image: true, loading: false });

  // A7 (audit): the event loop ends while the page is hidden and starts again
  // on pageshow (back/forward cache, a phone waking up): no stale controller.
  await b.evaluate(`(() => {
    window.__waits = [];
    window.__realFetch ??= window.fetch;
    window.fetch = function (url, init) {
      try { const r = JSON.parse(init?.body || '{}').request; if (r?.area === 'events' && r.command?.op === 'wait' && r.command.timeout_ms > 0) window.__waits.push(performance.now()); } catch {}
      return window.__realFetch(url, init);
    };
    window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: true }));
  })()`);
  // The wait in flight ends within its 10 s, and the loop does not start another.
  await until('the event loop ended while hidden', async () => {
    const n = await b.evaluate('window.__waits.length');
    await wait(11000);
    return n === await b.evaluate('window.__waits.length');
  }, 40000);
  await b.evaluate(`window.__waits.length = 0; window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true })); void 0`);
  await until('events resume after pageshow (persisted)', () => b.evaluate('window.__waits.length > 0'), 10000);
  await b.evaluate('window.fetch = window.__realFetch; void 0');
  await waitFor(b, 'the live room back after pageshow', `!!document.querySelector('#feed .ev[data-kind="live"]:not(.past)')`, 20000);

  // Go-live row from the host, between Theo's mention and Jamie's reply, with Watch.
  const ev = await b.evaluate(`(() => { const e = ${q('#feed .ev[data-kind="live"]')}; return e && { text: e.querySelector('.ev-text').innerText, watch: !e.querySelector('.ev-watch').hidden, past: e.classList.contains('past'), prev: e.previousElementSibling.textContent.includes('can you stream'), next: e.nextElementSibling.textContent.includes('joining after Mara') }; })()`);
  assert.deepEqual(ev, { text: 'Mara went live in Lounge', watch: true, past: false, prev: true, next: true });
  // The row names the publication Watch opens: Mara's live track and generation.
  const liveRow = (await history()).find((m) => m.kind === 'live');
  const lounge = await hostApi('jamie', 'presence', { channel: h.channels.lounge });
  const maraTrack = (lounge.tracks || []).find((t) => t.kind === 'video' && t.rendition_of == null);
  assert.equal(liveRow.event.generation, maraTrack.generation, 'go-live row bound to the live publication');
  assert.equal(liveRow.event.track, maraTrack.track);
  // Name and avatar open the profile card from the keyboard.
  await b.evaluate(`${post('patch notes')}.querySelector('.post-who').focus()`);
  assert.equal(await b.evaluate(`${post('patch notes')}.querySelector('.post-who').getAttribute('role')`), 'button');
  await key(b, 'Enter');
  await waitFor(b, 'profile card', `${q('#member-card')}.matches(':popover-open')`);
  await b.evaluate(`${q('#member-card')}.hidePopover()`);
  assert.equal(await b.evaluate(`${post('patch notes')}.querySelector(':scope > .avatar').tabIndex`), 0);
  // The composer has a name and list-autocomplete semantics (no aria-expanded on a textarea).
  assert.deepEqual(await b.evaluate(`[${q('#message')}.getAttribute('aria-label'), ${q('#message')}.hasAttribute('aria-expanded'), ${q('#message')}.getAttribute('aria-autocomplete')]`), ['Message #general', false, 'list']);

  // Reply: the quote names Theo; clicking it jumps to the original and marks it.
  assert.equal(await b.evaluate(`${post('joining after Mara')}.querySelector('.rp b').textContent`), 'Theo');
  await b.evaluate(`${post('joining after Mara')}.querySelector('.rp').click()`);
  await waitFor(b, 'original highlighted', `${post('can you stream the 4K build')}.classList.contains('is-jumped')`);

  // Hover toolbar from the keyboard: focus inside the message shows it.
  await b.evaluate(`${post('config that fixed')}.focus()`);
  const bar = await b.evaluate(`(() => { const p = ${post('config that fixed')}; const bar = p.querySelector('.hovbar'); return { shown: bar.checkVisibility(), labels: [...bar.querySelectorAll('button')].map((x) => x.getAttribute('aria-label')), thread: bar.querySelector('[data-hook=thread]').getAttribute('aria-disabled') }; })()`);
  assert.equal(bar.shown, true);
  // The host has threads (WP6): Start thread is live.
  assert.deepEqual(bar.labels, ['React 👍', 'React 🔥', 'Add reaction', 'Reply', 'Start thread', 'More']);
  assert.equal(bar.thread, null);
  // Arrow keys move along the toolbar.
  await b.evaluate(`${post('config that fixed')}.querySelector('.hovbar button').focus()`);
  await key(b, 'ArrowRight');
  assert.equal(await b.evaluate("document.activeElement.getAttribute('aria-label')"), 'React 🔥');
  // A quick reaction lands on the host and shows as mine.
  await b.evaluate(`${post('config that fixed')}.querySelector('.hovbar button').click()`);
  await waitFor(b, 'reaction chip', `!!${post('config that fixed')}?.querySelector('.reaction-chip.is-mine')`);
  // More on someone else's message: no Edit; Copy text and Reply are there.
  await b.evaluate(`${post('config that fixed')}.querySelector('.hovbar [aria-label=More]').click()`);
  await waitFor(b, 'message menu', `${q('#message-menu')}.matches(':popover-open')`);
  const items = await b.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].map((x) => x.textContent)`);
  // With the host's threads and pins (WP6), Start thread and Pin message too.
  assert.deepEqual(items, ['Add reaction', 'Reply', 'Start thread', 'Copy text', 'Copy link', 'Pin message', 'Delete message'], 'the owner can delete; only the author edits');
  // Esc inside More closes the menu only: focus returns to More, the NEW divider stays.
  await key(b, 'Escape');
  await waitFor(b, 'menu closed', `!${q('#message-menu')}.matches(':popover-open')`);
  assert.equal(await b.evaluate("document.activeElement.getAttribute('aria-label')"), 'More');
  assert.equal(await b.evaluate(`!!${q('#feed .newline')}`), true, 'Esc in the menu does not mark the channel read');
  await b.evaluate(`${post('config that fixed')}.querySelector('.hovbar [aria-label=More]').click()`);
  await waitFor(b, 'message menu again', `${q('#message-menu')}.matches(':popover-open')`);
  await b.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Reply').click()`);
  await waitFor(b, 'reply bar', `!${q('#reply-bar')}.hidden && ${q('#reply-bar-text')}.textContent.includes('Jules')`);
  await click(b, '#reply-cancel');

  // The host's read marker for a channel (work package 4).
  const markerFor = async (id) => (await hostApi('jamie', 'history', { op: 'read_state', channel_ids: [id] })).read[0]?.last_read_seq ?? null;
  // From here the window is in the background: Theo's lines stay unread and
  // the host's marker stays before them.
  await b.evaluate('window.realHasFocus = document.hasFocus; document.hasFocus = () => false; void 0');
  const markedBefore = await markerFor(general);
  for (let i = 1; i <= 16; i++)
    await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-filler-' + i, body: 'filler line ' + i + ' so there is more to scroll', upload_ids: [] });
  await waitFor(b, 'filler', `${q('#feed')}.textContent.includes('filler line 16')`);
  assert.equal(await markerFor(general), markedBefore, 'nothing read in the background');
  await size(b, 1440, 340);
  await wait(300);
  // The unread bar follows the host's read marker, not the session's NEW
  // divider: with the first unread message scrolled above the view (not at
  // the end), the bar offers Jump (Shift PgUp) and Mark read.
  await b.evaluate(`(() => {
    const f = ${q('#feed')}, first = ${post('filler line 1 ')};
    f.scrollTop += first.getBoundingClientRect().bottom - f.getBoundingClientRect().top + 8;
    f.dispatchEvent(new Event('scroll'));
  })()`);
  const geo = await b.evaluate(`(f => [f.scrollHeight, f.scrollTop, f.clientHeight])(${q('#feed')})`);
  assert.ok(geo[0] - geo[1] - geo[2] >= 48, 'scrolled back, not at the end: ' + geo.join(' '));
  await waitFor(b, 'unread bar', `!${q('#unread-bar')}.hidden && /^16 new messages since /.test(${q('#unread-bar-text')}.textContent)`);
  await key(b, 'PageUp', { shiftKey: true }, 'document.body');
  await waitFor(b, 'jumped to the first unread', `(() => { const f = ${q('#feed')}.getBoundingClientRect(), n = ${post('filler line 1 ')}.getBoundingClientRect(); return n.top >= f.top && n.top < f.bottom; })()`);
  // Esc marks the channel read: the divider and the bar go, the host's
  // marker moves to the latest message.
  await key(b, 'Escape', {}, 'document.body');
  await waitFor(b, 'read', `!${q('#feed .newline')} && ${q('#unread-bar')}.hidden`);
  const latest = Math.max(...(await history()).map((m) => m.seq));
  await until('host marker at the latest message', async () => (await markerFor(general)) === latest);
  await b.evaluate('document.hasFocus = window.realHasFocus; void 0');
  await size(b, 1440, 900);

  // Send lights up only with something to send.
  assert.equal(await b.evaluate(q('#send') + '.disabled'), true);
  // A declined native edit must leave no change outside the undo history,
  // including when removing a marker temporarily selects the whole line.
  for (const [draft, start, end, direction, key, mods] of [
    ['draft', 0, 5, 'backward', 'b', { ctrlKey: true }],
    ['- ', 2, 2, 'forward', 'Enter', { shiftKey: true }],
  ]) {
    await type(b, draft);
    await b.evaluate(`document.execCommand = () => false; ${q('#message')}.setSelectionRange(${start}, ${end}, '${direction}')`);
    const snapshot = () => b.evaluate(`(m => [m.value, m.selectionStart, m.selectionEnd, m.selectionDirection])(${q('#message')})`);
    try {
      const before = await snapshot();
      assert.equal(await prevented(b, key, mods), true);
      assert.deepEqual(await snapshot(), before);
    } finally {
      await b.evaluate('delete document.execCommand');
    }
  }
  await type(b, 'hello');
  assert.equal(await b.evaluate(`${q('#send')}.disabled === false && ${q('#send')}.classList.contains('is-ready')`), true);
  await type(b, '   ');
  assert.equal(await b.evaluate(q('#send') + '.disabled'), true);

  // Slash commands: "/" opens the list; arrows move; Tab completes; Esc closes.
  await type(b, '/');
  await waitFor(b, 'slash list', `!${q('#slash-pop')}.hidden && !!${q('#message')}.getAttribute('aria-activedescendant')`);
  const first = await b.evaluate(q('#message') + ".getAttribute('aria-activedescendant')");
  await key(b, 'ArrowDown', {}, q('#message'));
  assert.notEqual(await b.evaluate(q('#message') + ".getAttribute('aria-activedescendant')"), first);
  assert.equal(await b.evaluate(`${q('#slash-opt-stats')}.getAttribute('aria-disabled')`), 'true');
  // Arrows skip commands that cannot run yet.
  for (let i = 0; i < 16; i++) {
    await key(b, 'ArrowDown', {}, q('#message'));
    assert.notEqual(await b.evaluate(`document.getElementById(${q('#message')}.getAttribute('aria-activedescendant')).getAttribute('aria-disabled')`), 'true');
  }
  // Tab leaves the composer when there is nothing to complete.
  await type(b, '/stats');
  await waitFor(b, 'disabled-only list', `!${q('#slash-pop')}.hidden`);
  assert.equal(await prevented(b, 'Tab', {}, q('#message')), false, 'Tab is not swallowed');
  assert.equal(await b.evaluate(q('#slash-pop') + '.hidden'), true);
  assert.equal(await b.evaluate(`(() => {
    let count = 0;
    document.getElementById('attach-files').addEventListener('click', e => { e.preventDefault(); count++; }, {once:true});
    document.getElementById('attach').click();
    return count;
  })()`), 1, 'one Attach press opens the file input');
  // The Commands item sets the draft aside and brings it back.
  await type(b, 'a draft I care about');
  await openCommands(b);
  await waitFor(b, 'chip list', `!${q('#slash-pop')}.hidden && ${q('#message')}.value === '/'`);
  await key(b, 'Escape', {}, q('#message'));
  assert.equal(await b.evaluate(q('#message') + '.value'), 'a draft I care about', 'Esc restores the draft');
  await openCommands(b);
  await type(b, '/shrug');
  await key(b, 'Enter', {}, q('#message'));
  assert.equal(await b.evaluate(q('#message') + '.value'), '/shrug ');
  await key(b, 'Enter', {}, q('#message'));
  await waitFor(b, 'shrug sent and draft back', `${q('#message')}.value === 'a draft I care about' && !!${post('¯\\_(ツ)_/¯')}`);
  await type(b, '');
  await type(b, '/shr');
  await key(b, 'Tab', {}, q('#message'));
  assert.equal(await b.evaluate(q('#message') + '.value'), '/shrug ');
  assert.equal(await b.evaluate(q('#slash-pop') + '.hidden'), true);
  await type(b, '/me');
  await waitFor(b, 'slash list again', `!${q('#slash-pop')}.hidden`);
  await key(b, 'Escape', {}, q('#message'));
  assert.equal(await b.evaluate(q('#slash-pop') + '.hidden'), true);
  await type(b, '/me waves at **everyone**');
  await key(b, 'Enter', {}, q('#message'));
  await waitFor(b, '/me sent', `!!${post('waves at')}?.querySelector('.post-text em')`);
  let me;
  await until('/me on the host', async () => (me = (await history()).find((m) => m.body.includes('waves at'))));
  await waitFor(b, '/me delivered', `!${post('waves at')}.classList.contains('is-pending')`);
  assert.equal(me.body, '_waves at **everyone**_');
  // An action command runs instead of sending.
  await type(b, '/leave');
  await key(b, 'Enter', {}, q('#message'));
  await waitFor(b, 'not in a call', `${q('#channel-description')}.textContent === 'You are not in a call.'`);
  assert.equal(await b.evaluate(q('#message') + '.value'), '/leave', 'a refused command keeps the text');
  await type(b, '');

  // rc.3 (W2): "@" lists members; arrows move, Enter writes "@Name ", Esc
  // closes the list until the text changes.
  await type(b, 'hey @Ri');
  await waitFor(b, 'mention list', `!${q('#mention-pop')}.hidden && ${q('#mention-pop')}.textContent.includes('Rik') && ${q('#message')}.getAttribute('aria-activedescendant')?.startsWith('mention-opt-')`);
  assert.equal(await b.evaluate(`[...${q('#mention-pop')}.querySelectorAll('[role=option]')].some((o) => o.textContent.includes('Jamie'))`), false, 'you are not offered');
  assert.equal(await prevented(b, 'Enter', {}, q('#message')), true, 'Enter picks, not sends');
  assert.equal(await composer(b), 'hey @Rik ');
  assert.equal(await b.evaluate(q('#mention-pop') + '.hidden'), true);
  await type(b, '@');
  await waitFor(b, 'every member listed', `${q('#mention-pop')}.querySelectorAll('[role=option]').length > 2`);
  await key(b, 'Escape', {}, q('#message'));
  assert.equal(await b.evaluate(q('#mention-pop') + '.hidden'), true);
  assert.equal(await composer(b), '@', 'Esc closes the list and keeps the text');
  await type(b, 'mail me@ri');
  assert.equal(await b.evaluate(q('#mention-pop') + '.hidden'), true, 'no list inside a word');
  await type(b, '');

  // rc.3 (W11): ArrowUp in an empty composer edits your last message;
  // Delete asks first (Cancel keeps it), Shift+Delete does not ask.
  {
    const text = 'arrow edit me ' + randomBytes(3).toString('hex');
    await type(b, text);
    await key(b, 'Enter', {}, q('#message'));
    await waitFor(b, 'own message sent', `!!${post(text)} && !${post(text)}.classList.contains('is-pending') && ${q('#message')}.value === ''`, 20000);
    await b.evaluate(q('#message') + '.focus()');
    assert.equal(await prevented(b, 'ArrowUp', {}, q('#message')), true, 'ArrowUp in an empty composer is taken');
    await waitFor(b, 'inline editor on the last own message', `!!${post(text)}.querySelector('.inline-edit-form textarea')`);
    assert.equal(await b.evaluate(`${post(text)}.querySelector('.inline-edit-form textarea').value`), text);
    await key(b, 'Escape', {}, `${post(text)}.querySelector('.inline-edit-form textarea')`);
    await waitFor(b, 'editor closed', `!${post(text)}.querySelector('.inline-edit-form')`);
    // With text in the composer ArrowUp moves the caret, as always.
    await type(b, 'draft');
    assert.equal(await prevented(b, 'ArrowUp', {}, q('#message')), false);
    await type(b, '');
    const openDelete = async (shiftKey) => {
      await b.evaluate(`${post(text)}.querySelector('.hovbar [aria-label=More]').click()`);
      await waitFor(b, 'message menu', `${q('#message-menu')}.matches(':popover-open')`);
      await b.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Delete message').dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, shiftKey: ${shiftKey} })); void 0`);
    };
    // W242: deleting your own message removes it from view at once with Undo
    // for 5 seconds (no confirmation dialog); Undo restores it and sends nothing.
    await openDelete(false);
    await waitFor(b, 'own message hidden with Undo toast', `!${post(text)} && !!document.querySelector('.stream-toast[data-kind="delete"]')`);
    assert.equal(await b.evaluate(q('#delete-dialog') + '.open'), false, 'own message delete skips the dialog');
    assert.ok((await history()).some((m) => m.body === text), 'host still has message during 5s undo window');
    await b.evaluate(`document.querySelector('.stream-toast[data-kind="delete"] button').click(); void 0`);
    await waitFor(b, 'Undo restores message', `!!${post(text)} && !document.querySelector('.stream-toast[data-kind="delete"]')`);
    await wait(500);
    assert.ok((await history()).some((m) => m.body === text), 'Undo sends nothing to the host');
    await openDelete(true);
    await waitFor(b, 'Shift deletes at once', `!${post(text)}`, 15000);
    assert.equal(await b.evaluate(q('#delete-dialog') + '.open'), false, 'Shift skips the question');
    assert.equal(await b.evaluate(`!!document.querySelector('.stream-toast[data-kind="delete"]')`), false, 'Shift skips Undo');
    await until('deleted on the host', async () => !(await history()).some((m) => m.body === text));
  }

  // One send lock per queue operation: a finishing send's background sync
  // never unlocks the next send while its queue operation is still open.
  // Hold the offline store's serial lock (A's sync waits on it) and B's
  // outbox write (its queue operation stays open), let A's sync finish, then
  // submit B again: the host gets B once.
  await b.evaluate(`(() => {
    const add = window.realAdd = IDBObjectStore.prototype.add;
    IDBObjectStore.prototype.add = function (...args) {
      const req = add.apply(this, args);
      const hold = window.holdQueue;
      if (this.name === 'outbox' && hold) {
        const tx = this.transaction, done = tx.oncomplete;
        tx.oncomplete = (e) => hold.then(() => done?.call(tx, e));
      }
      return req;
    };
  })()`);
  await b.evaluate(`new Promise((held) => navigator.locks.request('noise-offline-v1', () => new Promise((r) => { window.releaseSerial = r; held(); })))`);
  await type(b, 'dup check A');
  await key(b, 'Enter', {}, q('#message'));
  await waitFor(b, 'A queued', `${q('#message')}.value === '' && !!${post('dup check A')}`);
  await b.evaluate(`window.holdQueue = new Promise((r) => (window.releaseQueue = r)); void 0`);
  await type(b, 'dup check B');
  await key(b, 'Enter', {}, q('#message'));
  await waitFor(b, 'Send locked while B is being queued', `${q('#send')}.disabled`, 10000);
  await b.evaluate('window.releaseSerial(); void 0');
  await until('A delivered', async () => (await history()).some((m) => m.body === 'dup check A'));
  await wait(1000);
  await key(b, 'Enter', {}, q('#message'));
  await b.evaluate('window.holdQueue = null; window.releaseQueue(); IDBObjectStore.prototype.add = window.realAdd; void 0');
  await until('B delivered', async () => (await history()).some((m) => m.body === 'dup check B'));
  await waitFor(b, 'B queued and cleared', `${q('#message')}.value === ''`);
  await wait(1500);
  assert.equal((await history()).filter((m) => m.body === 'dup check B').length, 1, 'B reached the host once');

  // Slash commands keep each channel's set-aside draft and clear only the
  // invocation that completed. 1) /join from the Commands item: the draft
  // comes back in #general once the call is connected, and a join that fails
  // (no microphone) keeps the command.
  const clips = h.channels.clips;
  // A /join ends connected, or refused: the command stops running (Send,
  // off while it runs, comes back) and says why (the composer status, a
  // media notice). Wait for either, then say which.
  const inCall = `/Voice connected|Listening/.test(document.querySelector('.media-call')?.textContent || '')`;
  // What a join that does not settle was waiting on: its media requests
  // and the peer connection's states, with times. Presence requests are
  // counted (a refresh asks for every room's), only refusals are listed.
  await b.evaluate(`(() => {
    const t0 = performance.now(), log = window.mediaLog = [];
    window.presenceAsked = 0;
    const note = (what) => { log.push(Math.round(performance.now() - t0) + 'ms ' + what); if (log.length > 80) log.shift(); };
    const Real = window.RTCPeerConnection;
    window.RTCPeerConnection = class extends Real {
      constructor(...args) {
        super(...args);
        note('peer created');
        this.addEventListener('connectionstatechange', () => note('peer ' + this.connectionState));
        this.addEventListener('iceconnectionstatechange', () => note('ice ' + this.iceConnectionState));
      }
    };
    const realFetch = window.fetch;
    window.fetch = function (url, init) {
      let area;
      try { area = JSON.parse(init?.body || '{}').request?.area; } catch {}
      const sent = realFetch.call(this, url, init);
      if (area === 'presence') {
        window.presenceAsked++;
        sent.then((r) => r.clone().json()).then((d) => { if (!d.ok) note('presence ' + d.error); }, (e) => note('presence failed ' + e.message));
      } else if (area === 'rtc') {
        note(area + ' sent');
        sent.then((r) => r.clone().json()).then((d) => note(area + ' ' + (d.ok ? 'ok' : d.error)), (e) => note(area + ' failed ' + e.message));
      }
      return sent;
    };
  })()`);
  // The app settles a join within 53 s whatever happens (presence 15 s,
  // ICE gathering 8 s, the rtc offer 15 s, the media port 15 s): waited
  // for past that, so only a join that never settles times out.
  // W238: only the first join on this device asks; later ones join at once.
  const confirmVoice = async () => {
    const button = '.join-prompt [data-action=confirm-voice]';
    await waitFor(b, 'voice choice', `${q(button)}?.checkVisibility()`);
    await click(b, button);
  };
  const joinSettled = async (label, asks) => {
    if (asks) await confirmVoice();
    else assert.ok(!await b.evaluate(`!!${q('.join-prompt')}`), label + ': the remembered choice joins without asking');
    await waitFor(b, label + ' (settled)', `${inCall} || !${q('#send')}.disabled`, 60000)
      .catch(async (e) => { throw Error(e.message + ' ' + JSON.stringify(await b.evaluate(`({ media: window.mediaLog, presenceAsked: window.presenceAsked, composer: ${q('#message')}.value, notice: document.querySelector('.media-notice')?.textContent || '', call: document.querySelector('.media-call')?.textContent || '' })`))); });
    const at = await b.evaluate(`({ connected: ${inCall}, status: ${q('#channel-description')}.textContent, notice: document.querySelector('.media-notice')?.textContent || '' })`);
    if (!at.connected) throw Error(label + ': the join did not connect ' + JSON.stringify(at));
  };
  // The host no longer lists this member in Lounge's voice: a previous
  // call's session is gone before the next join.
  const meId = (await hostApi('jamie', 'account', { op: 'whoami' })).member_id;
  const hostLeft = () => until('the host to drop the last call', async () => !(await hostApi('jamie', 'presence', { channel: h.channels.lounge })).voice_members?.includes(meId), 30000);
  await type(b, 'join draft');
  await openCommands(b);
  await type(b, '/join Lounge');
  await key(b, 'Enter', {}, q('#message'));
  await joinSettled('in the call', true);
  // The soundboard opened with Enter (keys as the keyboard sends them): its
  // button says aria-expanded="true", focus goes into it and Tab moves
  // through its controls (the browser's Tab); Esc closes it with focus back
  // on the button.
  {
    const send = async (k, code, vk, extra = {}) => {
      await b.send('Input.dispatchKeyEvent', { type: 'keyDown', key: k, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, ...extra });
      await b.send('Input.dispatchKeyEvent', { type: 'keyUp', key: k, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers: extra.modifiers ?? 0 });
    };
    // The soundboard button shown now: the call dock's on the call stage
    // (work package 7), the voice panel's elsewhere.
    await b.evaluate(`window.sbButton = [...document.querySelectorAll('[data-action=open-soundboard], [data-action=dock-soundboard]')].find((x) => x.checkVisibility()); void 0`);
    const sb = `window.sbButton`, pop = q('#soundboard-popover');
    await b.evaluate(`${sb}.focus()`);
    await send('Enter', 'Enter', 13, { text: '\r' });
    await waitFor(b, 'soundboard open', `${pop}.matches(':popover-open')`);
    const open = await b.evaluate(`({ expanded: ${sb}.getAttribute('aria-expanded'), inside: ${pop}.contains(document.activeElement) })`);
    const room = await b.evaluate(`(() => { const t = [...${pop}.querySelectorAll('button, a[href], textarea, input, select, [tabindex]')].filter((x) => x.tabIndex >= 0 && !x.disabled && x.checkVisibility());
      return t.length - (t.indexOf(document.activeElement) + 1); })()`);
    const tabs = [];
    for (let i = 0; i < Math.min(2, room); i++) {
      await send('Tab', 'Tab', 9);
      tabs.push(await b.evaluate(`${pop}.contains(document.activeElement)`));
    }
    await send('Escape', 'Escape', 27);
    await waitFor(b, 'soundboard closed', `!${pop}.matches(':popover-open')`);
    const back = await b.evaluate(`({ focus: document.activeElement === ${sb}, expanded: ${sb}.getAttribute('aria-expanded') })`);
    assert.deepEqual({ open, tabs, back }, { open: { expanded: 'true', inside: true }, tabs: tabs.map(() => true), back: { focus: true, expanded: 'false' } }, 'the soundboard opened with Enter');
    console.log('check the soundboard opened with Enter: aria-expanded, focus inside, Tab moves inside, Esc back to its button: ok');
  }
  await click(b, chan(general));
  await waitFor(b, 'general again', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  assert.equal(await composer(b), 'join draft', 'the set-aside draft survives /join');
  await type(b, '/leave');
  await key(b, 'Enter', {}, q('#message'));
  await waitFor(b, 'left the call', `!/Voice connected|Listening/.test(document.querySelector('.media-call')?.textContent || '')`);
  assert.equal(await composer(b), '', '/leave cleared');
  await b.evaluate(`window.realGUM = navigator.mediaDevices.getUserMedia; navigator.mediaDevices.getUserMedia = () => Promise.reject(new DOMException('no mic for the test', 'NotFoundError')); void 0`);
  await type(b, '/join Lounge');
  await key(b, 'Enter', {}, q('#message'));
  await waitFor(b, 'listen-only fallback', "document.querySelector('.media-call')?.textContent.includes('Listening only')");
  await b.evaluate("navigator.mediaDevices.getUserMedia = window.realGUM; document.querySelector('.media-call [data-action=leave-voice]').click()");
  await click(b, chan(general));
  await waitFor(b, 'general after fallback', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  assert.equal(await composer(b), '', 'a successful listen-only join clears the command');
  // 2) A slow /nick that finishes while you are in another channel: the
  // origin's set-aside draft comes back there.
  await type(b, 'nick draft');
  await openCommands(b);
  await type(b, '/nick Jamie');
  await holdOp(b, 'set_profile');
  await key(b, 'Enter', {}, q('#message'));
  await click(b, chan(clips));
  await waitFor(b, 'in clips', `${q('#message')}.getAttribute('aria-label') === 'Message #clips'`);
  await type(b, 'clips text');
  await b.evaluate('window.release.set_profile(); void 0');
  await waitFor(b, 'nick done', `!${q('#send')}.disabled`);
  assert.equal(await composer(b), 'clips text', 'the other channel is untouched');
  await type(b, '');
  await click(b, chan(general));
  await waitFor(b, 'general after nick', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  assert.equal(await composer(b), 'nick draft', 'the draft set aside in #general came back (status: ' + await statusText(b) + ')');
  // 3) Leave and come back before /nick finishes: the finished command is
  // cleared from the composer, not replayed.
  await type(b, '/nick Jamie');
  await holdOp(b, 'set_profile');
  await key(b, 'Enter', {}, q('#message'));
  await click(b, chan(clips));
  await waitFor(b, 'in clips again', `${q('#message')}.getAttribute('aria-label') === 'Message #clips'`);
  await click(b, chan(general));
  await waitFor(b, 'back in general', `${q('#message')}.value === '/nick Jamie'`);
  await b.evaluate('window.release.set_profile(); window.fetch = window.realFetch; void 0');
  await waitFor(b, 'finished /nick cleared', `${q('#message')}.value === ''`);
  // A /watch whose stream cannot connect keeps the command.
  await b.evaluate(`window.RealPC = window.RTCPeerConnection; window.RTCPeerConnection = function () { throw Error('blocked for the test'); }; void 0`);
  await type(b, '/watch Mara');
  await key(b, 'Enter', {}, q('#message'));
  // Watch opens the room (its chat); the stream fails to connect and the
  // command stays in #general's draft.
  await waitFor(b, 'watch failed', `![...document.querySelectorAll('[data-action=watch-stream]')].some((x) => x.getAttribute('aria-pressed') === 'true') && document.body.textContent.includes('blocked for the test')`);
  await b.evaluate('window.RTCPeerConnection = window.RealPC; void 0');
  await click(b, chan(general));
  await waitFor(b, 'refused /watch kept', `${q('#message')}.getAttribute('aria-label') === 'Message #general' && ${q('#message')}.value === '/watch Mara' && !${q('#send')}.disabled`);
  await type(b, '');
  // A refused command from the Commands item stays put across a channel
  // switch: the set-aside draft does not replace it.
  await type(b, 'keep me aside');
  await openCommands(b);
  await type(b, '/leave');
  await key(b, 'Enter', {}, q('#message'));
  await waitFor(b, '/leave refused', `${q('#message')}.value === '/leave' && !${q('#send')}.disabled`);
  await click(b, chan(clips));
  await waitFor(b, 'clips after refusal', `${q('#message')}.getAttribute('aria-label') === 'Message #clips'`);
  await click(b, chan(general));
  await waitFor(b, 'general after refusal', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  assert.equal(await composer(b), '/leave', 'the submitted command stays');
  await type(b, '');

  // /join while that join's setup is still waiting (microphone prompt held
  // open): nothing clears until it settles; refused, the command stays.
  await b.evaluate(`window.realGUM = navigator.mediaDevices.getUserMedia; navigator.mediaDevices.getUserMedia = () => new Promise((_, no) => { window.refuseMic = () => no(new DOMException('denied for the test', 'NotAllowedError')); }); void 0`);
  await b.evaluate(`document.querySelector('#voice-room-${h.channels.lounge} [data-action=join-voice]').click()`);
  await waitFor(b, 'mic prompt pending', 'typeof window.refuseMic === "function"');
  await click(b, chan(general));
  await waitFor(b, 'general while joining', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  await type(b, '/join Lounge');
  await key(b, 'Enter', {}, q('#message'));
  // The command is running (Send is off while it runs) and waits on the
  // pending join.
  await waitFor(b, '/join running on the pending join', `${q('#send')}.disabled && ${q('#message')}.value === '/join Lounge'`);
  assert.equal(await composer(b), '/join Lounge', 'a pending join is not success');
  await b.evaluate('window.refuseMic(); void 0');
  await waitFor(b, 'denied mic joins listening', "document.querySelector('.media-call')?.textContent.includes('Listening only')");
  await waitFor(b, 'pending join completed', "!document.querySelector('#message').value");
  await b.evaluate("navigator.mediaDevices.getUserMedia = window.realGUM; document.querySelector('.media-call [data-action=leave-voice]').click()");
  await hostLeft();
  await type(b, '/join Lounge');
  await key(b, 'Enter', {}, q('#message'));
  await joinSettled('in the call for /stream');
  // In a call the page heartbeats with its room on every refresh, and a
  // refresh follows every presence event: the host announces only entering
  // a room, or the two feed each other (a refresh, all rooms' presence,
  // several times a second, until the host is too busy to admit media).
  // Joining is a burst (the call's own media sessions and roster entry
  // each tell the room); then the page goes quiet: no presence request for
  // a second, and at most two refreshes' worth in the next 3 s (a voice
  // bot's event, the 20 s refresh).
  // Quiet: a second without a presence request (the count, or null).
  const quietPresence = async () => {
    let last = -1;
    for (const end = Date.now() + 15000; Date.now() < end; await wait(1000)) {
      const n = await b.evaluate('window.presenceAsked');
      if (n === last) return n;
      last = n;
    }
    return null;
  };
  {
    const last = await quietPresence();
    assert.ok(last != null, 'in a call, the page refreshes in a loop: never a second without a presence request');
    await wait(3000);
    const asked = (await b.evaluate('window.presenceAsked')) - last;
    assert.ok(asked <= 6, `in a call, the page refreshes in a loop: ${asked} presence requests in 3 s`);
    console.log(`in a call: ${asked} presence requests in 3 s once quiet`);
  }
  await click(b, chan(general));
  await waitFor(b, 'general for /stream', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  await b.evaluate(`window.realGDM = navigator.mediaDevices.getDisplayMedia; navigator.mediaDevices.getDisplayMedia = () => new Promise((_, no) => { window.closePicker = () => no(new DOMException('cancelled for the test', 'NotAllowedError')); }); void 0`);
  await b.evaluate(`document.querySelector('[data-action=share-voice-screen]').click()`);
  await waitFor(b, 'picker open', 'typeof window.closePicker === "function"');
  await type(b, '/stream');
  await key(b, 'Enter', {}, q('#message'));
  await waitFor(b, '/stream running on the open picker', `${q('#send')}.disabled && ${q('#message')}.value === '/stream'`);
  assert.equal(await composer(b), '/stream', 'an open picker is not success');
  await b.evaluate('window.closePicker(); navigator.mediaDevices.getDisplayMedia = window.realGDM; void 0');
  await waitFor(b, 'refused stream kept', `${q('#message')}.value === '/stream' && !${q('#send')}.disabled`);
  await type(b, '/leave');
  await key(b, 'Enter', {}, q('#message'));
  await waitFor(b, 'left after /stream', `!/Voice connected|Listening/.test(document.querySelector('.media-call')?.textContent || '')`);
  await type(b, '');

  // Voice rosters follow the host on their own: Theo's client enters the
  // Lounge, moves to Squad up and leaves (its heartbeats, as a page's), and
  // this page's sidebar shows each within 5 s with no refresh asked for
  // (the periodic one is 20 s away): one presence event per room changed.
  {
    const theo = h.members.theo.member_id;
    const inRoom = (room) => `!!document.querySelector('#voice-room-${room} .room-member[data-member-id="${theo}"]')`;
    const pulse = (room) => hostApi('theo', 'account', { op: 'online_members', client_id: 'roster-check', voice_channel: room, takeover: false });
    // The presence events this page receives, by room.
    await b.evaluate(`(() => {
      window.roomEvents = [];
      const real = window.fetch;
      window.fetch = function (url, init) {
        let area;
        try { area = JSON.parse(init?.body || '{}').request?.area; } catch {}
        const sent = real.call(this, url, init);
        if (area === 'events') sent.then((r) => r.clone().json()).then((d) => { for (const e of d.result?.events || []) if (e.kind === 'presence') window.roomEvents.push(e.channel_id); }, () => {});
        return sent;
      };
    })()`);
    // Each step starts with the page quiet (no refresh under way); then the
    // event for every room it changed arrives, and the sidebar shows it.
    const step = async (label, room, rooms, js) => {
      assert.ok((await quietPresence()) != null, label + ': the page never went quiet');
      await b.evaluate('window.roomEvents.length = 0; void 0');
      const t0 = Date.now();
      await pulse(room);
      await waitFor(b, label + ': its rooms told', `${JSON.stringify(rooms)}.every((r) => window.roomEvents.includes(r))`, 5000);
      await waitFor(b, label, js, 5000);
      return Date.now() - t0;
    };
    const { lounge, squad } = h.channels;
    const joined = await step('Theo in the Lounge', lounge, [lounge], inRoom(lounge));
    const moved = await step('Theo moved to Squad up', squad, [lounge, squad], `${inRoom(squad)} && !${inRoom(lounge)}`);
    const left = await step('Theo left voice', null, [squad], `!${inRoom(squad)} && !${inRoom(lounge)}`);
    await hostApi('theo', 'account', { op: 'leave_workspace', client_id: 'roster-check' });
    console.log(`voice roster on a peer: join ${joined} ms, move ${moved} ms, leave ${left} ms`);
  }

  // Message text never becomes markup or script; links are http(s) only.
  const hostile = [
    '<img src=x onerror="window.xssHit=1"> **<script>window.xssHit=2</script>**',
    '[click](javascript:window.xssHit=3) javascript:alert(1) <a href="javascript:void 0">a</a>',
    'see https://example.com/a_b_c and https://user:pw@example.com/ ||spoiler <b>x</b>||',
    'hidden ||https://example.com/secret.png|| and ||https://youtu.be/dQw4w9WgXcQ||',
  ];
  const hostileIds = [];
  for (const [i, body] of hostile.entries())
    hostileIds.push((await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-xss-' + i, body, upload_ids: [] })).message.message_id);
  await waitFor(b, 'hostile messages', hostileIds.map((id) => '!!' + rowOf(id)).join(' && '));
  const safety = await b.evaluate(`(() => {
    const feed = ${q('#feed')};
    return {
      xss: window.xssHit ?? null,
      script: feed.querySelectorAll('script').length,
      img: [...feed.querySelectorAll('img')].filter((i) => i.getAttribute('src') === 'x').length,
      hrefs: [...feed.querySelectorAll('a:not([download])')].map((a) => a.href).filter((h) => !/^https?:/.test(h)),
      rel: [...feed.querySelectorAll('a.chat-link')].every((a) => a.rel.includes('noopener') && a.target === '_blank'),
      kept: ${post('window.xssHit=1')}.querySelector('.post-text strong')?.textContent,
      credentials: [...feed.querySelectorAll('a.chat-link')].some((a) => a.href.includes('pw@')),
      underscores: [...feed.querySelectorAll('a.chat-link')].some((a) => a.href === 'https://example.com/a_b_c'),
      spoiler: ${rowOf(hostileIds[2])}.querySelector('.spoiler')?.getAttribute('aria-expanded'),
      previews: ${rowOf(hostileIds[3])}.querySelectorAll('.inline-media-wrap, img, iframe, .yt-card, [class*=youtube]').length,
    };
  })()`);
  assert.deepEqual(safety, { xss: null, script: 0, img: 0, hrefs: [], rel: true, kept: '<script>window.xssHit=2</script>', credentials: false, underscores: true, spoiler: 'false', previews: 0 });
  // An unrevealed spoiler is a placeholder button: what it hides is not in
  // the document (text, links, accessibility tree) until it is revealed.
  const unrevealed = await b.evaluate(`(() => {
    const p = ${rowOf(hostileIds[3])}, s = [...p.querySelectorAll('.spoiler')];
    return { text: p.textContent.includes('secret.png') || p.textContent.includes('youtu'), links: p.querySelectorAll('.spoiler a').length,
      roles: s.map((x) => [x.getAttribute('role'), x.getAttribute('aria-label'), x.tabIndex, x.textContent]) };
  })()`);
  assert.deepEqual(unrevealed, { text: false, links: 0, roles: [['button', 'Spoiler, activate to reveal', 0, '▒'.repeat(30)], ['button', 'Spoiler, activate to reveal', 0, '▒'.repeat(28)]] });
  // Space reveals from the keyboard and mounts the hidden words; an
  // attribute-free tag is formatting (MD), and nothing else is built.
  await b.evaluate(`${rowOf(hostileIds[2])}.querySelector('.spoiler').focus()`);
  await key(b, ' ');
  assert.deepEqual(await b.evaluate(`(() => { const s = ${rowOf(hostileIds[2])}.querySelector('.spoiler'); return [s.classList.contains('is-revealed'), s.textContent, s.getAttribute('role'), s.getAttribute('aria-expanded'), ${rowOf(hostileIds[2])}.contains(document.activeElement)]; })()`),
    [true, 'spoiler x', null, 'true', true]);
  assert.deepEqual(await b.evaluate(`[...${rowOf(hostileIds[2])}.querySelector('.spoiler').querySelectorAll('*')].map((e) => [e.localName, e.attributes.length, e.textContent])`), [['strong', 0, 'x']]);
  // A reply quoting a spoiler conceals it.
  const secret = (await history()).find((m) => m.body.includes('secret.png'));
  await hostApi('jules', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-spoiler-reply', body: 'no way', reply_to_seq: secret.seq, upload_ids: [] });
  await waitFor(b, 'spoiler reply', `!!${post('no way')}?.querySelector('.rp-text')`);
  const quoted = await b.evaluate(`${post('no way')}.querySelector('.rp-text').textContent`);
  assert.ok(!quoted.includes('secret') && !quoted.includes('youtu') && quoted.includes('▒▒▒▒▒'), quoted);
  // Text right after a spoiler's closing || does not pull the URL out of it.
  const adjacent = await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-spoiler-adjacent', body: 'clip ||https://youtu.be/dQw4w9WgXcQ||right after', upload_ids: [] });
  await hostApi('jules', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-spoiler-adjacent-reply', body: 'adjacent reply', reply_to_seq: adjacent.message.seq, upload_ids: [] });
  await waitFor(b, 'adjacent spoiler reply', `!!${post('adjacent reply')}?.querySelector('.rp-text')`);
  const adjacentRow = await b.evaluate(`(() => {
    const p = ${post('right after')};
    return { previews: p.querySelectorAll('.inline-media-wrap, img.post-image, iframe, .yt-card, [class*=youtube]').length,
      hidden: !p.querySelector('a.chat-link') && !p.textContent.includes('youtu'), quote: ${post('adjacent reply')}.querySelector('.rp-text').textContent };
  })()`);
  assert.equal(adjacentRow.previews, 0, 'no preview for a spoiler URL');
  assert.equal(adjacentRow.hidden, true, 'the link is not drawn before the reveal');
  await b.evaluate(`${post('right after')}.querySelector('.spoiler').click()`);
  assert.deepEqual(await b.evaluate(`(() => { const p = ${post('right after')}; return [!!p.querySelector('.spoiler.is-revealed a.chat-link'), p.querySelectorAll('.inline-media-wrap, img.post-image, iframe, .yt-card, [class*=youtube]').length]; })()`),
    [true, 0], 'revealed, the link is inside the spoiler and has no preview');
  assert.ok(!adjacentRow.quote.includes('youtu') && adjacentRow.quote.includes('▒▒▒▒▒'), adjacentRow.quote);
  // A multi-line /spoiler with a quote, a list and a code fence: one hidden
  // block, nothing of it visible and no preview until it is revealed.
  await type(b, '/spoiler the ending\n> https://example.invalid/reveal.png\n- https://youtu.be/dQw4w9WgXcQ\n```\nboss || phase\n```');
  await key(b, 'Enter', {}, q('#message'));
  await until('spoiler block stored', async () => (await history()).some((m) => m.body.includes('the ending')));
  const endingRow = rowOf((await history()).find((m) => m.body.includes('the ending')).message_id);
  await waitFor(b, 'spoiler block', `!!${endingRow}?.querySelector('.spoiler-block')`);
  const concealed = () => b.evaluate(`(() => {
    const p = ${endingRow}, s = p.querySelector('.spoiler-block');
    return {
      revealed: s.classList.contains('is-revealed'),
      text: ['the ending', 'example.invalid', 'youtu', 'boss'].filter((t) => p.textContent.includes(t)),
      mask: s.querySelector('.spoiler-mask')?.textContent.split('\\n').map((l) => l.length) ?? null,
      textColour: getComputedStyle(s).color,
      previews: p.querySelectorAll('.inline-media-wrap, img.post-image, iframe, .yt-card, [class*=youtube]').length,
      blocks: [...s.children].map((n) => n.tagName),
    };
  })()`);
  const hiddenState = await concealed();
  // One placeholder line per hidden line, about as long.
  assert.deepEqual(hiddenState, { revealed: false, text: [], mask: [10, 34, 28, 13], textColour: 'rgba(0, 0, 0, 0)', previews: 0, blocks: ['SPAN'] });
  // Enter reveals; the block keeps its place and focus stays in the row.
  const topOf = `${endingRow}.querySelector('.spoiler-block').getBoundingClientRect().top`;
  // Read a little above the end: at the end, any render (a background sync
  // lands at any time) keeps the feed at the bottom, by design, and would
  // move the block by what it grew below the view. Above it, a render keeps
  // the first row in view in place, so only the reveal can move the block.
  await b.evaluate(`(() => { const f = ${q('#feed')}; f.scrollTop = f.scrollHeight - f.clientHeight - 80; f.dispatchEvent(new Event('scroll')); })()`);
  await b.evaluate(`${endingRow}.querySelector('.spoiler-block').focus({ preventScroll: true })`);
  const topBefore = await b.evaluate(topOf);
  await key(b, 'Enter');
  const shownState = await concealed();
  assert.deepEqual({ ...shownState, textColour: undefined }, { revealed: true, text: ['the ending', 'example.invalid', 'youtu', 'boss'], mask: null, textColour: undefined, previews: 0, blocks: ['DIV', 'BLOCKQUOTE', 'UL', 'DIV'] });
  assert.equal(await b.evaluate(`${endingRow}.querySelector('.spoiler-block > div').className`), 'post-text', 'the first hidden line is message text');
  assert.ok(Math.abs((await b.evaluate(topOf)) - topBefore) <= 1, 'the revealed block moved');
  assert.equal(await b.evaluate(`${endingRow}.contains(document.activeElement)`), true, 'focus left the row on reveal');
  await b.evaluate(`(() => { const f = ${q('#feed')}; f.scrollTop = f.scrollHeight; f.dispatchEvent(new Event('scroll')); })()`);
  // A long spoiler revealed at the end runs far past the view: the reader
  // is reading it, so the next arrival keeps it in place and offers the
  // jump to the present instead of snapping the feed to the bottom.
  {
    const long = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-long-spoiler',
      body: '||' + Array.from({ length: 80 }, (_, i) => 'long spoiler line ' + i).join('\n') + '||', upload_ids: [] })).message;
    const longRow = rowOf(long.message_id);
    await waitFor(b, 'long spoiler at the end', `!!${longRow}?.querySelector('.spoiler') && (f => f.scrollHeight - f.scrollTop - f.clientHeight < 48)(${q('#feed')})`);
    // Revealed in an animation frame: the scroll events of earlier scrolling
    // (the feed kept at the end as the row came) are dispatched by then.
    const revealed = await b.evaluate(`new Promise((done) => requestAnimationFrame(() => {
      const s = ${longRow}.querySelector('.spoiler'), f = ${q('#feed')};
      s.click();
      done({ top: s.getBoundingClientRect().top, below: f.scrollHeight - f.scrollTop - f.clientHeight });
    }))`);
    const next = (await hostApi('jules', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-after-long-spoiler', body: 'after the long spoiler', upload_ids: [] })).message;
    await waitFor(b, 'the arrival drawn', `!!${rowOf(next.message_id)}`);
    await b.evaluate('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
    const after = await b.evaluate(`({ top: ${longRow}.querySelector('.spoiler').getBoundingClientRect().top, jump: !${q('#jump-present')}.hidden })`);
    assert.ok(revealed.below > 1000 && Math.abs(after.top - revealed.top) <= 1 && after.jump,
      'a long spoiler revealed at the end stays in place when the next message arrives; the jump to the present shows: ' + JSON.stringify({ revealed, after }));
    await click(b, '#jump-present');
    await waitFor(b, 'back at the end', `${q('#jump-present')}.hidden && (f => f.scrollHeight - f.scrollTop - f.clientHeight < 48)(${q('#feed')})`);
  }
  // A spoiler across blocks is drawn in pieces: revealing one (here the
  // later, block piece, by a click) mounts them all and keeps that piece
  // where it was.
  const group = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-r8-group',
    body: 'group case ||first piece\n> https://x.test/group-piece.gif\nlast line||', upload_ids: [] })).message;
  await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-r8-group-after', body: 'after the group case', upload_ids: [] });
  await waitFor(b, 'group spoiler', `!!${rowOf(group.message_id)} && !!${post('after the group case')}`);
  const pieces = `${rowOf(group.message_id)}.querySelectorAll('.spoiler')`;
  // Measured, clicked and measured again in one task: a render between
  // (a background sync, the feed kept at the bottom) cannot move it.
  const { groupBefore, groupAfter } = await b.evaluate(`(() => {
    let s = [...${pieces}];
    const groupBefore = { n: s.length, hidden: s.every((x) => !x.classList.contains('is-revealed') && x.textContent.replace(/▒/g, '').trim() === ''), top: s[1].getBoundingClientRect().top };
    s[1].click();
    s = [...${pieces}];
    return { groupBefore, groupAfter: { revealed: s.map((x) => x.classList.contains('is-revealed')), text: s.map((x) => x.textContent), top: s[1].getBoundingClientRect().top } };
  })()`);
  assert.equal(groupBefore.n, 2, 'pieces');
  assert.equal(groupBefore.hidden, true, 'pieces hidden');
  assert.deepEqual(groupAfter.revealed, [true, true]);
  assert.deepEqual(groupAfter.text, ['first piece', 'https://x.test/group-piece.giflast line||']);
  assert.ok(Math.abs(groupAfter.top - groupBefore.top) <= 1, `the clicked piece moved (${groupBefore.top} → ${groupAfter.top})`);
  // A reaction draws the row again: what was revealed stays revealed while
  // the body is the same; an edit conceals it again.
  await b.evaluate(`window.keptGroupRow = ${rowOf(group.message_id)}; void 0`);
  await hostApi('rik', 'history', { op: 'toggle_reaction', channel_id: general, message_id: group.message_id, emoji: '👀' });
  await waitFor(b, 'reaction redrew the row', `!!${rowOf(group.message_id)}?.querySelector('.reaction-chip') && ${rowOf(group.message_id)} !== window.keptGroupRow`);
  assert.deepEqual(await b.evaluate(`[...${pieces}].map((x) => [x.classList.contains('is-revealed'), x.textContent])`),
    [[true, 'first piece'], [true, 'https://x.test/group-piece.giflast line||']], 'a reaction re-concealed the spoiler');
  await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: group.message_id, body: 'group case ||first piece, edited||' });
  await waitFor(b, 'edit drawn', `!!${rowOf(group.message_id)}?.querySelector('.edited')`);
  assert.deepEqual(await b.evaluate(`[...${pieces}].map((x) => [x.classList.contains('is-revealed'), x.getAttribute('role')])`), [[false, 'button']], 'an edited body starts concealed');
  // The composer's slash list says how to write spoilers by hand, the block
  // form too, wherever /spoiler is listed.
  await type(b, '/');
  await waitFor(b, 'slash list', `!${q('#slash-pop')}.hidden`);
  assert.deepEqual(await b.evaluate(`(() => { const f = ${q('#slash-pop .slash-foot')}; return f && [f.textContent.includes('/spoiler <text>') && f.textContent.includes('||text||'), f.querySelector('pre.slash-block').textContent, !!${q('#slash-opt-spoiler')}?.getAttribute('aria-description')?.includes('a line with only ||')]; })()`),
    [true, '||\nhidden lines\n||', true]);
  const aboutSpoilers = q('#slash-pop .slash-foot button');
  assert.equal(await b.evaluate(q('#spoiler-help') + '.hidden'), true);
  await b.evaluate(aboutSpoilers + '.focus()');
  await click(b, '#slash-pop .slash-foot button');
  await waitFor(b, 'spoiler examples', q('#spoiler-help') + '.checkVisibility()');
  await key(b, 'Escape', {}, aboutSpoilers);
  await waitFor(b, 'back to commands', q('#spoiler-help') + '.hidden && !' + q('#slash-pop') + '.hidden && document.activeElement === ' + q('#message'));
  await type(b, '/jo');
  await waitFor(b, 'filtered slash list', `!${q('#slash-pop')}.hidden && !${q('#slash-pop .slash-foot')}`);
  await type(b, '');
  await waitFor(b, 'slash list closed', `${q('#slash-pop')}.hidden`);

  // Sol's round-4 repros: bars inside a quoted fence, bars in a code span
  // that crosses a line, and /spoiler past the emphasis cap. Before a reveal
  // nothing shows: not the feed text, a preview, the reply quote or the GIF
  // picker's Seen in Server. A GIF outside any spoiler is still indexed.
  const leak = { fence: 'https://x.test/leak-fence.gif', span: 'https://x.test/leak-span.gif', cap: 'https://x.test/leak-cap.gif' };
  const shownGif = 'https://x.test/shown-tile.gif';
  const fenceMsg = await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-r4-fence',
    body: 'fence case\n||\n> ```\n> expression||\n> ```\n' + leak.fence + '\n||', upload_ids: [] });
  await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-r4-span',
    body: 'span case ||secret `a\nb||` ' + leak.span + '||', upload_ids: [] });
  // Round 5: bars behind quote and list prefixes inside a block spoiler.
  await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-r5-nested',
    body: 'nested case\n||\n> - ||\n> - https://x.test/leak-nested.gif\n> ||\nhttps://x.test/leak-after.gif\n||', upload_ids: [] });
  await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-r4-shown', body: 'plain gif ' + shownGif, upload_ids: [] });
  await type(b, '/spoiler ' + '**open '.repeat(128) + leak.cap);
  await key(b, 'Enter', {}, q('#message'));
  await hostApi('jules', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-r4-reply', body: 'fence reply', reply_to_seq: fenceMsg.message.seq, upload_ids: [] });
  await until('leak-cap stored', async () => (await history()).some((m) => m.body.includes('leak-cap')));
  const capRow = rowOf((await history()).find((m) => m.body.includes('leak-cap')).message_id);
  await waitFor(b, 'round-4 spoilers', `!!${post('fence case')} && !!${post('span case')} && !!${post('nested case')} && !!${capRow} && !!${post('fence reply')}?.querySelector('.rp-text')`);
  const r4 = await b.evaluate(`(() => {
    const row = (p) => {
      const rest = p.cloneNode(true);
      rest.querySelectorAll('.spoiler').forEach((s) => s.remove());
      return { outside: rest.textContent.includes('x.test'), concealed: p.querySelectorAll('.spoiler:not(.is-revealed)').length > 0,
        previews: p.querySelectorAll('.inline-media-wrap, img.inline-media-preview, iframe, .yt-card').length };
    };
    return { fence: row(${post('fence case')}), span: row(${post('span case')}), nested: row(${post('nested case')}), cap: row(${capRow}),
      quote: ${post('fence reply')}.querySelector('.rp-text').textContent };
  })()`);
  const sealed = { outside: false, concealed: true, previews: 0 };
  assert.deepEqual({ fence: r4.fence, span: r4.span, nested: r4.nested, cap: r4.cap }, { fence: sealed, span: sealed, nested: sealed, cap: sealed });
  assert.ok(!r4.quote.includes('x.test') && r4.quote.includes('▒▒▒▒▒'), 'reply excerpt: ' + r4.quote);
  // The /spoiler line left the bars inside its text alone: one spoiler, no escapes.
  assert.equal(await b.evaluate(`${capRow}.querySelectorAll('.spoiler').length`), 1);
  // The picker's Favorites tab: its "Seen in Server" tiles as "src title".
  // Helpers take the page they drive (default: this one).
  const pickerGifs = async (p = b) => {
    await click(p, '#gif-btn');
    await p.evaluate(`[...document.querySelectorAll('#gif-popover button')].find((x) => x.textContent === 'Favorites').click()`);
    await waitFor(p, 'Seen in Server', `[...document.querySelectorAll('#gif-popover h4')].some((h) => h.textContent === 'Seen in Server')`);
    const tiles = await p.evaluate(`[...document.querySelectorAll('#gif-popover .gif-tile img')].map((i) => i.getAttribute('src') + ' ' + i.title)`);
    await p.evaluate(`document.getElementById('gif-popover').hidePopover(); void 0`);
    return tiles;
  };
  const seenGifs = await pickerGifs();
  assert.ok(seenGifs.some((g) => g.startsWith(shownGif) && g.endsWith('shown-tile')), seenGifs.join(', '));
  assert.ok(!seenGifs.some((g) => g.includes('leak')), 'a spoiler GIF reached the picker: ' + seenGifs.join(', '));
  // Seen in Server follows edits and deletes: a chat event takes its
  // channel's tiles out before any sync or render (events name only the
  // channel), and a tile comes back only from the message as stored after a
  // sync. Every animation frame is recorded with the general chat events and
  // history syncs the page had received by then, so a stale frame cannot
  // hide between two polls.
  await b.evaluate(`(() => {
    // A general sync the page committed to storage and acted on (the app's
    // noise:synced), counted from the first recorded event on.
    window.addEventListener('noise:synced', (e) => {
      const rec = window.rec;
      if (!rec || String(e.detail?.channel) !== String(${general})) return;
      rec.committed = (rec.committed || 0) + 1;
      // Commits are serial per channel: one after a fresh reply holds the edit.
      if (rec.freshReplies) rec.freshCommitted = (rec.freshCommitted || 0) + 1;
      if (rec.events) rec.committedAfterEvent = (rec.committedAfterEvent || 0) + 1;
    });
    const base = window.realFetch ?? window.fetch;
    window.realFetch = window.fetch = function (url, init) {
      let command;
      try { command = JSON.parse(init?.body || '{}').request?.command; } catch {}
      const reply = base(url, init);
      // General syncs sent and not answered yet (a hold sits in front of this).
      if (command?.op === 'sync' && command.channel_id === ${general}) {
        window.syncsOut = (window.syncsOut || 0) + 1;
        reply.finally(() => window.syncsOut--).catch(() => {});
      }
      // Long polls start before a recording does: the reply decides.
      if (!['wait', 'sync'].includes(command?.op) || (command.op === 'sync' && command.channel_id !== ${general})) return reply;
      // A general sync sent after the recording marked its edit done.
      const fresh = command.op === 'sync' && !!window.rec?.afterEdit;
      // window.failSyncs: that many general syncs requested after a recorded
      // event fail once their reply is in.
      const fail = command.op === 'sync' && window.failSyncs > 0 && window.rec?.events > 0;
      if (fail) window.failSyncs--;
      return reply.then((res) => {
        const json = res.json.bind(res);
        // Counted when the app's own read of the reply resolves, so before
        // its handler runs and before the next frame.
        res.json = async () => {
          const data = await json();
          // window.holdEvents (a promise) holds event replies back from the app.
          if (command.op === 'wait' && window.holdEvents) await window.holdEvents;
          if (fail) throw new TypeError('simulated sync failure');
          if (!window.rec) return data;
          if (command.op === 'sync') {
            if (fresh) window.rec.freshReplies = (window.rec.freshReplies || 0) + 1;
            window.rec.synced++;
            if (window.rec.events) window.rec.syncedAfterEvent = (window.rec.syncedAfterEvent || 0) + 1;
          } else window.rec.events += (data?.result?.events || []).filter((e) => e.kind === 'chat' && e.channel_id === ${general}).length;
          return data;
        };
        return res;
      });
    };
  })()`);
  const record = (extra = 'null') => b.evaluate(`(() => {
    const rec = window.rec = { frames: [], events: 0, synced: 0, on: true };
    const tick = () => {
      if (!rec.on) return;
      const tiles = [...document.querySelectorAll('#gif-popover:popover-open .gif-tile img')].map((i) => (i.getAttribute('src').match(/([a-z-]+)\\.gif$/) || [])[1]);
      rec.frames.push({ events: rec.events, synced: rec.synced, committed: rec.committedAfterEvent || 0, tiles, extra: ${extra} });
      requestAnimationFrame(tick);
    };
    // The state as recording starts, then every frame.
    rec.on = true;
    tick();
  })()`);
  const frames = async (p = b) => {
    await p.evaluate('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
    return p.evaluate('(() => { window.rec.on = false; const f = window.rec.frames; window.rec = null; return f; })()');
  };
  const openLocal = async (p = b) => {
    await click(p, '#gif-btn');
    await p.evaluate(`[...document.querySelectorAll('#gif-popover button')].find((x) => x.textContent === 'Favorites').click()`);
    await waitFor(p, 'local GIFs drawn', `[...document.querySelectorAll('#gif-popover h4')].some((h) => /Favorite GIFs|Seen in Server/.test(h.textContent)) || /Star GIFs/.test(${q('#gif-popover .picker-body')}.textContent)`);
  };
  const tilesNow = () => b.evaluate(`[...document.querySelectorAll('#gif-popover:popover-open .gif-tile img')].map((i) => (i.getAttribute('src').match(/([a-z-]+)\\.gif$/) || [])[1])`);
  const closePicker = () => b.evaluate(`document.getElementById('gif-popover').hidePopover(); void 0`);
  // The first frame on which the page had received a general chat event.
  const afterEvent = (list, label) => {
    const at = list.findIndex((f) => f.events > 0);
    assert.ok(at > 0, label + ': frames before and after the event (' + list.length + ' frames, event at ' + at + ')');
    return at;
  };
  const gifMsg = async (id, text) => (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: id, body: text, upload_ids: [] })).message;
  const edited = await gifMsg('chat-r6-edit', 'edit target https://x.test/edit-me.gif');
  const dropped = await gifMsg('chat-r6-drop', 'drop target https://x.test/drop-me.gif');
  const away = await gifMsg('chat-r6-away', 'away target https://x.test/away-me.gif');
  const keptGif = await gifMsg('chat-r6-kept', 'kept target https://x.test/kept-me.gif');
  await waitFor(b, 'GIF targets', `!!${post('edit target')} && !!${post('drop target')} && !!${post('away target')} && !!${post('kept target')}`);
  const gifsBefore = await pickerGifs();
  for (const name of ['edit-me', 'drop-me', 'away-me', 'kept-me']) assert.ok(gifsBefore.some((g) => g.includes(name)), name + ' indexed: ' + gifsBefore.join(', '));

  // Repro A: the picker is open while the feed draws an edit that hides the
  // GIF. The tile is gone on the first frame after the event, so also on the
  // frame where the feed first shows the spoiler, and it does not return.
  // Events name only the channel, so every general tile waits for a sync
  // the page committed after the event (its noise:synced); an unaffected
  // tile may be back on the first frame after that, even the first frame
  // after the event when the sync finished within it.
  // The event is not always the first the page hears of a change: a
  // refresh (every presence change asks for one) syncs the open channel
  // too, and its sync can draw the edit before the event's answer arrives.
  // So frame 0, recorded before the edit is sent, is the frame before, and
  // the tile must be gone from whichever comes first, the event or the
  // drawn edit.
  const tileShown = (name) => `[...document.querySelectorAll('#gif-popover:popover-open .gif-tile img')].some((i) => i.src.includes(${JSON.stringify(name)}))`;
  await openLocal();
  await waitFor(b, 'edit-me shown', tileShown('edit-me'));
  await record(`!!${post('edit target')}?.querySelector('.spoiler')`);
  await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: edited.message_id, body: 'edit target ||https://x.test/edit-me.gif||' });
  await waitFor(b, 'concealing edit drawn', `!!${post('edit target')}?.querySelector('.spoiler')`);
  // The event takes kept-me out in the task that reads it: shown with the
  // event heard, it came back from a sync after it.
  await waitFor(b, 'other tiles back after the event and a sync', `window.rec.events > 0 && ${tileShown('kept-me')}`);
  let list = await frames();
  let at = afterEvent(list, 'edit');
  assert.ok(list[0].tiles.includes('edit-me'), 'edit-me shown before the edit: ' + JSON.stringify(list.slice(0, 2)));
  const early = list.slice(at).filter((f) => !f.committed && f.tiles.some((t) => /-me$|^shown-tile$/.test(t)));
  assert.equal(list[at].tiles.includes('edit-me'), false, 'first frame after the edit event: ' + list[at].tiles);
  assert.deepEqual(early, [], 'general tiles before a sync after the event: ' + JSON.stringify(early.slice(0, 3)));
  const drawn = list.findIndex((f) => f.extra);
  assert.ok(drawn >= 0, 'the feed drew the edit');
  assert.equal(list[drawn].tiles.includes('edit-me'), false, 'frame the feed shows the spoiler');
  assert.ok(list.slice(Math.min(at, drawn)).every((f) => !f.tiles.includes('edit-me')), 'edit-me came back');
  // Tiles of other messages come back only from a committed sync.
  const back = list.findIndex((f, i) => i >= at && f.tiles.includes('kept-me'));
  assert.ok(back >= at && list[back].committed > 0, 'kept-me back before a committed sync: frame ' + back + ' ' + JSON.stringify(list[back]));

  // A delete, picker still open: gone on the first frame after the event
  // (or before it, when a refresh's sync drew the delete first), and never
  // back.
  await waitFor(b, 'drop-me shown', tileShown('drop-me'));
  await record();
  await hostApi('theo', 'history', { op: 'delete_message', channel_id: general, message_id: dropped.message_id });
  await waitFor(b, 'delete drawn and its event heard', `!${post('drop target')} && window.rec.events > 0`);
  list = await frames();
  at = afterEvent(list, 'delete');
  assert.ok(list[0].tiles.includes('drop-me'), 'drop-me shown before the delete: ' + JSON.stringify(list.slice(0, 2)));
  const gone = list.findIndex((f) => !f.tiles.includes('drop-me'));
  assert.ok(gone > 0 && gone <= at && list.slice(gone).every((f) => !f.tiles.includes('drop-me')), 'drop-me after its delete: ' + list.slice(gone).map((f) => f.tiles.join('+')).join(' | '));
  await closePicker();

  // Repro B: an edit in a channel that is not on screen, with the channel's
  // sync held. The event alone takes the tiles out: opening the picker never
  // shows them, nor one whose message only changed wording (kept-me), until
  // the sync has run; then kept-me comes back and away-me does not.
  await click(b, chan(clips));
  await waitFor(b, 'in clips for the GIF edit', `${q('#message')}.getAttribute('aria-label') === 'Message #clips'`);
  await holdOp(b, 'sync');
  // A sync sent before the hold could still read the edit made next.
  await waitFor(b, 'no general sync in flight', '!window.syncsOut');
  await record();
  await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: away.message_id, body: 'away target\n||\nhttps://x.test/away-me.gif\n||' });
  await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: keptGif.message_id, body: 'kept target, reworded https://x.test/kept-me.gif' });
  await waitFor(b, 'both edit events received', 'window.rec.events >= 2');
  await openLocal();
  const held = await tilesNow();
  assert.deepEqual(held.filter((t) => /-me$|shown-tile/.test(t)), [], 'general tiles while its sync is held: ' + held);
  await b.evaluate('window.release.sync(); window.fetch = window.realFetch; void 0');
  await waitFor(b, 'kept-me back after the sync', `[...document.querySelectorAll('#gif-popover .gif-tile img')].some((i) => i.src.includes('kept-me'))`);
  list = await frames();
  at = afterEvent(list, 'off-screen edit');
  assert.ok(list.slice(at).every((f) => !f.tiles.includes('away-me')), 'away-me shown after its edit');
  const keptBack = list.findIndex((f, i) => i >= at && f.tiles.includes('kept-me'));
  assert.ok(keptBack > at && list[keptBack].committed > 0, 'kept-me shown before the sync: frame ' + keptBack);
  const gifsAfter = await tilesNow();
  assert.ok(gifsAfter.includes('shown-tile') && !gifsAfter.some((t) => /edit-me|drop-me|away-me/.test(t)), 'after the sync: ' + gifsAfter);
  await closePicker();
  await click(b, chan(general));
  await waitFor(b, 'back in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);

  // A feed drawn from history older than the latest event indexes nothing:
  // with the sync held after a concealing edit, leaving and reopening the
  // channel redraws every row from the stored, unedited message.
  const stale = await gifMsg('chat-r6-stale', 'stale target https://x.test/stale-me.gif');
  await waitFor(b, 'stale target', `!!${post('stale target')}`);
  assert.ok((await pickerGifs()).some((g) => g.includes('stale-me')), 'stale-me indexed');
  await holdOp(b, 'sync');
  // A sync sent before the hold could still read the edit made next.
  await waitFor(b, 'no general sync in flight', '!window.syncsOut');
  await record();
  await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: stale.message_id, body: 'stale target ||https://x.test/stale-me.gif||' });
  await waitFor(b, 'edit event received', 'window.rec.events >= 1');
  await click(b, chan(clips));
  await waitFor(b, 'in clips', `${q('#message')}.getAttribute('aria-label') === 'Message #clips'`);
  await click(b, chan(general));
  await waitFor(b, 'general redrawn', `${q('#message')}.getAttribute('aria-label') === 'Message #general' && !!${post('stale target')}`);
  assert.equal(await b.evaluate(`!!${post('stale target')}.querySelector('.spoiler')`), false, 'the redraw used the stored, unedited message');
  await openLocal();
  const whileHeld = await tilesNow();
  assert.ok(!whileHeld.includes('stale-me'), 'stale-me from a stale redraw: ' + whileHeld);
  await b.evaluate('window.release.sync(); window.fetch = window.realFetch; void 0');
  await waitFor(b, 'edit drawn after the sync', `!!${post('stale target')}?.querySelector('.spoiler')`);
  await waitFor(b, 'shown-tile back after the sync', `[...document.querySelectorAll('#gif-popover:popover-open .gif-tile img')].some((i) => i.src.includes('shown-tile'))`);
  list = await frames();
  at = afterEvent(list, 'stale redraw');
  assert.ok(list.slice(at).every((f) => !f.tiles.includes('stale-me')), 'stale-me shown after its edit');
  await closePicker();

  // Whole-DOM leak scan (review round 7). A message carries a unique token in
  // its text and in a GIF URL; the surfaces that can show it are opened, then
  // another session conceals (or deletes) it. The whole document is scanned
  // after settling and on every animation frame from the one where the app
  // has applied the change (the feed row shows the spoiler or is gone; for a
  // channel off screen, from the event on): every text node, every attribute
  // (href, src, title, aria-*, alt, data-*, style…), input and textarea
  // values, open popovers and dialogs (they are in the document),
  // document.title and any notification payload. Round 8 made it strict: the
  // token may appear nowhere, not inside an unrevealed spoiler either; the
  // one exception is the value of an inline editor the user has changed
  // (.inline-edit-form.is-dirty), which is their own typing. At settle it
  // also reads the accessibility tree (CDP), the text of a select-all, and
  // what More → Copy text puts on the clipboard.
  const installScan = (p) => p.evaluate(`(() => {
    window.notified = [];
    const capture = (title, options) => { window.notified.push({ title, options }); };
    window.Notification = Object.assign(function (title, options) { capture(title, options); return { close() {} }; }, { permission: 'denied', requestPermission: async () => 'denied' });
    if (window.ServiceWorkerRegistration) ServiceWorkerRegistration.prototype.showNotification = async function (title, options) { capture(title, options); };
    window.clipped = [];
    navigator.clipboard.writeText = async (text) => { window.clipped.push(String(text)); };
    // Select all, read the selection's text, then put selection and focus back.
    window.selectionScan = (token) => {
      const active = document.activeElement;
      const field = active && typeof active.selectionStart === 'number' ? [active.selectionStart, active.selectionEnd, active.selectionDirection] : null;
      const sel = getSelection();
      const ranges = [...Array(sel.rangeCount)].map((_, i) => sel.getRangeAt(i).cloneRange());
      sel.selectAllChildren(document.body);
      const text = String(sel);
      sel.removeAllRanges();
      for (const r of ranges) sel.addRange(r);
      if (active && document.activeElement !== active) active.focus({ preventScroll: true });
      if (field) active.setSelectionRange(...field);
      return text.includes(token);
    };
    window.leakScan = (token) => {
      const hits = new Set();
      const where = (el) => {
        const own = el.id ? '#' + el.id : el.tagName.toLowerCase() + (typeof el.className === 'string' && el.className.trim() ? '.' + el.className.trim().split(/\\s+/).join('.') : '');
        const host = el.parentElement?.closest('[id]');
        return own + (host ? ' in #' + host.id : '');
      };
      const walk = document.createTreeWalker(document.documentElement, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT);
      for (let n = walk.currentNode; n; n = walk.nextNode()) {
        if (n.nodeType === Node.TEXT_NODE) {
          if (n.data.includes(token)) hits.add('text of ' + where(n.parentElement));
          continue;
        }
        for (const a of n.attributes) if (a.value.includes(token)) hits.add('[' + a.name + '] of ' + where(n));
        if ((n.tagName === 'INPUT' || n.tagName === 'TEXTAREA') && !n.matches('.inline-edit-form.is-dirty textarea') && n.value.includes(token)) hits.add('value of ' + where(n));
      }
      if (document.title.includes(token)) hits.add('document.title');
      if (window.notified.some((p) => JSON.stringify(p).includes(token))) hits.add('notification');
      return [...hits];
    };
    // Round 10: a channel teardown the page has run (the app's noise:invalidated).
    window.addEventListener('noise:invalidated', () => { if (window.rec) window.rec.invalidated = (window.rec.invalidated || 0) + 1; });
  })()`);
  await installScan(b);
  const scan = (token, p = b) => p.evaluate(`leakScan(${JSON.stringify(token)})`);
  const rowFor = (id) => `document.querySelector('#feed [data-key="m:${id}"]')`;
  const recordScan = (token, applied, p = b) => p.evaluate(`(() => {
    const rec = window.rec = { frames: [], events: 0, synced: 0, on: true };
    const tick = () => {
      if (!rec.on) return;
      rec.frames.push({ events: rec.events, synced: rec.syncedAfterEvent || 0, committed: rec.committedAfterEvent || 0, commits: rec.committed || 0, applied: !!(${applied}), hits: leakScan(${JSON.stringify(token)}) });
      requestAnimationFrame(tick);
    };
    tick();
  })()`);
  const settle = async (p = b) => {
    await wait(600);
    await p.evaluate('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
  };
  const leakResults = [];
  // A check outside the frame scan, reported with it.
  const check = (label, ok, detail = '') => {
    const line = `check ${label}: ` + (ok ? 'ok' : 'FAILED' + (detail ? ' ' + detail : ''));
    console.log(line);
    leakResults.push({ ok, line });
  };
  // The accessibility tree as Chromium builds it, without the subtree of a
  // changed inline editor: the nodes whose properties hold the token.
  const axScan = async (token, p = b) => {
    await p.send('Accessibility.enable');
    const { nodes } = await p.send('Accessibility.getFullAXTree', {}, { timeoutMs: 60000 });
    const skip = new Set();
    const dirty = await p.send('Runtime.evaluate', { expression: `document.querySelector('.inline-edit-form.is-dirty textarea')` });
    if (dirty.result?.objectId) {
      await p.send('DOM.getDocument', { depth: 0 });
      const { node } = await p.send('DOM.describeNode', { objectId: dirty.result.objectId });
      await p.send('Runtime.releaseObject', { objectId: dirty.result.objectId });
      const byId = new Map(nodes.map((n) => [n.nodeId, n]));
      const stack = nodes.filter((n) => n.backendDOMNodeId === node.backendNodeId).map((n) => n.nodeId);
      while (stack.length) {
        const id = stack.pop();
        if (skip.has(id)) continue;
        skip.add(id);
        stack.push(...(byId.get(id)?.childIds || []));
      }
    }
    return nodes.filter((n) => !skip.has(n.nodeId) && JSON.stringify(n).includes(token))
      .map((n) => `${n.role?.value || '?'} ${JSON.stringify(String(n.name?.value ?? '').slice(0, 48))}`);
  };
  // More → Copy text on a row: what reached the clipboard.
  const copyScan = async (id) => {
    await b.evaluate(`window.clipped = []; ${toolIn(id, 'More')}.click(); void 0`);
    await waitFor(b, 'More menu for Copy text', `${q('#message-menu')}.matches(':popover-open')`);
    await b.evaluate(`[...document.querySelectorAll('#message-menu button')].find((x) => x.textContent === 'Copy text').click(); void 0`);
    await waitFor(b, 'copied', 'window.clipped.length > 0');
    return b.evaluate('window.clipped[0]');
  };
  // The scan at settle (DOM, accessibility tree, select-all, and Copy text
  // when `copy` names a row), then every frame from `from` (the first frame
  // where the app has applied the change, or the event) to the end.
  const leakVerdict = async (label, token, from = 'applied', { copy = null, page = b } = {}) => {
    const atSettle = await scan(token, page);
    const list = await frames(page);
    const ax = await axScan(token, page);
    const selected = await page.evaluate(`selectionScan(${JSON.stringify(token)})`);
    const clip = copy ? await copyScan(copy) : null;
    const extra = [...ax.map((n) => 'accessibility tree ' + n), ...(selected ? ['select-all text'] : []), ...(clip?.includes(token) ? ['Copy text ' + JSON.stringify(clip)] : [])];
    const applied = list.findIndex((f) => (from === 'event' ? f.events > 0 : f.applied));
    // A surface that holds the feed row back never shows the change: then
    // from the first frame after the event's sync reply.
    const start = applied >= 0 ? applied : list.findIndex((f) => f.synced > 0);
    const leaky = start < 0 ? [] : list.slice(start).map((f, i) => [start + i, f.hits]).filter(([, h]) => h.length);
    const settleHits = [...atSettle, ...extra];
    const line = `leak scan ${label}: ` + (applied < 0 ? 'NEVER APPLIED in the feed; ' : '') + (start < 0 ? 'no frame after the sync; ' + (settleHits.length ? `LEAK at settle [${settleHits.join('; ')}]` : 'clean at settle') : !settleHits.length && !leaky.length
      ? `clean (settle: DOM, accessibility tree, select-all${copy ? ', Copy text ' + JSON.stringify(clip) : ''}; ${list.length - start} frames from frame ${start} of ${list.length})`
      : `LEAK at settle [${settleHits.join('; ')}]; ${leaky.length} of ${list.length - start} frames from frame ${start} leak` + (leaky.length ? `, first ${leaky[0][0]}: [${leaky[0][1].join('; ')}]` : ''));
    console.log(line);
    leakResults.push({ ok: applied >= 0 && !settleHits.length && !leaky.length, line });
    return { list, clip };
  };
  const secretMsg = async (label, { reply = false } = {}) => {
    const token = 'tok' + label + Math.random().toString(36).slice(2, 8);
    const msg = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-r7-' + token, body: 'secret ' + token + ' https://x.test/' + token + '.gif', upload_ids: [] })).message;
    if (reply) await hostApi('jules', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-r7-reply-' + token, body: 'answering ' + label, reply_to_seq: msg.seq, upload_ids: [] });
    await waitFor(b, 'secret ' + label, `!!${rowFor(msg.message_id)}` + (reply ? ` && [...document.querySelectorAll('#feed .rp-text')].some((q) => q.textContent.includes(${JSON.stringify(token)}))` : ''));
    return { token, msg };
  };
  const toolIn = (id, label) => `${rowFor(id)}.querySelector('.hovbar button[aria-label="${label}"]')`;
  const concealedRow = (id) => `!!${rowFor(id)}?.querySelector('.spoiler:not(.is-revealed)')`;
  const resetSurfaces = async () => {
    await b.evaluate(`(() => {
      for (const id of ['message-menu', 'gif-popover']) { const p = document.getElementById(id); if (p.matches(':popover-open')) p.hidePopover(); }
      const lb = document.getElementById('image-lightbox'); if (lb?.open) lb.close();
      if (!document.getElementById('reply-bar').hidden) document.getElementById('reply-cancel').click();
    })()`);
  };

  // 1. Concealing edit with the reply bar on it, a reply to it in another
  // row, the hover toolbar shown and its More menu open.
  {
    const { token, msg } = await secretMsg('edit', { reply: true });
    await b.evaluate(`${toolIn(msg.message_id, 'Reply')}.click()`);
    await waitFor(b, 'reply bar', `!${q('#reply-bar')}.hidden && ${q('#reply-bar')}.textContent.includes(${JSON.stringify(token)})`);
    const box = await b.evaluate(`(() => { const r = ${rowFor(msg.message_id)}.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()`);
    await b.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: box.x, y: box.y });
    await b.evaluate(`${toolIn(msg.message_id, 'More')}.click()`);
    await waitFor(b, 'More menu', `${q('#message-menu')}.matches(':popover-open')`);
    const before = await scan(token);
    assert.ok(before.some((h) => h.includes('reply-bar')) && before.some((h) => h.includes('feed')), 'the token is on screen before: ' + before);
    await recordScan(token, concealedRow(msg.message_id));
    await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: msg.message_id, body: 'secret ||' + token + ' https://x.test/' + token + '.gif||' });
    await waitFor(b, 'concealing edit applied', concealedRow(msg.message_id)).catch(() => {});
    await settle();
    const { clip } = await leakVerdict('edit (reply bar, More menu, hover toolbar, reply row)', token, 'applied', { copy: msg.message_id });
    check('Copy text of a concealed message gives the placeholder', clip === 'secret ▒▒▒▒▒', JSON.stringify(clip));
    await resetSurfaces();
  }

  // 2. The picker open on the GIF and the reply bar on the message; the chat
  // event is held while a full refresh draws the spoiler, then released.
  {
    const { token, msg } = await secretMsg('refresh');
    await b.evaluate(`${toolIn(msg.message_id, 'Reply')}.click()`);
    await openLocal();
    await waitFor(b, 'token tile', `[...document.querySelectorAll('#gif-popover:popover-open .gif-tile img')].some((i) => i.src.includes(${JSON.stringify(token)}))`);
    await b.evaluate('window.holdEvents = new Promise((r) => (window.releaseEvents = r)); void 0');
    await recordScan(token, concealedRow(msg.message_id));
    await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: msg.message_id, body: 'secret ||' + token + ' https://x.test/' + token + '.gif||' });
    await b.evaluate(`window.dispatchEvent(new Event('noise:refresh')); void 0`);
    // The refresh alone draws the spoiler and clears every surface, while
    // the event is still held.
    await waitFor(b, 'refresh drew the spoiler', concealedRow(msg.message_id));
    await settle();
    const midway = await scan(token);
    check('refresh with the event still held: spoiler drawn and the scan clean', !midway.length && (await b.evaluate('window.rec.events')) === 0, '[' + midway.join('; ') + ']');
    await b.evaluate('window.holdEvents = null; window.releaseEvents(); void 0');
    await waitFor(b, 'event and its sync', '(window.rec.syncedAfterEvent || 0) >= 1').catch(() => {});
    await settle();
    await leakVerdict('edit drawn by a full refresh, event held then released (picker, reply bar)', token, 'applied', { copy: msg.message_id });
    await resetSurfaces();
  }

  // 3. Delete, with the reply bar on it, a reply row and its More menu open.
  {
    const { token, msg } = await secretMsg('delete', { reply: true });
    await b.evaluate(`${toolIn(msg.message_id, 'Reply')}.click()`);
    await waitFor(b, 'reply bar', `${q('#reply-bar')}.textContent.includes(${JSON.stringify(token)})`);
    await b.evaluate(`${toolIn(msg.message_id, 'More')}.click()`);
    await waitFor(b, 'More menu', `${q('#message-menu')}.matches(':popover-open')`);
    await recordScan(token, `!${rowFor(msg.message_id)}`);
    await hostApi('theo', 'history', { op: 'delete_message', channel_id: general, message_id: msg.message_id });
    await waitFor(b, 'delete applied', `!${rowFor(msg.message_id)}`).catch(() => {});
    await settle();
    await leakVerdict('delete (reply bar, More menu, reply row)', token);
    await resetSurfaces();
  }

  // 4. The image preview open full size (lightbox), then a concealing edit.
  // The GIF URL is answered with a 1x1 GIF so the preview stays.
  {
    const gif = Buffer.from('R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7', 'base64').toString('base64');
    const onPaused = (event) => {
      let m;
      try { m = JSON.parse(typeof event.data === 'string' ? event.data : Buffer.from(event.data).toString('utf8')); } catch { return; }
      if (m.method === 'Fetch.requestPaused') b.send('Fetch.fulfillRequest', { requestId: m.params.requestId, responseCode: 200, responseHeaders: [{ name: 'Content-Type', value: 'image/gif' }], body: gif }).catch(() => {});
    };
    b.ws.addEventListener('message', onPaused);
    await b.send('Fetch.enable', { patterns: [{ urlPattern: 'https://x.test/tok*', requestStage: 'Request' }] });
    const { token, msg } = await secretMsg('lightbox');
    await waitFor(b, 'preview loaded', `!!${rowFor(msg.message_id)}.querySelector('img.inline-media-preview.is-zoomable')?.complete`);
    await b.evaluate(`${rowFor(msg.message_id)}.querySelector('img.inline-media-preview').click()`);
    await waitFor(b, 'lightbox', `${q('#image-lightbox')}.open`);
    await recordScan(token, concealedRow(msg.message_id));
    await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: msg.message_id, body: 'secret ||' + token + ' https://x.test/' + token + '.gif||' });
    await waitFor(b, 'concealing edit applied', concealedRow(msg.message_id)).catch(() => {});
    await settle();
    await leakVerdict('edit (image lightbox open)', token, 'applied', { copy: msg.message_id });
    await resetSurfaces();
    await b.send('Fetch.disable');
    b.ws.removeEventListener('message', onPaused);
  }

  // 5. A concealing edit in a channel that is not on screen, picker open.
  {
    const { token, msg } = await secretMsg('away');
    assert.ok((await pickerGifs()).some((g) => g.includes(token)), 'away token indexed');
    await click(b, chan(clips));
    await waitFor(b, 'in clips', `${q('#message')}.getAttribute('aria-label') === 'Message #clips'`);
    await openLocal();
    await recordScan(token, 'false');
    await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: msg.message_id, body: 'secret ||' + token + ' https://x.test/' + token + '.gif||' });
    await waitFor(b, 'event and its sync', 'window.rec.events >= 1 && (window.rec.syncedAfterEvent || 0) >= 1');
    await settle();
    await leakVerdict('off-screen edit (picker open)', token, 'event');
    await resetSurfaces();
    await click(b, chan(general));
    await waitFor(b, 'back in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  }
  // 6. The reply bar while a draft is being typed: the excerpt follows the
  // concealing edit; target, draft, caret and focus stay.
  {
    const { token, msg } = await secretMsg('draft');
    await b.evaluate(`${toolIn(msg.message_id, 'Reply')}.click()`);
    await b.evaluate(`(() => { const m = ${q('#message')}; m.focus(); m.value = 'my draft text'; m.dispatchEvent(new Event('input', { bubbles: true })); m.setSelectionRange(3, 8); })()`);
    await recordScan(token, concealedRow(msg.message_id));
    await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: msg.message_id, body: 'secret ||' + token + ' https://x.test/' + token + '.gif||' });
    await waitFor(b, 'concealing edit applied', concealedRow(msg.message_id)).catch(() => {});
    await settle();
    await leakVerdict('edit (reply bar with a draft being typed)', token);
    const kept = await b.evaluate(`(() => { const m = ${q('#message')}; return { focus: document.activeElement === m, value: m.value, sel: [m.selectionStart, m.selectionEnd], bar: !${q('#reply-bar')}.hidden, text: ${q('#reply-bar-text')}.textContent }; })()`);
    assert.deepEqual({ focus: kept.focus, value: kept.value, sel: kept.sel, bar: kept.bar }, { focus: true, value: 'my draft text', sel: [3, 8], bar: true }, JSON.stringify(kept));
    assert.ok(kept.text.startsWith('Replying to Theo') && kept.text.includes('▒'), kept.text);
    await resetSurfaces();
    await b.evaluate(`(() => { const m = ${q('#message')}; m.value = ''; m.dispatchEvent(new Event('input', { bubbles: true })); })()`);
  }

  // 7. An open inline editor on my reply to it: the reply quote in my row
  // follows the edit, the editor moving into the redrawn row with its draft,
  // selection and focus. The More menu that was open on a concealed message
  // closes and leaves focus on that row's More button (case 1 checks the
  // scan; this checks where focus went).
  {
    const { token, msg } = await secretMsg('editor');
    const mine = (await hostApi('jamie', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-r7-mine-' + token, body: 'my answer', reply_to_seq: msg.seq, upload_ids: [] })).message;
    await waitFor(b, 'my reply', `!!${rowFor(mine.message_id)}?.querySelector('.rp-text')?.textContent.includes(${JSON.stringify(token)})`);
    await b.evaluate(`${toolIn(mine.message_id, 'More')}.click()`);
    await waitFor(b, 'More menu', `${q('#message-menu')}.matches(':popover-open')`);
    await b.evaluate(`[...document.querySelectorAll('#message-menu button')].find((x) => x.textContent.includes('Edit message')).click()`);
    await waitFor(b, 'editor', `!!${rowFor(mine.message_id)}.querySelector('.inline-edit-form textarea')`);
    await b.evaluate(`(() => { const t = ${rowFor(mine.message_id)}.querySelector('.inline-edit-form textarea'); t.focus(); t.value = 'my answer, rewritten'; t.setSelectionRange(2, 9); })()`);
    const quoteHidden = `!${rowFor(mine.message_id)}?.querySelector('.rp-text')?.textContent.includes(${JSON.stringify(token)})`;
    await recordScan(token, quoteHidden);
    await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: msg.message_id, body: 'secret ||' + token + ' https://x.test/' + token + '.gif||' });
    await waitFor(b, 'concealing edit applied', concealedRow(msg.message_id) + ' && ' + quoteHidden).catch(() => {});
    await settle();
    await leakVerdict('edit (an open inline editor on a reply to it)', token);
    const editor = await b.evaluate(`(() => { const t = ${rowFor(mine.message_id)}?.querySelector('.inline-edit-form textarea'); return t && { focus: document.activeElement === t, value: t.value, sel: [t.selectionStart, t.selectionEnd] }; })()`);
    assert.deepEqual(editor, { focus: true, value: 'my answer, rewritten', sel: [2, 9] });
    await key(b, 'Escape');
    await waitFor(b, 'editor closed', `!${rowFor(mine.message_id)}.querySelector('.inline-edit-form')`);
    // Focus after a More menu closed by a content change.
    const { token: t2, msg: m2 } = await secretMsg('menufocus');
    await b.evaluate(`${toolIn(m2.message_id, 'More')}.click()`);
    await waitFor(b, 'More menu', `${q('#message-menu')}.matches(':popover-open')`);
    await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: m2.message_id, body: 'secret ||' + t2 + '||' });
    await waitFor(b, 'menu closed by the edit', `!${q('#message-menu')}.matches(':popover-open') && ${concealedRow(m2.message_id)}`);
    const focusNow = await b.evaluate(`(() => { const a = document.activeElement; return a === ${toolIn(m2.message_id, 'More')} ? 'More' : a.tagName + '.' + a.className + ' ' + (a.getAttribute('aria-label') || '') + ' in ' + (a.closest('[data-key]')?.dataset.key || '-'); })()`);
    assert.equal(focusNow, 'More', 'focus on the More button of the redrawn row');
    // A reaction alone leaves an open menu open.
    await b.evaluate(`${toolIn(m2.message_id, 'More')}.click()`);
    await waitFor(b, 'More menu again', `${q('#message-menu')}.matches(':popover-open')`);
    await hostApi('rik', 'history', { op: 'toggle_reaction', channel_id: general, message_id: m2.message_id, emoji: '👀' });
    // Measured once the page has the reaction (its row waits for the menu):
    // a message sent after it is drawn.
    const after = (await hostApi('jules', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-after-reaction-' + t2, body: 'after the reaction ' + t2, upload_ids: [] })).message;
    await waitFor(b, 'a later message drawn', `!!${rowFor(after.message_id)}`, 15000);
    await settle();
    assert.equal(await b.evaluate(`${q('#message-menu')}.matches(':popover-open')`), true, 'a reaction closed the menu');
    await resetSurfaces();
  }

  // 8. Held tiles come back after any sync that covers the event: an
  // off-screen event's own sync fails once, then a full refresh syncs the
  // channel; the untouched tile returns to the open picker without
  // reopening it.
  {
    const { token, msg } = await secretMsg('p3');
    const other = await gifMsg('chat-r7-p3-other-' + token, 'unrelated line');
    assert.ok((await pickerGifs()).some((g) => g.includes(token)), 'p3 tile indexed');
    await click(b, chan(clips));
    await waitFor(b, 'in clips', `${q('#message')}.getAttribute('aria-label') === 'Message #clips'`);
    await openLocal();
    await b.evaluate('window.failSyncs = 1; void 0');
    await recordScan(token, 'false');
    await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: other.message_id, body: 'unrelated line, edited' });
    await waitFor(b, 'event, its sync failed', 'window.rec.events >= 1 && window.failSyncs === 0');
    await b.evaluate(`window.dispatchEvent(new Event('noise:refresh')); void 0`);
    await waitFor(b, 'tile back after a full refresh', `[...document.querySelectorAll('#gif-popover:popover-open .gif-tile img')].some((i) => i.src.includes(${JSON.stringify(token)}))`);
    const p3 = await frames();
    const at3 = p3.findIndex((f) => f.events > 0);
    // Gone from the event on until a later sync succeeded (the failed one is
    // not counted), then back in the open picker.
    assert.ok(at3 > 0 && p3[at3 - 1].hits.length > 0, 'p3 tile shown before the event');
    assert.deepEqual(p3.slice(at3).filter((f) => f.hits.length && !f.committed), [], 'p3 tile back before a committed sync');
    assert.ok(p3.slice(at3).some((f) => !f.hits.length), 'p3 tile held after the event');
    assert.ok(msg.message_id);
    await resetSurfaces();
    await click(b, chan(general));
    await waitFor(b, 'back in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  }

  // Round 8. My own message with the token, concealed by me from another
  // session while its inline editor is open here.
  const mySecret = async (label) => {
    const token = 'tok' + label + Math.random().toString(36).slice(2, 8);
    const msg = (await hostApi('jamie', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-r8-' + token, body: 'secret ' + token + ' https://x.test/' + token + '.gif', upload_ids: [] })).message;
    await waitFor(b, 'my secret ' + label, `!!${rowFor(msg.message_id)}`);
    return { token, msg };
  };
  const openEditor = async (id) => {
    await b.evaluate(`${toolIn(id, 'More')}.click()`);
    await waitFor(b, 'More menu', `${q('#message-menu')}.matches(':popover-open')`);
    await b.evaluate(`[...document.querySelectorAll('#message-menu button')].find((x) => x.textContent.includes('Edit message')).click()`);
    await waitFor(b, 'editor', `!!${rowFor(id)}.querySelector('.inline-edit-form textarea')`);
  };
  const conceal = (token) => 'secret ||' + token + ' https://x.test/' + token + '.gif||';
  // 9. The editor untouched: it closes, focus on the row.
  {
    const { token, msg } = await mySecret('pristine');
    await openEditor(msg.message_id);
    await recordScan(token, concealedRow(msg.message_id));
    await hostApi('jamie', 'history', { op: 'edit_message', channel_id: general, message_id: msg.message_id, body: conceal(token) });
    await waitFor(b, 'concealing edit applied', concealedRow(msg.message_id)).catch(() => {});
    await settle();
    const ed = await b.evaluate(`(() => { const r = ${rowFor(msg.message_id)}; return { open: !!r.querySelector('.inline-edit-form'), focus: r === document.activeElement || r.contains(document.activeElement) }; })()`);
    check('an untouched editor closes when its message changes, focus on the row', !ed.open && ed.focus, JSON.stringify(ed));
    await leakVerdict('own message concealed elsewhere, its editor open and untouched', token, 'applied', { copy: msg.message_id });
    await resetSurfaces();
  }
  // 10. The editor changed: draft, focus and selection stay, with a notice;
  // its value (the user's own typing) is the one place the token may stay.
  {
    const { token, msg } = await mySecret('dirty');
    await openEditor(msg.message_id);
    const draft = 'secret ' + token + ' and a second thought';
    await b.evaluate(`(() => { const t = ${rowFor(msg.message_id)}.querySelector('.inline-edit-form textarea'); t.focus(); t.value = ${JSON.stringify(draft)}; t.dispatchEvent(new Event('input', { bubbles: true })); t.setSelectionRange(2, 6); })()`);
    await recordScan(token, concealedRow(msg.message_id));
    await hostApi('jamie', 'history', { op: 'edit_message', channel_id: general, message_id: msg.message_id, body: conceal(token) });
    await waitFor(b, 'concealing edit applied', concealedRow(msg.message_id)).catch(() => {});
    await settle();
    const ed = await b.evaluate(`(() => { const r = ${rowFor(msg.message_id)}, t = r.querySelector('.inline-edit-form textarea'); return t && { value: t.value, focus: document.activeElement === t, sel: [t.selectionStart, t.selectionEnd], notice: r.querySelector('.inline-edit-form .edit-notice')?.textContent || null }; })()`);
    check('a changed editor keeps draft, focus and selection and says the message changed',
      !!ed && ed.value === draft && ed.focus && ed.sel.join() === '2,6' && /changed/.test(ed.notice || ''), JSON.stringify(ed));
    await leakVerdict('own message concealed elsewhere, its editor changed (the draft is exempt)', token);
    await key(b, 'Escape', {}, `${rowFor(msg.message_id)}.querySelector('.inline-edit-form textarea')`);
    await waitFor(b, 'changed editor closed', `!${rowFor(msg.message_id)}.querySelector('.inline-edit-form')`);
    const closed = await scan(token);
    check('the changed editor closed: nothing left', !closed.length, '[' + closed.join('; ') + ']');
    await resetSurfaces();
  }
  // 11. Sol's round-8 repro: #clips on screen, the picker open, the #general
  // event held, then a full refresh. The tile goes with the refresh's
  // committed sync of #general (the content signal for synced rows), before
  // the event is released.
  {
    const { token, msg } = await secretMsg('offrefresh');
    assert.ok((await pickerGifs()).some((g) => g.includes(token)), 'offrefresh tile indexed');
    await click(b, chan(clips));
    await waitFor(b, 'in clips', `${q('#message')}.getAttribute('aria-label') === 'Message #clips'`);
    await openLocal();
    await waitFor(b, 'token tile', `[...document.querySelectorAll('#gif-popover:popover-open .gif-tile img')].some((i) => i.src.includes(${JSON.stringify(token)}))`);
    await waitFor(b, 'no general sync in flight', '!window.syncsOut');
    await b.evaluate('window.holdEvents = new Promise((r) => (window.releaseEvents = r)); void 0');
    // Applied: a commit of a general sync sent after the edit was stored (a
    // sync already under way could commit the old body first).
    await recordScan(token, '(window.rec.freshCommitted || 0) > 0');
    await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: msg.message_id, body: conceal(token) });
    await b.evaluate(`window.rec.afterEdit = true; window.dispatchEvent(new Event('noise:refresh')); void 0`);
    await waitFor(b, 'refresh committed a general sync sent after the edit', '(window.rec.freshCommitted || 0) >= 1');
    await settle();
    const midway = await scan(token);
    check('off-screen refresh with the event held: the tile is gone', !midway.length && (await b.evaluate('window.rec.events')) === 0, '[' + midway.join('; ') + ']');
    await b.evaluate('window.holdEvents = null; window.releaseEvents(); void 0');
    await waitFor(b, 'event and its sync', 'window.rec.events >= 1 && (window.rec.syncedAfterEvent || 0) >= 1').catch(() => {});
    await settle();
    await leakVerdict('off-screen edit committed by a full refresh, event held then released (picker open)', token);
    await resetSurfaces();
    await click(b, chan(general));
    await waitFor(b, 'back in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  }
  // 12. Closed surfaces: a reply started then cancelled keeps no excerpt,
  // and a closed lightbox keeps no file name.
  {
    const { token, msg } = await secretMsg('closed');
    await b.evaluate(`${toolIn(msg.message_id, 'Reply')}.click()`);
    await waitFor(b, 'reply bar', `${q('#reply-bar')}.textContent.includes(${JSON.stringify(token)})`);
    await b.evaluate(`document.getElementById('reply-cancel').click()`);
    await b.evaluate(`${post("here's the frame-time graph")}.querySelector('img.post-image').click()`);
    await waitFor(b, 'lightbox', `${q('#image-lightbox')}.open`);
    await b.evaluate(`document.getElementById('lightbox-close').click()`);
    // The dialog's close event is a task of its own.
    await waitFor(b, 'lightbox closed', `!${q('#image-lightbox')}.open`);
    await settle();
    const shut = await b.evaluate(`(() => { const d = document.getElementById('lightbox-download'); return { download: d.getAttribute('download'), href: d.getAttribute('href'), title: document.getElementById('lightbox-title').textContent, reply: document.getElementById('reply-bar-text').textContent }; })()`);
    check('closed lightbox and cancelled reply keep nothing', shut.download === null && shut.href === null && !shut.title && !shut.reply, JSON.stringify(shut));
    await recordScan(token, concealedRow(msg.message_id));
    await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: msg.message_id, body: conceal(token) });
    await waitFor(b, 'concealing edit applied', concealedRow(msg.message_id)).catch(() => {});
    await settle();
    await leakVerdict('edit after a reply was cancelled and the lightbox closed', token);
    await resetSurfaces();
  }
  // 13. Editing my own message shows its source (owner ruling), with a
  // note when it holds spoilers.
  {
    const mine = (await hostApi('jamie', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-r9-note', body: 'note case ||my own twist||', upload_ids: [] })).message;
    await waitFor(b, 'note case', `!!${rowFor(mine.message_id)}`);
    await openEditor(mine.message_id);
    assert.deepEqual(await b.evaluate(`(() => { const f = ${rowFor(mine.message_id)}.querySelector('.inline-edit-form'); return [f.firstElementChild.className, f.querySelector('.edit-note')?.textContent, f.querySelector('textarea').value]; })()`),
      ['edit-note', 'Spoilers are shown as source while editing.', 'note case ||my own twist||']);
    await key(b, 'Escape', {}, `${rowFor(mine.message_id)}.querySelector('.inline-edit-form textarea')`);
    await waitFor(b, 'note editor closed', `!${rowFor(mine.message_id)}.querySelector('.inline-edit-form')`);
  }
  // Reloading a tab should never require a workspace takeover.
  const refreshPresence = async () => {
    await b.evaluate(`(() => {
      const real = window.fetch;
      window.presenceAnswered = false;
      window.fetch = function (url, init) {
        let cmd;
        try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
        const reply = real(url, init);
        if (cmd?.op !== 'online_members') return reply;
        return reply.then((res) => {
          const json = res.json.bind(res);
          res.json = async () => { const d = await json(); if (d?.ok === true) window.presenceAnswered = true; return d; };
          return res;
        });
      };
      window.unhookPresence = () => { if (window.fetch !== real) window.fetch = real; };
      window.dispatchEvent(new Event('noise:refresh'));
    })()`);
    await waitFor(b, 'presence checked', 'window.presenceAnswered', 30000);
    await b.evaluate('window.unhookPresence(); void 0');
  };
  // 14. Another tab of this profile (same browser, same IndexedDB) commits a
  // concealing edit while this page shows #clips with the picker open and
  // its own events held: this page's tile goes when that tab's sync
  // commits (the per-profile BroadcastChannel), before its own event.
  {
    const { token, msg } = await secretMsg('tab');
    assert.ok((await pickerGifs()).some((g) => g.includes(token)), 'tab tile indexed');
    await click(b, chan(clips));
    await waitFor(b, 'in clips', `${q('#message')}.getAttribute('aria-label') === 'Message #clips'`);
    await openLocal();
    await waitFor(b, 'token tile', `[...document.querySelectorAll('#gif-popover:popover-open .gif-tile img')].some((i) => i.src.includes(${JSON.stringify(token)}))`);
    await waitFor(b, 'no general sync in flight', '!window.syncsOut');
    await b.evaluate('window.holdEvents = new Promise((r) => (window.releaseEvents = r)); void 0');
    // The second tab, in the background (this page keeps drawing frames).
    const { targetId } = await b.send('Target.createTarget', { url: 'about:blank', background: true }, { sessionId: null });
    const { sessionId: tab } = await b.send('Target.attachToTarget', { targetId, flatten: true }, { sessionId: null });
    const inTab = async (expression) => {
      const r = await b.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, { sessionId: tab });
      if (r.exceptionDetails) throw Error('[tab] ' + (r.exceptionDetails.exception?.description || r.exceptionDetails.text));
      return r.result?.value;
    };
    await b.send('Page.navigate', { url: h.signInUrl('jamie') }, { sessionId: tab });
    await tabSignedIn(inTab, `!document.querySelector('#panes').hidden && ${q('#message')}.getAttribute('aria-label') === 'Message #general' && !!${rowFor(msg.message_id)}`);
    await recordScan(token, '(window.rec.committed || 0) > 0');
    await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: msg.message_id, body: conceal(token) });
    await until('the second tab drew the edit', () => inTab(concealedRow(msg.message_id)), 30000);
    // Reported by the check below when it never comes.
    await waitFor(b, 'a sync the other tab committed', '(window.rec.committed || 0) >= 1', 10000).catch(() => {});
    await settle();
    const midway = await scan(token);
    check('another tab committed the edit, this page\'s event held: the tile is gone', !midway.length && (await b.evaluate('window.rec.events')) === 0 && (await b.evaluate('window.rec.committed || 0')) > 0, '[' + midway.join('; ') + '], committed syncs ' + (await b.evaluate('window.rec.committed || 0')));
    await b.evaluate('window.holdEvents = null; window.releaseEvents(); void 0');
    await settle();
    await leakVerdict('concealing edit committed by another tab of this profile (picker open, events held)', token);
    await b.send('Target.closeTarget', { targetId }, { sessionId: null });
    // The other tab may have taken the session over (the host may still say
    // so after it closed): ask with a refresh, and take it back.
    await refreshPresence();
    await resetSurfaces();
    await click(b, chan(general));
    await waitFor(b, 'back in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  }
  // Round 10: the channel and session teardowns, and the cross-tab feed.
  // Another tab of this profile in the same headless browser (`on`), in the
  // background; `early` runs in it before the app's own scripts. `page`
  // drives it like a page (evaluate, send) for the scan helpers.
  const openTab = async (early = '', on = b) => {
    const { targetId } = await on.send('Target.createTarget', { url: 'about:blank', background: true }, { sessionId: null });
    const { sessionId } = await on.send('Target.attachToTarget', { targetId, flatten: true }, { sessionId: null });
    const run = async (expression) => {
      const r = await on.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true, userGesture: true }, { sessionId });
      if (r.exceptionDetails) throw Error('[tab] ' + (r.exceptionDetails.exception?.description || r.exceptionDetails.text));
      return r.result?.value;
    };
    await on.send('Page.enable', {}, { sessionId, timeoutMs: 90000 });
    if (early) await on.send('Page.addScriptToEvaluateOnNewDocument', { source: early }, { sessionId });
    await on.send('Page.navigate', { url: h.signInUrl('jamie') }, { sessionId });
    await tabSignedIn(run, `!document.querySelector('#panes').hidden && ${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
    const page = { label: 'tab', evaluate: run, send: (method, params = {}, opts = {}) => on.send(method, params, { ...opts, sessionId }) };
    return { run, page, close: () => on.send('Target.closeTarget', { targetId }, { sessionId: null }) };
  };
  // 15. Cross-tab feed: this page shows the row, its events held; the other
  // tab (its events held too) commits the concealing edit in a full sync
  // that then waits on another channel. The row here is drawn again from
  // storage when that commit is announced, not when the writer's sync ends.
  {
    const { token, msg } = await secretMsg('xfeed');
    await waitFor(b, 'no general sync in flight', '!window.syncsOut');
    await b.evaluate('window.holdEvents = new Promise((r) => (window.releaseEvents = r)); void 0');
    // In the other tab: event replies never arrive; with window.gateOn, every
    // sync after a general one waits for window.openGate().
    const tab = await openTab(`(() => {
      const real = window.fetch;
      let general = false;
      const gate = new Promise((r) => (window.openGate = r));
      window.fetch = function (url, init) {
        let cmd;
        try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
        if (cmd?.op === 'wait') return new Promise(() => {});
        if (window.gateOn && cmd?.op === 'sync' && cmd.channel_id !== ${general} && general) { window.gated = (window.gated || 0) + 1; return gate.then(() => real(url, init)); }
        const reply = real(url, init);
        if (window.gateOn && cmd?.op === 'sync' && cmd.channel_id === ${general}) reply.then(() => { general = true; }, () => {});
        return reply;
      };
    })()`);
    await recordScan(token, concealedRow(msg.message_id));
    await hostApi('theo', 'history', { op: 'edit_message', channel_id: general, message_id: msg.message_id, body: conceal(token) });
    await tab.run(`window.gateOn = true; window.dispatchEvent(new Event('noise:refresh')); void 0`);
    await waitFor(b, 'the row drawn from the other tab\'s commit', concealedRow(msg.message_id), 15000).catch(() => {});
    // The writer's next channel sync is asked for after its general one
    // commits (a permission check comes first): waited for, not timed.
    await until('the other tab\'s next sync held', async () => (await tab.run('window.gated || 0')) > 0, 15000).catch(() => {});
    await settle();
    const gated = await tab.run('window.gated || 0');
    await leakVerdict('another tab committed a concealing edit in a full sync, this feed showing the row (events held)', token);
    check('the other tab\'s full sync was still waiting on another channel', gated > 0, 'held syncs ' + gated);
    await tab.run('window.openGate(); void 0');
    await tab.close();
    await b.evaluate('window.holdEvents = null; window.releaseEvents(); void 0');
    await refreshPresence();
    await resetSurfaces();
  }
  // A second browser signed in as Rik (a plain member) for a private channel
  // he reads through a role: access revoked and restored, then its lease
  // lapsing, while Seen in Server shows its GIF.
  const priv = await hostApi('jamie', 'account', { op: 'create_channel', name: 'r10-secret', kind: 'text', private: true });
  const pc = priv.channel_id;
  const { role_id: readers } = await hostApi('jamie', 'account', { op: 'create_role', name: 'r10-readers' });
  await hostApi('jamie', 'account', { op: 'assign_role', role_id: readers, member_id: h.members.rik.member_id });
  await hostApi('jamie', 'account', { op: 'assign_role', role_id: readers, member_id: h.members.jamie.member_id });
  const grantRik = (on) => hostApi('jamie', 'account', { op: 'set_channel_overrides', channel_id: pc, target_type: 'role', target_id: readers, allow: on ? ['view_channels'] : [], deny: [] });
  await grantRik(true);
  const ptoken = 'tokpriv' + Math.random().toString(36).slice(2, 8);
  await hostApi('jamie', 'history', { op: 'send_message', channel_id: pc, client_message_id: 'r10-gif-' + ptoken, body: 'private gif https://x.test/' + ptoken + '.gif', upload_ids: [] });
  const twist = (await hostApi('jamie', 'history', { op: 'send_message', channel_id: pc, client_message_id: 'r10-twist-' + ptoken, body: 'private twist ||' + ptoken + ' ending||', upload_ids: [] })).message;
  const r = await launchBrowser({ label: 'chat-rik', disableGpu: true });
  browsers.push(r);
  await size(r, 1440, 900);
  await r.navigate(h.signInUrl('rik'));
  await waitFor(r, 'Rik signed in', `!document.querySelector('#panes').hidden && !!${q(`#channels button[data-id="${pc}"]`)}`, 30000);
  await installScan(r);
  const rikRow = `document.querySelector('#feed [data-key="m:${twist.message_id}"]')`;
  const openPrivate = async () => {
    await waitFor(r, 'private channel listed', `!!${q(`#channels button[data-id="${pc}"]`)}`, 30000);
    // Its rows stored first, so the channel opens on them (not empty).
    await waitFor(r, 'private rows stored', `new Promise((done) => {
      const open = indexedDB.open('noise-offline-v1');
      open.onsuccess = () => {
        const db = open.result, all = db.transaction('messages').objectStore('messages').getAll();
        all.onsuccess = () => { db.close(); done(all.result.some((m) => m.c === ${pc} && m.seq === ${twist.seq})); };
        all.onerror = () => { db.close(); done(false); };
      };
      open.onerror = () => done(false);
    })`, 30000);
    await click(r, `#channels button[data-id="${pc}"]`);
    await waitFor(r, 'private twist', `!!${rikRow}`, 30000);
  };
  const tileOn = (t) => `[...document.querySelectorAll('#gif-popover:popover-open .gif-tile img')].some((i) => i.src.includes(${JSON.stringify(t)}))`;
  // 16. Revoked while off screen with the picker open: the tile goes. Then
  // restored: the spoiler Rik had revealed starts concealed.
  {
    await openPrivate();
    await r.evaluate(`${rikRow}.querySelector('.spoiler').click()`);
    assert.equal(await r.evaluate(`${rikRow}.textContent.includes(${JSON.stringify(ptoken)})`), true, 'revealed');
    // Its tile may wait for the sync its chat events asked for.
    await openLocal(r);
    await waitFor(r, 'private tile indexed', tileOn(ptoken), 15000);
    await r.evaluate(`document.getElementById('gif-popover').hidePopover(); void 0`);
    await click(r, chan(general));
    await waitFor(r, 'Rik in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
    await openLocal(r);
    await waitFor(r, 'private tile', tileOn(ptoken));
    // Round 11: measured from the host's answer. window.accessReply is set
    // when the app reads the first channel list without the channel (its
    // own read of the reply resolves, so before its handler runs); only a
    // list: a server_busy answer lists nothing and is retried, so it is
    // not the answer the app acts on. The store's follow-up sync is held:
    // its serial lock is taken here.
    await r.evaluate(`(() => {
      const real = window.fetch;
      window.fetch = function (url, init) {
        let cmd;
        try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
        const reply = real(url, init);
        if (cmd?.op !== 'list_channels') return reply;
        return reply.then((res) => {
          const json = res.json.bind(res);
          res.json = async () => {
            const d = await json();
            if (window.accessArmed && d?.ok === true && Array.isArray(d.result?.channels) && !d.result.channels.some((c) => c.channel_id === ${pc} && c.accessible)) window.accessReply = true;
            return d;
          };
          return res;
        });
      };
    })()`);
    await r.evaluate(`new Promise((held) => navigator.locks.request('noise-offline-v1', () => new Promise((done) => { window.releaseSerial = done; held(); })))`);
    await r.evaluate('window.accessArmed = true; window.accessReply = false; void 0');
    await recordScan(ptoken, 'window.accessReply === true', r);
    await grantRik(false);
    // A refresh (periodic, or on the channel-list change) lists the channels.
    await r.evaluate(`window.dispatchEvent(new Event('noise:refresh')); void 0`);
    // A refresh already waiting on the held queue redraws the channel list
    // only after it; the access check answers at once.
    await waitFor(r, 'channel torn down', '(window.rec.invalidated || 0) > 0', 20000).catch(() => {});
    await settle(r);
    await leakVerdict('private channel revoked while off screen, picker open (second browser), from the channel list reply, the storage sync held', ptoken, 'applied', { page: r });
    // The refresh's own sync queues behind the held lock. Round 13: a pass
    // whose list a newer one (the access check's) replaced runs again
    // first, so it may queue a little later.
    let waiting = 0;
    await until('the follow-up sync queued', async () => (waiting = await r.evaluate(`navigator.locks.query().then((s) => s.pending.filter((l) => l.name === 'noise-offline-v1').length)`)) > 0, 10000).catch(() => {});
    check('revoked: the store follow-up sync was still waiting', waiting > 0, 'waiting ' + waiting);
    await r.evaluate('window.accessArmed = false; window.releaseSerial(); void 0');
    await r.evaluate(`document.getElementById('gif-popover').hidePopover(); void 0`);
    await grantRik(true);
    await r.evaluate(`window.dispatchEvent(new Event('noise:refresh')); void 0`);
    await openPrivate();
    const again = await r.evaluate(`(() => { const s = ${rikRow}.querySelector('.spoiler'); return { revealed: s.classList.contains('is-revealed'), text: ${rikRow}.textContent.includes(${JSON.stringify(ptoken)}) }; })()`);
    check('access restored: the spoiler starts concealed', !again.revealed && !again.text, JSON.stringify(again));
  }
  // 17. The lease of a private channel lapses (simulated by moving the
  // stored lease into the past) while it is off screen and its tile shows in
  // the open picker: the next sweep tears the channel down.
  {
    await click(r, chan(general));
    await waitFor(r, 'Rik in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
    await openLocal(r);
    await waitFor(r, 'private tile again', tileOn(ptoken), 15000);
    await recordScan(ptoken, '(window.rec.invalidated || 0) > 0', r);
    // A sync running now (a presence refresh syncs every channel) renews
    // the lease from its permission check, after the write below. The
    // store's serial lock, taken here, is granted once that sync's write
    // has committed and keeps the next one queued until the verdict.
    await r.evaluate(`new Promise((held) => navigator.locks.request('noise-offline-v1', () => new Promise((done) => { window.releaseSerial = done; held(); })))`);
    await r.evaluate(`new Promise((done, fail) => {
      const open = indexedDB.open('noise-offline-v1');
      open.onsuccess = () => {
        const db = open.result, tx = db.transaction('channels', 'readwrite'), store = tx.objectStore('channels');
        const all = store.getAll();
        all.onsuccess = () => { for (const ch of all.result) if (ch.c === ${pc} && ch.private) store.put({ ...ch, lease: Date.now() - 1 }); };
        tx.oncomplete = () => { db.close(); done(); };
        tx.onerror = () => fail(tx.error);
      };
      open.onerror = () => fail(open.error);
    })`);
    // Any read of history sweeps: open another channel.
    await click(r, chan(clips));
    await waitFor(r, 'channel torn down', '(window.rec.invalidated || 0) > 0', 10000).catch(() => {});
    await settle(r);
    await leakVerdict('private channel lease lapsed while off screen, picker open (second browser)', ptoken, 'applied', { page: r });
    await r.evaluate('window.releaseSerial(); void 0');
  }
  await r.close();
  browsers.splice(browsers.indexOf(r), 1);

  // A reply whose original is gone says so instead of jumping.
  const temp = await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-temp', body: 'this one goes away', upload_ids: [] });
  await hostApi('jules', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-orphan', body: 'replying to the thing that goes away', reply_to_seq: temp.message.seq, upload_ids: [] });
  await hostApi('theo', 'history', { op: 'delete_message', channel_id: general, message_id: temp.message.message_id });
  await waitFor(b, 'orphan reply', `!!${post('replying to the thing')} && !${post('this one goes away')}`);
  await b.evaluate(`${post('replying to the thing')}.querySelector('.rp').click()`);
  // The host has pins (WP6): the client asks message_context, and the host's
  // not_found gives the "deleted or expired" notice.
  await waitFor(b, 'missing original notice', `${q('#channel-description')}.textContent.startsWith('That message is no longer available. It was deleted or expired.')`);

  // Own message: More has Edit; Enter saves, and the row says (edited).
  await b.evaluate(`${post('waves at')}.focus(); ${post('waves at')}.querySelector('.hovbar [aria-label=More]').click()`);
  await waitFor(b, 'own message menu', `[...${q('#message-menu')}.querySelectorAll('button')].some((x) => x.textContent === 'Edit message')`);
  await b.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Edit message').click()`);
  await waitFor(b, 'inline editor', `!!${post('waves at')}.querySelector('.inline-edit-form textarea')`);
  assert.deepEqual(await b.evaluate(`[...${post('waves at')}.querySelectorAll('.inline-edit-form button')].map((x) => x.textContent)`), ['Cancel', 'Save']);
  await b.evaluate(`(() => { const t = ${post('waves at')}.querySelector('.inline-edit-form textarea'); t.value = '_waves at everyone again_'; t.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); })()`);
  await waitFor(b, 'edited on the host', `!!${post('waves at everyone again')}?.querySelector('.edited') && !${post('waves at everyone again')}.querySelector('.inline-edit-form')`);

  // Feed updates patch rows in place. An open editor keeps its unsaved text,
  // focus and selection; the first message in view keeps its place; images
  // keep their object URL; an open More menu stays open with its focus.
  await size(b, 1440, 520);
  await wait(300);
  await b.evaluate(`${q('#feed')}.scrollTop = 0; ${q('#feed')}.dispatchEvent(new Event('scroll')); void 0`);
  await b.evaluate(`${post('waves at everyone again')}.focus(); ${post('waves at everyone again')}.querySelector('.hovbar [aria-label=More]').click()`);
  await b.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Edit message').click()`);
  await waitFor(b, 'editor for the regression', `!!${post('waves at everyone again')}.querySelector('.inline-edit-form textarea')`);
  await b.evaluate(`(() => {
    const t = ${post('waves at everyone again')}.querySelector('.inline-edit-form textarea');
    t.value = 'unsaved words in progress'; t.focus(); t.setSelectionRange(3, 9);
    window.keptEditor = t;
    window.keptImage = ${post("here's the frame-time graph")}.querySelector('img.post-image');
    window.keptImageSrc = window.keptImage.src;
    const f = ${q('#feed')};
    f.scrollTop += ${post('config that fixed')}.getBoundingClientRect().top - f.getBoundingClientRect().top - 40;
    f.dispatchEvent(new Event('scroll'));
  })()`);
  await wait(200);
  const anchorOf = `(() => { const f = ${q('#feed')}, top = f.getBoundingClientRect().top; const n = [...f.children].find((x) => x.getBoundingClientRect().bottom > top); return [n.dataset.key, Math.round(n.getBoundingClientRect().top - top)]; })()`;
  const before = await b.evaluate(anchorOf);
  const mara = (await history()).find((m) => m.body.startsWith('patch notes'));
  await hostApi('mara', 'history', { op: 'edit_message', channel_id: general, message_id: mara.message_id, body: mara.body + '\n\nupdate: and a second paragraph\nthat makes this message taller' });
  await hostApi('rik', 'history', { op: 'toggle_reaction', channel_id: general, message_id: mara.message_id, emoji: '👀' });
  await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-during-edit', body: 'arrives while you edit', upload_ids: [] });
  await waitFor(b, 'remote updates rendered', `${q('#feed')}.textContent.includes('arrives while you edit') && ${q('#feed')}.textContent.includes('a second paragraph')`);
  await wait(300);
  const kept = await b.evaluate(`(() => {
    const t = window.keptEditor;
    return { connected: t.isConnected, focused: document.activeElement === t, value: t.value, sel: [t.selectionStart, t.selectionEnd],
      image: window.keptImage.isConnected && window.keptImage.src === window.keptImageSrc };
  })()`);
  assert.deepEqual(kept, { connected: true, focused: true, value: 'unsaved words in progress', sel: [3, 9], image: true });
  const after = await b.evaluate(anchorOf);
  assert.equal(after[0], before[0], 'same first visible row');
  assert.ok(Math.abs(after[1] - before[1]) <= 2, `first visible row kept its place (${before[1]} → ${after[1]})`);
  await b.evaluate(`[...${post('waves at everyone again')}.querySelectorAll('.inline-edit-form button')].find((x) => x.textContent === 'Cancel').click()`);
  await waitFor(b, 'editor closed', `!${post('waves at everyone again')}.querySelector('.inline-edit-form')`);
  // An open More menu survives an update to its own message.
  await b.evaluate(`${post('arrives while you edit')}.focus(); ${post('arrives while you edit')}.querySelector('.hovbar [aria-label=More]').click()`);
  await waitFor(b, 'menu for the regression', `${q('#message-menu')}.matches(':popover-open')`);
  await key(b, 'ArrowDown');
  await b.evaluate(`window.keptItem = document.activeElement; window.keptAnchor = document.querySelector('#feed [aria-expanded="true"]'); void 0`);
  const during = (await history()).find((m) => m.body === 'arrives while you edit');
  await hostApi('rik', 'history', { op: 'toggle_reaction', channel_id: general, message_id: during.message_id, emoji: '🔥' });
  await hostApi('jules', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-during-menu', body: 'arrives while the menu is open', upload_ids: [] });
  await waitFor(b, 'menu-time updates rendered', `${q('#feed')}.textContent.includes('arrives while the menu is open')`);
  await wait(300);
  assert.deepEqual(await b.evaluate(`[${q('#message-menu')}.matches(':popover-open'), document.activeElement === window.keptItem, window.keptAnchor.isConnected]`), [true, true, true]);
  await key(b, 'Escape');
  await waitFor(b, 'menu closed again', `!${q('#message-menu')}.matches(':popover-open') && document.activeElement.getAttribute('aria-label') === 'More' && ${post('arrives while you edit')}.contains(document.activeElement)`);
  // Closing the menu lets the held row catch up: Rik's reaction shows.
  await waitFor(b, 'held row caught up', `!!${post('arrives while you edit')}.querySelector('.reaction-chip')`);
  await size(b, 1440, 900);

  // Reading back: messages that arrive while scrolled up show the jump-to-present bar.
  await size(b, 1440, 520);
  await b.evaluate(`${q('#feed')}.scrollTop = 0; ${q('#feed')}.dispatchEvent(new Event('scroll')); void 0`);
  await wait(300);
  await hostApi('rik', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-late', body: 'late arrival', upload_ids: [] });
  await waitFor(b, 'jump to present', `!${q('#jump-present')}.hidden && ${q('#jump-present-text')}.textContent === '1 new message'`);
  await click(b, '#jump-present');
  await waitFor(b, 'back at the present', `${q('#jump-present')}.hidden && (f => f.scrollHeight - f.scrollTop - f.clientHeight < 48)(${q('#feed')})`);

  await size(b, 1440, 900);

  // Someone typing shows under the feed.
  await waitFor(b, 'typing line', `${q('#typing-bar')}.classList.contains('is-active') && ${q('#typing-text')}.textContent === 'Rik is typing…'`);

  // A file the host refuses: the row offers Send text only; the shell
  // shows the Unsent notice and list (Copy text, Discard) from any channel.
  await b.evaluate(`(() => {
    const input = ${q('#attach-files')};
    const dt = new DataTransfer();
    dt.items.add(new File(['abc'], 'bad\u0001name.txt', { type: 'text/plain' }));
    input.files = dt.files;
    input.dispatchEvent(new Event('change'));
  })()`);
  await waitFor(b, 'file attached', `${q('#draft-files')}.textContent.includes('name.txt')`);
  const caption = 'caption that should survive ||and its twist||';
  await type(b, caption);
  await key(b, 'Enter', {}, q('#message'));
  await waitFor(b, 'refused upload', `!!${post('caption that should survive')}?.querySelector('.sst.is-err')`, 30000);
  const acts = await b.evaluate(`[...${post('caption that should survive')}.querySelectorAll('.sst-act')].map((x) => x.textContent)`);
  assert.deepEqual(acts, ['Retry', 'Send text only', 'Discard']);
  await waitFor(b, 'visible actions need no duplicate count', `${q('#unsent-notice')}.hidden && !${q('#unsent-open')}.hidden`);
  await b.evaluate(`${q('#feed')}.dispatchEvent(new PointerEvent('pointerdown', {bubbles:true})); ${q('#feed')}.scrollTop = 0`);
  await waitFor(b, 'unsent notice', `!${q('#unsent-notice')}.hidden && ${q('#unsent-notice-text')}.textContent === '1 unsent' && !${q('#unsent-open')}.hidden`);
  await click(b, '#unsent-notice');
  await waitFor(b, 'unsent list', `${q('#unsent-dialog')}.open && ${q('#unsent-list')}.textContent.includes('caption that should survive')`);
  // Its spoiler is masked behind Show (owner ruling); Copy text copies what
  // was written; closing the dialog empties the list.
  assert.deepEqual(await b.evaluate(`[...${q('#unsent-list')}.querySelectorAll('.sst-act')].map((x) => x.textContent)`), ['Show', 'Retry', 'Send text only', 'Copy text', 'Discard']);
  await click(b, '#unsent-list [data-recover="discard"]');
  await waitFor(b, 'cancel first, with local copy still available', `${q('#unsent-confirm')}.open && document.activeElement === ${q('#unsent-cancel')} && ${q('#unsent-summary .unsent-file button')}.getAttribute('aria-label').includes('name.txt')`);
  await click(b, '#unsent-cancel');
  await waitFor(b, 'cancel preserves item', `!${q('#unsent-confirm')}.open && ${q('#unsent-dialog')}.open`);
  const unsentText = () => b.evaluate(`${q('#unsent-list .unsent-body')}.textContent`);
  assert.equal(await unsentText(), 'caption that should survive ▒▒▒▒▒');
  assert.equal((await scan('twist')).length, 0, 'unsent spoiler in the DOM');
  await b.evaluate(`${q('#unsent-list .unsent-show')}.click()`);
  assert.deepEqual([await unsentText(), await b.evaluate(`${q('#unsent-list .unsent-show')}.getAttribute('aria-pressed')`)], [caption, 'true']);
  await b.evaluate(`${q('#unsent-list .unsent-show')}.click()`);
  assert.equal(await unsentText(), 'caption that should survive ▒▒▒▒▒');
  await b.evaluate(`window.clipped = []; [...${q('#unsent-list')}.querySelectorAll('.sst-act')].find((x) => x.textContent === 'Copy text').click(); void 0`);
  await waitFor(b, 'unsent copied', 'window.clipped.length > 0');
  assert.equal(await b.evaluate('window.clipped[0]'), caption);
  await click(b, '#unsent-close');
  await waitFor(b, 'unsent list emptied on close', `!${q('#unsent-dialog')}.open && ${q('#unsent-list')}.childElementCount === 0`);
  await b.evaluate(`${q('#unsent-open')}.click()`);
  await click(b, '#unsent-list [data-recover="text"]');
  await waitFor(b, 'confirm sending text only', `${q('#unsent-confirm')}.open && document.activeElement === ${q('#unsent-cancel')}`);
  await click(b, '#unsent-apply');
  await until('text-only delivery', async () => (await history()).some((m) => m.body === caption && !m.attachments.length));
  await waitFor(b, 'delivered without file', `!${post('caption that should survive')}.classList.contains('is-pending') && ${q('#unsent-notice')}.hidden`);
  assert.equal((await history()).filter((m) => m.body === caption).length, 1, 'sent once');

  // Density retunes the message tokens.
  for (const [density, avatar] of [['compact', 32], ['comfy', 40], ['default', 40]]) {
    await b.evaluate(`document.body.dataset.density = ${JSON.stringify(density)}`);
    assert.equal(await b.evaluate(`${post('patch notes')}.querySelector('.avatar').getBoundingClientRect().width`), avatar, density);
  }

  // Watch on the go-live row opens Mara's stream without joining voice.
  await b.evaluate(`${q('#feed .ev[data-kind="live"] .ev-watch')}.click()`);
  await waitFor(b, 'watching Mara', `[...document.querySelectorAll('#voice-room-${h.channels.lounge} [data-action=watch-stream]')].some((x) => x.getAttribute('aria-pressed') === 'true')`, 30000);
  assert.equal(await b.evaluate("!!document.querySelector('.media-call')?.textContent.includes('Voice connected')"), false, 'watching does not join voice');

  // Watch opened the room. Its chat pane, while closed, reads nothing that
  // arrives; opening it reads the room.
  const loungeId = h.channels.lounge;
  await waitFor(b, 'room selected', `!${q('#voice-chat-toggle')}.hidden`);
  if (await b.evaluate(`${q('#voice-chat-toggle')}.getAttribute('aria-pressed') === 'true'`)) await click(b, '#voice-chat-toggle');
  const roomMsg = await hostApi('theo', 'history', { op: 'send_message', channel_id: loungeId, client_message_id: 'chat-room-closed', body: 'room chat while the pane is closed', upload_ids: [] });
  await wait(2000);
  assert.ok(((await markerFor(loungeId)) ?? 0) < roomMsg.message.seq, 'a closed room chat stays unread');
  await click(b, '#voice-chat-toggle');
  await until('room chat read once open', async () => ((await markerFor(loungeId)) ?? 0) >= roomMsg.message.seq);

  // An edit and a reaction to a message far behind the newest one (more than
  // a sync page back) reach the open feed through the change cursor.
  await click(b, chan(general));
  await waitFor(b, 'general for old edits', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  for (let n = 0; n < 70; n++)
    await hostApi('rik', 'history', { op: 'send_message', channel_id: general, client_message_id: 'chat-filler-' + n, body: 'filler ' + n, upload_ids: [] });
  await waitFor(b, 'fillers', `!!${post('filler 69')}`, 30000);
  const oldest = (await history()).find((m) => m.body.startsWith('patch notes'));
  await hostApi('mara', 'history', { op: 'edit_message', channel_id: general, message_id: oldest.message_id, body: oldest.body + ' (old edit)' });
  await hostApi('rik', 'history', { op: 'toggle_reaction', channel_id: general, message_id: oldest.message_id, emoji: '🎯' });
  await waitFor(b, 'old message edited and reacted', `${post('patch notes')}.textContent.includes('(old edit)') && ${post('patch notes')}.textContent.includes('🎯')`, 30000);

  // An empty channel welcomes you by name and adds no action of its own: the
  // composer is it (W224), one press away and named for the channel.
  const empty = await hostApi('jamie', 'account', { op: 'create_channel', name: 'quiet-room', kind: 'text', private: false });
  await waitFor(b, 'new channel listed', `!!${q(`#channels button[data-id="${empty.channel_id}"]`)}`, 30000);
  await click(b, `#channels button[data-id="${empty.channel_id}"]`);
  await waitFor(b, 'welcome', `${q('#feed .feed-empty h3')}?.textContent === 'Welcome to #quiet-room'`);
  assert.equal(await b.evaluate(`${q('#feed .feed-empty')}.querySelectorAll('button').length`), 0);
  const emptyBox = await b.evaluate("(() => { const m = document.querySelector('#message'), r = m.getBoundingClientRect(), x = r.x + r.width / 2, y = r.y + r.height / 2; return { x, y, label: m.getAttribute('aria-label'), disabled: m.disabled, uncovered: document.elementFromPoint(x, y) === m }; })()");
  assert.deepEqual([emptyBox.label, emptyBox.disabled, emptyBox.uncovered], ['Message #quiet-room', false, true]);
  for (const type of ['mousePressed', 'mouseReleased']) await b.send('Input.dispatchMouseEvent', { type, x: emptyBox.x, y: emptyBox.y, button: 'left', clickCount: 1 });
  assert.equal(await b.evaluate("document.activeElement.id"), 'message');
  // Its first messages arrive while the window is in the background: the
  // host's marker stays at the start, and the jump bar counts them with the
  // NEW divider.
  await size(b, 1440, 520);
  await b.evaluate('window.realHasFocus = document.hasFocus; document.hasFocus = () => false; void 0');
  for (let n = 0; n < 20; n++)
    await hostApi('theo', 'history', { op: 'send_message', channel_id: empty.channel_id, client_message_id: 'quiet-' + n, body: 'quiet line ' + n, upload_ids: [] });
  await waitFor(b, 'first unread with a bar', `!!${post('quiet line 19')} && !!${q('#feed .newline')} && !${q('#unread-bar')}.hidden && ${q('#unread-bar-text')}.textContent.startsWith('20 new messages')`, 30000);
  await b.evaluate('document.hasFocus = window.realHasFocus; void 0');
  await key(b, 'Escape', {}, 'document.body');
  await waitFor(b, 'read', `${q('#unread-bar')}.hidden`);

  // Phones: a go-live row whose stream ended says "was live".
  await click(b, chan(general));
  await waitFor(b, 'general for the live row', `${q('#message')}.getAttribute('aria-label') === 'Message #general' && !!${q('#feed .ev[data-kind="live"]')}`);
  await size(b, 390, 844);
  await waitFor(b, 'phone live row', `getComputedStyle(${q('#feed .ev[data-kind="live"] .ev-short')}).display !== 'none' && ${q('#feed .ev[data-kind="live"]')}.innerText.includes('Mara is live')`);
  for (const bot of [...h.bots]) {
    if (!(await bot.evaluate("[...document.querySelectorAll('[data-action=share-screen]')].some((c) => c.title.includes('Sharing picture'))").catch(() => false))) continue;
    h.bots.splice(h.bots.indexOf(bot), 1);
    await bot.close().catch(() => {});
  }
  await waitFor(b, 'ended stream row', `${q('#feed .ev[data-kind="live"]')}.classList.contains('past') && ${q('#feed .ev[data-kind="live"]')}.innerText.includes('Mara was live')`, 45000);
  await size(b, 1440, 900);

  // 18. Another tab signs this profile out while this page has Unsent open
  // with an item's spoiler shown and the GIF picker's DOM filled: after the
  // teardown nothing of either is left (DOM, accessibility tree, select-all,
  // clipboard). Round 11: measured from the local sign-out commit, with the
  // host's sign-out request held in the signing-out tab, which also leaves
  // at that commit; the host's answer (here a failure) is reported later.
  // The request never reaches the host: Jamie's session stays valid there
  // for the third browser. Last on this page: it ends signed out.
  {
    const token = 'tokbye' + Math.random().toString(36).slice(2, 8);
    await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r10-bye-' + token, body: 'parting gif https://x.test/' + token + '.gif', upload_ids: [] });
    await waitFor(b, 'parting gif', `!!${post('parting gif')}`);
    await openLocal();
    await waitFor(b, 'parting tile', tileOn(token));
    await closePicker();
    // A refused upload: an unsent item whose caption hides the token.
    await b.evaluate(`(() => {
      const input = ${q('#attach-files')};
      const dt = new DataTransfer();
      dt.items.add(new File(['abc'], 'bad\u0001name.txt', { type: 'text/plain' }));
      input.files = dt.files;
      input.dispatchEvent(new Event('change'));
    })()`);
    await waitFor(b, 'file attached', `${q('#draft-files')}.textContent.includes('name.txt')`);
    await type(b, 'goodbye draft ||' + token + '||');
    await key(b, 'Enter', {}, q('#message'));
    await waitFor(b, 'refused upload', `!!${post('goodbye draft')}?.querySelector('.sst.is-err')`, 30000);
    await b.evaluate(`${q('#unsent-open')}.click()`);
    const unsentItem = `[...document.querySelectorAll('#unsent-list .unsent-item')].find((li) => li.textContent.includes('goodbye draft'))`;
    await waitFor(b, 'unsent list', `${q('#unsent-dialog')}.open && !!${unsentItem}`);
    await b.evaluate(`${unsentItem}.querySelector('.unsent-show').click()`);
    const before = await scan(token);
    assert.ok(before.some((x) => x.includes('unsent')) && before.some((x) => x.includes('gif-popover')), 'precondition, token shown: ' + before.join('; '));
    await b.evaluate('window.clipped = []; void 0');
    const tab = await openTab(`(() => {
      const real = window.fetch;
      window.fetch = function (url, init) {
        let cmd;
        try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
        if (cmd?.op !== 'sign_out') return real(url, init);
        window.signOutHeld = true;
        return new Promise((_, fail) => { window.failSignOut = () => { window.signOutHeld = false; fail(new TypeError('simulated: the host did not answer')); }; });
      };
    })()`);
    await installScan(tab.page);
    await waitFor(tab.page, 'parting gif in the other tab', `!!${post('parting gif')}`, 30000);
    // The commit, as this page hears it: the sign-out message, or (without
    // one) a change after which the profile's generation differs.
    await b.evaluate(`(() => {
      window.commitSeen = false;
      const gens = () => new Promise((done) => {
        const open = indexedDB.open('noise-offline-v1');
        open.onsuccess = () => {
          const db = open.result, all = db.transaction('profiles').objectStore('profiles').getAll();
          all.onsuccess = () => { db.close(); done(JSON.stringify(all.result.map((x) => [x.p, x.generation]))); };
          all.onerror = () => { db.close(); done(''); };
        };
        open.onerror = () => done('');
      });
      return gens().then((was) => {
        const bc = new BroadcastChannel('noise-offline-v1');
        bc.onmessage = (e) => {
          if (e.data?.signedOut) window.commitSeen = true;
          else gens().then((now) => { if (now && now !== was) window.commitSeen = true; });
        };
      });
    })()`);
    await recordScan(token, 'window.commitSeen === true');
    await tab.run(`document.getElementById('logout').click(); void 0`);
    // Sign-out asks first (askConfirm, a <dialog>, not window.confirm): yes.
    const asked = await waitFor(tab.page, 'the sign-out question', `!!document.querySelector('dialog.ask-dialog[open] .ask-ok')`, 8000).then(() => true, () => false);
    check('sign-out with queued messages asks first, in a dialog that does not block the page', asked);
    if (asked) await tab.run(`document.querySelector('dialog.ask-dialog[open] .ask-ok').click(); void 0`);
    await waitFor(b, 'signed out here too', `!${q('#entry')}.hidden`, 30000);
    await settle();
    await leakVerdict('another tab signed out (Unsent open with a spoiler shown, picker DOM filled), from the local commit', token);
    const clip = await b.evaluate('window.clipped');
    check('another tab signed out: nothing with the token reached the clipboard', !clip.some((t) => t.includes(token)), JSON.stringify(clip));
    // The tab that signed out: gone at the commit while the host's request waits.
    const left = await waitFor(tab.page, 'the signing-out tab left', `!${q('#entry')}.hidden`, 8000).then(() => true, () => false);
    // A background tab draws no frames: no settle there.
    await wait(600);
    const pending = await tab.run('window.signOutHeld === true');
    const hits = [...await scan(token, tab.page), ...(await axScan(token, tab.page)).map((n) => 'accessibility tree ' + n), ...((await tab.run(`selectionScan(${JSON.stringify(token)})`)) ? ['select-all text'] : [])];
    check('the signing-out tab left at the local commit, the host sign-out request still pending: nothing of the session left (DOM, accessibility tree, select-all)', left && pending && !hits.length, JSON.stringify({ left, pending, hits }));
    const waitingText = await tab.run(`${q('#login-status')}.textContent`);
    await tab.run('window.failSignOut?.(); void 0');
    const answered = await waitFor(tab.page, 'the host answer reported', `${q('#login-status')}.textContent === 'Signed out on this device. The server couldn’t confirm sign-out.'`, 8000).then(() => true, () => false);
    check('the host answer is reported when it comes', answered, JSON.stringify({ waitingText, now: await tab.run(`${q('#login-status')}.textContent`) }));
    await tab.close().catch(() => {});
  }
  // Round 11: a third browser with its own storage, signed in as Jamie (the
  // second tab's sign-out never reached the host): favorites per profile,
  // a row expiring under the host's retention policy, and a session lock.
  // Round 12: channel lists applied in order, a mention inside a spoiler, a
  // refused moderation action, and the lock measured from the refusal.
  // Round 13: an open More menu after a demotion, an inline edit saved
  // while typing on, an older refresh after a newer list, an emoji added
  // while a message queues, an interrupted history reset, and this page's
  // own session refused. Round 14: an inline edit's save in both orders of
  // its update and reply, recovery from the lock banner, attachments while
  // locked, and a removal during the live event wait.
  const c = await launchBrowser({ label: 'chat-third', disableGpu: true });
  browsers.push(c);
  await size(c, 1440, 900);
  const memberName = { jamie: 'Jamie', rik: 'Rik' };
  const signInAs = async (who) => {
    // The sign-in page hands over to /client/: a check made during the
    // hand-over may run in the document that is going away, so wait for the
    // client document showing this member.
    await c.navigate(h.signInUrl(who)).catch(() => {});
    await waitFor(c, who + ' signed in', `location.pathname.startsWith('/client') && document.readyState === 'complete' && !document.querySelector('#panes').hidden && document.querySelector('#user-name')?.textContent === ${JSON.stringify(memberName[who])} && ${q('#message')}.getAttribute('aria-label') === 'Message #general'`, 30000);
    await installScan(c);
    // window.holdEvents (a promise) holds event replies back from the app.
    await c.evaluate(`(() => {
      const real = window.fetch;
      window.fetch = function (url, init) {
        let cmd;
        try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
        const reply = real(url, init);
        if (cmd?.op !== 'wait') return reply;
        return reply.then((res) => {
          const json = res.json.bind(res);
          res.json = async () => { const d = await json(); if (window.holdEvents) await window.holdEvents; return d; };
          return res;
        });
      };
    })()`);
  };
  const favTiles = async () => {
    await openLocal(c);
    const list = await c.evaluate(`[...document.querySelectorAll('#gif-popover .picker-section')].filter((s) => s.querySelector('h4')?.textContent === 'Favorite GIFs').flatMap((s) => [...s.querySelectorAll('.gif-tile img')].map((i) => i.getAttribute('src')))`);
    await c.evaluate(`document.getElementById('gif-popover').hidePopover(); void 0`);
    return list;
  };
  // A stored row of this browser, by channel and seq: `test` (a JS function
  // of the row or undefined) as a promise.
  const storedRow = (ch, seq, test) => `new Promise((done) => {
    const open = indexedDB.open('noise-offline-v1');
    open.onsuccess = () => {
      const db = open.result, all = db.transaction('messages').objectStore('messages').getAll();
      all.onsuccess = () => { db.close(); done((${test})(all.result.find((m) => m.c === ${ch} && m.seq === ${seq}))); };
      all.onerror = () => { db.close(); done(false); };
    };
    open.onerror = () => done(false);
  })`;
  // 19. Favorites are per profile. A list saved before they were (one for
  // the browser) moves to the first profile that loads, and the shared list
  // is removed. Another profile in the same browser sees none of it, and
  // what it saves stays its own.
  {
    const tag = Math.random().toString(36).slice(2, 8);
    const legacy = 'https://x.test/legacy-' + tag + '.gif';
    await c.navigate(h.origin + '/');
    await waitFor(c, 'client document', `location.pathname.startsWith('/client') && document.readyState === 'complete'`, 15000);
    await c.evaluate(`localStorage.setItem('noise.web.gifs.v1', JSON.stringify([{ url: ${JSON.stringify(legacy)}, label: 'legacy' }])); void 0`);
    // Round 12: a migration whose write fails (the profile's copy refused
    // by a full quota) keeps the shared list for the next load.
    const { identifier: quota } = await c.send('Page.addScriptToEvaluateOnNewDocument', { source: `(() => {
      const real = Storage.prototype.setItem;
      Storage.prototype.setItem = function (k, v) {
        if (String(k).startsWith('noise.web.gifs.v1:')) throw new DOMException('quota', 'QuotaExceededError');
        return real.call(this, k, v);
      };
    })()` });
    await signInAs('jamie');
    const keptShared = await c.evaluate(`localStorage.getItem('noise.web.gifs.v1')`);
    await c.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: quota });
    check('a favorites migration whose write fails (quota) keeps the shared list', !!keptShared?.includes(legacy), JSON.stringify({ keptShared }));
    await signInAs('jamie');
    const jamieFavs = await favTiles();
    const stored = await c.evaluate(`({ shared: localStorage.getItem('noise.web.gifs.v1'), scoped: Object.keys(localStorage).filter((k) => k.startsWith('noise.web.gifs.v1:') && localStorage.getItem(k).includes(${JSON.stringify(legacy)})).length })`);
    check('favorites saved before profiles moved to the first profile that loaded; the shared list is gone', jamieFavs.includes(legacy) && stored.shared === null && stored.scoped === 1, JSON.stringify({ jamieFavs, ...stored }));
    const rikGif = 'https://x.test/rikfav-' + tag + '.gif';
    await signInAs('rik');
    await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r11-rikfav-' + tag, body: 'for rik ' + rikGif, upload_ids: [] });
    await waitFor(c, 'Rik sees the GIF', `!!${post('for rik')}`, 30000);
    const rikBefore = await favTiles();
    const rikTile = `[...document.querySelectorAll('#gif-popover .gif-tile')].find((t) => t.querySelector('img')?.getAttribute('src') === ${JSON.stringify(rikGif)})`;
    await openLocal(c);
    await waitFor(c, 'Rik\'s tile', `!!${rikTile}`);
    await c.evaluate(`${rikTile}.querySelector('button[title="Save to favorites"]').click(); document.getElementById('gif-popover').hidePopover(); void 0`);
    const rikAfter = await favTiles();
    await signInAs('jamie');
    const jamieAgain = await favTiles();
    check('another profile in the same browser sees none of this profile\'s favorites, and this one none of its', !rikBefore.includes(legacy) && rikAfter.includes(rikGif) && jamieAgain.includes(legacy) && !jamieAgain.includes(rikGif), JSON.stringify({ rikBefore, rikAfter, jamieAgain }));
  }
  // 20. Retention: the host keeps messages 20 s. A row expires while its
  // channel is off screen and its GIF shows in the open picker; this page's
  // events are held, so it is the store's sweep (no sync) that removes it.
  // Measured from the first moment storage no longer holds the row.
  const admin = (cmd) => execFileSync(h.binary, ['admin', h.state], { encoding: 'utf8', windowsHide: true, input: JSON.stringify(cmd) });
  {
    const tok = 'tokexp' + Math.random().toString(36).slice(2, 8);
    admin({ op: 'set_storage', retention_secs: 20 });
    try {
      const m = (await hostApi('theo', 'history', { op: 'send_message', channel_id: clips, client_message_id: 'r11-exp-' + tok, body: 'expiring https://x.test/' + tok + '.gif', upload_ids: [] })).message;
      await click(c, chan(clips));
      await waitFor(c, 'expiring row', `!!${post('expiring')}`, 30000);
      await waitFor(c, 'stored with an expiry', storedRow(clips, m.seq, '(r) => !!r && r.expires != null'), 15000);
      await click(c, chan(general));
      await waitFor(c, 'back in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
      await openLocal(c);
      await waitFor(c, 'expiring tile', tileOn(tok));
      await c.evaluate('window.holdEvents = new Promise((r) => (window.releaseEvents = r)); void 0');
      await c.evaluate(`(() => {
        window.expiredSeen = false;
        const poll = () => (${storedRow(clips, m.seq, '(r) => !r')}).then((gone) => { if (gone) window.expiredSeen = true; else setTimeout(poll, 50); });
        poll();
      })()`);
      await recordScan(tok, 'window.expiredSeen === true', c);
      await waitFor(c, 'expired from storage', 'window.expiredSeen === true', 40000);
      await settle(c);
      await leakVerdict('a row expired under the retention policy, its channel off screen, picker open (the sweep, events held)', tok, 'applied', { page: c });
    } finally {
      admin({ op: 'set_storage', retention_secs: null });
      await c.evaluate('window.releaseEvents?.(); window.holdEvents = null; void 0').catch(() => {});
      await c.evaluate(`document.getElementById('gif-popover').hidePopover(); void 0`).catch(() => {});
    }
  }
  // 21. Channel lists apply in the order they were sent. Jamie edits his own
  // message in the private channel (unsaved text in the editor); the reply
  // to a list sent during a brief revocation is held; access returns and a
  // newer list confirms it; the held denial, released last, changes
  // nothing. This page's events are held, so only these lists run.
  {
    const tag = Math.random().toString(36).slice(2, 8);
    const mine = (await hostApi('jamie', 'history', { op: 'send_message', channel_id: pc, client_message_id: 'r12-draft-' + tag, body: 'draft target ' + tag, upload_ids: [] })).message;
    await click(c, chan(pc));
    await waitFor(c, 'own private row', `!!${rowFor(mine.message_id)}`, 30000);
    await c.evaluate(`${rowFor(mine.message_id)}.focus(); ${toolIn(mine.message_id, 'More')}.click()`);
    await waitFor(c, 'own menu', `[...${q('#message-menu')}.querySelectorAll('button')].some((x) => x.textContent === 'Edit message')`);
    await c.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Edit message').click()`);
    await waitFor(c, 'editor', `!!${rowFor(mine.message_id)}?.querySelector('.inline-edit-form textarea')`);
    const draft = 'unsaved words ' + tag;
    await c.evaluate(`(() => { const t = ${rowFor(mine.message_id)}.querySelector('.inline-edit-form textarea'); t.value = ${JSON.stringify(draft)}; t.dispatchEvent(new Event('input', { bubbles: true })); })()`);
    await c.evaluate('window.holdEvents = new Promise((r) => (window.releaseEvents = r)); void 0');
    // Every host request is counted while out and traced with its answer;
    // the next channel list after arming has its reply held.
    await c.evaluate(`(() => {
      window.torn = 0;
      window.trace = [];
      window.out = 0;
      addEventListener('noise:invalidated', (e) => { if (e.detail?.channel === ${pc}) { window.torn++; window.trace.push('invalidated ' + e.detail.reason); } });
      const real = window.fetch;
      window.holdNextList = false;
      window.listReplies = 0;
      window.fetch = function (url, init) {
        let cmd;
        try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
        const reply = real(url, init);
        if (!cmd || cmd.op === 'wait') return reply;
        window.out++;
        const label = cmd.op + (cmd.channel_id ?? cmd.channel ?? '');
        reply.then((res) => res.clone().json()).then((d) => {
          window.trace.push(label + ' ' + (d.ok ? (cmd.op === 'list_channels' ? 'lists ' + d.result.channels.some((x) => x.channel_id === ${pc} && x.accessible) : 'ok') : d.error));
        }, () => window.trace.push(label + ' failed')).finally(() => window.out--);
        if (cmd.op !== 'list_channels') return reply;
        if (window.holdNextList) {
          window.holdNextList = false;
          return reply.then((res) => new Promise((done) => { window.listHeld = true; window.trace.push('held'); window.releaseList = () => { window.trace.push('released'); done(res); }; }));
        }
        return reply.then((res) => { const json = res.json.bind(res); res.json = async () => { const d = await json(); if (d?.ok === true && Array.isArray(d.result?.channels)) window.listReplies++; return d; }; return res; });
      };
    })()`);
    // No request of this page out for a while (no refresh in flight), then arm.
    await until('this page idle', async () => {
      if (await c.evaluate('window.out') !== 0) return false;
      await wait(700);
      return (await c.evaluate('window.out')) === 0;
    }, 20000);
    await c.evaluate('window.holdNextList = true; window.trace = []; void 0');
    try {
      await grantRik(false);
      await c.evaluate(`window.dispatchEvent(new Event('noise:refresh')); void 0`);
      await waitFor(c, 'the denial held', 'window.listHeld === true', 15000);
      await grantRik(true);
      await c.evaluate(`window.dispatchEvent(new Event('noise:refresh')); void 0`);
      await waitFor(c, 'a newer list answered', 'window.listReplies > 0', 15000);
      await wait(500);
      await c.evaluate('window.releaseList(); void 0');
      await wait(1500);
      const after = await c.evaluate(`(() => { const t = ${rowFor(mine.message_id)}?.querySelector('.inline-edit-form textarea'); return { editor: !!t, draft: t?.value ?? null, torn: window.torn, rows: document.querySelectorAll('#feed .post').length, trace: window.trace }; })()`);
      check('a channel list released after a newer one changes nothing: the editor keeps its draft', after.editor && after.draft === draft && after.torn === 0 && after.rows > 0, JSON.stringify(after));
    } finally {
      await grantRik(true);
      await c.evaluate('window.releaseList?.(); window.releaseEvents?.(); window.holdEvents = null; void 0').catch(() => {});
    }
    await c.evaluate(`${rowFor(mine.message_id)}?.querySelector('.inline-edit-form button')?.click(); void 0`);
    await click(c, chan(general));
    await waitFor(c, 'back in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  }
  // 22. A mention inside a concealed spoiler does not mark the row as
  // mentioning Jamie (a plain one does).
  {
    const tag = Math.random().toString(36).slice(2, 8);
    const hidden = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r12-sping-' + tag, body: 'spoiled ping ' + tag + ' ||@Jamie||', upload_ids: [] })).message;
    const plain = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r12-pping-' + tag, body: 'plain ping ' + tag + ' @Jamie', upload_ids: [] })).message;
    await waitFor(c, 'ping rows', `!!${rowFor(hidden.message_id)} && !!${rowFor(plain.message_id)}`, 30000);
    const marks = await c.evaluate(`({ hidden: ${rowFor(hidden.message_id)}.classList.contains('is-mention'), plain: ${rowFor(plain.message_id)}.classList.contains('is-mention') })`);
    check('a mention inside a concealed spoiler does not highlight the row (a plain one does)', !marks.hidden && marks.plain, JSON.stringify(marks));
  }
  // 23. A refused action is not lost access. Rik, made a moderator, opens
  // More on Theo's message, is demoted, then picks Delete: the host refuses
  // it (forbidden). A notice, and the channel stays as it was (rows,
  // composer, no teardown). This page's events are held meanwhile.
  {
    const tag = Math.random().toString(36).slice(2, 8);
    const rikId = h.members.rik.member_id;
    const modRoleId = (await hostApi('jamie', 'account', { op: 'list_roles' })).roles.find((r) => r.builtin === 'moderator').role_id;
    await hostApi('jamie', 'account', { op: 'assign_role', role_id: modRoleId, member_id: rikId });
    try {
      await signInAs('rik');
      const target = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r12-mod-' + tag, body: 'mod target ' + tag, upload_ids: [] })).message;
      await waitFor(c, 'mod target', `!!${rowFor(target.message_id)}`, 30000);
      await c.evaluate('window.holdEvents = new Promise((r) => (window.releaseEvents = r)); void 0');
      await c.evaluate(`${rowFor(target.message_id)}.focus(); ${toolIn(target.message_id, 'More')}.click()`);
      await waitFor(c, 'Delete offered', `[...${q('#message-menu')}.querySelectorAll('button')].some((x) => x.textContent === 'Delete message')`);
      // Every notice shown from here, and the host's answer to the delete.
      // The delete is held on its way out and Rik demoted meanwhile: the
      // page picked it as a moderator, the host gets it from a member (a
      // refresh that learns the demotion first cannot take Delete away).
      await c.evaluate(`(() => {
        window.notices = [];
        window.deleteAnswer = null;
        const box = document.getElementById('channel-description');
        new MutationObserver(() => { if (box.textContent) window.notices.push(box.textContent); }).observe(box, { childList: true, characterData: true, subtree: true });
        const real = window.fetch;
        window.fetch = function (url, init) {
          let cmd;
          try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
          if (cmd?.op !== 'delete_message') return real(url, init);
          const out = window.deleteHeld ? Promise.resolve() : new Promise((go) => { window.deleteHeld = true; window.releaseDelete = go; });
          return out.then(() => {
            const reply = real(url, init);
            // The answer the app acts on: a server_busy one is retried.
            reply.then((res) => res.clone().json()).then((d) => { if (d.error !== 'server_busy') window.deleteAnswer = d.ok ? 'ok' : d.error; }, () => { window.deleteAnswer = 'failed'; });
            return reply;
          });
        };
        window.torn = 0;
        addEventListener('noise:invalidated', () => window.torn++);
      })()`);
      await c.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Delete message').click(); void 0`);
      // Delete asks first (W11), quoting the message.
      await waitFor(c, 'delete question', `${q('#delete-dialog')}.open && ${q('#delete-preview')}.textContent.includes('mod target')`);
      await click(c, '#delete-confirm');
      await waitFor(c, 'the delete held', 'window.deleteHeld === true', 15000);
      await hostApi('jamie', 'account', { op: 'unassign_role', role_id: modRoleId, member_id: rikId });
      await c.evaluate('window.releaseDelete(); void 0');
      await waitFor(c, 'the host answered', 'window.deleteAnswer != null', 15000).catch(() => {});
      await waitFor(c, 'a notice', 'window.notices.length > 0', 5000).catch(() => {});
      await wait(800);
      const state = await c.evaluate(`({ answer: window.deleteAnswer, notices: window.notices, row: !!${rowFor(target.message_id)}, rows: document.querySelectorAll('#feed .post').length, composer: !document.getElementById('message').disabled, torn: window.torn })`);
      check('a demoted moderator\'s Delete is refused with a notice; the channel stays (rows, composer, no teardown)', state.answer === 'forbidden' && state.notices.length > 0 && state.row && state.rows > 1 && state.composer && state.torn === 0, JSON.stringify(state));
      // Round 13: the open More menu follows a rank change. Rik made a
      // moderator again (Delete offered), then demoted: once a refresh
      // brings his new rank here, the open menu offers no Delete.
      await hostApi('jamie', 'account', { op: 'assign_role', role_id: modRoleId, member_id: rikId });
      await c.evaluate(`window.dispatchEvent(new Event('noise:refresh')); void 0`);
      await waitFor(c, 'Rik a moderator here', `document.body.dataset.rank === 'moderator'`, 15000);
      await c.evaluate(`${rowFor(target.message_id)}.focus(); ${toolIn(target.message_id, 'More')}.click()`);
      await waitFor(c, 'Delete offered again', `${q('#message-menu')}.matches(':popover-open') && [...${q('#message-menu')}.querySelectorAll('button')].some((x) => x.textContent === 'Delete message')`);
      await hostApi('jamie', 'account', { op: 'unassign_role', role_id: modRoleId, member_id: rikId });
      await c.evaluate(`window.dispatchEvent(new Event('noise:refresh')); void 0`);
      await waitFor(c, 'Rik a member here', `document.body.dataset.rank === 'member'`, 15000).catch(() => {});
      await settle(c);
      const menuAfter = await c.evaluate(`({ rank: document.body.dataset.rank, open: ${q('#message-menu')}.matches(':popover-open'), del: [...${q('#message-menu')}.querySelectorAll('button')].some((x) => x.textContent === 'Delete message') })`);
      check('an open More menu offers no Delete once a refresh demotes this member', menuAfter.rank === 'member' && !menuAfter.del, JSON.stringify(menuAfter));
    } finally {
      await hostApi('jamie', 'account', { op: 'unassign_role', role_id: modRoleId, member_id: rikId }).catch(() => {});
      await c.evaluate('window.releaseEvents?.(); window.holdEvents = null; void 0').catch(() => {});
    }
    await signInAs('jamie');
  }
  // Round 13. Host requests of this page counted while out (for idle waits).
  const storedCount = (ch) => `new Promise((done) => {
    const open = indexedDB.open('noise-offline-v1');
    open.onsuccess = () => {
      const db = open.result, all = db.transaction('messages').objectStore('messages').getAll();
      all.onsuccess = () => { db.close(); done(all.result.filter((m) => m.c === ${ch}).length); };
      all.onerror = () => { db.close(); done(-1); };
    };
    open.onerror = () => done(-1);
  })`;
  // 25. Saving an inline edit while typing on, in both orders of the save's
  // two answers: its own update (the chat event's sync) before the host's
  // reply, and the reply first (#general syncs held). This page's events
  // are held until the newer text is typed. Text typed after submit is not what was saved: from whichever
  // answer comes first, the editor stays open with it, marked unsaved
  // (never "changed elsewhere"); a second submit while the save is out
  // sends nothing; Save then stores the newer text and closes the editor.
  {
    const UNSAVED = 'An earlier version was saved. Your latest changes are not saved yet.';
    // The first edit of each round has its reply held; general syncs are
    // held while window.holdSyncs is set.
    await c.evaluate(`(() => {
      window.edits = 0;
      window.heldSyncs = [];
      const real = window.fetch;
      window.fetch = function (url, init) {
        let cmd;
        try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
        const reply = real(url, init);
        if (window.holdSyncs && cmd?.op === 'sync' && cmd.channel_id === ${general})
          return reply.then((res) => new Promise((done) => window.heldSyncs.push(() => done(res))));
        if (cmd?.op !== 'edit_message') return reply;
        if (++window.edits > 1) return reply;
        return reply.then((res) => new Promise((done) => { window.editHeld = true; window.releaseEdit = () => done(res); }));
      };
    })()`);
    for (const order of ['update first', 'reply first']) {
      const tag = Math.random().toString(36).slice(2, 8);
      const mine = (await hostApi('jamie', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r14-edit-' + tag, body: 'edit me ' + tag, upload_ids: [] })).message;
      await waitFor(c, 'own row', `!!${rowFor(mine.message_id)}`, 30000);
      await c.evaluate(`${rowFor(mine.message_id)}.focus(); ${toolIn(mine.message_id, 'More')}.click()`);
      await waitFor(c, 'own menu', `[...${q('#message-menu')}.querySelectorAll('button')].some((x) => x.textContent === 'Edit message')`);
      await c.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Edit message').click()`);
      const ta = `${rowFor(mine.message_id)}?.querySelector('.inline-edit-form textarea')`;
      await waitFor(c, 'editor', `!!${ta}`);
      const first = 'saved first ' + tag, later = 'saved first ' + tag + ' and more';
      const setText = (v) => c.evaluate(`(() => { const t = ${ta}; t.value = ${JSON.stringify(v)}; t.dispatchEvent(new Event('input', { bubbles: true })); })()`);
      const state = () => c.evaluate(`(() => { const t = ${ta}; const f = t?.closest('form'); const n = f?.querySelector('.edit-notice'); return { editor: !!t, text: t?.value ?? null, dirty: !!f?.classList.contains('is-dirty'), notice: n && !n.hidden ? n.textContent : null }; })()`);
      const good = (st) => st.editor && st.text === later && st.dirty && st.notice === UNSAVED;
      // The state once it is good, or as it is when that never comes.
      const goodState = async (label) => {
        let st = null;
        await until(label, async () => good(st = await state()), 15000).catch(() => {});
        return st;
      };
      await c.evaluate('window.edits = 0; window.editHeld = false; void 0');
      // Events are held until the newer text is typed (an update that lands
      // while the text is still what was saved rightly closes the editor).
      await c.evaluate('window.holdEvents = new Promise((r) => (window.releaseEvents = r)); void 0');
      if (order === 'reply first') await c.evaluate('window.holdSyncs = true; void 0');
      let sent = 0, mid = null, end = null;
      try {
        await setText(first);
        // Submitted and typed on in one task: no update of the save (a
        // periodic full sync can bring it) lands in between.
        await c.evaluate(`(() => { const t = ${ta}; t.closest('form').requestSubmit(); t.value = ${JSON.stringify(later)}; t.dispatchEvent(new Event('input', { bubbles: true })); })()`);
        await waitFor(c, 'the save held', 'window.editHeld === true', 15000);
        await key(c, 'Enter', {}, ta);
        await wait(400);
        sent = await c.evaluate('window.edits');
        if (order === 'update first') {
          // Its update committed to storage and drawn, the reply still held.
          await c.evaluate('window.releaseEvents(); window.holdEvents = null; void 0');
          await waitFor(c, 'the update stored', storedRow(general, mine.seq, `(r) => r?.body === ${JSON.stringify(first)}`), 15000).catch(() => {});
          mid = await goodState('the update taken as the save');
          await c.evaluate('window.releaseEdit(); void 0');
          // The reply handled: the save is no longer out.
          await waitFor(c, 'the reply handled', `!${ta}?.closest('form').hasAttribute('aria-busy')`, 15000).catch(() => {});
        } else {
          await c.evaluate('window.releaseEdit(); void 0');
          mid = await goodState('the reply taken as the save');
          await c.evaluate('window.holdSyncs = false; for (const go of window.heldSyncs.splice(0)) go(); window.releaseEvents(); window.holdEvents = null; void 0');
          await waitFor(c, 'the update stored', storedRow(general, mine.seq, `(r) => r?.body === ${JSON.stringify(first)}`), 15000).catch(() => {});
          // Its sync done: the save is no longer out.
          await waitFor(c, 'the save finished', `!${ta}?.closest('form').hasAttribute('aria-busy')`, 15000).catch(() => {});
        }
        end = await state();
      } finally {
        await c.evaluate('window.releaseEdit?.(); window.holdSyncs = false; for (const go of window.heldSyncs.splice(0)) go(); window.releaseEvents?.(); window.holdEvents = null; void 0').catch(() => {});
      }
      check(`an inline edit saved while typing on (${order}): the editor keeps the newer text, marked unsaved, from the first answer on; a second submit while saving sends nothing`, good(mid) && good(end) && sent === 1, JSON.stringify({ mid, end, sent }));
      // Save again: the newer text is stored and the editor closes on it.
      await c.evaluate(`${ta}?.closest('form').requestSubmit(); void 0`);
      await waitFor(c, 'the newer text stored', storedRow(general, mine.seq, `(r) => r?.body === ${JSON.stringify(later)}`), 15000).catch(() => {});
      await waitFor(c, 'the editor closed on the newer text', `!${ta} && !!${rowFor(mine.message_id)}?.textContent.includes(${JSON.stringify(later)})`, 15000).catch(() => {});
      const saved = await c.evaluate(`({ editor: !!${ta}, shown: ${rowFor(mine.message_id)}?.textContent.includes(${JSON.stringify(later)}) ?? false })`);
      check(`after it (${order}), Save stores the newer text and closes the editor`, !saved.editor && saved.shown, JSON.stringify(saved));
      await c.evaluate(`[...(${rowFor(mine.message_id)}?.querySelectorAll('.inline-edit-form button') || [])].find((b) => b.textContent === 'Cancel')?.click(); void 0`);
    }
  }
  // 26. An older refresh does not draw from its list once a newer one was
  // applied. In the private channel: a refresh's list (sent during a brief
  // revocation) is applied while its member directory is held; access
  // returns and an access check's newer list confirms it; the directory
  // released last, that refresh draws neither the sidebar nor a selection
  // from its old list: the private channel stays listed and open. This
  // page's events are held.
  {
    await click(c, chan(pc));
    await waitFor(c, 'in the private channel', `${q('#message')}.getAttribute('aria-label') === 'Message #r10-secret'`, 15000);
    await c.evaluate('window.holdEvents = new Promise((r) => (window.releaseEvents = r)); void 0');
    await c.evaluate(`(() => {
      window.trace = [];
      window.out = 0;
      window.lists = 0;
      window.holdNextMembers = false;
      window.pcGone = false;
      window.leftPc = false;
      const pcButton = () => document.querySelector(${JSON.stringify(chan(pc))});
      new MutationObserver(() => { if (!pcButton()) window.pcGone = true; }).observe(document.getElementById('channels'), { childList: true, subtree: true });
      new MutationObserver(() => { if (document.getElementById('message').getAttribute('aria-label') !== 'Message #r10-secret') window.leftPc = true; })
        .observe(document.getElementById('message'), { attributes: true, attributeFilter: ['aria-label'] });
      const real = window.fetch;
      window.fetch = function (url, init) {
        let cmd;
        try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
        const reply = real(url, init);
        if (!cmd || cmd.op === 'wait') return reply;
        window.out++;
        const label = cmd.op + (cmd.channel_id ?? cmd.channel ?? '');
        reply.then((res) => res.clone().json()).then((d) => {
          window.trace.push(label + ' ' + (d.ok ? (cmd.op === 'list_channels' ? 'lists ' + d.result.channels.some((x) => x.channel_id === ${pc} && x.accessible) : 'ok') : d.error));
        }, () => window.trace.push(label + ' failed')).finally(() => window.out--);
        if (cmd.op === 'list_channels') return reply.then((res) => { const json = res.json.bind(res); res.json = async () => { const d = await json(); if (d?.ok === true && Array.isArray(d.result?.channels)) window.lists++; return d; }; return res; });
        if (cmd.op === 'list_members' && window.holdNextMembers) {
          window.holdNextMembers = false;
          return reply.then((res) => new Promise((done) => { window.membersHeld = true; window.trace.push('members held'); window.releaseMembers = () => { window.trace.push('members released'); done(res); }; }));
        }
        return reply;
      };
    })()`);
    await until('this page idle', async () => {
      if (await c.evaluate('window.out') !== 0) return false;
      await wait(700);
      return (await c.evaluate('window.out')) === 0;
    }, 20000);
    await c.evaluate('window.holdNextMembers = true; window.trace = []; window.lists = 0; void 0');
    try {
      await grantRik(false);
      await c.evaluate(`window.dispatchEvent(new Event('noise:refresh')); void 0`);
      await waitFor(c, 'the old list in, its directory held', 'window.membersHeld === true && window.lists >= 1', 15000);
      await grantRik(true);
      await c.evaluate(`window.dispatchEvent(new Event('noise:refresh')); void 0`);
      await waitFor(c, 'a newer list answered', 'window.lists >= 2', 15000);
      await wait(500);
      await c.evaluate('window.releaseMembers(); void 0');
      await waitFor(c, 'another pass listed', 'window.lists >= 3', 15000).catch(() => {});
      await until('this page idle again', async () => {
        if (await c.evaluate('window.out') !== 0) return false;
        await wait(700);
        return (await c.evaluate('window.out')) === 0;
      }, 20000).catch(() => {});
      const after = await c.evaluate(`({ label: document.getElementById('message').getAttribute('aria-label'), listed: !!document.querySelector(${JSON.stringify(chan(pc))}), pcGone: window.pcGone, leftPc: window.leftPc, trace: window.trace })`);
      check('an older refresh released after a newer list: the private channel stays listed and open', after.label === 'Message #r10-secret' && after.listed && !after.pcGone && !after.leftPc, JSON.stringify(after));
    } finally {
      await grantRik(true);
      await c.evaluate('window.releaseMembers?.(); window.releaseEvents?.(); window.holdEvents = null; void 0').catch(() => {});
    }
    await click(c, chan(general));
    await waitFor(c, 'back in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  }
  // 27. An emoji added while a message is queueing stays. The queue's
  // storage write is held (an IndexedDB transaction kept open in this
  // page); the composer's emoji picker adds to the text meanwhile.
  {
    const tag = Math.random().toString(36).slice(2, 8);
    await c.evaluate(`new Promise((ready) => {
      const open = indexedDB.open('noise-offline-v1');
      open.onsuccess = () => {
        const db = open.result, tx = db.transaction('outbox', 'readwrite'), st = tx.objectStore('outbox');
        window.writeHeld = true;
        const spin = () => { if (window.writeHeld) st.count().onsuccess = spin; };
        spin();
        tx.oncomplete = () => db.close();
        ready();
      };
    })`);
    let mid = null, glyph = null;
    try {
      await type(c, 'queued ' + tag);
      await key(c, 'Enter', {}, q('#message'));
      await wait(300);
      await click(c, '#emoji-btn');
      await waitFor(c, 'emoji picker', `${q('#emoji-popover')}.matches(':popover-open') && !!${q('#emoji-popover')}.querySelector('.emoji-cell')`);
      glyph = await c.evaluate(`(() => { const b = [...document.querySelectorAll('#emoji-popover .emoji-cell')].find((x) => x.textContent); b.click(); return b.textContent; })()`);
      mid = await c.evaluate(`document.getElementById('message').value`);
    } finally {
      await c.evaluate('window.writeHeld = false; void 0');
    }
    await waitFor(c, 'queued row', `!!${post('queued ' + tag)}`, 15000);
    await wait(600);
    const value = await c.evaluate(`document.getElementById('message').value`);
    check('an emoji added while a message is queueing stays in the composer', !!glyph && mid === 'queued ' + tag + glyph && value === mid, JSON.stringify({ mid, value, glyph }));
    await c.evaluate(`(() => { const m = document.getElementById('message'); m.value = ''; m.dispatchEvent(new Event('input', { bubbles: true })); })()`);
  }
  // 28. An interrupted history reset keeps the channel's rows. The next
  // #general sync is answered "snapshot required" (set on the host's reply)
  // and the refetch fails (network): the rows stay on screen and in
  // storage, never the welcome screen; with the network back, the next
  // sync brings the new message.
  {
    const tag = Math.random().toString(36).slice(2, 8);
    await settle(c);
    const rowsBefore = await c.evaluate(`document.querySelectorAll('#feed .post').length`);
    const storedBefore = await c.evaluate(storedCount(general));
    await c.evaluate(`(() => {
      window.welcome = false;
      const feed = document.getElementById('feed');
      new MutationObserver(() => { if (feed.textContent.includes('Welcome to #general')) window.welcome = true; }).observe(feed, { childList: true, subtree: true, characterData: true });
      window.snapNext = true;
      window.failNext = 0;
      window.syncFails = 0;
      const real = window.fetch;
      window.fetch = function (url, init) {
        let cmd;
        try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
        if (cmd?.op === 'sync' && cmd.channel_id === ${general}) {
          if (window.failNext > 0) {
            window.failNext--;
            window.syncFails++;
            return Promise.reject(new TypeError('Failed to fetch'));
          }
          if (window.snapNext) {
            window.snapNext = false;
            return real(url, init).then(async (res) => {
              const d = await res.json();
              if (d.ok) Object.assign(d.result, { snapshot_required: true, messages: [], updates: [], deletions: [], has_more: false, has_more_deletions: false });
              window.failNext = 2;
              window.snapped = true;
              return new Response(JSON.stringify(d), { status: res.status, headers: { 'Content-Type': 'application/json' } });
            });
          }
        }
        return real(url, init);
      };
    })()`);
    const later = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r13-reset-' + tag, body: 'after reset ' + tag, upload_ids: [] })).message;
    await waitFor(c, 'the reset answered, its refetch failed', 'window.snapped === true && window.syncFails > 0', 20000).catch(() => {});
    await wait(800);
    await settle(c);
    const mid = await c.evaluate(`({ snapped: window.snapped === true, fails: window.syncFails, rows: document.querySelectorAll('#feed .post').length, welcome: window.welcome })`);
    mid.stored = await c.evaluate(storedCount(general));
    check('an interrupted history reset keeps the rows on screen and in storage (no welcome screen)', mid.snapped && mid.fails > 0 && mid.rows > 0 && mid.rows >= rowsBefore && !mid.welcome && mid.stored >= storedBefore && storedBefore > 0, JSON.stringify({ ...mid, rowsBefore, storedBefore }));
    await c.evaluate(`window.failNext = 0; window.snapNext = false; window.dispatchEvent(new Event('noise:refresh')); void 0`);
    await waitFor(c, 'the new message after the network is back', `!!${rowFor(later.message_id)}`, 20000).catch(() => {});
    const end = await c.evaluate(`({ row: !!${rowFor(later.message_id)}, rows: document.querySelectorAll('#feed .post').length, welcome: window.welcome })`);
    check('after an interrupted reset, the next sync completes (the new message in, the old rows kept)', end.row && end.rows > rowsBefore && !end.welcome, JSON.stringify({ ...end, rowsBefore }));
  }
  // Kept for the recovery case (30).
  let lockTok, lockPriv;
  // 24. Session lock: another tab of this profile has its session refused
  // by the host (simulated: its channel list is answered "unauthenticated"),
  // which locks the profile. Documented behaviour (docs/v1-design.md:107,
  // :125; owner ruling, round 12): public history stays readable, private
  // channels' history and the outbox lock until a fresh sign-in, and
  // revealed spoilers are concealed again. This page had a spoiler
  // revealed, an unsent message (refused upload) and a private message's
  // GIF in the open picker, all with the token. Measured from the refusal,
  // with the lock's storage write held (an IndexedDB transaction kept open
  // in the other tab). First: a closed More menu keeps no buttons, anchor
  // or channel.
  {
    const tok = lockTok = 'toklock' + Math.random().toString(36).slice(2, 8);
    const privMsg = (await hostApi('jamie', 'history', { op: 'send_message', channel_id: pc, client_message_id: 'r12-lockpriv-' + tok, body: 'private lock https://x.test/' + tok + '.gif', upload_ids: [] })).message;
    lockPriv = privMsg;
    await click(c, chan(pc));
    await waitFor(c, 'private lock row', `!!${rowFor(privMsg.message_id)}`, 30000);
    await click(c, chan(general));
    await waitFor(c, 'back in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
    const lockMsg = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r11-lock-' + tok, body: 'lock twist ||' + tok + '||', upload_ids: [] })).message;
    await waitFor(c, 'lock row', `!!${rowFor(lockMsg.message_id)}`, 30000);
    await c.evaluate(`${rowFor(lockMsg.message_id)}.focus(); ${toolIn(lockMsg.message_id, 'More')}.click()`);
    await waitFor(c, 'More open', `${q('#message-menu')}.matches(':popover-open') && ${q('#message-menu')}.childElementCount > 0`);
    await key(c, 'Escape', {}, q('#message-menu'));
    const menu = await c.evaluate(`(() => { const m = document.getElementById('message-menu'); return { open: m.matches(':popover-open'), children: m.childElementCount, anchor: !!document.querySelector('#feed [aria-expanded="true"]'), channel: m.channelId ?? null }; })()`);
    check('a closed More menu keeps no buttons, anchor or channel', !menu.open && !menu.children && !menu.anchor && menu.channel == null, JSON.stringify(menu));
    await c.evaluate(`${rowFor(lockMsg.message_id)}.querySelector('.spoiler').click()`);
    assert.ok(await c.evaluate(`${rowFor(lockMsg.message_id)}.textContent.includes(${JSON.stringify(tok)})`), 'lock spoiler revealed');
    await c.evaluate(`(() => {
      const input = ${q('#attach-files')};
      const dt = new DataTransfer();
      dt.items.add(new File(['abc'], 'bad\u0001name.txt', { type: 'text/plain' }));
      input.files = dt.files;
      input.dispatchEvent(new Event('change'));
    })()`);
    await waitFor(c, 'file attached', `${q('#draft-files')}.textContent.includes('name.txt')`);
    await type(c, 'stuck ' + tok);
    await key(c, 'Enter', {}, q('#message'));
    await waitFor(c, 'refused upload', `!!${post('stuck ' + tok)}?.querySelector('.sst.is-err') && !${q('#unsent-open')}.hidden`, 30000);
    await c.evaluate(`${q('#message')}.value = 'Unsent general draft'; ${q('#message')}.dispatchEvent(new Event('input'))`);
    await c.evaluate(`(() => {
      const dt = new DataTransfer(), input = document.getElementById('attach-files');
      dt.items.add(new File(['map'], 'draft-map.txt', {type:'text/plain'}));
      input.files = dt.files;
      input.dispatchEvent(new Event('change'));
    })()`);
    await waitFor(c, 'staged attachment', `document.getElementById('draft-files').textContent.includes('draft-map.txt')`);
    await openLocal(c);
    await waitFor(c, 'private tile', tileOn(tok));
    const tab = await openTab(`(() => {
      const real = window.fetch;
      window.fetch = function (url, init) {
        let cmd;
        try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
        if (window.failAuth && cmd?.op === 'list_channels')
          return Promise.resolve(new Response(JSON.stringify({ ok: false, error: 'unauthenticated' }), { status: 200, headers: { 'Content-Type': 'application/json' } }));
        return real(url, init);
      };
    })()`, c);
    // The refusal, as this page hears it: the lock message (posted when the
    // refusal arrives). Without one, nothing before the stored lock.
    await c.evaluate(`(() => {
      window.lockSeen = false;
      const bc = new BroadcastChannel('noise-offline-v1');
      bc.onmessage = (e) => { if (e.data?.locked) window.lockSeen = true; };
    })()`);
    // The lock's storage write waits behind a transaction kept open there.
    await tab.run(`new Promise((ready) => {
      const open = indexedDB.open('noise-offline-v1');
      open.onsuccess = () => {
        const db = open.result, tx = db.transaction('profiles', 'readwrite'), st = tx.objectStore('profiles');
        window.writeHeld = true;
        const spin = () => { if (window.writeHeld) st.count().onsuccess = spin; };
        spin();
        tx.oncomplete = () => { window.writeDone = true; db.close(); };
        ready();
      };
    })`);
    await recordScan(tok, 'window.lockSeen === true', c);
    await tab.run(`window.failAuth = true; window.dispatchEvent(new Event('noise:refresh')); void 0`);
    await waitFor(c, 'lock seen', 'window.lockSeen === true', 20000).catch(() => {});
    await settle(c);
    check('locked workspace conceals staged files', await c.evaluate("!document.getElementById('draft-files').childElementCount"));
    const stillHeld = await tab.run('window.writeHeld === true && !window.writeDone');
    await leakVerdict('another tab\'s session refused (spoiler revealed, an unsent message, a private GIF in the picker), from the refusal, the lock\'s write held', tok, 'applied', { page: c });
    check('session lock: the lock was not stored yet when this page had acted', stillHeld, JSON.stringify({ stillHeld }));
    await tab.run('window.writeHeld = false; void 0');
    // Public history stays readable (spoilers concealed); the outbox and
    // private history are locked; overlays stay shut.
    await waitFor(c, 'public row drawn concealed', concealedRow(lockMsg.message_id), 15000).catch(() => {});
    await c.evaluate(`document.getElementById('unsent-open').click(); ${rowFor(lockMsg.message_id)}?.querySelector('.hovbar button[aria-label="More"]')?.click(); void 0`);
    await settle(c);
    const gated = await c.evaluate(`({ publicRow: !!${rowFor(lockMsg.message_id)}, concealed: ${concealedRow(lockMsg.message_id)}, unsentRow: !!${post('stuck ' + tok)}, notice: !document.getElementById('unsent-open').hidden, dialog: document.getElementById('unsent-dialog').open, items: document.querySelectorAll('#unsent-list .unsent-item').length, menu: document.getElementById('message-menu').matches(':popover-open') })`);
    check('session locked: public history readable with its spoiler concealed; the outbox locked (no unsent row, Unsent empty); More stays shut', gated.publicRow && gated.concealed && !gated.unsentRow && !gated.notice && !gated.dialog && !gated.items && !gated.menu, JSON.stringify(gated));
    await click(c, chan(pc));
    await waitFor(c, 'in the private channel, drawn locked', `${q('#message')}.getAttribute('aria-label') === 'Message #r10-secret' && document.getElementById('feed').textContent.includes('History is locked')`, 10000).catch(() => {});
    await settle(c);
    const priv = await c.evaluate(`({ rows: document.querySelectorAll('#feed .post').length, locked: document.getElementById('feed').textContent.includes('History is locked'), token: document.body.innerHTML.includes(${JSON.stringify(tok)}) })`);
    check('session locked: private history is locked', !priv.rows && priv.locked && !priv.token, JSON.stringify(priv));
    await tab.close().catch(() => {});
  }
  // 30. Recovery from the lock above: the banner's Sign in again, then a
  // fresh password sign-in (a new session). Private history and the outbox
  // come back (the private message, the unsent message and the Unsent
  // notice), and the banner is gone.
  {
    await waitFor(c, 'the lock banner', `document.getElementById('session-banner')?.hidden === false`, 10000).catch(() => {});
    const bannerBefore = await c.evaluate(`document.getElementById('session-banner')?.hidden === false`);
    await c.evaluate(`document.getElementById('session-signin')?.click(); void 0`);
    await waitFor(c, 'the locked conversation and password prompt', `${q('#reauth')}.open && !${q('#panes')}.hidden && document.activeElement === ${q('#reauth-password')}`, 10000);
    check('the lock replaces stale presence and offers sign-in only once', await c.evaluate(`
      ${q('#user-status')}.textContent === 'Signed out' && ${q('#me-strip')}.dataset.presence === 'offline' &&
      ${q('#me-controls')}.hidden && getComputedStyle(${q('#session-banner')}).visibility === 'hidden'`));
    await c.evaluate(`${q('#reauth-password')}.value = 'wrong-password'; ${q('#reauth-form')}.requestSubmit()`);
    await waitFor(c, 'a failed attempt stays locked', `${q('#reauth-status')}.textContent.includes('Check your password') && ${q('#message')}.disabled`);
    await c.evaluate(`(() => {
      document.getElementById('reauth-password').value = ${JSON.stringify(h.password)};
      document.getElementById('reauth-form').requestSubmit();
    })()`);
    await waitFor(c, 'back in the same private channel', `!${q('#message')}.disabled && ${q('#message')}.getAttribute('aria-label') === 'Message #r10-secret'`, 30000);
    await click(c, chan(general));
    await waitFor(c, 'signed in again', `!document.getElementById('panes').hidden && document.querySelector('#user-name')?.textContent === 'Jamie' && ${q('#message')}.getAttribute('aria-label') === 'Message #general'`, 30000);
    await waitFor(c, 'the unsent message back', `!!${post('stuck ' + lockTok)} && !document.getElementById('unsent-open').hidden && document.getElementById('session-banner')?.hidden !== false && !document.getElementById('message').disabled`, 20000).catch(() => {});
    check('the other channel kept its draft through the failed and successful attempts', await c.evaluate(`${q('#message')}.value === 'Unsent general draft'`));
    check('staged files return only after successful sign-in', await c.evaluate("document.getElementById('draft-files').textContent.includes('draft-map.txt')"));
    const general13 = await c.evaluate(`({ banner: document.getElementById('session-banner')?.hidden === false, unsentRow: !!${post('stuck ' + lockTok)}, notice: !document.getElementById('unsent-open').hidden, composer: !document.getElementById('message').disabled })`);
    await click(c, chan(pc));
    await waitFor(c, 'the private message back', `!!${rowFor(lockPriv.message_id)}`, 20000).catch(() => {});
    const priv13 = await c.evaluate(`({ row: !!${rowFor(lockPriv.message_id)}, locked: document.getElementById('feed').textContent.includes('History is locked') })`);
    check('signed in again from the lock banner: private history and the outbox come back, the banner is gone', bannerBefore && !general13.banner && general13.unsentRow && general13.notice && general13.composer && priv13.row && !priv13.locked, JSON.stringify({ bannerBefore, general13, priv13 }));
    await click(c, chan(general));
    await waitFor(c, 'back in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`);
  }
  // 29. This page's own session refused: its channel list is answered
  // "unauthenticated" while the private channel is on screen. The page
  // stays, locked: private history and its attachment go (not shown, the
  // file's object URL revoked); the public feed and its attachment stay
  // readable and downloadable; a banner offers the sign-in, and Sign in
  // again offers a guest a fresh invite. As Rik: the dev sign-in reuses each
  // member's one session, and Jamie's was refused for this profile above.
  {
    await signInAs('rik');
    const tag = Math.random().toString(36).slice(2, 8);
    const privFile = 'privfile-' + tag + '.png', pubFile = 'pubfile-' + tag + '.png';
    // An image shows borderless, without a download row (feedback-1): its
    // object URL is the image's own.
    const fileLink = (name) => `[...document.querySelectorAll('#feed [data-key^="m:"] .attachment img.post-image')].find((i) => i.alt === ${JSON.stringify(name)})`;
    // Sends an image with a caption from the composer; resolves its
    // object URL once the delivered row holds its bytes.
    const cacheFile = async (name, caption) => {
      await waitFor(c, 'attach enabled', `!${q('#attach')}.disabled`, 15000);
      await c.evaluate(`(async () => {
        const cv = document.createElement('canvas');
        cv.width = cv.height = 4;
        const png = await new Promise((r) => cv.toBlob(r, 'image/png'));
        const input = ${q('#attach-files')};
        const dt = new DataTransfer();
        dt.items.add(new File([png], ${JSON.stringify(name)}, { type: 'image/png' }));
        input.files = dt.files;
        input.dispatchEvent(new Event('change'));
      })()`);
      await waitFor(c, 'file attached', `${q('#draft-files')}.textContent.includes(${JSON.stringify(name)})`);
      await type(c, caption);
      await key(c, 'Enter', {}, q('#message'));
      await waitFor(c, 'delivered', `[...document.querySelectorAll('#feed [data-key^="m:"]')].some((r) => r.textContent.includes(${JSON.stringify(caption)}))`, 30000);
      await until(name + ' cached', async () => {
        if (await c.evaluate(`!!${fileLink(name)}`)) return true;
        await c.evaluate(`window.dispatchEvent(new Event('noise:refresh')); void 0`);
        await wait(700);
        return false;
      }, 30000);
      return c.evaluate(`${fileLink(name)}.src`);
    };
    const pub = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r13-ownlock-' + tag, body: 'still readable ' + tag, upload_ids: [] })).message;
    await waitFor(c, 'public row', `!!${rowFor(pub.message_id)}`, 30000);
    await cacheFile(pubFile, 'public file ' + tag);
    const privRow = (await hostApi('rik', 'history', { op: 'send_message', channel_id: pc, client_message_id: 'r13-ownlock-p-' + tag, body: 'own lock private ' + tag, upload_ids: [] })).message;
    await click(c, chan(pc));
    await waitFor(c, 'private row', `!!${rowFor(privRow.message_id)}`, 30000);
    const privHref = await cacheFile(privFile, 'private file ' + tag);
    // Object URLs are checked by loading them as images (the page's CSP
    // allows blob: images, not fetches): before the lock, it loads.
    const loads = (href) => `new Promise((done) => { const i = new Image(); i.onload = () => done(true); i.onerror = () => done(false); i.src = ${href}; })`;
    const privLoadedBefore = await c.evaluate(loads(JSON.stringify(privHref)));
    await c.evaluate(`(() => {
      window.signInShown = false;
      const entry = document.getElementById('entry');
      new MutationObserver(() => { if (!entry.hidden) window.signInShown = true; }).observe(entry, { attributes: true, attributeFilter: ['hidden'] });
      const real = window.fetch;
      window.fetch = function (url, init) {
        let cmd;
        try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
        if (window.failAuth && cmd?.op === 'list_channels')
          return Promise.resolve(new Response(JSON.stringify({ ok: false, error: 'unauthenticated' }), { status: 200, headers: { 'Content-Type': 'application/json' } }));
        return real(url, init);
      };
      window.failAuth = true;
      window.dispatchEvent(new Event('noise:refresh'));
    })()`);
    await waitFor(c, 'the lock banner', `document.getElementById('session-banner')?.hidden === false || !document.getElementById('entry').hidden`, 15000).catch(() => {});
    // The private feed's teardown drawn (rows gone, the locked notice).
    await waitFor(c, 'the private feed locked', `!document.querySelector('#feed .post') && document.getElementById('feed').textContent.includes('History is locked')`, 15000).catch(() => {});
    await settle(c);
    const inPriv = await c.evaluate(`(async () => ({ rows: document.querySelectorAll('#feed .post').length, locked: document.getElementById('feed').textContent.includes('History is locked'),
      named: document.body.innerHTML.includes(${JSON.stringify(privFile)}) || document.body.innerHTML.includes(${JSON.stringify('own lock private ' + tag)}),
      loads: await ${loads(JSON.stringify(privHref))} }))()`);
    check('this page\'s session refused in the private channel: its history and attachment are gone (not shown, the file\'s object URL revoked)', privLoadedBefore && !inPriv.rows && inPriv.locked && !inPriv.named && !inPriv.loads, JSON.stringify({ ...inPriv, privLoadedBefore }));
    await c.evaluate(`document.querySelector(${JSON.stringify(chan(general))})?.click(); void 0`);
    await waitFor(c, 'in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general' && !!${fileLink(pubFile)}`, 10000).catch(() => {});
    await settle(c);
    const st = await c.evaluate(`(async () => ({ signIn: window.signInShown || !document.getElementById('entry').hidden, panes: !document.getElementById('panes').hidden, banner: document.getElementById('session-banner')?.hidden === false, action: document.getElementById('session-signin')?.textContent ?? null, row: !!${rowFor(pub.message_id)}, rows: document.querySelectorAll('#feed .post').length, welcome: document.getElementById('feed').textContent.includes('Welcome to'),
      pubLoads: ${fileLink(pubFile)} ? await ${loads(`${fileLink(pubFile)}.src`)} : 'no link', privNamed: document.body.innerHTML.includes(${JSON.stringify(privFile)}) }))()`);
    check('this page\'s session refused: the page stays, locked, with a Sign in again banner; the public feed and its attachment stay readable and downloadable', !st.signIn && st.panes && st.banner && st.action === 'Sign in again' && st.row && st.rows > 0 && !st.welcome && st.pubLoads === true && !st.privNamed, JSON.stringify(st));
    await c.evaluate(`document.querySelector(${JSON.stringify(chan(pc))})?.click(); void 0`);
    await waitFor(c, 'in the private channel, drawn locked', `${q('#message')}.getAttribute('aria-label') === 'Message #r10-secret' && document.getElementById('feed').textContent.includes('History is locked')`, 10000).catch(() => {});
    await settle(c);
    const priv = await c.evaluate(`({ rows: document.querySelectorAll('#feed .post').length, locked: document.getElementById('feed').textContent.includes('History is locked'), text: document.body.textContent.includes(${JSON.stringify('own lock private ' + tag)}) || document.body.innerHTML.includes(${JSON.stringify(privFile)}) })`);
    check('this page\'s session refused: private history stays locked', !priv.rows && priv.locked && !priv.text, JSON.stringify(priv));
    await c.evaluate(`document.getElementById('session-signin')?.click(); void 0`);
    check('a guest can use another invite without a password', await c.evaluate(`${q('#reauth')}.open && ${q('#reauth-field')}.hidden && ${q('#reauth-submit')}.textContent.includes('invite')`));
    await c.evaluate(`${q('#reauth-switch')}.click()`);
    await waitFor(c, 'the sign-in screen', `!document.getElementById('entry').hidden && document.getElementById('panes').hidden && document.getElementById('session-banner')?.hidden !== false`, 10000).catch(() => {});
    const out = await c.evaluate(`({ entry: !document.getElementById('entry').hidden, panes: !document.getElementById('panes').hidden, banner: document.getElementById('session-banner')?.hidden === false, feed: document.getElementById('feed').childElementCount })`);
    check('switching accounts leads to the sign-in screen (a full teardown)', out.entry && !out.panes && !out.banner && !out.feed, JSON.stringify(out));
  }
  // 31. Removed while the live event wait is pending: the sign-in screen
  // with a full teardown (never the lock banner), and the profile's stored
  // history purged. Vera joins for this.
  {
    const { invite } = await hostApi('jamie', 'account', { op: 'create_invite', expires_at: Math.floor(Date.now() / 1000) + 3600, max_uses: 1 });
    const token = randomBytes(32).toString('base64url');
    await h.api(null, 'account', { op: 'join', invite, join_secret: token, display_name: 'Vera' });
    const vera = await h.api(token, 'account', { op: 'whoami' });
    h.members.vera = { key: 'vera', name: 'Vera', token, member_id: vera.member_id };
    memberName.vera = 'Vera';
    await signInAs('vera');
    const tag = Math.random().toString(36).slice(2, 8);
    const seen = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r14-removed-' + tag, body: 'before removal ' + tag, upload_ids: [] })).message;
    await waitFor(c, 'Vera sees the row', `!!${rowFor(seen.message_id)}`, 30000);
    const storedFor = `new Promise((done) => {
      const open = indexedDB.open('noise-offline-v1');
      open.onsuccess = () => {
        const db = open.result, all = db.transaction('messages').objectStore('messages').getAll();
        all.onsuccess = () => { db.close(); done(all.result.filter((m) => String(m.p).split(':')[1] === ${JSON.stringify(String(vera.member_id))}).length); };
        all.onerror = () => { db.close(); done(-1); };
      };
      open.onerror = () => done(-1);
    })`;
    await waitFor(c, 'Vera\'s rows stored', `${storedFor}.then((n) => n > 0)`, 15000).catch(() => {});
    const storedBefore = await c.evaluate(storedFor);
    await c.evaluate(`(() => {
      window.bannerShown = false;
      const banner = document.getElementById('session-banner');
      if (banner) new MutationObserver(() => { if (!banner.hidden) window.bannerShown = true; }).observe(banner, { attributes: true, attributeFilter: ['hidden'] });
      window.waitsOut = 0;
      const real = window.fetch;
      window.fetch = function (url, init) {
        let cmd;
        try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
        const reply = real(url, init);
        if (cmd?.op === 'wait') {
          window.waitsOut++;
          reply.finally(() => window.waitsOut--).catch(() => {});
        }
        return reply;
      };
    })()`);
    // A wait sent from here on (the one pending now returns within 10 s).
    await waitFor(c, 'a live event wait pending', 'window.waitsOut > 0', 20000);
    await wait(300);
    await hostApi('jamie', 'account', { op: 'kick_member', member_id: vera.member_id });
    await waitFor(c, 'the sign-in screen', `!document.getElementById('entry').hidden && document.getElementById('panes').hidden`, 20000).catch(() => {});
    // The purge commits apart from the teardown: waited for, not timed.
    await waitFor(c, 'the profile purged', `${storedFor}.then((n) => n === 0)`, 15000).catch(() => {});
    const out = await c.evaluate(`(async () => ({ entry: !document.getElementById('entry').hidden, panes: !document.getElementById('panes').hidden,
      banner: document.getElementById('session-banner')?.hidden === false, bannerShown: window.bannerShown,
      status: document.getElementById('login-status').textContent, feed: document.getElementById('feed').childElementCount,
      channels: document.getElementById('channels').childElementCount, session: sessionStorage.getItem('noise.web.session.v1'),
      stored: await ${storedFor} }))()`);
    check('removed while the live event wait was pending: the sign-in screen with a full teardown, never the lock banner; the profile purged', out.entry && !out.panes && !out.banner && !out.bannerShown && !out.feed && !out.channels && !out.session && storedBefore > 0 && out.stored === 0, JSON.stringify({ ...out, storedBefore }));
  }

  // Round 15. A fresh member signs in on this page for each case below
  // (Theo's, Jamie's and Rik's sessions serve the host calls).
  const joinMember = async (key, name) => {
    const { invite } = await hostApi('jamie', 'account', { op: 'create_invite', expires_at: Math.floor(Date.now() / 1000) + 3600, max_uses: 1 });
    const token = randomBytes(32).toString('base64url');
    await h.api(null, 'account', { op: 'join', invite, join_secret: token, display_name: name });
    const who = await h.api(token, 'account', { op: 'whoami' });
    h.members[key] = { key, name, token, member_id: who.member_id };
    memberName[key] = name;
    await signInAs(key);
    return h.members[key];
  };
  const storedOf = (memberId) => `new Promise((done) => {
    const open = indexedDB.open('noise-offline-v1');
    open.onsuccess = () => {
      const db = open.result, all = db.transaction('messages').objectStore('messages').getAll();
      all.onsuccess = () => { db.close(); done(all.result.filter((m) => String(m.p).split(':')[1] === ${JSON.stringify(String(memberId))}).length); };
      all.onerror = () => { db.close(); done(-1); };
    };
    open.onerror = () => done(-1);
  })`;
  const editorIn = (id) => `${rowFor(id)}?.querySelector('.inline-edit-form textarea')`;
  const openEditorOn = async (id) => {
    await c.evaluate(`${rowFor(id)}.focus(); ${toolIn(id, 'More')}.click()`);
    await waitFor(c, 'own message menu', `[...${q('#message-menu')}.querySelectorAll('button')].some((x) => x.textContent === 'Edit message')`);
    await c.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Edit message').click()`);
    await waitFor(c, 'editor', `!!${editorIn(id)}`);
  };
  const typeEdit = (id, text) => c.evaluate(`(() => { const t = ${editorIn(id)}; t.value = ${JSON.stringify(text)}; t.dispatchEvent(new Event('input', { bubbles: true })); })()`);
  const leaveGeneral = async () => {
    await click(c, chan(empty.channel_id));
    await waitFor(c, 'in quiet-room', `${q('#message')}.getAttribute('aria-label') === 'Message #quiet-room'`, 10000);
  };
  const backToGeneral = async () => {
    await click(c, chan(general));
    await waitFor(c, 'back in general', `${q('#message')}.getAttribute('aria-label') === 'Message #general'`, 10000);
  };

  // 32. A queued reply clears only its own reply target: a newer target
  // chosen while the message queues stays. Then dirty inline edits: one
  // kept across a channel switch (opened again with its text on return),
  // one whose message is deleted while it is open and one deleted while
  // away (both kept in a recovery notice with Copy and Dismiss).
  {
    const wren = await joinMember('wren', 'Wren');
    const tag = Math.random().toString(36).slice(2, 8);
    const first = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r15-ra-' + tag, body: 'reply target A ' + tag, upload_ids: [] })).message;
    const second = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r15-rb-' + tag, body: 'reply target B ' + tag, upload_ids: [] })).message;
    await waitFor(c, 'reply targets', `!!${rowFor(first.message_id)} && !!${rowFor(second.message_id)}`, 30000);
    await c.evaluate(`${rowFor(first.message_id)}.focus(); ${toolIn(first.message_id, 'Reply')}.click()`);
    await waitFor(c, 'replying to A', `!${q('#reply-bar')}.hidden && ${q('#reply-bar-text')}.textContent.includes('reply target A')`);
    await type(c, 'reply own ' + tag);
    // Sent, then (in the same task, while it queues) a reply to B chosen.
    await c.evaluate(`(() => { ${q('#compose-form')}.requestSubmit(); ${rowFor(second.message_id)}.focus(); ${toolIn(second.message_id, 'Reply')}.click(); })()`);
    await waitFor(c, 'sent reply', `!!${post('reply own ' + tag)}`, 20000);
    await settle(c);
    const reply = await c.evaluate(`({ bar: !${q('#reply-bar')}.hidden, text: ${q('#reply-bar-text')}.textContent, quoted: ${post('reply own ' + tag)}?.textContent.includes('reply target A') ?? false })`);
    check('a queued reply clears only its own target: the newer reply target (B) stays; the message replies to A', reply.bar && reply.text.includes('reply target B') && reply.quoted, JSON.stringify(reply));
    await c.evaluate(`document.getElementById('reply-cancel')?.click(); void 0`);

    const mine = async (body) => (await hostApi(wren.token, 'history', { op: 'send_message', channel_id: general, client_message_id: 'r15-e-' + body.replace(/\W/g, '') + tag, body: body + ' ' + tag, upload_ids: [] })).message;
    const kept = await mine('keep across');
    const goneOpen = await mine('deleted while open');
    const goneAway = await mine('deleted while away');
    await waitFor(c, 'own rows', `!!${rowFor(kept.message_id)} && !!${rowFor(goneOpen.message_id)} && !!${rowFor(goneAway.message_id)}`, 30000);
    // Kept across a channel switch.
    await openEditorOn(kept.message_id);
    await typeEdit(kept.message_id, 'kept draft ' + tag);
    await leaveGeneral();
    await backToGeneral();
    await waitFor(c, 'the editor back', `${editorIn(kept.message_id)}?.value === ${JSON.stringify('kept draft ' + tag)}`, 10000).catch(() => {});
    const again = await c.evaluate(`({ value: ${editorIn(kept.message_id)}?.value ?? null, dirty: ${rowFor(kept.message_id)}?.querySelector('.inline-edit-form')?.classList.contains('is-dirty') ?? false })`);
    check('a dirty inline edit survives a channel switch: it opens again with its text', again.value === 'kept draft ' + tag && again.dirty, JSON.stringify(again));
    await key(c, 'Escape', {}, editorIn(kept.message_id)).catch(() => {});
    // Deleted elsewhere while open.
    await openEditorOn(goneOpen.message_id);
    await typeEdit(goneOpen.message_id, 'rescued open ' + tag);
    await hostApi(wren.token, 'history', { op: 'delete_message', channel_id: general, message_id: goneOpen.message_id });
    await waitFor(c, 'recovery notice', `!document.getElementById('edit-recovery').hidden && document.getElementById('edit-recovery').textContent.includes(${JSON.stringify('rescued open ' + tag)})`, 20000).catch(() => {});
    const open = await c.evaluate(`({ shown: !document.getElementById('edit-recovery').hidden, text: document.getElementById('edit-recovery').textContent, buttons: [...document.querySelectorAll('#edit-recovery button')].map((b) => b.textContent), row: !!${rowFor(goneOpen.message_id)} })`);
    check('an edit whose message is deleted while open: its text stays in a recovery notice with Copy and Dismiss', open.shown && open.text.includes('rescued open ' + tag) && open.buttons.join() === 'Copy,Dismiss' && !open.row, JSON.stringify(open));
    await c.evaluate(`[...document.querySelectorAll('#edit-recovery button')].find((b) => b.textContent === 'Dismiss')?.click(); void 0`);
    // Deleted elsewhere while away.
    await openEditorOn(goneAway.message_id);
    await typeEdit(goneAway.message_id, 'rescued away ' + tag);
    await leaveGeneral();
    await hostApi(wren.token, 'history', { op: 'delete_message', channel_id: general, message_id: goneAway.message_id });
    await wait(1500);
    await backToGeneral();
    await waitFor(c, 'recovery notice', `!document.getElementById('edit-recovery').hidden && document.getElementById('edit-recovery').textContent.includes(${JSON.stringify('rescued away ' + tag)})`, 20000).catch(() => {});
    const awayOut = await c.evaluate(`({ shown: !document.getElementById('edit-recovery').hidden, text: document.getElementById('edit-recovery').textContent, items: document.querySelectorAll('#edit-recovery .edit-recovery-item').length })`);
    check('an edit set aside whose message is deleted while away: its text is in the recovery notice on return', awayOut.shown && awayOut.text.includes('rescued away ' + tag) && awayOut.items === 1, JSON.stringify(awayOut));
    await c.evaluate(`[...document.querySelectorAll('#edit-recovery button')].find((b) => b.textContent === 'Dismiss')?.click(); void 0`);
    const dismissed = await c.evaluate(`document.getElementById('edit-recovery').hidden`);
    check('Dismiss closes the recovery notice', dismissed, String(dismissed));

    // 33. A delayed check_channel denial, sent before a channel list that
    // includes the channel, does not lock it or purge its history.
    const row = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r15-deny-' + tag, body: 'still mine to read ' + tag, upload_ids: [] })).message;
    await waitFor(c, 'the row', `!!${rowFor(row.message_id)}`, 30000);
    await c.evaluate(`(() => {
      window.checkHeld = 0; window.listsAfter = 0; window.torndown = [];
      window.addEventListener('noise:invalidated', (e) => window.torndown.push(e.detail.channel));
      window.denyHeld = new Promise((r) => { window.releaseDeny = r; });
      window.denyCheck = true;
      const real = window.fetch;
      window.fetch = function (url, init) {
        let cmd;
        try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
        if (window.denyCheck && cmd?.op === 'check_channel' && cmd.channel_id === ${general}) {
          window.denyCheck = false;
          window.checkHeld++;
          return window.denyHeld.then(() => new Response(JSON.stringify({ ok: false, error: 'forbidden' }), { status: 200, headers: { 'Content-Type': 'application/json' } }));
        }
        const reply = real(url, init);
        if (window.checkHeld && cmd?.op === 'list_channels') return reply.then((res) => { const json = res.json.bind(res); res.json = async () => { const d = await json(); if (d?.ok === true && Array.isArray(d.result?.channels)) window.listsAfter++; return d; }; return res; });
        return reply;
      };
      window.dispatchEvent(new Event('noise:refresh'));
    })()`);
    await waitFor(c, 'a check held', 'window.checkHeld === 1', 20000);
    await c.evaluate(`window.dispatchEvent(new Event('noise:refresh')); void 0`);
    await waitFor(c, 'a newer list', 'window.listsAfter > 0', 20000);
    await wait(300);
    await c.evaluate(`window.releaseDeny(); void 0`);
    await wait(1500);
    await settle(c);
    const deny = await c.evaluate(`(async () => ({ row: !!${rowFor(row.message_id)}, locked: document.getElementById('feed').textContent.includes('History is locked'), stored: await ${storedOf(wren.member_id)}, torndown: window.torndown }))()`);
    check('a check_channel denial older than a list including the channel locks and purges nothing (never torn down)', deny.row && !deny.locked && deny.stored > 0 && !deny.torndown.includes(general), JSON.stringify(deny));
  }

  // 34. Reloading a locked tab: the host refuses the saved session at
  // startup (signed out on the host while the page was away). The locked
  // public view comes back from the saved profile: the banner, public
  // history readable, the composer off.
  {
    const xan = await joinMember('xan', 'Xan');
    const tag = Math.random().toString(36).slice(2, 8);
    const pub = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r15-reload-' + tag, body: 'public after reload ' + tag, upload_ids: [] })).message;
    await waitFor(c, 'the public row', `!!${rowFor(pub.message_id)}`, 30000);
    await waitFor(c, 'Xan\'s rows stored', `${storedOf(xan.member_id)}.then((n) => n > 0)`, 15000).catch(() => {});
    const url = await c.evaluate('location.href');
    await c.navigate('about:blank').catch(() => {});
    await hostApi(xan.token, 'account', { op: 'sign_out' });
    await c.navigate(url).catch(() => {});
    await waitFor(c, 'the locked view', `document.readyState === 'complete' && !document.getElementById('panes').hidden && document.getElementById('session-banner')?.hidden === false && !!${rowFor(pub.message_id)}`, 30000).catch(() => {});
    await settle(c);
    const st = await c.evaluate(`({ entry: !document.getElementById('entry').hidden, panes: !document.getElementById('panes').hidden, banner: document.getElementById('session-banner')?.hidden === false, row: !!${rowFor(pub.message_id)}, composer: document.getElementById('message').disabled, channels: document.querySelectorAll('#channels button[data-id]').length })`);
    check('a locked tab reloaded: the locked public view comes back (banner, public history, composer off)', !st.entry && st.panes && st.banner && st.row && st.composer && st.channels > 0, JSON.stringify(st));
    await c.evaluate(`document.getElementById('session-signin')?.click(); void 0`);
    await c.evaluate(`${q('#reauth-switch')}.click()`);
    await waitFor(c, 'the sign-in screen', `!document.getElementById('entry').hidden`, 10000);

    // 35. A removal found at startup (removed while the page was away): the
    // saved profile is purged like a removal seen while running, and the
    // sign-in screen says why.
    const yara = await joinMember('yara', 'Yara');
    const seen = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r15-startrm-' + tag, body: 'before startup removal ' + tag, upload_ids: [] })).message;
    await waitFor(c, 'Yara sees the row', `!!${rowFor(seen.message_id)}`, 30000);
    await waitFor(c, 'Yara\'s rows stored', `${storedOf(yara.member_id)}.then((n) => n > 0)`, 15000).catch(() => {});
    const storedBefore = await c.evaluate(storedOf(yara.member_id));
    const url2 = await c.evaluate('location.href');
    await c.navigate('about:blank').catch(() => {});
    await hostApi('jamie', 'account', { op: 'kick_member', member_id: yara.member_id });
    await c.navigate(url2).catch(() => {});
    await waitFor(c, 'the sign-in screen', `document.readyState === 'complete' && !document.getElementById('entry').hidden && document.getElementById('login-status').textContent.length > 0`, 30000).catch(() => {});
    await waitFor(c, 'the profile purged', `${storedOf(yara.member_id)}.then((n) => n === 0)`, 15000).catch(() => {});
    const out = await c.evaluate(`(async () => ({ entry: !document.getElementById('entry').hidden, status: document.getElementById('login-status').textContent, stored: await ${storedOf(yara.member_id)} }))()`);
    check('a removal found at startup purges the saved profile; the sign-in screen says why', out.entry && out.status === 'You are no longer a member of this server.' && storedBefore > 0 && out.stored === 0, JSON.stringify({ ...out, storedBefore }));
  }

  // Cases 36 to 38 watch a page's requests from the start of each document
  // (installed before the client sends anything). Everything is released
  // by the test after a positive signal, never by a timeout: a wait that
  // times out fails its case (subcase), and the next case starts in a new
  // document.
  //   netLog: ops sent after the simulated refusal; allLog: every op, with
  //     whether a sibling tab's lock had been heard (siblingLocked).
  //   failNext = op: that op answered "unauthenticated" (the refusal): the
  //     first answer of that op the app gets from then on, whether its
  //     request goes out next or was already out (its answer on the way or
  //     held). A refresh asked for while the app waits on a list (an access
  //     check whose answer is held) sends no new one: that list is refused.
  //   The first whoami after the refusal is the classification probe, held
  //     until releaseProbe(); with fakeProbe it answers "still a member";
  //     a real one asked again while the host answers server_busy.
  //   holdCompeting: every other reply held as it arrives (the live event
  //     wait included) until releaseCompeting().
  //   busyNext = op (after busySkip of them): answered server_busy, held
  //     until releaseBusy(); busyDelivered once the app has it.
  //   holdNext = op: its real reply held until releaseHeld(); heldDelivered
  //     once the app has it.
  //   gateRefused: requests the store's gate refused (noise:gate-refused);
  //   sendDone: finished composer submits (noise:send-done).
  const netHook = `(() => {
    const real = window.fetch;
    const reply = (body) => new Response(JSON.stringify(body), { status: 200, headers: { 'Content-Type': 'application/json' } });
    Object.assign(window, { netLog: [], allLog: [], held: [], probes: 0, gateRefused: [], sendDone: [], busySkip: 0 });
    window.probeGate = new Promise((r) => { window.releaseProbe = r; });
    window.releaseCompeting = () => { window.holdCompeting = false; for (const e of window.held.splice(0)) e.go(); };
    const refusal = () => reply({ ok: false, error: 'unauthenticated' });
    // The probe's real answer is the host's decision: a server_busy answer
    // (the host refused before doing anything, under load) is asked again
    // here, so the app's one probe carries member_removed or a member.
    const decided = (url, init) => real(url, init).then((r) => r.clone().json().then(
      (d) => (d.ok === false && d.error === 'server_busy' ? new Promise((t) => setTimeout(t, 100)).then(() => decided(url, init)) : r),
      () => r));
    const refuseNow = (op) => {
      if (!op || window.failNext !== op) return false;
      window.failNext = null;
      window.refused = true;
      return true;
    };
    // A held answer of the refused op is refused at once.
    window.refuseHeld = () => {
      const i = window.held.findIndex((e) => e.op === window.failNext);
      if (i >= 0 && refuseNow(window.held[i].op)) window.held.splice(i, 1)[0].refuse();
    };
    window.addEventListener('noise:gate-refused', (e) => window.gateRefused.push(e.detail.op));
    window.addEventListener('noise:send-done', (e) => window.sendDone.push(e.detail));
    new BroadcastChannel('noise-offline-v1').onmessage = (e) => { if (e.data?.locked) window.siblingLocked = true; };
    window.fetch = function (url, init) {
      let cmd;
      try { cmd = JSON.parse(init?.body || '{}').request?.command; } catch {}
      const op = cmd?.op;
      window.allLog.push({ op, afterSiblingLock: !!window.siblingLocked });
      if (window.refused) window.netLog.push(op);
      if (refuseNow(op)) return Promise.resolve(refusal());
      if (window.refused && op === 'whoami' && ++window.probes === 1) {
        const answer = window.fakeProbe ? Promise.resolve(reply({ ok: true, result: window.lastWho })) : decided(url, init);
        answer.then((r) => r.clone().json()).then((d) => { window.probeAnswer = d.ok ? 'ok' : d.error; }, () => {});
        return answer.then((r) => window.probeGate.then(() => r));
      }
      if (op && window.busyNext === op && !(window.busySkip-- > 0)) {
        window.busyNext = null;
        window.busyHeld = op;
        return new Promise((go) => { window.releaseBusy = () => go(reply({ ok: false, error: 'server_busy' })); }).then((r) => { window.busyDelivered = true; return r; });
      }
      let sent = real(url, init);
      if (op === 'whoami' && !window.refused) sent.then((r) => r.clone().json()).then((d) => { if (d.ok) window.lastWho = d.result; }, () => {});
      if (op && window.holdNext === op) {
        window.holdNext = null;
        window.heldOp = op;
        const gate = new Promise((r) => { window.releaseHeld = r; });
        sent = sent.then((r) => gate.then(() => { window.heldDelivered = true; return r; }));
      }
      return sent.then((r) => {
        if (refuseNow(op)) return refusal();
        return window.holdCompeting ? new Promise((go) => window.held.push({ op, go: () => go(r), refuse: () => go(refusal()) })) : r;
      });
    };
  })();`;
  const { identifier: hookId } = await c.send('Page.addScriptToEvaluateOnNewDocument', { source: netHook });
  // A case that stops (a wait timed out) fails, with what the page shows.
  const subcase = async (label, run, state = null) => {
    try {
      await run();
    } catch (e) {
      const at = state ? await state().catch((err) => 'state unavailable: ' + err.message) : null;
      check(label + ' (stopped)', false, e.message + (at ? ' ' + JSON.stringify(at) : ''));
    }
  };
  const bannerWatch = `(() => {
    window.bannerShown = false;
    const banner = document.getElementById('session-banner');
    new MutationObserver(() => { if (!banner.hidden) window.bannerShown = true; }).observe(banner, { attributes: true, attributeFilter: ['hidden'] });
  })()`;
  const refuse = (op = 'list_channels') => c.evaluate(`window.failNext = ${JSON.stringify(op)}; window.refuseHeld(); window.dispatchEvent(new Event('noise:refresh')); void 0`);
  const lockBanner = () => waitFor(c, 'the lock banner', `document.getElementById('session-banner')?.hidden === false`, 15000);
  const outboxOf = (memberId) => storedOf(memberId).replace("transaction('messages').objectStore('messages')", "transaction('outbox').objectStore('outbox')");
  const sendOps = `window.netLog.filter((op) => ['send_message', 'start_upload', 'upload_chunk'].includes(op))`;
  const holdWrite = `new Promise((ready) => {
    const open = indexedDB.open('noise-offline-v1');
    open.onsuccess = () => {
      const db = open.result, tx = db.transaction('profiles', 'readwrite'), st = tx.objectStore('profiles');
      window.writeHeld = true;
      const spin = () => { if (window.writeHeld) st.count().onsuccess = spin; };
      spin();
      tx.oncomplete = () => { window.writeDone = true; db.close(); };
      ready();
    };
  })`;
  // A file the host refuses (a control character in its name), sent with a
  // caption: the row offers Send text only.
  const failedFileRow = async (caption) => {
    await waitFor(c, 'attach enabled', `!${q('#attach')}.disabled`, 15000);
    await c.evaluate(`(() => {
      const input = ${q('#attach-files')};
      const dt = new DataTransfer();
      dt.items.add(new File(['abc'], 'bad\\u0001name.txt', { type: 'text/plain' }));
      input.files = dt.files;
      input.dispatchEvent(new Event('change'));
    })()`);
    await waitFor(c, 'file attached', `${q('#draft-files')}.textContent.includes('name.txt')`);
    await type(c, caption);
    // A click on a disabled Send does nothing: enabled first (the composer
    // follows the session's checks after a sign-in).
    await waitFor(c, 'Send enabled', `!${q('#send')}.disabled`, 15000);
    await c.evaluate(`window.sendDone = []; document.getElementById('send').click(); void 0`);
    await waitFor(c, 'the refused upload', `!!${post(caption)}?.querySelector('.sst.is-err') && [...${post(caption)}.querySelectorAll('.sst-act')].some((x) => x.textContent === 'Send text only') && window.sendDone.length > 0`, 30000);
    await settle(c);
  };
  const retryWithoutFile = (caption) => `[...${post(caption)}.querySelectorAll('.sst-act')].find((x) => x.textContent === 'Send text only').click(); ${q('#unsent-apply')}.click()`;
  // Runs `act` (arming a hold, then the action that takes the store's
  // serial queue) in one task once the queue is idle, so the next serial
  // operation, and the requests the hold names, are the action's own.
  const whenIdle = (label, act, { send = false } = {}) => until(label, () => c.evaluate(`(async () => {
    const s = await navigator.locks.query();
    if (s.held.some((l) => l.name === 'noise-offline-v1') || s.pending.some((l) => l.name === 'noise-offline-v1')) return false;
    // A click on a disabled Send does nothing.
    if (${send} && document.getElementById('send').disabled) return false;
    ${act};
    return true;
  })()`), 20000);

  // 36. Removed while storage is busy, the first refusal ambiguous (a
  // simulated "unauthenticated"). Every competing reply (a removal said
  // directly included) stays held until the outcome has been checked, so
  // only the whoami probe's answer can decide it. Control first: the member
  // is removed on the host but the probe answers "still a member": the page
  // locks with the banner and does not go to the sign-in screen. Then the
  // real probe: during classification the page is gated, Send and the
  // composer off with the draft kept, and Send, Enter or a submit send
  // nothing; once the probe answers member_removed, the sign-in screen,
  // never the banner, exactly one probe, without waiting for storage (a
  // write held open); the purge commits once storage is free, with nothing
  // queued.
  await subcase('case 36 control', async () => {
    const ctl = await joinMember('zedc', 'Zed C');
    const tagC = Math.random().toString(36).slice(2, 8);
    const seenC = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r17-ctl-' + tagC, body: 'control row ' + tagC, upload_ids: [] })).message;
    await waitFor(c, 'the control row', `!!${rowFor(seenC.message_id)} && !!window.lastWho`, 30000);
    await c.evaluate(bannerWatch);
    await c.evaluate('window.holdCompeting = true; window.fakeProbe = true; void 0');
    await hostApi('jamie', 'account', { op: 'kick_member', member_id: ctl.member_id });
    await refuse();
    await waitFor(c, 'the probe out', 'window.probes === 1', 15000);
    await c.evaluate('window.releaseProbe(); void 0');
    await lockBanner();
    await settle(c);
    const control = await c.evaluate(`({ entry: !document.getElementById('entry').hidden, panes: !document.getElementById('panes').hidden, banner: document.getElementById('session-banner')?.hidden === false, probes: window.probes, holding: window.holdCompeting === true })`);
    check('control: the probe answers "still a member" (the member removed on the host, every other reply held): the page locks with the banner, no sign-in screen', !control.entry && control.panes && control.banner && control.probes === 1 && control.holding, JSON.stringify(control));
    await c.evaluate('window.releaseCompeting(); void 0');
  });
  {
    let zed, storedBefore;
    const draft = 'draft kept ' + Math.random().toString(36).slice(2, 8);
    await subcase('case 36 removal', async () => {
      zed = await joinMember('zed', 'Zed');
      const tag = Math.random().toString(36).slice(2, 8);
      const seen = (await hostApi('theo', 'history', { op: 'send_message', channel_id: general, client_message_id: 'r15-busyrm-' + tag, body: 'before busy removal ' + tag, upload_ids: [] })).message;
      await waitFor(c, 'Zed sees the row', `!!${rowFor(seen.message_id)}`, 30000);
      await waitFor(c, 'Zed\'s rows stored', `${storedOf(zed.member_id)}.then((n) => n > 0)`, 15000);
      storedBefore = await c.evaluate(storedOf(zed.member_id));
      await type(c, draft);
      await c.evaluate(bannerWatch);
      await c.evaluate(holdWrite);
      await c.evaluate('window.holdCompeting = true; void 0');
      await hostApi('jamie', 'account', { op: 'kick_member', member_id: zed.member_id });
      await refuse();
      await waitFor(c, 'the probe out', 'window.probes === 1', 15000);
      await waitFor(c, 'the page gated', `document.getElementById('message').disabled`, 10000);
      const gated = await c.evaluate(`({ composer: document.getElementById('message').disabled, send: document.getElementById('send').disabled, draft: document.getElementById('message').value, banner: !document.getElementById('session-banner').hidden, entry: !document.getElementById('entry').hidden })`);
      await c.evaluate(`(() => {
        window.sendDone = [];
        document.getElementById('send').click();
        document.getElementById('message').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
        document.getElementById('compose-form').requestSubmit();
      })()`);
      // The submit has run to its end (it refused at once).
      await waitFor(c, 'the submit finished', 'window.sendDone.length > 0', 10000);
      const tried = await c.evaluate(`({ probes: window.probes, draft: document.getElementById('message').value, sent: ${sendOps}, whoamis: window.netLog.filter((op) => op === 'whoami').length, queued: window.sendDone.some((d) => d.queued) })`);
      check('while the refusal is classified: Send and the composer are off, the draft kept, no banner; Send, Enter and submit queue and send nothing (no second whoami)', gated.composer && gated.send && gated.draft === draft && !gated.banner && !gated.entry && tried.probes === 1 && tried.whoamis === 1 && tried.draft === draft && !tried.sent.length && !tried.queued, JSON.stringify({ gated, tried }));
      // Only the probe is released; every competing reply stays held.
      await c.evaluate('window.releaseProbe(); void 0');
      await waitFor(c, 'the sign-in screen', `!document.getElementById('entry').hidden`, 15000);
      const during = await c.evaluate(`({ entry: !document.getElementById('entry').hidden, panes: !document.getElementById('panes').hidden, feed: document.getElementById('feed').childElementCount,
        status: document.getElementById('login-status').textContent, bannerShown: window.bannerShown, held: window.writeHeld === true && !window.writeDone, probes: window.probes, holding: window.holdCompeting === true })`);
      check('removed, the first refusal ambiguous, storage busy, competing replies held: the probe\'s member_removed alone leads to the sign-in screen (exactly one probe; never the lock banner), the feed cleared while the purge waits', during.entry && !during.panes && !during.feed && during.status === 'You are no longer a member of this server.' && !during.bannerShown && during.held && during.probes === 1 && during.holding, JSON.stringify(during));
      await c.evaluate('window.releaseCompeting(); window.writeHeld = false; void 0');
      await waitFor(c, 'the purge committed', `window.writeDone === true && ${storedOf(zed.member_id)}.then((n) => n === 0)`, 15000);
      const after = await c.evaluate(`(async () => ({ stored: await ${storedOf(zed.member_id)}, outbox: await ${outboxOf(zed.member_id)}, probes: window.probes }))()`);
      check('the removal purge commits once storage is free; nothing was queued during the classification', storedBefore > 0 && after.stored === 0 && after.outbox === 0 && after.probes === 1, JSON.stringify({ storedBefore, ...after }));
    }, () => c.evaluate(`({ probes: window.probes, netLog: window.netLog, entry: !document.getElementById('entry').hidden, banner: !document.getElementById('session-banner').hidden, bannerShown: window.bannerShown, status: document.getElementById('login-status').textContent, probeAnswer: window.probeAnswer ?? null })`));
  }

  // 37. Operations already under way when a refusal comes stop at the
  // in-memory lock. A fresh member each (a real session, so the probe
  // answers "still a member": a lock).
  // (a) A verification's whoami answered server_busy, the answer held until
  // the lock: its retry is refused by the gate; only the probe went out.
  await subcase('in flight (a)', async () => {
    await joinMember('inflighta', 'In Flight A');
    await c.evaluate('window.releaseProbe(); window.busyNext = \'whoami\'; window.dispatchEvent(new Event(\'noise:refresh\')); void 0');
    await waitFor(c, 'a verification\'s whoami answered busy, held', 'window.busyHeld === \'whoami\'', 20000);
    await refuse();
    await lockBanner();
    await c.evaluate('window.releaseBusy(); void 0');
    await waitFor(c, 'the busy answer delivered', 'window.busyDelivered === true', 10000);
    await waitFor(c, 'the retry refused by the gate', 'window.gateRefused.includes(\'whoami\')', 15000);
    const a = await c.evaluate(`({ whoamis: window.netLog.filter((op) => op === 'whoami').length, refused: window.gateRefused })`);
    check('in flight (a): a verification retried after server_busy is refused by the gate; no whoami after the lock but the probe', a.whoamis === 1, JSON.stringify(a));
  }, () => c.evaluate(`({ netLog: window.netLog, refused: window.gateRefused })`));
  // (b) A send whose outbox insert has been made in its transaction and is
  // held at its success callback (the transaction kept open) until the
  // lock: the transaction aborts, no row, the send is not taken, and the
  // draft stays in the composer.
  let inflightB;
  await subcase('in flight (b)', async () => {
    inflightB = await joinMember('inflightb', 'In Flight B');
    const draftB = 'held insert ' + Math.random().toString(36).slice(2, 8);
    await c.evaluate(`(() => {
      window.releaseProbe();
      const realAdd = IDBObjectStore.prototype.add;
      IDBObjectStore.prototype.add = function (...args) {
        const req = realAdd.apply(this, args);
        if (!window.holdInsert || this.name !== 'outbox') return req;
        window.holdInsert = false;
        const st = this;
        let handler = null, released = false;
        window.releaseInsert = () => { released = true; };
        Object.defineProperty(req, 'onsuccess', { configurable: true, get: () => handler, set: (fn) => { handler = fn; } });
        // The transaction stays open (a request always pending); the
        // insert's success is delivered inside it once released.
        const spin = () => { if (released) handler?.call(req); else st.count().onsuccess = spin; };
        req.addEventListener('success', () => { window.insertHeld = true; spin(); });
        return req;
      };
    })()`);
    await type(c, draftB);
    await whenIdle('the outbox insert started on an idle store', `window.sendDone = []; window.holdInsert = true; document.getElementById('send').click()`, { send: true });
    await waitFor(c, 'the insert made and held', 'window.insertHeld === true', 15000);
    await refuse();
    await lockBanner();
    await c.evaluate('window.releaseInsert(); void 0');
    await waitFor(c, 'the send finished', 'window.sendDone.length > 0', 15000);
    const b = await c.evaluate(`(async () => ({ outbox: await ${outboxOf(inflightB.member_id)}, queued: window.sendDone[0].queued, draft: document.getElementById('message').value, sent: ${sendOps} }))()`);
    check('in flight (b): an outbox insert made before the lock and held in its transaction aborts: no row, not queued, the draft kept in the composer', b.outbox === 0 && !b.queued && b.draft === draftB && !b.sent.length, JSON.stringify(b));
  }, () => c.evaluate(`(async () => ({ outbox: await ${outboxOf(inflightB?.member_id ?? 0)}, draft: document.getElementById('message').value, sendDone: window.sendDone, netLog: window.netLog }))()`));
  // (c) A delivery waiting for its receipt until the lock: once the receipt
  // has reached the page, its next request (the upload) is refused by the
  // gate and the send ends; no upload and no send_message.
  await subcase('in flight (c)', async () => {
    await joinMember('inflightc', 'In Flight C');
    const tagD = Math.random().toString(36).slice(2, 8);
    await c.evaluate('window.releaseProbe(); void 0');
    await waitFor(c, 'attach enabled', `!${q('#attach')}.disabled`, 15000);
    await c.evaluate(`(() => {
      const input = ${q('#attach-files')};
      const dt = new DataTransfer();
      dt.items.add(new File(['in flight'], 'inflight-${tagD}.txt', { type: 'text/plain' }));
      input.files = dt.files;
      input.dispatchEvent(new Event('change'));
    })()`);
    await waitFor(c, 'file attached', `${q('#draft-files')}.textContent.includes('inflight-${tagD}.txt')`);
    await type(c, 'delivery held ' + tagD);
    await whenIdle('the send started on an idle store', `window.sendDone = []; window.holdNext = 'get_receipt'; document.getElementById('send').click()`, { send: true });
    await waitFor(c, 'the delivery\'s receipt held', 'window.heldOp === \'get_receipt\'', 20000);
    await refuse();
    await lockBanner();
    await c.evaluate('window.releaseHeld(); void 0');
    await waitFor(c, 'the receipt delivered', 'window.heldDelivered === true', 10000);
    await waitFor(c, 'the upload refused by the gate', 'window.gateRefused.includes(\'start_upload\')', 15000);
    await waitFor(c, 'the send finished', 'window.sendDone.length > 0', 15000);
    const d = await c.evaluate(`({ sent: ${sendOps}, refused: window.gateRefused })`);
    check('in flight (c): a delivery waiting for its receipt is refused by the gate at its upload; no upload and no send_message after the lock', !d.sent.length, JSON.stringify(d));
  }, () => c.evaluate(`({ netLog: window.netLog, refused: window.gateRefused, sendDone: window.sendDone })`));
  // (d) Send text only, its channel check answered after the lock: its
  // receipt check is refused by the gate (no get_receipt).
  await subcase('retry without file (first call)', async () => {
    await joinMember('rwfa', 'Retry A');
    const caption = 'retry first ' + Math.random().toString(36).slice(2, 8);
    await c.evaluate('window.releaseProbe(); void 0');
    await failedFileRow(caption);
    await whenIdle('the retry started on an idle store', `window.holdNext = 'check_channel'; ${retryWithoutFile(caption)}`);
    await waitFor(c, 'the retry\'s channel check held', 'window.heldOp === \'check_channel\'', 15000);
    await refuse();
    await lockBanner();
    await c.evaluate('window.releaseHeld(); void 0');
    await waitFor(c, 'the check delivered', 'window.heldDelivered === true', 10000);
    await waitFor(c, 'the receipt check refused by the gate', 'window.gateRefused.includes(\'get_receipt\')', 15000);
    const r = await c.evaluate(`({ receipts: window.netLog.filter((op) => op === 'get_receipt').length, sent: ${sendOps} })`);
    check('retry without file: its receipt check after a channel check answered during the lock is refused by the gate (no get_receipt, no send)', r.receipts === 0 && !r.sent.length, JSON.stringify(r));
  }, () => c.evaluate(`({ netLog: window.netLog, refused: window.gateRefused })`));
  // (e) Send text only, its receipt check answered server_busy, the
  // answer held until the lock: the retry of get_receipt is refused.
  await subcase('retry without file (busy retry)', async () => {
    await joinMember('rwfb', 'Retry B');
    const caption = 'retry busy ' + Math.random().toString(36).slice(2, 8);
    await c.evaluate('window.releaseProbe(); void 0');
    await failedFileRow(caption);
    await whenIdle('the retry started on an idle store', `window.busyNext = 'get_receipt'; ${retryWithoutFile(caption)}`);
    await waitFor(c, 'the retry\'s receipt answered busy, held', 'window.busyHeld === \'get_receipt\'', 15000);
    await refuse();
    await lockBanner();
    await c.evaluate('window.releaseBusy(); void 0');
    await waitFor(c, 'the busy answer delivered', 'window.busyDelivered === true', 10000);
    await waitFor(c, 'the receipt retry refused by the gate', 'window.gateRefused.includes(\'get_receipt\')', 15000);
    const r = await c.evaluate(`({ receipts: window.netLog.filter((op) => op === 'get_receipt').length, sent: ${sendOps} })`);
    check('retry without file: a receipt check retried after server_busy is refused by the gate (no get_receipt after the lock, no send)', r.receipts === 0 && !r.sent.length, JSON.stringify(r));
  }, () => c.evaluate(`({ netLog: window.netLog, refused: window.gateRefused })`));

  // 38. A tab still connecting (its startup whoami's answer held) hears a
  // sibling tab of the profile lock: that answer, from before the lock, does
  // not open the profile (rc.3: one whoami at start, open()'s; the session
  // the lock revoked is not activated), nothing more is asked (no whoami
  // after the lock), and it stops at the sign-in screen.
  await subcase('connecting tab', async () => {
    const sib = await joinMember('sibling', 'Sibling');
    await c.evaluate('window.releaseProbe(); void 0');
    const { targetId } = await c.send('Target.createTarget', { url: 'about:blank', background: true }, { sessionId: null });
    const { sessionId } = await c.send('Target.attachToTarget', { targetId, flatten: true }, { sessionId: null });
    const inTab = async (expression) => {
      const r = await c.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, { sessionId });
      if (r.exceptionDetails) throw Error('[tab] ' + (r.exceptionDetails.exception?.description || r.exceptionDetails.text));
      return r.result?.value;
    };
    try {
      await c.send('Page.enable', {}, { sessionId, timeoutMs: 90000 });
      // In the client document: open()'s whoami, its answer held.
      await c.send('Page.addScriptToEvaluateOnNewDocument', { source: netHook + `if (location.pathname.startsWith('/client')) window.holdNext = 'whoami';` }, { sessionId });
      await c.send('Page.navigate', { url: h.signInUrl('sibling') }, { sessionId });
      await until('the connecting tab\'s whoami answer held', () => inTab(`location.pathname.startsWith('/client') && window.heldOp === 'whoami'`), 30000);
      await refuse();
      await lockBanner();
      await until('the sibling lock heard in the connecting tab', () => inTab('window.siblingLocked === true'), 10000);
      await inTab('window.releaseHeld(); void 0');
      await until('the held answer delivered', () => inTab('window.heldDelivered === true'), 10000);
      // Stopped: the connect has ended (the sign-in button enabled again),
      // on the sign-in screen with its reason.
      await until('the connecting tab stopped', () => inTab(`!document.getElementById('entry').hidden && !document.getElementById('submit-login').disabled && !!document.getElementById('login-status').textContent`), 15000);
      const t = await inTab(`({ whoamisAfterLock: window.allLog.filter((e) => e.op === 'whoami' && e.afterSiblingLock).length, afterLock: window.allLog.filter((e) => e.afterSiblingLock).map((e) => e.op), refused: window.gateRefused, status: document.getElementById('login-status').textContent, panes: !document.getElementById('panes').hidden })`);
      check('a connecting tab whose startup whoami answer was held while a sibling tab locked the profile: no request after the lock; it stops at the sign-in screen', t.whoamisAfterLock === 0 && !t.afterLock.length && !t.panes && t.status === 'Sign in again to read your channels on this device.', JSON.stringify(t));
      void sib;
    } catch (e) {
      const at = await inTab(`({ allLog: window.allLog, refused: window.gateRefused, siblingLocked: window.siblingLocked })`).catch(() => null);
      throw Error(e.message + ' ' + JSON.stringify(at));
    } finally {
      await c.send('Target.closeTarget', { targetId }, { sessionId: null }).catch(() => {});
    }
  });
  await c.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: hookId }).catch(() => {});

  assert.ok(leakResults.every((r) => r.ok), 'leak scan:\n' + leakResults.map((r) => r.line).join('\n'));
  assert.deepEqual(b.pageErrors, []);
  console.log('chat: ok');
} catch (e) {
  for (const b of browsers) if (b.pageErrors?.length) console.error('page errors:', b.pageErrors);
  // Where each page was when it failed.
  for (const b of browsers) {
    const state = await b.evaluate(`({ signIn: !document.querySelector('#entry').hidden, voiceTransfer: !document.querySelector('#voice-transfer')?.hidden,
      composer: document.querySelector('#message')?.getAttribute('aria-label'), status: document.querySelector('#channel-description')?.textContent, login: document.querySelector('#login-status')?.textContent, url: location.pathname,
      last: [...document.querySelectorAll('#feed .post')].slice(-3).map((p) => p.textContent.slice(0, 60)) })`).catch((err) => err.message);
    console.error('[' + b.label + ']', JSON.stringify(state), b.consoleLogs.slice(-5));
  }
  throw e;
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  await h.close();
}
