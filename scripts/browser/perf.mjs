// Performance regression checks (rc.3, inspection PERF-01/PERF-02),
// headless, on the dev-ui harness. A channel of 10,000 messages: the feed
// draws a window of it (never all of it), opened with 4,000 unread it lands
// on the NEW line far up, a cached switch to it stays fast, scrolling up grows the
// window and Jump to present returns to the newest, and every jump (unread,
// present, a search result, a pin) draws its message. Typing in the composer
// does not slow with the channel's size. The emoji picker opens cold quickly
// and a skin tone changes the cells in place (the same elements).
//
//   node scripts/browser/perf.mjs [--binary <noise-server>]
//
// Budgets are generous for a busy machine (the inspection's targets are
// 100 ms for both; here the GPU is off, so frames wait on software raster):
// set NOISE_PERF_SCALE=2 to double them on a slow one. The emoji picker's
// budget is its main-thread work (layout, style, script), with a looser
// bound on the time until it is drawn.
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { FeedWindow } from '../../src/browser/context-window.mjs';

const TOTAL = 10_000;
const scale = Number(process.env.NOISE_PERF_SCALE) || 1;
const BUDGET = { switchMs: 250 * scale, emojiColdMs: 150 * scale, emojiWallMs: 600 * scale, emojiToneMs: 100 * scale, typingAvgMs: 40 * scale };
const MAX_ROWS = 400;

const q = (s) => 'document.querySelector(' + JSON.stringify(s) + ')';
const binaryArg = process.argv.indexOf('--binary');
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(label, fn, ms = 20000) {
  const end = Date.now() + ms;
  let last;
  while (Date.now() < end) {
    try { const v = await fn(); if (v) return v; } catch (e) { last = e; }
    await wait(20);
  }
  throw Error('Timed out waiting for ' + label + (last ? ' (' + last.message + ')' : ''));
}
const waitFor = (b, label, js, ms) => until(label, () => b.evaluate(js), ms);
const click = (b, sel) => b.evaluate(`(() => { const el = ${q(sel)}; if (!el) throw Error('missing ' + ${JSON.stringify(sel)}); el.click(); })()`);
const raf2 = `new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`;
const rows = `document.querySelectorAll('#feed .post').length`;
const drawn = (n) => `[...document.querySelectorAll('#feed .post')].some((p) => p.textContent.includes(${JSON.stringify(`#${n} `)}))`;

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, binary: binaryArg > 0 ? process.argv[binaryArg + 1] : undefined, log: () => {} });
const results = [];
const check = (name, ok, detail = '') => { results.push([name, ok]); console.log((ok ? 'ok   ' : 'FAIL ') + name + (ok ? '' : ' ' + detail)); };

// The feed window's run on its own (no browser): its size holds whatever
// must stay drawn, and it keeps its place when rows around it go.
{
  const rowsOf = (n, from = 0) => Array.from({ length: n }, (_, i) => ({ key: 'm:' + (from + i), seq: from + i }));
  const all = rowsOf(TOTAL);
  const span = (w) => w.end - w.start;
  // Focus left near the end while the reader scrolls up: the run moves up,
  // never past its size, and lets the far row go.
  let w = new FeedWindow();
  w.pick(all, { channel: 1, fresh: true });
  let worst = 0;
  for (let i = 0; i < 20; i++) { w.grow = 'up'; w.pick(all, { channel: 1, keep: ['m:9995'] }); worst = Math.max(worst, span(w)); }
  check(`a far focused row does not stretch the run while scrolling up (largest ${worst} rows, start ${w.start})`, worst <= w.max && w.start < TOTAL - w.max && !w.drawn('m:9995'));
  // A jump from the last row to row 500: the run is at the target only.
  w = new FeedWindow();
  w.pick(all, { channel: 1, fresh: true });
  w.aim('m:500');
  w.pick(all, { channel: 1, keep: ['m:9999', 'm:9990'] });
  check(`a jump draws the target's run, not up to the focused row (${w.start}–${w.end})`, span(w) <= w.size && w.drawn('m:500') && !w.atTail());
  // A row that must stay and is near: still drawn.
  w = new FeedWindow();
  w.pick(all, { channel: 1, fresh: true });
  w.aim('m:5000');
  w.pick(all, { channel: 1 });
  w.pick(all, { channel: 1, keep: ['m:5120'] });
  check(`a near row that must stay stretches the run (${w.start}–${w.end})`, w.drawn('m:5120') && w.drawn('m:5000') && span(w) <= w.max);
  // Older rows expired and the run's first row deleted: the run stays where
  // it was by its last row (no jump forward).
  w = new FeedWindow();
  w.pick(all, { channel: 1, fresh: true });
  w.aim('m:5080');
  w.pick(all, { channel: 1 });
  const lastKey = w.endKey, firstSeq = all[w.start].seq, was = span(w);
  const left = all.filter((r) => r.seq >= 200 && r.seq !== firstSeq);
  const drawnNow = w.pick(left, { channel: 1 });
  check(`the run keeps its place when its first row and older rows go (${drawnNow[0].seq}–${drawnNow.at(-1).seq})`, w.endKey === lastKey && span(w) === was && drawnNow[0].seq < firstSeq);
  // At the present with the run full, growing up keeps the present drawn.
  w = new FeedWindow();
  w.pick(all, { channel: 1, fresh: true });
  for (let i = 0; i < 4; i++) { w.grow = 'up'; w.pick(all, { channel: 1, atEnd: true }); }
  check(`growing up at the present keeps the newest drawn (${w.start}–${w.end})`, w.atTail() && span(w) <= w.max);
  // Never both ends at once: a short run on a tall screen grows one way.
  w = new FeedWindow();
  w.pick(all, { channel: 1, fresh: true });
  w.aim('m:5000');
  w.pick(all, { channel: 1 });
  const tall = { clientHeight: 2000, scrollHeight: 2600 };
  const ways = [0, 150, 299, 300, 301, 450, 600].map((scrollTop) => w.wants({ ...tall, scrollTop }));
  check(`a short run on a tall screen wants one end at a time (${ways.join(', ')})`, ways.join() === 'up,up,up,,down,down,down');
}
let b;
try {
  // The channel: 6,000 messages from four members (one pinned far up, one
  // with a word only it has), opened and kept on this device; then 4,000
  // more from the others while Jamie reads #general.
  const big = (await h.api('jamie', 'account', { op: 'create_channel', name: 'scale-10k', kind: 'text', private: false })).channel_id;
  const seqOf = new Map();
  const seed = async (from, to, who) => {
    let next = from;
    await Promise.all(Array.from({ length: 24 }, async () => {
      while (next < to) {
        const i = next++;
        const body = i === 42 ? `Message #${i} carries the word perfneedle` : `Message #${i} from the scale test, a line of ordinary text.`;
        let sent;
        for (let tries = 0; !sent; tries++) {
          sent = await h.api(who[i % who.length], 'history', { op: 'send_message', channel_id: big, client_message_id: 'perf-' + i, body, upload_ids: [] })
            .catch((e) => { if (!/server_busy/.test(e.message) || tries > 50) throw e; return wait(50).then(() => null); });
        }
        seqOf.set(i, sent.message.seq);
      }
    }));
  };
  const stored = (n) => `new Promise((resolve) => { const r = indexedDB.open('noise-offline-v1'); r.onsuccess = () => { const db = r.result; const g = db.transaction('messages').objectStore('messages').getAll(); g.onsuccess = () => { db.close(); resolve(g.result.filter((m) => m.c === ${big}).length >= ${n}); }; }; r.onerror = () => resolve(false); })`;
  const present = () => drawn(TOTAL - 1) + ' || ' + drawn(TOTAL - 2) + ' || ' + drawn(TOTAL - 3);
  let seedStart = Date.now();
  await seed(0, 6000, ['jamie', 'mara', 'jules', 'theo']);
  console.log(`seeded 6,000 messages in ${((Date.now() - seedStart) / 1000).toFixed(1)} s`);

  b = await launchBrowser({ label: 'perf', disableGpu: true });
  await b.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  await b.navigate(h.signInUrl('jamie'), 30000);
  await waitFor(b, 'signed in', `!${q('#panes')}.hidden && document.querySelectorAll('#feed .post').length > 0 && !!${q(`#channels button[data-id="${big}"]`)}`, 30000);
  // The first open of 6,000 messages from the host: a window, never all.
  let t0 = Date.now();
  await click(b, `#channels button[data-id="${big}"]`);
  await waitFor(b, 'first rows', `${rows} > 0`, 60000);
  const firstRows = Date.now() - t0;
  await waitFor(b, 'all 6,000 stored', stored(6000), 120000);
  if (await b.evaluate(`!${q('#jump-present')}.hidden`)) await click(b, '#jump-present');
  await waitFor(b, 'the newest of 6,000', drawn(5999) + ' || ' + drawn(5998) + ' || ' + drawn(5997), 20000);
  check(`a first open of 6,000 messages draws a window (first rows ${firstRows} ms, all in ${Date.now() - t0} ms, ${await b.evaluate(rows)} rows)`, (await b.evaluate(rows)) <= MAX_ROWS);

  const general = h.channels.general;
  await click(b, `#channels button[data-id="${general}"]`);
  await waitFor(b, 'general', `${rows} > 0 && ${rows} < 100`, 10000);
  seedStart = Date.now();
  await seed(6000, TOTAL, ['mara', 'jules', 'theo']);
  console.log(`seeded 4,000 more in ${((Date.now() - seedStart) / 1000).toFixed(1)} s`);

  // Opened again once this device holds all of them (the channel was
  // opened before, so it syncs in the background): 4,000 unread, at the NEW
  // line, in a window. Opened mid-sync, the NEW line would be the end of
  // what is stored, with no way to the present to offer yet.
  await waitFor(b, 'all 10,000 stored before the open', stored(TOTAL), 120000);
  t0 = Date.now();
  await click(b, `#channels button[data-id="${big}"]`);
  await waitFor(b, 'the NEW line drawn', `!!${q('#feed .newline')}`, 60000);
  const newMs = Date.now() - t0;
  // The bar follows the drawn window (its scroll), a frame or so later.
  await waitFor(b, 'Jump to present offered', `!${q('#jump-present')}.hidden`, 2000).catch(() => {});
  const atNew = await b.evaluate(`({ rows: ${rows}, bar: !${q('#jump-present')}.hidden })`);
  check(`4,000 unread open at the NEW line in a window (${newMs} ms, ${atNew.rows} rows)`, atNew.rows > 0 && atNew.rows <= MAX_ROWS && atNew.bar, JSON.stringify(atNew));
  await waitFor(b, 'all 10,000 stored', stored(TOTAL), 120000);
  // Read on down the window, past the NEW line: the unread bar's Jump goes
  // back up to it.
  const past = await b.evaluate(`new Promise((resolve) => {
    const feed = ${q('#feed')}; let step = 0;
    const tick = () => {
      if (!${q('#feed .newline')} || ++step > 400) return resolve(!${q('#feed .newline')});
      feed.scrollTop += 600; requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  })`, { timeoutMs: 60000 });
  await waitFor(b, 'the unread bar', `${q('#unread-bar')}.checkVisibility()`, 5000).catch(() => {});
  const bar = await b.evaluate(`${q('#unread-bar')}.checkVisibility()`);
  if (bar) {
    await click(b, '#unread-jump');
    await waitFor(b, 'the NEW line again', `!!${q('#feed .newline')}`, 10000);
  }
  check(`past the NEW line, the unread bar's Jump goes back up to it (${await b.evaluate(rows)} rows)`, past && bar && (await b.evaluate(rows)) <= MAX_ROWS, JSON.stringify({ past, bar }));
  // Jump to present: the newest drawn, still a window.
  await click(b, '#jump-present');
  await waitFor(b, 'the newest drawn', present(), 20000);
  const tail = await b.evaluate(`({ rows: ${rows}, bar: ${q('#jump-present')}.hidden })`);
  check(`Jump to present draws the newest in a window (${tail.rows} rows)`, tail.rows <= MAX_ROWS && tail.bar, JSON.stringify(tail));

  // A cached switch: away to #general and back, three times.
  const switches = [];
  for (let i = 0; i < 3; i++) {
    await click(b, `#channels button[data-id="${general}"]`);
    await waitFor(b, 'general', `${q(`#channels button[data-id="${general}"]`)}.getAttribute('aria-current') !== null && ${rows} > 0 && ${rows} < 100`, 10000);
    await wait(300);
    const t = await b.evaluate(`(async () => {
      const t0 = performance.now();
      ${q(`#channels button[data-id="${big}"]`)}.click();
      while (!(${drawn(TOTAL - 1)} || ${drawn(TOTAL - 2)} || ${drawn(TOTAL - 3)})) await new Promise((r) => setTimeout(r, 0));
      await ${raf2};
      return performance.now() - t0;
    })()`);
    switches.push(Math.round(t));
    await wait(300);
  }
  const worst = Math.max(...switches);
  check(`a cached switch to the 10k channel within ${BUDGET.switchMs} ms (${switches.join(', ')} ms)`, worst <= BUDGET.switchMs, '');
  check(`the switched feed is a window (${await b.evaluate(rows)} rows)`, (await b.evaluate(rows)) <= MAX_ROWS);

  // Scrolling up grows the window into older messages, still bounded.
  const lowest = `Math.min(...[...document.querySelectorAll('#feed [data-seq]')].map((r) => +r.dataset.seq))`;
  const before = await b.evaluate(lowest);
  const scrolled = await b.evaluate(`new Promise((resolve) => {
    const feed = ${q('#feed')}; const frames = []; let prev = performance.now(), step = 0;
    const tick = (now) => { frames.push(now - prev); prev = now;
      if (++step <= 120) { feed.scrollTop = Math.max(0, feed.scrollTop - 600); requestAnimationFrame(tick); }
      else resolve({ frames: frames.slice(1).sort((a, b) => a - b), rows: ${rows}, lowest: ${lowest} }); };
    requestAnimationFrame(tick);
  })`);
  const p95 = Math.round(scrolled.frames[Math.floor(scrolled.frames.length * 0.95)]);
  check(`scrolling up reaches older messages in a window (seq ${before} → ${scrolled.lowest}, ${scrolled.rows} rows, p95 frame ${p95} ms)`,
    scrolled.lowest < before && scrolled.rows <= MAX_ROWS, JSON.stringify({ before, lowest: scrolled.lowest, rows: scrolled.rows }));
  check('scrolled up, the bar offers Jump to present', await b.evaluate(`!${q('#jump-present')}.hidden`));
  await click(b, '#jump-present');
  await waitFor(b, 'back at the present', `${drawn(TOTAL - 1)} || ${drawn(TOTAL - 2)} || ${drawn(TOTAL - 3)}`, 10000);

  // Typing in the 10k channel.
  await b.evaluate(`(() => { const el = ${q('#message')}; el.focus(); el.value = ''; })()`);
  const lat = [];
  for (const ch of 'typing speed in a big channel') {
    const t = Date.now();
    await b.send('Input.dispatchKeyEvent', { type: 'keyDown', text: ch, key: ch });
    await b.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ch });
    await b.evaluate(`new Promise((r) => requestAnimationFrame(() => r(1)))`);
    lat.push(Date.now() - t);
  }
  const avg = lat.reduce((x, y) => x + y, 0) / lat.length;
  check(`typing in the 10k channel averages within ${BUDGET.typingAvgMs} ms a key (${avg.toFixed(1)} ms)`, avg <= BUDGET.typingAvgMs);
  await b.evaluate(`(() => { const el = ${q('#message')}; el.value = ''; el.dispatchEvent(new Event('input', { bubbles: true })); el.blur(); })()`);

  // A search result far up: Enter closes search at it, drawn in a window.
  await b.evaluate(`document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', ctrlKey: true, bubbles: true, cancelable: true })); void 0`);
  await waitFor(b, 'search open', `document.body.dataset.search === 'open'`);
  await b.evaluate(`(() => { const i = ${q('#search-input')}; i.focus(); i.value = 'perfneedle'; i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
  const searchKey = (k) => b.evaluate(`${q('#search-input')}.dispatchEvent(new KeyboardEvent('keydown', { key: ${JSON.stringify(k)}, bubbles: true, cancelable: true })); void 0`);
  await searchKey('Enter');
  await waitFor(b, 'the result', `!${q('#search-pane .res-note')}.textContent.includes('Searching') && document.querySelectorAll('#search-pane .rcard').length === 1`, 20000);
  await searchKey('ArrowDown');
  await searchKey('Enter');
  await waitFor(b, 'search closed at the result', `document.body.dataset.search !== 'open' && ${drawn(42)}`, 20000).catch(async (e) => {
    console.log('search state', await b.evaluate(`JSON.stringify({ search: document.body.dataset.search, rows: ${rows}, lowest: Math.min(...[...document.querySelectorAll('#feed [data-seq]')].map((r) => +r.dataset.seq)), ctx: ${q('#search-ctxbar')}?.textContent, cards: [...document.querySelectorAll('#search-pane .rcard')].map((c) => c.className + ' ' + c.textContent.slice(0, 80)), want: ${seqOf.get(42)} })`));
    throw e;
  });
  check(`a search result 9,950 messages up is drawn (${await b.evaluate(rows)} rows)`, (await b.evaluate(rows)) <= MAX_ROWS);
  await click(b, '#jump-present');
  await waitFor(b, 'present again', `${drawn(TOTAL - 1)} || ${drawn(TOTAL - 2)} || ${drawn(TOTAL - 3)}`, 10000);

  // A pin far up: its entry jumps to it.
  const pinMsg = await b.evaluate(`new Promise((resolve) => { const r = indexedDB.open('noise-offline-v1'); r.onsuccess = () => { const db = r.result; const g = db.transaction('messages').objectStore('messages').getAll(); g.onsuccess = () => { db.close(); const m = g.result.find((m) => m.c === ${big} && m.seq === ${seqOf.get(300)}); resolve(m && m.message_id); }; }; })`);
  await h.api('jamie', 'history', { op: 'pin_message', channel_id: big, message_id: pinMsg, pinned: true });
  await click(b, '#head-pins');
  await waitFor(b, 'the pin listed', `${q('#pins-menu')}.matches(':popover-open') && !!${q('#pins-menu .pin-row .list-main')}`, 20000);
  await click(b, '#pins-menu .pin-row .list-main');
  await waitFor(b, 'the pinned message drawn', drawn(300), 20000);
  check(`a pin 9,700 messages up is drawn (${await b.evaluate(rows)} rows)`, (await b.evaluate(rows)) <= MAX_ROWS);
  await click(b, '#jump-present');
  await waitFor(b, 'present once more', `${drawn(TOTAL - 1)} || ${drawn(TOTAL - 2)} || ${drawn(TOTAL - 3)}`, 10000);

  // The emoji picker: a cold open, then a skin tone in place.
  await b.evaluate(`document.querySelectorAll('[popover]:popover-open').forEach((p) => p.hidePopover())`);
  await wait(1000);
  await b.send('Performance.enable');
  const metric = async () => Object.fromEntries((await b.send('Performance.getMetrics')).metrics.map((m) => [m.name, m.value]));
  const m0 = await metric();
  const cold = await b.evaluate(`(async () => {
    const t0 = performance.now();
    ${q('#emoji-btn')}.click();
    while (document.querySelectorAll('#emoji-popover .emoji-cell').length < 1500) await new Promise((r) => setTimeout(r, 0));
    await ${raf2};
    return performance.now() - t0;
  })()`);
  const m1 = await metric();
  const spent = (k) => Math.round((m1[k] - m0[k]) * 1000);
  const work = spent('LayoutDuration') + spent('RecalcStyleDuration') + spent('ScriptDuration');
  check(`the emoji picker opens cold with at most ${BUDGET.emojiColdMs} ms of main-thread work and drawn within ${BUDGET.emojiWallMs} ms (${work} ms: layout ${spent('LayoutDuration')}, style ${spent('RecalcStyleDuration')}, script ${spent('ScriptDuration')}; drawn in ${Math.round(cold)} ms)`,
    work <= BUDGET.emojiColdMs && cold <= BUDGET.emojiWallMs);
  const tone = await b.evaluate(`(async () => {
    const cells = [...document.querySelectorAll('#emoji-popover .emoji-cell')];
    const wave = cells.find((c) => c.token === '👋');
    const t0 = performance.now();
    ${q('#emoji-popover .emoji-tone')}.click();
    await ${raf2};
    const ms = performance.now() - t0;
    const after = [...document.querySelectorAll('#emoji-popover .emoji-cell')];
    return { ms, same: after.length === cells.length && after.every((c, i) => c === cells[i]), toned: !!wave && wave.isConnected && wave.token !== '👋' };
  })()`);
  check(`a skin tone changes the cells in place within ${BUDGET.emojiToneMs} ms (${Math.round(tone.ms)} ms)`, tone.same && tone.toned && tone.ms <= BUDGET.emojiToneMs, JSON.stringify(tone));
  await b.evaluate(`${q('#emoji-popover')}.hidePopover()`);
  check('no page errors', b.pageErrors.length === 0, JSON.stringify(b.pageErrors.slice(0, 3)));
} finally {
  await b?.close().catch(() => {});
  await h.close();
}
const failed = results.filter(([, ok]) => !ok);
console.log(`\nperf: ${results.length - failed.length} passed, ${failed.length} failed`);
if (failed.length) process.exit(1);
