// Rendered theme verification across all built-in themes (UX work package 15).
//
//   node scripts/browser/themes.mjs [--binary path] [--only state1,state2] [--themes dark,light]
//
// For each built-in theme (Dark, Light, Nord, Midnight, Ember, Lagoon, Rosé,
// High contrast, Paper), opens representative app states at 1440x900 and
// 390x844 on the dev-ui harness and verifies:
//   (a) visible text contrast >= 4.5:1 (3:1 for >= 24 px or >= 18.66 px bold),
//       resolving translucent layers and checking placeholders, with WCAG
//       exemption for disabled controls;
//   (b) focus ring contrast >= 3:1 against the surface it is painted on;
//   (c) no non-theme colours (computed colours that fail to change between Dark
//       and Light outside media chrome, avatars, and shared live/ink tokens).
import assert from 'node:assert/strict';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup, watchFixtureShare } from '../dev-ui.mjs';
import { streamingShot } from './streaming-scenes.mjs';

const BUILT_IN_THEMES = [
  ['dark', 'dark'],
  ['light', 'light'],
  ['nord', 'dark'],
  ['midnight', 'dark'],
  ['ember', 'dark'],
  ['lagoon', 'dark'],
  ['rose', 'dark'],
  ['contrast', 'dark'],
  ['paper', 'light'],
];

const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const ALL_STATE_NAMES = new Set([
  'chat', 'thread-pane', 'search', 'palette', 'settings-appearance',
  'settings-server', 'settings-toast', 'error-srvsave', 'health', 'phone-drawer',
  'voice-stream', 'golive', 'stream-decode', 'stream-toasts', 'invite',
]);
const KNOWN_THEME_IDS = new Set(BUILT_IN_THEMES.map(([id]) => id));
const binaryArg = process.argv.indexOf('--binary');
const binary = binaryArg > 0 ? process.argv[binaryArg + 1] : undefined;
const selfTestOnly = process.argv.includes('--self-test');
const onlyArg = process.argv.indexOf('--only');
const onlyStates = onlyArg >= 0 ? new Set((process.argv[onlyArg + 1] || '').split(',').map((s) => s.trim()).filter(Boolean)) : null;
if (onlyStates) {
  if (onlyStates.size === 0) throw Error('Empty --only filter');
  const unknown = [...onlyStates].filter((s) => !ALL_STATE_NAMES.has(s));
  if (unknown.length) throw Error('Unknown --only state(s): ' + unknown.join(', '));
}
const themesArg = process.argv.indexOf('--themes');
const requestedThemes = themesArg >= 0 ? new Set((process.argv[themesArg + 1] || '').split(',').map((s) => s.trim()).filter(Boolean)) : null;
if (requestedThemes) {
  if (requestedThemes.size === 0) throw Error('Empty --themes filter');
  const unknown = [...requestedThemes].filter((t) => !KNOWN_THEME_IDS.has(t));
  if (unknown.length) throw Error('Unknown --themes value(s): ' + unknown.join(', '));
}

const activeThemes = BUILT_IN_THEMES.filter(([id]) => !requestedThemes || requestedThemes.has(id));
if (activeThemes.length === 0) throw Error('No matching themes selected');

async function viewport(b, [width, height]) {
  const mobile = width < 500;
  const sideways = width > height;
  await b.send('Emulation.setDeviceMetricsOverride', {
    width, height, deviceScaleFactor: 1, mobile,
    screenOrientation: sideways ? { type: 'landscapePrimary', angle: 90 } : { type: 'portraitPrimary', angle: 0 },
  });
  if (mobile) await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
}

function makeDriver(b, h) {
  const q = (s) => 'document.querySelector(' + JSON.stringify(s) + ')';
  const app = {
    browser: b,
    h,
    eval: (js) => b.evaluate(js),
    async waitFor(label, js, ms = 25000) {
      const end = Date.now() + ms;
      let last;
      while (Date.now() < end) {
        try { if (await b.evaluate(js)) return; } catch (e) { last = e; }
        await wait(120);
      }
      throw Error('Timed out waiting for ' + label + (last ? ' (' + last.message + ')' : ''));
    },
    async click(sel) {
      await app.waitFor(sel, `!!${q(sel)} && !${q(sel)}.disabled`);
      await b.evaluate(`${q(sel)}.click()`);
    },
    async ready() {
      await app.waitFor('signed-in client', "!document.querySelector('#panes').hidden && !document.querySelector('#message').disabled");
      await app.waitFor('seeded #general', "document.querySelector('#feed').textContent.includes('joining after Mara')");
      await app.waitFor('images and fonts', "document.fonts.status === 'loaded' && [...document.images].every(i => i.complete)");
      await wait(200);
    },
    async hover(js) {
      const r = await b.evaluate(`(() => { const el = ${js}; if (!el) return null; const r = el.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + Math.min(r.height / 2, 20) }; })()`);
      if (r) await b.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: r.x, y: r.y });
      await wait(120);
    },
    async openChannel(key) {
      await app.click(`#channels button[data-id="${h.channels[key]}"]`);
    },
    async joinVoice(key) {
      await app.ready();
      const room = h.channels[key];
      await app.click(`#voice-room-${room} [data-action=join-voice]`);
      await app.eval("document.querySelector('.join-prompt [data-action=confirm-voice]')?.click()");
      await app.waitFor('in voice', "document.querySelector('.media-call')?.textContent.includes('Voice connected')");
    },
  };
  return app;
}

// Browser-side audit payload: inspects text contrast, focus rings, and computes
// token-tracked colour snapshots for cross-theme diffing.
const IN_PAGE_AUDIT_FN = String.raw`
async function auditRenderedTheme({ checkFocus = true, requiredTargets = [] } = {}) {
  const clamp01 = (n) => Math.max(0, Math.min(1, n));
  function parseColor(str) {
    if (!str || str === 'none' || str === 'transparent') return { r: 0, g: 0, b: 0, a: 0 };
    let m = /^rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)(?:[,/\s]+([\d.]+%?))?\s*\)$/i.exec(str.trim());
    if (m) {
      let a = 1;
      if (m[4] !== undefined) a = m[4].endsWith('%') ? parseFloat(m[4]) / 100 : parseFloat(m[4]);
      return { r: parseFloat(m[1]), g: parseFloat(m[2]), b: parseFloat(m[3]), a: clamp01(a) };
    }
    m = /^color\(srgb\s+([\d.]+)\s+([\d.]+)\s+([\d.]+)(?:\s*\/\s*([\d.]+%?))?\s*\)$/i.exec(str.trim());
    if (m) {
      let a = 1;
      if (m[4] !== undefined) a = m[4].endsWith('%') ? parseFloat(m[4]) / 100 : parseFloat(m[4]);
      return { r: parseFloat(m[1]) * 255, g: parseFloat(m[2]) * 255, b: parseFloat(m[3]) * 255, a: clamp01(a) };
    }
    return { r: 0, g: 0, b: 0, a: 0 };
  }
  function sameColor(a, b) {
    return !!a && !!b &&
      Math.abs(a.r - b.r) <= 0.8 &&
      Math.abs(a.g - b.g) <= 0.8 &&
      Math.abs(a.b - b.b) <= 0.8 &&
      Math.abs(a.a - b.a) <= 0.015;
  }
  function composite(fg, bg) {
    const a = fg.a + bg.a * (1 - fg.a);
    if (a <= 1e-6) return { r: 0, g: 0, b: 0, a: 0 };
    return {
      r: (fg.r * fg.a + bg.r * bg.a * (1 - fg.a)) / a,
      g: (fg.g * fg.a + bg.g * bg.a * (1 - fg.a)) / a,
      b: (fg.b * fg.a + bg.b * bg.a * (1 - fg.a)) / a,
      a,
    };
  }
  function relLum(c) {
    const lin = (v) => {
      const s = v / 255;
      return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
    };
    return 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b);
  }
  function contrast(c1, c2) {
    const l1 = relLum(c1), l2 = relLum(c2);
    return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
  }
  function fmtColor(c) {
    return '#' + [c.r, c.g, c.b].map((x) => Math.round(x).toString(16).padStart(2, '0')).join('') +
      (c.a < 0.999 ? '@' + c.a.toFixed(2) : '');
  }
  function selectorFor(el) {
    const parts = [];
    for (let cur = el; cur && cur.nodeType === 1 && cur !== document.body && parts.length < 4; cur = cur.parentElement) {
      let s = cur.tagName.toLowerCase();
      if (cur.id) { parts.unshift('#' + cur.id); break; }
      const cls = [...cur.classList].filter((c) => !c.startsWith('is-') || c === 'is-active' || c === 'is-off' || c === 'is-err').slice(0, 2);
      if (cls.length) s += '.' + cls.join('.');
      const parent = cur.parentElement;
      if (parent) {
        const same = [...parent.children].filter((k) => k.tagName === cur.tagName);
        if (same.length > 1) s += ':nth-of-type(' + (same.indexOf(cur) + 1) + ')';
      }
      parts.unshift(s);
    }
    return parts.join(' > ') || 'body';
  }

  // Resolve token colours from current computed styles so colour exemptions
  // match only intended token values rather than whole DOM subtrees.
  function resolveTokenColor(varName) {
    const probe = document.createElement('span');
    probe.style.cssText = 'position:fixed;left:-9999px;top:-9999px;visibility:hidden;pointer-events:none;color:var(' + varName + ')';
    document.body.append(probe);
    const val = getComputedStyle(probe).color;
    probe.remove();
    return parseColor(val);
  }
  const tokens = {
    mediaBg: resolveTokenColor('--media-bg'),
    mediaFocus: resolveTokenColor('--media-focus'),
    live: resolveTokenColor('--live'),
    liveInk: resolveTokenColor('--live-ink'),
    redInk: resolveTokenColor('--red-ink'),
    avatarFg: resolveTokenColor('--avatar-fg'),
    avatarBgs: ['--avatar-1', '--avatar-2', '--avatar-3', '--avatar-4'].map(resolveTokenColor),
    mediaBgTokens: ['--media-bg', '--media-scrim', '--media-pill-bg', '--glass', '--glass-strong', '--glass-fill', '--glass-hover', '--glass-line', '--media-red-soft', '--on-media-accent-soft', '--on-media-green', '--on-media-accent'].map(resolveTokenColor),
    mediaLineTokens: ['--glass-line', '--glass-line2', '--glass-line3', '--media-red-line', '--on-media-accent-line', '--media-focus'].map(resolveTokenColor),
    mediaTextTokens: ['--on-media', '--on-media-bright', '--on-media2', '--on-media-red', '--on-media-green', '--on-media-accent', '--media-focus'].map(resolveTokenColor),
  };

  function isDisabled(el) {
    return el.matches(':disabled, [aria-disabled="true"]') || !!el.closest(':disabled, [aria-disabled="true"], fieldset:disabled');
  }
  function isEffectivelyVisible(el) {
    if (!el || el.nodeType !== 1) return false;
    if (el.closest('[inert], [hidden]')) return false;
    if (typeof el.checkVisibility === 'function' && !el.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })) return false;
    const cs = getComputedStyle(el);
    if (cs.display === 'none' || cs.visibility === 'hidden' || parseFloat(cs.opacity) === 0) return false;
    if (cs.clipPath && /inset\(\s*50%/i.test(cs.clipPath)) return false;
    const r = el.getBoundingClientRect();
    if (r.width <= 1 && r.height <= 1) return false;
    if (r.right <= 0 || r.left >= innerWidth || r.bottom <= 0 || r.top >= innerHeight) return false;
    for (let p = el.parentElement; p && p !== document.documentElement; p = p.parentElement) {
      const pcs = getComputedStyle(p);
      if (pcs.display === 'contents') continue;
      if (pcs.overflowX === 'hidden' || pcs.overflowX === 'clip' || pcs.overflowY === 'hidden' || pcs.overflowY === 'clip' || pcs.overflow === 'hidden') {
        const pr = p.getBoundingClientRect();
        if (pr.width === 0 || pr.height === 0) return false;
        if (r.right <= pr.left || r.left >= pr.right || r.bottom <= pr.top || r.top >= pr.bottom) return false;
      }
    }
    return true;
  }

  const targetFailures = [];
  for (const sel of requiredTargets) {
    const matches = [...document.querySelectorAll(sel)];
    const hit = matches.find((m) => isEffectivelyVisible(m));
    if (!hit) targetFailures.push(sel);
  }

  function rectsOverlap(a, b) {
    return a.width > 1 && a.height > 1 && b.width > 1 && b.height > 1 &&
      a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top;
  }

  function zNum(cs) {
    const n = parseInt(cs.zIndex, 10);
    return Number.isFinite(n) ? n : 0;
  }

  // The brightest a filtered image can paint: brightness(b) scales white to
  // 255*b (saturate/grayscale/blur leave pure white white).
  function filterBrightness(cs) {
    let k = 1;
    for (const m of (cs.filter || '').matchAll(/brightness\(([\d.]+)(%?)\)/g)) k *= parseFloat(m[1]) / (m[2] ? 100 : 1);
    return Math.min(1, k);
  }

  // Check whether container ancestor paints a <video>, <img>, or background
  // image layer underneath child nextChild overlapping targetRect. Returns
  // false, or the brightness cap (0..1] of the brightest such layer.
  function hasPaintedImageLayerUnderneath(ancestor, nextChild, targetRect) {
    if (!nextChild || !ancestor) return false;
    let found = false;
    const nextCs = getComputedStyle(nextChild);
    const nextZ = zNum(nextCs);
    const siblings = [...ancestor.children];
    const nextIdx = siblings.indexOf(nextChild);
    for (let i = 0; i < siblings.length; i++) {
      const sib = siblings[i];
      if (sib === nextChild) continue;
      const scs = getComputedStyle(sib);
      if (scs.display === 'none' || scs.visibility === 'hidden' || parseFloat(scs.opacity) === 0) continue;
      const sibZ = zNum(scs);
      const paintedUnder = sibZ < nextZ || (sibZ === nextZ && i < nextIdx);
      if (!paintedUnder) continue;
      const mediaCandidates = sib.matches('video, img') ? [sib] : [];
      for (const mc of mediaCandidates) {
        if (!isEffectivelyVisible(mc)) continue;
        const mr = mc.getBoundingClientRect();
        if (!rectsOverlap(mr, targetRect)) continue;
        const painted = (mc.tagName === 'VIDEO' && (mc.videoWidth > 0 || !!mc.getAttribute('poster') || !!mc.closest('.stream-picture, .share-offer'))) ||
          (mc.tagName === 'IMG' && (mc.currentSrc || mc.src) && !mc.classList.contains('avatar'));
        if (painted) found = Math.max(found || 0, filterBrightness(scs));
      }
    }
    return found;
  }

  // Resolve every possible painted backdrop underneath el in real CSS stacking
  // order, splitting into black and white extremes whenever an image/video/poster
  // layer sits in the painted stack beneath el.
  // edge: the caller measures el's own border edge (an inset focus ring), so a
  // ::before backdrop only counts where it actually reaches that edge.
  function resolvePaintedBgs(el, { edge = false } = {}) {
    const chain = [];
    for (let cur = el; cur && cur.nodeType === 1; cur = cur.parentElement) chain.unshift(cur);
    const elRect = el.getBoundingClientRect();
    let bgs = [{ r: 0, g: 0, b: 0, a: 1 }];
    const overAll = (layer) => {
      if (layer.a <= 0) return;
      bgs = bgs.map((bg) => composite(layer, bg));
    };
    const splitBlackWhite = (k = 1) => {
      const w = Math.round(255 * k);
      bgs = [{ r: 0, g: 0, b: 0, a: 1 }, { r: w, g: w, b: w, a: 1 }];
    };
    for (let i = 0; i < chain.length; i++) {
      const node = chain[i];
      const cs = getComputedStyle(node);
      const op = parseFloat(cs.opacity);
      if (node.tagName === 'DIALOG' && node.open) {
        const bd = parseColor(getComputedStyle(node, '::backdrop').backgroundColor);
        if (bd.a > 0) overAll(bd);
      }
      if (cs.backgroundImage && /url\(/i.test(cs.backgroundImage) && !node.matches('.avatar, .default-portrait')) {
        splitBlackWhite();
      }
      const layerBg = parseColor(cs.backgroundColor);
      if (layerBg.a > 0) {
        overAll({ ...layerBg, a: layerBg.a * op });
      }
      const before = getComputedStyle(node, '::before');
      if (before.content && before.content !== 'none' && parseFloat(before.zIndex) < 0) {
        const bbg = parseColor(before.backgroundColor);
        const px = (v) => parseFloat(v) || 0;
        const reachesEdge = before.position !== 'absolute' ||
          (px(before.top) <= 0 && px(before.right) <= 0 && px(before.bottom) <= 0 && px(before.left) <= 0);
        if (bbg.a > 0) {
          if (edge && i === chain.length - 1 && !reachesEdge) {
            // Part of the ring paints beside the pseudo-element: test both.
            bgs = [...bgs, ...bgs.map((bg) => composite({ ...bbg, a: bbg.a * op }, bg))];
          } else overAll({ ...bbg, a: bbg.a * op });
        }
      }
      if (layerBg.a === 0 && cs.backgroundImage && cs.backgroundImage !== 'none' && /gradient\(/i.test(cs.backgroundImage) && !(cs.backgroundClip === 'text' || cs.webkitBackgroundClip === 'text')) {
        const matches = [...cs.backgroundImage.matchAll(/rgba?\([^)]+\)/gi)];
        if (matches.length) {
          const parsed = matches.map((m) => parseColor(m[0])).filter((c) => c.a > 0);
          if (parsed.length) {
            parsed.sort((a, b) => a.a - b.a);
            const g = parsed[0];
            overAll({ ...g, a: g.a * op });
          }
        }
      }
      // If node paints an image/video/poster child beneath chain[i + 1] and
      // overlapping el, test both black and white image pixels right at that layer.
      const imageCap = i + 1 < chain.length && hasPaintedImageLayerUnderneath(node, chain[i + 1], elRect);
      if (imageCap) splitBlackWhite(imageCap);
    }
    return bgs;
  }

  const openDialogs = [...document.querySelectorAll('dialog[open]')];
  const root = openDialogs[openDialogs.length - 1] || document.body;
  const roots = [root];
  for (const pop of document.querySelectorAll(':popover-open')) {
    if (!root.contains(pop)) roots.push(pop);
  }
  const toastStack = document.querySelector('.stream-toast-stack');
  if (toastStack && !root.contains(toastStack) && isEffectivelyVisible(toastStack)) roots.push(toastStack);

  const contrastFailures = [];
  const focusFailures = [];
  const colorSnapshots = new Map();

  const seen = new Set();
  const candidates = [];
  for (const r of roots) {
    if (isEffectivelyVisible(r)) { candidates.push(r); seen.add(r); }
    const w = document.createTreeWalker(r, NodeFilter.SHOW_ELEMENT);
    let n;
    while ((n = w.nextNode())) {
      if (!seen.has(n) && isEffectivelyVisible(n)) {
        seen.add(n);
        candidates.push(n);
      }
    }
  }

  let checkedText = 0;
  let checkedFocus = 0;

  // (a) Text contrast & (c) token-scoped colour snapshot
  for (const el of candidates) {
    const cs = getComputedStyle(el);
    const sel = selectorFor(el);

    if (!el.closest('.theme-sample, .starter-palettes')) {
      const isMediaBox = el.matches('.media-tile');
      const isMediaSurface = el.matches('.stream-picture, .stream-picture *, .voice-participant > .nm, .voice-participant > .nm *, .still-age, .still-age *, .tile-watch, .tile-watch *, .person-actions, .person-actions *, .spec-pill, .spec-pill *, .stream-stats-overlay, .stream-stats-overlay *, .stream-ended .mid, .stream-ended .mid *, .decode-state, .decode-state *, .gif-remove-btn, .gif-remove-btn *');
      const isAvatarEl = el.matches('.avatar, .avatar > span, .avatar > canvas, .avatar > .avatar-image, .default-portrait');
      const isLiveBadgeEl = el.matches('.badge, .occupant-live-tag, .occupant-live-tag > span, .tile-live-pill, .newline span, .stream-picture .live, .dock-live.is-active, .dock-live.is-active .vc-label, .dock-live.is-active svg.i, .dock-live.is-active svg.i use, .stream-toast .live-badge');
      const isRedInkEl = el.matches('.dock-leave, .dock-leave svg.i, .dock-leave svg.i use, .btn-danger, .btn-danger svg.i, .btn-danger svg.i use, #call-pill-leave, #call-pill-leave svg.i, #call-pill-leave svg.i use, .call-pill .ib.bad, .call-pill .ib.bad svg.i, .call-pill .ib.bad svg.i use');

      const snap = {
        color: cs.color,
        bg: parseColor(cs.backgroundColor).a > 0 ? cs.backgroundColor : null,
        borders: ['Top', 'Right', 'Bottom', 'Left']
          .filter((side) => parseFloat(cs['border' + side + 'Width']) > 0 && cs['border' + side + 'Style'] !== 'none' && parseColor(cs['border' + side + 'Color']).a > 0)
          .map((side) => [side, cs['border' + side + 'Color']]),
        outline: cs.outlineStyle !== 'none' && parseFloat(cs.outlineWidth) > 0 && parseColor(cs.outlineColor).a > 0 ? cs.outlineColor : null,
        fill: el instanceof SVGElement && !el.closest('svg:not(.i)') && cs.fill && cs.fill !== 'none' && !cs.fill.startsWith('url(') ? cs.fill : null,
        stroke: el instanceof SVGElement && !el.closest('svg:not(.i)') && cs.stroke && cs.stroke !== 'none' && !cs.stroke.startsWith('url(') ? cs.stroke : null,
        isMediaBox,
        isMediaSurface,
        isAvatarEl,
        isLiveBadgeEl,
        isRedInkEl,
        isSvgIcon: el instanceof SVGElement,
      };
      let key = sel;
      if (colorSnapshots.has(key)) {
        let idx = 2;
        while (colorSnapshots.has(key + '#' + idx)) idx++;
        key = key + '#' + idx;
      }
      colorSnapshots.set(key, snap);
    }

    if (isDisabled(el)) continue;

    const hasDirectText = [...el.childNodes].some((n) => n.nodeType === 3 && n.nodeValue.trim().length > 0);
    const isInputControl = el.matches('input:not([type=hidden]):not([type=checkbox]):not([type=radio]):not([type=range]):not([type=color]), textarea, select');
    if (!hasDirectText && !isInputControl) continue;

    const fs = parseFloat(cs.fontSize) || 14;
    const fw = parseInt(cs.fontWeight, 10) || (cs.fontWeight === 'bold' ? 700 : 400);
    const minRatio = (fs >= 24 || (fs >= 18.66 && fw >= 700)) ? 3.0 : 4.5;

    const fgRaw = parseColor(cs.color);
    const checkFg = (fgColor, labelSuffix = '') => {
      if (fgColor.a <= 0.01) return;
      checkedText++;
      const bgs = resolvePaintedBgs(el);
      let worst = Infinity, worstBg = bgs[0];
      for (const bg of bgs) {
        const effFg = fgColor.a < 0.999 ? composite(fgColor, bg) : fgColor;
        const r = contrast(effFg, bg);
        if (r < worst) { worst = r; worstBg = bg; }
      }
      if (worst + 0.005 < minRatio) {
        contrastFailures.push({
          selector: sel + labelSuffix,
          ratio: Number(worst.toFixed(2)),
          minRatio,
          fg: fmtColor(fgColor),
          bg: fmtColor(worstBg),
          fontSize: fs,
          fontWeight: fw,
          text: (el.textContent || el.value || el.placeholder || '').trim().slice(0, 48),
        });
      }
    };

    if (hasDirectText) {
      if ((cs.backgroundClip === 'text' || cs.webkitBackgroundClip === 'text') && fgRaw.a <= 0.01 && /gradient\(/i.test(cs.backgroundImage)) {
        const stops = [...cs.backgroundImage.matchAll(/rgba?\([^)]+\)/gi)].map((m) => parseColor(m[0])).filter((c) => c.a > 0);
        for (const stop of stops) checkFg(stop, '::shimmer');
      } else {
        checkFg(fgRaw);
      }
    } else if (el.matches('select, input, textarea') && (el.value || el.tagName === 'SELECT')) {
      checkFg(fgRaw);
    }
    if (el.matches('input, textarea') && !el.value && el.placeholder) {
      const ph = parseColor(getComputedStyle(el, '::placeholder').color);
      checkFg(ph, '::placeholder');
    }
  }

  // (b) Focus ring contrast across every visible enabled focusable control (no cap).
  if (checkFocus) {
    const prevActive = document.activeElement;
    const focusables = candidates.filter((el) =>
      !isDisabled(el) &&
      el.tabIndex >= 0 &&
      el.matches('button, a[href], input:not([type=hidden]), select, textarea, summary, [tabindex]:not([tabindex="-1"]), [role=radio], [role=button]') &&
      !el.matches('[data-settings] .hl-title, .hl-state-panel h3')
    );

    for (const el of focusables) {
      try { el.focus({ preventScroll: true, focusVisible: true }); } catch { el.focus({ preventScroll: true }); }
      if (document.activeElement !== el) continue;
      checkedFocus++;
      let ringTarget = el;
      let rcs = getComputedStyle(ringTarget);
      let hasOutline = rcs.outlineStyle !== 'none' && parseFloat(rcs.outlineWidth) > 0;
      if (!hasOutline) {
        const wrap = el.closest('.comp, .thread-comp, .search-box, .set-search, .pal-in, .filter-field, .theme-card, .density-choice label');
        if (wrap) {
          const wcs = getComputedStyle(wrap);
          if (wcs.outlineStyle !== 'none' && parseFloat(wcs.outlineWidth) > 0) {
            ringTarget = wrap;
            rcs = wcs;
            hasOutline = true;
          } else if (wrap.classList.contains('search-box')) {
            const bc = parseColor(wcs.borderTopColor);
            const bgList = resolvePaintedBgs(wrap.parentElement || document.body);
            const ratio = Math.min(...bgList.map((bg) => contrast(bc, bg)));
            if (ratio + 0.005 < 3.0) {
              focusFailures.push({ selector: selectorFor(el) + ' (focus border)', ratio: Number(ratio.toFixed(2)), minRatio: 3.0, ring: fmtColor(bc), surround: fmtColor(bgList[0]) });
            }
            continue;
          }
        }
      }
      if (!hasOutline) {
        if (el.classList.contains('splitter')) {
          const bg = parseColor(rcs.backgroundColor);
          const sur = resolvePaintedBgs(el.parentElement || document.body)[0];
          const ratio = contrast(bg, sur);
          if (ratio + 0.005 < 3.0) {
            focusFailures.push({ selector: selectorFor(el), ratio: Number(ratio.toFixed(2)), minRatio: 3.0, ring: fmtColor(bg), surround: fmtColor(sur) });
          }
          continue;
        }
        focusFailures.push({ selector: selectorFor(el), ratio: 0, minRatio: 3.0, ring: 'none', surround: 'no visible focus ring' });
        continue;
      }
      const ringColor = parseColor(rcs.outlineColor);
      const offset = parseFloat(rcs.outlineOffset) || 0;
      const bgNode = offset < 0 ? ringTarget : (ringTarget.parentElement || document.body);
      const bgs = resolvePaintedBgs(bgNode, { edge: offset < 0 });
      let worst = Infinity, worstBg = bgs[0];
      for (const bg of bgs) {
        const effRing = ringColor.a < 0.999 ? composite(ringColor, bg) : ringColor;
        const ratio = contrast(effRing, bg);
        if (ratio < worst) { worst = ratio; worstBg = bg; }
      }
      if (worst + 0.005 < 3.0) {
        focusFailures.push({
          selector: selectorFor(el) + (ringTarget !== el ? ' (via ' + selectorFor(ringTarget) + ')' : ''),
          ratio: Number(worst.toFixed(2)),
          minRatio: 3.0,
          ring: fmtColor(ringColor),
          surround: fmtColor(worstBg),
        });
      }
    }
    if (prevActive && prevActive !== document.body && typeof prevActive.focus === 'function') {
      try { prevActive.focus({ preventScroll: true }); } catch {}
    } else if (document.activeElement && document.activeElement !== document.body) {
      document.activeElement.blur();
    }
  }

  return {
    targetFailures,
    contrastFailures,
    focusFailures,
    snapshots: Object.fromEntries(colorSnapshots),
    tokens,
    checkedText,
    checkedFocus,
  };
}
`;

async function setTheme(b, id, tone) {
  await b.evaluate(`(() => {
    const input = document.querySelector('#theme-library input[value=' + ${JSON.stringify(id)} + ']');
    if (input) {
      input.checked = true;
      input.dispatchEvent(new Event('change', { bubbles: true }));
    } else {
      document.body.dataset.theme = ${JSON.stringify(id)};
      document.body.dataset.tone = ${JSON.stringify(tone)};
    }
  })()`);
  await b.evaluate('new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))');
}

const BLACK_POSTER_PNG = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=';
const WHITE_POSTER_PNG = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII=';

function parseCssRgba(str) {
  if (!str || str === 'none' || str === 'transparent') return null;
  let m = /^rgba?\(\s*([\d.]+)[,\s]+([\d.]+)[,\s]+([\d.]+)(?:[,/\s]+([\d.]+%?))?\s*\)$/i.exec(str.trim());
  if (m) {
    let a = 1;
    if (m[4] !== undefined) a = m[4].endsWith('%') ? parseFloat(m[4]) / 100 : parseFloat(m[4]);
    return { r: parseFloat(m[1]), g: parseFloat(m[2]), b: parseFloat(m[3]), a };
  }
  m = /^color\(srgb\s+([\d.]+)\s+([\d.]+)\s+([\d.]+)(?:\s*\/\s*([\d.]+%?))?\s*\)$/i.exec(str.trim());
  if (m) {
    let a = 1;
    if (m[4] !== undefined) a = m[4].endsWith('%') ? parseFloat(m[4]) / 100 : parseFloat(m[4]);
    return { r: parseFloat(m[1]) * 255, g: parseFloat(m[2]) * 255, b: parseFloat(m[3]) * 255, a };
  }
  return null;
}
function sameParsedColor(a, b) {
  return !!a && !!b &&
    Math.abs(a.r - b.r) <= 0.8 &&
    Math.abs(a.g - b.g) <= 0.8 &&
    Math.abs(a.b - b.b) <= 0.8 &&
    Math.abs(a.a - b.a) <= 0.015;
}
function inColorList(c, list) {
  return !!c && list.some((t) => sameParsedColor(c, t));
}

async function runAudit(b, stateName, sizeLabel, { requiredTargets = [], themes = activeThemes } = {}) {
  // Suppress CSS colour transitions during theme switching so getComputedStyle
  // reflects the target theme rather than an intermediate frame.
  await b.evaluate(`(() => {
    if (!document.getElementById('__theme_audit_no_tx')) {
      const st = document.createElement('style');
      st.id = '__theme_audit_no_tx';
      st.textContent = '*, *::before, *::after { transition: none !important; }';
      document.head.append(st);
    }
  })()`);
  // Activate keyboard focus-visible mode in Chromium before auditing focus rings.
  await b.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Shift', code: 'ShiftLeft', windowsVirtualKeyCode: 16 });
  await b.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Shift', code: 'ShiftLeft', windowsVirtualKeyCode: 16 });

  const perTheme = {};
  const failures = [];
  let textCount = 0;
  let focusCount = 0;
  for (const [id, tone] of themes) {
    await setTheme(b, id, tone);
    const res = await b.evaluate(`(${IN_PAGE_AUDIT_FN})({ checkFocus: true, requiredTargets: ${JSON.stringify(requiredTargets)} })`);
    perTheme[id] = res;
    textCount += res.checkedText;
    focusCount += res.checkedFocus;
    for (const missing of res.targetFailures) {
      failures.push(`[target]   theme=${id} state=${stateName}@${sizeLabel} target not visible in viewport: ${missing}`);
    }
    for (const f of res.contrastFailures) {
      failures.push(`[contrast] theme=${id} state=${stateName}@${sizeLabel} selector=${f.selector} ratio=${f.ratio}:1 (need ${f.minRatio}:1, fg=${f.fg} bg=${f.bg}, "${f.text}")`);
    }
    for (const f of res.focusFailures) {
      failures.push(`[focus]    theme=${id} state=${stateName}@${sizeLabel} selector=${f.selector} ratio=${f.ratio}:1 (need ${f.minRatio}:1, ring=${f.ring} surround=${f.surround})`);
    }
  }

  // (c) Diff computed colours between Dark and Light using property- and token-scoped exemptions only.
  if (perTheme.dark && perTheme.light) {
    const dSnap = perTheme.dark.snapshots;
    const lSnap = perTheme.light.snapshots;
    const cSnap = perTheme.contrast?.snapshots;
    const dTokens = perTheme.dark.tokens;
    const cTokens = perTheme.contrast?.tokens;
    for (const [sel, d] of Object.entries(dSnap)) {
      const l = lSnap[sel];
      if (!l) continue;
      const c = cSnap?.[sel];
      const isAllowedShared = (prop, dvStr, cvStr) => {
        const dv = parseCssRgba(dvStr);
        const cv = cvStr ? parseCssRgba(cvStr) : null;
        if (!dv) return false;
        if (d.isMediaBox) {
          if (prop === 'backgroundColor' && sameParsedColor(dv, dTokens.mediaBg)) return true;
          if (prop === 'outlineColor' && sameParsedColor(dv, dTokens.mediaFocus)) return true;
        }
        if (d.isMediaSurface) {
          if (prop === 'backgroundColor' && inColorList(dv, dTokens.mediaBgTokens)) return true;
          if ((prop.startsWith('border') || prop === 'outlineColor') && inColorList(dv, dTokens.mediaLineTokens)) return true;
          if ((prop === 'color' || prop === 'fill' || prop === 'stroke') && inColorList(dv, dTokens.mediaTextTokens)) return true;
        }
        if (d.isAvatarEl) {
          if (prop === 'backgroundColor' && inColorList(dv, dTokens.avatarBgs)) return true;
          if ((prop === 'color' || prop === 'fill' || prop === 'stroke') && sameParsedColor(dv, dTokens.avatarFg)) return true;
        }
        if (d.isLiveBadgeEl) {
          if (prop === 'backgroundColor' && !d.isSvgIcon && sameParsedColor(dv, dTokens.live) &&
              (!cTokens || (sameParsedColor(cv, cTokens.live) && !sameParsedColor(dv, cv)))) {
            return true;
          }
          if ((prop === 'color' || prop === 'fill' || prop === 'stroke') && sameParsedColor(dv, dTokens.liveInk)) {
            return true;
          }
        }
        if (d.isRedInkEl) {
          if ((prop === 'color' || prop === 'fill' || prop === 'stroke') && sameParsedColor(dv, dTokens.redInk) &&
              (!cTokens || (sameParsedColor(cv, cTokens.redInk) && !sameParsedColor(dv, cv)))) {
            return true;
          }
        }
        return false;
      };
      const checkProp = (prop, dv, lv, cv) => {
        if (!dv || !lv || dv !== lv) return;
        if (isAllowedShared(prop, dv, cv)) return;
        failures.push(`[token]    theme=dark/light state=${stateName}@${sizeLabel} selector=${sel} prop=${prop} unchanged=${dv} (not produced by a varying theme token)`);
      };
      checkProp('color', d.color, l.color, c?.color);
      if (d.bg && l.bg) checkProp('backgroundColor', d.bg, l.bg, c?.bg);
      for (const [side, dv] of d.borders) {
        const lv = l.borders.find(([s]) => s === side)?.[1];
        const cv = c?.borders.find(([s]) => s === side)?.[1];
        checkProp('border' + side + 'Color', dv, lv, cv);
      }
      if (d.outline && l.outline) checkProp('outlineColor', d.outline, l.outline, c?.outline);
      if (d.fill && l.fill) checkProp('fill', d.fill, l.fill, c?.fill);
      if (d.stroke && l.stroke) checkProp('stroke', d.stroke, l.stroke, c?.stroke);
    }
  }
  return { failures, textCount, focusCount };
}

// Helper setups for the required states.
async function openSignedIn(h, size) {
  const b = await launchBrowser({ label: 'themes', disableGpu: true });
  await viewport(b, size);
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: 'document.hasFocus = () => false;' });
  await b.send('Page.addScriptToEvaluateOnNewDocument', {
    source: `Object.defineProperty(navigator.mediaDevices,'getUserMedia',{value:async()=>{
      if(window.denyShotMic) throw new DOMException('Denied','NotAllowedError');
      const c=new AudioContext(),o=c.createOscillator(),g=c.createGain(),d=c.createMediaStreamDestination();
      g.gain.value=0;o.connect(g);g.connect(d);o.start();window.shotMic=d.stream;return window.shotMic;}});`,
  });
  await b.navigate(h.signInUrl('jamie'));
  const app = makeDriver(b, h);
  await app.ready();
  return { b, app };
}

const STANDARD_STATES = [
  {
    name: 'chat',
    sizes: [[1440, 900], [390, 844]],
    targets: (size) => ['#message', '#feed .post .avatar.is-clickable', ...(size[0] >= 1440 ? ['#feed .hovbar'] : [])],
    async setup(app, size) {
      await app.eval(`(() => { const m = document.querySelector('#message'); m.value = 'sounds good, I’ll bring the \`1440p120\` preset'; m.dispatchEvent(new Event('input')); })()`);
      if (size[0] >= 1440) {
        await app.hover("[...document.querySelectorAll('#feed .post')].find((p) => p.textContent.includes('config that fixed'))");
      }
    },
  },
  {
    name: 'thread-pane',
    sizes: [[1440, 900], [390, 844]],
    targets: () => ['#thread-pane', '#thread-list .post-text'],
    async setup(app) {
      await app.waitFor('thread row', "!!document.querySelector('#feed .thr')");
      await app.eval("document.querySelector('#feed .thr').scrollIntoView({ block: 'center' })");
      await app.click('#feed .thr');
      await app.waitFor('thread pane', "!document.querySelector('#thread-pane').hidden && document.querySelectorAll('#thread-list .post').length >= 3");
    },
  },
  {
    name: 'search',
    sizes: [[1440, 900], [390, 844]],
    targets: (size) => ['#search-pane .rcard', '#search-pane mark', ...(size[0] >= 1440 ? ['#search-ctxbar', '#feed .post.is-jumped code'] : [])],
    async setup(app, size) {
      if (!app.h.searchSeeded) {
        app.h.searchSeeded = true;
        const say = (ch, body, n) => app.h.api('jules', 'history', { op: 'send_message', channel_id: app.h.channels[ch], client_message_id: 'themes-search-' + n, body, upload_ids: [] });
        const fence = '```';
        await say('devBuilds', ['frame pacing fix for the stutter landed in 1.4.1:', fence + 'toml', '[capture]', 'pacing = "vsync"', fence].join('\n'), 1);
        await say('general', ['the stutter is the browser capture path, logs:', fence + 'text', 'capture: browser', fence].join('\n'), 2);
      }
      const input = "document.querySelector('#search-input')";
      const type = (text) => app.eval(`(() => { const i = ${input}; i.focus(); i.value = ${JSON.stringify(text)}; i.setSelectionRange(i.value.length, i.value.length); i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
      const press = (key) => app.eval(`${input}.dispatchEvent(new KeyboardEvent('keydown', { key: ${JSON.stringify(key)}, bubbles: true, cancelable: true })); void 0`);
      await app.eval("document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', ctrlKey: true, bubbles: true, cancelable: true })); void 0");
      await app.waitFor('search open', "document.body.dataset.search === 'open'");
      await type('stutter');
      await app.waitFor('results', "[...document.querySelectorAll('#search-pane .rcard')].some((c) => c.querySelector('mark'))");
      if (size[0] >= 1440) {
        await press('ArrowDown');
        await app.waitFor('result shown', "!document.querySelector('#search-ctxbar').hidden && !!document.querySelector('#feed .post.is-jumped')");
        // The jump highlight ends after 2.4 s: hold it while nine themes are read.
        await app.eval("clearTimeout(document.querySelector('#feed .post.is-jumped').jumpTimer)");
      }
    },
  },
  {
    name: 'palette',
    sizes: [[1440, 900], [390, 844]],
    targets: () => ['#palette-input', '#palette [role=option] mark'],
    async setup(app) {
      const b = app.browser;
      await app.eval("document.querySelector('#message').focus()");
      await b.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', modifiers: 2, key: 'k', code: 'KeyK', windowsVirtualKeyCode: 75, nativeVirtualKeyCode: 75 });
      await b.send('Input.dispatchKeyEvent', { type: 'keyUp', modifiers: 2, key: 'k', code: 'KeyK', windowsVirtualKeyCode: 75, nativeVirtualKeyCode: 75 });
      await app.waitFor('palette open', "document.querySelector('#palette')?.open");
      await b.send('Input.insertText', { text: 'lo' });
      await app.waitFor('palette results', "document.querySelectorAll('#palette [role=option] mark').length > 0");
    },
    async extra(app, sizeLabel) {
      // Also test the unmatched empty-results query state (no highlighted option)
      // so #palette-input focus ring is proven independent of row selection.
      await app.eval(`(() => { const i = document.querySelector('#palette-input'); i.focus(); i.value = 'zzzznomatch'; i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
      await app.waitFor('palette empty state', "document.querySelectorAll('#palette [role=option]').length === 0 && !document.querySelector('#palette-empty')?.hidden");
      return runAudit(app.browser, 'palette-empty', sizeLabel, { requiredTargets: ['#palette-input', '#palette-empty'] });
    },
  },
  {
    name: 'settings-appearance',
    sizes: [[1440, 900], [390, 844]],
    targets: (size) => ['#theme-library .theme-card', '#theme-library .theme-sample', ...(size[0] >= 1440 ? ['#settings-search'] : [])],
    async setup(app) {
      await app.click('#open-settings');
      await app.click('[data-page=appearance]');
      await app.waitFor('appearance', "document.querySelector('#settings-editor')?.open && document.querySelectorAll('#theme-library .theme-card').length >= 10");
    },
  },
  {
    name: 'settings-server',
    sizes: [[1440, 900], [390, 844]],
    targets: () => ['#server-name-input'],
    async setup(app) {
      await app.click('#open-settings');
      await app.click('[data-page=health]');
      await app.waitFor('server overview', "document.querySelector('#settings-editor')?.open && !!document.querySelector('#server-name-input')?.checkVisibility()");
    },
  },
  {
    name: 'settings-toast',
    sizes: [[1440, 900], [390, 844]],
    targets: () => ['#settings-toast'],
    async setup(app) {
      await app.click('#open-settings');
      await app.click('[data-page=media]');
      await app.waitFor('settings media', "document.querySelector('#settings-editor')?.open");
      await app.click('#prefs-ns input[value=off]');
      await app.click('#prefs-ns input[value=standard]');
      await app.waitFor('toast', "!document.querySelector('#settings-toast').hidden");
    },
  },
  {
    name: 'error-srvsave',
    sizes: [[1440, 900], [390, 844]],
    targets: () => ['#server-profile-status'],
    async setup(app) {
      await app.eval(`(() => { const real = window.fetch; window.fetch = async (url, init) => {
        if (String(url).includes('/api/v1/request') && /set_server_profile/.test(String(init?.body))) return new Response(JSON.stringify({ ok: false, error: 'forbidden' }), { status: 200, headers: { 'content-type': 'application/json' } });
        return real(url, init); }; })()`);
      await app.click('#open-settings');
      await app.click('[data-page=health]');
      await app.eval(`(() => { const i = document.querySelector('#server-name-input'); i.value = 'After Hours Club'; i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
      await app.click('#server-profile-save');
      await app.waitFor('refused', "document.querySelector('#server-profile-status')?.dataset.state === 'error' && !!document.querySelector('#server-profile-form .sst-actions button')");
    },
  },
  {
    name: 'health',
    sizes: [[1440, 900], [390, 844]],
    targets: () => ['.hl-plot .hl-peak'],
    async setup(app) {
      await app.click('#open-settings');
      await app.click('[data-page=health]');
      await app.waitFor('health ready', "document.querySelector('.health-view')?.dataset.health === 'ready' && !!document.querySelector('.hl-plot .hl-peak')");
      // W225: the chart sits in Details, closed at first.
      await app.click('#health-advanced > summary');
      await app.waitFor('chart shown', "!!document.querySelector('.hl-plot .hl-peak')?.checkVisibility()");
      await app.eval("document.querySelector('.hl-plot .hl-peak')?.scrollIntoView({ block: 'center' })");
    },
  },
  {
    name: 'phone-drawer',
    sizes: [[390, 844]],
    targets: () => ['#channels .channel-badge'],
    async setup(app) {
      await app.click('#nav-toggle');
      await app.waitFor('drawer open', "document.body.dataset.navOpen === 'true' && !!document.querySelector('#channels .channel-badge')");
    },
  },
];

const STREAMING_STATES = [
  {
    name: 'voice-stream',
    sizes: [[1440, 900], [390, 844]],
    targets: () => ['.media-tile video', '.stream-stop', '.spec-pill', '.dockbar .dock-leave', '.stream-stats-overlay', '.stream-stats-overlay .kv b.g'],
    async setup(app, size) {
      await app.joinVoice('lounge');
      await app.waitFor('Mara stream offer', "!!document.querySelector('.voice-stage .share-offer [data-action=watch-stream]')");
      await app.click('.voice-stage .share-offer [data-action=watch-stream]');
      await app.waitFor('stream playing', "[...document.querySelectorAll('.media-tile video')].some(v => v.videoWidth > 0 && v.getVideoPlaybackQuality().totalVideoFrames > 10)", 40000);
      await app.click(size[0] >= 700 ? '[data-stream-action=stats]' : '.spec-pill');
      await app.waitFor('stream stats open', "!!document.querySelector('.stream-stats-overlay')?.checkVisibility() && /fps/.test(document.querySelector('.stream-stats-overlay .kv')?.textContent || '')");
    },
  },
  {
    name: 'golive',
    sizes: [[1440, 900], [390, 844]],
    // W239: the picker holds sources and the warning; quality moved to Change.
    targets: () => ['.capture-source', '.grant-warning'],
    async setup(app) {
      await app.eval("if (!document.querySelector('#share-details-on').checked) document.querySelector('#share-details-on').click()");
      await streamingShot(app, 'golive');
      await app.eval("document.querySelector('.grant-warning').scrollIntoView({ block: 'nearest' })");
    },
    async extra(app, sizeLabel) {
      await app.click('.capture-source[data-id="2"]');
      await app.waitFor('publisher', "document.querySelector('.sender-tile')?.textContent.includes('Code editor')");
      await app.click('.dockbar .dock-live');
      await app.click('.sharing-menu:popover-open [data-control=chart]');
      await app.waitFor('quality presets', "!!document.querySelector('.stream-sheet .share-presets')?.checkVisibility()");
      // Frame the presets and the action together on narrow screens.
      await app.eval("document.querySelector('.stream-sheet .submit').scrollIntoView({ block: 'nearest' })");
      return runAudit(app.browser, 'golive-quality', sizeLabel, { requiredTargets: ['.share-presets', '.stream-sheet .submit'] });
    },
  },
  {
    name: 'stream-decode',
    scene: 'decode-none',
    sizes: [[1440, 900], [390, 844]],
    targets: () => ['.decode-state', '.decode-state > span', '.decode-state .why', '.decode-state .back'],
    async setup(app) {
      await streamingShot(app, 'decode-none');
      await app.eval(`(() => { const v = document.querySelector('.stream-picture > video'); if (v) v.poster = ${JSON.stringify(BLACK_POSTER_PNG)}; })()`);
    },
    async extra(app, sizeLabel) {
      // Paint a bright white poster under .decode-state as in Sol's probe and re-audit.
      await app.eval(`(() => { const v = document.querySelector('.stream-picture > video'); if (v) v.poster = ${JSON.stringify(WHITE_POSTER_PNG)}; })()`);
      await wait(120);
      return runAudit(app.browser, 'stream-decode-white-poster', sizeLabel, {
        requiredTargets: ['.decode-state', '.decode-state > span', '.decode-state .why', '.decode-state .back'],
      });
    },
  },
  {
    name: 'stream-toasts',
    scene: 'join',
    sizes: [[1440, 900], [390, 844]],
    targets: (size) => ['.call-state [data-action=mic-help]', ...(size[0] >= 1440 ? ['.stream-toast[data-kind=grant]'] : [])],
    async setup(app, size) {
      await streamingShot(app, size[0] >= 1440 ? 'toasts' : 'mic-toast');
    },
  },
];

// A browser closed while in voice keeps the call on that "device" at the
// host, and the next browser cannot join: leave first.
async function leaveAndClose(b) {
  await b.evaluate("document.querySelector('[data-action=leave-voice]')?.click()").catch(() => {});
  await wait(500);
  await b.close().catch(() => {});
}

async function runBatch(states, harnessOpts) {
  const h = await startDevUi({ port: 0, seed: 'demo', sessionFile: false, binary, log: () => {}, ...harnessOpts });
  if (harnessOpts.fixture === 'streaming') {
    h.watchFixtureShare = () => watchFixtureShare(h);
  }
  const allFailures = [];
  let checks = 0;
  let totalText = 0;
  let totalFocus = 0;
  try {
    for (const st of states) {
      if (onlyStates && !onlyStates.has(st.name)) continue;
      for (const size of st.sizes) {
        const sizeLabel = size.join('x');
        h.voiceScene = st.scene ?? null;
        const { b, app } = await openSignedIn(h, size);
        try {
          await st.setup(app, size);
          await wait(200);
          const targets = st.targets ? st.targets(size) : [];
          const res = await runAudit(b, st.name, sizeLabel, { requiredTargets: targets });
          checks += activeThemes.length;
          totalText += res.textCount;
          totalFocus += res.focusCount;
          if (st.extra) {
            const extraRes = await st.extra(app, sizeLabel);
            res.failures.push(...extraRes.failures);
            checks += activeThemes.length;
            totalText += extraRes.textCount;
            totalFocus += extraRes.focusCount;
          }
          if (res.failures.length) {
            allFailures.push(...res.failures);
            console.log(`FAIL ${st.name}@${sizeLabel} (${res.failures.length} issue(s))`);
            for (const f of res.failures) console.log('  ' + f);
          } else {
            console.log(`ok   ${st.name}@${sizeLabel} (${activeThemes.length} themes, ${res.textCount} text, ${res.focusCount} focus)`);
          }
        } finally {
          await b.evaluate("document.querySelector('[data-action=share-screen][aria-pressed=true]')?.click();document.querySelector('.sharing-menu:popover-open .danger')?.click()").catch(() => {});
          await leaveAndClose(b);
        }
      }
    }
  } finally {
    await h.close();
  }
  return { failures: allFailures, checks, totalText, totalFocus };
}

async function runInvite() {
  if (onlyStates && !onlyStates.has('invite')) return { failures: [], checks: 0, totalText: 0, totalFocus: 0 };
  const h = await startDevUi({ port: 0, seed: 'demo', inviteFixture: true, voice: false, sessionFile: false, binary, log: () => {} });
  const failures = [];
  let checks = 0;
  let totalText = 0;
  let totalFocus = 0;
  try {
    for (const size of [[1440, 900], [390, 844]]) {
      const sizeLabel = size.join('x');
      const b = await launchBrowser({ label: 'themes-invite', disableGpu: true });
      try {
        await viewport(b, size);
        await b.navigate(h.origin + '/client/#' + h.pin + '.' + h.fixtureInvite);
        const app = makeDriver(b, h);
        await app.waitFor('invite card', "document.querySelector('#inv-card')?.dataset.state === 'valid' && document.fonts.status === 'loaded'");
        // The folded parts are audited too: the details and the pictures.
        await b.evaluate("document.querySelector('#inv-info').click(); document.querySelector('#inv-face').click()");
        await wait(200);
        const res = await runAudit(b, 'invite', sizeLabel, { requiredTargets: ['#inv-card'] });
        checks += activeThemes.length;
        totalText += res.textCount;
        totalFocus += res.focusCount;
        if (res.failures.length) {
          failures.push(...res.failures);
          console.log(`FAIL invite@${sizeLabel} (${res.failures.length} issue(s))`);
        } else {
          console.log(`ok   invite@${sizeLabel} (${activeThemes.length} themes, ${res.textCount} text, ${res.focusCount} focus)`);
        }
      } finally {
        await b.close().catch(() => {});
      }
    }
  } finally {
    await h.close();
  }
  return { failures, checks, totalText, totalFocus };
}

async function runMutationSelfTests() {
  const probeThemes = BUILT_IN_THEMES.filter(([id]) => id === 'dark' || id === 'light' || id === 'contrast');
  const injectAndAudit = async (b, stateName, css, requiredTargets, size = '1440x900') => {
    await b.evaluate(`(() => {
      const st = document.createElement('style');
      st.id = '__wp15_self_test_mut';
      st.textContent = ${JSON.stringify(css)};
      document.head.append(st);
    })()`);
    try {
      return await runAudit(b, stateName, size, { requiredTargets, themes: probeThemes });
    } finally {
      await b.evaluate("document.getElementById('__wp15_self_test_mut')?.remove()").catch(() => {});
    }
  };

  // Mutation 1: raw #ff00ff chat-avatar border
  const hChat = await startDevUi({ port: 0, seed: 'demo', fixture: 'threads', voice: false, sessionFile: false, binary, log: () => {} });
  try {
    const { b, app } = await openSignedIn(hChat, [1440, 900]);
    try {
      await STANDARD_STATES[0].setup(app, [1440, 900]);
      await wait(120);
      const res = await injectAndAudit(b, 'mut-avatar-border', '#feed .post > .avatar { border: 2px solid #ff00ff !important; }', ['#feed .post .avatar']);
      const caught = res.failures.filter((f) => f.includes('[token]') && f.includes('avatar') && f.includes('border'));
      assert.ok(caught.length > 0, 'Self-test failed: raw #ff00ff avatar border was not rejected! Output: ' + JSON.stringify(res.failures));
      console.log(`self-test raw #ff00ff avatar border -> failed audit as expected (${caught.length} token failure(s))`);
    } finally {
      await b.close().catch(() => {});
    }
  } finally {
    await hChat.close();
  }

  // Mutation 2 & 3: raw #102040 Stop watching background, and bright-poster decoder 0.72 + #b4b4bc contrast
  const hStream = await startDevUi({ port: 0, seed: 'demo', fixture: 'streaming', voice: true, sessionFile: false, binary, log: () => {} });
  try {
    const { b: bVoice, app: appVoice } = await openSignedIn(hStream, [1440, 900]);
    try {
      await STREAMING_STATES[0].setup(appVoice, [1440, 900]);
      await wait(120);
      const res = await injectAndAudit(bVoice, 'mut-stop-bg', '.stream-stop { background: #102040 !important; }', ['.stream-stop']);
      const caught = res.failures.filter((f) => f.includes('[token]') && f.includes('stream-stop') && f.includes('backgroundColor'));
      assert.ok(caught.length > 0, 'Self-test failed: raw #102040 Stop watching background was not rejected! Output: ' + JSON.stringify(res.failures));
      console.log(`self-test raw #102040 Stop watching background -> failed audit as expected (${caught.length} token failure(s))`);
    } finally {
      await leaveAndClose(bVoice);
    }

    // Mutation 4: the phone quality chip's glass back at inset:10px 0 while
    // focused, so the ring's top and bottom paint on the bare (white) picture.
    const { b: bPhone, app: appPhone } = await openSignedIn(hStream, [390, 844]);
    try {
      await STREAMING_STATES[0].setup(appPhone, [390, 844]);
      await wait(120);
      const res = await injectAndAudit(bPhone, 'mut-phone-chip-ring', 'body[data-layout="phone"] .stream-picture .glass.spec-pill:focus-visible::before { inset: 10px 0 !important; }', ['.spec-pill'], '390x844');
      const caught = res.failures.filter((f) => f.includes('[focus]') && f.includes('div.ov.tr') && f.includes('button.glass'));
      assert.ok(caught.length > 0, 'Self-test failed: phone chip ring beside its glass was not rejected! Output: ' + JSON.stringify(res.failures));
      console.log(`self-test phone chip ring beside its glass -> failed audit as expected (${caught.length} focus failure(s))`);
    } finally {
      await leaveAndClose(bPhone);
    }

    hStream.voiceScene = 'decode-none';
    const { b: bDecode, app: appDecode } = await openSignedIn(hStream, [1440, 900]);
    try {
      await STREAMING_STATES[2].setup(appDecode, [1440, 900]);
      await appDecode.eval(`(() => { const v = document.querySelector('.stream-picture > video'); if (v) v.poster = ${JSON.stringify(WHITE_POSTER_PNG)}; })()`);
      await wait(120);
      const res = await injectAndAudit(bDecode, 'mut-decode-poster', '.decode-state { background: rgba(8, 8, 10, 0.72) !important; } .decode-state > span { color: #b4b4bc !important; }', ['.decode-state > span']);
      const caught = res.failures.filter((f) => f.includes('[contrast]') && f.includes('decode-state'));
      assert.ok(caught.length > 0, 'Self-test failed: bright-poster 4.09:1 decode guidance was not rejected! Output: ' + JSON.stringify(res.failures));
      console.log(`self-test bright-poster decode guidance (4.09:1) -> failed audit as expected (${caught.length} contrast failure(s))`);
    } finally {
      await leaveAndClose(bDecode);
    }
  } finally {
    await hStream.close();
  }
}

installCleanup();

if (selfTestOnly) {
  await runMutationSelfTests();
} else {
  const totalFailures = [];
  let totalChecks = 0;
  let totalText = 0;
  let totalFocus = 0;

  for (const runner of [
    () => runBatch(STANDARD_STATES, { fixture: 'threads', voice: false }),
    () => runBatch(STREAMING_STATES, { fixture: 'streaming', voice: true }),
    () => runInvite(),
  ]) {
    const { failures, checks, totalText: t, totalFocus: f } = await runner();
    totalFailures.push(...failures);
    totalChecks += checks;
    totalText += t;
    totalFocus += f;
  }

  if (!onlyStates && !requestedThemes) {
    await runMutationSelfTests();
  }

  if (totalFailures.length) {
    console.error(`\n${totalFailures.length} theme audit failure(s) across ${totalChecks} state×theme checks (${totalText} text, ${totalFocus} focus):`);
    for (const line of totalFailures) console.error('  ' + line);
    process.exitCode = 1;
  } else {
    console.log(`\nAll ${totalChecks} rendered state×theme checks passed (${totalText} text checks, ${totalFocus} focus checks).`);
  }
}
