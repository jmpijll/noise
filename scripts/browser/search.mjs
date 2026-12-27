// Message search (UX work package 5), headless, on the dev-ui harness:
// Ctrl F opens it; from:, has: and the other filters typed as tokens with
// autocomplete become removable chips (Backspace at the start removes the
// last); results come from the host's index, grouped by channel, with the
// matched words marked. Up and Down show each result in the feed in context
// (its channel opens, the row is centred and marked, the card says In view,
// the bar says which result), and nothing is read meanwhile, also in an
// unread channel. Esc closes search and puts back the channel and scroll
// position, keeping the query; Enter closes it and stays at the result. A
// private channel's results leave an open search as soon as access goes; a
// spoiler's words are never found nor shown. Offline and locked, search
// says it needs the host and shows nothing; a lock and a removal take the
// results with them. At phone width the results are a sheet that steps
// aside while a result is shown. Review round 1: an edit hiding words
// leaves no trace in an open result; Load more whenever there is more; In
// view only while the row is drawn; a result this device no longer keeps
// opens in a window from the host (context op) that is never stored and
// goes with Esc, Jump to present, a lock or the access; on the phone four
// filters keep the field in view with 44 px controls, and a revoked or
// reconnected result brings the sheet back. Review round 2 (host replies
// held or answered through CDP Fetch for the races): a forbidden context
// reply tears the channel down; a lightbox from a private window row closes
// with the access; window rows and results this device does not keep follow
// host edits, deletes and expiry; a late context reply is not installed
// over a change, nor over a result picked later; Esc leaves a window before
// reading; one search on its way at a time; an eviction is not a change;
// offline clears the results. Review round 3: a window row's reply quote
// follows a concealing edit under an open editor; a late context reply
// brings back nothing expired; a changed query waits for the search on its
// way; reactions reach window rows; leaving a window keeps an open edit as
// a draft; spoiler reveal and Seen in Server for window rows. Review round
// 4: an editor follows its message across row keys (a snapshot); a late
// refresh keeps the result selected now; Esc does not wait for a context
// reply.
// Review round 5: a row being edited is re-keyed in place (an IME
// composition and a backward selection survive a snapshot); Enter waits for
// a result on its way and closes at it, Esc cancels that wait; a dropped
// result's context request leaves nothing registered.
// Review round 6: Enter on a result whose context request fails leaves
// search open, saying so; a row being edited keeps an open menu's or
// picker's trigger through a quote edit, and Esc goes back to it.
// Review round 7: Enter on a result that failed to load asks again; row
// actions act on the message as it is when used; one owner for every
// anchored surface's opener (aria-expanded, focus back, never the body); an
// open member card follows a rename.
// Review round 8: a message deleted with its menu or picker open hands
// focus to the next row; a row whose message has gone opens nothing; a
// member card that grows is placed again; every anchored surface opened with
// Enter (aria-expanded, focus inside, Tab contained, Esc back); the fallback
// order (More, ⋯) when the opener has gone.
// Review round 10: phone Search by real keys (focus follows the result into
// context, the sheet is modal for Tab); Tab out of a picker past the page's
// end closes it; an open menu follows its row across a sidebar redraw;
// handoffs (More → Notification settings, Edit profile, Invite people);
// In view follows the hit on screen; cards as in the mockup (prose, "code
// block · 3 lines"); at 820 px the field stays under the results heading.
// Review round 11: a clock rollback and a cache trim leave no hole, and a
// hole left anyway opens in context; search and the drawers (one inert
// manager); the bar redrawn for a new layout, focus kept, Esc to a control
// that is shown; a redraw keeps focus on every search control; Tab out of a
// notification menu after a sidebar redraw; More › Add reaction as a
// handoff and the menu item audit; In view for a tall result; card
// metadata from the host's summary. Review round 12: Enter and Space on
// Load more; one active surface (Ctrl F closes every popover and picker at
// 390, an elementFromPoint sweep of the sheet); Ctrl F reaches a search
// under the channel drawer; a resize into the phone's sheet (the field, or
// the result kept in context); a context reply newer than the cache (syncs
// dropped); Jump to present in a gap-only context; a day divider at every
// date change in seq order; Tab order across a redraw for the notification
// menu, the server menu and a member card; a handoff's trigger announces
// the kind it controls; In view in the accessibility tree and under the
// sheet.
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/search.mjs [--binary path]
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, click, retryingApi } from './util.mjs';
import { moreLabel } from '../../src/browser/search.mjs';
import * as searchModule from '../../src/browser/search.mjs';

const binaryArg = process.argv.indexOf('--binary');

// Event-driven waits: poll a condition on the page (or the host), never sleep.
const { until, waitFor } = poller(50);
const key = (b, k, opts = {}, target = 'document.activeElement') =>
  b.evaluate(`${target}.dispatchEvent(new KeyboardEvent('keydown', { key: ${JSON.stringify(k)}, bubbles: true, cancelable: true, ...${JSON.stringify(opts)} })); void 0`);
// A key as the keyboard sends it (trusted: a popover's light dismiss hears it).
const press = async (b, k, code = k, vk = 0) => {
  for (const type of ['keyDown', 'keyUp']) await b.send('Input.dispatchKeyEvent', { type, key: k, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
};
const size = (b, width, height, mobile = false) => b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
const INPUT = q('#search-input');
// "Show keyboard shortcuts" (Settings, off by default): the context bar's key
// hints are drawn only while it is on.
const showHints = (b, on) => b.evaluate(`(() => { const c = document.querySelector('#shortcut-hints'); c.checked = ${!!on}; c.dispatchEvent(new Event('change', { bubbles: true })); })()`);
// Ctrl F, as the keyboard sends it (shell.js).
const ctrlF = (b) => key(b, 'f', { ctrlKey: true }, 'document.body');
// Type into the search field: the text replaces what is there, the caret
// goes to the end, and the field hears an input event.
const type = (b, text) => b.evaluate(`(() => { const i = ${INPUT}; i.focus(); i.value = ${JSON.stringify(text)}; i.setSelectionRange(i.value.length, i.value.length); i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
const searchKey = (b, k, opts = {}) => key(b, k, opts, INPUT);
// What the pane shows.
const pane = (b) => b.evaluate(`(() => {
  const p = ${q('#search-pane')};
  return {
    open: document.body.dataset.search === 'open',
    count: p.querySelector('.res-count')?.textContent ?? '',
    note: p.querySelector('.res-note')?.textContent ?? '',
    groups: [...p.querySelectorAll('.rgrp')].map((g) => g.textContent),
    cards: [...p.querySelectorAll('.rcard')].map((c) => ({ channel: Number(c.dataset.channel), seq: Number(c.dataset.seq), text: c.querySelector('.txt').textContent,
      marks: [...c.querySelectorAll('mark')].map((m) => m.textContent), on: c.classList.contains('on'), inView: !!c.querySelector('.inview') })),
    chips: [...p.querySelectorAll('.fchip')].map((c) => (c.classList.contains('add') ? 'add ' : '') + c.textContent.trim()),
    tokens: [...document.querySelectorAll('#search-pane .fchip:not(.add)')].map((t) => t.textContent),
  };
})()`);
const settled = `document.body.dataset.search === 'open' && !${q('#search-pane .res-note')}.textContent.includes('Searching')`;
// A card showing `text` (the query typed last has run: earlier results go).
const cardWith = (text) => `${settled} && [...document.querySelectorAll('#search-pane .rcard')].some((c) => c.textContent.includes(${JSON.stringify(text)}))`;
const cardsIn = (n) => `${settled} && document.querySelectorAll('#search-pane .rcard').length === ${n} && /^${n} result/.test(${q('#search-pane .res-count')}.textContent)`;
const bar = (b) => b.evaluate(`(() => { const x = ${q('#search-ctxbar')}; return x.hidden ? null : x.textContent; })()`);
const jumped = `document.querySelector('#feed .post.is-jumped')`;
const post = (text) => `[...document.querySelectorAll('#feed .post')].find((p) => p.textContent.includes(${JSON.stringify(text)}))`;
const channelIs = (name) => `${q('#message')}.getAttribute('aria-label') === 'Message #${name}'`;

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, binary: binaryArg > 0 ? process.argv[binaryArg + 1] : undefined, log: () => {} });
const browsers = [];
const hostApi = retryingApi(h);
const ch = h.channels;
const readOf = async (who, id) => (await hostApi(who, 'history', { op: 'read_state', channel_ids: [id] })).read[0] ?? null;
let sent = 0;
const say = (who, id, body) => hostApi(who, 'history', { op: 'send_message', channel_id: id, client_message_id: 'search-' + process.pid + '-' + ++sent, body, upload_ids: [] });
async function open(label, who, { width = 1440, height = 900 } = {}) {
  const b = await launchBrowser({ label: 'search-' + label, disableGpu: true });
  browsers.push(b);
  await size(b, width, height);
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: `window.reads = []; addEventListener('noise:read', (e) => reads.push(e.detail));` });
  await b.navigate(h.signInUrl(who));
  await waitFor(b, label + ' signed in', "!document.querySelector('#panes').hidden && !!document.querySelector('#channels button[data-id]') && !document.querySelector('#message').disabled", 30000);
  return b;
}

// Page `b`'s host requests, held or answered here through CDP Fetch for the
// races (`hold(match, stage)`: kept until release(); `forbid(match)`: the
// host's `forbidden`), x.test images answered with a 1x1 GIF, and counters
// on the page: host requests by op (in flight, most at once, sent,
// answered), committed syncs by channel, channels torn down.
const GIF = Buffer.from('R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7', 'base64').toString('base64');
async function intercept(b) {
  const net = { rules: [], held: [] };
  const pass = ({ id, stage }) => (stage === 'response'
    ? b.send('Fetch.continueResponse', { requestId: id }).catch(() => b.send('Fetch.continueRequest', { requestId: id }))
    : b.send('Fetch.continueRequest', { requestId: id })).catch(() => {});
  const onPaused = (event) => {
    let m;
    try { m = JSON.parse(typeof event.data === 'string' ? event.data : Buffer.from(event.data).toString('utf8')); } catch { return; }
    if (m.method !== 'Fetch.requestPaused') return;
    const p = m.params;
    if (p.request.url.startsWith('https://x.test/')) {
      b.send('Fetch.fulfillRequest', { requestId: p.requestId, responseCode: 200, responseHeaders: [{ name: 'Content-Type', value: 'image/gif' }], body: GIF }).catch(() => {});
      return;
    }
    let cmd = null;
    try { cmd = JSON.parse(p.request.postData ?? 'null')?.request?.command ?? null; } catch {}
    const stage = p.responseStatusCode != null || p.responseErrorReason != null ? 'response' : 'request';
    const rule = net.rules.find((r) => r.stage === stage && cmd && r.match(cmd));
    if (!rule) return pass({ id: p.requestId, stage });
    if (rule.once) net.rules.splice(net.rules.indexOf(rule), 1);
    if (rule.action === 'rewrite') {
      // The host's reply as the page gets it, changed by \`rule.fn\` (a newer host's fields).
      (async () => {
        const got = await b.send('Fetch.getResponseBody', { requestId: p.requestId });
        const text = got.base64Encoded ? Buffer.from(got.body, 'base64').toString('utf8') : got.body;
        const out = JSON.stringify(rule.fn(JSON.parse(text)));
        await b.send('Fetch.fulfillRequest', { requestId: p.requestId, responseCode: 200, responseHeaders: [{ name: 'Content-Type', value: 'application/json' }], body: Buffer.from(out).toString('base64') });
      })().catch(() => pass({ id: p.requestId, stage }));
      return;
    }
    if (rule.action === 'drop') {
      // Lost on the wire (the page stays online).
      b.send('Fetch.failRequest', { requestId: p.requestId, errorReason: 'ConnectionReset' }).catch(() => {});
      return;
    }
    if (rule.action === 'forbid') {
      b.send('Fetch.fulfillRequest', { requestId: p.requestId, responseCode: 200, responseHeaders: [{ name: 'Content-Type', value: 'application/json' }],
        body: Buffer.from(JSON.stringify({ ok: false, error: rule.error ?? 'forbidden' })).toString('base64') }).catch(() => {});
      return;
    }
    net.held.push({ id: p.requestId, cmd, stage });
  };
  net.release = async () => { net.rules = []; for (const x of net.held.splice(0)) await pass(x); };
  // The held requests fail as a dropped connection would (the page stays online).
  net.fail = async () => { for (const x of net.held.splice(0)) await b.send('Fetch.failRequest', { requestId: x.id, errorReason: 'ConnectionReset' }).catch(() => {}); };
  net.hold = (match, stage = 'response', once = true) => net.rules.push({ match, stage, once, action: 'hold' });
  net.forbid = (match) => net.rules.push({ match, stage: 'request', once: true, action: 'forbid' });
  // Every reply to a request matching \`match\` changed by \`fn\` (its parsed JSON) before the page reads it.
  net.rewrite = (match, fn) => net.rules.push({ match, stage: 'response', once: false, action: 'rewrite', fn });
  // Every request matching \`match\` refused with \`error\` (a session ended on this device only).
  net.refuse = (match, error) => net.rules.push({ match, stage: 'request', once: false, action: 'forbid', error });
  // Every request matching \`match\` lost on the wire (a connection reset).
  net.drop = (match) => net.rules.push({ match, stage: 'request', once: false, action: 'drop' });
  net.stop = async () => { await net.release(); await b.send('Fetch.disable'); b.ws.removeEventListener('message', onPaused); };
  b.ws.addEventListener('message', onPaused);
  await b.send('Fetch.enable', { patterns: [
    { urlPattern: 'https://x.test/*', requestStage: 'Request' },
    { urlPattern: '*/api/v1/request', requestStage: 'Request' },
    { urlPattern: '*/api/v1/request', requestStage: 'Response' },
  ] });
  await b.evaluate(`(() => {
    window.ops = {};
    const raw = window.fetch;
    window.fetch = async function (url, init) {
      let op = null;
      try { op = JSON.parse(init?.body ?? 'null')?.request?.command?.op ?? null; } catch {}
      const s = op ? (window.ops[op] ??= { now: 0, max: 0, sent: 0, done: 0 }) : null;
      if (s) { s.now++; s.sent++; s.max = Math.max(s.max, s.now); }
      try { return await raw.apply(this, arguments); } finally { if (s) { s.now--; s.done++; } }
    };
    window.syncs = {};
    addEventListener('noise:synced', (e) => { window.syncs[e.detail.channel] = (window.syncs[e.detail.channel] ?? 0) + 1; });
    window.invalidated = [];
    addEventListener('noise:invalidated', (e) => window.invalidated.push(e.detail.channel));
  })()`);
  return net;
}
const opsOf = (b, op) => b.evaluate(`({ ...(window.ops[${JSON.stringify(op)}] ?? { now: 0, max: 0, sent: 0, done: 0 }) })`);
const syncsOf = (b, c) => b.evaluate(`window.syncs[${c}] ?? 0`);
const framesOf = (b) => b.evaluate('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))');
// A row of the window of older messages, by message id.
const windowRow = (id) => `document.querySelector('#feed [data-key="w:m:${id}"]')`;

const results = [];
const check = (name, ok, detail = '') => { results.push([name, ok]); console.log((ok ? 'ok   ' : 'FAIL ') + name + (ok ? '' : ' ' + detail)); };
try {
  // Jules's stutter notes: two in #dev-builds, one more in #general (the
  // seed has his config there), one in a private channel without code; and
  // a spoiler in #general.
  const vault = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'vault', kind: 'text', private: true })).channel_id;
  const { role_id } = await hostApi('jamie', 'account', { op: 'create_role', name: 'Vault' });
  for (const k of ['jamie', 'jules']) await hostApi('jamie', 'account', { op: 'assign_role', role_id, member_id: h.members[k].member_id });
  await hostApi('jamie', 'account', { op: 'set_channel_overrides', channel_id: vault, target_type: 'role', target_id: role_id, allow: ['view_channels'], deny: [] });
  await say('jules', ch.devBuilds, 'frame pacing fix for the stutter landed in 1.4.1\n```\npacing = "vsync"\n```');
  await say('jules', ch.devBuilds, 'repro for the stutter on dual GPU, run this twice:\n```\nnoise --trace capture\n```');
  await say('jules', ch.general, 'the stutter is the browser capture path, native is clean. logs:\n```\ncapture: browser\n```');
  await say('jules', vault, 'vault notes on the stutter, keep these private');
  await say('theo', ch.general, 'spoiler check ||zebrapassword inside|| and zebratail outside');

  const A = await open('A', 'jamie');
  await waitFor(A, '#general drawn', `${channelIs('general')} && document.querySelector('#feed').textContent.includes('zebratail')`);
  // Opening #general read it; from here on nothing may.
  await A.evaluate(`(() => { const f = ${q('#feed')}; f.scrollTop = f.scrollHeight; })()`);
  await until('#general read', async () => (await readOf('jamie', ch.general)).unread === 0);

  // 1. Ctrl F opens search from anywhere, with the query focused.
  await A.evaluate(`${q('#message')}.focus()`);
  await ctrlF(A);
  await waitFor(A, 'search open', `document.body.dataset.search === 'open' && document.activeElement === ${INPUT}`);
  const head = await A.evaluate(`({ inPane: !!document.querySelector('.res-box .search-box.is-active'), button: getComputedStyle(${q('#head-search')}).display, role: ${INPUT}.getAttribute('role'), members: getComputedStyle(${q('#people')}).display })`);
  check('Ctrl F opens search: the field beneath the results heading (a combobox), the results pane where the members were', head.inPane && head.button !== 'none' && head.role === 'combobox' && head.members === 'none', JSON.stringify(head));

  // 2. Tokens with autocomplete become chips.
  await type(A, 'from:Jul');
  await waitFor(A, 'member suggestion', `!${q('#search-suggest')}.hidden && ${q('#search-suggest')}.textContent.includes('Jules')`);
  const suggest = await A.evaluate(`({ expanded: ${INPUT}.getAttribute('aria-expanded'), active: ${INPUT}.getAttribute('aria-activedescendant'), options: [...document.querySelectorAll('#search-suggest [role=option]')].map((o) => o.querySelector('.sg-t').textContent) })`);
  await searchKey(A, 'Enter');
  await waitFor(A, 'from chip', `[...document.querySelectorAll('#search-pane .fchip:not(.add)')].some((t) => t.textContent === 'from: Jules')`);
  await type(A, 'has:code ');
  await waitFor(A, 'has chip', `[...document.querySelectorAll('#search-pane .fchip:not(.add)')].some((t) => t.textContent === 'has: code')`);
  await type(A, 'stutter');
  await waitFor(A, 'four results', `${cardsIn(4)} && [...document.querySelectorAll('#search-pane .rcard')].every((c) => !!c.querySelector('mark'))`);
  // The cards of messages kept here say how long their code is (the mockup's
  // "code block · 3 lines"), once looked up.
  const sst = `[...document.querySelectorAll('#search-pane .rcard .sst')].map((s) => s.textContent)`;
  await waitFor(A, 'kept cards drawn', `${sst}.slice(0, 2).every((t) => t.includes(' · '))`, 5000).catch(() => {});
  let p = await pane(A);
  check('from:Jul suggests Jules (listbox, active option) and Enter makes it a chip; "has:code " becomes a chip as typed',
    suggest.expanded === 'true' && suggest.active === 'search-sg-0' && suggest.options[0] === 'Jules' && p.tokens.join() === 'from: Jules,has: code',
    JSON.stringify({ suggest, tokens: p.tokens }));
  check('chips are removable, dashed chips offer the rest', JSON.stringify(p.chips) === JSON.stringify(['from: Jules', 'has: code', 'add + in:', 'add + during:']), JSON.stringify(p.chips));
  // A card's words are the line of the host's excerpt that holds its first
  // mark (rulings R1, R1b): here prose, never the code; the line below
  // names the code.
  check('results: 4, grouped by channel, newest first, the match marked, with what they have',
    p.groups.join() === 'general,dev-builds' && p.cards.map((c) => c.channel).join() === [ch.general, ch.general, ch.devBuilds, ch.devBuilds].join()
    && p.cards[0].text.includes('browser capture path') && p.cards[1].text.includes('config that fixed') && p.cards[2].text.includes('repro')
    && p.cards.every((c) => c.marks.join() === 'stutter' && !/capture: browser|noise --trace|pacing =/.test(c.text)) && /^4 results in After Hours$/.test(p.count)
    && (await A.evaluate(`(() => { const s = ${sst}; return s[0] === 'code block · 1 line' && s[1] === 'code block · 3 lines' && s.slice(2).every((t) => /^code block( · \\d+ lines?)?$/.test(t)); })()`)),
    JSON.stringify({ ...p, sst: await A.evaluate(sst) }));

  // 3. Up and Down show each result in the feed, in context; nothing reads.
  const marks = { general: await readOf('jamie', ch.general), devBuilds: await readOf('jamie', ch.devBuilds) };
  assert.ok(marks.devBuilds.unread > 0, '#dev-builds starts unread');
  await A.evaluate('window.reads.length = 0; void 0');
  await searchKey(A, 'ArrowDown');
  await waitFor(A, 'result 1 shown', `(${q('#search-ctxbar')}.textContent.includes('Showing result 1 of 4')) && ${jumped}?.textContent.includes('browser capture path')`);
  p = await pane(A);
  const bar1 = await bar(A);
  check('Down shows result 1: the row marked in the feed, the card In view, the bar says so',
    p.cards[0].on && p.cards[0].inView && !p.cards[1].inView && bar1.includes('back to your place in #general') && (await A.evaluate(`${INPUT}.getAttribute('aria-activedescendant')`)) === 'search-r-0',
    JSON.stringify({ p: p.cards.map((c) => [c.on, c.inView]), bar1 }));
  await searchKey(A, 'ArrowDown');
  await waitFor(A, 'result 2 shown', `${q('#search-ctxbar')}.textContent.includes('result 2 of 4') && ${jumped}?.textContent.includes('config that fixed')`);
  await searchKey(A, 'ArrowDown');
  await waitFor(A, 'result 3 in #dev-builds', `${channelIs('dev-builds')} && ${q('#search-ctxbar')}.textContent.includes('result 3 of 4') && ${jumped}?.textContent.includes('repro for the stutter')`);
  const context = await A.evaluate(`(() => { const r = ${jumped}, f = ${q('#feed')}, fr = f.getBoundingClientRect(), rr = r.getBoundingClientRect();
    return { before: !!r.previousElementSibling?.closest('.post, .date-divider, .newline'), inView: rr.top >= fr.top && rr.bottom <= fr.bottom, focus: document.activeElement.id }; })()`);
  check('a result in another channel opens it, the row in view with the messages around it, focus stays in search', context.before && context.inView && context.focus === 'search-input', JSON.stringify(context));
  await searchKey(A, 'ArrowUp');
  await waitFor(A, 'back to result 2', `${channelIs('general')} && ${jumped}?.textContent.includes('config that fixed')`);
  await searchKey(A, 'ArrowDown');
  await waitFor(A, 'result 3 again', `${channelIs('dev-builds')} && ${jumped}?.textContent.includes('repro for the stutter')`);
  const readsWhile = await A.evaluate('window.reads');
  const afterView = await readOf('jamie', ch.devBuilds);
  check('viewing results reads nothing (an unread channel stays unread, its marker where it was)',
    readsWhile.length === 0 && afterView.last_read_seq === marks.devBuilds.last_read_seq && afterView.unread === marks.devBuilds.unread, JSON.stringify({ readsWhile, afterView, before: marks.devBuilds }));

  // 4. Esc: back to #general at the end of the feed; the query stays.
  await searchKey(A, 'Escape');
  await waitFor(A, 'search closed', `document.body.dataset.search !== 'open' && ${channelIs('general')}`);
  // As painted: the feed's resize (the members pane is back) re-pins it
  // before the next frame.
  await A.evaluate('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(r, 0))))');
  const back = await A.evaluate(`(() => { const f = ${q('#feed')}; return { end: f.scrollHeight - f.scrollTop - f.clientHeight, bar: ${q('#search-ctxbar')}.hidden, pane: ${q('#search-pane')}.hidden, button: getComputedStyle(${q('#head-search')}).display, people: getComputedStyle(${q('#people')}).display, jumped: !!${jumped} }; })()`);
  const devAfter = await readOf('jamie', ch.devBuilds);
  check('Esc closes search and restores the channel and scroll position; nothing was read',
    back.end < 4 && back.bar && back.pane && back.button !== 'none' && back.people !== 'none' && !back.jumped && devAfter.unread === marks.devBuilds.unread
    && !(await A.evaluate('window.reads')).some((r) => r.channel_id === ch.devBuilds), JSON.stringify({ back, devAfter }));
  // A scrolled-up place comes back too. The reader scrolls (a wheel: only
  // input lets a held place go, ruling R3).
  await A.evaluate(`(() => { const f = ${q('#feed')}; f.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -120 })); f.scrollTop = Math.max(0, f.scrollHeight - f.clientHeight - 120); f.dispatchEvent(new Event('scroll')); })()`);
  const placeBefore = await A.evaluate(`${q('#feed')}.scrollTop`);
  await ctrlF(A);
  await waitFor(A, 'query kept', `${cardsIn(4)} && ${INPUT}.value === 'stutter'`);
  p = await pane(A);
  check('reopened, the query is kept (chips and words)', p.tokens.join() === 'from: Jules,has: code', JSON.stringify(p.tokens));
  await searchKey(A, 'ArrowDown');
  await searchKey(A, 'ArrowDown');
  await searchKey(A, 'ArrowDown');
  await waitFor(A, 'in #dev-builds', `${channelIs('dev-builds')} && ${jumped}?.textContent.includes('repro')`);
  await searchKey(A, 'Escape');
  await waitFor(A, 'closed again', `document.body.dataset.search !== 'open' && ${channelIs('general')}`);
  const placeAfter = await A.evaluate(`${q('#feed')}.scrollTop`);
  check('Esc restores a scrolled-up position', Math.abs(placeAfter - placeBefore) <= 2, JSON.stringify({ placeBefore, placeAfter }));

  // A message arriving in the channel you return to stays unread: going
  // back to the end of the feed is not reading it (the next input is). The
  // reader scrolls back to the end (a wheel: the place Esc put back is held
  // until input, ruling R3).
  await A.evaluate(`(() => { const f = ${q('#feed')}; f.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: 120 })); f.scrollTop = f.scrollHeight; f.dispatchEvent(new Event('scroll')); })()`);
  await ctrlF(A);
  await waitFor(A, 'reopened at the end', cardsIn(4));
  await searchKey(A, 'ArrowDown');
  await searchKey(A, 'ArrowDown');
  await waitFor(A, 'result 2 shown', `${jumped}?.textContent.includes('config that fixed')`);
  await A.evaluate('window.reads.length = 0; void 0');
  const late = await say('theo', ch.general, 'arrived while you were searching');
  await waitFor(A, 'arrival drawn', `!!${post('arrived while you were searching')}`);
  await searchKey(A, 'Escape');
  await waitFor(A, 'closed at the end', `document.body.dataset.search !== 'open' && (() => { const f = ${q('#feed')}; return f.scrollHeight - f.scrollTop - f.clientHeight < 4; })()`);
  await A.evaluate('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(r, 0))))');
  const lateMark = await readOf('jamie', ch.general);
  check('an arrival in the channel Esc returns to stays unread (closing reads nothing by itself)',
    lateMark.last_read_seq < late.message.seq && !(await A.evaluate('window.reads')).some((r) => r.channel_id === ch.general), JSON.stringify({ lateMark, seq: late.message.seq }));

  // 5. Chips: removing has:code widens the search; Backspace at the start
  // removes the last chip.
  await ctrlF(A);
  await waitFor(A, 'reopened', cardsIn(4));
  await A.evaluate(`[...document.querySelectorAll('#search-pane .fchip')].find((c) => c.textContent.includes('has: code')).click()`);
  await waitFor(A, 'five results', cardsIn(5));
  p = await pane(A);
  check('removing has:code adds Jules’s private note without code', p.cards.some((c) => c.channel === vault) && p.tokens.join() === 'from: Jules', JSON.stringify(p.cards.map((c) => c.channel)));
  await A.evaluate(`(() => { const i = ${INPUT}; i.focus(); i.setSelectionRange(0, 0); })()`);
  await searchKey(A, 'Backspace');
  await waitFor(A, 'no chips', `document.querySelectorAll('#search-pane .fchip:not(.add)').length === 0 && ${settled} && !!document.querySelector('#search-pane .rcard')`);
  await waitFor(A, 'Mara’s "stutters" found by prefix', `[...document.querySelectorAll('#search-pane .rcard')].some((c) => c.textContent.includes('tell me if it stutters'))`);
  check('Backspace at the start removes the last chip; the last word matches as a prefix', true);

  // 6. Access loss: the private channel's results leave the open search. The
  // owner and administrators see every channel (rc.4), so the viewer who
  // loses access is a member who is neither: Jules (Moderator, in Vault), in
  // his own page N. Jamie keeps finding #vault throughout.
  await waitFor(A, 'vault result present', `!!document.querySelector('#search-pane .rcard[data-channel="${vault}"]')`);
  const N = await open('N', 'jules');
  await ctrlF(N);
  await type(N, 'stutter');
  await waitFor(N, 'vault result present for Jules', `${settled} && !!document.querySelector('#search-pane .rcard[data-channel="${vault}"]')`);
  const before = (await pane(N)).cards.length;
  await hostApi('jamie', 'account', { op: 'unassign_role', role_id, member_id: h.members.jules.member_id });
  await waitFor(N, 'vault results gone', `!document.querySelector('#search-pane .rcard[data-channel="${vault}"]') && !document.querySelector('#channels button[data-id="${vault}"]')`);
  p = await pane(N);
  check('losing access removes that channel’s results from an open search at once', p.cards.length === before - 1 && !p.groups.includes('vault'), JSON.stringify({ before, now: p.cards.length }));
  await searchKey(N, 'Enter');
  await waitFor(N, 'searched again', `${settled} && !!document.querySelector('#search-pane .rcard')`);
  check('searching again finds nothing there either (the host checks access)', !(await pane(N)).cards.some((c) => c.channel === vault));
  await searchKey(N, 'Escape');
  await waitFor(N, 'N closed', `document.body.dataset.search !== 'open'`);
  // The owner is unaffected: the open search still shows #vault, and a new run finds it.
  await searchKey(A, 'Enter');
  await waitFor(A, 'owner searched again', `${settled} && !!document.querySelector('#search-pane .rcard[data-channel="${vault}"]')`);
  check('the owner still finds #vault after a member loses access (the owner sees every channel)', !!(await pane(A)).cards.some((c) => c.channel === vault));

  // 7. Spoilers are never found, nor shown in an excerpt.
  await type(A, 'zebrapassword');
  await waitFor(A, 'nothing found', `${settled} && ${q('#search-pane .res-note')}.textContent.includes('No messages match')`);
  await type(A, 'zebratail');
  await waitFor(A, 'one found', `${cardsIn(1)} && ${q('#search-pane .rcard mark')}?.textContent === 'zebratail'`);
  const spoilerLeak = await A.evaluate(`${q('#search-pane')}.innerHTML.includes('zebrapassword') || ${q('.search-box')}.innerHTML.includes('zebrapassword')`);
  check('a spoiler’s words are not found, and its excerpt leaves them out', !spoilerLeak);

  // 8. Enter closes search and stays at the result, focused.
  await type(A, 'repro');
  await waitFor(A, 'repro found', `${cardsIn(1)} && ${q('#search-pane .rcard')}.textContent.includes('repro for the')`);
  await searchKey(A, 'ArrowDown');
  await waitFor(A, 'repro shown', `${channelIs('dev-builds')} && ${jumped}?.textContent.includes('repro')`);
  await searchKey(A, 'Enter');
  await waitFor(A, 'closed, staying', `document.body.dataset.search !== 'open' && ${channelIs('dev-builds')}`);
  const stay = await A.evaluate(`({ focus: document.activeElement.closest('.post')?.textContent.includes('repro for the stutter') ?? false, bar: ${q('#search-ctxbar')}.hidden })`);
  const devStay = await readOf('jamie', ch.devBuilds);
  check('Enter closes search and stays at the result (focused); closing reads nothing', stay.focus && stay.bar && devStay.unread === marks.devBuilds.unread, JSON.stringify({ stay, devStay }));

  // 9. Phone: the results are a sheet; a shown result moves it aside.
  await size(A, 390, 844, true);
  await waitFor(A, 'phone layout', "document.body.dataset.layout === 'phone'");
  await ctrlF(A);
  await type(A, 'stutter');
  await waitFor(A, 'phone results', `${settled} && !!document.querySelector('#search-pane .rcard') && document.activeElement === ${INPUT}`);
  const sheet = await A.evaluate(`(() => { const r = ${q('#search-pane')}.getBoundingClientRect(); return { w: Math.round(r.width), box: !!document.querySelector('#search-pane .search-box.is-active'), h: Math.round(${q('.search-box')}.getBoundingClientRect().height) }; })()`);
  await searchKey(A, 'ArrowDown');
  await waitFor(A, 'phone: result shown', `document.body.dataset.searchView === 'feed' && !${q('#search-ctxbar')}.hidden && !!${jumped}`);
  const phone = await A.evaluate(`(() => { const btns = [...${q('#search-ctxbar')}.querySelectorAll('button')]; return { pane: getComputedStyle(${q('#search-pane')}).display, buttons: btns.map((b) => [b.getAttribute('aria-label'), Math.round(b.getBoundingClientRect().height)]) }; })()`);
  check('phone: a full-width sheet with the field in it; showing a result moves it aside, the bar offers paging and close controls (44 px)',
    sheet.w >= 388 && sheet.box && sheet.h >= 44 && phone.pane === 'none' && JSON.stringify(phone.buttons) === JSON.stringify([['Results', 44], ['Previous result', 44], ['Next result', 44], ['Close search', 44]]), JSON.stringify({ sheet, phone }));
  await A.evaluate(`[...${q('#search-ctxbar')}.querySelectorAll('button')].find((b) => b.textContent === 'Results').click()`);
  await waitFor(A, 'sheet back', `document.body.dataset.searchView === undefined && getComputedStyle(${q('#search-pane')}).display !== 'none'`);
  await searchKey(A, 'Escape');
  await waitFor(A, 'phone: closed', `document.body.dataset.search !== 'open' && ${channelIs('dev-builds')}`);
  check('phone: Results brings the sheet back; Esc closes and returns to where you were', true);
  await size(A, 1440, 900);
  await waitFor(A, 'wide again', "document.body.dataset.layout === 'wide'");

  // 10. Offline: search needs the host, and says so.
  await A.send('Network.enable');
  await A.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await waitFor(A, 'offline', '!navigator.onLine');
  await ctrlF(A);
  await type(A, 'stutter ');
  await waitFor(A, 'offline note', `${q('#search-pane .res-note')}.textContent.includes('offline') && !document.querySelector('#search-pane .rcard')`);
  check('offline: search says it needs the host and shows nothing (not the cache)', true);
  await A.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await waitFor(A, 'back online: results', `navigator.onLine && ${settled} && !!document.querySelector('#search-pane .rcard')`, 30000);
  check('back online, the search runs', true);
  await searchKey(A, 'Escape');
  await waitFor(A, 'closed', `document.body.dataset.search !== 'open'`);

  // 13. An edit that hides words behind a spoiler: the open result shows
  // none of them from the moment the edit reaches the page (card, its
  // label, the accessibility tree), and the search runs again.
  const quill = await say('theo', ch.general, 'the cobalt quillfeather is near');
  await ctrlF(A);
  await type(A, 'quillfeather');
  await waitFor(A, 'quillfeather found', `${cardsIn(1)} && ${q('#search-pane .rcard')}.textContent.includes('cobalt quillfeather')`);
  await searchKey(A, 'ArrowDown');
  await waitFor(A, 'quillfeather shown', `${jumped}?.textContent.includes('quillfeather') && !!${q('#search-pane .rcard .inview')}`);
  await A.evaluate(`window.staleAfterSync = []; addEventListener('noise:synced', (e) => {
    if (e.detail.channel !== ${ch.general}) return;
    const p = ${q('#search-pane')};
    window.staleAfterSync.push(p.textContent.includes('cobalt') || [...p.querySelectorAll('[aria-label]')].some((x) => x.getAttribute('aria-label').includes('cobalt')));
  }); void 0`);
  await hostApi('theo', 'history', { op: 'edit_message', channel_id: ch.general, message_id: quill.message.message_id, body: 'the ||cobalt|| quillfeather is near' });
  await waitFor(A, 'excerpt refreshed', `window.staleAfterSync.length > 0 && ${settled} && (${q('#search-pane .rcard')}?.textContent.includes('▒') ?? false)`);
  const edit = await A.evaluate(`(() => { const c = ${q('#search-pane .rcard')}; return { text: c.textContent, label: c.getAttribute('aria-label'), on: c.classList.contains('on'), inView: !!c.querySelector('.inview'), stale: window.staleAfterSync }; })()`);
  await A.send('DOM.enable');
  await A.send('Accessibility.enable');
  const { root } = await A.send('DOM.getDocument', { depth: 0 });
  const { nodeId } = await A.send('DOM.querySelector', { nodeId: root.nodeId, selector: '#search-pane' });
  const options = (await A.send('Accessibility.queryAXTree', { nodeId, role: 'option' })).nodes.map((n) => n.name?.value ?? '');
  const tree = (await A.send('Accessibility.getFullAXTree', {})).nodes.filter((n) => !n.ignored).map((n) => String(n.name?.value ?? ''));
  check('an edit hiding words behind a spoiler leaves no trace in the open result (card, label, accessibility tree), which stays shown',
    !edit.text.includes('cobalt') && !edit.label.includes('cobalt') && edit.stale.every((x) => !x) && edit.on && edit.inView
    && options.length === 1 && !options[0].includes('cobalt') && !tree.some((name) => name.includes('cobalt')),
    JSON.stringify({ edit, options, leaks: tree.filter((name) => name.includes('cobalt')) }));
  await type(A, 'cobalt');
  await waitFor(A, 'cobalt not found', `${settled} && ${q('#search-pane .res-note')}.textContent.includes('No messages match')`);
  check('a fresh search does not find the hidden word', true);

  // The button's rule: whenever the host has more, also once the automatic
  // pages after an empty one are used up (nothing found yet).
  check('a cursor always gets a button: Load more after results, Search older messages after empty pages',
    moreLabel('done', 3, 1234) === 'Load more results' && moreLabel('done', 0, 1234) === 'Search older messages'
    && moreLabel('done', 3, null) === null && moreLabel('loading', 3, 1234) === null);
  // 14. More than a page: a Load more button reaches the rest.
  for (let i = 1; i <= 30; i++) await say('theo', ch.devBuilds, 'quartz batch note ' + i);
  await type(A, 'quartz');
  await waitFor(A, 'a page of quartz', `${settled} && document.querySelectorAll('#search-pane .rcard').length === 25 && ${q('#search-pane .res-count')}.textContent.startsWith('25+ results')`);
  const loadMore = await A.evaluate(`${q('#search-pane .res-more')}?.textContent ?? null`);
  await click(A, '#search-pane .res-more');
  await waitFor(A, 'all quartz', `${cardsIn(30)} && !${q('#search-pane .res-more')}`);
  check('a page with more after it ends with Load more, which loads the rest', loadMore === 'Load more results', JSON.stringify({ loadMore }));

  // 15. A result older than this device keeps: the host's window around it,
  // drawn above the kept history and never stored; In view only while its
  // row is in the feed.
  const idb = (b, js) => b.evaluate(`(async () => {
    const db = await new Promise((res, rej) => { const o = indexedDB.open('noise-offline-v1'); o.onsuccess = () => res(o.result); o.onerror = () => rej(o.error); });
    try { return await (${js})(db); } finally { db.close(); }
  })()`);
  // Drop a channel's stored rows up to a seq, as the cache limit does, and
  // tell the page as another tab would (offline.mjs announceRows).
  const evict = (b, channel, upTo) => idb(b, `async (db) => {
    const tx = db.transaction(['messages'], 'readwrite');
    const st = tx.objectStore('messages');
    const rows = await new Promise((res) => { const r = st.getAll(); r.onsuccess = () => res(r.result); });
    const gone = rows.filter((m) => m.c === ${channel} && m.seq <= ${upTo});
    for (const m of gone) st.delete([m.p, m.c, m.seq]);
    await new Promise((res) => { tx.oncomplete = res; });
    const p = gone[0]?.p;
    if (p) { const bc = new BroadcastChannel('noise-rows-v1:' + p); bc.postMessage({ p, channel: ${channel}, seqs: gone.map((m) => m.seq), removed: true }); bc.close(); }
    return gone.length;
  }`);
  const stored = (b, channel, seq) => idb(b, `async (db) => {
    const rows = await new Promise((res) => { const r = db.transaction(['messages']).objectStore('messages').getAll(); r.onsuccess = () => res(r.result); });
    return rows.some((m) => m.c === ${channel} && m.seq === ${seq});
  }`);
  const old = await say('theo', ch.general, 'obsidian marker from long ago');
  for (let i = 1; i <= 3; i++) await say('theo', ch.general, 'later filler ' + i);
  await type(A, 'obsidian');
  await waitFor(A, 'obsidian found', `${cardsIn(1)} && !!${post('obsidian marker')}`);
  await searchKey(A, 'ArrowDown');
  await waitFor(A, 'obsidian shown', `${jumped}?.textContent.includes('obsidian') && !!${q('#search-pane .rcard .inview')}`);
  const evicted = await evict(A, ch.general, old.message.seq);
  await waitFor(A, 'row evicted', `!${post('obsidian marker')}`);
  await waitFor(A, 'In view cleared', `!${q('#search-pane .rcard .inview')}`);
  const afterEvict = await A.evaluate(`({ on: ${q('#search-pane .rcard')}?.classList.contains('on') ?? false })`);
  check('In view only while the row is in the feed: an evicted row takes the tag with it (the result stays)', evicted > 0 && afterEvict.on, JSON.stringify({ evicted, afterEvict }));
  const generalBefore = await readOf('jamie', ch.general);
  await A.evaluate('window.reads.length = 0; void 0');
  await searchKey(A, 'ArrowDown');
  await waitFor(A, 'window shown', `${jumped}?.textContent.includes('obsidian') && ${jumped}.hasAttribute('data-window') && !!${q('#feed .feed-window')} && !!${q('#search-pane .rcard .inview')}`);
  const win = await A.evaluate(`(() => {
    const f = ${q('#feed')}, bar = ${q('#feed .feed-window')}, rows = [...f.querySelectorAll('[data-window]')];
    const newline = f.querySelector('.newline');
    return { rows: rows.length, last: rows.at(-1)?.compareDocumentPosition(bar) === Node.DOCUMENT_POSITION_FOLLOWING, button: bar.querySelector('button')?.textContent,
      newlineAbove: !!newline && !!(newline.compareDocumentPosition(bar) & Node.DOCUMENT_POSITION_FOLLOWING), unreadBar: ${q('#unread-bar')}.hidden, ctx: ${q('#search-ctxbar')}.textContent };
  })()`);
  const generalWhile = await readOf('jamie', ch.general);
  const kept = await stored(A, ch.general, old.message.seq);
  check('a result this device no longer keeps opens in a window from the host above the kept history, with Jump to present; In view again',
    win.rows > 1 && win.last && win.button === 'Jump to present' && win.ctx.includes('Showing result 1 of 1'), JSON.stringify(win));
  check('the window is never stored and reads nothing: no NEW above it, the marker stays',
    !kept && !win.newlineAbove && generalWhile.last_read_seq === generalBefore.last_read_seq && (await A.evaluate('window.reads.length')) === 0,
    JSON.stringify({ kept, win, generalBefore, generalWhile }));
  await searchKey(A, 'Escape');
  await waitFor(A, 'closed: window gone', `document.body.dataset.search !== 'open' && !${q('#feed [data-window]')} && !${q('#feed .feed-window')}`);
  check('Esc takes the window away (back to the present)', !(await A.evaluate(`${q('#feed')}.textContent.includes('obsidian')`)));
  await ctrlF(A);
  await waitFor(A, 'obsidian again', cardsIn(1));
  await searchKey(A, 'ArrowDown');
  await waitFor(A, 'window again', `${jumped}?.hasAttribute('data-window') ?? false`);
  await click(A, '#feed .feed-window-btn');
  await waitFor(A, 'present', `!${q('#feed [data-window]')} && (() => { const f = ${q('#feed')}; return f.scrollHeight - f.scrollTop - f.clientHeight < 4; })()`);
  await waitFor(A, 'In view gone with it', `!${q('#search-pane .rcard .inview')}`);
  check('Jump to present takes the window away too, and the tag', true);
  await searchKey(A, 'Escape');
  await waitFor(A, 'closed', `document.body.dataset.search !== 'open'`);

  // 16. Phone: four filters keep the field in view with 44 px controls; a
  // result's channel revoked brings the sheet back (focused) without its
  // in: chip or suggestion, and the window goes; a reconnect keeps a way
  // back; Load more is in reach.
  await hostApi('jamie', 'account', { op: 'assign_role', role_id, member_id: h.members.jules.member_id });
  await say('jules', vault, 'basalt vault note');
  await waitFor(N, 'vault back', `!!${q(`#channels button[data-id="${vault}"]`)}`);
  await click(N, `#channels button[data-id="${vault}"]`);
  await waitFor(N, 'vault drawn', `!!${post('basalt vault note')}`);
  await click(N, `#channels button[data-id="${ch.general}"]`);
  await waitFor(N, 'general again', channelIs('general'));
  await evict(N, vault, 1e9);
  await size(N, 390, 844, true);
  await waitFor(N, 'phone layout', "document.body.dataset.layout === 'phone'");
  await ctrlF(N);
  for (const t of ['from:Jules ', 'in:vault ', 'has:code ', 'during:today ']) await type(N, t);
  await waitFor(N, 'four chips', `document.querySelectorAll('#search-pane .fchip:not(.add)').length === 4 && ${settled}`);
  const fit = await N.evaluate(`(() => {
    const r = ${INPUT}.getBoundingClientRect(), h = (el) => Math.round(el.getBoundingClientRect().height);
    return { left: Math.round(r.left), right: Math.round(r.right), width: Math.round(r.width), order: h(${q('#search-pane .res-order')}), close: h(${q('#search-pane .res-close')}),
      chips: [...document.querySelectorAll('#search-pane .fchip')].map(h) };
  })()`);
  check('phone, four filters: the field stays in view and every control is 44 px',
    fit.left >= 0 && fit.right <= 390 && fit.width >= 60 && fit.order >= 44 && fit.close >= 44 && fit.chips.every((x) => x >= 44), JSON.stringify(fit));
  for (const kind of ['from', 'has', 'during']) await N.evaluate(`[...document.querySelectorAll('#search-pane .fchip')].find((c) => c.textContent.startsWith('${kind}:')).click()`);
  await type(N, 'basalt');
  await waitFor(N, 'basalt in vault', `${cardsIn(1)} && document.querySelectorAll('#search-pane .fchip:not(.add)').length === 1`);
  await searchKey(N, 'ArrowDown');
  await waitFor(N, 'phone: vault window', `document.body.dataset.searchView === 'feed' && !${q('#search-ctxbar')}.hidden && (${jumped}?.hasAttribute('data-window') ?? false)`);
  await hostApi('jamie', 'account', { op: 'unassign_role', role_id, member_id: h.members.jules.member_id });
  await waitFor(N, 'sheet back after revocation', `document.body.dataset.searchView === undefined && ${q('#search-ctxbar')}.hidden && !document.querySelector('#search-pane .rcard[data-channel="${vault}"]')`);
  const revoked = await N.evaluate(`({ pane: getComputedStyle(${q('#search-pane')}).display, focus: document.activeElement === ${INPUT}, chips: [...document.querySelectorAll('#search-pane .fchip')].map((c) => c.textContent),
    window: !!${q('#feed [data-window]')}, basalt: ${q('#feed')}.textContent.includes('basalt') })`);
  await type(N, 'in:va');
  const suggested = await N.evaluate(`${q('#search-suggest')}.textContent`);
  check('phone: the shown result’s channel revoked brings the sheet back, focused; its in: chip, suggestion and window go',
    revoked.pane !== 'none' && revoked.focus && !revoked.chips.some((c) => c.includes('vault')) && !revoked.window && !revoked.basalt && !suggested.includes('vault'),
    JSON.stringify({ revoked, suggested }));
  await type(N, 'stutter');
  await waitFor(N, 'phone: stutter', `${settled} && !!document.querySelector('#search-pane .rcard')`);
  await searchKey(N, 'ArrowDown');
  await waitFor(N, 'phone: shown', `document.body.dataset.searchView === 'feed' && !${q('#search-ctxbar')}.hidden`);
  await N.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await waitFor(N, 'offline', '!navigator.onLine');
  await N.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await waitFor(N, 'online, settled', `navigator.onLine && ${settled}`, 30000);
  const reach = await N.evaluate(`({ view: document.body.dataset.searchView ?? null, bar: !${q('#search-ctxbar')}.hidden, pane: getComputedStyle(${q('#search-pane')}).display, focus: document.activeElement === ${INPUT} })`);
  check('phone: a reconnect while a result is shown leaves a way back (the bar, or the sheet focused)',
    (reach.view === 'feed' && reach.bar) || (reach.view === null && reach.pane !== 'none' && reach.focus), JSON.stringify(reach));
  if (reach.view === 'feed') await N.evaluate(`[...${q('#search-ctxbar')}.querySelectorAll('button')].find((b) => b.textContent === 'Results').click()`);
  await type(N, 'quartz');
  await waitFor(N, 'phone: a page of quartz', `${settled} && document.querySelectorAll('#search-pane .rcard').length === 25 && !!${q('#search-pane .res-more')}`);
  // Measured in the same task as the scroll that brings it into view: that
  // scroll also loads more by itself (scrolling to the end does), and the
  // button goes once it has; the click is then not needed.
  const more = await N.evaluate(`(() => { const b = ${q('#search-pane .res-more')}; b.scrollIntoView({ block: 'center' }); const r = b.getBoundingClientRect();
    return { h: Math.round(r.height), hit: document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2) === b }; })()`);
  await N.evaluate(`${q('#search-pane .res-more')}?.click(); void 0`);
  await waitFor(N, 'phone: all quartz', cardsIn(30));
  check('phone: Load more is in reach (44 px) and loads the rest', more.h >= 44 && more.hit, JSON.stringify(more));
  await searchKey(N, 'Escape');
  await waitFor(N, 'phone: closed', `document.body.dataset.search !== 'open'`);
  await size(N, 1440, 900);
  await waitFor(N, 'wide again', "document.body.dataset.layout === 'wide'");

  // 17. Review round 2: the window of older messages has one owner that
  // follows the feed's signals, the host's word reaches results and window
  // rows this device does not keep, replies asked for before a change are
  // not installed, Esc leaves the window before reading, one search is on
  // its way at a time, an eviction is not a change, and offline clears the
  // results. Host replies are held or answered here (CDP Fetch) for the
  // races; every wait is for an event or a state, never a sleep.
  {
    const net = await intercept(A);
    const { release, hold } = net;
    const ops = (op) => opsOf(A, op);
    const syncs = (c) => syncsOf(A, c);
    const frames = () => framesOf(A);
    const resetOps = () => A.evaluate('for (const k in window.ops) window.ops[k].max = window.ops[k].now; void 0');
    // Search closed, no window, #general, nothing held.
    const tidy = async () => {
      await release();
      await A.evaluate(`(() => { const d = ${q('#image-lightbox')}; if (d?.open) d.close(); })()`).catch(() => {});
      for (let i = 0; i < 3; i++) {
        if (await A.evaluate(`document.body.dataset.search === 'open'`)) await searchKey(A, 'Escape');
        else if (await A.evaluate(`!!${q('#feed [data-window]')}`)) await key(A, 'Escape', {}, 'document.body');
      }
      await waitFor(A, 'tidy', `document.body.dataset.search !== 'open' && !${q('#feed [data-window]')}`).catch(() => {});
      await click(A, `#channels button[data-id="${ch.general}"]`).catch(() => {});
      await waitFor(A, 'general', channelIs('general')).catch(() => {});
    };
    // Each item is checked on its own: a failure is reported and the next goes on.
    const item = async (name, fn) => {
      try { await fn(); } catch (e) { check(name, false, e.message); }
      await tidy();
    };
    // A result in channel `c` this device no longer keeps: found once (its
    // channel synced into the cache, nothing read), then evicted up to
    // `upTo`, as the cache limit does.
    const notKept = async (c, query, upTo) => {
      await ctrlF(A);
      await type(A, query);
      // Run now: the query kept from before would otherwise still show its
      // results until the typing's debounce runs it again (and drops a pick).
      await searchKey(A, 'Enter');
      await waitFor(A, query + ' found', cardWith(query));
      await searchKey(A, 'ArrowDown');
      await waitFor(A, query + ' shown once', `!${q('#search-ctxbar')}.hidden && !!${post(query)}`);
      await searchKey(A, 'Escape');
      await waitFor(A, 'closed', `document.body.dataset.search !== 'open'`);
      await until(query + ' kept', () => stored(A, c, upTo));
      await evict(A, c, upTo);
      await until(query + ' evicted', async () => !(await stored(A, c, upTo)));
    };
    const showWindow = async (query, text) => {
      await ctrlF(A);
      await type(A, query);
      // Run now: the query kept from before would otherwise still show its
      // results until the typing's debounce runs it again (and drops a pick).
      await searchKey(A, 'Enter');
      await waitFor(A, query + ' results', cardWith(text));
      await searchKey(A, 'ArrowDown');
      await waitFor(A, query + ' window', `(${jumped}?.textContent.includes(${JSON.stringify(text)}) ?? false) && ${jumped}.hasAttribute('data-window')`);
    };
    const feedText = () => A.evaluate(`${q('#feed')}.textContent`);

    const archive = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'archive', kind: 'text', private: false })).channel_id;
    await waitFor(A, 'archive listed', `!!${q(`#channels button[data-id="${archive}"]`)}`);
    const umber = {};
    for (let i = 4; i >= 1; i--) umber['before' + i] = (await say('theo', archive, i === 1 ? 'umber filler sepia before 1' : 'umber filler before ' + i)).message;
    umber.target = (await say('theo', archive, 'umber target line')).message;
    for (let i = 1; i <= 4; i++) umber['after' + i] = (await say('theo', archive, 'umber filler after ' + i)).message;
    const garnet = (await say('theo', archive, 'garnet alpha note')).message;
    const lapisOld = (await say('theo', archive, 'lapis first')).message;
    for (let i = 1; i <= 34; i++) await say('theo', archive, 'spacer line ' + i);
    const lapisNew = (await say('theo', archive, 'lapis second')).message;
    for (let i = 1; i <= 3; i++) await say('theo', archive, 'present line ' + i);
    await notKept(archive, 'lapis second', lapisNew.seq);

    // #4: a late context reply restores nothing deleted meanwhile; the
    // reply is held at the host's answer until the delete has synced.
    await item('a context reply that comes after a delete in its rows does not bring the deleted message back', async () => {
      hold((c) => c.op === 'context' && c.channel_id === archive && c.seq === umber.target.seq);
      await ctrlF(A);
      await type(A, 'umber target');
      await waitFor(A, 'umber result', cardWith('umber target'));
      await searchKey(A, 'ArrowDown');
      await until('context held', async () => net.held.length === 1);
      const before = await syncs(archive);
      await hostApi('theo', 'history', { op: 'delete_message', channel_id: archive, message_id: umber.after1.message_id });
      await until('delete synced', async () => (await syncs(archive)) > before);
      await release();
      await waitFor(A, 'umber window', `(${jumped}?.textContent.includes('umber target') ?? false) && ${jumped}.hasAttribute('data-window')`);
      await frames();
      const text = await feedText();
      check('a context reply that comes after a delete in its rows does not bring the deleted message back',
        !text.includes('umber filler after 1') && text.includes('umber filler after 2'), JSON.stringify(text.slice(0, 300)));
    });

    // #3: window rows follow the host: a concealing edit and an adjacent
    // delete, neither row kept by this device.
    await item('window rows follow the host: a concealing edit and an adjacent delete apply at once', async () => {
      await showWindow('umber target', 'umber target');
      const before = await syncs(archive);
      await hostApi('theo', 'history', { op: 'edit_message', channel_id: archive, message_id: umber.before1.message_id, body: 'umber filler ||sepia|| before 1' });
      await hostApi('theo', 'history', { op: 'delete_message', channel_id: archive, message_id: umber.before2.message_id });
      await until('synced', async () => (await syncs(archive)) > before);
      await waitFor(A, 'window rows updated', `!${q('#feed')}.textContent.includes('sepia') && !${q('#feed')}.textContent.includes('umber filler before 2')`, 8000);
      const rows = await A.evaluate(`[...document.querySelectorAll('#feed [data-window]')].map((r) => r.textContent)`);
      check('window rows follow the host: a concealing edit and an adjacent delete apply at once',
        rows.some((t) => t.includes('umber target')) && rows.some((t) => t.includes('before 1') && t.includes('edited')), JSON.stringify(rows));
    });

    // #3: an off-screen result follows a host edit of a message this device
    // does not keep (its old words leave the card at once).
    await item('a result this device does not keep follows a host edit: the old words go at once, the new ones follow', async () => {
      await ctrlF(A);
      await type(A, 'garnet');
      await waitFor(A, 'garnet', `${cardsIn(1)} && ${q('#search-pane .rcard')}.textContent.includes('alpha')`);
      await A.evaluate(`window.alphaAfterSync = []; addEventListener('noise:synced', (e) => { if (e.detail.channel === ${archive}) window.alphaAfterSync.push(${q('#search-pane')}.textContent.includes('alpha')); }); void 0`);
      await hostApi('theo', 'history', { op: 'edit_message', channel_id: archive, message_id: garnet.message_id, body: 'garnet omega note' });
      await waitFor(A, 'omega', `${settled} && ${q('#search-pane .rcard')}?.textContent.includes('omega')`, 8000);
      const seen = await A.evaluate('window.alphaAfterSync');
      check('a result this device does not keep follows a host edit: the old words go at once, the new ones follow', seen.length > 0 && seen.every((x) => !x), JSON.stringify(seen));
    });

    // #6: six edits while a search is on its way: one request at a time,
    // the excerpt cleared at once, one more run after.
    await item('six edits while a search is on its way: one request at a time, excerpt cleared at once, one run after', async () => {
      await ctrlF(A);
      await type(A, 'garnet');
      await waitFor(A, 'garnet again', `${cardsIn(1)} && ${q('#search-pane .rcard')}.textContent.includes('omega')`);
      await resetOps();
      const sent = (await ops('search')).sent;
      hold((c) => c.op === 'search', 'request', false);
      for (let i = 1; i <= 6; i++) {
        const before = await syncs(archive);
        await hostApi('theo', 'history', { op: 'edit_message', channel_id: archive, message_id: garnet.message_id, body: 'garnet omega note v' + i });
        await until('edit ' + i + ' synced', async () => (await syncs(archive)) > before);
      }
      const during = await A.evaluate(`(() => { const c = ${q('#search-pane .rcard')}; return { text: c?.textContent ?? '', label: c?.getAttribute('aria-label') ?? '' }; })()`);
      const atOnce = net.held.length;
      await release();
      await waitFor(A, 'v6', `${settled} && ${q('#search-pane .rcard')}?.textContent.includes('v6')`, 10000);
      const s = await ops('search');
      check('six edits while a search is on its way: one request at a time, excerpt cleared at once, one run after',
        atOnce === 1 && s.max === 1 && s.sent - sent <= 2 && !during.text.includes('omega') && !during.label.includes('omega'),
        JSON.stringify({ atOnce, s, sent, during }));
    });

    // D: only the result picked last moves the feed; a reply for one picked
    // before is not installed.
    await item('a late reply for an earlier result does not move the feed away from the result picked last', async () => {
      hold((c) => c.op === 'context' && c.channel_id === archive && c.seq === lapisNew.seq);
      await ctrlF(A);
      await type(A, 'lapis');
      await waitFor(A, 'two lapis', `${cardWith('lapis first')} && ${cardsIn(2)}`);
      await searchKey(A, 'ArrowDown');
      await until('first context held', async () => net.held.length === 1);
      await searchKey(A, 'ArrowDown');
      await waitFor(A, 'lapis first window', `(${jumped}?.textContent.includes('lapis first') ?? false) && ${jumped}.hasAttribute('data-window')`);
      const done = (await ops('context')).done;
      await release();
      await until('late reply in', async () => (await ops('context')).done > done);
      await frames();
      const state = await A.evaluate(`({ jumped: ${jumped}?.textContent ?? '', second: ${q('#feed')}.textContent.includes('lapis second'), on: [...document.querySelectorAll('#search-pane .rcard')].findIndex((c) => c.classList.contains('on')), bar: ${q('#search-ctxbar')}.textContent })`);
      check('a late reply for an earlier result does not move the feed away from the result picked last',
        state.jumped.includes('lapis first') && !state.second && state.on === 1 && state.bar.includes('result 2'), JSON.stringify(state));
    });

    // #5: Enter on an older result, then Esc: the window goes first and
    // nothing is read (the marker stays); the next Esc reads, as before.
    await item('Enter on an older result, then Esc: the window goes, nothing is read; Esc again reads', async () => {
      await showWindow('umber target', 'umber target');
      await searchKey(A, 'Enter');
      await waitFor(A, 'closed at the result', `document.body.dataset.search !== 'open' && (document.activeElement?.hasAttribute('data-window') ?? false)`);
      const before = await readOf('jamie', archive);
      await A.evaluate('window.reads.length = 0; void 0');
      await key(A, 'Escape');
      await waitFor(A, 'window gone', `!${q('#feed [data-window]')} && !${q('#feed .feed-window')}`);
      await frames();
      const after = await readOf('jamie', archive);
      const reads = await A.evaluate('window.reads.length');
      await key(A, 'Escape', {}, 'document.body');
      await until('read by the next Esc', async () => (await readOf('jamie', archive)).last_read_seq > before.last_read_seq);
      check('Enter on an older result, then Esc: the window goes, nothing is read; Esc again reads',
        after.last_read_seq === before.last_read_seq && reads === 0, JSON.stringify({ before, after, reads }));
    });

    // #7: a cache trim during a sync evicts the shown result's row: the
    // result stays selected with its excerpt, only In view goes, and the
    // search does not run again.
    await item('a sync whose cache trim evicts the shown result’s row: selected, excerpt kept, only In view goes', async () => {
      const cin = (await say('theo', archive, 'cinnabar note kept here')).message;
      await until('cinnabar stored', () => stored(A, archive, cin.seq));
      await ctrlF(A);
      await type(A, 'cinnabar');
      await waitFor(A, 'cinnabar', `${cardWith('cinnabar')} && ${cardsIn(1)}`);
      await searchKey(A, 'ArrowDown');
      await waitFor(A, 'cinnabar in view', `!!${q('#search-pane .rcard .inview')} && !(${jumped}?.hasAttribute('data-window') ?? true)`);
      const sent = (await ops('search')).sent;
      await idb(A, `async (db) => { const tx = db.transaction(['settings'], 'readwrite'); tx.objectStore('settings').put(1, 'limit'); await new Promise((r) => { tx.oncomplete = r; }); }`);
      try {
        const before = await syncs(archive);
        await say('theo', archive, 'a line that makes the cache trim');
        await until('trim synced', async () => (await syncs(archive)) > before && !(await stored(A, archive, cin.seq)));
        await waitFor(A, 'In view gone', `!${q('#search-pane .rcard .inview')}`);
        await frames();
        const card = await A.evaluate(`(() => { const c = ${q('#search-pane .rcard')}; return c ? { on: c.classList.contains('on'), text: c.querySelector('.txt').textContent } : null; })()`);
        const s = await ops('search');
        check('a sync whose cache trim evicts the shown result’s row: selected, excerpt kept, only In view goes',
          !!card && card.on && card.text.includes('cinnabar') && s.sent === sent, JSON.stringify({ card, sent, s }));
      } finally {
        await idb(A, `async (db) => { const tx = db.transaction(['settings'], 'readwrite'); tx.objectStore('settings').delete('limit'); await new Promise((r) => { tx.oncomplete = r; }); }`);
      }
    });

    // #8: the connection drops: the results go and a reply on its way is
    // dropped; the query stays, and back online it runs again.
    const offline = (on) => A.send('Network.emulateNetworkConditions', { offline: on, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
    await item('offline: the results shown go, the query stays, and online runs it again', async () => {
      await ctrlF(A);
      await type(A, 'umber');
      await waitFor(A, 'umber results', `${cardWith('umber target')} && document.querySelectorAll('#search-pane .rcard').length > 2`);
      await offline(true);
      await waitFor(A, 'offline', '!navigator.onLine');
      await frames();
      const off = await pane(A);
      const query = await A.evaluate(`${INPUT}.value`);
      await offline(false);
      await waitFor(A, 'online, results again', `navigator.onLine && ${settled} && document.querySelectorAll('#search-pane .rcard').length > 2`, 30000);
      check('offline: the results shown go, the query stays, and online runs it again',
        off.cards.length === 0 && off.note.includes('offline') && query === 'umber', JSON.stringify({ off, query }));
    });
    await item('offline: a search reply on its way when the connection drops is dropped', async () => {
      await ctrlF(A);
      await type(A, 'umber');
      await waitFor(A, 'umber results', `${cardWith('umber target')} && document.querySelectorAll('#search-pane .rcard').length > 2`);
      hold((c) => c.op === 'search');
      const done = (await ops('search')).done;
      await type(A, 'umber filler');
      await until('search held', async () => net.held.length === 1);
      await offline(true);
      await waitFor(A, 'offline', '!navigator.onLine');
      await release();
      await until('held reply in', async () => (await ops('search')).done > done);
      await frames();
      const late = await pane(A);
      await offline(false);
      await waitFor(A, 'online, results again', `navigator.onLine && ${settled} && document.querySelectorAll('#search-pane .rcard').length > 0`, 30000);
      check('offline: a search reply on its way when the connection drops is dropped', late.cards.length === 0 && late.note.includes('offline'), JSON.stringify(late));
    });

    // Review round 3: window rows this device does not keep, with an editor
    // open, a reaction, a revealed spoiler and a GIF; one search on its way
    // when the query changes. #atelier: the original and a reply to it, an
    // own line to edit, a spoiler and a GIF, all evicted.
    const atelier = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'atelier', kind: 'text', private: false })).channel_id;
    await waitFor(A, 'atelier listed', `!!${q(`#channels button[data-id="${atelier}"]`)}`);
    const ao = (await say('theo', atelier, 'atelier original vermilion words')).message;
    const ar = (await hostApi('jamie', 'history', { op: 'send_message', channel_id: atelier, client_message_id: 'search-' + process.pid + '-' + ++sent,
      body: 'atelier reply from jamie', reply_to_seq: ao.seq, upload_ids: [] })).message;
    const ae = (await say('jamie', atelier, 'atelier own line to edit')).message;
    const as = (await say('theo', atelier, 'atelier spoiler ||cobalt secret|| shown')).message;
    const ag = (await say('theo', atelier, 'atelier picture https://x.test/atelier-window.gif')).message;
    let aLast = null;
    for (let i = 1; i <= 20; i++) aLast = (await say('theo', atelier, 'atelier spacer ' + i)).message;
    for (let i = 1; i <= 2; i++) await say('theo', atelier, 'atelier present ' + i);
    await notKept(atelier, 'atelier own line', aLast.seq);
    // The window around the own line, search closed at it.
    const atelierWindow = async () => {
      await showWindow('atelier own line', 'atelier own line');
      await searchKey(A, 'Enter');
      await waitFor(A, 'closed at the own line', `document.body.dataset.search !== 'open' && !!${windowRow(ae.message_id)}`);
    };
    // Edit from the row's More menu.
    const editRow = async (row) => {
      await A.evaluate(`(() => { const r = ${row}; r.focus(); r.querySelector('.hovbar [aria-label=More]').click(); })()`);
      await waitFor(A, 'More menu', `[...${q('#message-menu')}.querySelectorAll('button')].some((x) => x.textContent === 'Edit message')`);
      await A.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Edit message').click()`);
      await waitFor(A, 'editor', `!!${row}?.querySelector('.inline-edit-form textarea')`);
    };
    const typeEdit = (row, text) => A.evaluate(`(() => { const t = ${row}.querySelector('.inline-edit-form textarea'); t.focus(); t.value = ${JSON.stringify(text)}; t.dispatchEvent(new Event('input', { bubbles: true })); })()`);
    const cancelEdits = () => A.evaluate(`for (const b of document.querySelectorAll('#feed .inline-edit-form button')) if (b.textContent === 'Cancel') b.click(); void 0`);

    // B1 (P1): an editor open on a window row holds it; the quote of the
    // message it replies to still follows a concealing edit of that message
    // (the row is rebuilt around the editor, its text kept).
    await item('a window row with an open editor: its reply quote follows a concealing edit of the original; the editor and its text stay', async () => {
      await atelierWindow();
      const r = windowRow(ar.message_id);
      await waitFor(A, 'quote shown', `${r}.querySelector('.rp-text')?.textContent.includes('vermilion')`);
      await editRow(r);
      await typeEdit(r, 'atelier reply from jamie, reworded');
      const before = await syncs(atelier);
      await hostApi('theo', 'history', { op: 'edit_message', channel_id: atelier, message_id: ao.message_id, body: 'atelier original ||vermilion|| words' });
      await until('edit synced', async () => (await syncs(atelier)) > before);
      await waitFor(A, 'quote concealed', `!!${r} && !${r}.querySelector('.rp').textContent.includes('vermilion')`, 8000).catch(() => {});
      await frames();
      const state = await A.evaluate(`(() => { const row = ${r}, rp = row?.querySelector('.rp');
        return { text: rp?.textContent ?? null, label: rp?.getAttribute('aria-label') ?? null, editor: row?.querySelector('.inline-edit-form textarea')?.value ?? null }; })()`);
      check('a window row with an open editor: its reply quote follows a concealing edit of the original; the editor and its text stay',
        state.text != null && !state.text.includes('vermilion') && !state.label.includes('vermilion') && state.editor === 'atelier reply from jamie, reworded', JSON.stringify(state));
      await cancelEdits();
    });

    // Review round 6: an edit open on a window row (the reply) and its More
    // menu open, then the quoted original edited elsewhere: the row is
    // patched around the editor, the menu's trigger stays (aria-expanded,
    // Esc puts focus back on it); the same for the emoji picker opened from
    // the row's Add reaction.
    await item('a window row being edited, its More menu or emoji picker open, follows a quote edit: the trigger stays, Esc goes back to it', async () => {
      await atelierWindow();
      const r = windowRow(ar.message_id);
      await editRow(r);
      await typeEdit(r, 'atelier reply from jamie, kept open');
      const more = `${r}?.querySelector('.hovbar [aria-label=More]')`;
      await A.evaluate(`(() => { const row = ${r}; row.focus(); ${more}.click(); })()`);
      await waitFor(A, 'More menu', `${q('#message-menu')}.matches(':popover-open')`);
      const edit = async (body) => {
        const before = await syncs(atelier);
        await hostApi('theo', 'history', { op: 'edit_message', channel_id: atelier, message_id: ao.message_id, body });
        await until('quote edit synced', async () => (await syncs(atelier)) > before);
        await waitFor(A, 'quote updated', `${r}?.querySelector('.rp')?.textContent.includes(${JSON.stringify(body.split(' ').at(-1))}) ?? false`, 8000);
        await frames();
      };
      await edit('atelier original ||vermilion|| words, once');
      // The More button drawn now says the menu is open (and only it).
      const menu = await A.evaluate(`(() => { const m = ${q('#message-menu')}, b = ${more};
        return { open: m.matches(':popover-open'), connected: !!b?.isConnected, same: document.querySelectorAll('#feed [aria-expanded="true"]').length === 1, expanded: b?.getAttribute('aria-expanded') ?? null }; })()`);
      await press(A, 'Escape', 'Escape', 27);
      await frames();
      const menuBack = await A.evaluate(`({ closed: !${q('#message-menu')}.matches(':popover-open'), focus: document.activeElement === ${more}, body: document.activeElement === document.body })`);
      // Round 7, #4: the picker opened from More → Add reaction, a quote edit,
      // Esc: focus goes back to the row's More, shown (never the page body).
      await A.evaluate(`(() => { const row = ${r}; row.focus(); ${more}.click(); })()`);
      await waitFor(A, 'More menu again', `${q('#message-menu')}.matches(':popover-open')`);
      await A.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Add reaction').click()`);
      await waitFor(A, 'emoji picker from More', `${q('#emoji-popover')}.matches(':popover-open')`);
      await edit('atelier original ||vermilion|| words, twice');
      await press(A, 'Escape', 'Escape', 27);
      await frames();
      const fromMore = await A.evaluate(`({ closed: !${q('#emoji-popover')}.matches(':popover-open'), focus: document.activeElement === ${more}, body: document.activeElement === document.body,
        shown: !!${more}?.checkVisibility?.(), expanded: ${more}?.getAttribute('aria-expanded') ?? null })`);
      const react = `${r}?.querySelector('.hovbar [aria-label="Add reaction"]')`;
      await A.evaluate(`${react}.focus(); ${react}.click()`);
      await waitFor(A, 'emoji picker', `${q('#emoji-popover')}.matches(':popover-open')`);
      await edit('atelier original ||vermilion|| words, thrice');
      const pickerAnchor = await A.evaluate(`({ open: ${q('#emoji-popover')}.matches(':popover-open'), connected: ${react}?.getAttribute('aria-expanded') === 'true' })`);
      await press(A, 'Escape', 'Escape', 27);
      await frames();
      const pickerBack = await A.evaluate(`({ closed: !${q('#emoji-popover')}.matches(':popover-open'), focus: document.activeElement === ${react}, body: document.activeElement === document.body,
        draft: ${r}?.querySelector('.inline-edit-form textarea')?.value ?? null, expanded: ${react}?.getAttribute('aria-expanded') ?? null })`);
      check('a window row being edited, its More menu or emoji picker open, follows a quote edit: the trigger stays, Esc goes back to it',
        menu.open && menu.connected && menu.same && menu.expanded === 'true' && menuBack.closed && menuBack.focus
          && pickerAnchor.open && pickerAnchor.connected && pickerBack.closed && pickerBack.focus && pickerBack.draft === 'atelier reply from jamie, kept open',
        JSON.stringify({ menu, menuBack, pickerAnchor, pickerBack }));
      // Round 7, #3: closed, Add reaction no longer says it is expanded.
      check('Add reaction says aria-expanded="false" once its picker has closed (a quote edit while it was open)', pickerBack.expanded === 'false', JSON.stringify(pickerBack));
      check('the emoji picker opened from More → Add reaction gives focus back to the row’s More after a quote edit and Esc',
        fromMore.closed && fromMore.focus && !fromMore.body && fromMore.shown && fromMore.expanded === 'false', JSON.stringify(fromMore));
      await cancelEdits();
    });

    // Round 7, #2: row actions act on the message as it is when used. A
    // dirty edit on an own row and its emoji picker open; the message edited
    // elsewhere to conceal a word; then More → Reply and More → Copy text.
    // An own row's hover bar has the pencil; Reply is in More (O8).
    await item('Reply and Copy text from a row patched around an open editor use the message as it is now', async () => {
      await click(A, `#channels button[data-id="${ch.general}"]`);
      await waitFor(A, 'general', channelIs('general'));
      await say('theo', ch.general, 'saffron divider');
      const own = (await say('jamie', ch.general, 'saffron plain secretword line')).message;
      const row = `document.querySelector('#feed [data-key="m:${own.message_id}"]')`;
      await waitFor(A, 'own row', `!!${row}`);
      await A.evaluate(`navigator.clipboard.writeText = (t) => { window.copied = t; return Promise.resolve(); }; void 0`);
      await editRow(row);
      await typeEdit(row, 'saffron plain secretword line, my draft');
      const react = `${row}?.querySelector('.hovbar [aria-label="Add reaction"]')`;
      await A.evaluate(`${react}.focus(); ${react}.click()`);
      await waitFor(A, 'emoji picker', `${q('#emoji-popover')}.matches(':popover-open')`);
      await hostApi('jamie', 'history', { op: 'edit_message', channel_id: ch.general, message_id: own.message_id, body: 'saffron plain ||secretword|| line' });
      await waitFor(A, 'row concealed', `!!${row} && !${row}.querySelector('.post-main').textContent.replace(${row}.querySelector('.inline-edit-form')?.textContent ?? '', '').includes('secretword')`, 8000);
      await press(A, 'Escape', 'Escape', 27);
      await frames();
      const pencil = await A.evaluate(`!!${row}.querySelector('.hovbar [aria-label="Edit message"]')`);
      await A.evaluate(`(() => { const r = ${row}; r.focus(); r.querySelector('.hovbar [aria-label=More]').click(); })()`);
      await waitFor(A, 'More menu', `${q('#message-menu')}.matches(':popover-open')`);
      await A.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Reply').click()`);
      await frames();
      const reply = await A.evaluate(`${q('#reply-bar')}.hidden ? null : ${q('#reply-bar')}.textContent`);
      await A.evaluate(`${q('#reply-cancel')}?.click(); void 0`);
      await A.evaluate(`(() => { const r = ${row}; r.focus(); r.querySelector('.hovbar [aria-label=More]').click(); })()`);
      await waitFor(A, 'More menu', `${q('#message-menu')}.matches(':popover-open')`);
      await A.evaluate(`window.copied = null; [...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Copy text').click()`);
      await until('copied', () => A.evaluate('window.copied != null'), 5000).catch(() => {});
      const copied = await A.evaluate('window.copied');
      check('Reply and Copy text from a row patched around an open editor use the message as it is now',
        pencil && !!reply && reply.includes('saffron') && !reply.includes('secretword') && !!copied && copied.includes('saffron') && !copied.includes('secretword'), JSON.stringify({ pencil, reply, copied }));
      await cancelEdits();
    });

    // Round 7, #5: an open member card shows the member as the directory
    // says now (a rename elsewhere), opened from a row being edited.
    await item('an open member card follows a rename of its member', async () => {
      await click(A, `#channels button[data-id="${ch.general}"]`);
      await waitFor(A, 'general', channelIs('general'));
      await say('theo', ch.general, 'umbra divider');
      const own = (await say('jamie', ch.general, 'umbra own line')).message;
      const row = `document.querySelector('#feed [data-key="m:${own.message_id}"]')`;
      await waitFor(A, 'own row', `!!${row}?.querySelector(':scope > .is-clickable')`);
      await editRow(row);
      await typeEdit(row, 'umbra own line, my draft');
      const was = await A.evaluate(`${row}.querySelector('.post-who').textContent`);
      await A.evaluate(`${row}.querySelector(':scope > .is-clickable').click()`);
      await waitFor(A, 'member card', `${q('#member-card')}.matches(':popover-open')`);
      try {
        await hostApi('jamie', 'account', { op: 'set_profile', display_name: 'Jamie Umbra', avatar_rgba: null });
        await A.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
        await waitFor(A, 'renamed in the row', `${row}?.querySelector('.post-who')?.textContent === 'Jamie Umbra'`, 15000).catch(() => {});
        await frames();
        const card = await A.evaluate(`({ open: ${q('#member-card')}.matches(':popover-open'), name: ${q('#member-card .member-card-name')}?.textContent ?? null })`);
        check('an open member card follows a rename of its member', card.open && card.name === 'Jamie Umbra', JSON.stringify({ was, card }));
      } finally {
        await hostApi('jamie', 'account', { op: 'set_profile', display_name: was, avatar_rgba: null });
        await A.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
        await A.evaluate(`(() => { const c = ${q('#member-card')}; if (c.matches(':popover-open')) c.hidePopover(); })()`);
        await waitFor(A, 'name back', `${row}?.querySelector('.post-who')?.textContent === ${JSON.stringify(was)}`, 15000).catch(() => {});
        await cancelEdits();
      }
    });

    // Review round 8. Keys as the keyboard sends them (trusted: Enter
    // activates the focused control, Tab moves focus as the browser does).
    const keyDown = async (k, code, vk, extra = {}) => {
      await A.send('Input.dispatchKeyEvent', { type: 'keyDown', key: k, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, ...extra });
      await A.send('Input.dispatchKeyEvent', { type: 'keyUp', key: k, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers: extra.modifiers ?? 0 });
    };
    const enterKey = () => keyDown('Enter', 'Enter', 13, { text: '\r' });
    const tabKey = (shift = false) => keyDown('Tab', 'Tab', 9, { modifiers: shift ? 8 : 0 });
    const rowOf = (m) => `document.querySelector('#feed [data-key="m:${m.message_id}"]')`;
    const isOpen = (sel) => `(() => { const b = ${q(sel)}; return b.tagName === 'DIALOG' ? b.open : b.matches(':popover-open'); })()`;
    const toGeneral = async () => {
      await click(A, `#channels button[data-id="${ch.general}"]`);
      await waitFor(A, 'general', channelIs('general'));
    };

    // Round 8, #1: a message deleted elsewhere while its More menu or Add
    // reaction picker is open (opened with Enter): focus goes to the next row.
    await item('a message deleted elsewhere while its More menu or Add reaction picker is open: focus goes to the next row, never the page body', async () => {
      await toGeneral();
      const res = {};
      for (const [label, sel, pop] of [['More', '.hovbar [aria-label=More]', '#message-menu'], ['Add reaction', '.hovbar [aria-label="Add reaction"]', '#emoji-popover']]) {
        await say('jamie', ch.general, 'cobble before, ' + label);
        const gone = (await say('theo', ch.general, 'cobble gone, ' + label)).message;
        const after = (await say('jules', ch.general, 'cobble after, ' + label)).message;
        await waitFor(A, 'rows', `!!${rowOf(after)}`);
        await A.evaluate(`(() => { const r = ${rowOf(gone)}; r.focus(); r.querySelector(${JSON.stringify(sel)}).focus(); })()`);
        await enterKey();
        await waitFor(A, label + ' open', isOpen(pop));
        const inside = await A.evaluate(`${q(pop)}.contains(document.activeElement)`);
        await hostApi('theo', 'history', { op: 'delete_message', channel_id: ch.general, message_id: gone.message_id });
        await waitFor(A, 'row gone', `!${rowOf(gone)}`, 8000);
        await frames();
        res[label] = await A.evaluate(`({ inside: ${inside}, closed: !${isOpen(pop)}, next: document.activeElement === ${rowOf(after)}, body: document.activeElement === document.body,
          at: document.activeElement?.getAttribute('aria-label') ?? document.activeElement?.tagName ?? null })`);
      }
      check('a message deleted elsewhere while its More menu or Add reaction picker is open: focus goes to the next row, never the page body',
        Object.values(res).every((x) => x.inside && x.closed && x.next && !x.body), JSON.stringify(res));
    });

    // Round 8, #2: the feed's redraw held after a delete has synced (the row
    // still drawn): Add reaction and More open nothing; once the row goes,
    // nothing is left open.
    const holdHistory = async () => {
      const proto = (await A.send('Runtime.evaluate', { expression: "import(new URL('../offline.mjs', document.querySelector('script[src*=app]').src).href).then((m) => m.NoiseOffline.prototype)", awaitPromise: true })).result;
      const { objects } = await A.send('Runtime.queryObjects', { prototypeObjectId: proto.objectId });
      await A.send('Runtime.callFunctionOn', { objectId: objects.objectId,
        functionDeclaration: `function () {
          window.historyHeld = new Promise((r) => (window.releaseHistory = r));
          for (const s of this) {
            if (s.heldHistory) continue;
            const real = Object.getPrototypeOf(s).history;
            s.heldHistory = true;
            s.history = async function (...a) { if (window.historyHeld) await window.historyHeld; return real.apply(this, a); };
          }
        }` });
    };
    const releaseHistory = () => A.evaluate('(() => { const r = window.releaseHistory; window.historyHeld = null; r?.(); })()');
    await item('Add reaction and More on a row whose message was deleted (the redraw held) open nothing, and nothing stays open', async () => {
      await toGeneral();
      await say('jamie', ch.general, 'quartz before');
      const gone = (await say('theo', ch.general, 'quartz gone line')).message;
      const last = (await say('jules', ch.general, 'quartz after line')).message;
      await waitFor(A, 'rows', `!!${rowOf(gone)} && !!${rowOf(last)}`);
      await holdHistory();
      let held, menuHeld, drawn;
      try {
        await hostApi('theo', 'history', { op: 'delete_message', channel_id: ch.general, message_id: gone.message_id });
        // Wait until the client knows of the delete: More on the row opens
        // nothing. A count of syncs passes on one that does not carry it.
        await until('delete known', async () => {
          await A.evaluate(`(() => { const r = ${rowOf(gone)}; r?.focus(); r?.querySelector('.hovbar [aria-label=More]')?.click(); })()`);
          await frames();
          const open = await A.evaluate(isOpen('#message-menu'));
          if (open) await A.evaluate(`document.getElementById('message-menu').hidePopover()`);
          return !open;
        });
        drawn = await A.evaluate(`!!${rowOf(gone)}`);
        await A.evaluate(`(() => { const r = ${rowOf(gone)}; r?.focus(); r?.querySelector('.hovbar [aria-label="Add reaction"]')?.click(); })()`);
        await frames();
        held = await A.evaluate(`({ picker: ${isOpen('#emoji-popover')}, expanded: ${rowOf(gone)}?.querySelector('.hovbar [aria-label="Add reaction"]')?.getAttribute('aria-expanded') ?? null })`);
        await A.evaluate(`(() => { const r = ${rowOf(gone)}; r?.focus(); r?.querySelector('.hovbar [aria-label=More]')?.click(); })()`);
        await frames();
        menuHeld = await A.evaluate(isOpen('#message-menu'));
      } finally {
        await releaseHistory();
      }
      await waitFor(A, 'row gone', `!${rowOf(gone)}`, 8000);
      await frames();
      const after = await A.evaluate(`({ picker: ${isOpen('#emoji-popover')}, menu: ${isOpen('#message-menu')}, body: document.activeElement === document.body })`);
      await A.evaluate(`for (const id of ['emoji-popover', 'message-menu']) { const p = document.getElementById(id); if (p.matches(':popover-open')) p.hidePopover(); } void 0`);
      check('Add reaction and More on a row whose message was deleted (the redraw held) open nothing, and nothing stays open',
        drawn && !held.picker && held.expanded === 'false' && !menuHeld && !after.picker && !after.menu && !after.body, JSON.stringify({ drawn, held, menuHeld, after }));
    });

    // Round 8, #3: a member card opened near the bottom of a 900 px viewport
    // that grows (a four-line bio added elsewhere) is placed again: its
    // Message button stays on screen.
    await item('an open member card that grows (a bio added elsewhere) is placed again: its actions stay on screen', async () => {
      await toGeneral();
      await say('jamie', ch.general, 'basalt divider');
      const line = (await say('theo', ch.general, 'basalt line at the bottom')).message;
      const avatar = `${rowOf(line)}?.querySelector(':scope > .is-clickable')`;
      await waitFor(A, 'avatar', `!!${avatar}`);
      await A.evaluate(`${avatar}.focus()`);
      await enterKey();
      await waitFor(A, 'card', isOpen('#member-card'));
      const bio = ['Plays the long campaign on Sundays', 'Keeps the server notes tidy', 'Knows the soundboard', 'Says hi to everyone who joins'].join('\n');
      try {
        await hostApi('theo', 'account', { op: 'set_profile', bio });
        await A.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
        await waitFor(A, 'bio shown', `${q('#member-card')}.textContent.includes('Says hi to everyone')`, 15000);
        await frames();
        const at = await A.evaluate(`(() => { const c = ${q('#member-card')}; const b = [...c.querySelectorAll('button')].find((x) => x.textContent === 'Message');
          return { open: c.matches(':popover-open'), button: b ? Math.round(b.getBoundingClientRect().bottom) : null, card: Math.round(c.getBoundingClientRect().bottom), top: Math.round(c.getBoundingClientRect().top), height: innerHeight }; })()`);
        check('an open member card that grows (a bio added elsewhere) is placed again: its actions stay on screen',
          at.open && at.button != null && at.button <= at.height && at.card <= at.height && at.top >= 0, JSON.stringify(at));
      } finally {
        await hostApi('theo', 'account', { op: 'set_profile', bio: '' });
        await A.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
        await A.evaluate(`(() => { const c = ${q('#member-card')}; if (c.matches(':popover-open')) c.hidePopover(); })()`);
      }
    });

    // Round 8, #4: every anchored surface opened with Enter: its trigger
    // says aria-expanded="true", focus is inside it and Tab and Shift Tab
    // move through its controls (the browser's Tab: past the end a popover
    // closes, checked in round 9); Esc closes it with focus back on the
    // trigger, aria-expanded="false".
    await item('anchored surfaces opened with Enter: aria-expanded, focus inside, Tab moves inside, Esc back to the trigger', async () => {
      await toGeneral();
      await say('jamie', ch.general, 'gneiss divider');
      const line = (await say('theo', ch.general, 'gneiss avatar line')).message;
      const pic = (await say('theo', ch.general, 'gneiss picture https://x.test/gneiss.gif')).message;
      await waitFor(A, 'picture', `!!${rowOf(pic)}?.querySelector('img.inline-media-preview.is-zoomable')?.complete && !!${rowOf(line)}?.querySelector(':scope > .is-clickable')`);
      const me = h.members.jamie.member_id;
      const surfaces = [
        ['composer Emoji', q('#emoji-btn'), '#emoji-popover'],
        ['composer GIF', q('#gif-btn'), '#gif-popover'],
        ['member card from the member list', `document.querySelector('#online-members [data-member-id="${me}"]')`, '#member-card'],
        ['member card from a message avatar', `${rowOf(line)}?.querySelector(':scope > .is-clickable')`, '#member-card'],
        ['lightbox from an image', `${rowOf(pic)}?.querySelector('img.inline-media-preview')`, '#image-lightbox'],
      ];
      for (const [label, trigger, box] of surfaces) {
        const r = { label };
        r.found = await A.evaluate(`!!${trigger}`);
        if (r.found) {
          await A.evaluate(`(() => { const t = ${trigger}; t.closest('#feed > .post')?.focus(); t.scrollIntoView({ block: 'center' }); t.focus(); })()`);
          await enterKey();
          await waitFor(A, label + ' open', isOpen(box), 8000).catch(() => {});
          r.open = await A.evaluate(isOpen(box));
          r.expanded = await A.evaluate(`${trigger}?.getAttribute('aria-expanded') ?? null`);
          r.inside = await A.evaluate(`${q(box)}.contains(document.activeElement)`);
          // Its controls after the focused one (Tab past them leaves it).
          const room = await A.evaluate(`(() => { const t = [...${q(box)}.querySelectorAll('button, a[href], textarea, input, select, [tabindex]')].filter((x) => x.tabIndex >= 0 && !x.disabled && x.checkVisibility());
            return t.length - (t.indexOf(document.activeElement) + 1); })()`);
          r.tabs = [];
          for (let i = 0; i < Math.min(3, room); i++) {
            await tabKey();
            r.tabs.push(await A.evaluate(`${q(box)}.contains(document.activeElement)`));
          }
          // Shift Tab back, from past its first control.
          if (await A.evaluate(`(() => { const t = [...${q(box)}.querySelectorAll('button, a[href], textarea, input, select, [tabindex]')].filter((x) => x.tabIndex >= 0 && !x.disabled && x.checkVisibility()); return t.indexOf(document.activeElement) > 0; })()`)) {
            await tabKey(true);
            r.tabs.push(await A.evaluate(`${q(box)}.contains(document.activeElement)`));
          }
          await press(A, 'Escape', 'Escape', 27);
          await frames();
          r.closed = !(await A.evaluate(isOpen(box)));
          r.back = await A.evaluate(`document.activeElement === ${trigger}`);
          r.after = await A.evaluate(`${trigger}?.getAttribute('aria-expanded') ?? null`);
        }
        check(`${label} opened with Enter: aria-expanded, focus inside, Tab moves inside, Esc back to the trigger`,
          r.found && r.open && r.expanded === 'true' && r.inside && r.tabs.every(Boolean) && r.closed && r.back && r.after === 'false', JSON.stringify(r));
        await A.evaluate(`(() => { const b = ${q(box)}; if (b.tagName === 'DIALOG') { if (b.open) b.close(); } else if (b.matches(':popover-open')) b.hidePopover(); })()`);
      }
    });

    // Round 8, #5: the lightbox opened with Enter on an inline image, then
    // the image removed by an edit elsewhere: focus goes by the fallback
    // order, the row's More (on a phone, its ⋯), never a quick reaction.
    await item('the lightbox closed by an edit that removes its image gives focus to the row’s More (⋯ on a phone), never a quick reaction', async () => {
      await toGeneral();
      const res = {};
      for (const phone of [false, true]) {
        const name = phone ? 'phone' : 'wide';
        // A touch phone: no hover, so the toolbar never shows; the ⋯ does.
        if (phone) {
          await size(A, 390, 844, true);
          await A.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
        }
        try {
          await say('jamie', ch.general, 'lumen divider ' + name);
          const pic = (await say('theo', ch.general, `lumen picture ${name} https://x.test/lumen-${name}.gif`)).message;
          const img = `${rowOf(pic)}?.querySelector('img.inline-media-preview.is-zoomable')`;
          await waitFor(A, 'picture', `!!${img}?.complete`, 8000);
          await A.evaluate(`(() => { const t = ${img}; t.scrollIntoView({ block: 'center' }); t.focus(); })()`);
          await enterKey();
          await waitFor(A, 'lightbox', isOpen('#image-lightbox'), 8000);
          await hostApi('theo', 'history', { op: 'edit_message', channel_id: ch.general, message_id: pic.message_id, body: `lumen picture ${name} without its image` });
          await waitFor(A, 'closed and redrawn', `!${isOpen('#image-lightbox')} && (${rowOf(pic)}?.textContent.includes('without its image') ?? false)`, 8000);
          await frames();
          res[name] = await A.evaluate(`({ touch: matchMedia('(hover: none)').matches, label: document.activeElement?.getAttribute('aria-label') ?? document.activeElement?.tagName ?? null, inRow: !!${rowOf(pic)}?.contains(document.activeElement),
            more: document.activeElement === ${rowOf(pic)}?.querySelector(${JSON.stringify(phone ? ':scope > .post-more' : ':scope > .hovbar [aria-label="More"]')}) })`);
        } finally {
          if (phone) {
            await A.send('Emulation.setTouchEmulationEnabled', { enabled: false });
            await size(A, 1440, 900);
          }
        }
      }
      check('the lightbox closed by an edit that removes its image gives focus to the row’s More (⋯ on a phone), never a quick reaction',
        res.wide?.more && res.wide.inRow && res.phone?.more && res.phone.inRow, JSON.stringify(res));
    });

    // Review round 9. Tab is the browser's; openers are found again by
    // their control key (`data-ctl`); a surface removed with what holds it
    // is closed first; focus never ends on the page body.
    const focusAt = `(() => { const a = document.activeElement; return a === document.body ? 'BODY' : !a ? null : (a.dataset?.ctl ?? a.id ?? '') + '|' + (a.getAttribute('aria-label') ?? a.textContent.trim().slice(0, 30)); })()`;
    const shut = (b, sel) => b.evaluate(`(() => { const x = ${q(sel)}; if (!x) return; if (x.tagName === 'DIALOG') { if (x.open) x.close(); } else if (x.matches(':popover-open')) x.hidePopover(); })()`);

    // Round 9, #1a: Tab with a native dropdown open (Settings, Voice &
    // sharing, Transmit opened from the keyboard): the browser's own
    // handling, exactly as on a bare page with the same dialog and select:
    // the dropdown closes, and focus moves on to the next control.
    const name1a = 'Tab with the Microphone dropdown open in Settings: as the browser does on a bare page, the dropdown closes and focus moves on';
    const dropdownTabs = async (b, sel, dialog) => {
      const send = async (k, code, vk, extra = {}) => {
        await b.send('Input.dispatchKeyEvent', { type: 'keyDown', key: k, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, ...extra });
        await b.send('Input.dispatchKeyEvent', { type: 'keyUp', key: k, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers: extra.modifiers ?? 0 });
      };
      await b.evaluate(`${sel}.focus()`);
      const value = await b.evaluate(`${sel}.value`);
      // Down opens it where the platform does; Alt Down (Windows) else.
      await send('ArrowDown', 'ArrowDown', 40);
      if (!(await b.evaluate(`${sel}.matches(':open')`))) {
        await b.evaluate(`${sel}.value = ${JSON.stringify(value)}; void 0`);
        await send('ArrowDown', 'ArrowDown', 40, { modifiers: 1 });
      }
      const r = { opened: await b.evaluate(`${sel}.matches(':open')`), tabs: [] };
      const next = `(() => { const all = [...${dialog}.querySelectorAll('button, a[href], textarea, input, select, [tabindex]')].filter((x) => x.tabIndex >= 0 && !x.disabled && x.checkVisibility()); return all[all.indexOf(${sel}) + 1]; })()`;
      await b.evaluate(`window.nextAfterSelect = ${next}; void 0`);
      for (let i = 0; i < 2; i++) {
        await send('Tab', 'Tab', 9);
        await framesOf(b);
        r.tabs.push(await b.evaluate(`({ open: ${sel}.matches(':open'), on: document.activeElement === ${sel} ? 'select' : document.activeElement === window.nextAfterSelect ? 'next' : (document.activeElement?.id || document.activeElement?.tagName) })`));
      }
      return r;
    };
    await item(name1a, async () => {
      const sel = q('#prefs-input');
      let app, bare;
      try {
        await A.evaluate(`${q('#open-settings')}.focus()`);
        await enterKey();
        await waitFor(A, 'settings', isOpen('#settings-editor'));
        await A.evaluate(`${q('#settings-editor [data-page=media]')}.click()`);
        await waitFor(A, 'voice page', `${sel}.checkVisibility()`);
        const value = await A.evaluate(`${sel}.value`);
        app = await dropdownTabs(A, sel, q('#settings-editor'));
        await A.evaluate(`${sel}.value = ${JSON.stringify(value)}; ${sel}.dispatchEvent(new Event('change', { bubbles: true })); void 0`);
      } finally {
        await shut(A, '#settings-editor');
      }
      // The same on a bare page: a modal dialog with a select and a button.
      const N = await launchBrowser({ label: 'search-bare', disableGpu: true });
      try {
        await size(N, 1440, 900);
        await N.navigate('data:text/html,' + encodeURIComponent('<!doctype html><dialog id=d><label>Transmit <select id=s><option value=open>Open mic<option value=ptt>Push to talk</select></label><button id=n>Next</button></dialog><script>d.showModal()</script>'));
        await waitFor(N, 'bare dialog', `!!document.getElementById('d')?.open`);
        bare = await dropdownTabs(N, q('#s'), q('#d'));
      } finally {
        await N.close().catch(() => {});
      }
      const same = JSON.stringify(app) === JSON.stringify(bare);
      check(name1a, app.opened && same && !app.tabs[0].open && app.tabs.some((t) => t.on === 'next'), JSON.stringify({ app, bare }));
    });

    // Round 9, #1b: Tab through the Emoji picker at 1440×900: the focused
    // emoji is always in view in the picker's scrolling grid.
    await item('Tab through the Emoji picker keeps every focused emoji in view', async () => {
      await toGeneral();
      await A.evaluate(`${q('#emoji-btn')}.focus()`);
      await enterKey();
      await waitFor(A, 'picker', isOpen('#emoji-popover'));
      const out = [];
      let tabs = 0;
      try {
        for (; tabs < 70; tabs++) {
          await tabKey();
          const r = await A.evaluate(`(() => { const a = document.activeElement, body = ${q('#emoji-popover .picker-body')};
            if (!body?.contains(a)) return { inside: false };
            const c = a.getBoundingClientRect(), v = body.getBoundingClientRect();
            return { inside: true, cell: a.title, seen: c.top >= v.top - 1 && c.bottom <= v.bottom + 1, scroll: Math.round(body.scrollTop) }; })()`);
          if (!r.inside) break;
          if (!r.seen) out.push({ tab: tabs + 1, ...r });
        }
      } finally {
        await shut(A, '#emoji-popover');
      }
      check('Tab through the Emoji picker keeps every focused emoji in view', tabs >= 60 && out.length === 0, JSON.stringify({ tabs, out: out.slice(0, 3) }));
    });

    // Round 9, #1c: Tab past the end of a popover closes it (light dismiss
    // by focus) and focus goes on where Tab took it, never the page body.
    await item('Tab past the end of a popover closes it and focus goes on, never the page body', async () => {
      await toGeneral();
      const me = h.members.jamie.member_id;
      const trigger = `document.querySelector('#online-members [data-member-id="${me}"]')`;
      await A.evaluate(`${trigger}.focus()`);
      await enterKey();
      await waitFor(A, 'card', isOpen('#member-card'));
      const steps = [];
      for (let i = 0; i < 6 && (await A.evaluate(isOpen('#member-card'))); i++) {
        await tabKey();
        await frames();
        steps.push(await A.evaluate(focusAt));
      }
      const r = await A.evaluate(`({ open: ${isOpen('#member-card')}, body: document.activeElement === document.body, inCard: ${q('#member-card')}.contains(document.activeElement), expanded: ${trigger}.getAttribute('aria-expanded') })`);
      await shut(A, '#member-card');
      check('Tab past the end of a popover closes it and focus goes on, never the page body', !r.open && !r.body && !r.inCard && r.expanded === 'false', JSON.stringify({ ...r, steps }));
    });

    // Round 9, #2: Theo's card open with focus on its volume slider, then
    // Theo renamed elsewhere: the card is drawn again, focus stays on the
    // slider (found by its key, the label says the new name).
    await item('an open member card redrawn by a rename keeps focus on its volume slider', async () => {
      await toGeneral();
      await say('jamie', ch.general, 'slate divider');
      const line = (await say('theo', ch.general, 'slate line from Theo')).message;
      const avatar = `${rowOf(line)}?.querySelector(':scope > .is-clickable')`;
      await waitFor(A, 'avatar', `!!${avatar}`);
      await A.evaluate(`${avatar}.focus()`);
      await enterKey();
      await waitFor(A, 'card', isOpen('#member-card'));
      const slider = `${q('#member-card')}.querySelector('.member-vol-slider')`;
      for (let i = 0; i < 8 && !(await A.evaluate(`document.activeElement === ${slider}`)); i++) await tabKey();
      const before = await A.evaluate(`document.activeElement === ${slider}`);
      try {
        await hostApi('theo', 'account', { op: 'set_profile', display_name: 'Theodore' });
        await A.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
        await waitFor(A, 'renamed', `${q('#member-card')}.textContent.includes('Theodore')`, 15000);
        await frames();
        const r = await A.evaluate(`({ open: ${isOpen('#member-card')}, onSlider: document.activeElement === ${slider}, label: document.activeElement?.getAttribute('aria-label') ?? null, body: document.activeElement === document.body })`);
        check('an open member card redrawn by a rename keeps focus on its volume slider', before && r.open && r.onSlider && !r.body, JSON.stringify({ before, ...r }));
      } finally {
        await hostApi('theo', 'account', { op: 'set_profile', display_name: 'Theo' });
        await A.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
        await shut(A, '#member-card');
        await waitFor(A, 'Theo again', `!${q('#feed')}.textContent.includes('Theodore')`, 15000).catch(() => {});
      }
    });

    // Round 9, #3 and #4: Jules on another device, with voice joining set
    // to "Choose devices before joining", and a private voice room he
    // reaches through a role.
    const den = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'r9-den', kind: 'voice', private: true })).channel_id;
    const { role_id: denRole } = await hostApi('jamie', 'account', { op: 'create_role', name: 'r9-den' });
    await hostApi('jamie', 'account', { op: 'assign_role', role_id: denRole, member_id: h.members.jules.member_id });
    await hostApi('jamie', 'account', { op: 'set_channel_overrides', channel_id: den, target_type: 'role', target_id: denRole, allow: ['view_channels'], deny: [] });
    const V = await launchBrowser({ label: 'search-V', disableGpu: true });
    browsers.push(V);
    await size(V, 1440, 900);
    await V.send('Page.addScriptToEvaluateOnNewDocument', { source: `try { localStorage.setItem('noise.web.media.v1', JSON.stringify({ joinMode: 'setup' })); } catch {}` });
    await V.send('Page.addScriptToEvaluateOnNewDocument', { source: `window.focusLog = []; addEventListener('focusin', (e) => { window.focusLog.push((e.target.dataset?.ctl ?? '') + '#' + (e.target.id || e.target.className)); if (window.focusLog.length > 30) window.focusLog.shift(); }, true);
      for (const t of ['beforetoggle', 'toggle']) addEventListener(t, (e) => { window.focusLog.push(t + ':' + e.newState + ':' + (e.target.id || e.target.className)); }, true);` });
    await V.navigate(h.signInUrl('jules'));
    await waitFor(V, 'V signed in', "!document.querySelector('#panes').hidden && !!document.querySelector('#channels button[data-id]') && !document.querySelector('#message').disabled", 30000);
    const vKey = async (k, code, vk, extra = {}) => {
      await V.send('Input.dispatchKeyEvent', { type: 'keyDown', key: k, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, ...extra });
      await V.send('Input.dispatchKeyEvent', { type: 'keyUp', key: k, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, modifiers: extra.modifiers ?? 0 });
    };
    const vEnter = () => vKey('Enter', 'Enter', 13, { text: '\r' });
    const vEsc = () => vKey('Escape', 'Escape', 27);
    const join = `document.querySelector('#voice-room-${den} [data-action=join-voice]')`;
    // Work package 7 replaced the setup dialog with the inline join prompt
    // (the numbered options in the stage).
    const setup = `document.querySelector('.join-prompt')`;
    const vRefresh = () => V.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");

    // #3a: the join prompt opened from the room's Join, the sidebar drawn
    // again meanwhile (a channel added elsewhere), then Esc: the prompt goes
    // and focus is on a control that is shown (the stage's Join again, work
    // package 7), never the page body.
    await item('Esc in the voice join prompt after the sidebar was drawn again leaves focus on a shown control, not the page body', async () => {
      await waitFor(V, 'den listed', `!!${join} && !${join}.disabled`, 30000);
      await V.evaluate(`${join}.focus(); window.firstJoin = ${join}; void 0`);
      await vEnter();
      await waitFor(V, 'setup open', `!!${setup}?.contains(document.activeElement)`, 8000);
      await hostApi('jamie', 'account', { op: 'create_channel', name: 'r9-redraw-' + process.pid, kind: 'text', private: false });
      await vRefresh();
      await waitFor(V, 'sidebar drawn again', `!!${join} && ${join} !== window.firstJoin && !${join}.disabled`, 15000);
      await vEsc();
      await waitFor(V, 'setup closed', `!${setup}`, 8000);
      await framesOf(V);
      const r = await V.evaluate(`({ body: document.activeElement === document.body, shown: !!document.activeElement?.checkVisibility?.(), inert: !!document.activeElement?.closest('[inert]'), at: ${focusAt}, html: document.activeElement?.outerHTML.slice(0, 300), log: window.focusLog })`);
      check('Esc in the voice join prompt after the sidebar was drawn again leaves focus on a shown control, not the page body', !r.body && r.shown && !r.inert, JSON.stringify(r));
    });

    // #4: in the room (listening), Voice controls open from the keyboard,
    // then the owner takes the room's access away: the call ends and its
    // controls go, closed: nothing says expanded, focus is not on the body.
    await item('Voice controls open when room access is revoked: closed as they go, no trigger left expanded, focus not on the page body', async () => {
      await waitFor(V, 'den listed', `!!${join} && !${join}.disabled`, 30000);
      await V.evaluate(`${join}.focus()`);
      await vEnter();
      await waitFor(V, 'setup open', `!!${setup}`, 8000);
      // Listen only, from the first-time card (W238).
      await V.evaluate(`${setup}.querySelector('[data-action=listen-only]').click()`);
      // On the call stage the sidebar's Voice controls are hidden: the dock's
      // device caret opens the same popover (work package 7).
      const vc = `[...document.querySelectorAll('[data-action=voice-controls], [data-action=input-device]')].find((x) => x.checkVisibility())`;
      await waitFor(V, 'in the room', `!!${vc}?.checkVisibility()`, 15000);
      const keys = await V.evaluate(`['[data-action=voice-controls]', '[data-action=open-soundboard]'].map((s) => { const x = document.querySelector(s); return x && { ctl: x.dataset.ctl ?? null, popup: x.getAttribute('aria-haspopup'), expanded: x.getAttribute('aria-expanded') }; })`);
      await V.evaluate(`${vc}.focus(); window.vcButton = ${vc}; window.focusLog = []; void 0`);
      await vEnter();
      await waitFor(V, 'voice controls open', `!!document.querySelector('.voice-popover:popover-open')`, 8000);
      await framesOf(V);
      const open = await V.evaluate(`({ expanded: window.vcButton.getAttribute('aria-expanded'), inside: document.querySelector('.voice-popover').contains(document.activeElement), at: ${focusAt}, log: window.focusLog.slice(), n: document.querySelectorAll('[data-action=voice-controls]').length, pops: [...document.querySelectorAll('.voice-popover')].map((p) => ({ open: p.matches(':popover-open'), tab: p.getAttribute('tabindex'), inert: !!p.closest('[inert]') })) })`);
      await hostApi('jamie', 'account', { op: 'set_channel_overrides', channel_id: den, target_type: 'role', target_id: denRole, allow: [], deny: [] });
      await vRefresh();
      await waitFor(V, 'call ended', `!window.vcButton.isConnected && !document.querySelector('.voice-popover')`, 20000);
      await framesOf(V);
      const r = await V.evaluate(`({ body: document.activeElement === document.body, at: ${focusAt}, left: window.vcButton.getAttribute('aria-expanded'), expanded: [...document.querySelectorAll('[aria-haspopup][aria-expanded="true"]')].map((x) => x.dataset.ctl ?? x.id ?? x.tagName) })`);
      check('Voice controls open when room access is revoked: closed as they go, no trigger left expanded, focus not on the page body',
        open.expanded === 'true' && open.inside && !r.body && r.left === 'false' && r.expanded.length === 0 && keys.every((k) => k?.ctl && k.popup === 'dialog' && k.expanded), JSON.stringify({ keys, open, ...r }));
    });

    // #3b: a session revoked while a message's More menu is open (the host
    // refuses this device's session, \`unauthenticated\`; the harness's own
    // session for Jules stays): the row and the composer go out of use;
    // focus goes to the visible primary action, "Sign in again", never the
    // page body.
    await item('a session revoked while a message’s More menu is open: focus goes to Sign in again, never the page body', async () => {
      await V.evaluate(`${q(`#channels button[data-id="${ch.general}"]`)}.click()`);
      await waitFor(V, 'V in general', channelIs('general'));
      const line = (await say('theo', ch.general, 'mica line before the lock')).message;
      await waitFor(V, 'row', `!!${rowOf(line)}`);
      await V.evaluate(`(() => { const r = ${rowOf(line)}; r.focus(); r.querySelector('.hovbar [aria-label=More]').focus(); })()`);
      await vEnter();
      await waitFor(V, 'More open', isOpen('#message-menu'), 8000);
      const vNet = await intercept(V);
      try {
        vNet.refuse(() => true, 'unauthenticated');
        await vRefresh();
        await waitFor(V, 'locked', `${q('#session-banner')}?.hidden === false`, 20000);
      } finally {
        await vNet.stop().catch(() => {});
      }
      await framesOf(V);
      const r = await V.evaluate(`({ body: document.activeElement === document.body, signIn: document.activeElement?.textContent.trim() === 'Sign in again', composer: ${q('#message')}.disabled, at: ${focusAt} })`);
      check('a session revoked while a message’s More menu is open: focus goes to Sign in again, never the page body', r.signIn && !r.body && r.composer, JSON.stringify(r));
    });
    await V.close().catch(() => {});
    browsers.splice(browsers.indexOf(V), 1);

    // Round 9, #5: every trigger in the WP5 surface table carries its control
    // key, aria-haspopup and aria-expanded; opened from the keyboard (or by
    // its context menu), it alone says expanded; Esc gives focus back to it.
    await item('every trigger in the surface table: control key, popup state; opened, it alone says expanded; Esc back to it', async () => {
      await toGeneral();
      await say('jamie', ch.general, 'pumice divider');
      const pic = (await say('theo', ch.general, 'pumice picture https://x.test/pumice.gif')).message;
      await waitFor(A, 'picture', `!!${rowOf(pic)}?.querySelector('img.inline-media-preview.is-zoomable')?.complete`, 8000);
      const me = h.members.jamie.member_id;
      const row = rowOf(pic);
      // [label, trigger, surface, how]: Enter, or its context menu (right click).
      const table = [
        ['row More', `${row}.querySelector('.hovbar [aria-label=More]')`, '#message-menu', 'enter'],
        ['row Add reaction', `${row}.querySelector('.hovbar [aria-label="Add reaction"]')`, '#emoji-popover', 'enter'],
        ['row avatar', `${row}.querySelector(':scope > .is-clickable')`, '#member-card', 'enter'],
        ['row author name', `${row}.querySelector('.post-who')`, '#member-card', 'enter'],
        ['inline image', `${row}.querySelector('img.inline-media-preview')`, '#image-lightbox', 'enter'],
        ['header Notification settings', q('#head-notifications'), '#notify-menu', 'enter'],
        ['channel row (context menu)', q(`#channels button[data-id="${ch.general}"]`), '#notify-menu', 'context'],
        ['server title', q('#server-actions'), '#server-menu', 'enter'],
        ['rail tile', q('#server-list .server-mark.current'), '#server-menu', 'enter'],
        ['rail tile (context menu)', q('#server-list .server-mark.current'), '#server-menu', 'context'],
        ['member list row', `document.querySelector('#online-members [data-member-id="${me}"]')`, '#member-card', 'enter'],
        ['composer Emoji', q('#emoji-btn'), '#emoji-popover', 'enter'],
        ['composer GIF', q('#gif-btn'), '#gif-popover', 'enter'],
        ['Settings', q('#open-settings'), '#settings-editor', 'enter'],
        ['Add a server', q('#add-server'), '#server-picker', 'enter'],
        ['sidebar Invite people', q('#side-invite'), '#invite-editor', 'enter'],
      ];
      const fails = [];
      for (const [label, trigger, box, how] of table) {
        if (label === 'header Notification settings') {
          await hostApi('jamie', 'history', { op:'set_notifications', channel_id:ch.general, mute:{ minutes:15 } });
          await waitFor(A, 'muted channel bell', `${trigger}.checkVisibility()`);
        }
        const r = { label };
        await A.evaluate(`${trigger}?.closest('#feed > .post')?.focus()`);
        r.found = await A.evaluate(`!!${trigger}?.checkVisibility()`);
        if (!r.found) { fails.push(r); continue; }
        r.attrs = await A.evaluate(`(() => { const t = ${trigger}; return { ctl: t.dataset.ctl ?? null, popup: t.getAttribute('aria-haspopup'), expanded: t.getAttribute('aria-expanded') }; })()`);
        await A.evaluate(`(() => { const t = ${trigger}; t.closest('#feed > .post')?.focus(); t.scrollIntoView({ block: 'center' }); t.focus(); })()`);
        if (how === 'enter') await enterKey();
        else {
          const at = await A.evaluate(`(() => { const c = ${trigger}.getBoundingClientRect(); return { x: c.left + c.width / 2, y: c.top + c.height / 2 }; })()`);
          for (const type of ['mousePressed', 'mouseReleased']) await A.send('Input.dispatchMouseEvent', { type, x: at.x, y: at.y, button: 'right', buttons: type === 'mousePressed' ? 2 : 0, clickCount: 1 });
        }
        await waitFor(A, label + ' open', isOpen(box), 8000).catch(() => {});
        r.open = await A.evaluate(isOpen(box));
        r.alone = await A.evaluate(`(() => { const on = [...document.querySelectorAll('[aria-haspopup][aria-expanded="true"]')]; return on.length === 1 && on[0] === ${trigger}; })()`);
        r.on = await A.evaluate(`[...document.querySelectorAll('[aria-haspopup][aria-expanded="true"]')].map((x) => x.dataset.ctl ?? x.id ?? x.className)`);
        await press(A, 'Escape', 'Escape', 27);
        await frames();
        r.closed = !(await A.evaluate(isOpen(box)));
        r.back = await A.evaluate(`document.activeElement === ${trigger}`);
        r.after = await A.evaluate(`${trigger}.getAttribute('aria-expanded')`);
        await shut(A, box);
        if (label === 'header Notification settings') {
          await hostApi('jamie', 'history', { op:'set_notifications', channel_id:ch.general, mute:'off' });
          await waitFor(A, 'unmuted channel hides the bell', `!${trigger}.checkVisibility()`);
        }
        if (!(r.attrs.ctl && r.attrs.popup && r.attrs.expanded && r.open && r.alone && r.closed && r.back && r.after === 'false')) fails.push(r);
      }
      check('every trigger in the surface table: control key, popup state; opened, it alone says expanded; Esc back to it', fails.length === 0, JSON.stringify(fails));
    });

    // Round 9, #5 at phone width: More, then Notification settings (a menu
    // item that opens the notification menu, under More): the item says so;
    // the menu open, More says expanded; Esc gives focus back to More.
    await item('phone width: More’s Notification settings item has popup state; the menu it opens goes back to More', async () => {
      await toGeneral();
      await size(A, 390, 844, true);
      try {
        await waitFor(A, 'More shown', `${q('#head-more')}.checkVisibility()`);
        await A.evaluate(`${q('#head-more')}.focus()`);
        await enterKey();
        await waitFor(A, 'head menu', isOpen('#head-menu'));
        const itemSel = `[...${q('#head-menu')}.querySelectorAll('[role=menuitem]')].find((x) => x.textContent.includes('Notification settings'))`;
        const attrs = await A.evaluate(`(() => { const x = ${itemSel}; return x && { ctl: x.dataset.ctl ?? null, popup: x.getAttribute('aria-haspopup'), expanded: x.getAttribute('aria-expanded') }; })()`);
        await A.evaluate(`${itemSel}.focus()`);
        await enterKey();
        await waitFor(A, 'notification menu', isOpen('#notify-menu'), 8000);
        const open = await A.evaluate(`({ more: ${q('#head-more')}.getAttribute('aria-expanded'), on: [...document.querySelectorAll('[aria-haspopup][aria-expanded="true"]')].length })`);
        await press(A, 'Escape', 'Escape', 27);
        await frames();
        const r = await A.evaluate(`({ closed: !${isOpen('#notify-menu')}, back: document.activeElement === ${q('#head-more')}, more: ${q('#head-more')}.getAttribute('aria-expanded') })`);
        check('phone width: More’s Notification settings item has popup state; the menu it opens goes back to More',
          !!attrs?.ctl && attrs.popup === 'menu' && attrs.expanded === 'false' && open.more === 'true' && open.on === 1 && r.closed && r.back && r.more === 'false', JSON.stringify({ attrs, open, ...r }));
      } finally {
        await shut(A, '#notify-menu');
        await shut(A, '#head-menu');
        await size(A, 1440, 900);
      }
    });

    // Review round 10. Keys as the keyboard sends them, from wherever focus
    // is; where focus is, after every step.
    const where = `(() => { const a = document.activeElement; if (!a || a === document.body) return 'BODY';
      const row = a.closest('#feed > [data-seq]'); if (row && a === row) return 'row:' + row.dataset.seq;
      return (a.id || a.dataset?.ctl || a.getAttribute('aria-label') || a.textContent.trim().slice(0, 20) || a.tagName) + (${q('#search-pane')}.contains(a) ? ' (sheet)' : ''); })()`;
    const ctrlFKey = () => keyDown('f', 'KeyF', 70, { modifiers: 2 });
    const downKey = () => keyDown('ArrowDown', 'ArrowDown', 40);
    // The field emptied by keys (Ctrl A, Backspace; Backspace at its start
    // takes the chips), then `text` typed.
    const typeKeys = async (text) => {
      await keyDown('a', 'KeyA', 65, { modifiers: 2 });
      await keyDown('Backspace', 'Backspace', 8);
      for (let i = 0; i < 8 && (await A.evaluate(`document.querySelectorAll('#search-pane .fchip:not(.add)').length`)); i++) await keyDown('Backspace', 'Backspace', 8);
      await A.send('Input.insertText', { text });
    };

    // Round 10, #1: phone Search by the keyboard alone. ↓ takes focus with
    // the result into context (the bar), ↓ goes on there, Enter closes
    // Search and stays at the result; with the sheet back (Results), Tab
    // and Shift Tab stay in the sheet: what it covers is inert.
    const name1 = 'phone Search by keys: ↓ takes focus to the result in context, ↓ goes on, Enter stays there; Tab and Shift Tab stay in the sheet';
    await item(name1, async () => {
      await toGeneral();
      await size(A, 390, 844, true);
      const steps = [];
      const at = async (label) => { await frames(); const a = await A.evaluate(where); steps.push(label + ' → ' + a); return a; };
      let ok = true;
      const want = (cond) => { if (!cond) ok = false; };
      // A wait that fails the check (with the steps so far) instead of ending it.
      const soft = (label, js) => waitFor(A, label, js, 8000).then(() => true, () => { steps.push('no ' + label); ok = false; return false; });
      try {
        await waitFor(A, 'phone', "document.body.dataset.layout === 'phone'");
        await A.evaluate(`${q('#message')}.focus()`);
        await ctrlFKey();
        await waitFor(A, 'open', `document.body.dataset.search === 'open'`);
        want((await at('Ctrl F')) === 'search-input (sheet)');
        await typeKeys('stutter');
        await waitFor(A, 'results', `${settled} && document.querySelectorAll('#search-pane .rcard').length >= 2 && !document.querySelector('#search-pane .fchip:not(.add)')`);
        want((await at('typed')) === 'search-input (sheet)');
        await downKey();
        await soft('result 1 in context', `document.body.dataset.searchView === 'feed' && !!${jumped} && ${q('#search-ctxbar .cx-t')}.textContent.startsWith('1 of ')`);
        want((await at('↓')) === 'search-ctxbar');
        await downKey();
        await soft('result 2 in context', `${q('#search-ctxbar .cx-t')}.textContent.startsWith('2 of ') && !!${jumped}`);
        want((await at('↓ again')) === 'search-ctxbar');
        const seq = await A.evaluate(`${jumped}?.dataset.seq ?? null`);
        await enterKey();
        await soft('closed at the result', `document.body.dataset.search !== 'open'`);
        want((await at('Enter')) === 'row:' + seq);
        // Again, then back to the results, and round the sheet by Tab.
        await ctrlFKey();
        await soft('open again', `document.body.dataset.search === 'open' && ${settled} && document.querySelectorAll('#search-pane .rcard').length >= 2`);
        want((await at('Ctrl F again')) === 'search-input (sheet)');
        await downKey();
        await soft('in context again', `document.body.dataset.searchView === 'feed' && !!${jumped}`);
        want((await at('↓')) === 'search-ctxbar');
        await tabKey();
        want(['Results', 'search:bar-results'].includes(await at('Tab')));
        await enterKey();
        await soft('sheet back', `document.body.dataset.searchView === undefined && getComputedStyle(${q('#search-pane')}).display !== 'none'`);
        want((await at('Enter on Results')) === 'search-input (sheet)');
        for (let i = 1; i <= 3; i++) want((await (async () => { await tabKey(true); return at('Shift Tab ' + i); })()).endsWith('(sheet)'));
        for (let i = 1; i <= 8; i++) want((await (async () => { await tabKey(); return at('Tab ' + i); })()).endsWith('(sheet)'));
        const covered = await A.evaluate(`['#channel-head', '#stage-split', '#statusline'].map((s) => !!document.querySelector(s).closest('[inert]'))`);
        want(covered.every(Boolean));
        await keyDown('Escape', 'Escape', 27);
        await soft('closed', `document.body.dataset.search !== 'open'`);
        const after = await A.evaluate(`({ at: ${where}, inert: [...document.querySelectorAll('[inert]')].map((x) => x.id || x.className) })`);
        steps.push('Esc → ' + after.at);
        want(after.at !== 'BODY' && after.inert.length === 0);
        check(name1, ok, JSON.stringify({ steps, covered, inert: after.inert }));
      } finally {
        if (await A.evaluate(`document.body.dataset.search === 'open'`)) await searchKey(A, 'Escape');
        await size(A, 1440, 900);
        await waitFor(A, 'wide again', "document.body.dataset.layout === 'wide'");
      }
    });

    // Round 10, #2: Tab out of the GIF picker past the end of the page's
    // Tab order (no related target): it closes, the GIF button no longer
    // says expanded, and focus is not left on the page body.
    const name2 = 'phone: Tab out of the GIF picker past the page’s last control closes it; GIF no longer expanded; focus not on the page body';
    await item(name2, async () => {
      await toGeneral();
      await size(A, 390, 844, true);
      try {
        await waitFor(A, 'phone', "document.body.dataset.layout === 'phone'");
        await A.evaluate(`(() => { const m = ${q('#message')}; m.value = ''; m.dispatchEvent(new Event('input', { bubbles: true })); ${q('#gif-btn')}.focus(); })()`);
        await enterKey();
        await waitFor(A, 'GIF picker', isOpen('#gif-popover'));
        const steps = [];
        let left = null;
        for (let i = 0; i < 80; i++) {
          await tabKey();
          await frames();
          const r = await A.evaluate(`({ at: ${where}, open: ${isOpen('#gif-popover')}, inside: ${q('#gif-popover')}.contains(document.activeElement) })`);
          if (!r.inside) { left = r; steps.push(r.at); break; }
        }
        await frames();
        const r = await A.evaluate(`({ open: ${isOpen('#gif-popover')}, expanded: ${q('#gif-btn')}.getAttribute('aria-expanded'), at: ${where} })`);
        check(name2, !!left && !r.open && r.expanded === 'false' && r.at !== 'BODY', JSON.stringify({ left, ...r, steps }));
      } finally {
        await shut(A, '#gif-popover');
        await size(A, 1440, 900);
        await waitFor(A, 'wide again', "document.body.dataset.layout === 'wide'");
      }
    });

    // Round 10, #3: #general's notification menu open from its row (by the
    // keyboard: placed under the row), the sidebar drawn again (a channel
    // added elsewhere), then Mute #general: the row drawn now says
    // expanded, the old one not, and the durations stay under the row.
    const name3 = 'a channel’s notification menu across a sidebar redraw: the row drawn now says expanded (the old one not), the durations stay under it';
    await item(name3, async () => {
      await toGeneral();
      const rowSel = q(`#channels button[data-id="${ch.general}"]`);
      // The owner's row menu carries the channel-management items: the window
      // is made tall enough for it to sit under the row.
      await size(A, 1440, 1200);
      try {
        await A.evaluate(`(() => { const r = ${rowSel}; window.r10row = r; r.focus(); r.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })); })()`);
        await waitFor(A, 'notification menu', isOpen('#notify-menu'));
        // Where it is placed (its style, not its rect: it animates in).
        const place = `(() => { const m = ${q('#notify-menu')}, r = ${rowSel}.getBoundingClientRect(), top = parseFloat(m.style.top); return { top: Math.round(top), left: Math.round(parseFloat(m.style.left)), under: Math.round(top - r.bottom) }; })()`;
        const before = await A.evaluate(place);
        await hostApi('jamie', 'account', { op: 'create_channel', name: 'r10-redraw-' + process.pid, kind: 'text', private: false });
        await A.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
        await waitFor(A, 'sidebar drawn again', `!!${rowSel} && ${rowSel} !== window.r10row && [...document.querySelectorAll('#channels button')].some((b) => b.textContent.includes('r10-redraw'))`, 15000);
        await frames();
        const redrawn = await A.evaluate(`({ now: ${rowSel}.getAttribute('aria-expanded'), old: window.r10row.getAttribute('aria-expanded'), open: ${isOpen('#notify-menu')} })`);
        await A.evaluate(`[...${q('#notify-menu')}.querySelectorAll('button')].find((b) => b.dataset.key === 'mute' && b.textContent.trim() === 'Mute').focus()`);
        await enterKey();
        await waitFor(A, 'durations', `${q('#notify-menu strong')}?.textContent === 'Mute #general'`);
        await frames();
        const mute = await A.evaluate(place);
        const after = await A.evaluate(`({ now: ${rowSel}.getAttribute('aria-expanded'), old: window.r10row.getAttribute('aria-expanded') })`);
        check(name3, redrawn.open && redrawn.now === 'true' && redrawn.old === 'false' && after.now === 'true' && Math.abs(mute.under - before.under) <= 2 && mute.top > 8,
          JSON.stringify({ before, redrawn, mute, after }));
      } finally {
        await shut(A, '#notify-menu');
        await size(A, 1440, 900);
      }
    });

    // Round 10, #4: the popup audit's handoffs. More → Notification settings
    // (phone): More controls the notification menu while it is open, its
    // own menu again after. Your member card → Edit profile: a navigation
    // away; the card closes, its row says collapsed while Settings is open
    // and after. Server menu → Invite people: the server title does not
    // announce the dialog.
    const name4 = 'popup handoffs: More → Notification settings controls the menu it hands over to; Edit profile and Invite people leave no trigger expanded';
    await item(name4, async () => {
      await toGeneral();
      const expanded = `[...document.querySelectorAll('[aria-haspopup][aria-expanded="true"]')].map((x) => x.dataset.ctl ?? x.id ?? x.className)`;
      const out = {};
      await size(A, 390, 844, true);
      try {
        await waitFor(A, 'More shown', `${q('#head-more')}.checkVisibility()`);
        await A.evaluate(`${q('#head-more')}.focus()`);
        await enterKey();
        await waitFor(A, 'head menu', isOpen('#head-menu'));
        await A.evaluate(`[...${q('#head-menu')}.querySelectorAll('[role=menuitem]')].find((x) => x.textContent.includes('Notification settings')).focus()`);
        await enterKey();
        await waitFor(A, 'notification menu', isOpen('#notify-menu'), 8000);
        out.more = await A.evaluate(`({ expanded: ${q('#head-more')}.getAttribute('aria-expanded'), controls: ${q('#head-more')}.getAttribute('aria-controls'), headMenu: ${isOpen('#head-menu')}, on: ${expanded} })`);
        await press(A, 'Escape', 'Escape', 27);
        await frames();
        out.moreAfter = await A.evaluate(`({ expanded: ${q('#head-more')}.getAttribute('aria-expanded'), controls: ${q('#head-more')}.getAttribute('aria-controls'), back: document.activeElement === ${q('#head-more')} })`);
      } finally {
        await shut(A, '#notify-menu');
        await shut(A, '#head-menu');
        await size(A, 1440, 900);
        await waitFor(A, 'wide again', "document.body.dataset.layout === 'wide'");
      }
      const me = h.members.jamie.member_id;
      const mine = `document.querySelector('#online-members [data-member-id="${me}"]')`;
      try {
        await A.evaluate(`${mine}.focus()`);
        await enterKey();
        await waitFor(A, 'card', isOpen('#member-card'));
        await A.evaluate(`[...${q('#member-card')}.querySelectorAll('button')].find((b) => b.textContent.trim() === 'Edit profile').focus()`);
        await enterKey();
        await waitFor(A, 'settings', isOpen('#settings-editor'), 8000);
        await frames();
        out.edit = await A.evaluate(`({ card: ${isOpen('#member-card')}, row: ${mine}.getAttribute('aria-expanded'), on: ${expanded} })`);
        await press(A, 'Escape', 'Escape', 27);
        await waitFor(A, 'settings closed', `!${isOpen('#settings-editor')}`, 8000);
        await frames();
        out.editAfter = await A.evaluate(`({ row: ${mine}.getAttribute('aria-expanded'), back: document.activeElement === ${mine}, at: ${where} })`);
      } finally {
        await shut(A, '#settings-editor');
        await shut(A, '#member-card');
      }
      try {
        await A.evaluate(`${q('#server-actions')}.focus()`);
        await enterKey();
        await waitFor(A, 'server menu', isOpen('#server-menu'));
        const inv = `[...${q('#server-menu')}.querySelectorAll('button')].find((b) => /invite/i.test(b.textContent))`;
        out.invite = { item: await A.evaluate(`!!${inv}`) };
        if (out.invite.item) {
          await A.evaluate(`${inv}.focus()`);
          await enterKey();
          await waitFor(A, 'invite dialog', isOpen('#invite-editor'), 8000);
          await frames();
          out.invite.on = await A.evaluate(expanded);
          out.invite.menu = await A.evaluate(isOpen('#server-menu'));
        }
      } finally {
        await shut(A, '#invite-editor');
        await shut(A, '#server-menu');
      }
      check(name4, out.more?.expanded === 'true' && out.more.controls === 'notify-menu' && !out.more.headMenu && out.more.on.length === 1
        && out.moreAfter?.expanded === 'false' && out.moreAfter.controls === 'head-menu' && out.moreAfter.back
        && out.edit && !out.edit.card && out.edit.row === 'false' && out.edit.on.length === 0 && out.editAfter?.row === 'false' && out.editAfter.back
        && out.invite?.item && out.invite.on.length === 0 && !out.invite.menu, JSON.stringify(out));
    });

    // Round 10, #5: In view while the hit is on screen in the feed, not
    // while it is scrolled out of it (820×560).
    const name5 = 'In view follows the hit on screen: gone when the feed is scrolled away from it, back when it is in view again';
    await item(name5, async () => {
      await toGeneral();
      await size(A, 820, 560);
      try {
        await waitFor(A, 'compact', "document.body.dataset.layout === 'compact'");
        await ctrlF(A);
        await type(A, 'stutter');
        await searchKey(A, 'Enter');
        await waitFor(A, 'results', cardWith('config that fixed'));
        await A.evaluate(`[...document.querySelectorAll('#search-pane .rcard')].find((c) => c.textContent.includes('config that fixed')).click()`);
        await waitFor(A, 'shown, in view', `${jumped}?.textContent.includes('config that fixed') && !!${q('#search-pane .rcard.on .inview')}`);
        const tag = `!!${q('#search-pane .rcard.on .inview')}`;
        // The hit's row (its blue edge fades; the row stays).
        const hit = `document.querySelector('#feed > [data-seq="' + ${await A.evaluate(`${jumped}.dataset.seq`)} + '"]')`;
        // The reader scrolls away (a wheel: only input lets the held result
        // go, ruling R3; an image landing later places it again otherwise).
        await A.evaluate(`(() => { const f = ${q('#feed')}; f.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: -120 })); f.scrollTop = 0; f.dispatchEvent(new Event('scroll')); })()`);
        const away = await until('In view gone', async () => !(await A.evaluate(tag)), 3000).then(() => true, () => false);
        const geo = await A.evaluate(`(() => { const r = ${hit}?.getBoundingClientRect(), f = ${q('#feed')}.getBoundingClientRect(); return r && { hit: Math.round(r.top), feedEnd: Math.round(f.bottom) }; })()`);
        await A.evaluate(`${hit}?.scrollIntoView({ block: 'center' })`);
        const back = await until('In view back', () => A.evaluate(tag), 3000).then(() => true, () => false);
        check(name5, away && back, JSON.stringify({ away, back, geo }));
      } finally {
        if (await A.evaluate(`document.body.dataset.search === 'open'`)) await searchKey(A, 'Escape');
        await size(A, 1440, 900);
        await waitFor(A, 'wide again', "document.body.dataset.layout === 'wide'");
      }
    });

    // Round 10, #6: result cards as in the mockup (its first card: the prose
    // with the match marked, "code block · 3 lines", 81 px), and at 820 px
    // the field under the results heading and the bar's keys.
    // Rewritten in round 19 (ruling R1): the card's words are the host's
    // excerpt as it is (here the prose, then the code the excerpt holds),
    // its marks the host's; the metadata line still names the code.
    const name6 = 'result cards preserve the host’s excerpt, marks and code label. At 820 px the field stays in results and the bar keeps its keys';
    await item(name6, async () => {
      await toGeneral();
      const out = {};
      // Like the mockup's first card: a line of prose, then 3 lines of code
      // (the seed's own config may have left this device's cache by now).
      await say('jules', ch.general, 'vermilion fix for anyone on dual GPU:\n```toml\n# Settings → Streaming\ncodec = "auto"\nfps   = 60\n```');
      await waitFor(A, 'kept here', `!!${post('vermilion fix')}`);
      const card = `[...document.querySelectorAll('#search-pane .rcard')].find((c) => c.textContent.includes('vermilion fix'))`;
      const clear = async () => {
        await type(A, '');
        for (let i = 0; i < 8 && (await A.evaluate(`document.querySelectorAll('#search-pane .fchip:not(.add)').length`)); i++) await searchKey(A, 'Backspace');
      };
      const run = async () => {
        await ctrlF(A);
        await clear();
        await type(A, 'from:Jules ');
        await type(A, 'has:code ');
        await type(A, 'vermilion');
        await searchKey(A, 'Enter');
        await waitFor(A, 'the card', `${cardWith('vermilion fix')} && document.querySelectorAll('#search-pane .fchip:not(.add)').length === 2 && (${card}?.querySelector('.sst')?.textContent.includes(' · ') ?? false)`, 8000).catch(() => {});
        await frames();
        return A.evaluate(`(() => { const c = ${card}; return { txt: c.querySelector('.txt').textContent, code: c.querySelector('.txt').classList.contains('is-code'), marks: [...c.querySelectorAll('.txt mark')].map((m) => m.textContent), sst: c.querySelector('.sst')?.textContent ?? null, h: Math.round(c.getBoundingClientRect().height) }; })()`);
      };
      try {
        out.wide = await run();
        await searchKey(A, 'Escape');
        await waitFor(A, 'closed', `document.body.dataset.search !== 'open'`);
        await size(A, 820, 560);
        await waitFor(A, 'compact', "document.body.dataset.layout === 'compact'");
        out.compact = await run();
        await A.evaluate(`${card}.click()`);
        await waitFor(A, 'shown', `${jumped}?.textContent.includes('vermilion fix') && !${q('#search-ctxbar')}.hidden`);
        const compactBar = () => A.evaluate(`({ inPane: !!document.querySelector('.res-box .search-box.is-active'), keys: [...${q('#search-ctxbar')}.querySelectorAll('.cx-k')].filter((k) => k.checkVisibility()).map((k) => k.textContent.trim()) })`);
        out.hintsOff = await compactBar();
        await showHints(A, true);
        await frames();
        out.compactBar = await compactBar();
      } finally {
        await showHints(A, false);
        // The chips go (the query is kept for the next search).
        if (await A.evaluate(`document.body.dataset.search !== 'open'`)) await ctrlF(A);
        await clear();
        if (await A.evaluate(`document.body.dataset.search === 'open'`)) await searchKey(A, 'Escape');
        await size(A, 1440, 900);
        await waitFor(A, 'wide again', "document.body.dataset.layout === 'wide'");
      }
      const prose = 'vermilion fix for anyone on dual GPU:';
      // The mockup's card: one line of prose (the line of the host's first
      // mark, R1b), no code, 81 px (±2).
      check(name6, out.wide.txt === prose && !out.wide.code && out.wide.marks.join() === 'vermilion' && out.wide.sst === 'code block · 3 lines' && out.wide.h <= 83
        && out.compact.txt === prose && out.compact.sst === 'code block · 3 lines'
        && out.hintsOff.keys.length === 0 && out.compactBar.inPane && out.compactBar.keys.length === 2 && out.compactBar.keys[0] === '↓ next result' && out.compactBar.keys[1].startsWith('Esc back to your place'),
        JSON.stringify(out));
    });

    // Review round 11. Keys as the keyboard sends them where focus matters;
    // where focus is, after every step (a control by its key).
    const ctlAt = (b = A) => b.evaluate(`(() => { const a = document.activeElement; if (!a || a === document.body) return 'BODY'; return a.dataset?.ctl || a.id || a.getAttribute('aria-label') || a.tagName; })()`);
    const softWait = (b, label, js, ms = 8000) => waitFor(b, label, js, ms).then(() => true, () => false);
    // Search open with an empty query: no words, no chips, and the results
    // gone (the empty query has run: the same words typed next are a fresh
    // search, not the same one asked for again).
    const freshQuery = async () => {
      if (await A.evaluate(`document.body.dataset.search !== 'open'`)) await ctrlF(A);
      await type(A, '');
      for (let i = 0; i < 8 && (await A.evaluate(`document.querySelectorAll('#search-pane .fchip:not(.add)').length`)); i++) await searchKey(A, 'Backspace');
      await waitFor(A, 'results cleared', `!document.querySelector('#search-pane .rcard')`, 5000);
    };
    // The page's store (offline.mjs), called with `s`.
    const storeCall = async (b, body) => {
      const proto = (await b.send('Runtime.evaluate', { expression: "import(new URL('../offline.mjs', document.querySelector('script[src*=app]').src).href).then((m) => m.NoiseOffline.prototype)", awaitPromise: true })).result;
      const { objects } = await b.send('Runtime.queryObjects', { prototypeObjectId: proto.objectId });
      const { result } = await b.send('Runtime.callFunctionOn', { objectId: objects.objectId, awaitPromise: true, returnByValue: true,
        functionDeclaration: `async function () { const s = this[this.length - 1]; ${body} }` });
      return result.value;
    };
    const rowsOf = (b, c) => idb(b, `async (db) => {
      const rows = await new Promise((res) => { const r = db.transaction(['messages']).objectStore('messages').getAll(); r.onsuccess = () => res(r.result); });
      return rows.filter((m) => m.c === ${c}).map((m) => ({ seq: m.seq, bytes: m.metadataBytes, at: m.created_at_ms })).sort((x, y) => x.seq - y.seq);
    }`);

    // Round 11, #1: a clock rollback (a later seq dated before the rest) and
    // a cache trim: each channel is trimmed from its old end by seq, so no
    // hole; the hit opens in context. (As Rik, on a device of his own.)
    const R = await open('R', 'rik');
    const ochre = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'ochre-' + process.pid, kind: 'text', private: false })).channel_id;
    await waitFor(R, 'ochre listed', `!!${q(`#channels button[data-id="${ochre}"]`)}`, 15000);
    await click(R, `#channels button[data-id="${ochre}"]`);
    const name7 = 'a clock rollback (a later seq dated before the rest) and a cache trim: no hole in the channel’s kept rows, and the hit opens in context';
    await item(name7, async () => {
      const msgs = [];
      for (const t of ['ochre first line', 'ochre middle marker', 'ochre last line']) msgs.push((await say('theo', ochre, t)).message);
      await until('ochre kept', async () => (await Promise.all(msgs.map((m) => stored(R, ochre, m.seq)))).every(Boolean), 15000);
      // The host's clock went back for the middle one.
      await idb(R, `async (db) => {
        const tx = db.transaction(['messages'], 'readwrite'), st = tx.objectStore('messages');
        const rows = await new Promise((res) => { const r = st.getAll(); r.onsuccess = () => res(r.result); });
        for (const m of rows) if (m.c === ${ochre} && m.seq === ${msgs[1].seq}) st.put({ ...m, created_at_ms: 1000 });
        await new Promise((res) => { tx.oncomplete = res; });
      }`);
      // A limit that frees one row's text: the text of all kept now, less the middle row's.
      const all = await idb(R, `async (db) => { const rows = await new Promise((res) => { const r = db.transaction(['messages']).objectStore('messages').getAll(); r.onsuccess = () => res(r.result); }); return rows.reduce((n, m) => n + m.metadataBytes, 0); }`);
      const middle = (await rowsOf(R, ochre)).find((r) => r.seq === msgs[1].seq);
      const out = {};
      try {
        await storeCall(R, `await s.setBudget(${all - middle.bytes}); return true;`);
        const kept = (await rowsOf(R, ochre)).map((r) => r.seq);
        const mine = msgs.map((m) => kept.includes(m.seq));
        // What is kept of the three is a run up to the newest.
        out.kept = mine;
        out.noHole = mine.every((k, i) => !k || mine.slice(i).every(Boolean));
        await ctrlF(R);
        await type(R, 'ochre middle');
        await searchKey(R, 'Enter');
        await waitFor(R, 'ochre found', cardWith('ochre middle'), 10000);
        await searchKey(R, 'ArrowDown');
        out.shown = await softWait(R, 'in context', `(${jumped}?.textContent.includes('ochre middle') ?? false) && !${q('#search-ctxbar')}.hidden && !${q('#search-ctxbar')}.textContent.includes('couldn’t be loaded')`, 10000);
        out.bar = await R.evaluate(`${q('#search-ctxbar')}.textContent`);
      } finally {
        if (await R.evaluate(`document.body.dataset.search === 'open'`)) await searchKey(R, 'Escape');
        await storeCall(R, 'await s.setBudget(512 * 1024 * 1024); return true;');
      }
      check(name7, out.noHole && out.shown, JSON.stringify(out));
    });

    // Round 11, #1b: a hole left in a channel's kept rows anyway (a cache an
    // older client trimmed by date): the hit in it opens in context, the
    // host's rows merged between its kept neighbours.
    const name8 = 'a hole in a channel’s kept rows (a cache trimmed by date before): the hit in it opens in context between its kept neighbours';
    await item(name8, async () => {
      const msgs = [];
      for (const t of ['umbra first line', 'umbra middle marker', 'umbra last line']) msgs.push((await say('theo', ochre, t)).message);
      await until('umbra kept', async () => (await Promise.all(msgs.map((m) => stored(R, ochre, m.seq)))).every(Boolean), 15000);
      await waitFor(R, 'umbra drawn', `!!${post('umbra last line')}`, 10000);
      // Only the middle row goes, announced as the cache limit does.
      await idb(R, `async (db) => {
        const tx = db.transaction(['messages'], 'readwrite'), st = tx.objectStore('messages');
        const rows = await new Promise((res) => { const r = st.getAll(); r.onsuccess = () => res(r.result); });
        const gone = rows.filter((m) => m.c === ${ochre} && m.seq === ${msgs[1].seq});
        for (const m of gone) st.delete([m.p, m.c, m.seq]);
        await new Promise((res) => { tx.oncomplete = res; });
        const p = gone[0]?.p;
        if (p) { const bc = new BroadcastChannel('noise-rows-v1:' + p); bc.postMessage({ p, channel: ${ochre}, seqs: gone.map((m) => m.seq), removed: true }); bc.close(); }
      }`);
      await waitFor(R, 'hole', `!${post('umbra middle')}`, 10000);
      const out = {};
      try {
        await ctrlF(R);
        await type(R, 'umbra middle');
        await searchKey(R, 'Enter');
        await waitFor(R, 'umbra found', cardWith('umbra middle'), 10000);
        await searchKey(R, 'ArrowDown');
        out.shown = await softWait(R, 'in context', `(${jumped}?.textContent.includes('umbra middle') ?? false) && !${q('#search-ctxbar')}.textContent.includes('couldn’t be loaded')`, 10000);
        out.around = await R.evaluate(`(() => { const j = ${jumped}; if (!j) return null; const rows = [...document.querySelectorAll('#feed > .post')]; const i = rows.indexOf(j);
          return { window: j.hasAttribute('data-window'), before: rows[i - 1]?.textContent.includes('umbra first') ?? false, after: rows[i + 1]?.textContent.includes('umbra last') ?? false }; })()`);
        out.bar = await R.evaluate(`${q('#search-ctxbar')}.textContent`);
      } finally {
        if (await R.evaluate(`document.body.dataset.search === 'open'`)) await searchKey(R, 'Escape');
      }
      check(name8, out.shown && out.around?.window && out.around.before && out.around.after, JSON.stringify(out));
    });

    // Round 11, #2: one manager for what is inert. At 390×844, Ctrl F from
    // the channel drawer, then from the members drawer (and ↓ to a result):
    // the drawer closes first, the field, the sheet and the bar are never
    // inert, focus never on the page body. At 820×560, Members while
    // searching: search gives way (the mockup's pane), the members shown,
    // their toggle expanded; at 1440×900 the toggle is not expanded while
    // search has the pane's place.
    const name9 = 'search and the drawers: opening search closes a drawer and the field, sheet and bar stay usable; Members while searching shows the members, its toggle expanded only when they are shown';
    await item(name9, async () => {
      await toGeneral();
      const out = {};
      const state = `({ nav: document.body.dataset.navOpen, peopleOpen: document.body.dataset.peopleOpen, search: document.body.dataset.search ?? null, view: document.body.dataset.searchView ?? null,
        inputInert: !!${INPUT}?.closest('[inert]'), paneInert: !!${q('#search-pane')}?.closest('[inert]'), barInert: !!${q('#search-ctxbar')}?.closest('[inert]'),
        expanded: ${q('#people-toggle')}.getAttribute('aria-expanded'), people: ${q('#people')}.checkVisibility() })`;
      const look = async () => ({ at: await ctlAt(), ...(await A.evaluate(state)) });
      const closeAll = async () => {
        if (await A.evaluate(`document.body.dataset.search === 'open'`)) await keyDown('Escape', 'Escape', 27);
        await softWait(A, 'search closed', `document.body.dataset.search !== 'open'`, 4000);
        await A.evaluate(`(() => { if (document.body.dataset.navOpen === 'true') ${q('#nav-close')}.click(); if (document.body.dataset.peopleOpen === 'true') ${q('#people-close')}.click(); })()`);
      };
      await size(A, 390, 844, true);
      try {
        await waitFor(A, 'phone', "document.body.dataset.layout === 'phone'");
        await A.evaluate(`${q('#nav-toggle')}.click()`);
        await waitFor(A, 'channel drawer', "document.body.dataset.navOpen === 'true'");
        out.drawerAt = await ctlAt();
        await ctrlFKey();
        await softWait(A, 'search open', `document.body.dataset.search === 'open'`);
        await frames();
        out.a = await look();
        await closeAll();
        await A.evaluate(`${q('#people-toggle')}.click()`);
        await waitFor(A, 'members drawer', "document.body.dataset.peopleOpen === 'true'");
        await ctrlFKey();
        await softWait(A, 'search open', `document.body.dataset.search === 'open'`);
        await typeKeys('stutter');
        await softWait(A, 'results', `${settled} && document.querySelectorAll('#search-pane .rcard').length >= 2`);
        await downKey();
        await softWait(A, 'in context', `document.body.dataset.searchView === 'feed' && !!${jumped}`);
        await frames();
        out.b = await look();
        await closeAll();
        await size(A, 820, 560);
        await waitFor(A, 'compact', "document.body.dataset.layout === 'compact'");
        await ctrlF(A);
        await waitFor(A, 'search open', `document.body.dataset.search === 'open'`);
        await A.evaluate(`${q('#people-toggle')}.focus()`);
        await enterKey();
        await softWait(A, 'members', `document.body.dataset.search !== 'open' && ${q('#people')}.checkVisibility()`, 5000);
        await frames();
        out.c = await look();
        await closeAll();
        await size(A, 1440, 900);
        await waitFor(A, 'wide', "document.body.dataset.layout === 'wide'");
        await ctrlF(A);
        await waitFor(A, 'search open', `document.body.dataset.search === 'open'`);
        await frames();
        out.d = await look();
      } finally {
        await closeAll();
        await size(A, 1440, 900);
        await waitFor(A, 'wide again', "document.body.dataset.layout === 'wide'");
      }
      const field = (x) => ['search:input', 'search-input'].includes(x.at) && !x.inputInert && !x.paneInert;
      check(name9, out.a.search === 'open' && out.a.nav === 'false' && field(out.a)
        && out.b.view === 'feed' && out.b.peopleOpen === 'false' && ['search:bar', 'search-ctxbar'].includes(out.b.at) && !out.b.barInert
        && out.c.search === null && out.c.people && out.c.expanded === 'true' && out.c.at !== 'BODY'
        && out.d.search === 'open' && !out.d.people && out.d.expanded === 'false', JSON.stringify(out));
    });

    // Round 11, #3: the layout changes while searching. At 390×844 a result
    // shown (the bar's paging and close controls), then 820×560: the bar drawn for
    // that mode (its keys, no phone buttons), focus kept. Search opened
    // from More › Search messages at 390×844, then 1440×900 (More hidden):
    // focus stays in the field, and Esc puts it on a control that is shown.
    const name10 = 'a layout change while searching redraws the bar for the new mode with focus kept; Esc after it gives focus to a control that is shown';
    await item(name10, async () => {
      await toGeneral();
      const out = {};
      const barNow = `({ buttons: [...${q('#search-ctxbar')}.querySelectorAll('button')].map((b) => b.getAttribute('aria-label')), keys: [...${q('#search-ctxbar')}.querySelectorAll('.cx-k')].filter((k) => k.checkVisibility()).length })`;
      await size(A, 390, 844, true);
      try {
        await showHints(A, true);
        await waitFor(A, 'phone', "document.body.dataset.layout === 'phone'");
        await A.evaluate(`${q('#message')}.focus()`);
        await ctrlFKey();
        await waitFor(A, 'open', `document.body.dataset.search === 'open'`);
        await typeKeys('stutter');
        await waitFor(A, 'results', `${settled} && document.querySelectorAll('#search-pane .rcard').length >= 2`);
        await downKey();
        await softWait(A, 'in context', `document.body.dataset.searchView === 'feed' && !${q('#search-ctxbar')}.hidden`);
        out.phone = { ...(await A.evaluate(barNow)), at: await ctlAt() };
        await size(A, 820, 560);
        await waitFor(A, 'compact', "document.body.dataset.layout === 'compact'");
        await frames();
        out.compact = { ...(await A.evaluate(barNow)), at: await ctlAt() };
        // What search held then, should the bar be gone (cards, the one on, the note).
        if (!out.compact.buttons.length && !out.compact.keys) out.compactSearch = await A.evaluate(`({ cards: document.querySelectorAll('#search-pane .rcard').length, on: ${q('#search-pane .rcard.on')}?.textContent.slice(0, 50) ?? null, note: ${q('#search-pane .res-note')}?.textContent ?? '', count: ${q('#search-pane .res-count')}?.textContent ?? '', chan: ${q('#message')}.getAttribute('aria-label') })`);
        await keyDown('Escape', 'Escape', 27);
        await softWait(A, 'closed', `document.body.dataset.search !== 'open'`);
        await size(A, 390, 844, true);
        await waitFor(A, 'phone', "document.body.dataset.layout === 'phone'");
        await A.evaluate(`${q('#head-more')}.focus()`);
        await enterKey();
        await waitFor(A, 'head menu', isOpen('#head-menu'));
        await A.evaluate(`[...${q('#head-menu')}.querySelectorAll('[role=menuitem]')].find((x) => x.textContent.includes('Search messages')).focus()`);
        await enterKey();
        await softWait(A, 'search open', `document.body.dataset.search === 'open'`);
        out.opened = await ctlAt();
        await size(A, 1440, 900);
        await waitFor(A, 'wide', "document.body.dataset.layout === 'wide'");
        await frames();
        out.wide = await ctlAt();
        await keyDown('Escape', 'Escape', 27);
        await softWait(A, 'closed', `document.body.dataset.search !== 'open'`);
        await frames();
        out.esc = await A.evaluate(`({ at: (() => { const a = document.activeElement; return !a || a === document.body ? 'BODY' : a.dataset?.ctl || a.id || a.tagName; })(), shown: document.activeElement?.checkVisibility?.() ?? false })`);
      } finally {
        if (await A.evaluate(`document.body.dataset.search === 'open'`)) await searchKey(A, 'Escape');
        await shut(A, '#head-menu');
        await showHints(A, false);
        await size(A, 1440, 900);
        await waitFor(A, 'wide again', "document.body.dataset.layout === 'wide'");
      }
      const field = (x) => ['search:input', 'search-input'].includes(x);
      check(name10, out.phone.buttons.join() === 'Results,Previous result,Next result,Close search' && out.compact.buttons.length === 0 && out.compact.keys === 2 && out.compact.at !== 'BODY'
        && field(out.opened) && field(out.wide) && out.esc.at !== 'BODY' && out.esc.shown, JSON.stringify(out));
    });

    // Round 11, #4: a redraw while each focusable search control has focus
    // (a result edited elsewhere, its words kept): focus stays on that
    // control. 1440×900: the field, a chip, an add chip, sort, close, the
    // results; 390×844 with the result shown: the bar's paging and close controls.
    const name11 = 'a redraw (a result edited elsewhere) keeps focus on each search control: field, chip, add chip, sort, close, results; on a phone the bar’s paging and close controls';
    await item(name11, async () => {
      await toGeneral();
      const saffron = (await say('jules', ch.general, 'saffron audit line')).message;
      let n = 0;
      const redraw = async () => {
        n++;
        await hostApi('jules', 'history', { op: 'edit_message', channel_id: ch.general, message_id: saffron.message_id, body: 'saffron audit line v' + n });
        await softWait(A, 'redrawn ' + n, `[...document.querySelectorAll('#search-pane .rcard')].some((c) => c.textContent.includes('saffron audit line v${n}'))`, 10000);
        await frames();
      };
      const controls = [['field', '#search-input'], ['chip', '#search-pane .fchip:not(.add)'], ['add chip', '#search-pane .fchip.add'], ['sort', '#search-pane .res-order'],
        ['close', '#search-pane .res-close'], ['results', '#search-results']];
      const out = {};
      try {
        await freshQuery();
        await type(A, 'from:Jules ');
        await type(A, 'saffron');
        await searchKey(A, 'Enter');
        await waitFor(A, 'saffron', `${cardWith('saffron audit')} && ${cardsIn(1)}`, 10000);
        for (const [label, sel] of controls) {
          const text = await A.evaluate(`(() => { const x = ${q(sel)}; x.focus(); return x.textContent.trim(); })()`);
          await redraw();
          // The same control (a chip by its words; the results' words change with the redraw).
          out[label] = await A.evaluate(`(() => { const a = document.activeElement; return a.matches(${JSON.stringify(sel)}) && (${label === 'results'} || a.textContent.trim() === ${JSON.stringify(text)}); })()`);
        }
        await size(A, 390, 844, true);
        await waitFor(A, 'phone', "document.body.dataset.layout === 'phone'");
        await A.evaluate(`${INPUT}.focus()`);
        await downKey();
        await softWait(A, 'in context', `document.body.dataset.searchView === 'feed' && !${q('#search-ctxbar')}.hidden`);
        for (const label of ['Results', 'Previous result', 'Next result', 'Close search']) {
          await A.evaluate(`[...${q('#search-ctxbar')}.querySelectorAll('button')].find((b) => b.getAttribute('aria-label') === ${JSON.stringify(label)})?.focus()`);
          await redraw();
          out[label] = await A.evaluate(`document.activeElement?.closest('#search-ctxbar') && document.activeElement.getAttribute('aria-label') === ${JSON.stringify(label)}`);
        }
        out.at = await ctlAt();
      } finally {
        // The chip goes (the query is kept for the next search).
        await freshQuery();
        if (await A.evaluate(`document.body.dataset.search === 'open'`)) await searchKey(A, 'Escape');
        await size(A, 1440, 900);
        await waitFor(A, 'wide again', "document.body.dataset.layout === 'wide'");
      }
      check(name11, [...controls.map(([l]) => l), 'Results', 'Previous result', 'Next result', 'Close search'].every((l) => out[l] === true), JSON.stringify(out));
    });

    // Round 11, #5: Tab from the last item of #general's notification menu
    // goes on to what follows the row, before and after the sidebar is
    // drawn again (the menu shown again from the row drawn now).
    const name12 = 'Tab from the end of a channel’s notification menu goes on to what follows its row, the same before and after the sidebar is drawn again';
    await item(name12, async () => {
      await toGeneral();
      const rowSel = q(`#channels button[data-id="${ch.general}"]`);
      const out = {};
      const openMenu = async () => {
        await A.evaluate(`(() => { const r = ${rowSel}; window.r11row = r; r.focus(); r.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })); })()`);
        await waitFor(A, 'notification menu', isOpen('#notify-menu'));
      };
      const tabOut = async () => {
        await A.evaluate(`[...${q('#notify-menu')}.querySelectorAll('button')].at(-1).focus()`);
        await tabKey();
        await frames();
        return ctlAt();
      };
      try {
        await openMenu();
        out.before = await tabOut();
        await shut(A, '#notify-menu');
        await openMenu();
        await hostApi('jamie', 'account', { op: 'create_channel', name: 'r11-tab-' + process.pid, kind: 'text', private: false });
        await A.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
        await waitFor(A, 'sidebar drawn again', `!!${rowSel} && ${rowSel} !== window.r11row && [...document.querySelectorAll('#channels button')].some((b) => b.textContent.includes('r11-tab'))`, 15000);
        await frames();
        out.open = await A.evaluate(isOpen('#notify-menu'));
        out.after = await tabOut();
      } finally {
        await shut(A, '#notify-menu');
      }
      check(name12, out.open && out.before === out.after && out.before !== 'chan:' + ch.general && out.before !== 'BODY', JSON.stringify(out));
    });

    // Round 11, #6: More › Add reaction is a handoff (More, shared, says
    // expanded and controls the picker; the item says it opens a dialog),
    // and every menu item that opens a surface says so, its trigger left in
    // the right state (one expanded at most, controlling what is open).
    const name13 = 'More › Add reaction hands More over to the picker; every menu item that opens a surface says so, one trigger expanded at most';
    await item(name13, async () => {
      await toGeneral();
      const m = (await say('theo', ch.general, 'garnet handoff line')).message;
      await waitFor(A, 'row', `!!${rowOf(m)}`);
      const more = `${rowOf(m)}.querySelector('[data-ctl$=":more"]')`;
      // More shows on the row's hover or focus.
      const toMore = () => A.evaluate(`(() => { ${rowOf(m)}.focus(); ${more}.focus(); })()`);
      const expanded = `[...document.querySelectorAll('[aria-haspopup][aria-expanded="true"]')].map((x) => [x.dataset.ctl ?? x.id, x.getAttribute('aria-controls')])`;
      const openNow = `[...document.querySelectorAll('dialog[open], [popover]:popover-open')].map((x) => x.id)`;
      const out = { audit: [] };
      try {
        await toMore();
        await enterKey();
        await waitFor(A, 'message menu', isOpen('#message-menu'));
        const add = `[...${q('#message-menu')}.querySelectorAll('[role=menuitem]')].find((b) => b.textContent.trim() === 'Add reaction')`;
        out.item = await A.evaluate(`${add}.getAttribute('aria-haspopup')`);
        await A.evaluate(`${add}.focus()`);
        await enterKey();
        await waitFor(A, 'picker', isOpen('#emoji-popover'));
        await frames();
        out.open = await A.evaluate(`({ expanded: ${more}.getAttribute('aria-expanded'), controls: ${more}.getAttribute('aria-controls'), on: ${expanded} })`);
        await press(A, 'Escape', 'Escape', 27);
        await waitFor(A, 'picker closed', `!${isOpen('#emoji-popover')}`);
        await frames();
        out.after = await A.evaluate(`({ expanded: ${more}.getAttribute('aria-expanded'), controls: ${more}.getAttribute('aria-controls'), back: document.activeElement === ${more} })`);
      } finally {
        await shut(A, '#emoji-popover');
        await shut(A, '#message-menu');
      }
      // Every item of every menu (its destructive ones left out): does it
      // say it opens a surface exactly when it does?
      const tidyUp = async () => {
        await A.evaluate(`(() => { for (const d of document.querySelectorAll('dialog[open]')) d.close(); for (const p of document.querySelectorAll('[popover]:popover-open')) { try { p.hidePopover(); } catch {} } })()`);
        if (await A.evaluate(`document.body.dataset.search === 'open'`)) await searchKey(A, 'Escape');
        await softWait(A, 'search closed', `document.body.dataset.search !== 'open'`, 4000);
        await frames();
      };
      const menus = [
        ['message More', '#message-menu', async () => { await toMore(); await enterKey(); }],
        ['server menu', '#server-menu', async () => { await A.evaluate(`${q('#server-actions')}.focus()`); await enterKey(); }],
        ['notifications', '#notify-menu', async () => { await A.evaluate(`(() => { const r = ${q(`#channels button[data-id="${ch.general}"]`)}; r.focus(); r.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })); })()`); }],
      ];
      const skip = /delete|sign out|refresh|switch server|all messages|only @mentions|nothing|unmute/i;
      try {
        for (const [label, sel, opener] of menus) {
          await tidyUp();
          await opener();
          await waitFor(A, label, isOpen(sel), 5000);
          const items = await A.evaluate(`[...${q(sel)}.querySelectorAll('[role^=menuitem]')].filter((b) => b.checkVisibility() && b.getAttribute('aria-disabled') !== 'true').map((b) => b.textContent.trim())`);
          for (const text of items) {
            if (skip.test(text)) continue;
            await tidyUp();
            await opener();
            await waitFor(A, label, isOpen(sel), 5000);
            const before = await A.evaluate(`${q(sel)}.querySelector('strong')?.textContent ?? ''`);
            const says = await A.evaluate(`(() => { const b = [...${q(sel)}.querySelectorAll('[role^=menuitem]')].find((x) => x.textContent.trim() === ${JSON.stringify(text)}); b.focus(); return b.getAttribute('aria-haspopup'); })()`);
            await enterKey();
            await softWait(A, 'opened', `${openNow}.some((id) => id !== ${JSON.stringify(sel.slice(1))}) || (${isOpen(sel)} && (${q(sel)}.querySelector('strong')?.textContent ?? '') !== ${JSON.stringify(before)})`, 2000);
            await frames();
            const r = await A.evaluate(`({ open: ${openNow}.filter((id) => id !== ${JSON.stringify(sel.slice(1))}), sub: ${isOpen(sel)} && (${q(sel)}.querySelector('strong')?.textContent ?? '') !== ${JSON.stringify(before)}, on: ${expanded} })`);
            const opened = r.open.length > 0 || r.sub;
            const ok = !!says === opened && r.on.length <= 1 && r.on.every(([, controls]) => !controls || r.open.includes(controls) || (r.sub && controls === sel.slice(1)));
            out.audit.push({ menu: label, item: text, says, ...r, ok });
          }
        }
      } finally {
        await tidyUp();
      }
      check(name13, out.item === 'dialog' && out.open.expanded === 'true' && out.open.controls === 'emoji-popover' && out.open.on.length === 1
        && out.after.expanded === 'false' && out.after.controls === 'message-menu' && out.after.back && out.audit.length >= 5 && out.audit.every((x) => x.ok),
        JSON.stringify({ ...out, audit: out.audit.filter((x) => !x.ok), walked: out.audit.map((x) => x.menu + ' › ' + x.item) }));
    });

    // Round 11, #7: In view for a result taller than the feed (820×560):
    // gone once less than half the feed shows it, back when more does.
    const name14 = 'In view for a result taller than the feed: gone with 80 px of it left in view, back with more than half the feed';
    await item(name14, async () => {
      await toGeneral();
      await say('theo', ch.general, 'lapis tall result\n' + Array.from({ length: 220 }, (_, i) => 'lapis line ' + (i + 1)).join('\n'));
      await size(A, 820, 560);
      const out = {};
      try {
        await waitFor(A, 'compact', "document.body.dataset.layout === 'compact'");
        await freshQuery();
        await type(A, 'lapis tall');
        await searchKey(A, 'Enter');
        await waitFor(A, 'card', cardWith('lapis tall'), 10000);
        await A.evaluate(`[...document.querySelectorAll('#search-pane .rcard')].find((c) => c.textContent.includes('lapis tall')).click()`);
        await waitFor(A, 'shown', `${jumped}?.textContent.includes('lapis tall') ?? false`);
        const hit = `document.querySelector('#feed > [data-seq="' + ${await A.evaluate(`${jumped}.dataset.seq`)} + '"]')`;
        const tag = `!!${q('#search-pane .rcard.on .inview')}`;
        // `px` of the row's top left in view at the bottom of the feed.
        const leave = (px) => A.evaluate(`(() => { const f = ${q('#feed')}, r = ${hit}; f.scrollTop += r.getBoundingClientRect().top - (f.getBoundingClientRect().bottom - ${px}); const a = r.getBoundingClientRect(), b = f.getBoundingClientRect();
          return { visible: Math.round(Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top)), row: Math.round(a.height), feed: Math.round(b.height) }; })()`);
        out.geo80 = await leave(80);
        await frames();
        await frames();
        out.away = !(await A.evaluate(tag));
        out.geo200 = await leave(Math.round(out.geo80.feed * 0.7));
        await frames();
        await frames();
        out.back = await A.evaluate(tag);
      } finally {
        if (await A.evaluate(`document.body.dataset.search === 'open'`)) await searchKey(A, 'Escape');
        await size(A, 1440, 900);
        await waitFor(A, 'wide again', "document.body.dataset.layout === 'wide'");
      }
      check(name14, out.geo80.row > out.geo80.feed && out.geo80.visible <= 90 && out.away && out.back, JSON.stringify(out));
    });

    // Round 11, #8: a card's metadata does not depend on this device's
    // cache: the host's summary (WP5 host contract, `summary`) gives "code
    // block · 3 lines" for a message this device does not keep; without
    // it, no guess ("code block"). The first reply is given a summary here
    // (CDP Fetch); the second is an older host's (its summary taken out).
    const name15 = 'a card’s code metadata for a message this device does not keep comes from the host’s summary; without one, “code block” (no guess)';
    await item(name15, async () => {
      const sable = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'sable-' + process.pid, kind: 'text', private: false })).channel_id;
      await waitFor(A, 'sable listed', `!!${q(`#channels button[data-id="${sable}"]`)}`, 15000);
      const sm = (await say('jules', sable, 'sable config notes:\n```toml\na = 1\nb = 2\nc = 3\n```')).message;
      await click(A, `#channels button[data-id="${sable}"]`);
      await until('sable kept', () => stored(A, sable, sm.seq), 15000);
      await toGeneral();
      await evict(A, sable, sm.seq);
      await until('sable evicted', async () => !(await stored(A, sable, sm.seq)));
      const card = `[...document.querySelectorAll('#search-pane .rcard')].find((c) => c.textContent.includes('sable config'))`;
      const out = {};
      net.rewrite((c) => c.op === 'search', (d) => {
        for (const r of d.result?.results ?? []) if (r.message_id === sm.message_id) r.summary = { code_blocks: 1, code_lines: 3, images: 0, files: 0, links: 0 };
        return d;
      });
      await ctrlF(A);
      await type(A, 'sable config');
      await searchKey(A, 'Enter');
      await waitFor(A, 'card', `${cardWith('sable config')} && !!${card}?.querySelector('.sst')`, 10000);
      out.summary = await A.evaluate(`${card}.querySelector('.sst').textContent`);
      net.rules = net.rules.filter((r) => r.action !== 'rewrite');
      try {
        net.rewrite((c) => c.op === 'search', (d) => {
          for (const r of d.result?.results ?? []) delete r.summary;
          return d;
        });
        await type(A, 'sable config notes');
        await searchKey(A, 'Enter');
        await waitFor(A, 'card again', `${cardWith('sable config')} && !!${card}?.querySelector('.sst')`, 10000);
        await frames();
        out.none = await A.evaluate(`${card}.querySelector('.sst').textContent`);
      } finally {
        net.rules = net.rules.filter((r) => r.action !== 'rewrite');
      }
      check(name15, out.summary === 'code block · 3 lines' && out.none === 'code block', JSON.stringify(out));
    });

    // Review round 12. Keys as the keyboard sends them; where focus is after
    // every step (a control by its key).
    const isPhone = "document.body.dataset.layout === 'phone'";
    const toPhone = async () => { await size(A, 390, 844, true); await waitFor(A, 'phone', isPhone); };
    const toWide = async () => { await size(A, 1440, 900); await waitFor(A, 'wide', "document.body.dataset.layout === 'wide'"); };
    const closeSearch = async (b = A) => {
      if (await b.evaluate(`document.body.dataset.search === 'open'`)) await searchKey(b, 'Escape');
      await waitFor(b, 'search closed', `document.body.dataset.search !== 'open'`, 5000).catch(() => {});
    };
    const closeEverything = async () => {
      await A.evaluate(`(() => { for (const p of document.querySelectorAll('[popover]:popover-open')) { try { p.hidePopover(); } catch {} }
        if (document.body.dataset.navOpen === 'true') ${q('#nav-close')}.click(); if (document.body.dataset.peopleOpen === 'true') ${q('#people-close')}.click();
        // A thread pane a walked item opened (WP6): a sheet over the page on a phone.
        if (!${q('#thread-pane')}.hidden) ${q('#thread-close')}.click(); })()`);
      await closeSearch();
      await frames();
    };
    // The accessible name and description of the element at `sel` (the
    // browser's accessibility tree).
    const axOf = async (b, sel) => {
      const { root } = await b.send('DOM.getDocument', { depth: 0 });
      const { nodeId } = await b.send('DOM.querySelector', { nodeId: root.nodeId, selector: sel });
      if (!nodeId) return null;
      const { nodes } = await b.send('Accessibility.getPartialAXTree', { nodeId, fetchRelatives: false });
      const n = nodes.find((x) => !x.ignored) ?? nodes[0];
      return { name: n?.name?.value ?? '', description: n?.description?.value ?? '' };
    };

    // Round 12, #1: Enter and Space on Load more load the next page: the
    // results list's keys leave a control inside it alone. Each time, an
    // edit to one of the results reaches the page (a sync) while the next
    // page is on its way: the search runs again then, for as many results
    // as were loaded (not only its first page).
    const name16 = 'Enter and Space on Load more load the next page, kept when a result changes while it loads; focus stays in the results';
    await item(name16, async () => {
      await toGeneral();
      const notes = [];
      for (let i = 1; i <= 26; i++) notes.push((await say('theo', ch.devBuilds, 'flint batch note ' + i)).message);
      // Kept here (the channel opened once), so an edit there reaches the
      // page by a sync.
      await click(A, `#channels button[data-id="${ch.devBuilds}"]`);
      await until('flint kept', () => stored(A, ch.devBuilds, notes[25].seq), 15000);
      await toGeneral();
      const out = {};
      const page = `${settled} && document.querySelectorAll('#search-pane .rcard').length === 25 && !!${q('#search-pane .res-more')}`;
      try {
        for (const [label, k, edit] of [['enter', () => enterKey(), notes[4]], ['space', () => keyDown(' ', 'Space', 32, { text: ' ' }), notes[5]]]) {
          await freshQuery();
          await type(A, 'flint batch');
          await searchKey(A, 'Enter');
          await waitFor(A, 'a page', page, 10000);
          await A.evaluate(`${q('#search-pane .res-more')}.focus()`);
          hold((c) => c.op === 'search' && c.cursor != null);
          await k();
          await until('next page held', async () => net.held.length === 1, 10000);
          // Its card says so once a sync brought the edit to search (the run
          // again waits for the page on its way). Edited again if that sync
          // has not come in 8 s (the race is what is checked, not its timing).
          const before = await syncs(ch.devBuilds);
          let edits = 0, stale = false;
          while (!stale && edits < 3) {
            edits++;
            await hostApi('theo', 'history', { op: 'edit_message', channel_id: ch.devBuilds, message_id: edit.message_id, body: 'flint batch note ' + label + ' edited ' + edits });
            stale = await softWait(A, 'edit synced', `[...document.querySelectorAll('#search-pane .rcard')].some((c) => c.textContent.includes('Edited, updating'))`, 8000);
          }
          if (!stale) {
            const diag = { label, edits, syncs: [before, await syncs(ch.devBuilds)], held: net.held.map((x) => x.cmd?.op + ':' + (x.cmd?.cursor ?? '')),
              cards: await A.evaluate(`[...document.querySelectorAll('#search-pane .rcard')].length + ' ' + (${q('#search-pane .res-note')}?.textContent ?? '') + ' ' + (${q('#search-pane .res-count')}?.textContent ?? '')`) };
            throw new Error('edit not synced ' + JSON.stringify(diag));
          }
          await release();
          const all = await softWait(A, 'the rest', `${settled} && ${cardsIn(26)}`, 8000);
          out[label] = { edits, all, n: await A.evaluate(`document.querySelectorAll('#search-pane .rcard').length`), at: await ctlAt() };
        }
      } finally {
        await release();
        await closeSearch();
      }
      check(name16, out.enter.all && out.space.all && !['BODY', 'message'].includes(out.enter.at) && !['BODY', 'message'].includes(out.space.at), JSON.stringify(out));
    });

    // Round 12, #2: one active surface. At 390×844, each popover and picker
    // open (Emoji, GIF, a message's ⋯ menu, a channel's notification menu
    // and the server menu from the channel drawer, a member card from the
    // members drawer), then Ctrl F: it closes, the field has focus, and
    // every point of the sheet hits the sheet (elementFromPoint).
    const name17 = 'at 390×844 Ctrl F with a popover or picker open closes it: the sheet alone takes every point and focus is in its field';
    await item(name17, async () => {
      await toGeneral();
      const out = {};
      const sweep = `(() => { const p = ${q('#search-pane')}, r = p.getBoundingClientRect(), bad = [];
        for (let i = 1; i < 10; i++) for (let j = 1; j < 10; j++) { const x = r.left + r.width * i / 10, y = r.top + r.height * j / 10, e = document.elementFromPoint(x, y);
          if (!e || !p.contains(e)) bad.push([Math.round(x), Math.round(y), e ? (e.id || e.className || e.tagName) : null]); }
        return { bad: bad.slice(0, 4), misses: bad.length, open: [...document.querySelectorAll('[popover]:popover-open')].map((x) => x.id || x.className) }; })()`;
      const openers = [
        ['emoji', '#emoji-popover', `${q('#emoji-btn')}.click()`],
        ['gif', '#gif-popover', `${q('#gif-btn')}.click()`],
        ['message ⋯', '#message-menu', `[...document.querySelectorAll('#feed > .post .post-more')].at(-1).click()`],
        ['notifications', '#notify-menu', `(() => { ${q('#nav-toggle')}.click(); const r = ${q(`#channels button[data-id="${ch.general}"]`)}; r.focus(); r.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })); })()`],
        ['server menu', '#server-menu', `(() => { ${q('#nav-toggle')}.click(); ${q('#server-actions')}.click(); })()`],
        ['member card', '#member-card', `(() => { ${q('#people-toggle')}.click(); document.querySelector('#people [data-ctl^="member:"]').click(); })()`],
      ];
      try {
        await toPhone();
        for (const [label, sel, open] of openers) {
          await closeEverything();
          await A.evaluate(open);
          if (!(await softWait(A, label + ' open', isOpen(sel), 5000))) { out[label] = { opened: false }; continue; }
          await ctrlFKey();
          await softWait(A, 'search open', `document.body.dataset.search === 'open' && document.activeElement === ${INPUT}`, 5000);
          await frames();
          out[label] = { ...(await A.evaluate(sweep)), at: await ctlAt() };
        }
      } finally {
        await closeEverything();
        await toWide();
      }
      check(name17, openers.every(([l]) => out[l]?.misses === 0 && out[l].open.length === 0 && ['search:input', 'search-input'].includes(out[l].at)), JSON.stringify(out));
    });

    // Round 12, #3: Ctrl F reaches a search already open under a drawer:
    // at 820×560 with the channel drawer opened over it, and at 390×844
    // with the drawer opened over a result in context: the drawer closes,
    // the field (in the sheet, on a phone) has focus and is not inert.
    const name18 = 'Ctrl F with search open under the channel drawer (820×560, 390×844) closes the drawer and focuses the field';
    await item(name18, async () => {
      await toGeneral();
      const out = {};
      const look = async () => ({ at: await ctlAt(), ...(await A.evaluate(`({ nav: document.body.dataset.navOpen, view: document.body.dataset.searchView ?? null, inert: !!${INPUT}.closest('[inert]'), shown: ${INPUT}.checkVisibility() })`)) });
      try {
        await size(A, 820, 560);
        await waitFor(A, 'compact', "document.body.dataset.layout === 'compact'");
        await ctrlFKey();
        await waitFor(A, 'search open', `document.body.dataset.search === 'open'`);
        await A.evaluate(`${q('#nav-toggle')}.click()`);
        await waitFor(A, 'channel drawer', "document.body.dataset.navOpen === 'true'");
        out.drawer = await ctlAt();
        await keyDown('Escape', 'Escape', 27);
        await frames();
        out.escape = await look();
        await A.evaluate(`${q('#nav-toggle')}.click()`);
        await waitFor(A, 'reopened channel drawer', "document.body.dataset.navOpen === 'true'");
        await ctrlFKey();
        await frames();
        out.compact = await look();
        const sizes = [];
        for (const width of [996, 997, 1099, 1100, 1099, 997, 996]) {
          await size(A, width, 560);
          await frames();
          const sample = await A.evaluate(`({
            side: ${q('#navigation')}.offsetWidth, chat: ${q('#channel-head')}.offsetWidth,
            results: ${q('#search-pane')}.offsetWidth, focus: document.activeElement === ${INPUT}
          })`);
          sizes.push([width, sample]);
        }
        check('W10 and W14 preserve search focus and dock channels at 997 px', sizes.every(([w, s]) =>
          s.focus && s.side === (w < 997 ? 0 : w < 1100 ? 232 : 233) && s.chat >= 360 &&
          (w === 997 ? s.results === 340 : w >= 1099 ? s.results === 420 : s.results >= 340)), JSON.stringify(sizes));
        await closeEverything();
        await toPhone();
        await ctrlFKey();
        await waitFor(A, 'search open', `document.body.dataset.search === 'open'`);
        await typeKeys('stutter');
        await waitFor(A, 'results', `${settled} && document.querySelectorAll('#search-pane .rcard').length >= 2`);
        await downKey();
        await softWait(A, 'in context', `document.body.dataset.searchView === 'feed' && !${q('#search-ctxbar')}.hidden`);
        await A.evaluate(`${q('#nav-toggle')}.click()`);
        await waitFor(A, 'channel drawer', "document.body.dataset.navOpen === 'true'");
        await ctrlFKey();
        await frames();
        out.phone = await look();
      } finally {
        await closeEverything();
        await toWide();
      }
      const ok = (x) => x.nav === 'false' && ['search:input', 'search-input'].includes(x.at) && !x.inert && x.shown;
      check(name18, ok(out.escape) && ok(out.compact) && ok(out.phone) && out.phone.view === null, JSON.stringify(out));
    });

    // Round 12, #4: a resize into the phone's sheet. A: search open, no
    // result shown, focus on the composer: the sheet opens and its field
    // takes focus. B: a result shown in context: it stays shown (the sheet
    // stepped aside, the bar's paging and close controls), focus on a shown control.
    const name19 = 'a resize into the phone’s sheet: without a result the sheet opens with focus in its field; with a result in context it stays shown with the bar’s paging and close controls';
    await item(name19, async () => {
      await toGeneral();
      const out = {};
      const look = async () => ({ at: await ctlAt(), ...(await A.evaluate(`({ view: document.body.dataset.searchView ?? null, sheet: ${q('#search-pane')}.checkVisibility(),
        bar: !${q('#search-ctxbar')}.hidden && ${q('#search-ctxbar')}.checkVisibility(), buttons: [...${q('#search-ctxbar')}.querySelectorAll('button')].filter((b) => b.checkVisibility()).map((b) => b.getAttribute('aria-label')),
        row: !!${jumped} && ${jumped}.checkVisibility(), focusShown: !!document.activeElement && document.activeElement !== document.body && document.activeElement.checkVisibility() && !document.activeElement.closest('[inert]') })`)) });
      try {
        await ctrlF(A);
        await waitFor(A, 'search open', `document.body.dataset.search === 'open'`);
        await freshQuery();
        await type(A, 'stutter');
        await searchKey(A, 'Enter');
        await waitFor(A, 'results', `${settled} && document.querySelectorAll('#search-pane .rcard').length >= 2`);
        await A.evaluate(`${q('#message')}.focus()`);
        await toPhone();
        await frames();
        out.a = await look();
        await toWide();
        await A.evaluate(`${INPUT}.focus()`);
        await searchKey(A, 'ArrowDown');
        await waitFor(A, 'shown', `!${q('#search-ctxbar')}.hidden && !!${jumped}`);
        await toPhone();
        await frames();
        out.b = await look();
      } finally {
        await closeEverything();
        await toWide();
      }
      check(name19, out.a.sheet && out.a.view === null && ['search:input', 'search-input'].includes(out.a.at)
        && out.b.view === 'feed' && !out.b.sheet && out.b.bar && out.b.buttons.join() === 'Results,Previous result,Next result,Close search' && out.b.row && out.b.focusShown && out.b.at !== 'BODY', JSON.stringify(out));
    });

    // Round 12, #5: the host's context reply is drawn whatever this device
    // keeps: a channel kept here whose syncs fail (dropped on the wire), a
    // new match posted elsewhere, its result shown: its row (newer than the
    // last kept) is drawn from the reply, never "could not be loaded".
    const name20 = 'a context reply with rows newer than this device keeps (its syncs failing) shows the result in context';
    await item(name20, async () => {
      const cinder = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'cinder-' + process.pid, kind: 'text', private: false })).channel_id;
      await waitFor(A, 'cinder listed', `!!${q(`#channels button[data-id="${cinder}"]`)}`, 15000);
      await click(A, `#channels button[data-id="${cinder}"]`);
      const kept = [];
      for (const t of ['cinder first line', 'cinder second line']) kept.push((await say('theo', cinder, t)).message);
      await until('cinder kept', async () => (await Promise.all(kept.map((m) => stored(A, cinder, m.seq)))).every(Boolean), 15000);
      await toGeneral();
      net.drop((c) => c.op === 'sync' && c.channel_id === cinder);
      const fresh = (await say('jules', cinder, 'cinder fresh marker')).message;
      const out = {};
      try {
        await ctrlF(A);
        await freshQuery();
        await type(A, 'cinder fresh');
        await searchKey(A, 'Enter');
        await waitFor(A, 'card', cardWith('cinder fresh'), 10000);
        await searchKey(A, 'ArrowDown');
        out.shown = await softWait(A, 'in context', `(${jumped}?.textContent.includes('cinder fresh') ?? false) && !${q('#search-ctxbar')}.textContent.includes('couldn’t be loaded')`, 12000);
        out.bar = await A.evaluate(`${q('#search-ctxbar')}.textContent`);
        out.row = await A.evaluate(`(() => { const j = ${jumped}; if (!j) return null; const rows = [...document.querySelectorAll('#feed > .post')]; const i = rows.indexOf(j);
          return { window: j.hasAttribute('data-window'), before: rows[i - 1]?.textContent.includes('cinder second') ?? false }; })()`);
        out.kept = await stored(A, cinder, fresh.seq);
      } finally {
        net.rules = net.rules.filter((r) => r.action !== 'drop');
        await closeSearch();
      }
      check(name20, out.shown && out.row?.before, JSON.stringify(out));
    });

    // Round 12, #6: Jump to present in a context view whatever rows its
    // window holds: three posts, the middle one missing here only (a cache
    // trimmed by date), its result shown and Enter: Jump to present shows,
    // and takes the feed back to the present.
    const name21 = 'a context view whose window only fills a gap still offers Jump to present, which leaves it';
    await item(name21, async () => {
      const msgs = [];
      for (const t of ['sienna first line', 'sienna middle marker', 'sienna last line']) msgs.push((await say('theo', ochre, t)).message);
      await until('sienna kept', async () => (await Promise.all(msgs.map((m) => stored(R, ochre, m.seq)))).every(Boolean), 15000);
      await waitFor(R, 'sienna drawn', `!!${post('sienna last line')}`, 10000);
      await idb(R, `async (db) => {
        const tx = db.transaction(['messages'], 'readwrite'), st = tx.objectStore('messages');
        const rows = await new Promise((res) => { const r = st.getAll(); r.onsuccess = () => res(r.result); });
        const gone = rows.filter((m) => m.c === ${ochre} && m.seq === ${msgs[1].seq});
        for (const m of gone) st.delete([m.p, m.c, m.seq]);
        await new Promise((res) => { tx.oncomplete = res; });
        const p = gone[0]?.p;
        if (p) { const bc = new BroadcastChannel('noise-rows-v1:' + p); bc.postMessage({ p, channel: ${ochre}, seqs: gone.map((m) => m.seq), removed: true }); bc.close(); }
      }`);
      await waitFor(R, 'hole', `!${post('sienna middle')}`, 10000);
      const out = {};
      const jump = `[...document.querySelectorAll('button')].find((b) => b.textContent.includes('Jump to present') && b.checkVisibility())`;
      try {
        await ctrlF(R);
        await type(R, 'sienna middle');
        await searchKey(R, 'Enter');
        await waitFor(R, 'sienna found', cardWith('sienna middle'), 10000);
        await searchKey(R, 'ArrowDown');
        out.shown = await softWait(R, 'in context', `(${jumped}?.textContent.includes('sienna middle') ?? false) && !!${q('#feed [data-window]')}`, 10000);
        await searchKey(R, 'Enter');
        await waitFor(R, 'closed at it', `document.body.dataset.search !== 'open'`, 8000);
        await framesOf(R);
        out.jump = await R.evaluate(`!!${jump}`);
        out.window = await R.evaluate(`!!${q('#feed [data-window]')}`);
        if (out.jump) {
          await R.evaluate(`${jump}.click()`);
          out.left = await softWait(R, 'present', `!${q('#feed [data-window]')} && !${jump}`, 8000);
        }
      } finally {
        await closeSearch(R);
      }
      check(name21, out.shown && out.window && out.jump && out.left, JSON.stringify(out));
    });

    // Round 12, #7: a date seen again in seq order (the middle of three
    // posts dated two days back, a clock rollback across midnight) gets a
    // divider at every change, also once the feed is patched: Today, that
    // day, Today.
    const name22 = 'a clock rollback across midnight: a day divider at every change of date in seq order (Today, the earlier day, Today)';
    await item(name22, async () => {
      const dawn = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'dawn-' + process.pid, kind: 'text', private: false })).channel_id;
      await waitFor(R, 'dawn listed', `!!${q(`#channels button[data-id="${dawn}"]`)}`, 15000);
      await click(R, `#channels button[data-id="${dawn}"]`);
      const msgs = [];
      for (const t of ['dawn one', 'dawn two', 'dawn three']) msgs.push((await say('theo', dawn, t)).message);
      await until('dawn kept', async () => (await Promise.all(msgs.map((m) => stored(R, dawn, m.seq)))).every(Boolean), 15000);
      await idb(R, `async (db) => {
        const tx = db.transaction(['messages'], 'readwrite'), st = tx.objectStore('messages');
        const rows = await new Promise((res) => { const r = st.getAll(); r.onsuccess = () => res(r.result); });
        for (const m of rows) if (m.c === ${dawn} && m.seq === ${msgs[1].seq}) st.put({ ...m, created_at_ms: m.created_at_ms - 2 * 86400000 });
        await new Promise((res) => { tx.oncomplete = res; });
      }`);
      // Drawn again from the store.
      await click(R, `#channels button[data-id="${ochre}"]`);
      await waitFor(R, 'ochre', channelIs('ochre-' + process.pid), 8000);
      await click(R, `#channels button[data-id="${dawn}"]`);
      await waitFor(R, 'dawn drawn', `${channelIs('dawn-' + process.pid)} && !!${post('dawn three')}`, 8000);
      // The feed patched (a new post): every divider kept by its own key.
      await say('theo', dawn, 'dawn four');
      await waitFor(R, 'dawn four drawn', `!!${post('dawn four')}`, 8000);
      const order = await R.evaluate(`[...document.querySelectorAll('#feed > *')].filter((n) => n.matches('.date-divider') || (n.matches('.post') && /dawn (one|two|three)/.test(n.textContent)))
        .map((n) => n.matches('.date-divider') ? 'D:' + n.textContent.trim() : 'P:' + ['one', 'two', 'three'].find((w) => n.textContent.includes('dawn ' + w)))`);
      const ok = order.length === 6 && order[0].startsWith('D:') && order[1] === 'P:one' && order[2].startsWith('D:') && order[2] !== order[0]
        && order[3] === 'P:two' && order[4] === order[0] && order[5] === 'P:three';
      check(name22, ok, JSON.stringify(order));
    });

    // Round 12, #8: Tab out of every popover with a trigger that is drawn
    // again goes on past that trigger, the same before and after the
    // redraw: a channel's notification menu (the sidebar), the server menu
    // (the rail, an unread badge), a member card (the member list). (A
    // message's More holds its row while open: it is not drawn again.)
    const name23 = 'Tab from the end of the notification menu, the server menu and a member card goes on past its trigger, the same before and after the trigger is drawn again';
    await item(name23, async () => {
      await toGeneral();
      const tile = `document.querySelector('.server-mark.current')`;
      const surfaces = [
        ['notifications', '#notify-menu',
          `(() => { const r = ${q(`#channels button[data-id="${ch.general}"]`)}; r.focus(); r.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })); })()`,
          async (n) => { await hostApi('jamie', 'account', { op: 'create_channel', name: 'r12-tab-' + process.pid + '-' + n, kind: 'text', private: false }); await A.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0"); },
          `[...document.querySelectorAll('#channels button')].some((b) => b.textContent.includes('r12-tab-${process.pid}-'))`],
        ['server menu', '#server-menu', `${tile}.click()`,
          async (n) => { await A.evaluate(`window.dispatchEvent(new CustomEvent('noise:unread', { detail: { dms: 0, mentions: ${n} } })); void 0`); },
          'true'],
        ['member card', '#member-card', `(() => { const r = document.querySelector('#people [data-ctl^="member:"]'); r.focus(); r.click(); })()`,
          // Theo renamed: the member list is drawn again.
          async (k) => { await hostApi('theo', 'account', { op: 'set_profile', display_name: 'Theo ' + k }); await A.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0"); },
          'true'],
      ];
      const out = {};
      let n = 0;
      try {
        for (const [label, sel, open, redraw, drawn] of surfaces) {
          const tabOut = async () => {
            await A.evaluate(`[...${q(sel)}.querySelectorAll('button, [role^=menuitem]')].filter((b) => b.checkVisibility() && !b.disabled).at(-1).focus()`);
            await tabKey();
            await frames();
            return ctlAt();
          };
          const r = {};
          await closeEverything();
          await A.evaluate(open);
          await waitFor(A, label, isOpen(sel), 5000);
          r.trigger = await A.evaluate(`document.querySelector('[aria-expanded="true"][aria-haspopup]')?.dataset.ctl ?? null`);
          r.before = await tabOut();
          await closeEverything();
          await A.evaluate(open);
          await waitFor(A, label + ' again', isOpen(sel), 5000);
          const was = await A.evaluate(`(() => { window.r12trigger = document.querySelector('[aria-expanded="true"][aria-haspopup]'); return !!window.r12trigger; })()`);
          await redraw(++n);
          r.redrawn = await softWait(A, label + ' trigger drawn again', `${drawn} && !window.r12trigger.isConnected`, 10000) && was;
          await frames();
          r.open = await A.evaluate(isOpen(sel));
          r.after = await tabOut();
          out[label] = r;
        }
      } finally {
        await closeEverything();
        await A.evaluate(`window.dispatchEvent(new CustomEvent('noise:unread', { detail: { dms: 0, mentions: 0 } })); void 0`);
        await hostApi('theo', 'account', { op: 'set_profile', display_name: 'Theo' });
      }
      check(name23, surfaces.every(([l]) => out[l]?.redrawn && out[l].open && out[l].before === out[l].after && out[l].before !== out[l].trigger && out[l].before !== 'BODY'), JSON.stringify(out));
    });

    // Round 12, #9: during a handoff the trigger announces the kind of
    // surface it controls: More › Add reaction (`aria-haspopup="dialog"`
    // while the picker is open, `menu` again after); every menu item that
    // hands its trigger over (the message's More menu, the phone's More)
    // leaves each expanded trigger announcing what it controls.
    const name24 = 'a handoff’s trigger announces the kind of surface it controls (More › Add reaction: dialog, then menu again); every expanded trigger’s popup kind matches what it controls';
    await item(name24, async () => {
      await toGeneral();
      const m = (await say('theo', ch.general, 'tourmaline handoff line')).message;
      await waitFor(A, 'row', `!!${rowOf(m)}`);
      const more = `${rowOf(m)}.querySelector('[data-ctl$=":more"]')`;
      const toMore = () => A.evaluate(`(() => { ${rowOf(m)}.focus(); ${more}.focus(); })()`);
      // Each trigger expanded: [key, its popup kind, the role of what it controls].
      const kinds = `[...document.querySelectorAll('[aria-haspopup][aria-expanded="true"]')].map((x) => { const c = document.getElementById(x.getAttribute('aria-controls') ?? '');
        return [x.dataset.ctl ?? x.id, x.getAttribute('aria-haspopup'), c ? (c.getAttribute('role') === 'menu' ? 'menu' : 'dialog') : null]; })`;
      const out = { audit: [] };
      try {
        await toMore();
        await enterKey();
        await waitFor(A, 'message menu', isOpen('#message-menu'));
        out.menu = await A.evaluate(`${more}.getAttribute('aria-haspopup')`);
        await A.evaluate(`[...${q('#message-menu')}.querySelectorAll('[role=menuitem]')].find((b) => b.textContent.trim() === 'Add reaction').focus()`);
        await enterKey();
        await waitFor(A, 'picker', isOpen('#emoji-popover'));
        await frames();
        out.during = await A.evaluate(`({ popup: ${more}.getAttribute('aria-haspopup'), expanded: ${more}.getAttribute('aria-expanded'), controls: ${more}.getAttribute('aria-controls') })`);
        await press(A, 'Escape', 'Escape', 27);
        await waitFor(A, 'picker closed', `!${isOpen('#emoji-popover')}`);
        await frames();
        out.after = await A.evaluate(`({ popup: ${more}.getAttribute('aria-haspopup'), expanded: ${more}.getAttribute('aria-expanded'), controls: ${more}.getAttribute('aria-controls') })`);
        await closeEverything();
        // Every item of the message's More menu (1440×900) and of the
        // phone's More (390×844) that opens a surface.
        const skip = /delete|sign out|refresh|switch server|all messages|only @mentions|nothing|unmute|search messages|leave/i;
        const menus = [
          ['message More', '#message-menu', async () => { await toMore(); await enterKey(); }, false],
          ['phone More', '#head-menu', async () => { await A.evaluate(`${q('#head-more')}.focus()`); await enterKey(); }, true],
        ];
        for (const [label, sel, opener, phone] of menus) {
          if (phone) await toPhone();
          await closeEverything();
          await opener();
          await waitFor(A, label, isOpen(sel), 5000);
          const items = await A.evaluate(`[...${q(sel)}.querySelectorAll('[role^=menuitem]')].filter((b) => b.checkVisibility() && b.getAttribute('aria-disabled') !== 'true').map((b) => b.textContent.trim())`);
          for (const text of items) {
            if (skip.test(text)) continue;
            await closeEverything();
            await opener();
            await waitFor(A, label, isOpen(sel), 5000);
            await A.evaluate(`[...${q(sel)}.querySelectorAll('[role^=menuitem]')].find((x) => x.textContent.trim() === ${JSON.stringify(text)}).focus()`);
            await enterKey();
            await frames();
            await frames();
            const on = await A.evaluate(kinds);
            out.audit.push({ menu: label, item: text, on, ok: on.every(([, says, is]) => !is || (says === 'true' ? 'menu' : says) === is) });
          }
          if (phone) await toWide();
        }
      } finally {
        await closeEverything();
        await toWide();
      }
      check(name24, out.menu === 'menu' && out.during.popup === 'dialog' && out.during.expanded === 'true' && out.during.controls === 'emoji-popover'
        && out.after.popup === 'menu' && out.after.expanded === 'false' && out.audit.length >= 3 && out.audit.every((x) => x.ok),
        JSON.stringify({ ...out, audit: out.audit.filter((x) => !x.ok), walked: out.audit.map((x) => x.menu + ' › ' + x.item) }));
    });

    // Round 12, #10: In view is in the accessibility tree (the active
    // option's description, live), and counts only the feed's part left
    // uncovered: at 390×844, Results brings the sheet over the feed and the
    // badge goes.
    const name25 = 'In view is the active option’s accessible description while it shows (and not after), and goes when the phone’s sheet covers the feed';
    await item(name25, async () => {
      await toGeneral();
      const out = {};
      const tag = `!!${q('#search-pane .rcard.on .inview')}`;
      try {
        await ctrlF(A);
        await freshQuery();
        // A result in a long channel (its newest), then the feed scrolled to its start.
        for (let i = 1; i <= 24; i++) await say('theo', ch.devBuilds, 'opal filler line ' + i);
        await say('theo', ch.devBuilds, 'opal described marker');
        await type(A, 'opal described');
        await searchKey(A, 'Enter');
        await waitFor(A, 'result', cardWith('opal described'), 10000);
        await searchKey(A, 'ArrowDown');
        out.inView = await softWait(A, 'in view', `${tag}`, 10000);
        if (!out.inView) {
          out.diag = await A.evaluate(`(() => { const c = ${q('#search-pane .rcard.on')}, r = c && document.querySelector('#feed > [data-seq="' + c.dataset.seq + '"]'), f = ${q('#feed')}; const a = r?.getBoundingClientRect(), b = f.getBoundingClientRect();
            return { row: a ? [Math.round(a.top), Math.round(a.bottom)] : null, feed: [Math.round(b.top), Math.round(b.bottom)], bar: ${q('#search-ctxbar')}.textContent, on: ${q('#search-pane .rcard.on')}?.textContent.slice(0, 60) ?? null,
              cards: document.querySelectorAll('#search-pane .rcard').length, nav: document.body.dataset.navOpen, people: document.body.dataset.peopleOpen, layout: document.body.dataset.layout, view: document.body.dataset.searchView ?? null,
              scroll: [Math.round(f.scrollTop), f.scrollHeight, f.clientHeight], chan: ${q('#message')}.getAttribute('aria-label'), rows: f.querySelectorAll('.post').length, held: !!f.querySelector('[data-window]') }; })()`);
        }
        out.shown = await axOf(A, '#search-pane .rcard.on');
        await A.evaluate(`${q('#feed')}.scrollTop = 0`);
        out.away = await softWait(A, 'out of view', `!${tag}`, 5000);
        out.gone = await axOf(A, '#search-pane .rcard.on');
        await closeSearch();
        await toPhone();
        await ctrlFKey();
        await waitFor(A, 'search open', `document.body.dataset.search === 'open'`);
        await typeKeys('stutter');
        await waitFor(A, 'results', `${settled} && document.querySelectorAll('#search-pane .rcard').length >= 2`);
        await downKey();
        out.phoneShown = await softWait(A, 'in view on a phone', `document.body.dataset.searchView === 'feed' && ${tag}`, 8000);
        await A.evaluate(`[...${q('#search-ctxbar')}.querySelectorAll('button')].find((b) => b.textContent.trim() === 'Results').click()`);
        await waitFor(A, 'sheet back', `document.body.dataset.searchView !== 'feed' && ${q('#search-pane')}.checkVisibility()`);
        await frames();
        await frames();
        out.covered = await A.evaluate(tag);
      } finally {
        await closeEverything();
        await toWide();
      }
      const says = (x) => /In view/.test((x?.name ?? '') + ' ' + (x?.description ?? ''));
      check(name25, says(out.shown) && out.away && !says(out.gone) && out.phoneShown && !out.covered, JSON.stringify(out));
    });

    // Round 12, #11: a result shown keeps its place in the feed while what is
    // drawn around it changes: a row above it in view grows (an edit four
    // lines longer), and a message arrives below it. (Its other half, the
    // feed getting shorter once search's bar mounts above it, is step 13's
    // "quillfeather shown" and #10: a result that is a channel's newest,
    // shown without help.)
    const name26 = 'a result shown keeps its place while a row above it grows (an edit) and a message arrives below it';
    await item(name26, async () => {
      const peridot = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'peridot-' + process.pid, kind: 'text', private: false })).channel_id;
      await waitFor(A, 'peridot listed', `!!${q(`#channels button[data-id="${peridot}"]`)}`, 15000);
      const rows = [];
      for (let i = 1; i <= 30; i++) rows.push((await say(i % 2 ? 'theo' : 'jules', peridot, i === 15 ? 'peridot hit marker' : 'peridot filler ' + i)).message);
      await toGeneral();
      const hitRow = `document.querySelector('#feed > [data-key="m:${rows[14].message_id}"]')`;
      const offset = `(() => { const r = ${hitRow}, f = ${q('#feed')}; if (!r) return null; return Math.round(r.getBoundingClientRect().top - f.getBoundingClientRect().top); })()`;
      const out = {};
      try {
        await ctrlF(A);
        await freshQuery();
        await type(A, 'peridot hit');
        await searchKey(A, 'Enter');
        await waitFor(A, 'card', cardWith('peridot hit'), 10000);
        await searchKey(A, 'ArrowDown');
        await waitFor(A, 'shown', `!${q('#search-ctxbar')}.hidden && !!${hitRow}`, 10000);
        await frames();
        out.start = await A.evaluate(offset);
        // Two rows above it, in view: four lines longer.
        await hostApi('jules', 'history', { op: 'edit_message', channel_id: peridot, message_id: rows[13].message_id, body: 'peridot filler 14\nmore\nand more\nstill more\nthe end' });
        await waitFor(A, 'edit drawn', `document.querySelector('#feed > [data-key="m:${rows[13].message_id}"]')?.textContent.includes('the end') ?? false`, 10000);
        await frames();
        await frames();
        out.edited = await A.evaluate(offset);
        await say('theo', peridot, 'peridot arrival below');
        await waitFor(A, 'arrival drawn', `!!${post('peridot arrival below')}`, 10000);
        await frames();
        await frames();
        out.arrived = await A.evaluate(offset);
        out.inView = await A.evaluate(`!!${q('#search-pane .rcard.on .inview')}`);
      } finally {
        await closeSearch();
      }
      const near = (x) => x != null && out.start != null && Math.abs(x - out.start) <= 2;
      check(name26, near(out.edited) && near(out.arrived) && out.inView, JSON.stringify(out));
    });

    // Review round 13. Keys as the keyboard sends them; host replies held
    // (CDP Fetch) for the races.
    const rcards = `document.querySelectorAll('#search-pane .rcard').length`;
    const offsetOf = (sel) => `(() => { const r = ${sel}, f = ${q('#feed')}; if (!r) return null; const a = r.getBoundingClientRect(), b = f.getBoundingClientRect();
      return { top: Math.round(a.top - b.top), bottom: Math.round(a.bottom - b.top), height: Math.round(a.height), feed: f.clientHeight }; })()`;
    // An edit that reaches the page: its card says "Edited, updating…" (edited
    // again if no sync brought it in 8 s).
    const editSeen = async (c, m, body, stale = 1) => {
      for (let n = 1; n <= 3; n++) {
        await hostApi('theo', 'history', { op: 'edit_message', channel_id: c, message_id: m.message_id, body: body + ' ' + n });
        if (await softWait(A, 'edit seen', `[...document.querySelectorAll('#search-pane .rcard')].filter((c) => c.textContent.includes('Edited, updating')).length >= ${stale}`, 8000)) return n;
      }
      return 0;
    };

    // Round 13, #1: Tab to Load more brings it into view, which loads the
    // next page by itself; Enter meanwhile (its reply held) leaves that page
    // alone: 26 cards once it lands, focus still in the results.
    const name27 = 'Tab to Load more and Enter while the next page is on its way: the page lands (26), never page one again';
    await item(name27, async () => {
      await toGeneral();
      for (let i = 1; i <= 26; i++) await say('theo', ch.devBuilds, 'basalt seam note ' + i);
      const out = {};
      try {
        await ctrlF(A);
        await freshQuery();
        await type(A, 'basalt seam');
        await searchKey(A, 'Enter');
        await waitFor(A, 'a page', `${settled} && ${rcards} === 25 && !!${q('#search-pane .res-more')}`, 10000);
        await A.evaluate(`${q('#search-results')}.focus()`);
        hold((c) => c.op === 'search' && c.cursor != null);
        await tabKey();
        out.tabbed = await ctlAt();
        out.held = await until('next page held', async () => net.held.length === 1, 8000).then(() => true, () => false);
        await enterKey();
        await frames();
        out.entered = await ctlAt();
        await release();
        out.all = await softWait(A, 'the rest', cardsIn(26), 8000);
        out.n = await A.evaluate(rcards);
        out.at = await ctlAt();
      } finally {
        await release();
        await closeSearch();
      }
      check(name27, out.held && out.all && !['BODY', 'message'].includes(out.at), JSON.stringify(out));
    });

    // Round 13, #2: a result picked while the query typed again (the same
    // words) waits for its debounce stays selected and in context when that
    // search returns the same matches.
    const name28 = 'a result picked while the same query waits to run again stays selected and in context';
    await item(name28, async () => {
      await toGeneral();
      for (const t of ['tuffite pair one', 'tuffite pair two']) await say('theo', ch.general, t);
      const out = {};
      try {
        await ctrlF(A);
        await freshQuery();
        await type(A, 'tuffite pair');
        await searchKey(A, 'Enter');
        await waitFor(A, 'two', cardsIn(2), 10000);
        const before = await A.evaluate(`(window.searchRuns = 0, window.__countRuns ??= (() => { const f = window.fetch; window.fetch = function (...a) { try { if (JSON.parse(a[1]?.body ?? 'null')?.request?.command?.op === 'search') window.searchRuns++; } catch {} return f.apply(this, a); }; return true; })(), 0)`);
        await A.evaluate(`${INPUT}.focus()`);
        await typeKeys('tuffite pair');
        await downKey();
        out.picked = await softWait(A, 'picked', `!${q('#search-ctxbar')}.hidden && !!${q('#search-pane .rcard.on')}`, 8000);
        // The debounce's run has gone and come back.
        await until('run again', async () => (await A.evaluate('window.searchRuns')) > before, 8000).catch(() => {});
        await waitFor(A, 'settled', cardsIn(2), 8000);
        await frames();
        out.after = await A.evaluate(`({ on: ${q('#search-pane .rcard.on')}?.textContent.slice(0, 40) ?? null, bar: !${q('#search-ctxbar')}.hidden, jumped: !!${jumped} || !!document.querySelector('#feed .post[data-seq="' + (${q('#search-pane .rcard.on')}?.dataset.seq ?? -1) + '"]') })`);
        out.runs = await A.evaluate('window.searchRuns');
      } finally {
        await closeSearch();
      }
      check(name28, out.picked && out.runs > 0 && !!out.after?.on && out.after.bar, JSON.stringify(out));
    });

    // Round 13, #3: a run again over more than the host's 50 (61 loaded, the
    // last selected), its first reply held while a second match is edited:
    // the 61 stay, the selection and its bar never go, Load more does not
    // come back.
    const name29 = 'a result change over 61 loaded results keeps all 61 and the last one selected, its bar never gone, through a second change';
    await item(name29, async () => {
      const gneiss = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'gneiss-' + process.pid, kind: 'text', private: false })).channel_id;
      await waitFor(A, 'gneiss listed', `!!${q(`#channels button[data-id="${gneiss}"]`)}`, 15000);
      const notes = [];
      for (let i = 1; i <= 61; i++) notes.push((await say('theo', gneiss, 'gneiss band n' + i + 'x')).message);
      await toGeneral();
      const out = {};
      try {
        await ctrlF(A);
        await freshQuery();
        await type(A, 'gneiss band');
        await searchKey(A, 'Enter');
        await waitFor(A, 'page one', `${settled} && ${rcards} === 25 && !!${q('#search-pane .res-more')}`, 10000);
        await A.evaluate(`${q('#search-pane .res-more')}.click()`);
        await waitFor(A, 'page two', `${settled} && ${rcards} === 50 && !!${q('#search-pane .res-more:not([aria-disabled])')}`, 10000);
        await A.evaluate(`${q('#search-pane .res-more')}.click()`);
        await waitFor(A, 'all', cardsIn(61), 10000);
        await A.evaluate(`${q('#search-results')}.focus()`);
        await keyDown('End', 'End', 35);
        await waitFor(A, 'last shown', `!${q('#search-ctxbar')}.hidden && (${q('#search-pane .rcard.on')}?.textContent.includes('n1x') ?? false)`, 12000);
        await A.evaluate(`window.barGone = 0; new MutationObserver(() => { if (${q('#search-ctxbar')}.hidden || !document.querySelector('#search-pane .rcard.on')) window.barGone++; })
          .observe(document.body, { subtree: true, attributes: true, childList: true }); void 0`);
        // The run again's first reply held; a second match edited meanwhile.
        hold((c) => c.op === 'search' && c.cursor == null);
        out.first = await editSeen(gneiss, notes[30], 'gneiss band n31x edited');
        out.held = await until('run again held', async () => net.held.length === 1, 10000).then(() => true, () => false);
        out.second = await editSeen(gneiss, notes[20], 'gneiss band n21x edited', 2);
        await release();
        out.settled = await softWait(A, 'all again', `${cardsIn(61)} && !${q('#search-pane .res-more')}`, 15000);
        await frames();
        out.end = await A.evaluate(`({ n: ${rcards}, more: !!${q('#search-pane .res-more')}, on: ${q('#search-pane .rcard.on')}?.textContent.slice(0, 40) ?? null, bar: !${q('#search-ctxbar')}.hidden, gone: window.barGone })`);
      } finally {
        await release();
        await closeSearch();
      }
      check(name29, out.first > 0 && out.second > 0 && out.held && out.settled && out.end?.n === 61 && !out.end.more && (out.end.on ?? '').includes('n1x') && out.end.bar && out.end.gone === 0, JSON.stringify(out));
    });

    // Round 13, #4: a result shown from the host's window (its channel's
    // syncs failing; rows after it, so it is in the middle of the feed)
    // keeps its place once the cache brings it back (its row re-keyed from
    // the window's to the cache's) and the message above it grows (an edit
    // eight lines longer).
    const name30 = 'a result shown from the host’s window keeps its place after its row is cached and the message above it grows';
    await item(name30, async () => {
      const tephra = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'tephra-' + process.pid, kind: 'text', private: false })).channel_id;
      await waitFor(A, 'tephra listed', `!!${q(`#channels button[data-id="${tephra}"]`)}`, 15000);
      await click(A, `#channels button[data-id="${tephra}"]`);
      const kept = [];
      for (let i = 1; i <= 24; i++) kept.push((await say('theo', tephra, 'tephra filler ' + i)).message);
      await until('tephra kept', () => stored(A, tephra, kept[23].seq), 15000);
      await toGeneral();
      net.drop((c) => c.op === 'sync' && c.channel_id === tephra);
      const above = (await say('theo', tephra, 'tephra above line')).message;
      const hit = (await say('jules', tephra, 'tephra fresh marker')).message;
      // Rows after it too, so that it is drawn in the middle of the feed.
      for (let i = 1; i <= 12; i++) await say('theo', tephra, 'tephra later ' + i);
      const hitRow = (key) => `document.querySelector('#feed > [data-key="${key}${hit.message_id}"]')`;
      const out = {};
      try {
        await ctrlF(A);
        await freshQuery();
        await type(A, 'tephra fresh');
        await searchKey(A, 'Enter');
        await waitFor(A, 'card', cardWith('tephra fresh'), 10000);
        await searchKey(A, 'ArrowDown');
        out.window = await softWait(A, 'from the window', `!${q('#search-ctxbar')}.hidden && !!${hitRow('w:m:')}`, 12000);
        await frames();
        out.start = await A.evaluate(offsetOf(hitRow('w:m:')));
        // Syncs again; the next message brings a sync, which caches both.
        net.rules = net.rules.filter((r) => r.action !== 'drop');
        await say('theo', tephra, 'tephra nudge line');
        out.cached = await softWait(A, 'cached', `!!${hitRow('m:')}`, 15000);
        await frames();
        out.cachedAt = await A.evaluate(offsetOf(hitRow('m:')));
        await hostApi('theo', 'history', { op: 'edit_message', channel_id: tephra, message_id: above.message_id, body: 'tephra above line\na\nb\nc\nd\ne\nf\ng\nthe end' });
        await waitFor(A, 'edit drawn', `document.querySelector('#feed > [data-key="m:${above.message_id}"]')?.textContent.includes('the end') ?? false`, 15000);
        await frames();
        await frames();
        out.edited = await A.evaluate(offsetOf(hitRow('m:')));
      } finally {
        net.rules = net.rules.filter((r) => r.action !== 'drop');
        await closeSearch();
      }
      const inView = (x) => x && x.top >= -1 && x.bottom <= x.feed + 1;
      check(name30, out.window && out.cached && inView(out.start) && inView(out.edited) && Math.abs(out.edited.top - out.cachedAt.top) <= 2, JSON.stringify(out));
    });

    // Round 13, #5: a result taller than the feed at 820×560 (shown from its
    // middle; rows after it, so the feed can scroll past it), then 1440×900
    // without a scroll: it fits now, and shows whole.
    const name31 = 'a result taller than the feed at 820×560 shows whole once the window is large enough for it';
    await item(name31, async () => {
      await toGeneral();
      const tall = (await say('theo', ch.general, 'pumice tall marker\n' + Array.from({ length: 17 }, (_, i) => 'pumice line ' + (i + 1)).join('\n'))).message;
      for (let i = 1; i <= 16; i++) await say('jules', ch.general, 'pumice after ' + i);
      const row = `document.querySelector('#feed > [data-key="m:${tall.message_id}"]')`;
      const out = {};
      try {
        await size(A, 820, 560);
        await waitFor(A, 'compact', "document.body.dataset.layout === 'compact'");
        await ctrlF(A);
        await freshQuery();
        await type(A, 'pumice tall');
        await searchKey(A, 'Enter');
        await waitFor(A, 'card', cardWith('pumice tall'), 10000);
        await searchKey(A, 'ArrowDown');
        await waitFor(A, 'shown', `!${q('#search-ctxbar')}.hidden && !!${row}`, 12000);
        await frames();
        out.compact = await A.evaluate(offsetOf(row));
        await size(A, 1440, 900);
        await waitFor(A, 'wide', "document.body.dataset.layout === 'wide'");
        await frames();
        await frames();
        out.wide = await A.evaluate(offsetOf(row));
      } finally {
        await closeSearch();
        await toWide();
      }
      check(name31, !!out.compact && out.compact.height > out.compact.feed && !!out.wide && out.wide.height < out.wide.feed
        && out.wide.top >= -1 && out.wide.bottom <= out.wide.feed + 1, JSON.stringify(out));
    });

    // Review round 14.
    // Round 14, #1: the words changed and changed back within the typing's
    // debounce, the list scrolled to its end in between (which asks for the
    // next page): only the results' own search joins them, never a card of
    // the words typed meanwhile.
    const name32 = 'a next page asked for while the field held other words brings only the results’ own search, also once the words are back';
    await item(name32, async () => {
      const shale = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'shale-' + process.pid, kind: 'text', private: false })).channel_id;
      await waitFor(A, 'shale listed', `!!${q(`#channels button[data-id="${shale}"]`)}`, 15000);
      await say('theo', shale, 'granitestale lone line');
      for (let i = 1; i <= 26; i++) await say('theo', shale, 'marblecurrent line ' + i);
      await toGeneral();
      const out = {};
      try {
        await ctrlF(A);
        await freshQuery();
        await type(A, 'marblecurrent');
        await searchKey(A, 'Enter');
        await waitFor(A, 'page one', `${settled} && ${rcards} === 25 && !!${q('#search-pane .res-more')}`, 10000);
        await A.evaluate(`window.strayCard = false; new MutationObserver(() => { if ([...document.querySelectorAll('#search-pane .rcard')].some((c) => c.textContent.includes('granitestale'))) window.strayCard = true; })
          .observe(${q('#search-pane')}, { subtree: true, childList: true, characterData: true }); void 0`);
        hold((c) => c.op === 'search' && c.cursor != null);
        // Other words (their debounce running), the list scrolled to its end
        // (its scroll handled), the words back: all within the debounce.
        out.within = await A.evaluate(`(async () => { const t0 = performance.now(), i = ${INPUT}, l = ${q('#search-results')};
          i.value = 'granitestale'; i.dispatchEvent(new Event('input', { bubbles: true }));
          l.scrollTop = l.scrollHeight;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          i.value = 'marblecurrent'; i.dispatchEvent(new Event('input', { bubbles: true }));
          return Math.round(performance.now() - t0); })()`);
        out.held = await until('next page held', async () => net.held.length === 1, 5000).then(() => true, () => false);
        out.asked = net.held[0]?.cmd?.text ?? null;
        await release();
        out.all = await softWait(A, 'all', cardsIn(26), 10000);
        await frames();
        out.stray = await A.evaluate('window.strayCard');
        out.n = await A.evaluate(rcards);
      } finally {
        await release();
        await closeSearch();
      }
      check(name32, out.held && out.all && !out.stray, JSON.stringify(out));
    });

    // Round 14, #2: a result taller than the feed (820×560) opens at its
    // top, its match on its first line; one whose match is on its 22nd line
    // opens with that line in view.
    const name33 = 'a result taller than the feed opens with its matching words in view: its top for a match on the first line, that line for one further down';
    await item(name33, async () => {
      await toGeneral();
      const lines = (first, at) => Array.from({ length: 25 }, (_, i) => (i === at ? first : 'scoria filler ' + (i + 1))).join('\n');
      for (let i = 1; i <= 6; i++) await say('jules', ch.general, 'scoria before ' + i);
      const top = (await say('theo', ch.general, lines('rhyoliteflare opening', 0))).message;
      for (let i = 1; i <= 6; i++) await say('jules', ch.general, 'scoria between ' + i);
      const deep = (await say('theo', ch.general, lines('pumicedrift deep down', 21))).message;
      for (let i = 1; i <= 6; i++) await say('jules', ch.general, 'scoria after ' + i);
      const lineAt = (m, word) => `(() => { const row = document.querySelector('#feed > [data-key="m:${m.message_id}"]'), f = ${q('#feed')}; if (!row) return null;
        const w = document.createTreeWalker(row, NodeFilter.SHOW_TEXT); let n; while ((n = w.nextNode()) && !n.data.includes(${JSON.stringify(word)})) {}
        if (!n) return null; const r = document.createRange(); const i = n.data.indexOf(${JSON.stringify(word)}); r.setStart(n, i); r.setEnd(n, i + ${word.length});
        const a = r.getBoundingClientRect(), b = f.getBoundingClientRect(), box = row.getBoundingClientRect();
        return { top: Math.round(a.top - b.top), bottom: Math.round(a.bottom - b.top), row: Math.round(box.height), rowTop: Math.round(box.top - b.top), feed: f.clientHeight }; })()`;
      const out = {};
      try {
        await size(A, 820, 560);
        await waitFor(A, 'compact', "document.body.dataset.layout === 'compact'");
        for (const [label, m, word] of [['first', top, 'rhyoliteflare'], ['deep', deep, 'pumicedrift']]) {
          await ctrlF(A);
          await freshQuery();
          await type(A, word);
          await searchKey(A, 'Enter');
          await waitFor(A, 'card', cardWith(word), 10000);
          await searchKey(A, 'ArrowDown');
          await waitFor(A, 'shown', `!${q('#search-ctxbar')}.hidden && !!document.querySelector('#feed > [data-key="m:${m.message_id}"]')`, 12000);
          await frames();
          await frames();
          out[label] = await A.evaluate(lineAt(m, word));
          await closeSearch();
        }
      } finally {
        await closeSearch();
        await toWide();
      }
      const seen = (x) => !!x && x.row > x.feed && x.top >= 0 && x.bottom <= x.feed;
      check(name33, seen(out.first) && out.first.rowTop >= -1 && seen(out.deep), JSON.stringify(out));
    });

    // Round 14, #3: a run again over 61 results (the last selected) where
    // the host answers a page with nothing but a cursor (it stopped at its
    // scan cap): it goes on to the rest, and the 61, the selection and its
    // bar stay throughout.
    const name34 = 'a run again that meets an empty page with a cursor goes on: 61 results kept, the last one selected and its bar never gone';
    await item(name34, async () => {
      const calcite = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'calcite-' + process.pid, kind: 'text', private: false })).channel_id;
      await waitFor(A, 'calcite listed', `!!${q(`#channels button[data-id="${calcite}"]`)}`, 15000);
      const notes = [];
      for (let i = 1; i <= 61; i++) notes.push((await say('theo', calcite, 'calcite vein n' + i + 'x')).message);
      await toGeneral();
      const out = {};
      try {
        await ctrlF(A);
        await freshQuery();
        await type(A, 'calcite vein');
        await searchKey(A, 'Enter');
        await waitFor(A, 'page one', `${settled} && ${rcards} === 25 && !!${q('#search-pane .res-more')}`, 10000);
        await A.evaluate(`${q('#search-pane .res-more')}.click()`);
        await waitFor(A, 'page two', `${settled} && ${rcards} === 50 && !!${q('#search-pane .res-more:not([aria-disabled])')}`, 10000);
        await A.evaluate(`${q('#search-pane .res-more')}.click()`);
        await waitFor(A, 'all', cardsIn(61), 10000);
        await A.evaluate(`${q('#search-results')}.focus()`);
        await keyDown('End', 'End', 35);
        await waitFor(A, 'last shown', `!${q('#search-ctxbar')}.hidden && (${q('#search-pane .rcard.on')}?.textContent.includes('n1x') ?? false)`, 12000);
        await A.evaluate(`window.barGone = 0; new MutationObserver(() => { if (${q('#search-ctxbar')}.hidden || !document.querySelector('#search-pane .rcard.on')) window.barGone++; })
          .observe(document.body, { subtree: true, attributes: true, childList: true }); void 0`);
        // The run again's first page after its first (a cursor, limit 50)
        // answered empty, with the cursor it was asked with.
        let asked = null;
        out.emptied = 0;
        net.rules.push({ stage: 'response', once: true, action: 'rewrite',
          match: (c) => { if (c.op === 'search' && c.cursor != null && c.limit === 50) { asked = c.cursor; return true; } return false; },
          fn: (d) => { out.emptied++; d.result.results = []; d.result.cursor = asked; return d; } });
        out.edits = await editSeen(calcite, notes[60], 'calcite vein n61x edited');
        out.settled = await softWait(A, 'all again', `${cardsIn(61)} && !${q('#search-pane .res-more')} && !${q('#search-pane .rcard')}.textContent.includes('Edited, updating')`, 15000);
        await frames();
        out.end = await A.evaluate(`({ n: ${rcards}, on: ${q('#search-pane .rcard.on')}?.textContent.slice(0, 40) ?? null, bar: !${q('#search-ctxbar')}.hidden, gone: window.barGone })`);
      } finally {
        net.rules = net.rules.filter((r) => r.action !== 'rewrite');
        await closeSearch();
      }
      check(name34, out.edits > 0 && out.emptied === 1 && out.settled && out.end?.n === 61 && (out.end.on ?? '').includes('n1x') && out.end.bar && out.end.gone === 0, JSON.stringify(out));
    });

    // Review round 15. Words placed as the feed draws them; the measure
    // finds each word where it stands as a word of its own.
    // The row of message `m` and where in the feed its first whole-word
    // `word` is drawn (top, bottom), with the row's and the feed's height.
    const wordAt = (m, word) => `(() => { const row = document.querySelector('#feed > [data-key="m:${m.message_id}"]'), f = ${q('#feed')}; if (!row) return null;
      const re = new RegExp('(?<![\\\\p{L}\\\\p{N}_])' + ${JSON.stringify(word)} + '(?![\\\\p{L}\\\\p{N}_])', 'u');
      const w = document.createTreeWalker(row.querySelector('.post-main') || row, NodeFilter.SHOW_TEXT); let n, hit = null;
      while (!hit && (n = w.nextNode())) hit = n.data.match(re);
      if (!hit) return null; const r = document.createRange(); r.setStart(n, hit.index); r.setEnd(n, hit.index + hit[0].length);
      const a = r.getBoundingClientRect(), b = f.getBoundingClientRect(), box = row.getBoundingClientRect();
      return { top: Math.round(a.top - b.top), bottom: Math.round(a.bottom - b.top), row: Math.round(box.height), feed: f.clientHeight }; })()`;
    const inView = (x) => !!x && x.row > x.feed && x.top >= 0 && x.bottom <= x.feed;
    // A result opened from search (Down in the field): whether it was shown
    // (its bar up), then where `word` is once the bar and the feed settle.
    const openResult = async (m, word) => {
      await ctrlF(A);
      await freshQuery();
      await type(A, word);
      await searchKey(A, 'Enter');
      await waitFor(A, 'card', cardWith(word), 10000);
      await searchKey(A, 'ArrowDown');
      const shown = await softWait(A, 'shown', `!${q('#search-ctxbar')}.hidden && !!document.querySelector('#feed > [data-key="m:${m.message_id}"]')`, 8000);
      await frames();
      await frames();
      await new Promise((r) => setTimeout(r, 400));
      return { shown, at: await A.evaluate(wordAt(m, word)) };
    };
    let tuff = null;
    const tuffChannel = async () => {
      if (tuff == null) {
        tuff = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'tuff-' + process.pid, kind: 'text', private: false })).channel_id;
        await waitFor(A, 'tuff listed', `!!${q(`#channels button[data-id="${tuff}"]`)}`, 15000);
      }
      return tuff;
    };
    const tuffLines = (n) => Array.from({ length: n }, (_, i) => 'tuffpad row ' + (i + 1)).join('\n');

    // Round 15, #1: a live edit to a result (its sync read just after other
    // words were typed, within their debounce) runs the results' own search
    // again; the words typed still run once their debounce is over, with no
    // Enter.
    const name35 = 'a live edit to a result while other words wait out their debounce: those words still run, without Enter';
    await item(name35, async () => {
      await toGeneral();
      const orbit = (await say('theo', ch.general, 'cedarorbit original hit')).message;
      await say('theo', ch.general, 'elmvector new query hit');
      const out = {};
      try {
        await ctrlF(A);
        await freshQuery();
        await type(A, 'cedarorbit');
        await searchKey(A, 'Enter');
        await waitFor(A, 'cedarorbit', cardWith('cedarorbit'), 10000);
        // The sync that brings the edit: the other words typed (an input
        // event, their debounce started) just before the page reads it.
        await A.evaluate(`(() => { window.typedAt = null; const raw = window.fetch;
          window.fetch = async function (...args) {
            const res = await raw.apply(this, args);
            let op = null;
            try { op = JSON.parse(args[1]?.body ?? 'null')?.request?.command?.op ?? null; } catch {}
            if (window.typedAt === null && op === 'sync' && (await res.clone().text()).includes('cedarorbit edited signal')) {
              window.typedAt = performance.now();
              const i = ${INPUT}; i.value = 'elmvector'; i.setSelectionRange(9, 9); i.dispatchEvent(new Event('input', { bubbles: true }));
            }
            return res;
          };
          window.unwrapFetch = () => { window.fetch = raw; }; })()`);
        out.edits = 0;
        for (let n = 1; n <= 3 && !out.typed; n++) {
          out.edits = n;
          await hostApi('theo', 'history', { op: 'edit_message', channel_id: ch.general, message_id: orbit.message_id, body: 'cedarorbit edited signal ' + n });
          out.typed = await softWait(A, 'typed', 'window.typedAt !== null', 8000);
        }
        out.ran = await softWait(A, 'the words typed', `${cardWith('elmvector')} && ![...document.querySelectorAll('#search-pane .rcard')].some((c) => c.textContent.includes('cedarorbit'))`, 5000);
        out.end = await A.evaluate(`({ field: ${INPUT}.value, cards: [...document.querySelectorAll('#search-pane .rcard')].map((c) => c.textContent.slice(0, 40)) })`);
      } finally {
        await A.evaluate('window.unwrapFetch?.(); window.unwrapFetch = null; void 0');
        await closeSearch();
      }
      check(name35, out.typed && out.ran && out.end?.field === 'elmvector', JSON.stringify(out));
    });

    // Round 15, #2: a result taller than the feed (820×560) whose match is
    // on its last line, after letters whose lower case is longer (İ): it
    // opens, its bar up, the match in view.
    const name36 = 'a tall result with İ before its match opens (no error) with the match in view';
    await item(name36, async () => {
      const c = await tuffChannel();
      const m = (await say('theo', c, tuffLines(22) + '\nİİİ unicrash')).message;
      await toGeneral();
      let out = null;
      try {
        await size(A, 820, 560);
        await waitFor(A, 'compact', "document.body.dataset.layout === 'compact'");
        out = await openResult(m, 'unicrash');
      } finally {
        await closeSearch();
        await toWide();
      }
      check(name36, out?.shown && inView(out.at), JSON.stringify(out));
    });

    // Round 15, #3: the same, its first line holding the word inside a
    // longer one (prelandingneedle): the word itself, on its last line, is
    // what comes into view.
    const name37 = 'a tall result opens at its whole-word match, not at the same letters inside an earlier word';
    await item(name37, async () => {
      const c = await tuffChannel();
      const m = (await say('theo', c, 'prelandingneedle decoy\n' + tuffLines(24) + '\nlandingneedle actual match')).message;
      await toGeneral();
      let out = null;
      try {
        await size(A, 820, 560);
        await waitFor(A, 'compact', "document.body.dataset.layout === 'compact'");
        out = await openResult(m, 'landingneedle');
      } finally {
        await closeSearch();
        await toWide();
      }
      check(name37, out?.shown && inView(out.at), JSON.stringify(out));
    });

    // Round 15, #4: a tall result's match stays in view as the feed changes
    // size with nobody scrolling: search's bar mounting above it (820×560,
    // its match on the last line, at lengths around the bar's height), and
    // a window narrowed from 1440×900 (its lines wrapping more) to 820×560
    // and to a phone.
    const name38 = 'a tall result’s match stays in view when search’s bar mounts and when the window is resized';
    await item(name38, async () => {
      const c = await tuffChannel();
      const words = ['barclipalpha', 'barclipbravo', 'barclipcharlie', 'barclipdelta', 'barclipecho'];
      const bars = [];
      for (const [k, w] of words.entries()) bars.push([(await say('theo', c, '||spoileronly marker and ' + w + '||\n' + tuffLines(20 + k) + '\n' + w + ' in the open')).message, w]);
      const wrap = (await say('theo', c, Array.from({ length: 16 }, (_, i) => 'wrapping '.repeat(17) + i).join('\n') + '\nresizedrift location\n' + tuffLines(4))).message;
      await toGeneral();
      const out = { bar: {} };
      try {
        await size(A, 820, 560);
        await waitFor(A, 'compact', "document.body.dataset.layout === 'compact'");
        for (const [m, w] of bars) {
          out.bar[w] = await openResult(m, w);
          await closeSearch();
        }
        await toWide();
        out.wide = await openResult(wrap, 'resizedrift');
        await size(A, 820, 560);
        await waitFor(A, 'compact', "document.body.dataset.layout === 'compact'");
        await frames();
        await new Promise((r) => setTimeout(r, 400));
        out.compact = await A.evaluate(wordAt(wrap, 'resizedrift'));
        await toPhone();
        await frames();
        await new Promise((r) => setTimeout(r, 400));
        out.phone = await A.evaluate(wordAt(wrap, 'resizedrift'));
      } finally {
        await closeSearch();
        await toWide();
      }
      const fits = (x) => !!x && x.top >= 0 && x.bottom <= x.feed;
      check(name38, Object.values(out.bar).every((x) => x.shown && inView(x.at)) && out.wide?.shown && fits(out.wide.at) && inView(out.compact) && inView(out.phone), JSON.stringify(out));
    });

    // Review round 16. Placement by the host's own tokens (FTS5 unicode61).
    // Where in the feed the line holding `text` (literal, unique in the row's
    // words) is drawn, with the row's and the feed's height; null if absent.
    const lineAt = (m, text) => `(() => { const row = document.querySelector('#feed > [data-key="m:${m.message_id}"]'), f = ${q('#feed')}; if (!row) return null;
      const w = document.createTreeWalker(row.querySelector('.post-main') || row, NodeFilter.SHOW_TEXT); let n, i = -1;
      while ((n = w.nextNode()) && (i = n.data.indexOf(${JSON.stringify(text)})) < 0) {}
      if (!n) return null; const r = document.createRange(); r.setStart(n, i); r.setEnd(n, i + ${text.length});
      const a = r.getBoundingClientRect(), b = f.getBoundingClientRect(), box = row.getBoundingClientRect();
      return { top: Math.round(a.top - b.top), bottom: Math.round(a.bottom - b.top), row: Math.round(box.height), feed: f.clientHeight,
        concealed: row.querySelectorAll('.spoiler:not(.is-revealed)').length }; })()`;
    // A result opened from search (`query` typed as is, Down in the field) at
    // 820×560: whether it was shown, and where its line `text` is then.
    const openAt = async (m, query, text) => {
      await ctrlF(A);
      await freshQuery();
      await type(A, query);
      await searchKey(A, 'Enter');
      await waitFor(A, 'card', `${settled} && !!document.querySelector('#search-pane .rcard')`, 10000);
      await searchKey(A, 'ArrowDown');
      const shown = await softWait(A, 'shown', `!${q('#search-ctxbar')}.hidden && !!document.querySelector('#feed > [data-key="m:${m.message_id}"]')`, 8000);
      await softWait(A, 'matching line placed', `(${inView})(${lineAt(m, text)})`, 8000);
      return { shown, at: await A.evaluate(lineAt(m, text)) };
    };
    const compact = async () => {
      await size(A, 820, 560);
      await waitFor(A, 'compact', "document.body.dataset.layout === 'compact'");
    };
    // Opens each [message, query, line] at 820×560: their results by label.
    const openEach = async (cases) => {
      const out = {};
      try {
        await compact();
        for (const [label, m, query, text] of cases) {
          out[label] = await openAt(m, query, text);
          await closeSearch();
        }
      } finally {
        await closeSearch();
        await toWide();
      }
      return out;
    };
    const fence = '`'.repeat(3);

    // Round 16, #1: a spoiler is the host's mask, a word boundary: the words
    // on either side of a concealed one never join (`splice||…||needle`
    // is not `spliceneedle`), and a word just after one still counts. The
    // spoilers stay concealed.
    const name39 = 'a concealed spoiler separates words as the host’s mask does: no joined decoy, no lost match beside it, nothing revealed';
    await item(name39, async () => {
      const c = await tuffChannel();
      const splice = (await say('theo', c, 'splice||concealed||needle decoy\n' + tuffLines(24) + '\nspliceneedle actual match\n' + tuffLines(14))).message;
      const bound = (await say('theo', c, tuffLines(24) + '\nleftword||concealed||maskboundary actual match\n' + tuffLines(14))).message;
      await toGeneral();
      const out = await openEach([['splice', splice, 'spliceneedle ', 'spliceneedle actual match'], ['boundary', bound, 'maskboundary ', 'maskboundary actual match']]);
      check(name39, Object.values(out).every((x) => x.shown && inView(x.at) && x.at.concealed === 1), JSON.stringify(out));
    });

    // Round 16, #2: the host's token boundaries: an underscore separates
    // (`prefixnee` finds `prefixneedle` in `alpha_prefixneedle_suffix`); a
    // combining accent (U+0301) and an emoji newer than SQLite's Unicode
    // table (🦊) do not, so `cafe\u0301needle` and `emojidecoy🦊tail` are no
    // match for `cafe` and `emojidecoy`.
    const name40 = 'placement splits words where the host’s tokenizer does: at an underscore, not at a combining accent or a newer emoji';
    await item(name40, async () => {
      const c = await tuffChannel();
      const under = (await say('theo', c, tuffLines(24) + '\nalpha_prefixneedle_suffix actual match\n' + tuffLines(14))).message;
      const accent = (await say('theo', c, 'cafe\u0301needle decoy\n' + tuffLines(24) + '\ncafe actual match\n' + tuffLines(14))).message;
      const fox = (await say('theo', c, 'emojidecoy\u{1F98A}tail decoy\n' + tuffLines(24) + '\nemojidecoy actual match\n' + tuffLines(14))).message;
      await toGeneral();
      const out = await openEach([
        ['underscore', under, 'prefixnee', 'alpha_prefixneedle_suffix actual match'],
        ['accent', accent, 'cafe ', 'cafe actual match'],
        ['emoji', fox, 'emojidecoy ', 'emojidecoy actual match'],
      ]);
      check(name40, Object.values(out).every((x) => x.shown && inView(x.at)), JSON.stringify(out));
    });

    // Round 16, #3: a live edit to the result shown: its matching line stays
    // in view, as the host marks it now: `ÉDITFINDER` edited to
    // `EDITFINDER` on the same line, and a prefix match edited onto a line
    // further down (`movefinderalpha` on the 23rd, `movefinderbravo` on the
    // 40th).
    const name41 = 'a live edit to the result shown keeps its matching line in view, also when the edit moves it';
    await item(name41, async () => {
      const c = await tuffChannel();
      const same = (await say('theo', c, tuffLines(22) + '\nÉDITFINDER previous\n' + tuffLines(14))).message;
      const moved = (await say('theo', c, tuffLines(22) + '\nmovefinderalpha previous\n' + tuffLines(30))).message;
      await toGeneral();
      const out = {};
      try {
        await compact();
        for (const [label, m, query, before, body, after] of [
          ['same', same, 'editfinder ', 'ÉDITFINDER previous', tuffLines(22) + '\nEDITFINDER replaced\n' + tuffLines(14), 'EDITFINDER replaced'],
          ['moved', moved, 'movefind', 'movefinderalpha previous', tuffLines(39) + '\nmovefinderbravo replaced\n' + tuffLines(13), 'movefinderbravo replaced'],
        ]) {
          const x = out[label] = await openAt(m, query, before);
          await hostApi('theo', 'history', { op: 'edit_message', channel_id: c, message_id: m.message_id, body });
          x.refreshed = await softWait(A, 'refreshed', `(${q('#search-pane .rcard.on')}?.textContent.includes(${JSON.stringify(after.split(' ')[0])}) ?? false) && !${q('#search-pane .rcard.on')}.textContent.includes('Edited, updating')`, 15000);
          await waitFor(A, 'edited match placed in view', `(${inView})(${lineAt(m, after)})`);
          x.after = await A.evaluate(lineAt(m, after));
          await closeSearch();
        }
      } finally {
        await closeSearch();
        await toWide();
      }
      check(name41, Object.values(out).every((x) => x.shown && inView(x.at) && x.refreshed && inView(x.after)), JSON.stringify(out));
    });

    // Round 16, #4: a code block's toolbar (its Copy label) is not the
    // message's words: `copy` is placed at the line that says it.
    const name42 = 'a code block’s Copy label is not a match: the message’s own word is placed';
    await item(name42, async () => {
      const c = await tuffChannel();
      const m = (await say('theo', c, fence + '\ntrue\n' + fence + '\n' + tuffLines(22) + '\ncopy actual match\n' + tuffLines(14))).message;
      await toGeneral();
      const out = await openEach([['copy', m, 'copy ', 'copy actual match']]);
      check(name42, out.copy.shown && inView(out.copy.at), JSON.stringify(out));
    });

    // Round 16, #5: a match far along a code line wider than its block: the
    // block (only) scrolls sideways to it; the feed and the page do not.
    const name43 = 'a match beyond a code block’s width is scrolled into view in that block, the feed and page not moved sideways';
    await item(name43, async () => {
      const c = await tuffChannel();
      const m = (await say('theo', c, tuffLines(12) + '\n' + fence + 'js\n' + ' '.repeat(130) + 'const codefaraway = 42;\n' + tuffLines(7) + '\n' + fence)).message;
      await toGeneral();
      let out = null;
      try {
        await compact();
        out = await openAt(m, 'codefaraway', 'codefaraway');
        out.side = await A.evaluate(`(() => { const row = document.querySelector('#feed > [data-key="m:${m.message_id}"]'), pre = row?.querySelector('pre.code'), f = ${q('#feed')}; if (!pre) return null;
          const w = document.createTreeWalker(pre, NodeFilter.SHOW_TEXT); let n, i = -1; while ((n = w.nextNode()) && (i = n.data.indexOf('codefaraway')) < 0) {}
          if (!n) return null; const r = document.createRange(); r.setStart(n, i); r.setEnd(n, i + 11); const a = r.getBoundingClientRect(), p = pre.getBoundingClientRect();
          return { left: Math.round(a.left - p.left), right: Math.round(a.right - p.left), width: pre.clientWidth, scrolled: pre.scrollLeft, feed: f.scrollLeft, page: document.scrollingElement.scrollLeft }; })()`);
      } finally {
        await closeSearch();
        await toWide();
      }
      const s = out?.side;
      check(name43, out?.shown && !!s && s.left >= 0 && s.right <= s.width && s.scrolled > 0 && s.feed === 0 && s.page === 0, JSON.stringify(out));
    });

    // Round 16, #6: the shared helper against SQLite's own unicode61
    // (node:sqlite): every code point below U+3000 and a sample above, each
    // between, after and before letters; and cards mark what the host's
    // highlight() marks.
    const name44 = 'the client’s tokens are SQLite unicode61’s (remove_diacritics 2), and placement finds what the host marks';
    await item(name44, async () => {
      const { DatabaseSync } = await import('node:sqlite');
      const db = new DatabaseSync(':memory:');
      db.exec("CREATE VIRTUAL TABLE t USING fts5(body, tokenize = 'unicode61 remove_diacritics 2'); CREATE VIRTUAL TABLE v USING fts5vocab(t, instance);");
      const docs = [];
      for (let cp = 0; cp < 0x110000; cp += cp < 0x3000 ? 1 : 97) {
        if (cp >= 0xd800 && cp <= 0xdfff) continue;
        const ch = String.fromCodePoint(cp);
        docs.push('ab' + ch + 'cd', ch + 'ab', 'x' + ch);
      }
      const ins = db.prepare('INSERT INTO t (rowid, body) VALUES (?, ?)');
      db.exec('BEGIN');
      docs.forEach((d, i) => ins.run(i + 1, d));
      db.exec('COMMIT');
      const counts = new Map(db.prepare('SELECT doc, count(*) AS n FROM v GROUP BY doc').all().map((r) => [Number(r.doc), Number(r.n)]));
      const tokens = searchModule.hostTokens;
      const wrong = typeof tokens !== 'function' ? ['no hostTokens'] : docs.filter((d, i) => tokens(d).length !== (counts.get(i + 1) ?? 0)).slice(0, 5);
      // Placement's spans: the host's highlight() against termSpans, given the
      // host's marked words (as a result's excerpt gives them). Rewritten in
      // round 19 (R1): cards no longer mark words themselves.
      db.exec('DELETE FROM t');
      const marks = [
        ['alpha_prefixneedle_suffix and prefixneedle', 'prefixnee*'],
        ['cafe\u0301needle then cafe here', '"cafe"'],
        ['emojidecoy\u{1F98A}tail then emojidecoy', '"emojidecoy"'],
        ['x\u{1F600}smile and smile', '"smile"'],
        ['ÉDITFINDER and editfinder', '"editfinder"'],
        ['splice\u2592\u2592needle spliceneedle', '"spliceneedle"'],
      ];
      const differ = [];
      for (const [text, match] of marks) {
        db.exec('DELETE FROM t');
        ins.run(1, text);
        const h = db.prepare("SELECT highlight(t, 0, '\u0001', '\u0002') AS h FROM t WHERE t MATCH ?").get(match)?.h ?? '';
        const want = [...h.matchAll(/\u0001([^\u0002]*)\u0002/g)].map((x) => x[1]);
        const got = searchModule.termSpans(text, [...new Set(want)]).map(([a, b]) => text.slice(a, b));
        if (JSON.stringify(got) !== JSON.stringify(want)) differ.push({ text, want, got });
      }
      db.close();
      check(name44, !wrong.length && !differ.length, JSON.stringify({ docs: docs.length, wrong, differ }));
    });

    // Review round 17. The host's folding, phrases and a live edit's code.
    // The first card's marked words, and its text.
    const firstCard = `(() => { const c = document.querySelector('#search-pane .rcard'); return c && { marks: [...c.querySelectorAll('mark')].map((m) => m.textContent), text: c.querySelector('.txt')?.textContent ?? '' }; })()`;
    // A message `body` posted in #general, drawn in the feed (so this device
    // keeps it: its card shows its words as kept here).
    const keptInGeneral = async (body, shows) => {
      await toGeneral();
      const m = (await say('theo', ch.general, body)).message;
      await waitFor(A, 'in the feed', `!!${post(shows)}`, 10000);
      return m;
    };

    // Round 17, #1: folding as the host's: a Greek tonos is not removed
    // (ή is not η). The card marks the host's words, not the unaccented
    // ones, and the result opens at them.
    const name45 = 'cards and placement fold accents as the host does: ή is not η';
    await item(name45, async () => {
      const long = await keptInGeneral('η decoy\n' + tuffLines(24) + '\nή πραγματικό\n' + tuffLines(14), 'ή πραγματικό');
      await keptInGeneral('η accentdecoy alongside ή cardproof', 'ή cardproof');
      const out = {};
      try {
        await ctrlF(A);
        await freshQuery();
        await type(A, 'ή cardproof ');
        await searchKey(A, 'Enter');
        await waitFor(A, 'short card', cardWith('cardproof'), 10000);
        out.short = await A.evaluate(firstCard);
        await closeSearch();
        await compact();
        Object.assign(out, await openAt(long, 'ή πραγματικό ', 'ή πραγματικό'));
        out.long = await A.evaluate(firstCard);
      } finally {
        await closeSearch();
        await toWide();
      }
      const only = (x, want) => !!x && x.marks.length > 0 && x.marks.every((t) => want.includes(t)) && want.every((t) => x.marks.includes(t));
      check(name45, only(out.short, ['ή', 'cardproof']) && only(out.long, ['ή', 'πραγματικό']) && out.shown && inView(out.at), JSON.stringify(out));
    });

    // Round 17, #2: no phrase runs across a code block: `glacierword`, a
    // code block, `orchidword` is not the phrase `glacierword_orchidword`,
    // which the card marks where the host did (since round 19, R1: the
    // card is the host's excerpt).
    const name46 = 'a card marks no phrase across a code block: the host’s glacierword_orchidword is marked';
    await item(name46, async () => {
      const m = await keptInGeneral('glacierword\n' + fence + '\nintervening\n' + fence + '\norchidword decoy\n' + tuffLines(24) + '\nglacierword_orchidword actual match\n' + tuffLines(14), 'glacierword_orchidword actual');
      const out = {};
      try {
        await compact();
        Object.assign(out, await openAt(m, 'glacierword_orchidword ', 'glacierword_orchidword actual match'));
        out.card = await A.evaluate(firstCard);
      } finally {
        await closeSearch();
        await toWide();
      }
      check(name46, !!out.card && out.card.marks.length > 0 && out.card.marks.every((t) => t === 'glacierword_orchidword') && out.card.text.includes('glacierword_orchidword actual')
        && out.shown && inView(out.at), JSON.stringify(out));
    });

    // Round 17, #3: a live edit to a result whose match is far along a code
    // line: the redrawn block is scrolled sideways to the new match too.
    const name47 = 'a live edit to a result in a wide code block keeps the new match in view sideways';
    await item(name47, async () => {
      const c = await tuffChannel();
      const code = (n, word) => tuffLines(12) + '\n' + fence + '\n' + 'uniform '.repeat(n) + 'codewheel ' + word + '\n' + fence + '\n' + tuffLines(12);
      const m = (await say('theo', c, code(24, 'original'))).message;
      await toGeneral();
      const side = `(() => { const row = document.querySelector('#feed > [data-key="m:${m.message_id}"]'), pre = row?.querySelector('pre.code'); if (!pre) return null;
        const w = document.createTreeWalker(pre, NodeFilter.SHOW_TEXT); let n, i = -1; while ((n = w.nextNode()) && (i = n.data.indexOf('codewheel')) < 0) {}
        if (!n) return null; const r = document.createRange(); r.setStart(n, i); r.setEnd(n, i + 9); const a = r.getBoundingClientRect(), p = pre.getBoundingClientRect();
        return { left: Math.round(a.left - p.left), right: Math.round(a.right - p.left), width: pre.clientWidth, scrolled: pre.scrollLeft }; })()`;
      const out = {};
      try {
        await compact();
        out.open = await openAt(m, 'codewheel ', 'codewheel');
        out.before = await A.evaluate(side);
        await hostApi('theo', 'history', { op: 'edit_message', channel_id: c, message_id: m.message_id, body: code(32, 'replaced') });
        out.refreshed = await softWait(A, 'refreshed', `(${q('#search-pane .rcard.on')}?.textContent.includes('replaced') ?? false) && !${q('#search-pane .rcard.on')}.textContent.includes('Edited, updating')`, 15000);
        await frames();
        await frames();
        await new Promise((r) => setTimeout(r, 400));
        out.after = await A.evaluate(side);
        out.bar = await A.evaluate(`!${q('#search-ctxbar')}.hidden`);
      } finally {
        await closeSearch();
        await toWide();
      }
      const seen = (s) => !!s && s.scrolled > 0 && s.left >= 0 && s.right <= s.width;
      check(name47, out.open?.shown && seen(out.before) && out.refreshed && out.bar && seen(out.after), JSON.stringify(out));
    });

    // Round 17, #4: the client's folding against SQLite's own (node:sqlite,
    // unicode61 remove_diacritics 2): for each word as a query, the words
    // it MATCHes, there and by termSpans: accented Latin, a Greek tonos,
    // Cyrillic й, ß, İ and ı, a title-case digraph, fullwidth, ligatures.
    const name48 = 'the client’s folding matches the documents SQLite’s unicode61 matches: accented Latin, Greek tonos, Cyrillic й and more';
    await item(name48, async () => {
      const { DatabaseSync } = await import('node:sqlite');
      const db = new DatabaseSync(':memory:');
      db.exec("CREATE VIRTUAL TABLE t USING fts5(body, tokenize = 'unicode61 remove_diacritics 2')");
      const words = ['cafe', 'café', 'CAFÉ', 'cafè', 'cafe\u0301', 'η', 'ή', 'Ή', 'Η', 'ὴ', 'ῆ', 'ΰ', 'υ', 'ϋ', 'и', 'й', 'Й', 'ё', 'е', 'Ё',
        'ß', 'ss', 'ẞ', 'İ', 'i', 'ı', 'I', 'ǅ', 'ǆ', 'Ǆ', 'Ａ', 'ａ', 'a', 'ﬁ', 'fi', 'ø', 'o', 'ł', 'l', 'æ', 'ệ', 'e', 'ñ', 'n', 'ç', 'c', 'Å', 'å', 'ő', 'Ω', 'ω', 'ώ', 'ǰ', 'j', '𐐀', '𐐨'];
      const ins = db.prepare('INSERT INTO t (rowid, body) VALUES (?, ?)');
      words.forEach((w, i) => ins.run(i + 1, w));
      const find = db.prepare('SELECT rowid FROM t WHERE t MATCH ? ORDER BY rowid');
      const differ = [];
      for (const q of words) {
        const want = find.all('"' + q + '"').map((r) => words[Number(r.rowid) - 1]);
        const got = words.filter((d) => searchModule.termSpans(d, [q]).length > 0);
        if (JSON.stringify(got) !== JSON.stringify(want)) differ.push({ q, want, got });
      }
      db.close();
      check(name48, !differ.length, JSON.stringify(differ.slice(0, 6)));
    });

    // Review round 18. Cards show the host's excerpt as it is (R1); no
    // in-band phrase break (R2); only reader input lets a hold go (R3).
    // The host's replies to searches for `word`, as the page gets them.
    const replies = (word) => {
      const seen = [];
      net.rules.push({ stage: 'response', once: false, action: 'rewrite', match: (c) => c.op === 'search' && String(c.text ?? '').includes(word), fn: (d) => { seen.push(d); return d; } });
      return seen;
    };
    const unrecord = () => { net.rules = net.rules.filter((r) => r.action !== 'rewrite'); };
    // A host excerpt as a card draws it: [text, marks], white space one space.
    const hostCard = (excerpt) => {
      const parts = (excerpt ?? []).map((p) => String(p).replace(/\s+/g, ' '));
      return { text: parts.join('').replace(/^ /, ''), marks: parts.filter((p, k) => k % 2 && p).map((p) => p.trim()) };
    };
    // The first card against the host's first result: its marks are the
    // host's, in order, and its text is the host's (clipped).
    const verbatim = (card, excerpt) => {
      if (!card || !excerpt) return false;
      const host = hostCard(excerpt), text = card.text.replace(/^…/, '').replace(/…$/, '');
      return card.marks.length > 0 && host.text.includes(text) && card.marks.every((m, i) => host.marks.includes(m)) && card.marks[0] === host.marks[0];
    };

    // Round 18, #1: the card shows the host's excerpt and marks, so the
    // occurrence the host marked (in code: `CODEPROOF`'s line, or a code
    // block's `shortneedle`) is the one shown, never a prose one chosen here.
    const name49 = 'a card shows the host’s excerpt and marks as they are: the code occurrence the host marked, not a prose one';
    await item(name49, async () => {
      await keptInGeneral('before message\n' + fence + '\none two repeatedmark three four CODEPROOF\n' + fence + '\n' + Array.from({ length: 24 }, (_, i) => 'before row ' + i).join('\n') + '\none two repeatedmark three four PROSEDECOY\nlast line', 'PROSEDECOY');
      await keptInGeneral(fence + '\nshortneedle\n' + fence + '\none two shortneedle FAKE and other prose', 'FAKE and other');
      const out = {};
      try {
        for (const [label, word] of [['long', 'repeatedmark'], ['short', 'shortneedle']]) {
          const seen = replies(word);
          await ctrlF(A);
          await freshQuery();
          await type(A, word + ' ');
          await searchKey(A, 'Enter');
          await waitFor(A, 'card', cardWith(word), 10000);
          out[label] = { card: await A.evaluate(firstCard), host: hostCard(seen.at(-1)?.result?.results?.[0]?.excerpt) };
          out[label].ok = verbatim(out[label].card, seen.at(-1)?.result?.results?.[0]?.excerpt);
          unrecord();
          await closeSearch();
        }
      } finally {
        unrecord();
        await closeSearch();
      }
      check(name49, out.long?.ok && out.long.card.text.includes('CODEPROOF') && out.short?.ok, JSON.stringify(out));
    });

    // Round 18, #2: a host mark across a line break (the phrase
    // `azurepart_rubyend` over two lines) is one mark on the card.
    const name50 = 'a host mark across a line break stays one mark on the card';
    await item(name50, async () => {
      await keptInGeneral('head azurepart\nrubyend tail', 'rubyend tail');
      let card = null;
      try {
        await ctrlF(A);
        await freshQuery();
        await type(A, 'azurepart_rubyend ');
        await searchKey(A, 'Enter');
        await waitFor(A, 'card', cardWith('azurepart'), 10000);
        card = await A.evaluate(firstCard);
      } finally {
        await closeSearch();
      }
      check(name50, !!card && card.marks.length === 1 && card.marks[0] === 'azurepart rubyend' && card.text.includes('head azurepart rubyend tail'), JSON.stringify(card));
    });

    // Round 18, #3: a literal U+2029 in a message is the host's separator
    // and nothing more: `violetpart`U+2029`amberend` is the phrase
    // `violetpart_amberend`, and the result opens at it.
    const name51 = 'a literal U+2029 in a message does not stop open-in-context at a host-matched phrase';
    await item(name51, async () => {
      const c = await tuffChannel();
      const m = (await say('theo', c, tuffLines(24) + '\nvioletpart\u2029amberend target\n' + tuffLines(14))).message;
      for (let i = 1; i <= 3; i++) await say('theo', c, 'tuffpad after ' + i);
      await toGeneral();
      const out = await openEach([['sep', m, 'violetpart_amberend ', 'amberend target']]);
      check(name51, out.sep.shown && inView(out.sep.at), JSON.stringify(out));
    });

    // Round 18, #4: the sideways hold through live edits and a widening to
    // 1440×900 with nobody touching the feed (the browser's own scroll of
    // the block does not end it), then an edit: the match still in view.
    // Reader input still ends it: a real wheel, or a pointer pressed, on the
    // block, and the next edit leaves the new block where it is drawn.
    const name52 = 'the sideways hold survives a widening and the edit after it; a wheel or a pointer press on the block still ends it';
    await item(name52, async () => {
      const c = await tuffChannel();
      const code = (n, word) => tuffLines(12) + '\n' + fence + '\n' + 'uniform '.repeat(n) + 'codewheel ' + word + '\n' + fence + '\n' + tuffLines(12);
      const m = (await say('theo', c, code(24, 'original'))).message;
      for (let i = 1; i <= 3; i++) await say('theo', c, 'tuffpad below ' + i);
      await toGeneral();
      const side = `(() => { const row = document.querySelector('#feed > [data-key="m:${m.message_id}"]'), pre = row?.querySelector('pre.code'); if (!pre) return null;
        const w = document.createTreeWalker(pre, NodeFilter.SHOW_TEXT); let n, i = -1; while ((n = w.nextNode()) && (i = n.data.indexOf('codewheel')) < 0) {}
        if (!n) return null; const r = document.createRange(); r.setStart(n, i); r.setEnd(n, i + 9); const a = r.getBoundingClientRect(), p = pre.getBoundingClientRect();
        return { left: Math.round(a.left - p.left), right: Math.round(a.right - p.left), width: pre.clientWidth, scrolled: pre.scrollLeft, x: Math.round(p.left + p.width / 2), y: Math.round(p.top + p.height / 2) }; })()`;
      const edit = async (n, word) => {
        await hostApi('theo', 'history', { op: 'edit_message', channel_id: c, message_id: m.message_id, body: code(n, word) });
        const ok = await softWait(A, 'refreshed ' + word, `(${q('#search-pane .rcard.on')}?.textContent.includes(${JSON.stringify(word)}) ?? false) && !${q('#search-pane .rcard.on')}.textContent.includes('Edited, updating')`, 15000);
        await frames();
        await frames();
        await new Promise((r) => setTimeout(r, 400));
        return { ok, side: await A.evaluate(side) };
      };
      const seen = (s) => !!s && s.scrolled > 0 && s.left >= 0 && s.right <= s.width;
      const out = {};
      try {
        await compact();
        out.open = await openAt(m, 'codewheel ', 'codewheel');
        out.e1 = await edit(32, 'appretarget');
        out.e2 = await edit(36, 'appretargetagain');
        await size(A, 1440, 900);
        await waitFor(A, 'wide', "document.body.dataset.layout === 'wide'");
        await frames();
        await new Promise((r) => setTimeout(r, 400));
        out.widened = await A.evaluate(side);
        out.e3 = await edit(46, 'afterwidenedit');
        // A real wheel on the block, sideways: the reader's.
        const w = out.e3.side;
        if (w) await A.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: w.x, y: w.y, deltaX: -400, deltaY: 0 });
        await new Promise((r) => setTimeout(r, 300));
        out.e4 = await edit(50, 'afterwheel');
        await closeSearch();
        // Again, ended by a pointer pressed on the block.
        out.reopen = await openAt(m, 'codewheel ', 'codewheel');
        const p = await A.evaluate(side);
        if (p) {
          await A.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: p.x, y: p.y, button: 'left', clickCount: 1 });
          await A.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: p.x, y: p.y, button: 'left', clickCount: 1 });
        }
        out.e5 = await edit(54, 'afterpointer');
      } finally {
        await closeSearch();
        await toWide();
      }
      check(name52, out.open?.shown && out.e1?.ok && seen(out.e1.side) && out.e2?.ok && seen(out.e2.side) && seen(out.widened) && out.e3?.ok && seen(out.e3.side)
        && out.e4?.ok && out.e4.side?.scrolled === 0 && out.reopen?.shown && out.e5?.ok && out.e5.side?.scrolled === 0, JSON.stringify(out));
    });

    // Review round 19 (rulings R1b, R1c). A card shows only the line that
    // holds the host's first mark, never a fence line; in the code type
    // when the host says that mark is in code, or the excerpt shows its
    // line inside a fence.
    // The first card as drawn: words, marks, code type, faces, meta, name.
    const cardInfo = `(() => { const c = document.querySelector('#search-pane .rcard'), t = c?.querySelector('.txt'); if (!t) return null;
      return { text: t.textContent, marks: [...t.querySelectorAll('mark')].map((m) => m.textContent), code: t.classList.contains('is-code'), font: getComputedStyle(t).fontFamily,
        name: getComputedStyle(c.querySelector('.mhd b')).fontFamily, sst: c.querySelector('.sst')?.textContent ?? null, label: c.getAttribute('aria-label'), h: Math.round(t.getBoundingClientRect().height) }; })()`;
    // The host's reply to a search for `word` with a summary that says
    // whether each result's first mark is in code (host contract).
    const hostSays = (word, inCode) => net.rewrite((c) => c.op === 'search' && String(c.text ?? '').includes(word), (d) => {
      for (const r of d?.result?.results ?? []) r.summary = { code_blocks: 1, code_lines: 1, images: 0, files: 0, links: 0, first_mark_in_code: inCode };
      return d;
    });
    // Search `word ` (a fresh query) and the first card once drawn (after
    // `ready`, a further condition on it, when given).
    const searchCard = async (word, ready) => {
      await freshQuery();
      await type(A, word + ' ');
      await searchKey(A, 'Enter');
      await waitFor(A, 'card', `${settled} && !!document.querySelector('#search-pane .rcard')`, 10000);
      if (ready) await waitFor(A, 'card ready', ready, 5000).catch(() => {});
      await frames();
      return A.evaluate(cardInfo);
    };

    // Round 19, #1: the host's first mark in a code line: that line alone,
    // no prose and no fence, in the code type when the host's summary says
    // the mark is in code; the meta line still names the block. An excerpt
    // that holds the fence: the line inside it, as code.
    const name53 = 'a card whose host’s first mark is in a code line shows that line alone, as code, with no fence';
    await item(name53, async () => {
      await keptInGeneral('tealprose line before\n' + fence + 'js\nlet tealcodemark = 1;\n' + fence + '\ntealprose line after', 'tealprose line after');
      let card = null;
      try {
        hostSays('tealcodemark', true);
        card = await searchCard('tealcodemark', `!!${q('#search-pane .rcard .txt.is-code')}`);
      } finally {
        unrecord();
        await closeSearch();
      }
      const line = typeof searchModule.markLine === 'function' ? searchModule.markLine(['tealprose\n' + fence + 'js\nlet ', 'tealx', ' = 1;\n' + fence + '\nafter']) : null;
      check(name53, !!card && card.text === 'let tealcodemark = 1;' && card.marks.join() === 'tealcodemark' && card.code && /mono/i.test(card.font) && card.font !== card.name
        && card.sst === 'code block · 1 line' && !!line?.code && line.runs.map(([t]) => t).join('') === 'let tealx = 1;', JSON.stringify({ card, line }));
    });

    // Review round 20. The excerpt's lines read with the message parser's
    // own fence rule; the host's first mark always whole; the code type
    // never from what this device keeps (ruling R1c).
    // Round 20, #1: lines the parser does not read as fences: `~~~ ` and a
    // code line that starts with three backticks and has words after its
    // language. Each card shows its line with the host's mark, never
    // "No text".
    const name54 = 'lines the message parser does not read as fences (~~~, three backticks with words) show on the card with the host’s mark';
    await item(name54, async () => {
      await keptInGeneral('~~~ fencesignal', '~~~ fencesignal');
      await keptInGeneral(fence + '\n' + fence + 'lang fenceword here\n' + fence, 'lang fenceword here');
      const out = {};
      try {
        out.tilde = await searchCard('fencesignal');
        out.backticks = await searchCard('fenceword');
      } finally {
        await closeSearch();
      }
      const ok = (c, text, mark) => !!c && c.text === text && c.marks.join() === mark && !/No text/.test(c.label);
      check(name54, ok(out.tilde, '~~~ fencesignal', 'fencesignal') && ok(out.backticks, fence + 'lang fenceword here', 'fenceword'), JSON.stringify(out));
    });

    // Round 20, #2: the host's first mark is never clipped: a phrase of two
    // 65-letter words over a line break, and a 145-letter word, after 145
    // characters of lead-in; the card keeps each mark whole (in its words
    // and its accessible name), clipping only the words around it. A mark
    // longer than the budget stands alone.
    const name55 = 'the host’s first mark is kept whole on the card: only the words around it are clipped';
    await item(name55, async () => {
      const lead = 'lead '.repeat(29), c65 = 'c'.repeat(65), d65 = 'd'.repeat(65), x145 = 'x'.repeat(145);
      await keptInGeneral(lead + c65 + '\n' + d65 + ' tail', d65 + ' tail');
      await keptInGeneral(lead + x145 + ' tail', x145 + ' tail');
      const out = {};
      try {
        out.phrase = await searchCard(c65 + '_' + d65);
        out.word = await searchCard(x145);
      } finally {
        await closeSearch();
      }
      const y170 = 'y'.repeat(170);
      const alone = typeof searchModule.clipRuns === 'function' ? searchModule.clipRuns([[lead, false], [y170, true], [' tail', false]]) : null;
      const whole = (c, mark) => !!c && c.marks[0] === mark && c.label.includes(mark) && c.text.includes(mark);
      check(name55, whole(out.phrase, c65 + ' ' + d65) && whole(out.word, x145) && out.phrase.h <= 45 && out.word.h <= 45
        && JSON.stringify(alone) === JSON.stringify([['…', false], [y170, true], ['…', false]]), JSON.stringify({ out, alone: alone?.map(([t, on]) => [t.length, on]) }));
    });

    // Round 20, #3: the code type follows the host's first mark, the same
    // whatever this device keeps. `dupecodesignal` in prose first, then in
    // a code block: the prose face. A code line's mark: the code type from
    // the host's own word (`first_mark_in_code`, sent by the host since its
    // summary was built). Without that word (an older host's reply, the
    // field taken out), with the message kept here, then evicted: the same
    // card both times, in the prose face; and the code type as soon as the
    // host says the mark is in code, kept or not.
    const name56 = 'the card’s code type does not depend on what this device keeps: prose first mark in prose, warm and cold cards alike';
    await item(name56, async () => {
      await keptInGeneral('before\ndupecodesignal\n' + fence + '\ndupecodesignal\n' + fence + '\nafter', 'dupecodesignal');
      const c = await tuffChannel();
      const m = (await say('theo', c, fence + 'js\nlet actuallycoldmark = 1;\n' + fence)).message;
      const out = {};
      try {
        await A.evaluate(`${q(`#channels button[data-id="${c}"]`)}.click()`);
        await waitFor(A, 'kept', `!!${post('let actuallycoldmark')}`, 10000);
        const looked = `${q('#search-pane .rcard .sst')}?.textContent.includes(' · ') ?? false`;
        out.dupe = await searchCard('dupecodesignal', looked);
        out.host = await searchCard('actuallycoldmark', `!!${q('#search-pane .rcard .txt.is-code')}`);
        net.rewrite((c) => c.op === 'search' && String(c.text ?? '').includes('actuallycoldmark'), (d) => {
          for (const r of d?.result?.results ?? []) if (r.summary) delete r.summary.first_mark_in_code;
          return d;
        });
        out.warm = await searchCard('actuallycoldmark', looked);
        await closeSearch();
        out.removed = await idb(A, `async (db) => {
          const tx = db.transaction(['messages'], 'readwrite'), st = tx.objectStore('messages');
          const rows = await new Promise((res) => { const r = st.getAll(); r.onsuccess = () => res(r.result); });
          const gone = rows.filter((m) => m.c === ${c} && m.seq === ${m.seq});
          for (const m of gone) st.delete([m.p, m.c, m.seq]);
          await new Promise((res) => { tx.oncomplete = res; });
          const p = gone[0]?.p;
          if (p) { const bc = new BroadcastChannel('noise-rows-v1:' + p); bc.postMessage({ p, channel: ${c}, seqs: gone.map((m) => m.seq), removed: true }); bc.close(); }
          return gone.length;
        }`);
        await waitFor(A, 'evicted', `!${post('let actuallycoldmark')}`, 10000);
        out.cold = await searchCard('actuallycoldmark');
        unrecord();
        hostSays('actuallycoldmark', true);
        out.told = await searchCard('actuallycoldmark', `!!${q('#search-pane .rcard .txt.is-code')}`);
      } finally {
        unrecord();
        await closeSearch();
        await toGeneral();
      }
      const same = (a, b) => !!a && !!b && a.text === b.text && a.marks.join() === b.marks.join() && a.code === b.code && a.font === b.font;
      check(name56, !!out.dupe && out.dupe.text === 'dupecodesignal' && out.dupe.marks.join() === 'dupecodesignal' && !out.dupe.code && out.dupe.font === out.dupe.name
        && !!out.host && out.host.text === 'let actuallycoldmark = 1;' && out.host.code && /mono/i.test(out.host.font)
        && out.removed === 1 && same(out.warm, out.cold) && out.warm.text === 'let actuallycoldmark = 1;' && !out.warm.code
        && !!out.told && out.told.text === out.cold.text && out.told.code && /mono/i.test(out.told.font), JSON.stringify(out));
    });

    // B4: a reaction on a window row (the content signal leaves reactions
    // out; the host's rows replace the window's).
    await item('a reaction added at the host shows on a window row', async () => {
      await showWindow('atelier own line', 'atelier own line');
      const before = await syncs(atelier);
      await hostApi('theo', 'history', { op: 'toggle_reaction', channel_id: atelier, message_id: ao.message_id, emoji: '🔥' });
      await until('reaction synced', async () => (await syncs(atelier)) > before);
      await waitFor(A, 'reaction drawn', `!!${windowRow(ao.message_id)}?.querySelector('.reaction-chip')`, 8000).catch(() => {});
      const chip = await A.evaluate(`${windowRow(ao.message_id)}?.querySelector('.reaction-chip')?.getAttribute('aria-label') ?? null`);
      check('a reaction added at the host shows on a window row', chip === '🔥 1', JSON.stringify({ chip }));
    });

    // Spoiler reveal state of a window row: kept by content id and body, so
    // an edit conceals it again.
    await item('a spoiler revealed in a window row is concealed again by an edit', async () => {
      await showWindow('atelier own line', 'atelier own line');
      const r = windowRow(as.message_id);
      await A.evaluate(`${r}.querySelector('.spoiler').click()`);
      await waitFor(A, 'revealed', `${r}.querySelector('.spoiler').classList.contains('is-revealed') && ${r}.textContent.includes('cobalt')`);
      const before = await syncs(atelier);
      await hostApi('theo', 'history', { op: 'edit_message', channel_id: atelier, message_id: as.message_id, body: 'atelier spoiler ||cobalt secret|| shown again' });
      await until('edit synced', async () => (await syncs(atelier)) > before);
      await waitFor(A, 'edit drawn', `${r}?.textContent.includes('shown again') ?? false`, 8000);
      const state = await A.evaluate(`({ revealed: ${r}.querySelector('.spoiler').classList.contains('is-revealed'), cobalt: ${r}.textContent.includes('cobalt') })`);
      check('a spoiler revealed in a window row is concealed again by an edit', !state.revealed && !state.cobalt, JSON.stringify(state));
    });

    // Seen in Server: a GIF only in a window row (its kept copy evicted) is
    // not offered.
    await item('a GIF drawn only in a window row is not in Seen in Server', async () => {
      await atelierWindow();
      await waitFor(A, 'window GIF drawn', `${windowRow(ag.message_id)}?.textContent.includes('atelier-window') ?? false`);
      await click(A, '#gif-btn');
      await A.evaluate(`[...document.querySelectorAll('#gif-popover button')].find((x) => x.textContent === 'Favorites').click()`);
      await waitFor(A, 'local GIFs drawn', `[...document.querySelectorAll('#gif-popover h4')].some((h) => /Favorite GIFs|Seen in Server/.test(h.textContent)) || /Star GIFs/.test(${q('#gif-popover .picker-body')}.textContent)`);
      const tiles = await A.evaluate(`[...document.querySelectorAll('#gif-popover .gif-tile img')].map((i) => i.getAttribute('src'))`);
      await A.evaluate(`document.getElementById('gif-popover').hidePopover(); void 0`);
      check('a GIF drawn only in a window row is not in Seen in Server', !tiles.some((t) => t.includes('atelier-window')), JSON.stringify(tiles));
    });

    // B3: a changed query while a search is on its way waits for it (one
    // request on the wire), then runs.
    await item('a changed query while a search is on its way: one request at a time, then the new query’s results', async () => {
      await ctrlF(A);
      await type(A, 'garnet');
      await waitFor(A, 'garnet', cardWith('garnet'));
      hold((c) => c.op === 'search');
      await resetOps();
      const sent = (await ops('search')).sent;
      await type(A, 'umber target');
      await searchKey(A, 'Enter');
      await until('search held', async () => net.held.length === 1);
      await type(A, 'lapis');
      await searchKey(A, 'Enter');
      await frames();
      const during = await ops('search');
      await release();
      await waitFor(A, 'lapis results', `${cardWith('lapis first')} && !${q('#search-pane')}.textContent.includes('umber target')`, 10000);
      const s = await ops('search');
      check('a changed query while a search is on its way: one request at a time, then the new query’s results',
        during.max === 1 && during.sent - sent === 1 && s.max === 1, JSON.stringify({ sent, during, s }));
    });

    // B5: Jump to present with an edit open on a window row sets the edit
    // aside (not reported deleted); the window again brings it back; the
    // host's delete of the message then recovers it.
    await item('Jump to present with an edit open on a window row keeps it as a draft; the window brings it back; a host delete recovers it', async () => {
      await atelierWindow();
      const r = windowRow(ae.message_id);
      await editRow(r);
      await typeEdit(r, 'atelier own line, reworded');
      await click(A, '#feed .feed-window-btn');
      await waitFor(A, 'present', `!${q('#feed [data-window]')}`);
      await frames();
      const left = await A.evaluate(`({ notice: !${q('#edit-recovery')}.hidden, text: ${q('#edit-recovery')}.textContent })`);
      await atelierWindow();
      await waitFor(A, 'draft back', `${r}?.querySelector('.inline-edit-form textarea')?.value === 'atelier own line, reworded'`, 8000).catch(() => {});
      const back = await A.evaluate(`({ draft: ${r}?.querySelector('.inline-edit-form textarea')?.value ?? null, notice: !${q('#edit-recovery')}.hidden })`);
      // Set aside again, the channel on screen: the host's delete recovers it.
      await click(A, '#feed .feed-window-btn');
      await waitFor(A, 'present again', `!${q('#feed [data-window]')} && ${channelIs('atelier')}`);
      const before = await syncs(atelier);
      await hostApi('jamie', 'history', { op: 'delete_message', channel_id: atelier, message_id: ae.message_id });
      await until('delete synced', async () => (await syncs(atelier)) > before);
      await waitFor(A, 'recovered', `!${q('#edit-recovery')}.hidden && ${q('#edit-recovery')}.textContent.includes('reworded')`, 8000).catch(() => {});
      const gone = await A.evaluate(`({ notice: !${q('#edit-recovery')}.hidden, text: ${q('#edit-recovery')}.textContent })`);
      await A.evaluate(`for (const b of document.querySelectorAll('#edit-recovery button')) if (b.textContent === 'Dismiss') b.click(); void 0`);
      check('Jump to present with an edit open on a window row keeps it as a draft; the window brings it back; a host delete recovers it',
        !left.notice && back.draft === 'atelier own line, reworded' && !back.notice && gone.notice && gone.text.includes('reworded'), JSON.stringify({ left, back, gone }));
      await cancelEdits();
    });

    // Review round 4. R1: an edit open on a window row while a history
    // snapshot (the host compacted past this device's change cursor; forced
    // here with a cursor out of range) brings the message back into the
    // cache: the row's key changes (w:m: to m:), the editor goes with it.
    await item('a snapshot that brings a window row’s message back into the cache keeps the edit open on it', async () => {
      const draftLine = (await say('jamie', atelier, 'atelier draft line kept open')).message;
      for (let i = 1; i <= 2; i++) await say('theo', atelier, 'atelier after the draft ' + i);
      await notKept(atelier, 'atelier draft line', draftLine.seq);
      await showWindow('atelier draft line', 'atelier draft line');
      await searchKey(A, 'Enter');
      await waitFor(A, 'closed at the draft line', `document.body.dataset.search !== 'open' && !!${windowRow(draftLine.message_id)}`);
      await editRow(windowRow(draftLine.message_id));
      await typeEdit(windowRow(draftLine.message_id), 'atelier draft line, reworded');
      await idb(A, `async (db) => {
        const tx = db.transaction(['channels'], 'readwrite'), st = tx.objectStore('channels');
        const all = await new Promise((r) => { const g = st.getAll(); g.onsuccess = () => r(g.result); });
        for (const ch of all) if (ch.c === ${atelier}) st.put({ ...ch, change: 1e12 });
        await new Promise((r) => { tx.oncomplete = r; });
      }`);
      await say('theo', atelier, 'atelier line that syncs the snapshot');
      await until('restored by the snapshot', () => stored(A, atelier, draftLine.seq), 15000);
      const kept = `document.querySelector('#feed [data-key="m:${draftLine.message_id}"]')`;
      await waitFor(A, 'kept row drawn', `!!${kept} && !${windowRow(draftLine.message_id)}`, 8000);
      await frames();
      const state = await A.evaluate(`({ editor: ${kept}?.querySelector('.inline-edit-form textarea')?.value ?? null, notice: !${q('#edit-recovery')}.hidden })`);
      check('a snapshot that brings a window row’s message back into the cache keeps the edit open on it',
        state.editor === 'atelier draft line, reworded' && !state.notice, JSON.stringify(state));
      await cancelEdits();
      await A.evaluate(`for (const b of document.querySelectorAll('#edit-recovery button')) if (b.textContent === 'Dismiss') b.click(); void 0`);
    });

    // Review round 5. An edit open on a window row while a snapshot brings
    // the message into the cache: the row is re-keyed in place, never
    // rebuilt or moved (`prepare` sets the editor up before the snapshot).
    const snapshotEdit = async (line, prepare) => {
      const m = (await say('jamie', atelier, line)).message;
      for (let i = 1; i <= 2; i++) await say('theo', atelier, 'atelier filler ' + i);
      await notKept(atelier, line, m.seq);
      await showWindow(line, line);
      await searchKey(A, 'Enter');
      await waitFor(A, 'closed at ' + line, `document.body.dataset.search !== 'open' && !!${windowRow(m.message_id)}`);
      await editRow(windowRow(m.message_id));
      await A.evaluate(`window.editorBefore = ${windowRow(m.message_id)}.querySelector('.inline-edit-form textarea'); void 0`);
      await prepare(windowRow(m.message_id));
      await idb(A, `async (db) => {
        const tx = db.transaction(['channels'], 'readwrite'), st = tx.objectStore('channels');
        const all = await new Promise((r) => { const g = st.getAll(); g.onsuccess = () => r(g.result); });
        for (const ch of all) if (ch.c === ${atelier}) st.put({ ...ch, change: 1e12 });
        await new Promise((r) => { tx.oncomplete = r; });
      }`);
      await say('theo', atelier, 'atelier line that syncs the snapshot');
      await until('restored by the snapshot', () => stored(A, atelier, m.seq), 15000);
      const kept = `document.querySelector('#feed [data-key="m:${m.message_id}"]')`;
      await waitFor(A, 'kept row drawn', `!!${kept} && !${windowRow(m.message_id)}`, 8000);
      await frames();
      return kept;
    };
    await item('IME: composing 日本 in a window row’s editor while a snapshot moves the row into the cache, then 日本語, gives 日本語 once', async () => {
      const kept = await snapshotEdit('atelier ime line', async (row) => {
        await A.evaluate(`(() => { const t = ${row}.querySelector('.inline-edit-form textarea'); t.focus(); t.setSelectionRange(t.value.length, t.value.length); })()`);
        await A.send('Input.imeSetComposition', { text: '日本', selectionStart: 2, selectionEnd: 2 });
      });
      const mid = await A.evaluate(`({ same: ${kept}?.querySelector('.inline-edit-form textarea') === window.editorBefore, focused: document.activeElement === window.editorBefore })`);
      await A.send('Input.imeSetComposition', { text: '日本語', selectionStart: 3, selectionEnd: 3 });
      await A.send('Input.insertText', { text: '日本語' });
      await frames();
      const value = await A.evaluate(`${kept}?.querySelector('.inline-edit-form textarea')?.value ?? null`);
      check('IME: composing 日本 in a window row’s editor while a snapshot moves the row into the cache, then 日本語, gives 日本語 once',
        value === 'atelier ime line日本語' && mid.same && mid.focused, JSON.stringify({ value, mid }));
      await cancelEdits();
    });
    await item('a backward selection in a window row’s editor stays backward when a snapshot moves the row into the cache', async () => {
      const kept = await snapshotEdit('atelier selection line', async (row) => {
        await typeEdit(row, 'atelier selection line, reworded');
        await A.evaluate(`${row}.querySelector('.inline-edit-form textarea').setSelectionRange(2, 9, 'backward')`);
      });
      const sel = await A.evaluate(`(() => { const t = ${kept}?.querySelector('.inline-edit-form textarea');
        return t ? { start: t.selectionStart, end: t.selectionEnd, dir: t.selectionDirection, focused: document.activeElement === t, same: t === window.editorBefore } : null; })()`);
      check('a backward selection in a window row’s editor stays backward when a snapshot moves the row into the cache',
        !!sel && sel.start === 2 && sel.end === 9 && sel.dir === 'backward' && sel.focused && sel.same, JSON.stringify(sel));
      await cancelEdits();
    });

    // R2: a refresh asked for while result 1 was shown lands after result
    // 2 is shown: result 2 stays selected (card, bar, In view).
    await item('a refresh that lands after another result is shown keeps that result selected', async () => {
      await say('theo', ch.general, 'topaz first note');
      const topaz2 = (await say('theo', ch.general, 'topaz second note')).message;
      await ctrlF(A);
      await type(A, 'topaz');
      await searchKey(A, 'Enter');
      await waitFor(A, 'two topaz', `${cardWith('topaz first')} && ${cardsIn(2)}`);
      await searchKey(A, 'ArrowDown');
      await waitFor(A, 'result 1 in view', `!!document.querySelector('#search-pane .rcard.on .inview') && ${q('#search-ctxbar')}.textContent.includes('result 1')`);
      hold((c) => c.op === 'search');
      await hostApi('theo', 'history', { op: 'edit_message', channel_id: ch.general, message_id: topaz2.message_id, body: 'topaz second note, edited' });
      await until('refresh held', async () => net.held.length === 1, 10000);
      await searchKey(A, 'ArrowDown');
      await waitFor(A, 'result 2 in view', `[...document.querySelectorAll('#search-pane .rcard')].findIndex((c) => c.classList.contains('on')) === 1 && !!document.querySelector('#search-pane .rcard.on .inview') && ${q('#search-ctxbar')}.textContent.includes('result 2')`);
      await release();
      await waitFor(A, 'refreshed', `${settled} && ${cardWith('edited')}`, 10000);
      await frames();
      const state = await A.evaluate(`({ on: [...document.querySelectorAll('#search-pane .rcard')].findIndex((c) => c.classList.contains('on')), onText: document.querySelector('#search-pane .rcard.on')?.textContent ?? '',
        inView: !!document.querySelector('#search-pane .rcard.on .inview'), bar: ${q('#search-ctxbar')}.textContent, jumped: ${jumped}?.textContent ?? '' })`);
      check('a refresh that lands after another result is shown keeps that result selected',
        state.on === 1 && state.onText.includes('topaz first') && state.inView && state.bar.includes('result 2'), JSON.stringify(state));
    });

    // R3: Esc while a result's context reply is on its way (held): search
    // closes and the place comes back at once, and the late reply changes
    // nothing.
    await item('Esc while a context reply is on its way closes at once and the late reply changes nothing', async () => {
      await A.evaluate(`(() => { const f = ${q('#feed')}; f.scrollTop = f.scrollHeight; })()`);
      hold((c) => c.op === 'context' && c.channel_id === archive && c.seq === umber.target.seq);
      await ctrlF(A);
      await type(A, 'umber target');
      await searchKey(A, 'Enter');
      await waitFor(A, 'umber result', cardWith('umber target'));
      await searchKey(A, 'ArrowDown');
      await until('context held', async () => net.held.length === 1);
      await searchKey(A, 'Escape');
      const closed = await waitFor(A, 'closed at once', `document.body.dataset.search !== 'open' && ${channelIs('general')}`, 3000).then(() => true, () => false);
      const atOnce = await A.evaluate(`({ open: document.body.dataset.search ?? null, general: ${channelIs('general')} })`);
      const done = (await ops('context')).done;
      await release();
      await until('late reply in', async () => (await ops('context')).done > done);
      await frames();
      const after = await A.evaluate(`({ open: document.body.dataset.search ?? null, general: ${channelIs('general')}, window: !!${q('#feed [data-window]')}, umber: ${q('#feed')}.textContent.includes('umber target') })`);
      check('Esc while a context reply is on its way closes at once and the late reply changes nothing',
        closed && !after.open && after.general && !after.window && !after.umber, JSON.stringify({ atOnce, after }));
    });

    // #2: the host refuses a context read (forbidden): the same teardown as
    // a refused sync, at once.
    await item('a forbidden context reply tears the channel down like a refused sync', async () => {
      const { role_id: crypt } = await hostApi('jamie', 'account', { op: 'create_role', name: 'Crypt' });
      const cryptCh = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'crypt', kind: 'text', private: true })).channel_id;
      for (const k of ['jamie', 'jules']) await hostApi('jamie', 'account', { op: 'assign_role', role_id: crypt, member_id: h.members[k].member_id });
      await hostApi('jamie', 'account', { op: 'set_channel_overrides', channel_id: cryptCh, target_type: 'role', target_id: crypt, allow: ['view_channels'], deny: [] });
      const ledger = (await say('jules', cryptCh, 'crypt ledger entry')).message;
      await say('jules', cryptCh, 'crypt later line');
      await waitFor(A, 'crypt listed', `!!${q(`#channels button[data-id="${cryptCh}"]`)}`);
      await notKept(cryptCh, 'crypt ledger', ledger.seq);
      net.forbid((c) => c.op === 'context' && c.channel_id === cryptCh);
      await ctrlF(A);
      await type(A, 'crypt ledger');
      // Run now: the same query was kept from notKept, and its results show
      // until the typing's debounce runs it again (dropping a pick).
      await searchKey(A, 'Enter');
      await waitFor(A, 'crypt result', cardWith('crypt ledger'));
      await searchKey(A, 'ArrowDown');
      await waitFor(A, 'crypt torn down', `window.invalidated.includes(${cryptCh})`, 8000);
      await frames();
      const state = await A.evaluate(`({ cards: document.querySelectorAll('#search-pane .rcard[data-channel="${cryptCh}"]').length, window: !!${q('#feed [data-window]')}, ledger: document.body.textContent.includes('crypt ledger entry') })`);
      const keptLater = await stored(A, cryptCh, ledger.seq + 1);
      check('a forbidden context reply tears the channel down like a refused sync', state.cards === 0 && !state.window && !state.ledger && !keptLater, JSON.stringify({ state, keptLater }));
    });

    // #1: the lightbox opened from a private window row closes, emptied,
    // when access goes (the row's content identity is a cached row's).
    await item('the lightbox opened from a private window row closes, emptied, when access goes', async () => {
      const { role_id: cellarRole } = await hostApi('jamie', 'account', { op: 'create_role', name: 'Cellar' });
      const cellar = (await hostApi('jamie', 'account', { op: 'create_channel', name: 'cellar', kind: 'text', private: true })).channel_id;
      for (const k of ['jamie', 'jules']) await hostApi('jamie', 'account', { op: 'assign_role', role_id: cellarRole, member_id: h.members[k].member_id });
      await hostApi('jamie', 'account', { op: 'set_channel_overrides', channel_id: cellar, target_type: 'role', target_id: cellarRole, allow: ['view_channels'], deny: [] });
      const pic = (await say('jules', cellar, 'cellar picture https://x.test/cellar1.gif')).message;
      await say('jules', cellar, 'cellar later line');
      await waitFor(A, 'cellar listed', `!!${q(`#channels button[data-id="${cellar}"]`)}`);
      await notKept(cellar, 'cellar picture', pic.seq);
      await showWindow('cellar picture', 'cellar picture');
      await searchKey(A, 'Enter');
      await waitFor(A, 'closed at the picture', `document.body.dataset.search !== 'open'`);
      await waitFor(A, 'preview loaded', `!!${post('cellar picture')}?.querySelector('img.inline-media-preview.is-zoomable')?.complete`);
      await A.evaluate(`${post('cellar picture')}.querySelector('img.inline-media-preview').click()`);
      await waitFor(A, 'lightbox', `${q('#image-lightbox')}.open && ${q('#lightbox-img')}.getAttribute('src')?.includes('cellar1')`);
      // The owner sees every channel (rc.4), so a role cannot take #cellar
      // from Jamie: deleting it (two steps) drops it from his channel list,
      // the same access teardown a revoked member gets.
      const gone = await hostApi('jamie', 'account', { op: 'delete_channel', channel_id: cellar });
      await hostApi('jamie', 'account', { op: 'delete_channel', channel_id: cellar, confirm_token: gone.confirm_token });
      await waitFor(A, 'cellar torn down', `window.invalidated.includes(${cellar})`, 15000);
      await frames();
      const lb = await A.evaluate(`({ open: ${q('#image-lightbox')}.open, src: ${q('#lightbox-img')}.getAttribute('src'), title: ${q('#lightbox-title')}.textContent, window: !!${q('#feed [data-window]')} })`);
      check('the lightbox opened from a private window row closes, emptied, when access goes', !lb.open && !lb.src && !lb.title && !lb.window, JSON.stringify(lb));
    });

    // Review round 5: the phases of a pick (idle, picking, landing,
    // closed). #archive: a result this device keeps and an older one it
    // does not, both "jasper".
    const jasperOld = (await say('theo', archive, 'jasper old line')).message;
    for (let i = 1; i <= 2; i++) await say('theo', archive, 'archive filler ' + i);
    await notKept(archive, 'jasper old', jasperOld.seq);
    await say('theo', archive, 'jasper new line');
    // The cached result shown, then the older one picked with its context
    // reply held (picking).
    const pickHeld = async (stage = 'response') => {
      await A.evaluate(`(() => { const f = ${q('#feed')}; f.scrollTop = f.scrollHeight; })()`);
      await ctrlF(A);
      await type(A, 'jasper');
      await searchKey(A, 'Enter');
      await waitFor(A, 'two jasper', `${cardWith('jasper old')} && ${cardsIn(2)}`);
      await searchKey(A, 'ArrowDown');
      await waitFor(A, 'jasper new shown', `!!document.querySelector('#search-pane .rcard.on .inview') && ${q('#search-ctxbar')}.textContent.includes('result 1')`);
      hold((c) => c.op === 'context' && c.channel_id === archive && c.seq === jasperOld.seq, stage);
      await searchKey(A, 'ArrowDown');
      await until('context held', async () => net.held.length === 1);
    };
    // B1: picking → landing (Enter) → closed when it lands, at the result.
    await item('Enter while an older result is on its way waits for it, then closes at it, focused', async () => {
      await pickHeld();
      await searchKey(A, 'Enter');
      await frames();
      const waiting = await A.evaluate(`document.body.dataset.search === 'open'`);
      await release();
      await waitFor(A, 'closed at the older result', `document.body.dataset.search !== 'open' && (document.activeElement?.hasAttribute('data-window') ?? false)`, 8000).catch(() => {});
      const state = await A.evaluate(`({ open: document.body.dataset.search ?? null, focus: document.activeElement?.textContent ?? '', window: document.activeElement?.hasAttribute('data-window') ?? false })`);
      check('Enter while an older result is on its way waits for it, then closes at it, focused',
        waiting && !state.open && state.window && state.focus.includes('jasper old'), JSON.stringify({ waiting, state }));
    });
    // B1: landing → closed (Esc): at once, the place back; the late reply
    // changes nothing.
    await item('Esc while Enter waits for a result on its way closes at once and puts the place back', async () => {
      await pickHeld();
      await searchKey(A, 'Enter');
      await frames();
      await searchKey(A, 'Escape');
      const closed = await waitFor(A, 'closed at once', `document.body.dataset.search !== 'open' && ${channelIs('general')}`, 3000).then(() => true, () => false);
      const done = (await ops('context')).done;
      await release();
      await until('late reply in', async () => (await ops('context')).done > done);
      await frames();
      const after = await A.evaluate(`({ open: document.body.dataset.search ?? null, general: ${channelIs('general')}, window: !!${q('#feed [data-window]')} })`);
      check('Esc while Enter waits for a result on its way closes at once and puts the place back',
        closed && !after.open && after.general && !after.window, JSON.stringify({ closed, after }));
    });
    // Round 6: landing → idle when the pick fails (its context request
    // dropped by the connection, the page still online): search stays open
    // and says the result could not be loaded.
    await item('Enter while a result is on its way, then its context request fails: search stays open and says so', async () => {
      await pickHeld('request');
      await searchKey(A, 'Enter');
      await frames();
      await net.fail();
      await waitFor(A, 'failure shown', `document.body.dataset.search === 'open' && !${q('#search-ctxbar')}.hidden && ${q('#search-ctxbar')}.textContent.includes('couldn’t be loaded')`, 8000).catch(() => {});
      await frames();
      const state = await A.evaluate(`({ open: document.body.dataset.search ?? null, online: navigator.onLine, bar: ${q('#search-ctxbar')}.hidden ? null : ${q('#search-ctxbar')}.textContent,
        on: document.querySelector('#search-pane .rcard.on')?.textContent ?? '' })`);
      check('Enter while a result is on its way, then its context request fails: search stays open and says so',
        state.open === 'open' && state.online && (state.bar ?? '').includes('couldn’t be loaded') && state.on.includes('jasper old'), JSON.stringify(state));
    });
    // Round 7, #1: Enter again on that result asks for it again (as a
    // double-click does) and closes once it lands.
    await item('Enter on a result that could not be loaded asks for it again and closes at it once it lands', async () => {
      await pickHeld('request');
      await searchKey(A, 'Enter');
      await frames();
      await net.fail();
      await waitFor(A, 'failure shown', `document.body.dataset.search === 'open' && ${q('#search-ctxbar')}.textContent.includes('couldn’t be loaded')`, 8000);
      const sent = (await ops('context')).sent;
      hold((c) => c.op === 'context' && c.channel_id === archive && c.seq === jasperOld.seq, 'request');
      await searchKey(A, 'Enter');
      const asked = await until('asked again', async () => net.held.length === 1, 4000).then(() => true, () => false);
      const waiting = await A.evaluate(`document.body.dataset.search === 'open'`);
      await release();
      await waitFor(A, 'closed at the older result', `document.body.dataset.search !== 'open' && (document.activeElement?.hasAttribute('data-window') ?? false)`, 8000).catch(() => {});
      const state = await A.evaluate(`({ open: document.body.dataset.search ?? null, focus: document.activeElement?.textContent ?? '', window: document.activeElement?.hasAttribute('data-window') ?? false, body: document.activeElement === document.body })`);
      check('Enter on a result that could not be loaded asks for it again and closes at it once it lands',
        asked && waiting && (await ops('context')).sent > sent && !state.open && state.window && state.focus.includes('jasper old'), JSON.stringify({ asked, waiting, state }));
    });
    // B3 (and landing → idle): the result on its way stops matching (a host
    // edit; the refresh drops it): the selection, its bar, the landing and
    // its context request go; search stays open. Once its reply is in, no
    // request is left registered, and a later message records nothing.
    const contextRequests = async () => {
      const proto = (await A.send('Runtime.evaluate', { expression: "import(new URL('context-window.mjs', document.querySelector('script[src*=app]').src).href).then((m) => m.ContextWindow.prototype)", awaitPromise: true })).result;
      const { objects } = await A.send('Runtime.queryObjects', { prototypeObjectId: proto.objectId });
      const { result } = await A.send('Runtime.callFunctionOn', { objectId: objects.objectId, returnByValue: true,
        functionDeclaration: 'function () { return this.map((w) => (w.asked ? { channel: w.asked.channel, around: w.asked.around, touched: [...w.asked.touched] } : null)); }' });
      return result.value;
    };
    await item('a result on its way that a refresh drops takes its context request with it: nothing is left tracking changes', async () => {
      await pickHeld();
      await searchKey(A, 'Enter');
      const before = await syncs(archive);
      await hostApi('theo', 'history', { op: 'edit_message', channel_id: archive, message_id: jasperOld.message_id, body: 'agate old line' });
      await until('edit synced', async () => (await syncs(archive)) > before);
      await waitFor(A, 'refreshed without it', `${settled} && ${cardsIn(1)} && ${q('#search-ctxbar')}.hidden`, 10000);
      const done = (await ops('context')).done;
      await release();
      await until('late reply in', async () => (await ops('context')).done > done);
      const later = await syncs(archive);
      await say('theo', archive, 'archive line after the drop');
      await until('later line synced', async () => (await syncs(archive)) > later);
      await frames();
      const asked = await contextRequests();
      const state = await A.evaluate(`({ open: document.body.dataset.search ?? null, bar: !${q('#search-ctxbar')}.hidden, window: !!${q('#feed [data-window]')} })`);
      check('a result on its way that a refresh drops takes its context request with it: nothing is left tracking changes',
        asked.length === 1 && asked[0] === null && state.open === 'open' && !state.bar && !state.window, JSON.stringify({ asked, state }));
    });

    await net.stop();
  }

  // 11. A removed member: the page leaves and the results with it.
  const T = await open('T', 'theo');
  await ctrlF(T);
  await type(T, 'stutter');
  await waitFor(T, 'Theo’s results', `${settled} && !!document.querySelector('#search-pane .rcard')`);
  await hostApi('jamie', 'account', { op: 'kick_member', member_id: h.members.theo.member_id });
  await T.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
  await waitFor(T, 'sign-in screen', "!document.querySelector('#entry').hidden && document.querySelector('#panes').hidden", 20000);
  const removed = await T.evaluate(`({ cards: document.querySelectorAll('.rcard').length, open: document.body.dataset.search, html: document.body.innerHTML.includes('stutter') })`);
  check('removed: the results leave with the page', removed.cards === 0 && removed.open === undefined && !removed.html, JSON.stringify(removed));

  // 12. Locked: the results go, and search says it needs a sign-in.
  await ctrlF(A);
  await type(A, 'obsidian');
  // Run now: the query kept from before still shows its results until then.
  await searchKey(A, 'Enter');
  await waitFor(A, 'results before the lock', `${cardWith('obsidian')} && ${cardsIn(1)}`);
  await searchKey(A, 'ArrowDown');
  await waitFor(A, 'a window before the lock', `${jumped}?.hasAttribute('data-window') ?? false`);
  await hostApi('jamie', 'account', { op: 'sign_out' });
  await A.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
  await waitFor(A, 'locked', `${q('#session-banner')}?.hidden === false`, 20000);
  const locked1 = await A.evaluate(`({ cards: document.querySelectorAll('.rcard').length, open: document.body.dataset.search, window: !!${q('#feed [data-window]')} || ${q('#feed')}.textContent.includes('obsidian') })`);
  await ctrlF(A);
  await waitFor(A, 'locked note', `document.body.dataset.search === 'open' && ${q('#search-pane .res-note')}.textContent.includes('locked')`);
  const locked2 = await A.evaluate(`({ cards: document.querySelectorAll('.rcard').length, signIn: !!document.querySelector('#search-pane .res-signin'), query: ${INPUT}.value })`);
  check('locked: the lock closes search and takes the results and a window of older messages; reopened, it asks for a sign-in and searches nothing',
    locked1.cards === 0 && locked1.open === undefined && !locked1.window && locked2.cards === 0 && locked2.signIn, JSON.stringify({ locked1, locked2 }));

  // 18. Expiry (review round 2): a result and a window row this device
  // does not keep leave when the host's retention ends them, on the host's
  // clock, without a sync. Review round 3: a context reply that took long
  // brings back nothing that expired meanwhile.
  {
    const admin = (cmd) => execFileSync(h.binary, ['admin', h.state], { encoding: 'utf8', windowsHide: true, input: JSON.stringify(cmd) });
    const J = await open('J', 'jules');
    // A new page lands on the first channel it lists; these items need #general.
    await click(J, `#channels button[data-id="${ch.general}"]`);
    await waitFor(J, 'J in general', channelIs('general'));
    const name ='a result and a window row this device does not keep leave when the host’s retention ends them';
    try {
      const ember = (await say('jules', ch.general, 'ember marker line')).message;
      for (let i = 1; i <= 2; i++) await say('jules', ch.general, 'after the ember ' + i);
      await waitFor(J, 'ember drawn', `!!${post('ember marker line')}`);
      await until('ember stored', () => stored(J, ch.general, ember.seq));
      await evict(J, ch.general, ember.seq);
      await until('ember evicted', async () => !(await stored(J, ch.general, ember.seq)));
      await ctrlF(J);
      await type(J, 'ember marker');
      await waitFor(J, 'ember result', `${cardWith('ember marker')} && ${cardsIn(1)}`);
      await searchKey(J, 'ArrowDown');
      await waitFor(J, 'ember window', `(${jumped}?.textContent.includes('ember marker') ?? false) && ${jumped}.hasAttribute('data-window')`);
      // Shortened only now: the page hears of it at its next sync, and a sync
      // drawing the feed while the result opens can leave it unmarked.
      // It ends 25 s from now by the host's clock (older messages at once).
      admin({ op: 'set_storage', retention_secs: Math.ceil((Date.now() - ember.created_at_ms) / 1000) + 25 });
      await waitFor(J, 'ember expired', `!document.querySelector('#search-pane .rcard') && !${q('#feed')}.textContent.includes('ember marker')`, 50000);
      check(name, true);
    } catch (e) {
      const diag = await J.evaluate(`(() => { const r = ${post('ember marker line')}; const c = ${q('#search-pane .rcard.on')};
        return { label: ${q('#message')}.getAttribute('aria-label'), entry: !document.querySelector('#entry').hidden, feed: ${q('#feed')}.textContent.slice(-200), row: r ? { key: r.dataset.key, cls: r.className, window: r.hasAttribute('data-window') } : null, jumped: ${jumped}?.dataset.key ?? null, bar: ${q('#search-ctxbar')}?.textContent ?? null, card: c?.textContent.slice(0, 60) ?? null }; })()`).catch(() => null);
      check(name, false, e.message + ' ' + JSON.stringify(diag));
    } finally {
      admin({ op: 'set_storage', retention_secs: null });
    }
    // B2: the host's reply is held until a neighbour of the result has
    // expired by the host's clock (the host read its clock when asked, the
    // neighbour still there): installed, the window leaves it out.
    const late = 'a context reply that took long brings back nothing that expired while it was on its way';
    let net = null;
    try {
      const flint = (await say('jules', ch.general, 'flint neighbour line')).message;
      await until('six seconds between them', async () => Date.now() >= flint.created_at_ms + 6000, 10000);
      const target = (await say('jules', ch.general, 'flint target line')).message;
      for (let i = 1; i <= 2; i++) await say('jules', ch.general, 'after the flint ' + i);
      await waitFor(J, 'flint drawn', `!!${post('after the flint 2')}`);
      await until('flint stored', () => stored(J, ch.general, target.seq));
      await evict(J, ch.general, target.seq);
      await until('flint evicted', async () => !(await stored(J, ch.general, target.seq)));
      await searchKey(J, 'Escape').catch(() => {});
      net = await intercept(J);
      // The neighbour ends 8 s from now by the host's clock, the target 6 s later.
      const secs = Math.ceil((Date.now() - flint.created_at_ms) / 1000) + 8;
      admin({ op: 'set_storage', retention_secs: secs });
      const ends = flint.created_at_ms + secs * 1000;
      net.hold((c) => c.op === 'context' && c.seq === target.seq);
      await ctrlF(J);
      await type(J, 'flint target');
      await waitFor(J, 'flint result', `${cardWith('flint target')} && ${cardsIn(1)}`);
      await searchKey(J, 'ArrowDown');
      await until('context held', async () => net.held.length === 1);
      const asked = Date.now();
      await until('the neighbour expired', async () => Date.now() > ends + 500, 15000);
      await net.release();
      await waitFor(J, 'flint window', `(${jumped}?.textContent.includes('flint target') ?? false) && ${jumped}.hasAttribute('data-window')`);
      await framesOf(J);
      const text = await J.evaluate(`${q('#feed')}.textContent`);
      check(late, asked < ends && !text.includes('flint neighbour') && text.includes('flint target'), JSON.stringify({ asked, ends, text: text.slice(0, 200) }));
    } catch (e) {
      check(late, false, e.message);
    } finally {
      await net?.stop().catch(() => {});
      admin({ op: 'set_storage', retention_secs: null });
    }
  }

  const errors = browsers.flatMap((b) => b.pageErrors);
  check('no page errors', errors.length === 0, JSON.stringify(errors.slice(0, 3)));
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  await h.close();
}
const failed = results.filter(([, ok]) => !ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed`);
if (failed.length) process.exit(1);
