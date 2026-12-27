// Settings (UX work package 10), headless, on the dev-ui harness.
//
// Geometry and colours of the full-screen Settings are measured against the
// mockup (screen `settings`, state `ssave`) in the same headless Chromium at
// 1440x900; 820x560 and 390x844 get layout and tap-target checks (the mockup
// draws neither). The real host serves every account, member and health
// value; the Windows app's bridge is the fixture in dev-fixture-settings.mjs
// (ducking is the one setting that needs it) and passes its conformance test.
// Chromium's fake microphone feeds the live meter. Every wait polls the page
// or the host; nothing sleeps for a fixed time except where a timer is the
// thing under test (the gate's 300 ms hangover).
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/settings.mjs [--binary path]
import assert from 'node:assert/strict';
import path from 'node:path';
import { readFileSync } from 'node:fs';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, click, retryingApi, wait } from './util.mjs';
import { desktopBridgeSource, desktopConformanceSource } from '../dev-fixture-settings.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const MOCKUP_FILE = process.env.NOISE_SETTINGS_MOCKUP || path.join(ROOT, 'docs', 'ux-hillclimb', 'mockup.html');
// Simulate the build under test so an unrelated update prompt cannot steal focus.
const version = readFileSync(path.join(ROOT, 'Cargo.toml'), 'utf8').match(/^version\s*=\s*"([^"]+)"/m)[1];
const binaryArg = process.argv.indexOf('--binary');

const { until, waitFor } = poller(50);
const text = (b, sel) => b.evaluate(`${q(sel)}?.textContent ?? null`);
const val = (b, sel) => b.evaluate(`${q(sel)}?.value ?? null`);
async function press(b, key, { modifiers = 0, code = key, vk } = {}) {
  const keyCode = vk ?? (key.length === 1 ? key.toUpperCase().charCodeAt(0) : { Enter: 13, Escape: 27, ArrowDown: 40, ArrowUp: 38, ArrowLeft: 37, ArrowRight: 39, Home: 36, End: 35, PageUp: 33, PageDown: 34, Tab: 9, ' ': 32 }[key]);
  const base = { key, code, windowsVirtualKeyCode: keyCode, nativeVirtualKeyCode: keyCode, modifiers };
  const printable = !modifiers && (key.length === 1 || key === 'Enter');
  await b.send('Input.dispatchKeyEvent', { type: printable ? 'keyDown' : 'rawKeyDown', ...base, ...(printable ? { text: key === 'Enter' ? '\r' : key } : {}) });
  await b.send('Input.dispatchKeyEvent', { type: 'keyUp', ...base });
}
const CTRL = 2;

const results = [];
const check = (name, ok, detail = '') => { results.push([name, ok]); console.log((ok ? 'ok   ' : 'FAIL ') + name + (ok ? '' : ' ' + detail)); };
// A check that throws is a failed check, not a crashed run.
async function step(name, fn) {
  try { const r = await fn(); check(name, r === true, typeof r === 'string' ? r : String(r)); }
  catch (e) { check(name, false, e.message); }
}

installCleanup();
const h = await startDevUi({
  port: 0, seed: 'demo', fixture: 'voice', voice: false, sessionFile: false, log: () => {},
  binary: binaryArg > 0 ? process.argv[binaryArg + 1] : undefined,
});
const browsers = [];
const hostApi = retryingApi(h);
const fakeClipboard = `window.__copied = []; Object.defineProperty(navigator, 'clipboard', { value: { writeText: async (t) => {
  if (window.__blockClipboard) throw new DOMException('blocked', 'NotAllowedError'); window.__copied.push(t); } } });`;
async function open(label, who, { size = [1440, 900], scale = 1, desktop = null, notification = null, init = '' } = {}) {
  const b = await launchBrowser({ label: 'settings-' + label, disableGpu: true });
  browsers.push(b);
  const [width, height] = size;
  await b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: scale, mobile: width < 500 });
  if (width < 500) await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: fakeClipboard });
  if (desktop) await b.send('Page.addScriptToEvaluateOnNewDocument', { source: desktopBridgeSource({ version, ...desktop }) });
  if (notification) await b.send('Page.addScriptToEvaluateOnNewDocument', { source: notification });
  if (init) await b.send('Page.addScriptToEvaluateOnNewDocument', { source: init });
  await b.navigate(h.signInUrl(who));
  await waitFor(b, label + ' signed in', "!document.querySelector('#panes').hidden && !document.querySelector('#message').disabled", 30000);
  await waitFor(b, label + ' fonts', "document.fonts.status === 'loaded'");
  return b;
}
const openSettings = async (b, page) => {
  await b.evaluate(`${q('#open-settings')}.focus(); void 0`);
  await click(b, '#open-settings');
  await waitFor(b, 'settings open', `${q('#settings-editor')}.open`);
  await b.evaluate("Promise.all(document.querySelector('#settings-editor').getAnimations().map(a => a.finished))");
  if (page) { await click(b, `.settings-pages [data-page=${page}]`); await waitFor(b, page + ' page', `!${q('[data-settings=' + page + ']')}.hidden`); }
};
const closeSettings = async (b) => {
  await click(b, '#settings-close');
  await waitFor(b, 'settings closed', `!${q('#settings-editor')}.open`);
};
const stored = (b) => b.evaluate("JSON.parse(localStorage.getItem('noise.web.media.v1') || '{}')");
const pickImage = async (browser, id, name) => browser.evaluate(`(async () => {
  const canvas = document.createElement('canvas');
  canvas.width = canvas.height = 32;
  const blob = await new Promise(resolve => canvas.toBlob(resolve));
  const data = new DataTransfer();
  data.items.add(new File([blob], ${JSON.stringify(name)}, {type:'image/png'}));
  const field = document.getElementById(${JSON.stringify(id)});
  field.files = data.files;
  field.dispatchEvent(new Event('change'));
})()`);
const radio = (b, group, value) => click(b, `#${group} input[value="${value}"]`);
const checkedValue = (b, group) => b.evaluate(`${q('#' + group + ' input:checked')}?.value ?? null`);

// ------------------------------------------------------------ measuring against the mockup
const MOCK_SELS = {
  nav: '.set-nav a', navh: '.set-nav h6', jump: '.set-nav .jump', h2: '.set-main h2', sub: '.set-main>p', scope: '.set-main .scope',
  card: '.set-main .card', cardh: '.set-main .card-h', row: '.set-main .row', rowb: '.set-main .row b', rows: '.set-main .row small',
  sel: '.set-main .sel', seg: '.set-main .seg2', segs: '.set-main .seg2 span', btn: '.set-main .btn', sw: '.set-main .sw',
  meter: '.set-main .meter', meterl: '.set-main .meter-l', gate: '.set-main .meter .gate', esc: '.esc i', toast: '.toast',
};
const MINE_SELS = {
  nav: '.settings-pages button[data-page]:not([hidden])', navh: '.settings-pages h6', jump: '.settings-pages .set-search',
  h2: '[data-settings=media] .set-title', sub: '[data-settings=media] .set-sub', scope: '[data-settings=media] .scope',
  card: '[data-settings=media] .card', cardh: '[data-settings=media] .card-h', row: '[data-settings=media] .row',
  rowb: '[data-settings=media] .row b', rows: '[data-settings=media] .row small', sel: '[data-settings=media] .sel',
  seg: '[data-settings=media] .seg2', segs: '[data-settings=media] .seg2 label span', btn: '[data-settings=media] .btn',
  sw: '[data-settings=media] input.sw', meter: '[data-settings=media] .meter', meterl: '[data-settings=media] .meter-l',
  gate: '[data-settings=media] .meter .gate', esc: '#settings-close .esc-ring', toast: '#settings-toast',
};
const measure = (scope, sels) => `(() => { const o = ${scope}.getBoundingClientRect(); const out = {};
  for (const [k, s] of Object.entries(${JSON.stringify(sels)})) out[k] = [...document.querySelectorAll(s)].filter((e) => e.getClientRects().length).map((e) => {
    const r = e.getBoundingClientRect(), cs = getComputedStyle(e);
    return { x: r.x - o.x, y: r.y - o.y, w: r.width, h: r.height, fs: cs.fontSize, color: cs.color, bg: cs.backgroundColor, text: (e.textContent || '').trim().replace(/\\s+/g, ' ') };
  });
  return out; })()`;


try {
  // 0. The mockup, measured once (nothing visible: --headless=new).
  const M = await launchBrowser({ label: 'settings-mockup', disableGpu: true });
  browsers.push(M);
  await M.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  await M.navigate(pathToFileURL(MOCKUP_FILE).href + '?bare#settings');
  await waitFor(M, 'mockup settings', "!!document.querySelector('.set-main .meter') && document.fonts.status === 'loaded'");
  const mock = await M.evaluate(measure("document.querySelector('.device')", MOCK_SELS));
  const mockGreen = await M.evaluate("getComputedStyle(document.querySelector('.toast .ok')).color");
  await M.close();

  // 1. Owner at 1440x900 with the Windows app's bridge (the nav is then the mockup's full nav).
  const hintsOn = "localStorage.setItem('noise.mockup.appearance.v1', JSON.stringify({ shortcutHints: true }))";
  const J = await open('owner', 'jamie', { init: hintsOn, desktop: { nativeShareAvailable: true, duckingAvailable: true, duckPercent: 20, pttEnabled: true, pttLabel: 'Mouse 4' } });
  await openSettings(J, 'media');
  await waitFor(J, 'desktop state read', `${q('#prefs-duck input:checked')}?.value === '20' && ${q('#mode-ptt-key')}.textContent === 'Mouse 4'`);

  // ---------------------------------------------------------------- shell, geometry
  await step('Settings is a full-screen surface: the modal dialog covers the window', async () => {
    const r = await J.evaluate(`(() => { const d = ${q('#settings-editor')}, b = d.getBoundingClientRect(); return { open: d.open, modal: d.matches(':modal'), x: b.x, y: b.y, w: b.width, h: b.height, vw: innerWidth, vh: innerHeight, bg: getComputedStyle(d).backgroundColor }; })()`);
    return r.open && r.modal && r.x === 0 && r.y === 0 && r.w === r.vw && r.h === r.vh && r.bg === 'rgb(18, 18, 20)' || JSON.stringify(r);
  });
  assert.ok(await J.evaluate("document.querySelector('#prefs-more').hidden && !document.querySelector('#prefs-meter').checkVisibility()"));
  await click(J, '#more-voice');
  // The toast the mockup draws is the echo of a change; make one the way a person would.
  await radio(J, 'prefs-sens', 'manual');
  await radio(J, 'prefs-ns', 'strong');
  await radio(J, 'prefs-ns', 'standard');
  await waitFor(J, 'toast', `/Noise suppression: Standard/.test(${q('#settings-toast-text')}.textContent)`);
  await J.evaluate("Promise.all(document.querySelector('#settings-editor').getAnimations({subtree:true}).filter(a => a.effect.getTiming().iterations !== Infinity).map(a => a.finished.catch(() => {})))");
  const mine = await J.evaluate(measure(q('#settings-editor'), MINE_SELS));
  const near = (a, b, tol = 1) => Math.abs(a - b) <= tol;
  const sameBox = (m, n, tol = 1) => near(m.x, n.x, tol) && near(m.y, n.y, tol) && near(m.w, n.w, tol) && near(m.h, n.h, tol);
  const compare = (key, { count = mock[key].length, skip = [], tol = 1, paint = true } = {}) => {
    const bad = [];
    const a = mock[key].filter((_, i) => !skip.includes(i)).slice(0, count), b = mine[key].slice(0, count);
    if (a.length !== b.length) return key + ': ' + a.length + ' in the mockup, ' + b.length + ' here';
    a.forEach((m, i) => {
      const n = b[i];
      if (!sameBox(m, n, tol)) bad.push(`#${i} ${m.text.slice(0, 20)} mock ${[m.x, m.y, m.w, m.h].map(Math.round)} mine ${[n.x, n.y, n.w, n.h].map(Math.round)}`);
      else if (paint && (m.color !== n.color || m.bg !== n.bg || m.fs !== n.fs)) bad.push(`#${i} ${m.text.slice(0, 20)} paint mock ${m.fs} ${m.color} ${m.bg} mine ${n.fs} ${n.color} ${n.bg}`);
    });
    return bad.length ? key + ': ' + bad.slice(0, 3).join(' | ') : true;
  };
  // W240 groups seven personal entries above a single server heading.
  await step('eleven links retain the mockup row height, width, typography and active colours', async () => {
    assert.equal(mine.nav.length,11);
    assert.equal(mine.navh.length,1);
    const active = mock.nav.find(link => link.text.includes('Voice'));
    const inactive = mock.nav[0];
    for (const [i,link] of mine.nav.entries()) {
      const expected = i === 1 ? active : inactive;
      assert.ok(near(link.x,expected.x) && near(link.w,expected.w) && near(link.h,expected.h));
      assert.deepEqual([link.fs,link.color,link.bg],[expected.fs,expected.color,expected.bg]);
      if (i) assert.ok(link.y >= mine.nav[i-1].y + link.h - 1);
    }
    const head = mine.navh[0];
    assert.ok(near(head.h,mock.navh[2].h) && head.y > mine.nav[6].y && head.y < mine.nav[7].y);
    return true;
  });
  // W122 gives both device action buttons a shared 80 px column and an 8 px gap.
  for (const label of [mock.rowb[0],mock.rows[0]]) label.w = mock.row[0].w - 2 * (label.x - mock.row[0].x) - 20 - 256 - 8 - 80;
  for (const [name, key, opts] of [
    ['search settings: 192x32 at the mockup spot, 13 px, the same colours', 'jump', {}],
    ['page title at 22 px', 'h2', {}],
    ['ESC chip: 36 px ring at right 28, top 28', 'esc', {}],
    ['toast: 227x42 at right 24, bottom 42, the mockup\'s colours', 'toast', {}],
  ]) await step(name, async () => compare(key, opts));
  await step('W240 device columns, control sizes, order and type match the selected layout', async () => {
    assert.equal(mine.card.length,3);
    assert.equal(mine.sub.length,0);
    assert.equal(mine.h2[0].fs,'22px');
    assert.equal(mine.rowb[0].text,'Microphone');
    assert.ok(near(mine.row[0].x,mock.row[0].x) && near(mine.row[0].w,mock.row[0].w));
    assert.ok(await J.evaluate("document.querySelector('#scope-media').classList.contains('sr-only') && document.querySelector('#sd-mic').hidden && document.querySelector('#prefs-input').getAttribute('aria-describedby').split(' ').includes('sd-mic')"));
    assert.ok(mine.card.every((r,i) => near(r.x,mine.card[0].x) && near(r.w,mine.card[0].w) && (!i || r.y > mine.card[i-1].y + mine.card[i-1].h)));
    assert.ok(mine.cardh[0].h >= 44);
    assert.equal(mine.row.length, await J.evaluate("document.querySelectorAll('[data-settings=media] [data-row]:not([hidden])').length"));
    assert.ok(mine.row.length >= 14);
    assert.ok(mine.rowb.every(r=>r.fs==='14px'));
    assert.equal(mine.seg.length,10);
    assert.equal(mine.segs.length,35);
    assert.ok(mine.segs.every(r=>r.fs==='13px'));
    assert.equal(mine.sel.length,2);
    assert.ok(mine.sel.every((r,i)=> near(r.w,256) && near(r.h,34) && near(r.x,mine.sel[0].x,.5)
      && near(mine.btn[i].x-r.x-r.w,8,.5) && near(mine.btn[i].w,80,.5) && near(mine.btn[i].h,28,.5)
      && near(mine.btn[i].y+mine.btn[i].h/2, r.y+r.h/2,.5)),JSON.stringify([mine.sel,mine.btn]));
    assert.ok(near(mine.sw[0].w,36) && near(mine.sw[0].h,20));
    assert.ok(near(mine.meter[0].h,28) && near(mine.meterl[0].h,14));
    return true;
  });
  await step('the sensitivity threshold sits on the same -60..0 dB scale (the mockup draws -40 dB at 34%, here 33.3%; within 6 px)', async () => {
    const m = mock.gate[0], n = mine.gate[0];
    return (near(m.x, n.x, 6) && near(m.w, n.w) && near(m.h, n.h)) || JSON.stringify({ m, n });
  });

  await step('W225 desktop composition has three visible cards, scrolling if needed, and a quiet Keybinds handoff', async () => {
    const r = await J.evaluate(`(() => {
      const pane = document.querySelector('[data-settings=media]'), link = document.querySelector('#mode-keybinds');
      return {cards: [...pane.querySelectorAll('.card')].filter(c => c.checkVisibility()).length,
        overflow: pane.scrollHeight - pane.clientHeight, underline: getComputedStyle(link).textDecorationLine,
        servers: [...document.querySelectorAll('[data-group=server] [data-page]:not([hidden])')].map(e => e.dataset.page)};
    })()`);
    assert.equal(r.cards, 3, JSON.stringify(r));
    assert.equal(r.underline, 'none', JSON.stringify(r));
    assert.ok(!r.servers.includes('overview'));
    return true;
  });
  // ---------------------------------------------------------------- nav, groups, scope, titles
  const owner = await hostApi('jamie', 'account', { op: 'list_members' });
  const members = owner.members || owner;
  await step('W240 page order and server grouping', async () => {
    const r = await J.evaluate(`[...document.querySelectorAll('.settings-pages h6, .settings-pages button[data-page]:not([hidden])')].map((e) => e.tagName === 'H6' ? '#' + e.textContent.trim() : e.textContent.trim().replace(/\\s+/g, ' '))`);
    const want = ['Account', 'Voice & video', 'Notifications', 'Appearance', 'Keybinds', 'Accessibility', 'App & support',
      '#After Hours', 'Overview', 'Channels', 'People' + members.length, 'Emoji & sounds'];
    return JSON.stringify(r.map((x) => x.replace(/ ●$/, ''))) === JSON.stringify(want) || JSON.stringify(r);
  });
  await step('the Server group is headed with the server\'s name and icon; People shows the roster count', async () => {
    const r = await J.evaluate(`({ head: ${q('#settings-server-label')}.textContent.trim(), icon: !!${q('#settings-server-label svg')}, count: ${q('#settings-members-count')}.textContent })`);
    return (r.head === 'After Hours' && r.icon && r.count === String(members.length)) || JSON.stringify(r);
  });
  await step('Overview & health carries the amber dot with "N check(s) failed" exactly when the host reports failed checks', async () => {
    const o = await hostApi('jamie', 'health', { op: 'overview' });
    const failed = (o.checks || []).filter((c) => c.status === 'failed').length;
    await waitFor(J, 'dot settled', `${q('#settings-health-dot')}.hidden === ${failed === 0}`);
    const r = await J.evaluate(`({ hidden: ${q('#settings-health-dot')}.hidden, label: ${q('#settings-health-dot')}.getAttribute('aria-label'), bg: getComputedStyle(${q('#settings-health-dot')}).backgroundColor, w: ${q('#settings-health-dot')}.getBoundingClientRect().width })`);
    if (!failed) return r.hidden || JSON.stringify(r);
    return (!r.hidden && r.label === failed + (failed === 1 ? ' check failed' : ' checks failed') && r.bg === 'rgb(255, 181, 98)' && Math.round(r.w) === 7) || JSON.stringify({ failed, ...r });
  });
  const SCOPES = {
    profile: 'Your account', media: 'This device', notif: 'This device', appearance: 'This device',
    keybinds: 'This device', accessibility: 'This device', desktop: 'This device',
    health: 'Server', server: 'Server', members: 'Server', emojis: 'Server',
  };
  await step('every page preserves scope for assistive technology and omits the repeated subtitle', async () => {
    const bad = [];
    for (const [page, scope] of Object.entries(SCOPES)) {
      await click(J, `button[data-page=${page}]`);
      const r = await J.evaluate(`(() => { const s = ${q('[data-settings=' + page + ']')}; return { hidden: s.hidden, scope: s.querySelector('.scope')?.textContent.trim(), sub: s.querySelector('.set-sub')?.textContent.trim() || '', pressed: ${q('button[data-page=' + page + ']')}.getAttribute('aria-pressed') }; })()`);
      if (r.hidden || r.scope !== scope || r.sub || r.pressed !== 'true') bad.push(page + ' ' + JSON.stringify(r));
    }
    return !bad.length || bad.join(' | ');
  });
  await step('the other pages are hidden while one shows (one page at a time), and Overview still mounts (WP12)', async () => {
    await click(J, '.settings-pages [data-page=health]');
    await waitFor(J, 'health', `${q('.health-view')}?.dataset.health === 'ready'`, 30000);
    const r = await J.evaluate(`({ shown: [...document.querySelectorAll('[data-settings]')].filter((s) => !s.hidden).map((s) => s.dataset.settings), pane: ${q('[data-settings=health]')}.getBoundingClientRect().toJSON() })`);
    return (r.shown.join() === 'health' && Math.round(r.pane.height) === 900) || JSON.stringify(r);
  });
  await step('Keybinds mounts (WP9) and the Voice page\'s link opens it', async () => {
    await click(J, '.settings-pages [data-page=media]');
    await radio(J, 'prefs-transmit', 'ptt');
    await click(J, '#mode-keybinds');
    await waitFor(J, 'keybinds', `!${q('[data-settings=keybinds]')}.hidden && ${q('#keybinds-page')}.children.length > 0`);
    await click(J, '[data-page=media]');
    await radio(J, 'prefs-transmit', 'vad');
    return true;
  });

  // ---------------------------------------------------------------- every existing setting is still reachable
  await step('every setting that existed before is on a page of the nav', async () => {
    const WHERE = {
      profile: ['profile-name', 'profile-bio', 'profile-choose', 'profile-default', 'connection-alias', 'create-account', 'logout'],
      media: ['prefs-input', 'settings-mic-test-btn', 'prefs-transmit', 'prefs-gain', 'prefs-echo', 'audio-output', 'choose-output',
        'restore-output', 'manage-setups', 'allow-previews', 'voice-volume', 'soundboard-volume',
        'share-resolution', 'share-fps', 'share-codec', 'share-bitrate', 'share-audio', 'game-volume'],
      notif: ['prefs-chimes'],
      appearance: ['theme-library'],
      desktop: ['desktop-check-updates', 'desktop-advanced', 'statusline-on', 'diag-copy'],
      keybinds: ['desktop-hotkeys', 'desktop-ptt', 'kb-ptt-global'],
      health: ['server-name-input', 'server-icon-choose'],
      server: ['channel-create-name', 'section-name', 'manage-channel', 'manage-topic', 'channel-kind', 'manage-permissions'],
      members: ['roles-editor', 'role-create-name', 'bans-editor', 'invite-management'],
      emojis: ['emoji-upload-name', 'sb-upload-name'],
    };
    const bad = [];
    for (const [page, ids] of Object.entries(WHERE)) {
      for (const id of ids) {
        const where = await J.evaluate(`document.getElementById(${JSON.stringify(id)})?.closest('[data-settings]')?.dataset.settings ?? null`);
        if (where !== page) bad.push(id + ' on ' + where + ', expected ' + page);
      }
    }
    return !bad.length || bad.join('; ');
  });
  await step('Appearance has density and themes, App & support has the statusline switch', async () => {
    await click(J, '.settings-pages [data-page=appearance]');
    await waitFor(J, 'themes', "document.querySelector('#theme-library input')?.checkVisibility()");
    await click(J, '.settings-pages [data-page=desktop]');
    await click(J, '#desktop-advanced summary');
    const r = await J.evaluate(`({ density: [...document.querySelectorAll('input[name="noise-density"]')].map((i) => i.value), themes: document.querySelectorAll('#theme-library input').length, sw: ${q('#statusline-on')}.getAttribute('role'), vis: ${q('#statusline-on')}.checkVisibility() })`);
    return (r.density.join() === 'compact,default,comfy' && r.themes >= 10 && r.sw === 'switch' && r.vis) || JSON.stringify(r);
  });

  // ---------------------------------------------------------------- search
  await click(J, '.settings-pages [data-page=profile]');
  await step('Ctrl F inside Settings focuses Search settings (message search stays outside)', async () => {
    await J.evaluate("document.querySelector('[data-page=profile]').focus()");
    await press(J, 'f', { modifiers: CTRL, code: 'KeyF' });
    return (await J.evaluate("document.activeElement?.id")) === 'settings-search' || (await J.evaluate("document.activeElement?.id || document.activeElement?.tagName"));
  });
  const typeSearch = async (b, value) => { await b.evaluate(`(() => { const i = ${q('#settings-search')}; i.focus(); i.value = ${JSON.stringify(value)}; i.dispatchEvent(new Event('input', { bubbles: true })); })()`); };
  const resultLabels = (b) => b.evaluate(`[...document.querySelectorAll('#settings-results button')].map((x) => x.querySelector('b').textContent + ' @ ' + x.dataset.goto)`);
  for (const [query, expect] of [
    ['echo', 'Echo cancellation @ media'], ['bitrate', 'Maximum bitrate @ stream'], ['push to talk', 'Push-to-talk @ media'], ['mic', 'Microphone @ media'],
    ['ptt', 'Input mode @ media'], ['theme', 'Themes @ appearance'], ['invite', 'Invites @ invites'], ['agc', 'Automatic gain control @ media'], ['tray', 'Minimize to system tray on close @ desktop'],
  ]) {
    await step(`search "${query}" finds ${expect.split(' @ ')[0]} on ${expect.split(' @ ')[1]}`, async () => {
      await typeSearch(J, query);
      const r = await resultLabels(J);
      return r.includes(expect) || JSON.stringify(r);
    });
  }
  await step('Enter on server name opens the server-wide field for the owner', async () => {
    await typeSearch(J, 'server name'); await press(J, 'Enter');
    await waitFor(J, 'server name focused', "document.activeElement?.id === 'server-name-input'");
    return true;
  });
  await step('search filters the nav (groups give way to results) and announces the count, and says so when nothing matches', async () => {
    await typeSearch(J, 'echo');
    const a = await J.evaluate(`({ groups: ${q('#settings-groups')}.hidden, results: !${q('#settings-results')}.hidden, say: ${q('#settings-search-status')}.textContent, role: ${q('#settings-search-status')}.getAttribute('role') })`);
    await typeSearch(J, 'zzzqq');
    const b = await J.evaluate(`({ say: ${q('#settings-search-status')}.textContent, none: ${q('#settings-results li.none')}?.textContent })`);
    return (a.groups && a.results && a.role === 'status' && /^\d+ settings? match/.test(a.say) && /No settings match/.test(b.say) && /No settings match/.test(b.none)) || JSON.stringify({ a, b });
  });
  await step('a result takes you to the page and focuses the control; the arrow keys walk results; Enter opens the first', async () => {
    await typeSearch(J, 'echo');
    await press(J, 'ArrowDown');
    const firstFocused = await J.evaluate("document.activeElement?.dataset?.goto");
    await press(J, 'Enter');
    await waitFor(J, 'page', `!${q('[data-settings=media]')}.hidden`);
    await waitFor(J, 'focus on echo', "document.activeElement?.id === 'prefs-echo'");
    const r = await J.evaluate(`({ value: ${q('#settings-search')}.value, groups: ${q('#settings-groups')}.hidden, found: !!document.querySelector('[data-found]') })`);
    return (firstFocused === 'media' && r.value === '' && !r.groups && r.found) || JSON.stringify({ firstFocused, r });
  });
  await step('Esc clears a search first (Settings stays), the next Esc closes Settings and focus returns to the opener', async () => {
    await typeSearch(J, 'bitrate');
    await press(J, 'Escape');
    const cleared = await J.evaluate(`({ open: ${q('#settings-editor')}.open, value: ${q('#settings-search')}.value })`);
    await J.evaluate("document.activeElement.blur(); void 0");
    await J.evaluate(`${q('.settings-pages [data-page=media]')}.focus(); void 0`);
    await press(J, 'Escape');
    await waitFor(J, 'closed on Esc', `!${q('#settings-editor')}.open`, 3000);
    const back = await J.evaluate("document.activeElement?.id");
    return (cleared.open && cleared.value === '' && back === 'open-settings') || JSON.stringify({ cleared, back });
  });
  await openSettings(J, 'media');
  await step('the nav is keyboard-operable: arrows move between pages, Enter opens one', async () => {
    await J.evaluate(`${q('.settings-pages [data-page=profile]')}.focus(); void 0`);
    await press(J, 'ArrowDown');
    const second = await J.evaluate("document.activeElement?.dataset?.page");
    await press(J, 'End');
    const last = await J.evaluate("document.activeElement?.dataset?.page");
    await press(J, 'Home');
    await press(J, 'ArrowDown');
    await press(J, 'Enter');
    await waitFor(J, 'media page', `!${q('[data-settings=media]')}.hidden`, 3000);
    return (second === 'media' && last === 'emojis') || JSON.stringify({ second, last });
  });
  await click(J, '.settings-pages [data-page=media]');

  // ---------------------------------------------------------------- voice and audio
  await step('Input mode: Voice activity is the default; Push-to-talk is the other; the choice saves at once with a toast', async () => {
    const was = await checkedValue(J, 'prefs-transmit');
    await radio(J, 'prefs-transmit', 'ptt');
    await waitFor(J, 'toast', `/Input mode: Push-to-talk/.test(${q('#settings-toast-text')}.textContent)`);
    const s = await stored(J);
    await radio(J, 'prefs-transmit', 'vad');
    return (was === 'vad' && s.transmit === 'ptt' && (await stored(J)).transmit === 'vad') || JSON.stringify({ was, s });
  });
  await step('the helper names the push-to-talk key (the app\'s Mouse 4) and links to Keybinds', async () => {
    return (await text(J, '#sd-mode')).replace(/\s+/g, ' ').trim() === 'Set the push-to-talk key (Mouse 4) in Keybinds.' || (await text(J, '#sd-mode'));
  });
  await step('Sensitivity: Auto / Manual; the meter is a slider on -60..0 dB with an accessible value', async () => {
    const r = await J.evaluate(`(() => { const m = ${q('#prefs-meter')}; return { role: m.getAttribute('role'), min: m.getAttribute('aria-valuemin'), max: m.getAttribute('aria-valuemax'), now: m.getAttribute('aria-valuenow'), vt: m.getAttribute('aria-valuetext'), tab: m.tabIndex, name: m.getAttribute('aria-labelledby') || m.getAttribute('aria-label'), sens: [...document.querySelectorAll('#prefs-sens input')].map((i) => i.value).join() }; })()`);
    return (r.role === 'slider' && r.min === '-60' && r.max === '0' && /^-?\d+$/.test(r.now) && /Threshold .*dB/.test(r.vt) && r.tab === 0 && !!r.name && r.sens === 'auto,manual') || JSON.stringify(r);
  });
  await step('arrow keys move the threshold 1 dB, Page keys 5, Home/End to the ends; touching it makes Sensitivity Manual; it is saved', async () => {
    await J.evaluate(`${q('#prefs-meter')}.focus(); void 0`);
    const now = async () => Number(await J.evaluate(`${q('#prefs-meter')}.getAttribute('aria-valuenow')`));
    await press(J, 'Home'); const home = await now();
    await press(J, 'ArrowRight'); await press(J, 'ArrowRight'); await press(J, 'ArrowRight'); const right = await now();
    await press(J, 'ArrowLeft'); const left = await now();
    await press(J, 'PageUp'); const pageUp = await now();
    await press(J, 'End'); const end = await now();
    await press(J, 'Home'); await press(J, 'PageUp');
    for (let i = 0; i < 40; i++) await press(J, 'ArrowRight');
    const forty = await now();
    const s = await stored(J);
    return (home === -60 && right === -57 && left === -58 && pageUp === -53 && end === 0 && forty === -15 && s.sens === 'manual' && s.threshold === -15 && (await checkedValue(J, 'prefs-sens')) === 'manual') || JSON.stringify({ home, right, left, pageUp, end, forty, s });
  });
  await step('dragging the handle sets the threshold on the scale; the labels sit at their positions', async () => {
    const rect = await J.evaluate(`${q('#prefs-meter')}.getBoundingClientRect().toJSON()`);
    const y = rect.y + rect.height / 2;
    const at = (f) => rect.x + rect.width * f;
    await J.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: at(0.5), y, button: 'left', clickCount: 1 });
    await J.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: at(0.25), y, button: 'left' });
    await J.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: at(0.25), y, button: 'left', clickCount: 1 });
    const r = await J.evaluate(`(() => { const m = ${q('#prefs-meter')}, g = m.querySelector('.gate').getBoundingClientRect(), mr = m.getBoundingClientRect(), t = document.querySelector('.ml-thr').getBoundingClientRect();
      return { now: m.getAttribute('aria-valuenow'), gate: (g.x + g.width / 2 - mr.x) / mr.width, thr: (t.x + t.width / 2 - mr.x) / mr.width, text: document.querySelector('.ml-thr').textContent, min: document.querySelector('.ml-min').textContent, max: document.querySelector('.ml-max').textContent }; })()`);
    return (Number(r.now) === -45 && near(r.gate, 0.25, 0.01) && near(r.thr, 0.25, 0.01) && /^−45 dB$/.test(r.text) && r.min === '−60 dB' && r.max === '0 dB') || JSON.stringify(r);
  });
  await step('the live meter shows the microphone while Test mic runs (fake device), with an Input label centred on the scale', async () => {
    await click(J, '#settings-mic-test-btn button');
    await waitFor(J, 'test running', `${q('#settings-mic-test-btn button')}.getAttribute('aria-pressed') === 'true'`, 15000);
    await waitFor(J, 'a level above the floor', `(() => { const y = ${q('.ml-you')}; return !y.hidden && /Input −?\\d+ dB/.test(y.textContent) && parseFloat(getComputedStyle(${q('#prefs-meter')}).getPropertyValue('--level')) > 5; })()`, 30000);
    await waitFor(J, 'live accessible level', `/your level/.test(${q('#prefs-meter')}.getAttribute('aria-valuetext'))`);
    await J.evaluate("document.querySelector('#prefs-meter').focus()");
    for (const key of ['Home','End']) {
      await press(J,key);
      const clear = await J.evaluate(`(() => {
        const boxes = [...document.querySelectorAll('.meter-l span:not([hidden])')].map(e=>e.getBoundingClientRect());
        return boxes.every((a,i)=>boxes.slice(i+1).every(b=>a.right<=b.left || b.right<=a.left || a.bottom<=b.top || b.bottom<=a.top));
      })()`);
      assert.ok(clear,key+' meter labels overlap');
    }
    const r = await J.evaluate(`({ text: ${q('.ml-you')}.textContent, color: getComputedStyle(${q('.ml-you')}).color, lv: getComputedStyle(${q('.meter .lv')}).backgroundImage.slice(0, 30), vt: ${q('#prefs-meter')}.getAttribute('aria-valuetext') })`);
    await click(J, '#settings-mic-test-btn button');
    await waitFor(J, 'test stopped', `${q('.ml-you')}.textContent === 'Input —'`, 5000);
    return (/Input −?\d+ dB/.test(r.text) && /your level/.test(r.vt)) || JSON.stringify(r);
  });
  // Owner feedback round 1: nothing reflows while the meter moves, and the
  // handle shows whole at both ends.
  await step('FB4 the meter never reflows: the captions keep one fixed line, never overlap, while the level moves and the threshold goes end to end; the handle shows whole at -60 and 0 dB', async () => {
    await click(J, '#settings-mic-test-btn button');
    await waitFor(J, 'test running', `${q('#settings-mic-test-btn button')}.getAttribute('aria-pressed') === 'true'`, 15000);
    await waitFor(J, 'input level shown', `${q('.ml-you')}.textContent !== 'Input —'`, 30000);
    await J.evaluate(`${q('#prefs-meter')}.focus(); void 0`);
    const sample = () => J.evaluate(`(() => { const l = ${q('.meter-l')}, row = l.closest('.row'), page = document.querySelector('[data-settings=media]'), lr = l.getBoundingClientRect();
      const spans = [...l.querySelectorAll('span')].filter(s => !s.hidden && getComputedStyle(s).visibility !== 'hidden').map(s => s.getBoundingClientRect());
      const overlap = spans.some((a, i) => spans.slice(i + 1).some(b => a.right > b.left + 0.5 && b.right > a.left + 0.5));
      return { lh: lr.height, row: Math.round(row.getBoundingClientRect().height), page: page.scrollHeight, lines: new Set(spans.map(s => Math.round(s.top))).size, overlap, inside: spans.every(s => s.left >= lr.left - 0.5 && s.right <= lr.right + 0.5), n: spans.length }; })()`);
    // The gate's handle (12 px and its 3 px ring) at its mark, cut by no box.
    const handle = () => J.evaluate(`(() => { const g = ${q('#prefs-meter .gate')}.getBoundingClientRect(), x = g.left + g.width / 2, y = g.top + g.height / 2, box = [x - 9, y - 9, x + 9, y + 9], cut = [];
      for (let a = ${q('#prefs-meter .gate')}.parentElement; a && a !== document.documentElement; a = a.parentElement) { const cs = getComputedStyle(a); if (cs.overflowX === 'visible' && cs.overflowY === 'visible') continue; const r = a.getBoundingClientRect(), l = r.left + a.clientLeft, t = r.top + a.clientTop;
        if (box[0] < l - 0.5 || box[1] < t - 0.5 || box[2] > l + a.clientWidth + 0.5 || box[3] > t + a.clientHeight + 0.5) cut.push(String(a.className || a.id || a.tagName)); }
      return cut; })()`);
    const samples = [], cuts = {};
    for (const k of ['Home', 'PageUp', 'PageUp', 'PageUp', 'PageUp', 'PageUp', 'PageUp', 'PageUp', 'PageUp', 'PageUp', 'PageUp', 'PageUp', 'End']) {
      await press(J, k);
      if (k !== 'PageUp') cuts[k] = await handle();
      for (let i = 0; i < 4; i++) { samples.push(await sample()); await wait(40); }
    }
    await click(J, '#settings-mic-test-btn button');
    await waitFor(J, 'test stopped', `${q('.ml-you')}.textContent === 'Input —'`, 5000);
    const one = (k) => new Set(samples.map((s) => s[k])).size === 1;
    const ok = one('lh') && one('row') && one('page') && samples.every((s) => s.lines === 1 && !s.overlap && s.inside && s.n >= 3) && cuts.Home.length === 0 && cuts.End.length === 0;
    return ok || JSON.stringify({ cuts, bad: samples.filter((s) => s.lines !== 1 || s.overlap || !s.inside || s.n < 3).slice(0, 3), lh: [...new Set(samples.map((s) => s.lh))], row: [...new Set(samples.map((s) => s.row))], page: [...new Set(samples.map((s) => s.page))] });
  });
  await step('FB4 Auto adapts on the web: with the fake microphone running the Auto threshold leaves -60 dB and the label shows it', async () => {
    await radio(J, 'prefs-sens', 'auto');
    await click(J, '#settings-mic-test-btn button');
    await waitFor(J, 'running', `${q('#settings-mic-test-btn button')}.getAttribute('aria-pressed') === 'true'`, 15000);
    let seen = null;
    await until('an adapted threshold', async () => {
      seen = await J.evaluate(`({ now: Number(${q('#prefs-meter')}.getAttribute('aria-valuenow')), label: ${q('.ml-thr')}.textContent })`);
      return seen.now > -60 && seen.now <= -25 && seen.label === (seen.now < 0 ? '−' : '') + Math.abs(seen.now) + ' dB';
    }, 8000).catch(() => {});
    await click(J, '#settings-mic-test-btn button');
    await waitFor(J, 'test stopped', `${q('.ml-you')}.textContent === 'Input —'`, 5000);
    return (seen && seen.now > -60 && seen.now <= -25 && /^−?\d+ dB$/.test(seen.label)) || JSON.stringify(seen);
  });
  await step('Auto sensitivity follows the room (threshold between -60 and -25 dB, shown in the label) and Manual keeps the value set', async () => {
    await radio(J, 'prefs-sens', 'auto');
    await click(J, '#settings-mic-test-btn button');
    await waitFor(J, 'running', `${q('#settings-mic-test-btn button')}.getAttribute('aria-pressed') === 'true'`, 15000);
    await wait(700);
    const auto = Number(await J.evaluate(`${q('#prefs-meter')}.getAttribute('aria-valuenow')`));
    await click(J, '#settings-mic-test-btn button');
    await radio(J, 'prefs-sens', 'manual');
    return (auto >= -60 && auto <= -25 && (await stored(J)).sens === 'manual') || String(auto);
  });
  await step('Noise suppression: Off / Standard / Strong, saved with a toast "<setting>: <value>"', async () => {
    const labels = await J.evaluate(`[...document.querySelectorAll('#prefs-ns label')].map((l) => l.textContent.trim()).join()`);
    await radio(J, 'prefs-ns', 'strong');
    await waitFor(J, 'toast', `${q('#settings-toast-text')}.textContent === 'Noise suppression: Strong'`);
    const s = await stored(J);
    await radio(J, 'prefs-ns', 'standard');
    return (labels === 'Off,Standard,Strong' && s.ns === 'strong' && (await stored(J)).ns === 'standard') || JSON.stringify({ labels, s });
  });
  await step('the toast has a green check badge and fades by itself', async () => {
    const r = await J.evaluate(`(() => { const t = ${q('#settings-toast')}, ok = t.querySelector('.ok'); return { badge: getComputedStyle(ok).backgroundColor, color: getComputedStyle(ok).color, live: t.getAttribute('aria-live') }; })()`);
    await waitFor(J, 'toast gone', `${q('#settings-toast')}.hidden`, 8000);
    return (r.color === mockGreen && r.live === 'polite') || JSON.stringify(r);
  });
  await step('Echo cancellation and Automatic gain control are switches (AGC on by default), saved on change', async () => {
    const before = await J.evaluate(`({ echo: [${q('#prefs-echo')}.getAttribute('role'), ${q('#prefs-echo')}.checked], agc: [${q('#prefs-agc')}.getAttribute('role'), ${q('#prefs-agc')}.checked] })`);
    await click(J, '#prefs-echo');
    await waitFor(J, 'echo saved', `${q('#settings-status')}.textContent === 'Echo cancellation: On'`);
    await J.evaluate("if (document.querySelector('#prefs-more').hidden) document.querySelector('#more-voice').click()");
    await click(J, '#prefs-agc');
    await waitFor(J, 'agc saved', `${q('#settings-status')}.textContent === 'Automatic gain control: Off'`);
    const s = await stored(J);
    await click(J, '#prefs-echo'); await click(J, '#prefs-agc');
    await waitFor(J, 'agc back', `${q('#prefs-agc')}.checked && !${q('#prefs-echo')}.checked`);
    return (before.echo.join() === 'switch,false' && before.agc.join() === 'switch,true' && s.echo === true && s.agc === false) || JSON.stringify({ before, s });
  });
  await step('Voice quality: Data saver / High / Studio with the helper that names the Opus rate; the rates are 24, 64 and 128 kbps', async () => {
    const help0 = await text(J, '#sd-q');
    await radio(J, 'prefs-quality', 'studio');
    await waitFor(J, 'studio', `/Studio: Opus 128 kbps/.test(${q('#sd-q')}.textContent)`);
    const s = await stored(J);
    await radio(J, 'prefs-quality', 'saver');
    await waitFor(J, 'saver', `/Data saver: Opus 24 kbps/.test(${q('#sd-q')}.textContent)`);
    await radio(J, 'prefs-quality', 'high');
    const rates = await J.evaluate("import('/client/room-media.mjs').then((m) => [m.voiceBitrate('saver'), m.voiceBitrate('high'), m.voiceBitrate('studio')].join())");
    return (help0 === 'High: Opus 64 kbps.' && s.quality === 'studio' && rates === '24000,64000,128000') || JSON.stringify({ help0, s, rates });
  });
  await step('Output shows the device and format, and the test names that device', async () => {
    const device = await text(J, '#audio-output option:checked');
    const help = await text(J, '#sd-out');
    await click(J, '#play-test-sound');
    await waitFor(J, 'test sound toast', `/Test sound played on|blocked|Couldn’t play/.test(${q('#settings-toast-text')}.textContent || '')`, 10000);
    const t = await text(J, '#settings-toast-text');
    return (device && /^\d+(\.\d+)? kHz (stereo|mono)$/.test(help) && t === 'Test sound played on ' + device) || JSON.stringify({ device, help, t });
  });
  await step('B3 an unavailable selected sink reports a failure without playing through default', async () => {
    await J.evaluate(`const sink = document.querySelector('#audio-output');
      sink.add(new Option('Probe headphones','probe-id')); sink.value = 'probe-id';
      window.__sink = HTMLMediaElement.prototype.setSinkId;
      HTMLMediaElement.prototype.setSinkId = async () => {};
      sink.dispatchEvent(new Event('change'));`);
    try {
      await waitFor(J, 'selected sink', "(JSON.parse(localStorage.getItem('noise.web.media.v1')).outputId === 'probe-id')");
      await J.evaluate("HTMLMediaElement.prototype.setSinkId = async () => { throw Error('unavailable'); };");
      await click(J, '#play-test-sound');
      await waitFor(J, 'test finished', "!document.querySelector('#play-test-sound').disabled");
      assert.match(await text(J, '#settings-toast-text'), /couldn’t play/i);
      await J.evaluate("HTMLMediaElement.prototype.setSinkId = async () => { throw new DOMException('Gone','NotFoundError'); }");
      await click(J, '#play-test-sound');
      await waitFor(J, 'device recovery', "document.querySelector('#sd-out').textContent.includes('choose another speaker')");
    } finally {
      await J.evaluate("HTMLMediaElement.prototype.setSinkId = window.__sink; const s=document.querySelector('#audio-output'); s.value=''; s.dispatchEvent(new Event('change'))");
    }
    return true;
  });
  await step('Mic processing stays together and Advanced counts only its own settings', async () => {
    const r = await J.evaluate(`({ head: ${q('#advanced-count')}.textContent, rows: [...${q('#advanced-count')}.closest('.card').querySelectorAll('.row b')].map((b) => b.textContent).join() })`);
    const count = await J.evaluate("document.querySelectorAll('#prefs-more [data-row]:not([hidden]), #prefs-more [data-setting]:not([hidden])').length");
    const cleanup = await J.evaluate("[...document.querySelectorAll('#prefs-microphone .row')].map(row => row.dataset.row)");
    return (cleanup.join() === 'mic,out,mode,ns' && count >= 9 && r.head === count + ' settings' &&
      r.rows.startsWith('Sensitivity,Echo cancellation,Automatic gain control,Voice quality,')) || JSON.stringify({cleanup, count, ...r});
  });
  await step('Lower stream audio while people talk (rc.8): in Advanced, Off by default, A little / A lot saved with the voice settings', async () => {
    const before = await J.evaluate(`({ card: ${q('#prefs-stream-duck')}.closest('.card').id, checked: ${q('#prefs-stream-duck input:checked')}?.value, enabled: [...document.querySelectorAll('#prefs-stream-duck input')].every((i) => !i.disabled) })`);
    if (before.card !== 'prefs-advanced' || before.checked !== '0' || !before.enabled) return JSON.stringify(before);
    await J.evaluate("if (document.querySelector('#prefs-more').hidden) document.querySelector('#more-voice').click()");
    try {
      await radio(J, 'prefs-stream-duck', '40');
      const saved = await J.evaluate("Object.entries(localStorage).some(([k, v]) => { try { return JSON.parse(v)?.streamDuck === 40; } catch { return false; } })");
      await radio(J, 'prefs-stream-duck', '0');
      return saved || 'streamDuck 40 not saved';
    } finally {
      await J.evaluate("const b = document.querySelector('#more-voice'); if (b.getAttribute('aria-expanded') === 'true') b.click()");
    }
  });
  await step('Lower other apps: with the Windows app it is Off / 20 % / 50 %, saved through the bridge; a refusal puts the old value back and says so', async () => {
    await J.evaluate("if (document.querySelector('#prefs-more').hidden) document.querySelector('#more-voice').click()");
    await waitFor(J, 'ducking bridge ready for a change', `${q('#prefs-duck input[value="50"]:enabled')} && ${q('#prefs-duck input:checked')}?.value === '20'`);
    const calls0 = await J.evaluate('window.__desktopCalls.length');
    await J.evaluate(`const label = document.getElementById('settings-toast-text');
      window.observedDuck50 = false;
      const observer = new MutationObserver(records => {
        if (records.some(r => [...r.addedNodes].some(n => n.textContent === 'Lower other apps: 50 %'))) {
          window.observedDuck50 = true; observer.disconnect();
        }
      });
      observer.observe(label, {childList:true});
      document.querySelector('#prefs-duck input[value="50"]').click();`);
    await waitFor(J, 'duck 50 toast and committed selection', `window.observedDuck50 && ${q('#prefs-duck input:checked')}?.value === '50' && ${q('#prefs-duck input:enabled')}`);
    const call = await J.evaluate(`window.__desktopCalls.filter((c) => c[0] === 'setPrefs').pop()`);
    await J.evaluate('window.__rejectNextPrefs = true; void 0');
    await radio(J, 'prefs-duck', '0');
    await waitFor(J, 'refusal', `${q('#settings-toast')}.dataset.tone === 'err' && /could not change/.test(${q('#settings-toast-text')}.textContent)`);
    await waitFor(J, 'selection restored', `${q('#prefs-duck input:checked')}.value === '50'`);
    await radio(J, 'prefs-duck', '20');
    return (call[1].duckPercent === 50 && calls0 >= 1) || JSON.stringify({ call });
  });
  await step('the bridge fixture passes its conformance test (Desktop contract v2)', async () => {
    const problems = await J.evaluate(desktopConformanceSource);
    return !problems.length || problems.join('; ');
  });
  await step('W122 and W127 Test actions are named and a missing mic stays off', async () => {
    const r = await J.evaluate(`(() => {
      const mic = document.querySelector('#settings-mic-test-btn button'), output = document.querySelector('#play-test-sound');
      return [document.querySelector('#sd-mic').innerText, mic.textContent, mic.ariaLabel, output.textContent, output.ariaLabel, !!document.querySelector('#auto-fallback')];
    })()`);
    assert.deepEqual(r, ['If it disconnects, your mic stays off until you turn it on.', 'Test', 'Test microphone', 'Test', 'Test speaker', false]);
    return true;
  });

  // ---------------------------------------------------------------- device settings elsewhere toast too
  await step('volumes, chimes, share defaults and appearance choices save at once and echo in a toast', async () => {
    const done = [];
    const tryToast = async (name, action, want) => {
      await action();
      await waitFor(J, name, `${q('#settings-toast-text')}.textContent === ${JSON.stringify(want)}`, 5000).catch(() => { done.push(name + ' -> ' + JSON.stringify(null)); });
    };
    await click(J, '.settings-pages [data-page=media]');
    await J.evaluate(`(() => { const r = ${q('#voice-volume')}; r.value = 60; r.dispatchEvent(new Event('input', { bubbles: true })); r.dispatchEvent(new Event('change', { bubbles: true })); })()`);
    await waitFor(J, 'voice volume toast', `${q('#settings-toast-text')}.textContent === 'Voice volume: 60%'`).catch(() => done.push('voice volume'));
    await J.evaluate(`(() => { const r = ${q('#voice-volume')}; r.value = 100; r.dispatchEvent(new Event('input', { bubbles: true })); r.dispatchEvent(new Event('change', { bubbles: true })); })()`);
    const label = await text(J, '#voice-volume-label');
    if (await J.evaluate("document.querySelector('#prefs-more').hidden")) await click(J, '#more-voice');
    await radio(J, 'share-fps', '30');
    await waitFor(J, 'fps toast', `${q('#settings-toast-text')}.textContent === 'Frame rate: 30 fps'`).catch(() => done.push('fps'));
    await radio(J, 'share-fps', '60');
    await click(J, '.settings-pages [data-page=appearance]');
    await click(J, 'input[name="noise-density"][value="comfy"]');
    await waitFor(J, 'density toast', `/^Message density: /.test(${q('#settings-toast-text')}.textContent)`).catch(() => done.push('density'));
    await click(J, 'input[name="noise-density"][value="default"]');
    await click(J, '.settings-pages [data-page=desktop]');
    const next = await J.evaluate("document.querySelector('#statusline-on').checked ? 'Off' : 'On'");
    await click(J, '#statusline-on');
    await waitFor(J, 'statusline toast', `${q('#settings-status')}.textContent === 'Connection stats: ${next}'`).catch(() => done.push('statusline'));
    const changed = await J.evaluate("document.body.dataset.statusline");
    await click(J, '#statusline-on');
    return (!done.length && label === 'Voice volume · 100%' && changed === next.toLowerCase()) || JSON.stringify({ done, label, changed });
  });

  // ---------------------------------------------------------------- notifications
  await click(J, '.settings-pages [data-page=notif]');
  await step('Notifications: the desktop opt-in is a switch (off until chosen), chimes sit here, channel levels point to the bell', async () => {
    const r = await J.evaluate(`({ sw: ${q('#notif-desktop')}.getAttribute('role'), on: ${q('#notif-desktop')}.checked, chimes: !!${q('#prefs-chimes')}.closest('[data-settings=notif]'), key: localStorage.getItem('noise.notify.desktop.v1') })`);
    return (r.sw === 'switch' && !r.on && r.chimes && r.key !== 'on') || JSON.stringify(r);
  });

  // ---------------------------------------------------------------- diagnostics
  await click(J, '.settings-pages [data-page=desktop]');
  await step('Diagnostics lists the browser\'s capabilities and copies them as text', async () => {
    await waitFor(J, 'facts', `${q('#diag-list')}.children.length >= 10`);
    const r = await J.evaluate(`({ n: document.querySelectorAll('#diag-list dt').length, hasCount: !!document.querySelector('#diag-count'), keys: [...document.querySelectorAll('#diag-list dt')].map((d) => d.textContent).join('|') })`);
    await click(J, '#diag-copy');
    await waitFor(J, 'copied', 'window.__copied.length > 0');
    const copied = await J.evaluate('window.__copied.pop()');
    return (r.n >= 15 && !r.hasCount && /IndexedDB API/.test(r.keys) && /Microphone permission/.test(r.keys) && /Secure context/.test(copied) && /Video codecs/.test(copied)) || JSON.stringify({ r, copied: copied.slice(0, 80) });
  });

  // ---------------------------------------------------------------- members
  await step('Members lists everyone with rank and roles, and its count matches the host', async () => {
    await click(J, '.settings-pages [data-page=members]');
    await waitFor(J, 'members', `${q('#members-list')}.children.length === ${members.length}`);
    const r = await J.evaluate(`({ ranks: [...document.querySelectorAll('#members-list .rank')].map((x) => x.textContent), count: ${q('#members-count')}.textContent })`);
    return (r.ranks.filter((x) => x === 'Owner').length === 1 && r.ranks.includes('Moderator') && r.count === members.length + ' members') || JSON.stringify(r);
  });

  // ---------------------------------------------------------------- server saves: saving, saved, failed
  await click(J, '[data-page=health]');
  const nameInput = (b, v) => b.evaluate(`(() => { const i = ${q('#server-name-input')}; i.value = ${JSON.stringify(v)}; i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
  const saveServer = async (b) => { await waitFor(b, 'save enabled', `!${q('#server-profile-save')}.disabled`); await click(b, '#server-profile-save'); };
  await step('a server save shows saving, then saved, next to its field; the title bar and nav take the new name', async () => {
    await J.evaluate(`window.__states = []; new MutationObserver(() => window.__states.push(${q('#server-profile-status')}.dataset.state + ':' + ${q('#server-profile-status')}.textContent)).observe(${q('#server-profile-status')}, { attributes: true, childList: true, subtree: true }); void 0`);
    await nameInput(J, 'After Hours Club');
    await saveServer(J);
    await waitFor(J, 'saved', `${q('#server-profile-status')}.dataset.state === 'ok'`);
    await waitFor(J, 'nav name', `${q('#settings-server-name')}.textContent === 'After Hours Club'`);
    const states = await J.evaluate('window.__states');
    return (states.some((s) => /^saving:Saving/.test(s)) && states.some((s) => /^ok:Saved/.test(s))) || JSON.stringify(states);
  });
  const stubRequest = (b, op, reply) => b.evaluate(`(() => { window.__realFetch ||= window.fetch; window.fetch = async (url, init) => {
    if (String(url).includes('/api/v1/request') && /${op}/.test(String(init?.body))) { ${reply} }
    return window.__realFetch(url, init); }; })()`);
  const unstub = (b) => b.evaluate('window.fetch = window.__realFetch || window.fetch; void 0');
  await step('a refused server save (permission refused; rc.4: a permission, not the owner, opens it): the reason beside the field, the text kept, the field red, Copy text and Ask an owner (no Retry)', async () => {
    await stubRequest(J, 'set_server_profile', "return new Response(JSON.stringify({ ok: false, error: 'forbidden' }), { status: 200, headers: { 'content-type': 'application/json' } });");
    await nameInput(J, 'After Hours Weekend');
    await saveServer(J);
    await waitFor(J, 'refused', `${q('#server-profile-status')}.dataset.state === 'error'`);
    await J.evaluate("Promise.all(document.querySelector('#server-name-input').getAnimations().map(a => a.finished))");
    const r = await J.evaluate(`({ say: ${q('#server-profile-status')}.textContent, value: ${q('#server-name-input')}.value, invalid: ${q('#server-name-input')}.getAttribute('aria-invalid'), border: getComputedStyle(${q('#server-name-input')}).borderTopColor, color: getComputedStyle(${q('#server-profile-status')}).color,
      buttons: [...document.querySelectorAll('#server-profile-form .sst-actions button')].map((b) => b.textContent), toast: ${q('#settings-toast')}.hidden || ${q('#settings-toast')}.dataset.tone, described: ${q('#server-name-input')}.getAttribute('aria-describedby') })`);
    return (r.say === 'Not saved: you can’t change this. Your text is kept.' && r.value === 'After Hours Weekend' && r.invalid === 'true' && /0\.5|\/ ?0?\.5/.test(r.border) && r.color === 'rgb(242, 95, 92)' && r.buttons.join() === 'Copy text,Ask an owner' && /server-profile-status/.test(r.described)) || JSON.stringify(r);
  });
  await step('B11 the permission card groups its heading, draft, reason and actions without the icon picker', async () => {
    const result = await J.evaluate(`(() => {
      const box = document.querySelector('#server-name-group');
      if (!box) return null;
      const rect = el => el.getBoundingClientRect();
      return { title: box.querySelector('h4')?.innerText, width: rect(box).width,
        actionGap: rect(box.querySelector('.sst-actions')).top - rect(box.querySelector('.sst')).bottom,
        draft: box.querySelector('input').value, icon: !!box.querySelector('#server-icon-choose') };
    })()`);
    assert.ok(result);
    assert.equal(result.title, 'Server setting didn’t save');
    assert.equal(result.width, 346);
    assert.ok(result.actionGap >= 6 && result.actionGap <= 10);
    assert.equal(result.draft, 'After Hours Weekend');
    assert.equal(result.icon, false);
    return true;
  });
  await step('Copy text copies what was typed; Ask an owner copies a request that names the setting and the owners', async () => {
    const [copyBtn, askBtn] = ['Copy text', 'Ask an owner'];
    await J.evaluate(`[...document.querySelectorAll('#server-profile-form .sst-actions button')].find((b) => b.textContent === ${JSON.stringify(copyBtn)}).click()`);
    await waitFor(J, 'copied', 'window.__copied.length >= 1');
    await J.evaluate(`[...document.querySelectorAll('#server-profile-form .sst-actions button')].find((b) => b.textContent === ${JSON.stringify(askBtn)}).click()`);
    await waitFor(J, 'request copied', 'window.__copied.length >= 2');
    const copied = await J.evaluate('window.__copied.splice(0)');
    return (copied[0] === 'After Hours Weekend' && /server name/i.test(copied[1]) && /After Hours Weekend/.test(copied[1])) || JSON.stringify(copied);
  });
  await step('a network failure offers Retry (not Copy), keeps the text, and Retry saves it', async () => {
    await unstub(J);
    await stubRequest(J, 'set_server_profile', "throw new TypeError('Failed to fetch');");
    await nameInput(J, 'After Hours Weekend');
    await saveServer(J);
    await waitFor(J, 'failed', `${q('#server-profile-status')}.dataset.state === 'error' && ${q('#server-profile-form .sst-actions button')}`);
    const r = await J.evaluate(`({ say: ${q('#server-profile-status')}.textContent, buttons: [...document.querySelectorAll('#server-profile-form .sst-actions button')].map((b) => b.textContent), value: ${q('#server-name-input')}.value })`);
    await unstub(J);
    await J.evaluate(`[...document.querySelectorAll('#server-profile-form .sst-actions button')].find((b) => b.textContent === 'Retry').click()`);
    await waitFor(J, 'retried and saved', `${q('#server-profile-status')}.dataset.state === 'ok'`);
    const name = (await hostApi('jamie', 'account', { op: 'whoami' }));
    const after = await J.evaluate(`({ buttons: ${q('#server-profile-form .sst-actions')}.children.length, nav: ${q('#settings-server-name')}.textContent })`);
    return (r.say === 'Not saved: can’t reach the server. Your text is kept.' && r.buttons.join() === 'Retry' && r.value === 'After Hours Weekend' && after.buttons === 0 && after.nav === 'After Hours Weekend' && !!name) || JSON.stringify({ r, after });
  });
  await nameInput(J, 'After Hours');
  await saveServer(J);
  await waitFor(J, 'name restored', `${q('#settings-server-name')}.textContent === 'After Hours'`);
  await step('other forms keep their save state beside the field too (profile: refused, then Retry)', async () => {
    await click(J, '.settings-pages [data-page=profile]');
    await stubRequest(J, 'set_profile', "throw new TypeError('Failed to fetch');");
    await J.evaluate(`(() => { const i = ${q('#profile-name')}; i.value = 'Jamie P'; i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
    await J.evaluate(`${q('#profile-form')}.requestSubmit()`);
    await waitFor(J, 'failed', `${q('#profile-form-sst .sst.err')}`);
    const r = await J.evaluate(`({ say: ${q('#profile-form-sst .sst')}.textContent, buttons: [...document.querySelectorAll('#profile-form-sst button')].map((b) => b.textContent), value: ${q('#profile-name')}.value, invalid: ${q('#profile-name')}.getAttribute('aria-invalid') })`);
    await unstub(J);
    await J.evaluate(`${q('#profile-form-sst button')}.click()`);
    await waitFor(J, 'saved', `${q('#profile-form-sst .sst.ok')}`);
    await J.evaluate(`(() => { const i = ${q('#profile-name')}; i.value = 'Jamie'; i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
    await J.evaluate(`${q('#profile-form')}.requestSubmit()`);
    await waitFor(J, 'restored', `${q('#user-name')}.textContent === 'Jamie'`);
    return (/^Not saved: can’t reach the server\./.test(r.say) && r.buttons.join() === 'Retry' && r.value === 'Jamie P' && r.invalid === 'true') || JSON.stringify(r);
  });

  await step('FB5 Profile: a picked picture previews at full size; saving sends the 256 px image with the 32 × 32 RGBA, the host takes both and the full image shows', async () => {
    const before = await hostApi('jamie', 'account', { op: 'get_member_avatar', member_id: (await hostApi('jamie', 'account', { op: 'whoami' })).member_id }).catch(() => null);
    await J.evaluate(`(() => { window.__profileSent = []; const real = window.fetch; window.__fetchBeforeProfile = real;
      window.fetch = async (url, init) => { const body = String(init?.body ?? ''); const reply = await real(url, init);
        if (/set_profile/.test(body)) window.__profileSent.push([body.includes('"avatar_image"'), body.includes('"avatar_rgba"'), (await reply.clone().text()).slice(0, 120)]);
        return reply; }; })()`);
    // The full image (not the 32 × 32 canvas) is drawn, and it is the blue one.
    const blue = "(i => { if (!i || !i.complete || i.naturalWidth !== 256) return false; const c = document.createElement('canvas'); c.width = c.height = 4; const x = c.getContext('2d'); x.drawImage(i, 0, 0, 4, 4); const [r, g, b] = x.getImageData(2, 2, 1, 1).data; return Math.abs(r - 34) < 8 && Math.abs(g - 68) < 8 && Math.abs(b - 204) < 8; })(document.querySelector('#my-avatar img.avatar-image'))";
    let failure = '';
    try {
      // The step before ends on a save; its reply re-renders the form, so start once it has settled.
      await waitFor(J, 'previous save settled', `${q('#profile-form')}.getAttribute('aria-busy') !== 'true' && ${q('#profile-form button[type=submit]')}.disabled && ${q('#profile-name')}.value === 'Jamie'`, 10000);
      await new Promise((r) => setTimeout(r, 300));
      await J.evaluate(`(async () => {
        const c = document.createElement('canvas'); c.width = 480; c.height = 360; const x = c.getContext('2d'); x.fillStyle = '#2244cc'; x.fillRect(0, 0, 480, 360);
        const blob = await new Promise(r => c.toBlob(r, 'image/png'));
        const data = new DataTransfer(); data.items.add(new File([blob], 'blue.png', { type: 'image/png' }));
        const field = document.getElementById('profile-image'); field.files = data.files; field.dispatchEvent(new Event('change'));
      })()`);
      await waitFor(J, 'full-size preview', `(i => !!i && i.complete && i.naturalWidth === 256)(${q('#profile-preview img.avatar-image')})`, 10000);
      await waitFor(J, 'save enabled', `!${q('#profile-form button[type=submit]')}.disabled`, 5000);
      await J.evaluate(`${q('#profile-form')}.requestSubmit()`);
      await waitFor(J, 'my avatar', blue, 20000);
    } catch (e) { failure = e.message; }
    const r = await J.evaluate(`({ sent: window.__profileSent, sst: ${q('#profile-form-sst')}?.textContent, my: ${q('#my-avatar')}.innerHTML.slice(0, 120), preview: ${q('#profile-preview')}.innerHTML.slice(0, 120) })`);
    await J.evaluate('window.fetch = window.__fetchBeforeProfile; void 0');
    // Put the avatar Jamie had back (or none) for the checks after this one.
    await hostApi('jamie', 'account', { op: 'set_profile', avatar_rgba: before?.rgba || '' });
    const sent = r.sent;
    return (!failure && sent.length === 1 && sent[0][0] && sent[0][1] && /"ok":true/.test(sent[0][2]) && /"avatar_image":true/.test(sent[0][2])) || JSON.stringify({ failure, ...r });
  });
  await step('B5 a busy channel move keeps its selection and retries the same change inline', async () => {
    await click(J, '[data-page=server]');
    const desired = await J.evaluate(`(() => { const s = document.querySelector('#manage-section');
      return [...s.options].find(o => o.value !== s.value)?.value; })()`);
    assert.notEqual(desired, undefined);
    await stubRequest(J, 'set_channel_section', "return Response.json({ok:false,error:'server_busy'});");
    try {
      await J.evaluate(`const section = document.querySelector('#manage-section'); section.value = ${JSON.stringify(desired)}; section.dispatchEvent(new Event('change'))`);
      await waitFor(J, 'move retry', "document.querySelector('#move-form .sst-actions button')?.textContent === 'Retry'", 3000);
      assert.equal(await val(J, '#manage-section'), desired);
      assert.match(await text(J, '#move-form .sst.err'), /busy/);
    } finally { await unstub(J); }
    await click(J, '#move-form .sst-actions button');
    await waitFor(J, 'move saved', "document.querySelector('#move-form .sst.ok')", 5000);
    assert.equal(await val(J, '#manage-section'), desired);
    return true;
  });
  await step('B5 channel-icon and emoji writes retain the upload on failure and recover beside the field', async () => {
    const busy = "return Response.json({ok:false,error:'server_busy'});";
    await click(J, '[data-page=server]');
    try {
      await stubRequest(J, 'set_channel_icon', busy);
      await pickImage(J, 'manage-image','probe.png');
      await waitFor(J,'icon retry',"document.querySelector('#icon-form .sst-actions button')?.textContent === 'Retry'",3000);
      assert.equal(await J.evaluate("document.querySelector('#manage-image').files[0]?.name"), 'probe.png');
      await unstub(J);
      await click(J, '#icon-form .sst-actions button');
      await waitFor(J,'saved icon',"document.querySelector('#icon-form .sst.ok')");
      await click(J, '[data-page=emojis]');
      await stubRequest(J, 'create_emoji', busy);
      await pickImage(J, 'emoji-upload-file','round2.png');
      await J.evaluate("document.querySelector('#emoji-upload-name').value='round_two'; document.querySelector('#emoji-upload-form').requestSubmit()");
      await waitFor(J,'emoji retry',"document.querySelector('#emoji-upload-form .sst-actions button')?.textContent === 'Retry'",3000);
      assert.equal(await val(J,'#emoji-upload-name'), 'round_two');
      await unstub(J);
      await click(J,'#emoji-upload-form .sst-actions button');
      await waitFor(J,'saved emoji',"document.querySelector('#emoji-upload-form .sst.ok')");
      await stubRequest(J, 'delete_emoji', busy);
      await J.evaluate("[...document.querySelectorAll('#emoji-manager-list .manager-item')].find(e=>e.textContent.includes(':round_two:')).querySelector('button').click()");
      await waitFor(J,'delete retry',"document.querySelector('#emoji-manager-list .sst-actions button')?.textContent === 'Retry'",3000);
      await unstub(J);
      await click(J, '[data-page=media]');
      await stubRequest(J, 'list_emojis', busy);
      await click(J, '[data-page=emojis]');
      await waitFor(J, 'transient emoji list failure', "document.querySelector('#emoji-manager-list').textContent.includes('Couldn’t refresh custom emoji')");
      await unstub(J);
      await click(J, '[data-page=media]');
      await click(J, '[data-page=emojis]');
      await waitFor(J, 'emoji list recovered', "!document.querySelector('#emoji-manager-list').textContent.includes('Couldn’t refresh custom emoji') && !!document.querySelector('#emoji-manager-list [data-name=round_two]')");
      assert.equal(await J.evaluate("document.querySelector('#emoji-manager-list [data-name=round_two] .sst-actions button')?.textContent"), 'Retry');
      await click(J,'#emoji-manager-list .sst-actions button');
      await waitFor(J,'deletion receipt',"document.querySelector('#emoji-delete-status .sst.ok')");
      assert.ok(!(await text(J,'#emoji-manager-list')).includes(':round_two:'));
    } finally { await unstub(J); }
    return true;
  });
  await step('Retry reconciles a committed channel whose reply was lost', async () => {
    await click(J, '[data-page=server]');
    await J.evaluate('window.channelCreates = 0');
    await stubRequest(J, 'create_channel', "window.channelCreates++; await window.__realFetch(url,init); throw new TypeError('Failed to fetch')");
    try {
      await J.evaluate("document.querySelector('#channel-create-name').value='lost-channel-reply'; document.querySelector('#channel-form').requestSubmit()");
      await waitFor(J, 'unconfirmed channel', "document.querySelector('#channel-form .sst-actions button')?.textContent === 'Retry'");
      assert.match(await text(J, '#channel-form .sst'), /No confirmation from the server/);
      await click(J, '#channel-form .sst-actions button');
      await waitFor(J, 'channel reconciled', "!!document.querySelector('#channel-form .sst.ok')");
      assert.equal(await J.evaluate('channelCreates'), 1);
      const rooms = (await hostApi('jamie','account',{op:'list_channels'})).channels;
      return rooms.filter(c => c.name === 'lost-channel-reply').length === 1;
    } finally { await unstub(J); }
  });
  await step('Retry during an unconfirmed channel create sends a single host write', async () => {
    await click(J, '[data-page=server]');
    await J.evaluate("window.pendingCreatesSeen = 0");
    await stubRequest(J,'create_channel',`if (++window.pendingCreatesSeen === 1) {
      window.delayedCreate = new Promise(resolve=>window.releaseCreate=resolve).then(()=>window.__realFetch(url,init));
      throw new TypeError('Failed to fetch');
    }`);
    try {
      await J.evaluate("document.querySelector('#channel-create-name').value='delayed-channel-reply'; document.querySelector('#channel-form').requestSubmit()");
      await waitFor(J,'ambiguous write', "document.querySelector('#channel-form .sst-actions button')?.textContent === 'Retry'");
      await click(J,'#channel-form .sst-actions button');
      await waitFor(J,'first retry settled', "!document.querySelector('#channel-form').hasAttribute('aria-busy')");
      await J.evaluate("window.releaseCreate(); window.delayedCreate.then(response=>response.json())");
      const rooms = (await hostApi('jamie','account',{op:'list_channels'})).channels.filter(c=>c.name==='delayed-channel-reply');
      assert.deepEqual({writes:await J.evaluate('pendingCreatesSeen'),rows:rooms.length}, {writes:1,rows:1});
      await click(J,'#channel-form .sst-actions button');
      await waitFor(J,'later retry reconciled', "!!document.querySelector('#channel-form .sst.ok')");
      assert.equal(await J.evaluate('pendingCreatesSeen'),1);
    } finally { await J.evaluate('window.releaseCreate?.()'); await unstub(J); }
    return true;
  });
  await step('A create that never reached the host is sent again once the host can no longer commit it', async () => {
    await click(J, '[data-page=server]');
    await J.evaluate('window.droppedCreates = 0; window.sentCreates = 0');
    await stubRequest(J, 'create_channel', "if (++window.droppedCreates === 1) throw new TypeError('Failed to fetch'); window.sentCreates++;");
    try {
      await J.evaluate("document.querySelector('#channel-create-name').value='dropped-channel-create'; document.querySelector('#channel-form').requestSubmit()");
      await waitFor(J, 'unconfirmed create', "document.querySelector('#channel-form .sst-actions button')?.textContent === 'Retry'");
      // Inside the settle window a Retry only reads: the write could still be queued.
      await click(J, '#channel-form .sst-actions button');
      await waitFor(J, 'early retry settled', "!document.querySelector('#channel-form').hasAttribute('aria-busy') && document.querySelector('#channel-form .sst-actions button')?.textContent === 'Retry'");
      assert.equal(await J.evaluate('sentCreates'), 0);
      // Past the window (host body read + writer queue), the missing row proves the write never landed.
      await J.evaluate('window.__realNow ||= Date.now; Date.now = () => window.__realNow() + 20000; void 0');
      await click(J, '#channel-form .sst-actions button');
      await waitFor(J, 'create sent again and saved', "!!document.querySelector('#channel-form .sst.ok')");
      assert.equal(await J.evaluate('sentCreates'), 1);
      const rooms = (await hostApi('jamie','account',{op:'list_channels'})).channels;
      return rooms.filter(c => c.name === 'dropped-channel-create').length === 1;
    } finally { await J.evaluate('if (window.__realNow) Date.now = window.__realNow; void 0'); await unstub(J); }
  });
  await step('B6 a created role whose list refresh fails is created once; the editor says so and Try again shows it', async () => {
    await click(J, '[data-page=members]');
    if (!await J.evaluate("document.querySelector('#people-access').open")) await click(J, '#people-access summary');
    await waitFor(J, 'roles ready', "document.querySelectorAll('#role-rail .role-row').length > 1");
    await J.evaluate('window.roleReads = 0; window.roleCreates = 0');
    await stubRequest(J, '(list_roles|create_role)', "if (/create_role/.test(String(init.body))) window.roleCreates++; else return Response.json({ok:false,error:'forbidden'});");
    try {
      await J.evaluate("document.querySelector('#role-create-name').value = 'Settings probe'; document.querySelector('#role-create-form').requestSubmit()");
      await waitFor(J, 'list failure shown', "/Couldn.t load the roles/.test(document.querySelector('#roles-editor').textContent)", 5000);
      assert.equal((await hostApi('jamie','account',{op:'list_roles'})).roles.filter(r => r.name === 'Settings probe').length, 1);
      assert.equal(await J.evaluate('window.roleCreates'), 1);
    } finally { await unstub(J); }
    await click(J, '[data-ctl="roles:retry"]');
    await waitFor(J, 'the role listed', "[...document.querySelectorAll('#role-rail .role-name')].some((x) => x.textContent === 'Settings probe')");
    return true;
  });

  await step('B7 every available index entry opens its visible enabled target, including picker, GPU and channel notifications', async () => {
    const P = await open('index', 'jamie', { init: `
      navigator.mediaDevices.selectAudioOutput ||= async () => ({ deviceId: 'picked', label: 'Picked' });
      // Restore needs a named output and Saved setups needs a disconnected one.
      navigator.mediaDevices.enumerateDevices = async () => [
        {kind:'audiooutput', deviceId:'studio', label:'Studio headset', groupId:'studio'}
      ];
      HTMLMediaElement.prototype.setSinkId = async () => {};
      localStorage.setItem('noise.web.media.v1', JSON.stringify({outputId:'studio'}));
      localStorage.setItem('noise.web.headsets.v1', JSON.stringify({rows:[
        {id:'travel', label:'Travel headset', enabled:true, inputId:'', ns:'standard', echo:true, agc:true}
      ]}));
      const state = window.__noiseDesktop.getState;
      // HDR shares have a switch (and an index entry) only where the app can send HDR.
      window.__noiseDesktop.getState = async () => ({ ...await state(), gameOverlay: 'off', launchOnStartup:false, streaming: { hdr: true } });
      window.__noiseDesktop.reportGameOverlay = () => {};
      window.__noiseDesktop.nativeWatchCodecs = async () => ['h264'];
    `, desktop: { nativeShareAvailable:true } });
    const roomButton = '#voice-room-' + h.channels.lounge + ' .voice-channel';
    await waitFor(P, 'room list ready', q(roomButton) + '?.checkVisibility() && !' + q(roomButton) + '.disabled');
    await click(P, roomButton);
    await waitFor(P, 'room exposes its preview setting', "!document.querySelector('#preview-pref').hidden");
    await openSettings(P, 'media');
    await click(P, '[data-page=desktop]');
    await waitFor(P, 'native preferences loaded', q('#desktop-hotkeys') + '.checked');
    await click(P, '#desktop-advanced summary');
    await click(P, '#share-native-gpu');
    const gpu = await P.evaluate(`({ on:${q('#share-native-gpu')}.checked, role:${q('#share-native-gpu')}.getAttribute('role') })`);
    assert.equal(gpu.role, 'switch');
    assert.equal(await text(P, '#settings-status'), 'Native GPU capture: ' + (gpu.on ? 'On' : 'Off'));
    await click(P, '[data-page=keybinds]');
    await click(P, '#desktop-hotkeys');
    await waitFor(P, 'global keys released', q('#desktop-hotkeys') + '.disabled === false && !' + q('#desktop-hotkeys') + '.checked');
    await click(P, '[data-page=appearance]');
    await click(P, '#appearance-advanced summary');
    await click(P, '#settings-create-theme');
    await P.evaluate("document.querySelector('#theme-name').value='Focus test'; document.querySelector('#theme-form').requestSubmit()");
    for (const [file, reset] of [['profile-image', 'profile-default'], ['server-icon-file', 'server-icon-remove'], ['channel-image', 'channel-image-default']]) {
      await pickImage(P, file, 'focus.png');
      await waitFor(P, 'prepared ' + reset, '!' + q('#' + reset) + '.disabled');
    }
    const guest = await open('index-guest', 'mara');
    await openSettings(guest, 'profile');
    await click(P, '[data-page=members]');
    if (!await P.evaluate("document.querySelector('#people-access').open")) await click(P, '#people-access summary');
    await waitFor(P, 'roles loaded', "document.querySelectorAll('#role-rail .role-row').length > 1");
    const entries = await P.evaluate("import('/client/settings-search.mjs').then(m=>m.SEARCH_ENTRIES)");
    const problems = [];
    for (const target of ['channel-notifications', 'choose-output', 'share-native-gpu', 'prefs-gain', 'prefs-meter', 'roles-editor', 'bans-editor', 'manage-permissions', 'server-name-input']) {
      if (!entries.some(entry => entry.target === target)) problems.push('Missing index entry: ' + target);
    }
    for (const entry of entries) {
      const browser = entry.target === 'create-account' ? guest : P;
      await typeSearch(browser, entry.label);
      const selector = '#settings-results button[data-goto="' + entry.page + '"][data-target="' + entry.target + '"]';
      if (entry.page === 'install' || ['mac-get-link', 'mac-check-updates', 'mac-mute-settings', 'windows-get-link', 'match-output', 'desktop-permissions',
        'mac-mute-scope', 'mac-deafen-scope', 'mac-ptt-scope', 'notif-phone', 'app-update-review'].includes(entry.target)) {
        assert.equal(await browser.evaluate('!!' + q(selector)), false, entry.label + ' is absent for this bridge and device state');
        continue;
      }
      if (!await browser.evaluate('!!' + q(selector))) {
        problems.push('Missing result: ' + entry.label);
        continue;
      }
      await click(browser, selector);
      // Health is mounted by the host reply. Copy waits for the device list.
      if (entry.page === 'health' || entry.target === 'diag-copy') {
        await waitFor(browser, entry.label + ' ready', `document.getElementById(${JSON.stringify(entry.target)})?.contains(document.activeElement)`);
      }
      const match = await browser.evaluate(`new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(() => {
        const a = document.activeElement, target = document.getElementById(${JSON.stringify(entry.target)});
        resolve(!!target && (target === a || target.contains(a)) && a.checkVisibility() &&
          !a.matches(':disabled,[aria-disabled=true]') && a.matches('input,button,select,textarea,summary,[tabindex]'));
      })))`);
      if (!match) problems.push(entry.label + ' → ' + await browser.evaluate('document.activeElement.id || document.activeElement.tagName'));
    }
    await guest.close();
    assert.deepEqual(problems, []);
    await P.close();
    return true;
  });
  // ---------------------------------------------------------------- accessibility
  await step('every control on the device pages has an accessible name, and its scope label is in its description', async () => {
    const bad = [];
    for (const page of ['media', 'notif', 'appearance']) {
      await click(J, `.settings-pages [data-page=${page}]`);
      const r = await J.evaluate(`(() => { const out = []; const scope = ${JSON.stringify('scope-' + page)};
        const nameOf = (e) => { const lb = e.getAttribute('aria-labelledby'); if (lb) return lb.split(' ').map((i) => document.getElementById(i)?.textContent.trim()).join(' ').trim(); if (e.getAttribute('aria-label')) return e.getAttribute('aria-label'); if (e.labels?.length) return [...e.labels].map((l) => l.textContent.trim()).join(' ').trim(); return (e.textContent || '').trim(); };
        for (const e of document.querySelectorAll('[data-settings=${page}] :is(input, select, button, [role=slider], [role=radiogroup])')) {
          if (!e.getClientRects().length || e.type === 'file' || e.closest('.theme-card')) continue;
          const name = nameOf(e);
          const inSeg = e.closest('.seg2') && e.type === 'radio';
          const described = (e.getAttribute('aria-describedby') || '') + ' ' + (e.closest('[role=radiogroup]')?.getAttribute('aria-describedby') || '');
          if (!name) out.push((e.id || e.tagName) + ': no name');
          else if (e.matches('input[type=checkbox][role=switch], select, [role=slider], [role=radiogroup]') && !described.includes(scope)) out.push((e.id || e.tagName) + ': scope ' + scope + ' missing');
        }
        return out; })()`);
      bad.push(...r);
    }
    return !bad.length || bad.slice(0, 6).join('; ');
  });
  await step('the dialog is labelled, the close control and the ESC chip are one button, and Esc closes with focus back on the opener', async () => {
    await click(J, '.settings-pages [data-page=media]');
    const r = await J.evaluate(`({ labelled: ${q('#settings-editor')}.getAttribute('aria-labelledby'), name: ${q('#settings-close')}.getAttribute('aria-label'), keys: ${q('#settings-close')}.getAttribute('aria-keyshortcuts') })`);
    await J.evaluate("document.activeElement.blur(); void 0");
    await J.evaluate(`${q('#prefs-quality input:checked')}.focus(); void 0`);
    await press(J, 'Escape');
    await waitFor(J, 'closed', `!${q('#settings-editor')}.open`, 3000);
    const back = await J.evaluate('document.activeElement?.id');
    return (r.labelled === 'settings-heading' && r.name === 'Close settings' && r.keys === 'Escape' && back === 'open-settings') || JSON.stringify({ r, back });
  });
  await step('an arrival while Settings is open is not marked read (and closing it does not either)', async () => {
    // The surface rule (decision 4) is carried by the modal dialog: overlayOpen() counts it.
    await openSettings(J, 'media');
    const r = await J.evaluate("[...document.querySelectorAll('dialog[open]')].map((d) => d.id).join()");
    await closeSettings(J);
    return r === 'settings-editor' || r;
  });

  // ---------------------------------------------------------------- voice gate (the engine behind the meter)
  await step('the voice gate: opens at once on speech, closes after a 300 ms hangover, honours -60 dB as open, and is open in Push to talk', async () => {
    const r = await J.evaluate(`(async () => {
      const { RoomMedia } = await import('/client/room-media.mjs');
      const run = async (prefs, mode, script) => {
        const log = [];
        const rm = Object.create(RoomMedia.prototype);
        rm.preferences = prefs; rm.desktopPttEnabled = false;
        let amp = script[0][1];
        const call = { mode, levelNode: { fftSize: 256, getFloatTimeDomainData: (a) => a.fill(amp) }, transmit: { state: 'running', currentTime: 0 },
          gateNode: { gain: { setTargetAtTime: (v) => log.push(['gate', v, performance.now()]) } }, expandNode: { gain: { setTargetAtTime: (v) => log.push(['exp', v, performance.now()]) } } };
        rm.call = call; rm.startGate(call);
        const t0 = performance.now(); const marks = [];
        for (const [at, a, label] of script) { await new Promise((r) => setTimeout(r, Math.max(0, at - (performance.now() - t0)))); amp = a; marks.push([label, performance.now() - t0]); }
        clearInterval(call.gateTimer); call.gateTimer = 0; rm.call = null;
        return { log, marks, call, t0 };
      };
      const lastGate = (log, t) => { const e = log.filter((x) => x[0] === 'gate' && x[2] <= t).pop(); return e ? e[1] : null; };
      // Manual -40 dB: speech (-20 dB), then silence (-80 dB), then speech again.
      const a = await run({ sens: 'manual', threshold: -40, ns: 'standard' }, 'vad', [[0, 0.1, 'speech'], [200, 0.0001, 'silence'], [900, 0.1, 'speech2'], [1100, 0.1, 'end']]);
      const silenceAt = a.t0 + a.marks[1][1], speech2At = a.t0 + a.marks[2][1];
      const closedAt = a.log.find((x) => x[0] === 'gate' && x[1] === 0)?.[2];
      const reopened = a.log.find((x) => x[0] === 'gate' && x[1] === 1 && x[2] > speech2At - 5)?.[2];
      // Threshold -60: silence keeps it open. Push to talk: never gated here.
      const b = await run({ sens: 'manual', threshold: -60, ns: 'standard' }, 'vad', [[0, 0.1, 's'], [100, 0.00001, 'q'], [800, 0.00001, 'end']]);
      const c = await run({ sens: 'manual', threshold: -40, ns: 'standard' }, 'ptt', [[0, 0.00001, 'q'], [700, 0.00001, 'end']]);
      return { firstOpen: lastGate(a.log, a.t0 + 100), hang: closedAt ? closedAt - silenceAt : null, reopen: reopened ? reopened - speech2At : null, neverClosedAt60: !b.log.some((x) => x[0] === 'gate' && x[1] === 0), pttOpen: !c.log.some((x) => x[0] === 'gate' && x[1] === 0) };
    })()`);
    return (r.firstOpen === 1 && r.hang >= 280 && r.hang <= 520 && r.reopen !== null && r.reopen <= 80 && r.neverClosedAt60 && r.pttOpen) || JSON.stringify(r);
  });
  await step('Auto follows the noise floor (floor + 12 dB inside -60..-25 dB before any speech; FB4 has speech) and Strong expands the quiet signal after 200 ms; Standard does not', async () => {
    const r = await J.evaluate(`(async () => {
      const { RoomMedia, NoiseFloor } = await import('/client/room-media.mjs');
      const f = new NoiseFloor(); f.push(-70, 20); const low = f.threshold(); f.push(-65, 20); const crept = f.floor; const clampHi = (() => { const g = new NoiseFloor(); for (let i=0; i<2000; i++) g.push(g.floor + 3, 20); return g.threshold(); })(); const clampLo = (() => { const g = new NoiseFloor(); g.push(-100, 20); return g.threshold(); })();
      const run = async (ns) => {
        const log = [];
        const rm = Object.create(RoomMedia.prototype);
        rm.preferences = { sens: 'auto', ns }; rm.desktopPttEnabled = false;
        const call = { mode: 'vad', levelNode: { fftSize: 256, getFloatTimeDomainData: (a) => a.fill(0.0003) }, transmit: { state: 'running', currentTime: 0 },
          gateNode: { gain: { setTargetAtTime() {} } }, expandNode: { gain: { setTargetAtTime: (v) => log.push(v) } } };
        rm.call = call; rm.startGate(call);
        await new Promise((r) => setTimeout(r, 600));
        clearInterval(call.gateTimer); call.gateTimer = 0; rm.call = null;
        return { last: log[log.length - 1], thr: call.thresholdDb };
      };
      const strong = await run('strong'), standard = await run('standard');
      return { low, crept, clampHi, clampLo, strong, standard };
    })()`);
    return (r.low === -58 && Math.abs(r.crept - (-70 + 0.03)) < 0.01 && r.clampHi === -25 && r.clampLo === -60 && r.strong.last === 0.12 && r.standard.last === 1 && r.strong.thr >= -60 && r.strong.thr <= -25) || JSON.stringify(r);
  });

  await step('B1 Auto passes a sustained -32 dB voice from the first gate sample', async () => {
    const result = await J.evaluate(`(async () => {
      const {RoomMedia} = await import('/client/room-media.mjs');
      const engine = Object.create(RoomMedia.prototype), gains = [];
      let reads = 0;
      const call = engine.call = { mode: 'vad', transmit: {state:'running',currentTime:0},
        levelNode:{fftSize:256,getFloatTimeDomainData: a => { reads++; a.fill(10 ** (-32 / 20)); }},
        gateNode:{gain:{setTargetAtTime:v=>gains.push(v)}}, expandNode:{gain:{setTargetAtTime(){}}} };
      engine.startGate(call);
      try { await new Promise(resolve => setTimeout(resolve, 750)); }
      finally { clearInterval(call.gateTimer); }
      return {allOpen:gains.every(v => v === 1), samples:reads, scheduled:gains.length, threshold:call.thresholdDb};
    })()`);
    // A gain is scheduled when it changes (A12), not on every 20 ms tick.
    assert.ok(result.samples > 10 && result.allOpen && result.scheduled === 1 && result.threshold < -32, JSON.stringify(result));
    return true;
  });

  await step('A12 the voice gate is ticked from the audio thread (about 47 a second, a timer only until it is up), and stops with the call', async () => {
    const r = await J.evaluate(`(async () => {
      const { RoomMedia } = await import('/client/room-media.mjs');
      const rm = Object.create(RoomMedia.prototype);
      rm.preferences = { sens: 'manual', threshold: -40, ns: 'standard' }; rm.desktopPttEnabled = false;
      const ctx = new AudioContext({ sampleRate: 48000 });
      await ctx.resume();
      let reads = 0;
      const call = { mode: 'vad', levelNode: { fftSize: 256, getFloatTimeDomainData: (a) => { reads++; a.fill(0.1); } }, transmit: ctx, gainNode: ctx.createGain(),
        gateNode: { gain: { setTargetAtTime() {} } }, expandNode: { gain: { setTargetAtTime() {} } } };
      rm.call = call; rm.startGate(call);
      await new Promise((r) => setTimeout(r, 1200));
      const viaClock = !!call.gateClock && call.gateTimer === 0, before = reads;
      await new Promise((r) => setTimeout(r, 1000));
      const perSecond = reads - before;
      rm.call = null;
      await new Promise((r) => setTimeout(r, 200));
      const stopped = call.gateClock === null, settled = reads;
      await new Promise((r) => setTimeout(r, 300));
      const quiet = reads === settled;
      await ctx.close();
      return { state: ctx.state, viaClock, perSecond, stopped, quiet };
    })()`);
    return (r.viaClock && r.perSecond >= 30 && r.perSecond <= 60 && r.stopped && r.quiet) || JSON.stringify(r);
  });
  await step('A11 the call chimes and the pre-join speaker test play on the chosen output device', async () => {
    const r = await J.evaluate(`(async () => {
      const { playChime } = await import('/client/extras.mjs');
      const sinks = [], Real = globalThis.AudioContext;
      const node = () => ({ type: '', frequency: { setValueAtTime() {} }, gain: { setValueAtTime() {}, exponentialRampToValueAtTime() {} }, connect: (n) => n, start() {}, stop() {} });
      globalThis.AudioContext = class { constructor() { this.state = 'running'; this.currentTime = 0; this.destination = {}; } setSinkId(id) { sinks.push(id); return Promise.resolve(); } resume() { return Promise.resolve(); } createOscillator() { return node(); } createGain() { return node(); } };
      try {
        playChime('join', true, '');
        playChime('join', true, 'headset');
        playChime('mute', true, 'headset');
        playChime('leave', true, 'speakers');
      } finally { globalThis.AudioContext = Real; }
      return sinks;
    })()`);
    return (JSON.stringify(r) === JSON.stringify(['headset', 'speakers'])) || JSON.stringify(r);
  });

  await step('P8-S the lead of two streams goes beside the other or above it, whichever makes it larger', async () => {
    const r = await J.evaluate(`(async () => {
      const { fitLead } = await import('/client/room-media.mjs');
      return [fitLead(1100, 600), fitLead(1440, 500), fitLead(600, 800), fitLead(700, 700), fitLead(0, 0)];
    })()`);
    return (JSON.stringify(r) === JSON.stringify(['side', 'side', 'stack', 'stack', 'side'])) || JSON.stringify(r);
  });

  // Owner feedback round 1: Auto sits between the noise floor and speech,
  // learns a noise that stays above the gate, and the call's gate uses it.
  await step('FB4 Auto between floor and speech: suppressed silence with speech at -38 dB gives -55 dB; a -45 dB fan under -28 dB speech is learnt (floor about -45 dB, threshold between)', async () => {
    const r = await J.evaluate(`(async () => {
      const { NoiseFloor } = await import('/client/room-media.mjs');
      const a = new NoiseFloor(); for (let t = 0; t < 4000; t += 20) a.push(t % 500 < 200 ? -38 : -100, 20);
      const f = new NoiseFloor(); for (let t = 0; t < 8000; t += 20) f.push(t % 1000 < 300 ? -28 : -45, 20);
      return { quiet: a.threshold(), fan: f.threshold(), fanFloor: f.floor };
    })()`);
    return (r.quiet >= -57 && r.quiet <= -53 && r.fanFloor >= -46 && r.fanFloor <= -44 && r.fan > -42 && r.fan < -28) || JSON.stringify(r);
  });
  await step('FB4 the browser call\'s voice gate uses Auto: a -45 dB fan is gated once learnt, -28 dB speech still opens it', async () => {
    const r = await J.evaluate(`(async () => {
      const { RoomMedia } = await import('/client/room-media.mjs');
      const engine = Object.create(RoomMedia.prototype), log = [], t0 = performance.now();
      engine.preferences = { sens: 'auto', ns: 'standard' }; engine.desktopPttEnabled = false;
      const level = () => ((performance.now() - t0) % 1000 < 300 ? 10 ** (-28 / 20) : 10 ** (-45 / 20));
      const call = engine.call = { mode: 'vad', transmit: { state: 'running', currentTime: 0 },
        levelNode: { fftSize: 256, getFloatTimeDomainData: a => a.fill(level()) },
        gateNode: { gain: { setTargetAtTime: v => log.push([performance.now() - t0, v]) } }, expandNode: { gain: { setTargetAtTime() {} } } };
      engine.startGate(call);
      try { await new Promise(resolve => setTimeout(resolve, 7000)); } finally { clearInterval(call.gateTimer); engine.call = null; }
      const at = (ms) => { const e = log.filter(([t]) => t <= ms).pop(); return e ? e[1] : null; };
      // The last second: speech 6000–6300 ms, fan after it (300 ms hangover).
      return { threshold: call.thresholdDb, speech: at(6150), fan: at(6900), earlyFan: at(900) };
    })()`);
    return (r.threshold > -42 && r.threshold < -28 && r.speech === 1 && r.fan === 0) || JSON.stringify(r);
  });
  await step('Strong noise suppression runs the FastEnhancer AudioWorklet under CSP: noise drops >= 15 dB while speech-band energy stays, and Standard/Off keep WebRTC NS rules', async () => {
    const r = await J.evaluate(`(async () => {
      const { RoomMedia } = await import('/client/room-media.mjs');
      const { createVoiceNsNode } = await import('/client/voice-ns.mjs');
      const rm = Object.create(RoomMedia.prototype);
      const modes = {
        off: rm.processing({ ns: 'off', agc: true }),
        standard: rm.processing({ ns: 'standard', agc: true }),
        strong: rm.processing({ ns: 'strong', agc: true }),
      };
      const sr = 48000, len = sr * 2.5;
      const ctx = new OfflineAudioContext(1, len, sr);
      const buf = ctx.createBuffer(1, len, sr);
      const noisy = buf.getChannelData(0);
      const speech = new Float32Array(len);
      let seed = 0x4E015E >>> 0;
      const rand = () => { seed = (seed + 0x6D2B79F5) >>> 0; let t = Math.imul(seed ^ (seed >>> 15), 1 | seed); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
      const formant = (inp, f, bw) => { const r = Math.exp(-Math.PI * bw / sr), a1 = -2 * r * Math.cos(2 * Math.PI * f / sr), a2 = r * r, g = 1 - r, o = new Float32Array(inp.length); let y1 = 0, y2 = 0; for (let i = 0; i < inp.length; i++) { const y = g * inp[i] - a1 * y1 - a2 * y2; y2 = y1; y1 = y; o[i] = y; } return o; };
      const glottal = new Float32Array(len);
      let ph = 0;
      for (let i = 0; i < len; i++) {
        const t = i / sr;
        if (t >= 0.9 && t < 1.9) {
          const f0 = 150 + 20 * Math.sin(2 * Math.PI * 1.4 * t);
          ph += f0 / sr; if (ph >= 1) ph -= 1;
          const env = Math.pow(Math.max(0, Math.sin(Math.PI * ((t - 0.9) / 0.3))), 0.6);
          glottal[i] = ((ph < 0.15 ? ph / 0.15 : 1 - (ph - 0.15) / 0.85) * 2 - 1) * env;
        }
      }
      const f1 = formant(glottal, 550, 90), f2 = formant(glottal, 1450, 120), f3 = formant(glottal, 2550, 160);
      for (let i = 0; i < len; i++) {
        speech[i] = (f1[i] * 0.55 + f2[i] * 0.35 + f3[i] * 0.2) * 0.65;
        noisy[i] = speech[i] + ((rand() + rand() + rand()) / 3 - 0.5) * 0.14;
      }
      const ns = await createVoiceNsNode(ctx, { enabled: true });
      const src = ctx.createBufferSource();
      src.buffer = buf;
      src.connect(ns.node);
      ns.node.connect(ctx.destination);
      src.start();
      const rendered = (await ctx.startRendering()).getChannelData(0);
      ns.destroy();
      const rms = (a, s0, s1) => { let sum = 0; const i0 = Math.floor(s0 * sr), i1 = Math.floor(s1 * sr); for (let i = i0; i < i1; i++) sum += a[i] * a[i]; return Math.sqrt(sum / Math.max(1, i1 - i0)); };
      const lag = 896 / sr;
      const noiseDropDb = 20 * Math.log10(rms(noisy, 0.25, 0.8) / Math.max(rms(rendered, 0.25 + lag, 0.8 + lag), 1e-12));
      const speechDeltaDb = 20 * Math.log10(Math.max(rms(rendered, 0.95 + lag, 1.85 + lag), 1e-12) / rms(speech, 0.95, 1.85));
      return { modes, hop: ns.hop, noiseDropDb: +noiseDropDb.toFixed(1), speechDeltaDb: +speechDeltaDb.toFixed(1) };
    })()`);
    return (r.modes.off.noiseSuppression === false && r.modes.off.neural === false
      && r.modes.standard.noiseSuppression === true && r.modes.standard.neural === false
      && r.modes.strong.noiseSuppression === false && r.modes.strong.neural === true
      && r.hop === 512 && r.noiseDropDb >= 15 && r.speechDeltaDb >= -4 && r.speechDeltaDb <= 3) || JSON.stringify(r);
  });
  // Owner feedback round 1: full-size avatars (host contract: set_profile's
  // avatar_image, get_member_avatar's image), with the 32 × 32 path kept.
  await step('FB5 a picked avatar becomes a 256 × 256 WebP (≤ 88 KiB so the request fits 128 KiB; centred square) plus the 32 × 32 RGBA; a host without avatar_image, or refusing the size, gets the RGBA alone', async () => {
    const r = await J.evaluate(`(async () => {
      const { encodeAvatar, saveProfile } = await import('/client/settings.mjs');
      const c = document.createElement('canvas'); c.width = 600; c.height = 400; const x = c.getContext('2d');
      x.fillStyle = '#ff0000'; x.fillRect(0, 0, 200, 400); x.fillStyle = '#0000ff'; x.fillRect(200, 0, 200, 400); x.fillStyle = '#00ff00'; x.fillRect(400, 0, 200, 400);
      const blob = await new Promise(res => c.toBlob(res, 'image/png'));
      const pic = await encodeAvatar(new File([blob], 'wide.png', { type: 'image/png' }));
      const bytes = Uint8Array.from(atob(pic.image.data_b64), ch => ch.charCodeAt(0));
      const bmp = await createImageBitmap(new Blob([bytes], { type: pic.image.content_type }));
      const cv = new OffscreenCanvas(bmp.width, bmp.height), cx = cv.getContext('2d'); cx.drawImage(bmp, 0, 0);
      const centre = [...cx.getImageData(128, 128, 1, 1).data], edge = [...cx.getImageData(2, 128, 1, 1).data];
      URL.revokeObjectURL(pic.url);
      const old = [], fresh = [];
      await saveProfile(async (f) => { old.push(Object.keys(f).sort().join()); if (f.avatar_image) throw Error('invalid_request'); return {}; }, { display_name: 'J' }, pic);
      await saveProfile(async (f) => { fresh.push(Object.keys(f).sort().join()); return {}; }, {}, pic);
      let busy = null; try { await saveProfile(async () => { throw Error('server_busy'); }, {}, pic); } catch (e) { busy = e.message; }
      const big = []; await saveProfile(async (f) => { big.push(!!f.avatar_image); if (f.avatar_image) throw Error('HTTP 413'); return {}; }, {}, pic);
      const cleared = []; await saveProfile(async (f) => { cleared.push(JSON.stringify(f)); return {}; }, {}, '');
      return { type: pic.image.content_type, w: bmp.width, h: bmp.height, size: bytes.length, rgba: atob(pic.rgba).length, centre, edge, old, fresh, busy, big, cleared };
    })()`);
    const near = (a, b) => a.every((v, i) => Math.abs(v - b[i]) <= 24);
    return (r.type === 'image/webp' && r.w === 256 && r.h === 256 && r.size <= 88 * 1024 && r.rgba === 4096 && r.big.join() === 'true,false' && near(r.centre, [0, 0, 255, 255]) && near(r.edge, [255, 0, 0, 255]) &&
      r.old.join('|') === 'avatar_image,avatar_rgba,display_name|avatar_rgba,display_name' && r.fresh.join('|') === 'avatar_image,avatar_rgba' && r.busy === 'server_busy' && r.cleared[0] === '{"avatar_rgba":""}') || JSON.stringify(r);
  });
  await step('FB5 avatars render the host\'s full-size image (once per hash, at the device\'s pixel ratio), release it when the hash changes, and fall back to the 32 × 32 picture or the portrait', async () => {
    const r = await J.evaluate(`(async () => {
      const { Settings } = await import('/client/settings.mjs');
      const square = async (color, size) => { const c = new OffscreenCanvas(size, size), g = c.getContext('2d'); g.fillStyle = color; g.fillRect(0, 0, size, size); const u = new Uint8Array(await (await c.convertToBlob({ type: 'image/png' })).arrayBuffer()); let s = ''; for (const v of u) s += String.fromCharCode(v); return btoa(s); };
      const rgba = btoa(String.fromCharCode(...new Uint8Array(4096).fill(200)));
      const replies = { h1: { hash: 'h1', rgba, image: { content_type: 'image/png', data_b64: await square('#ff8800', 256) } }, h2: { hash: 'h2', rgba, image: { content_type: 'image/png', data_b64: await square('#0088ff', 256) } }, old: { hash: 'old', rgba } };
      const calls = [];
      const s = Object.create(Settings.prototype);
      s.pictures = new Map(); s.life = new AbortController();
      s.store = { host: async (area, cmd) => { calls.push(cmd.op + ':' + cmd.member_id); if (cmd.member_id === 9) throw Error('request_failed'); return cmd.member_id === 8 ? replies.old : replies[s.want]; } };
      const shelf = document.createElement('div'); document.body.append(shelf);
      const make = (row) => { const a = s.badge('member', row); a.style.cssText = 'width:74px;height:74px;display:block'; shelf.append(a); return a; };
      const settle = async (pred) => { for (let i = 0; i < 100 && !pred(); i++) await new Promise(r => setTimeout(r, 30)); return pred(); };
      const loaded = (a) => () => { const i = a.querySelector('img.avatar-image'); return !!i && i.complete && i.naturalWidth > 0; };
      s.want = 'h1';
      const a1 = make({ member_id: 7, avatar_hash: 'h1' }), a2 = make({ member_id: 7, avatar_hash: 'h1' });
      await settle(loaded(a1)); await settle(loaded(a2));
      const img = a1.querySelector('img.avatar-image'), first = img.src, natural = img.naturalWidth, shown = img.getBoundingClientRect().width;
      const callsH1 = calls.length;
      s.want = 'h2';
      const a3 = make({ member_id: 7, avatar_hash: 'h2' }); await settle(loaded(a3));
      const firstGone = await fetch(first).then(() => false, () => true);
      const a4 = make({ member_id: 8, avatar_hash: 'old' }); await settle(() => !!a4.querySelector('canvas'));
      const a5 = make({ member_id: 9, avatar_hash: 'x' }); await new Promise(r => setTimeout(r, 200));
      const second = a3.querySelector('img.avatar-image').src;
      s.life.abort();
      await new Promise(r => setTimeout(r, 50));
      const secondGone = await fetch(second).then(() => false, () => true);
      shelf.remove();
      return { img1: loaded(a1)(), img2: loaded(a2)(), callsH1, natural, shown, dpr: natural >= 74 * 3, blob: first.startsWith('blob:'), firstGone, img3: loaded(a3)(), canvas: !!a4.querySelector('canvas'), portrait: !!a5.querySelector('.default-portrait'), secondGone, calls };
    })()`);
    return (r.img1 && r.img2 && r.callsH1 === 1 && r.natural === 256 && r.dpr && r.blob && r.firstGone && r.img3 && r.canvas && r.portrait && r.secondGone) || JSON.stringify(r);
  });

  // ---------------------------------------------------------------- the browser (no Windows app): degrades cleanly
  const B = await open('browser', 'mara', { notification: "window.__askedPermission = 0; window.Notification = Object.assign(function () {}, { permission: 'default', requestPermission: async () => { window.__askedPermission++; window.Notification.permission = 'granted'; return 'granted'; } });" });
  await openSettings(B, 'media');
  await step('in a browser: App & support explains the native controls and Lower other apps says it needs the app (disabled, nothing broken)', async () => {
    const r = await B.evaluate(`({ nav: ${q('[data-page=desktop]')}.hidden, duck: [...document.querySelectorAll('#prefs-duck input')].every((i) => i.disabled), aria: ${q('#prefs-duck')}.getAttribute('aria-disabled'), say: ${q('#sd-duck')}.textContent, ptt: ${q('#mode-ptt-key')}.textContent })`);
    await click(B, '[data-page=desktop]');
    const explanation = await B.evaluate("document.querySelector('#windows-explanation')?.checkVisibility() && /Open Noise for Windows/.test(document.querySelector('#windows-explanation').textContent)");
    return (!r.nav && explanation && r.duck && r.aria === 'true' && /Windows app only/.test(r.say) && r.ptt === 'V') || JSON.stringify(r);
  });
  await step('B8 Ctrl+F remains with the active Mute recorder and displays its reserved-key warning', async () => {
    await click(B, '[data-page=keybinds]');
    await click(B, '[data-record=mute]');
    await press(B, 'f', {modifiers: CTRL, code: 'KeyF'});
    const r = await B.evaluate(`({ focus:document.activeElement.dataset.record,
      warning:document.querySelector('.kbrow-wrap[data-id=mute] .kb-warn')?.innerText })`);
    assert.equal(r.focus, 'mute');
    assert.match(r.warning, /browser/i);
    await press(B, 'Escape');
    return true;
  });
  await step('a member sees personal settings and only Emoji & sounds under the server (no owner pages, no Members, no Invites)', async () => {
    const r = await B.evaluate(`[...document.querySelectorAll('.settings-pages button[data-page]:not([hidden])')].map((b) => b.dataset.page).join()`);
    return r === 'profile,media,notif,appearance,keybinds,accessibility,desktop,emojis' || r;
  });
  await step('search does not offer a member the owner\'s pages', async () => {
    await typeSearch(B, 'roles');
    const none = await resultLabels(B);
    await typeSearch(B, 'invite');
    const inv = await resultLabels(B);
    await B.evaluate(`${q('#settings-search')}.value = ''; ${q('#settings-search')}.dispatchEvent(new Event('input', { bubbles: true })); void 0`);
    return (!none.some((x) => /@ (access|server|overview|health)/.test(x)) && !inv.some((x) => /@ invites/.test(x))) || JSON.stringify({ none, inv });
  });
  await step('desktop notifications ask the browser once, then turn on and say so; a refusal leaves the switch off with the reason', async () => {
    await click(B, '.settings-pages [data-page=notif]');
    await click(B, '#notif-desktop');
    await waitFor(B, 'on toast', `${q('#settings-status')}.textContent === 'Desktop notifications: On'`);
    const on = await B.evaluate(`({ checked: ${q('#notif-desktop')}.checked, key: localStorage.getItem('noise.notify.desktop.v1'), asked: window.__askedPermission })`);
    await click(B, '#notif-desktop');
    await waitFor(B, 'off', `localStorage.getItem('noise.notify.desktop.v1') === 'off'`);
    await B.evaluate("window.Notification.permission = 'default'; window.Notification.requestPermission = async () => 'denied'; void 0");
    await click(B, '#notif-desktop');
    await waitFor(B, 'refusal', `/blocked notifications/.test(${q('#notif-desktop-state')}.textContent)`);
    const off = await B.evaluate(`({ checked: ${q('#notif-desktop')}.checked, key: localStorage.getItem('noise.notify.desktop.v1') })`);
    return (on.checked && on.key === 'on' && on.asked === 1 && !off.checked && off.key === 'off') || JSON.stringify({ on, off });
  });
  await closeSettings(B);
  await step('B4 a rejected live track change keeps each last-applied microphone setting', async () => {
    await click(B, '#voice-room-' + h.channels.lounge + ' .voice-channel');
    await waitFor(B, 'join prompt', "document.querySelector('.join-prompt')");
    await click(B, '.join-prompt [data-action=confirm-voice]');
    await waitFor(B, 'connected', "document.querySelector('#voice-dock')?.textContent.includes('Voice connected')");
    await openSettings(B, 'media');
    await B.evaluate("if (document.querySelector('#prefs-more').hidden) document.querySelector('#more-voice').click()");
    try {
      await B.evaluate("window.__apply = MediaStreamTrack.prototype.applyConstraints; MediaStreamTrack.prototype.applyConstraints = async () => { throw Error('Track refused'); }");
      for (const [id, key, initial] of [['#prefs-agc','agc',true],['#prefs-echo','echo',false],['#prefs-ns input[value=off]','ns','standard']]) {
        await click(B, id);
        await waitFor(B, 'constraint failure', "document.querySelector('#settings-toast-text').textContent === 'Track refused'");
        const actual = key === 'ns' ? await checkedValue(B,'prefs-ns') : await B.evaluate(q(id) + '.checked');
        assert.equal(actual, initial);
        assert.equal((await stored(B))[key] ?? initial, initial);
        await B.evaluate("document.querySelector('#settings-toast-text').textContent = ''");
      }
    } finally {
      await B.evaluate("MediaStreamTrack.prototype.applyConstraints = window.__apply");
      await closeSettings(B);
      await click(B, '.dock-leave');
    }
    return true;
  });

  // ---------------------------------------------------------------- moderator
  await B.navigate(h.signInUrl('jules'));
  await waitFor(B, 'jules signed in', "!document.querySelector('#panes').hidden && !document.querySelector('#message').disabled", 30000);
  await openSettings(B);
  await step('a moderator also sees People and Invites, not the owner\'s pages', async () => {
    const r = await B.evaluate(`[...document.querySelectorAll('.settings-pages button[data-page]:not([hidden])')].map((b) => b.dataset.page).filter((p) => ['health','server','members','emojis'].includes(p)).join()`);
    return (r === 'members,emojis' && await B.evaluate("!document.querySelector('#people-invites').hidden && document.querySelector('#people-access').hidden")) || r;
  });
  // A14. A role granting manage_server unlocks the profile form without exposing owner health.
  // Overview & health.
  await step('a moderator given manage_server finds Overview in the Settings sidebar, highlighted when open', async () => {
    const jules = members.find((m) => m.display_name === 'Jules').member_id;
    const role = (await hostApi('jamie', 'account', { op: 'create_role', name: 'Site editors' })).role_id;
    await hostApi('jamie', 'account', { op: 'update_role', role_id: role, permissions: ['manage_server'] });
    await hostApi('jamie', 'account', { op: 'assign_role', role_id: role, member_id: jules });
    await until('Overview in the sidebar', () => B.evaluate(`!!document.querySelector('.settings-pages button[data-page="health"]:not([hidden])')`), 15000);
    const r = await B.evaluate(`(() => {
      document.querySelector('.settings-pages button[data-page="health"]').click();
      const pressed = [...document.querySelectorAll('.settings-pages button:not([hidden])[aria-pressed="true"]')].map((b) => b.dataset.page);
      return { pressed, panel: !document.querySelector('[data-settings="health"]').hidden && document.querySelector('#server-identity').checkVisibility() && document.querySelector('#health-content').hidden, menu: !document.querySelector('#server-profile-settings').hidden };
    })()`);
    await hostApi('jamie', 'account', { op: 'delete_role', role_id: role }).catch(() => {});
    return (JSON.stringify(r.pressed) === '["health"]' && r.panel) || JSON.stringify(r);
  });
  await B.close();

  // ---------------------------------------------------------------- legacy storage keeps its meaning
  await step('an old stored "open mic" becomes Voice activity with the gate held open (threshold -60 dB, Manual)', async () => {
    const O = await open('legacy', 'jamie', { init: `try { localStorage.setItem('noise.web.media.v1', JSON.stringify({ transmit: 'open', echo: false })); } catch {}` });
    await openSettings(O, 'media');
    const r = await O.evaluate(`({ mode: ${q('#prefs-transmit input:checked')}.value, sens: ${q('#prefs-sens input:checked')}.value, now: ${q('#prefs-meter')}.getAttribute('aria-valuenow') })`);
    await O.close();
    return (r.mode === 'vad' && r.sens === 'manual' && r.now === '-60') || JSON.stringify(r);
  });
  await step('a browser without Notification support gets a disabled switch and a reason', async () => {
    const O = await open('nonotif', 'jamie', { notification: 'delete window.Notification;' });
    await openSettings(O, 'notif');
    const r = await O.evaluate(`({ disabled: ${q('#notif-desktop')}.disabled, say: ${q('#notif-desktop-state')}.textContent })`);
    await O.close();
    return (r.disabled && /can’t show system notifications/.test(r.say)) || JSON.stringify(r);
  });

  // ---------------------------------------------------------------- rc.4 owner feedback: the layout sweep
  // The default window and the smallest one, at 100, 125 and 150 % Windows
  // scale, with the Windows app's own caption buttons (138 px, as tall as the
  // page's header) in the top right corner.
  for (const [w, hgt] of [[1240, 800], [820, 560]]) {
    for (const scale of [1, 1.25, 1.5]) {
      const S = await open(`sweep-${w}-${scale}`, 'jamie', { size: [w, hgt], scale });
      await S.evaluate(`(() => { document.body.dataset.chrome = 'custom'; document.documentElement.style.setProperty('--caption-h', ${q('#channel-head')}.clientHeight + 'px'); })()`);
      await openSettings(S, 'profile');
      await step(`${w}x${hgt} at ${scale * 100}%: every Settings page keeps the nav, chips, search shortcut and Esc whole`, async () => {
        const bad = [];
        const pages = await S.evaluate("[...document.querySelectorAll('#settings-editor button[data-page]:not([hidden])')].map(e => e.dataset.page)");
        for (const page of pages) {
          await click(S, `button[data-page=${page}]`);
          if (page === 'health') await waitFor(S, 'health', `${q('.health-view')}?.dataset.health === 'ready'`, 30000);
          else await wait(80);
          const r = await S.evaluate(`(() => {
            const nav = ${q('.settings-pages')}, d = ${q('#settings-editor')}, s = ${q('[data-settings=' + page + ']')};
            const box = ${q('.set-search')}.getBoundingClientRect(), kbd = ${q('.set-search .kbd')};
            const k = kbd && kbd.checkVisibility() ? kbd.getBoundingClientRect() : null;
            // Esc and its focus ring (2 px, 2 px out) clear the caption buttons.
            const esc = ${q('#settings-close')}.getBoundingClientRect(), cap = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--caption-h'));
            // A chip hugs its words (\"This device\"), it is not a full-width bar.
            const chips = [...d.querySelectorAll('.scope')].filter(c => c.checkVisibility()).map(c => {
              const r = c.getBoundingClientRect(), g = document.createRange(); g.selectNodeContents(c); const inner = g.getBoundingClientRect().width;
              return { id: c.id || c.textContent.trim(), w: Math.round(r.width), inner: Math.round(inner) };
            }).filter(c => c.w > c.inner + 40);
            return {
              navX: nav.scrollWidth - nav.clientWidth, dX: d.scrollWidth - d.clientWidth, pageX: s.scrollWidth - s.clientWidth,
              kbd: !k || (k.left >= box.left - 0.5 && k.right <= box.right + 0.5),
              esc: esc.top - 4 >= cap && esc.right <= innerWidth && esc.left >= 0 && esc.bottom <= innerHeight, chips,
            };
          })()`);
          if (r.navX > 0 || r.dX > 0 || r.pageX > 1 || !r.kbd || !r.esc || r.chips.length) bad.push(page + ' ' + JSON.stringify(r));
        }
        return !bad.length || bad.join(' | ');
      });
      await S.close();
    }
  }

  // The Ctrl F chip shows where the whole 236 px nav fits (1440 and wider),
  // hides where it would not, and never pinches the placeholder (phone too).
  for (const [w, hgt, chip] of [[1440, 900, true], [1240, 800, null], [820, 560, null], [390, 844, false]]) {
    const S = await open(`chip-${w}`, 'jamie', { size: [w, hgt], init: hintsOn });
    await openSettings(S, 'profile');
    await step(`${w}x${hgt}: the search shortcut chip ${chip === null ? 'never pinches' : chip ? 'shows' : 'is hidden'} beside the placeholder`, async () => {
      const r = await S.evaluate(`(() => {
        const box = ${q('.set-search')}.getBoundingClientRect(), input = ${q('.set-search input')}, kbd = ${q('.set-search .kbd')};
        const g = document.createElement('canvas').getContext('2d'); g.font = getComputedStyle(input).font;
        const text = g.measureText(input.placeholder).width, pad = parseFloat(getComputedStyle(input).paddingLeft) + parseFloat(getComputedStyle(input).paddingRight);
        const shown = !!kbd && kbd.checkVisibility();
        return { shown, inputW: Math.round(input.getBoundingClientRect().width), need: Math.ceil(text + pad), boxW: Math.round(box.width) };
      })()`);
      return (chip === null || r.shown === chip) && r.inputW >= r.need - 2 || JSON.stringify(r);
    });
    await S.close();
  }

  // ---------------------------------------------------------------- 820x560 and 390x844
  for (const size of [[820, 560], [390, 844]]) {
    const [w, hgt] = size;
    const S = await open('size-' + w, 'jamie', { size, desktop: { nativeShareAvailable: true } });
    await openSettings(S, 'media');
    const phone = w < 651;
    await step(`${w}x${hgt}: Settings fills the window and nothing overflows sideways on any page`, async () => {
      const bad = [];
      const pages = await S.evaluate("[...document.querySelectorAll('#settings-editor button[data-page]:not([hidden])')].map(e => e.dataset.page)");
      for (const page of pages) {
        await click(S, `button[data-page=${page}]`);
        if (page === 'health') await waitFor(S, 'health', `${q('.health-view')}?.dataset.health === 'ready'`, 30000);
        else await wait(120);
        const r = await S.evaluate(`(() => { const d = ${q('#settings-editor')}, s = ${q('[data-settings=' + page + ']')}, b = d.getBoundingClientRect(); return { full: b.width === innerWidth && b.height === innerHeight, dx: d.scrollWidth - d.clientWidth, sx: s.scrollWidth - s.clientWidth, shown: !s.hidden }; })()`);
        if (!r.full || r.dx > 0 || r.sx > 1 || !r.shown) bad.push(page + ' ' + JSON.stringify(r));
      }
      return !bad.length || bad.join(' | ');
    });
    await click(S, '.settings-pages [data-page=media]');
    await step(`${w}x${hgt}: the ESC chip is reachable and clear of the title; the page scrolls to its last row`, async () => {
      await S.evaluate("const more = document.querySelector('#more-voice'); if (more?.getAttribute('aria-expanded') === 'false') more.click()");
      const r = await S.evaluate(`(() => { const e = ${q('#settings-close')}.getBoundingClientRect(), t = ${q('#scope-media')}.getBoundingClientRect(), s = ${q('[data-settings=media]')};
        s.scrollTop = s.scrollHeight; const last = [...s.querySelectorAll('.row')].filter(el => el.checkVisibility()).pop().getBoundingClientRect();
        return { eTop: e.top, eRight: innerWidth - e.right, overlap: !(e.right <= t.left || e.left >= t.right || e.bottom <= t.top || e.top >= t.bottom) && !${phone}, lastBottom: last.bottom, vh: innerHeight, w: e.width, h: e.height }; })()`);
      return (r.eTop >= 0 && r.lastBottom <= r.vh && !r.overlap && r.w >= 36 && r.h >= 36) || JSON.stringify(r);
    });
    if (!phone) {
      await step('820x560: the nav stays beside a fluid column (188 px), as health does', async () => {
        const r = await S.evaluate(`({ nav: ${q('.settings-pages')}.getBoundingClientRect().width, main: ${q('[data-settings=media]')}.getBoundingClientRect().width, left: ${q('[data-settings=media]')}.getBoundingClientRect().left })`);
        return (Math.round(r.nav) === 188 && Math.round(r.left) === 188 && Math.round(r.main) === 820 - 188) || JSON.stringify(r);
      });
    } else {
      await step('B9 every visible interactive element on every 390x844 Settings page has a 44px hit area', async () => {
        const missing = [];
        const pages = await S.evaluate("[...document.querySelectorAll('#settings-editor button[data-page]:not([hidden])')].map(e=>e.dataset.page)");
        for (const page of pages) {
          await click(S, 'button[data-page=' + page + ']');
          if (page === 'health') await waitFor(S, 'health ready', "document.querySelector('.health-view')?.dataset.health === 'ready'");
          if (page === 'media') await S.evaluate("const b=document.querySelector('#more-voice'); if(b?.getAttribute('aria-expanded') === 'false') b.click()");
          const small = await S.evaluate(`[...document.querySelectorAll('#settings-editor :is(button,input,select,textarea,summary,a[href],[role=slider])')].flatMap(e=>{
            if (!e.checkVisibility() || e.getAttribute('aria-hidden') === 'true') return [];
            const target = e.type === 'radio' && e.closest('.theme-card') || e;
            const r = target.getBoundingClientRect();
            return Math.min(r.width,r.height) < 44 ? [(e.id || e.className || e.tagName)+' '+Math.round(r.width)+'x'+Math.round(r.height)] : [];
          })`);
          missing.push(...small.map(x=>page + ' ' + x));
        }
        await click(S,'[data-page=media]');
        await S.evaluate("(()=>{const b=document.querySelector('#more-voice'); if(b?.getAttribute('aria-expanded') === 'false') b.click()})()");
        // Hit areas, not just boxes: a point 2 px inside each edge of every slider
        // (Sol final review: the caption row took the bottom 2 px) reaches the slider.
        const covered = await S.evaluate(`[...document.querySelectorAll('#settings-editor [role=slider]')].filter(e=>e.checkVisibility()).flatMap(e=>{
          e.scrollIntoView({block:'center'});
          const r = e.getBoundingClientRect(), cx = r.left + r.width / 4, cy = r.top + r.height / 2;
          return [[cx, r.top + 2], [cx, r.bottom - 2], [r.left + 2, cy], [r.right - 2, cy]].flatMap(([x, y]) => {
            const hit = document.elementFromPoint(x, y);
            return hit && (hit === e || e.contains(hit)) ? [] : [(e.id || e.className) + ' at ' + Math.round(x) + ',' + Math.round(y) + ' hits ' + (hit?.className || hit?.tagName)];
          });
        })`);
        missing.push(...covered);
        assert.equal(missing.length, 0, missing.join(', '));
        return true;
      });
      await step('390x844: the first search control keeps its entire focus ring', async () => {
        await S.evaluate("document.querySelector('#settings-search').focus(); document.querySelector('.settings-pages').scrollLeft=0");
        return S.evaluate(`(() => {
          const box=document.querySelector('.set-search'),css=getComputedStyle(box),edge=box.getBoundingClientRect().left;
          return css.outlineStyle==='solid' && parseFloat(css.outlineWidth)>=2 && edge-parseFloat(css.outlineOffset)-parseFloat(css.outlineWidth)>=document.querySelector('.settings-pages').getBoundingClientRect().left;
        })()`);
      });
      await step('390x844: the page strip scrolls sideways, every control is a 44 px target, device controls fill the width', async () => {
        const r = await S.evaluate(`(() => { const nav = ${q('.settings-pages')}; const small = [];
          for (const e of document.querySelectorAll('.settings-pages button[data-page]:not([hidden]), .settings-pages input, [data-settings=media] :is(select, button, .seg2 label, input.sw, #prefs-meter)')) {
            if (!e.getClientRects().length) continue; const r = e.getBoundingClientRect(); if (r.height < 43.5 || (r.width < 43.5 && !e.matches('input.sw'))) small.push((e.id || e.className || e.tagName) + ' ' + Math.round(r.width) + 'x' + Math.round(r.height)); }
          const sel = ${q('#prefs-input')}.closest('.ctl').getBoundingClientRect(), row = ${q('#prefs-input')}.closest('.row').getBoundingClientRect();
          return { scrolls: nav.scrollWidth > nav.clientWidth, small: small.slice(0, 6), selFill: sel.width >= row.width - 32 - 1 }; })()`);
        return (r.scrolls && !r.small.length && r.selFill) || JSON.stringify(r);
      });
      await step('390x844: search results open as a sheet over the page and a result still goes to its page', async () => {
        await typeSearch(S, 'bitrate');
        const r = await S.evaluate(`({ shown: !${q('#settings-results')}.hidden, rect: ${q('#settings-results')}.getBoundingClientRect().toJSON(), n: ${q('#settings-results')}.children.length })`);
        await click(S, '#settings-results button');
        await waitFor(S, 'stream settings', `!${q('[data-settings=media]')}.hidden && ${q('#share-bitrate')}.checkVisibility()`);
        return (r.shown && r.n >= 1 && r.rect.left >= 0 && r.rect.right <= 390) || JSON.stringify(r);
      });
      await step('signing out with Voice & video open stops the 50 ms meter interval', async () => {
        await S.evaluate(`(() => {
          window.__meterTimers = new Set();
          const origSet = window.setInterval, origClear = window.clearInterval;
          window.setInterval = function (fn, ms, ...rest) { const id = origSet.call(this, fn, ms, ...rest); if (ms === 50) window.__meterTimers.add(id); return id; };
          window.clearInterval = function (id) { window.__meterTimers.delete(id); return origClear.call(this, id); };
        })()`);
        await click(S, '[data-page=media]');
        await waitFor(S, 'meter timer started', 'window.__meterTimers.size > 0');
        await S.evaluate('document.getElementById("logout").click()');
        await waitFor(S, 'settings closed on sign-out', '!document.getElementById("settings-editor").open');
        const remaining = await S.evaluate('window.__meterTimers.size');
        return remaining === 0 || `leaked ${remaining} meterTimer interval(s)`;
      });
    }
    await S.close();
  }
} catch (e) {
  check('suite ran to the end', false, e.stack || e.message);
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  await h.stop?.().catch?.(() => {});
}
const failed = results.filter(([, ok]) => !ok).length;
console.log(`\n${results.length - failed}/${results.length} checks passed`);
process.exit(failed ? 1 : 0);
