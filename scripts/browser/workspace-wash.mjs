// Gradient themes and the rail's Noise glyph (v2 review, options B and B).
// One wash behind the workspace for Dusk, Ocean, Aurora and Afterglow: panes
// are tints over it, drawers and sheets are opaque copies, Aurora and
// Afterglow drift by opacity only and stop for reduced motion, Animations off
// or a playing video. Solid themes keep their opaque surfaces. The direct
// messages entry is the Noise glyph in the theme accent with no tile, its
// divider continuing the side header's border at desktop, phone and while the
// server list scrolls, with the Windows caption. Runs against the dev-ui
// harness:
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/workspace-wash.mjs [--binary path]
import assert from 'node:assert/strict';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, click, wait } from './util.mjs';

const binaryArg = process.argv.indexOf('--binary');
const { waitFor } = poller(150);
const GRADIENT = ['dusk', 'ocean', 'aurora', 'afterglow'];
const DRIFT = ['aurora', 'afterglow'];

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, binary: binaryArg > 0 ? process.argv[binaryArg + 1] : undefined, log: () => {} });
let b;
try {
  b = await launchBrowser({ label: 'workspace-wash', disableGpu: true });
  const size = async (width, height, mobile = false) => {
    await b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await wait(200);
  };
  const motion = (reduce) => b.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: reduce ? 'reduce' : 'no-preference' }] });
  const theme = async (id, animations = true) => {
    // Through the Appearance picker, so the client keeps it on its next paint.
    await b.evaluate(`(() => { const i = document.querySelector('input[name=noise-palette][value=${id}]');
      i.checked = true; i.dispatchEvent(new Event('change')); })()`);
    assert.equal(await b.evaluate('document.body.dataset.theme'), id);
    if (!animations) await b.evaluate("document.documentElement.dataset.motion = 'off'");
    await wait(300); // colour transitions (--motion-fast) settle
  };
  // Alpha of a computed colour: rgba(r, g, b, a), color(srgb r g b / a) or opaque.
  const alpha = "(c) => +((/\\/\\s*([\\d.]+)\\)$/.exec(c) || /^rgba\\((?:[^,]+,){3}\\s*([\\d.]+)\\)$/.exec(c))?.[1] ?? 1)";
  const surfaces = (sels) => b.evaluate(`(() => { const alpha = ${alpha};
    return Object.fromEntries(${JSON.stringify(sels)}.map((s) => { const c = getComputedStyle(document.querySelector(s));
      return [s, { alpha: alpha(c.backgroundColor), image: c.backgroundImage }]; })); })()`);
  const pseudo = (p, prop) => b.evaluate(`getComputedStyle(${q('#panes')}, '${p}').${prop}`);

  await size(1440, 900);
  await motion(false);
  await b.navigate(h.signInUrl('jamie'));
  await waitFor(b, 'signed in', "!document.querySelector('#panes').hidden && document.querySelector('#feed').textContent.includes('joining after Mara')");

  // The rail: glyph, divider and side header border on one line.
  const rail = () => b.evaluate(`(() => {
    const r = (s) => document.querySelector(s).getBoundingClientRect();
    const panes = r('#panes'), dms = r('#rail-dms'), rail = r('.server-rail'), div = r('.rail-divider');
    const head = document.querySelector('#navigation .side-h'), hr = head.getBoundingClientRect();
    const glyph = document.querySelector('#rail-dms > svg.noise-glyph');
    const probe = document.createElement('span'); probe.style.color = 'var(--amber)'; document.body.append(probe);
    const amber = getComputedStyle(probe).color; probe.remove();
    const cs = getComputedStyle(document.querySelector('#rail-dms'));
    return {
      divider: [div.top - panes.top, div.height, div.left - rail.left, div.width, rail.width],
      headBorder: hr.bottom - panes.top - parseFloat(getComputedStyle(head).borderBottomWidth),
      dms: [dms.width, dms.height, dms.left + dms.width / 2 - (rail.left + rail.width / 2)],
      pixels: [dms.left, dms.top - panes.top, ...(() => { const g = glyph.getBoundingClientRect(); return [g.left, g.top - panes.top, g.width]; })()],
      glyph: !!glyph && !glyph.querySelector('use') && glyph.getAttribute('aria-hidden') === 'true' && glyph.querySelectorAll('path').length === 2,
      colour: cs.color === amber, fill: getComputedStyle(glyph).fill === amber,
      tile: [cs.backgroundColor, cs.boxShadow],
      name: document.querySelector('#rail-dms').getAttribute('aria-label'),
      railScroll: document.querySelector('.server-rail').scrollTop,
    };
  })()`);
  const checkRail = async (where) => {
    const r = await rail();
    assert.deepEqual(r.divider.slice(0, 4), [51, 1, 0, r.divider[4]], where + ': the divider spans the rail at y 51');
    assert.equal(r.headBorder, 51, where + ': the side header border is at y 51');
    assert.deepEqual(r.dms, [44, 44, 0], where + ': a 44 px glyph target centred on the rail');
    assert.deepEqual(r.pixels, [10, 3, 18, 11, 28], where + ': target and glyph on whole pixels');
    assert.ok(r.glyph, where + ': the Noise glyph, decorative, replaces the chat icon');
    assert.ok(r.colour && r.fill, where + ': the glyph is the theme accent');
    assert.deepEqual(r.tile, ['rgba(0, 0, 0, 0)', 'none'], where + ': no tile');
    assert.match(r.name, /^Direct messages/, where + ': accessible name');
    assert.equal(r.railScroll, 0, where + ': the rail itself never scrolls');
  };
  for (const id of ['dark', 'dusk', 'paper']) { await theme(id); await checkRail('desktop ' + id); }

  // W111: the badge sits on the target's bottom-right corner on whole pixels,
  // inside the rail with its ring, and no glyph pixel is under it from 1 to 99+.
  const badge = (text) => b.evaluate(`(() => {
    const x = ${q('#rail-dm-badge')}, was = [x.hidden, x.textContent];
    x.hidden = false; x.textContent = ${JSON.stringify(text)};
    const r = x.getBoundingClientRect(), d = ${q('#rail-dms')}.getBoundingClientRect(), rail = ${q('.server-rail')}.getBoundingClientRect();
    const ring = parseFloat(getComputedStyle(document.body).getPropertyValue('--badge-ring'));
    const svg = ${q('#rail-dms > svg')}, m = svg.getScreenCTM().inverse();
    let under = 0;
    for (let px = Math.floor(r.left); px < r.right; px++) for (let py = Math.floor(r.top); py < r.bottom; py++) {
      const p = new DOMPoint(px + .5, py + .5).matrixTransform(m);
      if ([...svg.querySelectorAll('path')].some((path) => path.isPointInFill(p))) under++;
    }
    [x.hidden, x.textContent] = was;
    return { under, corner: [d.right - r.right, d.bottom - r.bottom], inRail: r.right + ring <= rail.right, whole: [r.right % 1, r.bottom % 1] };
  })()`);
  for (const text of ['1', '9', '42', '99+']) {
    const r = await badge(text);
    assert.equal(r.under, 0, `badge ${text} clears the glyph`);
    assert.deepEqual(r.corner, [-5, -5], `badge ${text} on the target's bottom-right corner`);
    assert.ok(r.inRail, `badge ${text} and its ring stay inside the rail`);
    assert.deepEqual(r.whole, [0, 0], `badge ${text} on whole pixels`);
  }

  // Many servers: only the list scrolls; the divider stays on the header line.
  await b.evaluate(`(() => { const list = ${q('#server-list')}, tile = list.querySelector('.server-mark');
    for (let i = 0; i < 24; i++) { const c = tile.cloneNode(true); c.removeAttribute('aria-current'); c.dataset.testClone = ''; c.removeAttribute('id'); list.append(c); }
    list.scrollTop = list.scrollHeight; })()`);
  assert.ok(await b.evaluate(`${q('#server-list')}.scrollTop > 0`), 'the server list scrolls');
  await checkRail('scrolled list');
  // Windows caption: the rail is unchanged under the custom title bar.
  await b.evaluate("document.body.dataset.testChrome = document.body.dataset.chrome || ''; document.body.dataset.chrome = 'custom'");
  await wait(100);
  await checkRail('Windows caption');
  const region = (sel) => b.evaluate(`(() => { const c = getComputedStyle(${q(sel)}); return c.getPropertyValue('app-region') || c.getPropertyValue('-webkit-app-region'); })()`);
  const regions = [await region('.server-rail'), await region('#rail-dms')];
  if (regions[0]) assert.deepEqual(regions, ['drag', 'no-drag'], 'the rail drags the window; the glyph stays clickable');
  await b.evaluate("document.body.dataset.testChrome ? document.body.dataset.chrome = document.body.dataset.testChrome : delete document.body.dataset.chrome; delete document.body.dataset.testChrome");
  await b.evaluate(`${q('#server-list')}.scrollTop = 0; document.querySelectorAll('[data-test-clone]').forEach((n) => n.remove())`);

  // Solid themes keep their opaque surfaces and no wash.
  for (const id of ['dark', 'midnight', 'contrast', 'paper']) {
    await theme(id);
    assert.equal(await pseudo('::before', 'content'), 'none', id + ': no wash');
    const s = await surfaces(['.server-rail', '#navigation', '.conversation', '#me-strip']);
    for (const [sel, v] of Object.entries(s)) assert.equal(v.alpha, 1, `${id} ${sel} opaque`);
  }

  // Gradient themes: one layer, tinted panes, no per-pane gradient.
  const docked = ['.server-rail', '#navigation', '#me-strip', '.conversation-main', '.peoplepane', '.statusline'];
  for (const id of GRADIENT) {
    await theme(id);
    assert.match(await pseudo('::before', 'backgroundImage'), /radial-gradient.*radial-gradient/, id + ' wash');
    const s = await surfaces([...docked, '#channel-head', '.comp', '.jump']);
    for (const sel of docked) {
      assert.ok(s[sel].alpha > 0 && s[sel].alpha < 1, `${id} ${sel} is a tint (${s[sel].alpha})`);
      assert.equal(s[sel].image, 'none', `${id} ${sel} draws no gradient of its own`);
    }
    assert.equal(s['#channel-head'].alpha, 0, id + ': the header shows the chat tint');
    for (const sel of ['.comp', '.jump']) assert.ok(s[sel].alpha > 0 && s[sel].alpha < 0.2, `${id} ${sel} is a light field over the wash`);
    // Drift: opacity on two layers, never on a text box.
    const anim = [await pseudo('::before', 'animationName'), await pseudo('::after', 'animationName')];
    assert.deepEqual(anim, DRIFT.includes(id) ? ['noise-drift', 'noise-drift'] : ['none', 'none'], id + ' drift');
    if (DRIFT.includes(id)) {
      const kf = await b.evaluate(`[...document.styleSheets].flatMap((s) => { try { return [...s.cssRules]; } catch { return []; } })
        .filter((r) => r.name === 'noise-drift').flatMap((r) => [...r.cssRules].map((k) => [...k.style].join()))`);
      assert.deepEqual([...new Set(kf)], ['opacity'], 'the drift animates opacity only');
      assert.equal(await b.evaluate(`getComputedStyle(${q('.conversation')}).animationName + getComputedStyle(${q('#feed')}).animationName`), 'nonenone', 'text does not move');
      await theme(id, false);
      assert.deepEqual([await pseudo('::before', 'animationName'), await pseudo('::after', 'animationName')], ['none', 'none'], id + ': Animations off');
      await theme(id);
      await motion(true);
      assert.deepEqual([await pseudo('::before', 'animationName'), await pseudo('::after', 'animationName')], ['none', 'none'], id + ': reduced motion');
      await motion(false);
      await wait(100);
      await b.evaluate(`(() => { const v = document.createElement('video'); v.dataset.testVideo = ''; v.style.cssText = 'position:absolute;width:1px;height:1px'; ${q('#panes')}.append(v); })()`);
      await wait(100);
      assert.deepEqual([await pseudo('::before', 'animationPlayState'), await pseudo('::after', 'animationPlayState')], ['paused', 'paused'], id + ': a video stops the drift');
      await b.evaluate("document.querySelector('[data-test-video]').remove()");
    }
  }

  // Menus and Settings use the same colours.
  await theme('dusk');
  assert.match(await b.evaluate(`getComputedStyle(${q('#server-menu')}).backgroundImage`), /linear-gradient/, 'menus carry the wash');
  assert.match(await b.evaluate(`getComputedStyle(${q('#settings-editor')}, '::backdrop').backgroundImage + getComputedStyle(${q('.settings-pages')}).backgroundColor`), /radial-gradient.*(rgba|color\()/, 'Settings carries the wash');

  // Drawers and sheets: opaque so the conversation never shows through.
  const drawer = async (where, sels) => {
    const s = await surfaces(sels);
    for (const sel of sels) {
      assert.equal(s[sel].alpha, 1, `${where} ${sel} is opaque`);
      assert.match(s[sel].image, /radial-gradient/, `${where} ${sel} carries the wash`);
    }
  };
  await size(1000, 800);
  assert.equal(await b.evaluate('document.body.dataset.layout'), 'compact');
  for (const id of GRADIENT) { await theme(id); await drawer('compact ' + id, ['.peoplepane']); }
  await size(760, 800);
  assert.equal(await b.evaluate('document.body.dataset.layout'), 'narrow');
  await click(b, '#nav-toggle');
  await waitFor(b, 'narrow channel drawer', q('#navigation') + '.checkVisibility()');
  for (const id of GRADIENT) { await theme(id); await drawer('narrow ' + id, ['#navigation']); }
  await click(b, '#drawer-scrim');
  await waitFor(b, 'drawer closed', '!' + q('#navigation') + '.checkVisibility()');

  await size(390, 844, true);
  assert.equal(await b.evaluate('document.body.dataset.layout'), 'phone');
  await click(b, '#nav-toggle');
  await waitFor(b, 'phone drawer', q('#navigation') + '.checkVisibility() && ' + q('.server-rail') + '.checkVisibility()');
  for (const id of ['dark', ...GRADIENT]) {
    await theme(id);
    await checkRail('phone ' + id);
    if (id !== 'dark') await drawer('phone ' + id, ['#navigation', '.server-rail']);
  }
  console.log('workspace wash and rail glyph: ok');
} finally {
  await b?.close().catch(() => {});
  await h.close();
}
