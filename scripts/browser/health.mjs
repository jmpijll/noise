// Server health for owners (UX work package 12), headless, on the dev-ui
// harness: the owner reaches Settings › Server › Overview & health and a
// member does not (no nav item, no page, `forbidden` from the host, no
// `health` events); the four KPIs, the 24 h chart (axis, peak marker,
// keyboard crosshair, table view) and the check rows; the update check is
// off until the owner clicks (a local release feed counts requests) and
// then shows the new version in the steps; the recovery steps copy exactly
// (and fall back to selectable text when the clipboard is blocked); the
// checkpoint; the backup card's unknown state and how-to; a reachability
// request reaches the member's (fake) Windows app only after they accept,
// is stored with who and when, and a decline shows; offline, locked and
// forbidden states. Every wait polls the page or the host; nothing sleeps.
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/health.mjs [--binary path]
import assert from 'node:assert/strict';
import fsp from 'node:fs/promises';
import http from 'node:http';
import { once } from 'node:events';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, click, retryingApi } from './util.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const MOCKUP_FILE = path.join(ROOT, 'docs', 'ux-hillclimb', 'mockup.html');
const SHOTS_DIR = path.join(ROOT, 'docs', 'ux-hillclimb', 'impl-shots');
const DO_SHOTS = process.argv.includes('--shots');
// Reference 1440x900 card geometry from the WP12 design mockup, used when the
// standalone mockup HTML is not included in this checkout.
const BASELINE_MOCKUP_GEOMETRY = {
  head: { x: 348, y: 24, bottom: 56, w: 752, h: 32 },
  kpis: { x: 348, y: 90, bottom: 184, w: 752, h: 94 },
  update: { x: 348, y: 198, bottom: 467, w: 752, h: 269 },
  checks: { x: 348, y: 475, bottom: 730, w: 752, h: 255 },
  chart: { x: 348, y: 738, bottom: 891, w: 424, h: 153 },
  backup: { x: 786, y: 738, bottom: 891, w: 314, h: 153 },
};

const binaryArg = process.argv.indexOf('--binary');

const { until, waitFor } = poller(50);
const text = (b, sel) => b.evaluate(`${q(sel)}?.textContent ?? null`);
const key = (b, k) => b.evaluate(`document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: ${JSON.stringify(k)}, bubbles: true, cancelable: true })); void 0`);

// A release feed on loopback (the host allows plain HTTP only there).
let feedHits = 0;
const feed = http.createServer((req, res) => {
  feedHits++;
  res.writeHead(200, { 'content-type': 'application/json' });
  res.end(JSON.stringify({ tag_name: 'v99.0.0', name: 'Noise 99.0.0', draft: false, prerelease: false,
    html_url: 'https://github.com/jmpijll/noise/releases/tag/v99.0.0', published_at: '2026-12-01T12:00:00Z' }));
});
feed.listen(0, '127.0.0.1');
await once(feed, 'listening');

installCleanup();
const h = await startDevUi({
  port: 0, seed: 'demo', voice: false, sessionFile: false, log: () => {},
  binary: binaryArg > 0 ? process.argv[binaryArg + 1] : undefined,
  env: { NOISE_UPDATE_FEED_URL: `http://127.0.0.1:${feed.address().port}/releases/latest` },
});
const browsers = [];
const hostApi = retryingApi(h);
// A fake Noise for Windows bridge: only the reachability probe. Like the
// app, it accepts the request itself at this server with the page's
// session, records what the page passed and what the server answered, and
// reports success for native and WebRTC without sending a probe.
const fakeDesktop = `window.__probes = []; window.__noiseDesktop = { reachabilityProbe: async (payload) => {
  const reply = await (await fetch('/api/v1/request', { method: 'POST', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ session: payload.session, request: { area: 'health', command: { op: 'accept_reachability', request_id: payload.request_id } } }) })).json();
  if (!reply.ok) throw new Error(reply.error);
  window.__probes.push({ passed: Object.keys(payload).sort(), accepted: reply.result });
  return { native: { ok: true, detail: null }, webrtc: { ok: true, detail: null }, https: null };
} };`;
// Records clipboard writes; window.__blockClipboard makes them fail.
const fakeClipboard = `window.__copied = []; Object.defineProperty(navigator, 'clipboard', { value: { writeText: async (t) => {
  if (window.__blockClipboard) throw new DOMException('blocked', 'NotAllowedError'); window.__copied.push(t); } } });`;
async function open(label, who, { desktop = false } = {}) {
  const b = await launchBrowser({ label: 'health-' + label, disableGpu: true });
  browsers.push(b);
  await b.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: fakeClipboard });
  if (desktop) await b.send('Page.addScriptToEvaluateOnNewDocument', { source: fakeDesktop });
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: `window.hostEvents = []; addEventListener('noise:host-events', (e) => hostEvents.push(...e.detail.events.map((ev) => ev.kind)));` });
  await b.navigate(h.signInUrl(who));
  await waitFor(b, label + ' signed in', "!document.querySelector('#panes').hidden && !document.querySelector('#message').disabled", 30000);
  return b;
}
const view = (state) => `${q('.health-view')}?.dataset.health === ${JSON.stringify(state)}`;

const results = [];
const check = (name, ok, detail = '') => { results.push([name, ok]); console.log((ok ? 'ok   ' : 'FAIL ') + name + (ok ? '' : ' ' + detail)); };
try {
  const J = await open('owner', 'jamie');
  const M = await open('member', 'mara', { desktop: true });

  // 1. Owner only + pane focus management (heading focused on open, Esc & Back return to opener).
  await J.evaluate(`${q('#open-settings')}.focus(); void 0`);
  await click(J, '#open-settings');
  assert.equal(await J.evaluate(`${q('[data-page=health]')}.hidden`), false);
  assert.equal((await text(J, '[data-page=health]')).trim(), 'Overview');
  await click(J, '[data-page=health]');
  await waitFor(J, 'owner health page', view('ready'));
  check('the owner opens Settings › Server › Overview & health', true);
  const focusOpen = await J.evaluate(`document.activeElement?.id === 'hl-title'`);
  for (const type of ['rawKeyDown', 'keyUp']) await J.send('Input.dispatchKeyEvent', { type, key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 });
  const closedOnEsc = await waitFor(J, 'closed on Esc', `!${q('#settings-editor')}.open`, 2000).then(() => true, () => false);
  const focusAfterEsc = closedOnEsc && await J.evaluate(`document.activeElement?.id === 'open-settings'`);
  if (!closedOnEsc) await click(J, '#settings-close');
  await click(J, '#open-settings');
  await click(J, '[data-page=health]');
  const reopenedReady = await waitFor(J, 'reopened health page', view('ready'), 5000).then(() => true, () => false);
  const reopenedState = await J.evaluate(`({ open: ${q('#settings-editor')}.open, page: ${q('[data-settings=health]')}.hidden, health: ${q('.health-view')}?.dataset.health, text: ${q('.health-view')}?.textContent?.slice(0, 120) })`);
  await click(J, '#settings-close');
  await waitFor(J, 'closed on Back/Close', `!${q('#settings-editor')}.open`);
  const focusAfterBack = await J.evaluate(`document.activeElement?.id === 'open-settings'`);
  check('pane focus: opening focuses the heading; Esc and Back close and return focus to the opener',
    focusOpen && closedOnEsc && focusAfterEsc && reopenedReady && focusAfterBack, JSON.stringify({ focusOpen, closedOnEsc, focusAfterEsc, reopenedReady, reopenedState, focusAfterBack }));
  await click(J, '#open-settings');
  await click(J, '[data-page=health]');
  await waitFor(J, 'owner health page again', view('ready'));

  await click(M, '#open-settings');
  const memberNav = await M.evaluate(`${q('[data-page=health]')}.hidden`);
  await M.evaluate(`${q('[data-page=health]')}.click(); void 0`);
  const memberView = await M.evaluate(`!!${q('.health-view')} || !${q('[data-settings=health]')}.hidden`);
  const refused = await hostApi('mara', 'health', { op: 'overview' }).then(() => 'answered', (e) => e.message);
  const refusedUpdate = await hostApi('mara', 'health', { op: 'check_update' }).then(() => 'answered', (e) => e.message);
  check('a member has no nav item, no page and a forbidden answer', memberNav && !memberView && /forbidden/.test(refused) && /forbidden/.test(refusedUpdate), JSON.stringify({ memberNav, memberView, refused, refusedUpdate }));

  // 2. KPIs.
  const o = await hostApi('jamie', 'health', { op: 'overview' });
  const kpis = await J.evaluate(`[...document.querySelectorAll('.hl-kpi')].map((k) => [k.querySelector('small').textContent, k.querySelector('b').textContent, k.querySelector('.hl-kpi-sub').textContent])`);
  const kp = Object.fromEntries(kpis.map(([label, value, sub]) => [label, { value, sub }]));
  check('four KPI cards: online, live streams, video out, container', kpis.length === 4 && kp['Online now'].value === `${o.presence.online} / ${o.presence.members}`
    && kp['Live streams'].value.trim() === String(o.presence.live_streams) && kp['Server'] && kp['Upload'], JSON.stringify(kpis));
  check('the video budget is the uplink minus 10 % (90 → 81 Mbps)', o.video.budget_kbps === 81000 && o.video.budget_source === 'uplink', JSON.stringify(o.video));
  await waitFor(J, 'first video sample', `!${q('.hl-kpis')}.textContent.includes('measuring')`, 30000);
  const videoSub = await J.evaluate(`[...document.querySelectorAll('.hl-kpi')].find((k) => k.getAttribute('aria-label')==='Upload').querySelector('.hl-kpi-sub').textContent`);
  check('video out is shown against the budget', /of 81 Mbps budget/.test(videoSub), videoSub);
  const container = kp['Server'];
  check('container CPU and RAM, or unknown where there is no cgroup', o.container.source ? /% CPU/.test(container.value) : container.value === 'Unknown', JSON.stringify(container));

  // 3. The chart. W225: it is in Details, with the update steps and checks.
  check('Details starts closed (W225)', await J.evaluate(`!${q('#health-advanced')}.open`));
  await click(J, '#health-advanced > summary');
  await waitFor(J, 'Details open', `${q('#health-advanced')}.open`);
  const chart = await J.evaluate(`(() => {
    const c = ${q('.hl-chart')};
    return { title: c.querySelector('h4').textContent, head: c.querySelector('.hl-card-h small').textContent,
      y: [...c.querySelectorAll('.hl-yaxis span')].map((s) => s.textContent), x: [...c.querySelectorAll('.hl-xaxis span')].map((s) => s.textContent),
      line: c.querySelector('.hl-line')?.getAttribute('d')?.length ?? 0, budget: !!c.querySelector('.hl-budget'), peak: !!c.querySelector('.hl-peak'),
      peakLeft: parseFloat(c.querySelector('.hl-peak')?.style.left), from: +c.querySelector('.hl-plot').dataset.from, to: +c.querySelector('.hl-plot').dataset.to };
  })()`);
  const peakAt = (o.video.peak.start_ms - chart.from) / (chart.to - chart.from) * 100;
  check('chart: labelled axes, the line, the dashed budget and the peak at its time',
    chart.title.includes('Video payload, 24 h') && chart.y.join() === '100,50,0' && chart.x.at(-1) === 'now' && chart.x.length >= 3
    && chart.line > 100 && chart.budget && chart.peak && Math.abs(chart.peakLeft - peakAt) < 0.5 && /peak 7\d at \d\d:\d\d · dashed = budget/.test(chart.head), JSON.stringify(chart));
  await J.evaluate(`${q('.hl-plot')}.focus(); void 0`);
  await key(J, 'End');
  const tipEnd = await text(J, '.hl-tip');
  await key(J, 'ArrowLeft');
  const tipBack = await text(J, '.hl-tip');
  check('chart: the keyboard moves a crosshair with the value', /–now · \d/.test(tipEnd) && /^\d\d:\d\d–\d\d:\d\d · \d/.test(tipBack) && !(await J.evaluate(`${q('.hl-cross')}.hidden`)), JSON.stringify([tipEnd, tipBack]));
  await J.evaluate(`${q('.hl-table summary')}.click(); void 0`);
  await waitFor(J, 'table open', `${q('.hl-table')}.open`);
  const rows = await J.evaluate(`document.querySelectorAll('.hl-table tbody tr').length`);
  // A 15-minute boundary may pass between the page's data and this overview.
  const sampled = (await hostApi('jamie', 'health', { op: 'overview' })).video.history.filter((p) => p.kbps != null).length;
  check('chart: the table view lists every sampled bucket', Math.abs(rows - sampled) <= 1 && rows >= 95, `${rows} rows, ${sampled} sampled`);
  await J.evaluate(`${q('.hl-table summary')}.click(); void 0`);
  await waitFor(J, 'table closed', `!${q('.hl-table')}.open`);

  // 4. Check rows.
  const checks = await J.evaluate(`[...document.querySelectorAll('.hl-checks .hl-chk')].map((r) => ({ id: r.dataset.check, state: r.dataset.state, cols: r.children.length,
    endpoint: r.children[2].textContent, when: r.children[3].textContent, label: r.querySelector('.hl-chk-t').firstChild.textContent, sr: r.querySelector('.sr-only').textContent }))`);
  const ids = checks.map((c) => c.id).join();
  check('check rows: HTTPS, WebRTC, native, GIFs, each with endpoint, where and when, and a state label', ids === 'https,webrtc,native,gifs'
    && checks.every((c) => c.cols === 4 && c.endpoint && c.when && c.sr) && checks.find((c) => c.id === 'native').endpoint.endsWith('/udp (native)')
    && checks.find((c) => c.id === 'native').when === 'server · now', JSON.stringify(checks));

  // 5. Update check: off until the owner clicks.
  assert.equal(o.update, null);
  assert.equal(o.recovery.kind, 'restore');
  assert.match(o.steps.recovery, /restore '[^']+' '\/backup\/noise-data-[^']+\.tgz' --check/);
  await click(J, '[data-action=save-checkpoint]');
  await waitFor(J, 'checkpoint saved', `${q('#health-steps')}.textContent.includes('Checkpoint saved')`);
  check('the update check is off by default (no feed request, none after a refresh)', feedHits === 0 && (await hostApi('jamie', 'health', { op: 'overview' })).update === null, String(feedHits));
  check('saving a checkpoint shows it in step 1', true);
  await click(J, '[data-action=check-update]');
  await waitFor(J, 'update found', `${q('#hl-update-title')}.textContent.includes('99.0.0 is available')`);
  const upd = await J.evaluate(`({ title: ${q('#hl-update-title')}.textContent, notes: ${q('.hl-update a.hl-btn')}?.href, open: ${q('.hl-steps-wrap')}.open,
    step2: ${q('.hl-steps > li:nth-child(2)')}.textContent })`);
  check('clicking checks once and shows the new version; its steps wait, folded, in Details (W225)', feedHits === 1 && upd.notes === 'https://github.com/jmpijll/noise/releases/tag/v99.0.0' && !upd.open
    && upd.title.includes(`you run ${o.version}`) && upd.step2.includes('Pull and start 99.0.0') && upd.step2.includes("--pull always 'server'"), JSON.stringify({ feedHits, upd }));
  // The reply to the check can draw the steps once more just as they are
  // opened; open them until they stay open.
  await waitFor(J, 'steps open', `new Promise((done) => { const d = ${q('#health-steps')}; if (!d.open) d.querySelector('summary').click(); setTimeout(() => done(${q('#health-steps')}.open), 400); })`);
  const setImage = await text(J, '.hl-steps > li:first-child > div > p');
  check('step 1 sets the new image', setImage.includes('NOISE_IMAGE=ghcr.io/jmpijll/noise:99.0.0'), setImage);

  // 6. Copy the recovery steps (checkpoint saved at current schema -> live kind is restart, copied text is conditional covering both outcomes).
  const afterCp = await hostApi('jamie', 'health', { op: 'overview' });
  const steps = afterCp.steps;
  await click(J, '[data-action=copy-recovery]');
  await waitFor(J, 'copied', `window.__copied.length === 1 && ${q('[data-action=copy-recovery]')}.textContent.includes('Copied')`);
  const copied = await J.evaluate('window.__copied[0]');
  const step1Copy = await J.evaluate(`(() => {
    const box = ${q('[data-key=copy-recovery-steps]')};
    const parts = box ? [...box.querySelectorAll('.hl-csub > li')].map((li) => [li.dataset.part, li.querySelector('code').textContent]) : [];
    return {
      kind: box?.dataset.copyKind ?? null,
      hint: ${q('.hl-recover small')}?.textContent ?? '',
      parts,
      joined: parts.map(([, c]) => c).join(' \\\\\\n  && '),
      stepCmd: ${JSON.stringify(afterCp.recovery.copy_steps?.[0]?.command ?? '')},
    };
  })()`);
  await J.evaluate(`(() => {
    for (const k of ['cs-recover-stop', 'cs-recover-restore', 'cs-recover-up', 'cs-recover']) {
      document.querySelector('[data-key=copy-recovery-steps] [data-copy=' + k + ']')?.click();
    }
  })()`);
  await waitFor(J, 'copy-steps copied', 'window.__copied.length === 5', 1000).catch(() => {});
  const step1CopiedBtns = await J.evaluate('window.__copied.slice(1, 5)');
  await J.evaluate('window.__copied.length = 1; void 0');
  check('Copy recovery steps copies the exact conditional recovery text and step 1 renders copy_steps', afterCp.recovery.kind === 'restart'
    && afterCp.recovery.copy_kind === 'conditional' && copied === afterCp.recovery.copy_text
    && copied.includes('noise:rollback') && copied.includes("--pull never --no-build 'server'")
    && copied.includes("stop 'server'") && copied.includes('--if-schema-newer-than ' + afterCp.schema_version) && !copied.includes('busybox')
    && step1Copy.kind === 'conditional' && /restore the backup only if the upgrade changed the data/i.test(step1Copy.hint)
    && step1Copy.parts.map(([p]) => p).join() === 'stop,restore,up'
    && step1Copy.joined === step1Copy.stepCmd && copied.includes(step1Copy.joined)
    && JSON.stringify(step1CopiedBtns) === JSON.stringify([...step1Copy.parts.map(([, c]) => c), step1Copy.stepCmd]),
    JSON.stringify({ copied, step1Copy, step1CopiedBtns }));
  // 1440 × 900 with the update and recovery steps open: the steps scroll
  // inside the update card, so the reachability table stays at least partly
  // in view (with the Settings page scrolled to the top), and no command is
  // cut off: each block wraps, or scrolls sideways to its full width.
  const layout = await J.evaluate(`(() => {
    const scroller = (el) => { for (let p = el.parentElement; p; p = p.parentElement) { const o = getComputedStyle(p).overflowY; if ((o === 'auto' || o === 'scroll') && p.scrollHeight > p.clientHeight) return p; } return null; };
    const table = ${q('.hl-checks [role=list]')};
    const page = scroller(${q('.health-view')});
    if (page) page.scrollTop = 0;
    const body = ${q('[data-key=steps-body]')};
    body.scrollTop = 0;
    // What of the table shows: the window, clipped by every scrolling ancestor.
    let top = 0, bottom = innerHeight;
    for (let p = table.parentElement; p; p = p.parentElement) {
      if (!/auto|scroll|hidden/.test(getComputedStyle(p).overflowY)) continue;
      const r = p.getBoundingClientRect(); top = Math.max(top, r.top); bottom = Math.min(bottom, r.bottom);
    }
    const t = table.getBoundingClientRect();
    const firstRow = table.firstElementChild.getBoundingClientRect();
    const blocks = [...document.querySelectorAll('.health-view .hl-cmd code')].filter((c) => c.getClientRects().length).map((c) => {
      const s = getComputedStyle(c);
      const fits = c.scrollWidth <= c.clientWidth + 1 && c.scrollHeight <= c.clientHeight + 1;
      const before = c.scrollLeft; c.scrollLeft = c.scrollWidth; const reaches = c.scrollLeft + c.clientWidth >= c.scrollWidth - 1; c.scrollLeft = before;
      return { key: c.parentElement.querySelector('[data-copy]').dataset.copy, fits, scrolls: /auto|scroll/.test(s.overflowX) && reaches, ellipsis: s.textOverflow === 'ellipsis', text: c.textContent };
    });
    const bs = getComputedStyle(body);
    const scrollable = /auto|scroll/.test(bs.overflowY) && body.scrollHeight > body.clientHeight;
    body.scrollTop = body.scrollHeight;
    const last = [...body.querySelectorAll('.hl-cmd')].at(-1).getBoundingClientRect();
    const br = body.getBoundingClientRect();
    const endShows = last.bottom <= br.bottom + 1 && last.top >= br.top - 1;
    body.scrollTop = 0;
    return { open: ${q('.hl-steps-wrap')}.open, size: [innerWidth, innerHeight], visible: [top, bottom], table: [t.top, t.bottom], firstRow: [firstRow.top, firstRow.bottom],
      shownPx: Math.min(bottom, t.bottom) - Math.max(top, t.top), rowShows: firstRow.top >= top && firstRow.bottom <= bottom, scrollable, endShows, blocks };
  })()`);
  check('1440 × 900, steps open: the reachability table is at least partly in view (its first row whole)', layout.open && layout.size.join() === '1440,900'
    && layout.shownPx > 0 && layout.rowShows, JSON.stringify({ ...layout, blocks: layout.blocks.length }));
  check('…and the open steps scroll inside their panel down to the last command', layout.scrollable && layout.endShows, JSON.stringify({ scrollable: layout.scrollable, endShows: layout.endShows }));
  const clipped = layout.blocks.filter((b) => b.ellipsis || !(b.fits || b.scrolls));
  check('…and every command block shows its whole command (no overflow, or it scrolls to its full width)', layout.blocks.length >= 6 && !clipped.length
    && layout.blocks.find((b) => b.key === 'cmd-backup')?.text === steps.backup, JSON.stringify(clipped.length ? clipped : layout.blocks.map((b) => b.key)));

  // 6b. Full-pane geometry vs the mockup at 1440×900 and 820×560.
  const hasMockup = await fsp.access(MOCKUP_FILE).then(() => true, () => false);
  let mockGeom = BASELINE_MOCKUP_GEOMETRY;
  if (hasMockup) {
    const mockB = await launchBrowser({ label: 'health-mockup', disableGpu: true });
    browsers.push(mockB);
    await mockB.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await mockB.navigate(pathToFileURL(MOCKUP_FILE).href + '?bare#health');
    await mockB.evaluate("document.body.classList.add('bare'); show('health'); void 0;");
    await mockB.evaluate('document.fonts.ready');
    await new Promise((r) => setTimeout(r, 150));
    mockGeom = await mockB.evaluate(`(() => {
      const d = document.querySelector('.device');
      const dr = d.getBoundingClientRect();
      const box = (sel) => { const r = d.querySelector(sel).getBoundingClientRect(); return { x: Math.round(r.x - dr.x), y: Math.round(r.y - dr.y), bottom: Math.round(r.bottom - dr.y), w: Math.round(r.width), h: Math.round(r.height) }; };
      return { head: box('.set-main h2'), kpis: box('[data-n=kpis]'), update: box('[data-n=update]'), checks: box('[data-n=checks]'), chart: box('[data-n=chart]'), backup: box('[data-n=backup]') };
    })()`);
    await mockB.close().catch(() => {});
  }
  const implGeom = async (w, ht) => {
    await J.send('Emulation.setDeviceMetricsOverride', { width: w, height: ht, deviceScaleFactor: 1, mobile: false });
    await J.evaluate(`document.querySelector('[data-settings=health]').scrollTop = 0; void 0`);
    await new Promise((r) => setTimeout(r, 150));
    return J.evaluate(`(() => {
      const box = (sel) => { const el = document.querySelector(sel); if (!el) return null; const r = el.getBoundingClientRect(); return { x: Math.round(r.x), y: Math.round(r.y), bottom: Math.round(r.bottom), w: Math.round(r.width), h: Math.round(r.height) }; };
      // As the page opens (W225: Details closed), then with Details open.
      const details = document.querySelector('#health-advanced'), was = details.open;
      details.open = false;
      const closed = { update: box('.hl-update'), summary: box('#health-advanced > summary') };
      details.open = true;
      const kpiSubs = [...document.querySelectorAll('.hl-kpi-sub')].map((el) => {
        const lh = parseFloat(getComputedStyle(el).lineHeight) || 0;
        const r = el.getBoundingClientRect();
        return {
          lines: lh > 0 ? Math.max(1, Math.round(r.height / lh)) : 1,
          lineHeight: Math.round(lh),
          h: Math.round(r.height),
          clipped: el.scrollWidth > el.clientWidth + 1 || el.scrollHeight > el.clientHeight + 1,
        };
      });
      const kpiOverflow = [...document.querySelectorAll('.hl-kpi')].some((el) => el.scrollWidth > el.clientWidth + 1);
      const panel = document.querySelector('[data-settings=health]');
      const out = { viewport: [innerWidth, innerHeight], pane: box('#settings-editor'), head: box('.hl-title'), kpis: box('.hl-kpis'), update: box('.hl-update'), checks: box('.hl-checks'), chart: box('.hl-chart'), backup: box('.hl-backup'), closed, kpiSubs, kpiOverflow,
        sideways: panel.scrollWidth > panel.clientWidth + 1 };
      details.open = was;
      return out;
    })()`);
  };
  const g1440 = await implGeom(1440, 900);
  const g820 = await implGeom(820, 560);
  await J.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  const within8 = (a, b) => Math.abs(a - b) <= 8;
  // W225 composition: title, four readings, the update action, then Details
  // (checks above the chart and the backup, which stay level with each other).
  const near = (a, b) => a >= b + 8 && a <= b + 24;
  const composed = (g) => near(g.kpis?.y, g.head.bottom) && near(g.update?.y, g.kpis.bottom) && !g.sideways
    && g.checks?.y > g.update.bottom && g.chart?.y >= g.checks.bottom && within8(g.chart.y, g.backup?.y) && within8(g.chart.bottom, g.backup.bottom);
  check('1440 × 900: full pane (no centred modal), the W225 order, and readings, update and Details fit in view',
    g1440.pane?.x === 0 && g1440.pane?.y === 0 && g1440.pane?.w === 1440 && g1440.pane?.h === 900
    && within8(g1440.head?.y, mockGeom.head.y) && composed(g1440)
    && g1440.closed.update.bottom <= 900 && g1440.closed.summary.y >= g1440.closed.update.bottom && g1440.closed.summary.bottom <= 900,
    JSON.stringify({ mockGeom, g1440 }));
  // RC16 allows .hl-kpi-sub to wrap rather than truncate with ellipsis on
  // narrow desktop columns (e.g. "no cgroup on this host" at 820×560).
  // Account for at most one measured extra subtitle line and verify no
  // unrelated KPI/update growth or card clipping occurs.
  const maxSubLines820 = Math.max(1, ...g820.kpiSubs.map((s) => s.lines));
  const extraSubLines820 = maxSubLines820 - 1;
  const wrappedSub820 = g820.kpiSubs.find((s) => s.lines === maxSubLines820);
  const extraSubWrapPx820 = extraSubLines820 === 1 && wrappedSub820
    ? Math.max(0, wrappedSub820.h - wrappedSub820.lineHeight)
    : 0;
  check('820 × 560: KPI subtitles wrap by at most one line with no clipping or unrelated KPI/update growth (±8 px)',
    extraSubLines820 <= 1 && !g820.kpiOverflow && g820.kpiSubs.every((s) => !s.clipped)
    && within8(g820.head?.y, mockGeom.head.y)
    && within8(g820.kpis?.h, mockGeom.kpis.h + extraSubWrapPx820)
    && near(g820.kpis?.y, g820.head.bottom) && near(g820.update?.y, g820.kpis.bottom) && g820.update.h <= g1440.update.h + 24,
    JSON.stringify({ mockGeom, g820, extraSubLines820, extraSubWrapPx820 }));
  check('820 × 560: full pane, the W225 order with Details reachable in view, and chart/backup align top and bottom',
    g820.pane?.x === 0 && g820.pane?.y === 0 && g820.pane?.w === 820 && g820.pane?.h === 560
    && composed(g820) && g820.closed.summary.bottom <= 560,
    JSON.stringify({ mockGeom, g820, extraSubLines820, extraSubWrapPx820 }));
  console.log(`  geometry 1440x900: mockup chart ${mockGeom.chart.y}..${mockGeom.chart.bottom} backup ${mockGeom.backup.y}..${mockGeom.backup.bottom} checks y=${mockGeom.checks.y}; impl chart ${g1440.chart?.y}..${g1440.chart?.bottom} backup ${g1440.backup?.y}..${g1440.backup?.bottom} checks y=${g1440.checks?.y}`);
  console.log(`  geometry 820x560:  mockup checks y=${mockGeom.checks.y} (+${extraSubWrapPx820}px from ${extraSubLines820} extra KPI sub line); impl checks y=${g820.checks?.y} kpis h=${g820.kpis?.h} update h=${g820.update?.h} chart ${g820.chart?.y}..${g820.chart?.bottom} backup ${g820.backup?.y}..${g820.backup?.bottom}`);

  // 6c. 390 × 844 phone layout ruling + trusted pointer click nav scroll + worse+update above 844 fold.
  await J.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
  await J.evaluate(`${q('#settings-close')}.click(); void 0`);
  await waitFor(J, 'closed before phone click', `!${q('#settings-editor')}.open`);
  await J.evaluate(`${q('#open-settings')}.click(); void 0`);
  await waitFor(J, 'settings open on phone', `${q('#settings-editor')}.open`);
  const tabPt = await J.evaluate(`(() => { const el = ${q('[data-page=health]')}; el.scrollIntoView({ block: 'nearest' }); const r = el.getBoundingClientRect(); return { x: Math.round(r.x + r.width / 2), y: Math.round(r.y + r.height / 2) }; })()`);
  await J.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: tabPt.x, y: tabPt.y });
  await J.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: tabPt.x, y: tabPt.y, button: 'left', clickCount: 1 });
  await J.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: tabPt.x, y: tabPt.y, button: 'left', clickCount: 1 });
  await waitFor(J, 'phone health ready after pointer click', view('ready'));
  const phoneNavAfterMount = await J.evaluate(`(() => {
    const nav = document.querySelector('#settings-editor .settings-pages');
    const tab = nav.querySelector('[data-page=health][aria-pressed=true]');
    const nr = nav.getBoundingClientRect();
    const tr = tab?.getBoundingClientRect();
    return {
      tabLeft: tr ? Math.round(tr.left) : null, tabRight: tr ? Math.round(tr.right) : null,
      navLeft: Math.round(nr.left), navRight: Math.round(nr.right),
      scrollLeft: Math.round(nav.scrollLeft), winScrollY: Math.round(window.scrollY), docScrollTop: Math.round(document.documentElement.scrollTop),
    };
  })()`);
  // Trigger a re-render via `online` refresh while a control in the page holds focus and verify tab stays in view without stealing focus or scrolling the page.
  await J.evaluate(`document.querySelector('#health-advanced').open = true; document.querySelector('[data-action=ask]')?.focus({ preventScroll: true }); void 0`);
  const focusBeforeRedraw = await J.evaluate(`document.activeElement?.dataset.action ?? null`);
  await J.evaluate(`document.querySelector('.settings-pages').scrollLeft = 0; window.dispatchEvent(new Event('online')); void 0`);
  await waitFor(J, 'tab scrolled back into view on redraw', `(() => { const tr = document.querySelector('#settings-editor .settings-pages [data-page=health][aria-pressed=true]')?.getBoundingClientRect(); return !!tr && tr.left >= 0 && tr.right <= 390; })()`, 1500).catch(() => {});
  const phoneNavAfterRedraw = await J.evaluate(`(() => {
    const nav = document.querySelector('#settings-editor .settings-pages');
    const tab = nav.querySelector('[data-page=health][aria-pressed=true]');
    const tr = tab?.getBoundingClientRect();
    return {
      tabLeft: tr ? Math.round(tr.left) : null, tabRight: tr ? Math.round(tr.right) : null,
      winScrollY: Math.round(window.scrollY), activeAction: document.activeElement?.dataset.action ?? null,
    };
  })()`);
  check('390 × 844 phone nav: trusted pointer click keeps selected tab in view on mount and re-render without page scroll or focus loss',
    phoneNavAfterMount.tabLeft != null && phoneNavAfterMount.tabLeft >= 0 && phoneNavAfterMount.tabRight <= 390
    && phoneNavAfterMount.winScrollY === 0 && phoneNavAfterMount.docScrollTop === 0
    && phoneNavAfterRedraw.tabLeft != null && phoneNavAfterRedraw.tabLeft >= 0 && phoneNavAfterRedraw.tabRight <= 390
    && phoneNavAfterRedraw.winScrollY === 0 && focusBeforeRedraw === 'ask' && phoneNavAfterRedraw.activeAction === 'ask',
    JSON.stringify({ phoneNavAfterMount, phoneNavAfterRedraw, focusBeforeRedraw }));

  // Verify the real #settings-editor pane at 390×844 with BOTH worse checkpoint AND available update fits above y=844.
  const phoneRealWorseUpd = await J.evaluate(`(async (data) => {
    const patched = structuredClone(data);
    patched.update = { newer: true, latest: '99.0.0', url: 'https://github.com/jmpijll/noise/releases/tag/v99.0.0', checked_at_ms: patched.now_ms };
    patched.checks = [{ id: 'https:b.example:8443', label: 'Public HTTPS', detail: 'TLS failed', endpoint: 'b.example:8443', state: 'failed', source: 'outside', tested_by: 'Mara', tested_at_ms: patched.now_ms }];
    patched.checkpoint = { saved_at_ms: patched.now_ms - 60000, version: patched.version, image_ref: patched.image_ref, schema_version: 1,
      checks: [{ id: 'https:a.example:443', label: 'Public HTTPS', detail: 'reachable', endpoint: 'a.example:443', state: 'ok', source: 'outside', tested_by: 'Mara', tested_at_ms: patched.now_ms - 60000 }],
      worse: ['https:b.example:8443', 'https:a.example:443'] };
    const { mountHealth } = await import('/client/health.mjs');
    const panel = document.querySelector('[data-settings=health]');
    const store = Object.assign(new EventTarget(), { host: async () => patched });
    const v = mountHealth(panel.querySelector('#health-content'), { store, me: { rank: 'owner', member_id: 1 }, serverName: () => 'After Hours' });
    for (let i = 0; i < 100 && !panel.querySelector('.hl-worse'); i++) await new Promise((r) => setTimeout(r, 20));
    const box = (sel) => { const el = panel.querySelector(sel); if (!el) return null; const r = el.getBoundingClientRect(); return { y: Math.round(r.y), bottom: Math.round(r.bottom), h: Math.round(r.height) }; };
    const out = {
      worse: box('.hl-worse'),
      update: box('.hl-update'),
      updateHead: box('.hl-upd'),
      notesBtn: box('[data-key=notes]'),
      summary: box('#health-advanced > summary'),
      stepsOpen: !!panel.querySelector('.hl-steps-wrap')?.open,
      panelScrollW: panel.scrollWidth, panelClientW: panel.clientWidth,
    };
    panel.querySelector('#health-advanced > summary').click();
    panel.querySelector('.hl-steps-wrap > summary').click();
    await new Promise((r) => setTimeout(r, 20));
    const body = panel.querySelector('[data-key=steps-body]');
    const bs = getComputedStyle(body);
    out.expandedScrollable = /auto|scroll/.test(bs.overflowY) && body.scrollHeight > body.clientHeight && Math.round(body.getBoundingClientRect().height) <= 160;
    v.destroy();
    return out;
  })(${JSON.stringify(afterCp)})`);
  // Remount real settings health pane after the worse+update check.
  await J.evaluate(`${q('#settings-close')}.click(); void 0`);
  await waitFor(J, 'closed after phone real check', `!${q('#settings-editor')}.open`);
  await J.evaluate(`${q('#open-settings')}.click(); ${q('[data-page=health]')}.click(); void 0`);
  await waitFor(J, 'reopened after phone real check', view('ready'));

  await J.evaluate(`(async (data) => {
    const { mountHealth } = await import('/client/health.mjs');
    const host = document.createElement('div');
    host.id = '__phone_probe';
    host.style.cssText = 'position:fixed;inset:0;z-index:99999;background:var(--bg2);overflow-y:auto;overflow-x:hidden;padding:12px;';
    document.body.append(host);
    const patched = structuredClone(data);
    patched.update = { newer: true, latest: '99.0.0', url: 'https://github.com/jmpijll/noise/releases/tag/v99.0.0', checked_at_ms: patched.now_ms };
    patched.checks = [{ id: 'https:b.example:8443', label: 'Public HTTPS', detail: 'TLS failed', endpoint: 'b.example:8443', state: 'failed', source: 'outside', tested_by: 'Mara', tested_at_ms: patched.now_ms }];
    patched.checkpoint = { saved_at_ms: patched.now_ms - 60000, version: patched.version, image_ref: patched.image_ref, schema_version: 1,
      checks: [{ id: 'https:a.example:443', label: 'Public HTTPS', detail: 'reachable', endpoint: 'a.example:443', state: 'ok', source: 'outside', tested_by: 'Mara', tested_at_ms: patched.now_ms - 60000 }],
      worse: ['https:b.example:8443', 'https:a.example:443'] };
    const store = Object.assign(new EventTarget(), { host: async () => patched });
    window.__phoneView = mountHealth(host, { store, me: { rank: 'owner', member_id: 1 }, serverName: () => 'After Hours' });
    for (let i = 0; i < 100 && !host.querySelector('.hl-worse'); i++) await new Promise((r) => setTimeout(r, 20));
    host.querySelector('#health-advanced').open = true;
  })(${JSON.stringify(afterCp)})`);
  const phone = await J.evaluate(`(() => {
    const root = document.getElementById('__phone_probe');
    const box = (sel) => { const el = root.querySelector(sel); if (!el) return null; const r = el.getBoundingClientRect(); return { x: Math.round(r.x), y: Math.round(r.y), bottom: Math.round(r.bottom), w: Math.round(r.width), h: Math.round(r.height) }; };
    const kpis = [...root.querySelectorAll('.hl-kpi')].map((k) => { const r = k.getBoundingClientRect(); return { x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.width), h: Math.round(r.height) }; });
    const targets = [...root.querySelectorAll('button, a[href], summary, select')].filter((el) => el.getClientRects().length).map((el) => ({
      key: el.dataset.key || el.textContent.trim().slice(0, 24), h: Math.round(el.getBoundingClientRect().height) }));
    return {
      docScrollW: document.documentElement.scrollWidth,
      paneScrollW: root.scrollWidth,
      paneClientW: root.clientWidth,
      kpis,
      head: box('.hl-head'),
      worse: box('.hl-worse'),
      update: box('.hl-update'),
      updateHead: box('.hl-upd'),
      checks: box('.hl-checks'),
      chart: box('.hl-chart'),
      backup: box('.hl-backup'),
      smallTargets: targets.filter((t) => t.h < 44),
      targetCount: targets.length,
    };
  })()`);
  await J.evaluate('window.__phoneView?.destroy(); delete window.__phoneView; document.getElementById("__phone_probe")?.remove(); void 0;');
  // Also verify the real #settings-editor pane at 390×844 has no horizontal overflow and >=44px close/nav targets.
  const phoneSettings = await J.evaluate(`(() => {
    const ed = document.getElementById('settings-editor');
    const panel = ed.querySelector('[data-settings=health]');
    const close = document.getElementById('settings-close').getBoundingClientRect();
    return { docScrollW: document.documentElement.scrollWidth, panelScrollW: panel.scrollWidth, panelClientW: panel.clientWidth, closeH: Math.round(close.height) };
  })()`);
  await J.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  // Reopen at desktop 1440×900 so auto-open steps are open for step 3 and clipboard checks.
  await J.evaluate(`${q('#settings-close')}.click(); void 0`);
  await waitFor(J, 'closed before desktop restore', `!${q('#settings-editor')}.open`);
  await J.evaluate(`${q('#open-settings')}.click(); ${q('[data-page=health]')}.click(); void 0`);
  await waitFor(J, 'reopened at desktop', view('ready'));
  await J.evaluate(`document.querySelector('[data-action=check-update]')?.click(); void 0`);
  await waitFor(J, 'update restored after phone check', `${q('#hl-update-title')}.textContent.includes('99.0.0 is available')`);
  await J.evaluate(`${q('#health-advanced')}.open = true; ${q('#health-steps')}.open = true; void 0`);
  const k = phone.kpis;
  const kpi2x2 = k.length === 4 && Math.abs(k[0].y - k[1].y) <= 2 && Math.abs(k[2].y - k[3].y) <= 2 && k[2].y > k[0].y && k[0].x < k[1].x && k[2].x < k[3].x;
  const phoneOrder = phone.worse && phone.update && phone.checks && phone.chart && phone.backup
    && phone.update.y >= phone.head.bottom - 1 && phone.worse.y >= phone.update.bottom - 1 && phone.worse.bottom <= 844
    && phone.updateHead.bottom <= 844 && phone.update.bottom <= 844 && phone.checks.y >= phone.worse.bottom - 1
    && phone.chart.y >= phone.checks.bottom - 1 && phone.backup.y >= phone.chart.bottom - 1;
  check('390 × 844 phone: single column, no horizontal scroll, 2×2 KPIs, worse+update <= 844 fold with summary/actions, 44 px targets',
    phone.docScrollW <= 390 && phone.paneScrollW <= phone.paneClientW && phoneSettings.docScrollW <= 390 && phoneSettings.panelScrollW <= phoneSettings.panelClientW
    && kpi2x2 && phoneOrder && phone.targetCount >= 6 && phone.smallTargets.length === 0 && phoneSettings.closeH >= 44
    && phoneRealWorseUpd.worse && phoneRealWorseUpd.update && phoneRealWorseUpd.update.bottom <= 844
    && phoneRealWorseUpd.notesBtn && phoneRealWorseUpd.notesBtn.bottom <= 844 && phoneRealWorseUpd.summary && phoneRealWorseUpd.summary.bottom <= 844
    && !phoneRealWorseUpd.stepsOpen && phoneRealWorseUpd.expandedScrollable && phoneRealWorseUpd.panelScrollW <= phoneRealWorseUpd.panelClientW,
    JSON.stringify({ phone, phoneSettings, phoneRealWorseUpd, kpi2x2, phoneOrder }));

  // The recovery steps (same schema -> restart flow: stop and start, each with
  // its own Copy, and one Copy for the whole chain; no restore, undo or discard).
  const chain = steps.recovery_steps[0].command;
  const shown = await J.evaluate(`[...document.querySelectorAll('.hl-rstep')].map((s) => ({ id: s.dataset.step,
    parts: [...s.querySelectorAll('.hl-rsub > li')].map((li) => [li.dataset.part, li.querySelector('code').textContent]),
    code: s.querySelector('.hl-rsub') ? null : s.querySelector('code').textContent, optional: !!s.querySelector('p small') }))`);
  const copyKeys = ['rs-recover-stop', 'rs-recover-up', 'rs-recover'];
  for (const [i, k] of copyKeys.entries()) {
    await click(J, `.hl-rstep [data-copy=${k}]`);
    await waitFor(J, k + ' copied', `window.__copied.length === ${i + 2}`);
  }
  const copiedSteps = await J.evaluate('window.__copied.slice(1)');
  const rec = shown.find((s) => s.id === 'recover');
  const parts = rec?.parts.map(([, c]) => c) || [];
  const restartUi = await J.evaluate(`({
    title: ${q('.hl-rsteps-title')}?.textContent ?? '',
    reason: ${q('.hl-recovery-note')}?.textContent ?? '',
    rstepsText: ${q('.hl-rsteps')}?.textContent ?? '',
    recoverBoxText: ${q('.hl-recover')}?.textContent ?? '',
    backupWrap: ${q('[data-copy=cmd-backup]')}.closest('li')?.textContent ?? '',
  })`);
  check('the recovery steps show stop and start for a same-schema checkpoint (no restore, undo or discard)',
    shown.map((s) => s.id).join() === 'recover' && rec.parts.map(([p]) => p).join() === 'stop,up'
    && parts.join(' \\\n  && ') === chain && /stop 'server'$/.test(parts[0])
    && /up -d --wait --pull never --no-build 'server'$/.test(parts[1])
    && !steps.recovery.includes(' restore ') && !steps.recovery.includes('--discard') && !steps.recovery.includes('--undo'), JSON.stringify(shown));
  check('restart recovery flow: titled from recovery.label, shows recovery.reason, and says nothing about restore in step 3',
    restartUi.title.trim() === afterCp.recovery.label && restartUi.title.trim() === 'Roll back'
    && restartUi.reason.includes(afterCp.recovery.reason)
    && !/restore/i.test(restartUi.rstepsText)
    && /restore the backup only if the upgrade changed the data/i.test(restartUi.recoverBoxText)
    && restartUi.backupWrap.includes(`noise-data-${afterCp.version}.tgz`), JSON.stringify(restartUi));
  check('each Copy copies exactly its own command; Copy all copies the whole chain',
    JSON.stringify(copiedSteps) === JSON.stringify([...parts, chain]), JSON.stringify(copiedSteps));
  const note = await text(J, '[data-key=state-placeholder]');
  check('a host whose data folder is not a container path says so, and the commands carry a placeholder, never /data/identity',
    steps.state_placeholder === true && /isn’t a path inside a container/.test(note || '') && !steps.recovery.includes("'/data/identity'"), JSON.stringify({ note, placeholder: steps.state_placeholder }));
  await J.evaluate('window.__blockClipboard = true; void 0');
  await click(J, '.hl-cmd [data-copy=cmd-pin]');
  await waitFor(J, 'fallback text', `!!${q('.hl-copy-fallback')}`);
  const fallback = await J.evaluate(`({ value: ${q('.hl-copy-fallback')}.value, focused: document.activeElement === ${q('.hl-copy-fallback')} })`);
  check('a blocked clipboard leaves the command selected to copy by hand', fallback.value === steps.pin && fallback.focused, JSON.stringify(fallback));
  await J.evaluate('window.__blockClipboard = false; void 0');

  // 7. Backups: unknown, with a how-to.
  const backup = await J.evaluate(`({ state: ${q('[data-check=backup]')}.dataset.state, text: ${q('[data-check=backup]')}.textContent, hidden: ${q('#hl-backup-how')}.hidden })`);
  await click(J, '[data-action=backup-how]');
  await waitFor(J, 'how-to open', `!${q('#hl-backup-how')}.hidden && ${q('[data-action=backup-how]')}.getAttribute('aria-expanded') === 'true'`);
  const how = await text(J, '#hl-backup-how');
  check('the last backup is unknown to Noise, with a how-to', backup.state === 'unknown' && backup.text.includes('Not visible to Noise') && backup.hidden
    && how.includes('busybox tar czf') && how.includes(steps.stop), JSON.stringify(backup));
  const volume = await J.evaluate(`${q('[data-check=volume]')}.dataset.state`);
  check('the /data volume is writable', volume === 'ok', volume);

  // 8. Reachability: ask Mara; her Windows app asks her first.
  await click(J, '[data-action=ask]');
  await waitFor(J, 'member list', `${q('#hl-ask-member')}?.options.length === 8`);
  await J.evaluate(`${q('#hl-ask-member')}.value = '${h.members.mara.member_id}'; void 0`);
  await click(J, '.hl-ask button[type=submit]');
  await waitFor(M, 'prompt shown', `${q('.reach-prompt')}?.open === true`);
  const prompt = await text(M, '.reach-prompt');
  const probedBefore = await M.evaluate('window.__probes.length');
  check('the member sees who asked, and nothing runs before they accept', prompt.includes('Jamie asked for a reachability test') && prompt.includes('IP address isn’t stored') && probedBefore === 0, prompt);
  await waitFor(J, 'request listed', `${q('.hl-requests')}?.textContent.includes('Mara · waiting')`);
  // The host answers the first report busy: the page sends the finished
  // result again, without running the probes again.
  await M.evaluate(`window.__reports = 0; window.__busy = 1; { const real = window.fetch; window.fetch = (url, init) => {
    if (typeof init?.body === 'string' && init.body.includes('"report_reachability"')) { window.__reports++;
      if (window.__busy-- > 0) return Promise.resolve(new Response(JSON.stringify({ ok: false, error: 'server_busy' }), { headers: { 'content-type': 'application/json' } })); }
    return real(url, init); }; } void 0`);
  await click(M, '.reach-prompt [data-action=run-test]');
  await waitFor(M, 'test sent', `${q('.reach-prompt .hl-note')}?.textContent.startsWith('Sent to Jamie')`);
  const sends = await M.evaluate('({ reports: window.__reports, probes: window.__probes.length })');
  check('a busy answer does not strand a finished test: the result is sent again, the probes run once', sends.reports === 2 && sends.probes === 1, JSON.stringify(sends));
  const { passed, accepted } = await M.evaluate('window.__probes[0]');
  check('the page passes only the request and the session; the app gets the token and endpoints from the server',
    passed.join() === 'request_id,session' && /^[0-9a-f]{32}$/.test(accepted.token) && /^[0-9a-f]{64}$/.test(accepted.pin) && accepted.native.port === 47990,
    JSON.stringify({ passed, accepted: { ...accepted, token: '…', pin: '…' } }));
  await waitFor(J, 'result shown', `${q('.hl-checks .hl-card-h small')}.textContent.startsWith('last run from Mara')`);
  await waitFor(J, 'running ended', `!(${q('.hl-requests')}?.textContent.includes('Mara · testing'))`);
  check('the owner’s “testing…” ends when the result lands', true);
  const native = await J.evaluate(`(() => { const r = ${q('[data-check=native]')}; return { state: r.dataset.state, when: r.children[3].textContent, title: r.children[3].title, detail: r.querySelector('small').textContent }; })()`);
  check('the result is stored with who and when; the app\'s word alone is no pass', native.state === 'failed' && native.detail.includes('never received the test') && /· just now$/.test(native.when) && native.title.startsWith('tested by Mara at'), JSON.stringify(native));
  const stored = await hostApi('jamie', 'health', { op: 'overview' });
  check('…and survives in the overview (who, when, where)', stored.reachability.last.by === 'Mara' && Date.now() - stored.reachability.last.at_ms < 60000 && stored.reachability.last.vantage, JSON.stringify(stored.reachability.last));
  await click(M, '.reach-prompt [data-action=decline-test]');
  await waitFor(M, 'prompt closed', `!${q('.reach-prompt')}`);
  // A second request, declined.
  await click(J, '[data-action=ask]');
  await waitFor(J, 'member list again', `${q('#hl-ask-member')}?.options.length === 8`);
  await J.evaluate(`${q('#hl-ask-member')}.value = '${h.members.mara.member_id}'; void 0`);
  await click(J, '.hl-ask button[type=submit]');
  await waitFor(M, 'second prompt', `${q('.reach-prompt')}?.open === true`);
  await click(M, '.reach-prompt [data-action=decline-test]');
  await waitFor(J, 'declined shown', `${q('.hl-requests')}?.textContent.includes('Mara · declined')`);
  check('a declined request shows as declined and runs nothing', (await M.evaluate('window.__probes.length')) === 1);

  // 9. Members never receive the owner's health events.
  const memberKinds = await M.evaluate('window.hostEvents');
  const ownerKinds = await J.evaluate('window.hostEvents');
  check('health events reach the owner only; reachability events only their member', !memberKinds.includes('health') && memberKinds.includes('reachability')
    && ownerKinds.includes('health') && !ownerKinds.includes('reachability'), JSON.stringify({ memberKinds, ownerKinds }));

  // 10. Offline keeps the last data and says so; back online it refreshes.
  await J.send('Network.enable');
  await J.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await waitFor(J, 'offline banner', `${q('.hl-stale')}?.textContent.includes('You’re offline')`);
  const offlineKeeps = await J.evaluate(`document.querySelectorAll('.hl-kpi').length === 4`);
  await J.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await waitFor(J, 'back online', `!${q('.hl-stale')} && ${view('ready')}`);
  check('offline: the last data stays with a clear banner, and it refreshes when back', offlineKeeps);

  // 11. Locked and forbidden states, from the module itself.
  const states = await J.evaluate(`(async () => {
    const { mountHealth } = await import('/client/health.mjs');
    const draw = async (rank, error) => {
      const root = document.createElement('div');
      document.body.append(root);
      const store = Object.assign(new EventTarget(), { host: async () => { throw new Error(error); } });
      const v = mountHealth(root, { store, me: { rank, member_id: 99 } });
      for (let i = 0; i < 100 && root.querySelector('.health-view').dataset.health === 'loading'; i++) await new Promise((r) => setTimeout(r, 20));
      const out = { state: root.querySelector('.health-view').dataset.health, text: root.textContent };
      v.destroy(); root.remove();
      return out;
    };
    return [await draw('owner', 'session refused'), await draw('owner', 'forbidden'), await draw('member', 'forbidden'), await draw('owner', 'Failed to fetch')];
  })()`);
  check('locked, forbidden and unreachable states say what happened', states[0].state === 'locked' && states[0].text.includes('Sign in again')
    && states[1].state === 'forbidden' && states[2].state === 'forbidden' && states[2].text.includes('Only the server owner')
    && states[3].state === 'unreachable' && states[3].text.includes('Try again'), JSON.stringify(states));

  // 11b. The session gate (WP3 signals) and rank loss, on the member's page
  // with the module mounted on a fake store that serves a real overview: the
  // snapshot goes on the first signal, a refresh already in flight cannot
  // bring it back, and going offline afterwards does not either.
  const overview = await hostApi('jamie', 'health', { op: 'overview' });
  const diagnostics = await J.evaluate(`(async (data) => {
    const { mountHealth } = await import('/client/health.mjs');
    const root = document.createElement('div');
    root.style.width = '320px';
    document.body.append(root);
    data.presence.live_streams = 0;
    data.video.watch_samples = data.video.client_samples = [];
    const store = Object.assign(new EventTarget(), { host: async () => data });
    const v = mountHealth(root, { store, me: { rank: 'owner' } });
    await v.refresh();
    const panel = () => root.querySelector('.hl-diagnostics details');
    const initial = !panel().open && panel().textContent.includes('No recent streams') && !root.querySelector('.hl-table .hl-readings');
    panel().querySelector('summary').click();
    await new Promise(resolve => setTimeout(resolve, 30));
    data.presence.live_streams = 1;
    await v.refresh();
    const active = panel().open && panel().textContent.includes('No client reports yet') && panel().textContent.includes('optional');
    data.video.client_samples = [{ leg: 7, track: 1, path: 'viewer', codec: 'h264', at_ms: data.now_ms, metrics: { fps: 30 }, browser_reason: 'x'.repeat(100) }];
    data.video.metrics.relay_unconfirmed_deliveries = 3;
    await v.refresh();
    const metricRows = () => new Map([...panel().querySelectorAll('[data-part="stream-metrics"] dl > div')]
      .map((row) => [row.querySelector('dt')?.textContent, row.querySelector('dd')?.textContent]));
    const report = panel().textContent.includes('decoded 30 fps') && panel().scrollWidth <= panel().clientWidth;
    const unconfirmed = metricRows().get('Deliveries without acknowledgement') === '3'
      && metricRows().get('Drops (pub q / in-flight / relay read / full / deliv / watch q / gaps)')?.split(' / ').length === 7;
    delete data.video.metrics.relay_unconfirmed_deliveries;
    await v.refresh();
    const unconfirmedLegacy = metricRows().get('Deliveries without acknowledgement') === '—';
    delete data.video.metrics;
    delete data.video.watch_samples;
    delete data.video.client_samples;
    await v.refresh();
    const unavailable = panel().textContent.includes('unavailable on this server') && !panel().textContent.includes('No recent streams');
    v.destroy(); root.remove();
    return { initial, active, report, unconfirmed, unconfirmedLegacy, unavailable };
  })(${JSON.stringify(overview)})`);
  check('owner diagnostics stay open through refresh and distinguish missing reports, inactivity and older hosts',
    Object.values(diagnostics).every(Boolean), JSON.stringify(diagnostics));
  const worseBanner = await J.evaluate(`(async (data) => {
    const { mountHealth } = await import('/client/health.mjs');
    const root = document.createElement('div');
    document.body.append(root);
    const patched = structuredClone(data);
    patched.update = null;
    patched.checks = [{ id: 'https:b.example:8443', label: 'Public HTTPS', detail: 'TLS failed', endpoint: 'b.example:8443', state: 'failed', source: 'outside', tested_by: 'Mara', tested_at_ms: patched.now_ms }];
    patched.checkpoint = { saved_at_ms: patched.now_ms - 60000, version: patched.version, image_ref: patched.image_ref, schema_version: 1,
      checks: [{ id: 'https:a.example:443', label: 'Public HTTPS', detail: 'reachable', endpoint: 'a.example:443', state: 'ok', source: 'outside', tested_by: 'Mara', tested_at_ms: patched.now_ms - 60000 }],
      worse: ['https:b.example:8443', 'https:a.example:443'] };
    const store = Object.assign(new EventTarget(), { host: async () => patched });
    const v = mountHealth(root, { store, me: { rank: 'owner', member_id: 1 } });
    for (let i = 0; i < 100 && !root.querySelector('.hl-worse'); i++) await new Promise((r) => setTimeout(r, 20));
    const el = root.querySelector('.hl-worse');
    const upd = root.querySelector('.hl-update');
    const kpis = root.querySelector('.hl-kpis');
    const out = {
      text: el?.textContent ?? '',
      visible: !!el?.checkVisibility(),
      inDetails: !!el?.closest('details'),
      detailsOpen: !!root.querySelector('.hl-steps-wrap')?.open,
      // W225: readings, update action, then the problem rows with the recovery
      // warning; the recovery steps follow in Details.
      placed: !!(el && upd && kpis && upd.getBoundingClientRect().top >= kpis.getBoundingClientRect().bottom - 1 && el.getBoundingClientRect().top >= upd.getBoundingClientRect().bottom - 1
        && el.getBoundingClientRect().bottom <= root.querySelector('#health-advanced').getBoundingClientRect().top + 1),
    };
    v.destroy(); root.remove();
    return out;
  })(${JSON.stringify(overview)})`);
  check('a removed or replaced check in the worse banner shows its label and endpoint from the checkpoint',
    worseBanner.text.includes('Public HTTPS (b.example:8443)') && worseBanner.text.includes('Public HTTPS (a.example:443)'), JSON.stringify(worseBanner));
  check('worse banner is visible at top level, below the update action and above the recovery steps in Details, without expanding or checking updates',
    worseBanner.visible && !worseBanner.inDetails && !worseBanner.detailsOpen && worseBanner.placed, JSON.stringify(worseBanner));

  // 11c. Recovery flows: schema-upgraded "restore" and legacy-checkpoint "restore" (with copy_kind/copy_text/copy_steps).
  const restoreFlows = await J.evaluate(`(async (data) => {
    const { mountHealth } = await import('/client/health.mjs');
    const runCase = async ({ reason, schemaVersion, cpSchemaVersion, targetVersion = '1.4.3' }) => {
      const root = document.createElement('div');
      document.body.append(root);
      const patched = structuredClone(data);
      patched.schema_version = schemaVersion;
      patched.checkpoint = { saved_at_ms: patched.now_ms - 60000, version: targetVersion, image_ref: 'ghcr.io/jmpijll/noise:' + targetVersion, schema_version: cpSchemaVersion,
        refreshable: cpSchemaVersion == null || cpSchemaVersion !== schemaVersion || targetVersion !== patched.version,
        stale_reason: cpSchemaVersion == null ? 'saved without a data schema version; save again to record it' : null, checks: [], worse: [] };
      const targetImage = 'ghcr.io/jmpijll/noise:' + targetVersion;
      const backupFile = 'noise-data-' + targetVersion + '.tgz';
      const cmdCheck = "NOISE_IMAGE=noise:rollback docker compose --env-file '../host.env' run --rm --no-deps -v \\"$PWD:/backup:ro\\" 'server' restore '<state>' '/backup/" + backupFile + "' --check";
      const cmdStop = "docker compose --env-file '../host.env' stop 'server'";
      const cmdRestore = "NOISE_IMAGE=noise:rollback docker compose --env-file '../host.env' run --rm --no-deps -v \\"$PWD:/backup:ro\\" 'server' restore '<state>' '/backup/" + backupFile + "'";
      const cmdUp = "NOISE_IMAGE=noise:rollback docker compose --env-file '../host.env' up -d --wait --pull never --no-build 'server'";
      const chain = [cmdCheck, cmdStop, cmdRestore, cmdUp].join(' \\\\\\n  && ');
      const fullText = '# Noise recovery (Roll back and restore data): back to ' + targetVersion + ' (' + targetImage + ').\\n# Reason: ' + reason + '.\\n' + chain + '\\n';
      const copyKind = cpSchemaVersion != null ? 'conditional' : 'restore';
      const cmdCondRestore = "NOISE_IMAGE=noise:rollback docker compose --env-file '../host.env' run --rm --no-deps -v \\"$PWD:/backup:ro\\" 'server' restore '<state>' '/backup/" + backupFile + "' --if-schema-newer-than " + cpSchemaVersion;
      const copyChain = cpSchemaVersion != null ? [cmdStop, cmdCondRestore, cmdUp].join(' \\\\\\n  && ') : chain;
      const copyText = cpSchemaVersion != null
        ? '# Noise recovery (Roll back; restores backup only if schema > ' + cpSchemaVersion + '): back to ' + targetVersion + ' (' + targetImage + ').\\n' + copyChain + '\\n'
        : fullText;
      const copySteps = [{ id: 'recover', label: cpSchemaVersion != null ? 'Stop, restore ' + backupFile + ' if schema > ' + cpSchemaVersion + ', and start ' + targetVersion : 'Check ' + backupFile + ', stop, restore and start ' + targetVersion, command: copyChain, optional: false }];
      patched.recovery = {
        kind: 'restore',
        label: 'Roll back and restore data',
        reason,
        target_version: targetVersion,
        target_image: targetImage,
        pinned_tag: 'noise:rollback',
        backup_file: backupFile,
        schema_version: schemaVersion,
        checkpoint_schema_version: cpSchemaVersion,
        text: fullText,
        steps: [{ id: 'recover', label: 'Check ' + backupFile + ', stop, restore and start ' + targetVersion, command: chain, optional: false }],
        copy_kind: copyKind,
        copy_text: copyText,
        copy_steps: copySteps,
      };
      patched.steps.recovery = fullText;
      patched.steps.recovery_steps = patched.recovery.steps;
      const store = Object.assign(new EventTarget(), { host: async () => patched });
      const v = mountHealth(root, { store, me: { rank: 'owner', member_id: 1 } });
      for (let i = 0; i < 100 && !root.querySelector('.hl-rsteps'); i++) await new Promise((r) => setTimeout(r, 20));
      root.querySelector('.hl-steps-wrap').open = true;
      window.__copied = [];
      root.querySelector('[data-action=copy-recovery]').click();
      for (let i = 0; i < 40 && window.__copied.length < 1; i++) await new Promise((r) => setTimeout(r, 10));
      for (const k of ['rs-recover-check', 'rs-recover-stop', 'rs-recover-restore', 'rs-recover-up', 'rs-recover']) {
        root.querySelector('.hl-rstep [data-copy=' + k + ']')?.click();
      }
      await new Promise((r) => setTimeout(r, 30));
      const parts = [...root.querySelectorAll('.hl-rsub > li')].map((li) => [li.dataset.part, li.querySelector('code').textContent]);
      const copyParts = [...root.querySelectorAll('.hl-csub > li')].map((li) => [li.dataset.part, li.querySelector('code').textContent]);
      const copyBox = root.querySelector('[data-key=copy-recovery-steps]');
      const out = {
        title: root.querySelector('.hl-rsteps-title')?.textContent ?? '',
        reason: root.querySelector('.hl-recovery-note')?.textContent ?? '',
        rstepsText: root.querySelector('.hl-rsteps')?.textContent ?? '',
        backupCmd: root.querySelector('[data-copy=cmd-backup]')?.closest('.hl-cmd')?.querySelector('code')?.textContent ?? '',
        parts,
        copyKind: copyBox?.dataset.copyKind ?? null,
        copyParts,
        copyJoined: copyParts.map(([, c]) => c).join(' \\\\\\n  && '),
        copyText,
        copied: [...window.__copied],
        expectedCopied: [copyText, cmdCheck, cmdStop, cmdRestore, cmdUp, chain],
      };
      v.destroy(); root.remove();
      return out;
    };
    return {
      upgraded: await runCase({ reason: 'the data was upgraded to schema 2 after your 1.4.3 checkpoint at schema 1', schemaVersion: 2, cpSchemaVersion: 1 }),
      legacy: await runCase({ reason: 'your 1.4.3 checkpoint has no recorded schema version, so restoring the backup is the safe choice', schemaVersion: 1, cpSchemaVersion: null }),
    };
  })(${JSON.stringify(overview)})`);
  check('restore recovery flow (schema changed): title, reason, 4 steps targeting checkpoint, distinct running backup, exact copy',
    restoreFlows.upgraded.title.trim() === 'Roll back and restore data'
    && restoreFlows.upgraded.reason.includes('upgraded to schema 2 after your 1.4.3 checkpoint at schema 1')
    && restoreFlows.upgraded.rstepsText.includes('1.4.3') && restoreFlows.upgraded.rstepsText.includes('noise-data-1.4.3.tgz')
    && restoreFlows.upgraded.parts.map(([p]) => p).join() === 'check,stop,restore,up'
    && restoreFlows.upgraded.backupCmd.includes(`noise-data-${overview.version}.tgz`)
    && restoreFlows.upgraded.copyKind === 'conditional'
    && restoreFlows.upgraded.copyParts.map(([p]) => p).join() === 'stop,restore,up'
    && restoreFlows.upgraded.copyText.includes(restoreFlows.upgraded.copyJoined)
    && JSON.stringify(restoreFlows.upgraded.copied) === JSON.stringify(restoreFlows.upgraded.expectedCopied),
    JSON.stringify(restoreFlows.upgraded));
  check('legacy-checkpoint restore flow (schema_version null): title, legacy reason, target backup, and copy_text matches rendered copy_steps',
    restoreFlows.legacy.title.trim() === 'Roll back and restore data'
    && restoreFlows.legacy.reason.includes('has no recorded schema version, so restoring the backup is the safe choice')
    && restoreFlows.legacy.parts.map(([p]) => p).join() === 'check,stop,restore,up'
    && restoreFlows.legacy.copyKind === 'restore'
    && restoreFlows.legacy.copyParts.map(([p]) => p).join() === 'check,stop,restore,up'
    && restoreFlows.legacy.copyText.includes(restoreFlows.legacy.copyJoined)
    && JSON.stringify(restoreFlows.legacy.copied) === JSON.stringify(restoreFlows.legacy.expectedCopied),
    JSON.stringify(restoreFlows.legacy));

  // 11d. Refreshable checkpoint: offers Save checkpoint + reason even when a checkpoint exists, and updates after saving.
  const refreshableCp = await J.evaluate(`(async (data) => {
    const { mountHealth } = await import('/client/health.mjs');
    const run = async (staleReason) => {
      const root = document.createElement('div');
      document.body.append(root);
      let saved = false;
      const store = Object.assign(new EventTarget(), {
        host: async (area, cmd) => {
          if (cmd.op === 'save_checkpoint') { saved = true; return { saved_at_ms: data.now_ms, checks: 0, schema_version: 1 }; }
          const patched = structuredClone(data);
          patched.checkpoint = saved
            ? { saved_at_ms: patched.now_ms, version: patched.version, image_ref: patched.image_ref, schema_version: 1, refreshable: false, stale_reason: null, checks: [], worse: [] }
            : { saved_at_ms: patched.now_ms - 60000, version: patched.version, image_ref: patched.image_ref, schema_version: null, refreshable: true, stale_reason: staleReason, checks: [], worse: [] };
          return patched;
        },
      });
      const v = mountHealth(root, { store, me: { rank: 'owner', member_id: 1 } });
      for (let i = 0; i < 100 && !root.querySelector('.hl-update'); i++) await new Promise((r) => setTimeout(r, 20));
      const before = {
        btn: !!root.querySelector('[data-action=save-checkpoint]'),
        reason: root.querySelector('[data-key=checkpoint-stale]')?.textContent ?? '',
      };
      root.querySelector('[data-action=save-checkpoint]')?.click();
      for (let i = 0; i < 50 && !root.querySelector('.hl-ok'); i++) await new Promise((r) => setTimeout(r, 20));
      const after = {
        ok: root.querySelector('.hl-ok')?.textContent ?? '',
        btn: !!root.querySelector('[data-action=save-checkpoint]'),
        reason: root.querySelector('[data-key=checkpoint-stale]')?.textContent ?? '',
      };
      v.destroy(); root.remove();
      return { before, after };
    };
    return {
      hostReason: await run('saved without a data schema version; save again to record it'),
      fallbackReason: await run(null),
    };
  })(${JSON.stringify(overview)})`);
  check('refreshable checkpoint offers Save checkpoint with reason and clears to Checkpoint saved after save',
    refreshableCp.hostReason.before.btn
    && refreshableCp.hostReason.before.reason.includes('saved without a data schema version; save again to record it')
    && !refreshableCp.hostReason.after.btn && refreshableCp.hostReason.after.ok.includes('Checkpoint saved')
    && refreshableCp.fallbackReason.before.btn
    && refreshableCp.fallbackReason.before.reason.includes('Saved before schema tracking; save again'),
    JSON.stringify(refreshableCp));
  await M.evaluate(`(async (data) => {
    const { mountHealth } = await import('/client/health.mjs');
    window.__gate = { cases: {}, data };
    const mount = (name, me = { rank: 'owner', member_id: 1 }) => {
      const root = document.createElement('div');
      document.body.append(root);
      const pending = [];
      let refuse = null;
      let refuseOp = null;
      const store = Object.assign(new EventTarget(), { host: (area, cmd) => area === 'account' ? Promise.resolve({ members: [{ member_id: 2, display_name: 'Mara' }] })
        : refuse && (!refuseOp || cmd.op === refuseOp) ? Promise.reject(new Error(refuse))
        : new Promise((resolve) => pending.push(resolve)) });
      const view = mountHealth(root, { store, me });
      const c = { root, store, me, view, pending,
        refuse: (why, op = null) => { refuse = why; refuseOp = op; },
        answer: (patch = {}) => { for (const r of pending.splice(0)) r({ ...structuredClone(data), ...patch }); },
        state: () => root.querySelector('.health-view').dataset.health,
        shows: () => root.querySelectorAll('.hl-kpi').length > 0 || root.textContent.includes(data.version) };
      window.__gate.cases[name] = c;
      return c;
    };
    const until = async (ok) => { for (let i = 0; i < 150 && !ok(); i++) await new Promise((r) => setTimeout(r, 20)); return ok(); };
    window.__gate.until = until;
    const out = {};
    for (const signal of ['gated', 'locked']) {
      const c = mount(signal);
      c.answer();
      const shown = await until(() => c.state() === 'ready' && c.shows());
      // A refresh in flight when the gate closes...
      dispatchEvent(new CustomEvent('noise:host-events', { detail: { store: c.store, events: [{ kind: 'health' }] } }));
      const inFlight = c.pending.length;
      c.store.dispatchEvent(new Event(signal));
      const cleared = c.state() === 'locked' && !c.shows();
      // ...answers after it: ignored.
      c.answer();
      await new Promise((r) => setTimeout(r, 100));
      // Later health events ask nothing.
      dispatchEvent(new CustomEvent('noise:host-events', { detail: { store: c.store, events: [{ kind: 'health' }] } }));
      out[signal] = { shown, inFlight, cleared, state: c.state(), shows: c.shows(), asked: c.pending.length,
        text: c.root.textContent.includes('Sign in again') };
    }
    // Rank loss the page learns first (Settings updates 'me'), and one the
    // server reports (forbidden), both after a snapshot was shown.
    const page = mount('rank-page');
    page.answer();
    await until(() => page.shows());
    page.me.rank = 'member';
    dispatchEvent(new CustomEvent('noise:host-events', { detail: { store: page.store, events: [{ kind: 'health' }] } }));
    out.rankPage = { state: page.state(), shows: page.shows(), asked: page.pending.length };
    const server = mount('rank-server');
    server.answer();
    await until(() => server.shows());
    server.refuse('forbidden');
    dispatchEvent(new CustomEvent('noise:host-events', { detail: { store: server.store, events: [{ kind: 'health' }] } }));
    await until(() => server.state() === 'forbidden');
    out.rankServer = { state: server.state(), shows: server.shows() };
    // A forbidden or refused answer to an owner action clears the page the
    // same way as one to the overview.
    for (const [op, why] of [['check_update', 'forbidden'], ['save_checkpoint', 'unauthenticated'], ['request_reachability', 'forbidden']]) {
      const c = mount('deny-' + op);
      c.answer({ update: null, checkpoint: null });
      await until(() => c.shows());
      c.refuse(why, op);
      const $ = (s) => c.root.querySelector(s);
      if (op === 'check_update') $('[data-action=check-update]').click();
      if (op === 'save_checkpoint') $('[data-action=save-checkpoint]').click();
      if (op === 'request_reachability') {
        $('[data-action=ask]').click();
        await until(() => $('#hl-ask-member')?.options.length === 1);
        $('#hl-ask-member').value = '2';
        $('.hl-ask button[type=submit]').click();
      }
      await until(() => !c.shows());
      await new Promise((r) => setTimeout(r, 100));
      out['deny_' + op] = { state: c.state(), shows: c.shows(), asked: c.pending.length };
      c.view.destroy(); c.root.remove();
    }
    window.__gate.out = out;
  })(${JSON.stringify(overview)})`);
  const gateOut = await M.evaluate('window.__gate.out');
  for (const signal of ['gated', 'locked']) {
    const g = gateOut[signal];
    check(`'${signal}' drops the snapshot at once and a refresh in flight cannot bring it back`,
      g.shown && g.inFlight === 1 && g.cleared && g.state === 'locked' && !g.shows && g.asked === 0 && g.text, JSON.stringify(g));
  }
  check('a forbidden or refused answer to check_update, save_checkpoint or request_reachability clears the page at once',
    gateOut.deny_check_update?.state === 'forbidden' && gateOut.deny_save_checkpoint?.state === 'locked' && gateOut.deny_request_reachability?.state === 'forbidden'
    && ['check_update', 'save_checkpoint', 'request_reachability'].every((op) => !gateOut['deny_' + op].shows && gateOut['deny_' + op].asked === 0), JSON.stringify(gateOut));
  check('rank loss (the page\'s own or the server\'s) drops the snapshot',
    gateOut.rankPage.state === 'forbidden' && !gateOut.rankPage.shows && gateOut.rankPage.asked === 0
    && gateOut.rankServer.state === 'forbidden' && !gateOut.rankServer.shows, JSON.stringify(gateOut));
  // A busy answer, then the session gate closes before the retry: the
  // finished result is not sent again and the probes do not run again.
  const gated = await M.evaluate(`(async () => {
    const { initReachability } = await import('/client/health.mjs');
    let gate = null;
    const seen = { reports: 0, probes: 0 };
    const store = { token: 'member-token', gateError: () => gate, host: async (area, cmd) => {
      if (cmd.op === 'reachability_requests') return { requests: [{ request_id: 7777, requested_by: 'Jamie', expires_at_ms: Date.now() + 600000 }] };
      if (cmd.op === 'report_reachability') { seen.reports++; gate = new Error('session refused'); throw new Error('server_busy'); }
      return {};
    } };
    const bridge = { reachabilityProbe: async () => { seen.probes++; return { native: { ok: true } }; } };
    const life = new AbortController();
    initReachability({ store, signal: life.signal, bridge });
    const dialog = () => document.querySelector('.reach-prompt[data-request="7777"]');
    for (let i = 0; i < 150 && !dialog(); i++) await new Promise((r) => setTimeout(r, 20));
    dialog().querySelector('[data-action=run-test]').click();
    for (let i = 0; i < 150 && !dialog().querySelector('.hl-note').textContent.startsWith('The test couldn’t finish'); i++) await new Promise((r) => setTimeout(r, 20));
    await new Promise((r) => setTimeout(r, 1500));
    const out = { ...seen, status: dialog().querySelector('.hl-note').textContent };
    life.abort();
    return out;
  })()`);
  check('the retry goes through the session gate: once it closes, nothing is sent again', gated.reports === 1 && gated.probes === 1 && gated.status.includes('session refused'), JSON.stringify(gated));
  // Locked, then the connection drops and comes back: still locked, still
  // nothing shown, nothing asked.
  await M.send('Network.enable');
  await M.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await waitFor(M, 'member offline', '!navigator.onLine');
  await M.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await waitFor(M, 'member online', 'navigator.onLine');
  const afterOffline = await M.evaluate(`(async () => {
    await new Promise((r) => setTimeout(r, 100));
    return Object.fromEntries(['gated', 'locked', 'rank-page', 'rank-server'].map((k) => {
      const c = window.__gate.cases[k];
      const out = [k, { state: c.state(), shows: c.shows(), asked: c.pending.length }];
      c.view.destroy(); c.root.remove();
      return out;
    }));
  })()`);
  check('locked (or forbidden) outranks offline and online: nothing reappears',
    Object.values(afterOffline).every((c) => ['locked', 'forbidden'].includes(c.state) && !c.shows && c.asked === 0)
    && afterOffline.gated.state === 'locked' && afterOffline.locked.state === 'locked', JSON.stringify(afterOffline));

  // 12. Keyboard: every control on the page is reachable and visibly focused.
  const focus = await J.evaluate(`(() => {
    const els = [...document.querySelectorAll('.health-view button, .health-view a[href], .health-view summary, .health-view select, .health-view [tabindex="0"]')].filter((e) => e.getClientRects().length);
    return els.map((e) => { e.focus({ focusVisible: true }); const s = getComputedStyle(e); return [e.dataset.key || e.textContent.trim().slice(0, 20), document.activeElement === e, s.outlineStyle]; });
  })()`);
  check('every control takes focus', focus.length > 8 && focus.every(([, f]) => f), JSON.stringify(focus.filter(([, f]) => !f)));

  if (DO_SHOTS) {
    await fsp.mkdir(SHOTS_DIR, { recursive: true });
    const snap = async (b, [w, ht], name, mobile = false) => {
      await b.send('Emulation.setDeviceMetricsOverride', { width: w, height: ht, deviceScaleFactor: 1, mobile });
      await b.evaluate(`document.querySelector('.settings-pages [aria-pressed=true]')?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' })`);
      await new Promise((r) => setTimeout(r, 150));
      await b.evaluate('document.activeElement?.blur()');
      const { data } = await b.send('Page.captureScreenshot', { format: 'png', clip: { x: 0, y: 0, width: w, height: ht, scale: 1 } });
      await fsp.writeFile(path.join(SHOTS_DIR, name + '.png'), Buffer.from(data, 'base64'));
    };
    const sizes = [['', [1440, 900], false], ['-820', [820, 560], false], ['-phone', [390, 844], true]];
    const baseOverview = await hostApi('jamie', 'health', { op: 'overview' });
    const makeShotState = (kind) => {
      const d = structuredClone(baseOverview);
      d.reachability.open = [];
      if (kind === 'overview') { d.update = null; d.checkpoint = null; return d; }
      if (kind === 'steps') {
        d.update = { newer: true, latest: '99.0.0', url: 'https://github.com/jmpijll/noise/releases/tag/v99.0.0', checked_at_ms: d.now_ms };
        if (d.checkpoint) d.checkpoint.worse = [];
        return d;
      }
      if (kind === 'worse') {
        d.update = null;
        d.checks = [
          { id: 'https:b.example:8443', label: 'Public HTTPS', detail: 'TLS handshake failed', endpoint: 'b.example:8443', state: 'failed', source: 'outside', tested_by: 'Mara', tested_at_ms: d.now_ms - 60000 },
          ...d.checks.filter((c) => c.id !== 'https'),
        ];
        d.checkpoint = {
          saved_at_ms: d.now_ms - 120000, version: d.version, image_ref: d.image_ref, schema_version: d.schema_version,
          checks: [{ id: 'https:a.example:443', label: 'Public HTTPS', detail: 'reachable', endpoint: 'a.example:443', state: 'ok', source: 'outside', tested_by: 'Mara', tested_at_ms: d.now_ms - 120000 }],
          worse: ['https:b.example:8443', 'https:a.example:443'],
        };
        return d;
      }
      if (kind === 'recovery-restart') {
        d.update = { newer: true, latest: '99.0.0', url: 'https://github.com/jmpijll/noise/releases/tag/v99.0.0', checked_at_ms: d.now_ms };
        if (d.checkpoint) d.checkpoint.worse = [];
        return d;
      }
      if (kind === 'recovery-restore') {
        d.update = { newer: true, latest: '99.0.0', url: 'https://github.com/jmpijll/noise/releases/tag/v99.0.0', checked_at_ms: d.now_ms };
        d.schema_version = 2;
        d.checkpoint = { saved_at_ms: d.now_ms - 120000, version: '1.4.3', image_ref: 'ghcr.io/jmpijll/noise:1.4.3', schema_version: 1, refreshable: true,
          stale_reason: 'saved on Noise 1.4.3 (running 1.4.4)', checks: [], worse: [] };
        const backupFile = 'noise-data-1.4.3.tgz';
        const reason = 'the data was upgraded to schema 2 after your 1.4.3 checkpoint at schema 1';
        const cmdCheck = `NOISE_IMAGE=noise:rollback docker compose --env-file '../host.env' run --rm --no-deps -v "$PWD:/backup:ro" 'server' restore '<state>' '/backup/${backupFile}' --check`;
        const cmdStop = `docker compose --env-file '../host.env' stop 'server'`;
        const cmdRestore = `NOISE_IMAGE=noise:rollback docker compose --env-file '../host.env' run --rm --no-deps -v "$PWD:/backup:ro" 'server' restore '<state>' '/backup/${backupFile}'`;
        const cmdCondRestore = `NOISE_IMAGE=noise:rollback docker compose --env-file '../host.env' run --rm --no-deps -v "$PWD:/backup:ro" 'server' restore '<state>' '/backup/${backupFile}' --if-schema-newer-than 1`;
        const cmdUp = `NOISE_IMAGE=noise:rollback docker compose --env-file '../host.env' up -d --wait --pull never --no-build 'server'`;
        const chain = [cmdCheck, cmdStop, cmdRestore, cmdUp].join(' \\\n  && ');
        const copyChain = [cmdStop, cmdCondRestore, cmdUp].join(' \\\n  && ');
        const text = `# Noise recovery (Roll back and restore data): back to 1.4.3 (ghcr.io/jmpijll/noise:1.4.3).\n# Reason: ${reason}.\n${chain}\n`;
        const copyText = `# Noise recovery (Roll back; restores backup only if schema > 1): back to 1.4.3 (ghcr.io/jmpijll/noise:1.4.3).\n${copyChain}\n`;
        const copySteps = [{ id: 'recover', label: `Stop, restore ${backupFile} if schema > 1, and start 1.4.3`, command: copyChain, optional: false }];
        d.recovery = { kind: 'restore', label: 'Roll back and restore data', reason, target_version: '1.4.3', target_image: 'ghcr.io/jmpijll/noise:1.4.3',
          pinned_tag: 'noise:rollback', backup_file: backupFile, schema_version: 2, checkpoint_schema_version: 1, text,
          steps: [{ id: 'recover', label: `Check ${backupFile}, stop, restore and start 1.4.3`, command: chain, optional: false }],
          copy_kind: 'conditional', copy_text: copyText, copy_steps: copySteps };
        d.steps.recovery = text;
        d.steps.recovery_steps = d.recovery.steps;
        return d;
      }
      return d;
    };
    await J.evaluate(`(() => {
      window.__shotData = null;
      const real = window.fetch;
      window.fetch = async (url, init) => {
        if (window.__shotData && typeof init?.body === 'string' && init.body.includes('"area":"health"') && init.body.includes('"op":"overview"')) {
          return new Response(JSON.stringify({ ok: true, result: window.__shotData }), { headers: { 'content-type': 'application/json' } });
        }
        return real(url, init);
      };
    })()`);
    const renderShot = async (kind, prefix, { openSteps = false, scrollToRecovery = false } = {}) => {
      const payload = makeShotState(kind);
      await J.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await J.evaluate(`window.__shotData = ${JSON.stringify(payload)}; void 0`);
      await J.evaluate(`if (${q('#settings-editor')}.open) ${q('#settings-close')}.click(); void 0`);
      await waitFor(J, 'closed before shot ' + prefix, `!${q('#settings-editor')}.open`);
      await J.evaluate(`${q('#open-settings')}.click(); ${q('[data-page=health]')}.click(); void 0`);
      await waitFor(J, 'shot ready ' + prefix, view('ready'));
      if (openSteps) {
        await J.evaluate(`(() => { const d = ${q('.hl-steps-wrap')}; if (d) d.open = true; })()`);
      } else {
        await J.evaluate(`(() => { const d = ${q('.hl-steps-wrap')}; if (d) d.open = false; })()`);
      }
      if (scrollToRecovery) {
        await J.evaluate(`(() => { const b = ${q('[data-key=steps-body]')}; const r = ${q('.hl-rsteps')}; if (b && r) b.scrollTop = Math.max(0, r.offsetTop - b.offsetTop - 8); })()`);
      }
      for (const [suffix, sz, mob] of sizes) await snap(J, sz, prefix + suffix, mob);
    };
    await renderShot('overview', 'health', { openSteps: false });
    await renderShot('steps', 'health-steps', { openSteps: true });
    await renderShot('worse', 'health-worse', { openSteps: false });
    await renderShot('recovery-restart', 'health-recovery-restart', { openSteps: true, scrollToRecovery: true });
    await renderShot('recovery-restore', 'health-recovery-restore', { openSteps: true, scrollToRecovery: true });
    console.log('Wrote WP12 shots to ' + path.relative(ROOT, SHOTS_DIR));
  }
} catch (e) {
  check('the suite ran to the end', false, e.stack);
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  await h.close();
  feed.close();
}
const failed = results.filter(([, ok]) => !ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed`);
if (failed.length) process.exit(1);
