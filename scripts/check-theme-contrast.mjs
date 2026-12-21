// Assert WCAG contrast for every built-in theme and for custom themes.
//
//   node scripts/check-theme-contrast.mjs [--verbose]
//
// Built-in themes are read from src/browser/tokens.css: every block whose
// selector has [data-theme="<id>"]. Custom themes run the client's own
// derivation (src/browser/palette.js) over the editor's presets, edge cases
// and a seeded sweep of random canvas/accent pairs. Translucent tokens are
// painted over the surface they sit on before measuring. Exit code 1 on any
// failure.
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const BROWSER = path.join(ROOT, 'src', 'browser');
const verbose = process.argv.includes('--verbose');

const context = {};
vm.createContext(context);
vm.runInContext(fs.readFileSync(path.join(BROWSER, 'palette.js'), 'utf8'), context, { filename: 'palette.js' });
const { contrast, composite, derive } = context.NoisePalette;

// ------------------------------------------------------------ token sources
const COLOUR_TOKENS = [
  'bg0', 'bg1', 'bg2', 'bg3', 'bg4', 'bg5', 'line', 'line2', 'line3', 'fg', 'fg2', 'fg3', 'fg4', 'txt',
  'live', 'live-ink', 'live-soft', 'amber', 'amber-ink', 'amber-soft', 'amber-line',
  'green', 'green-soft', 'green-line', 'red', 'red-ink', 'red-soft', 'red-line', 'blue', 'blue-soft',
  'focus', 'mention', 'mention-bg', 'mention-row', 'scrim', 'shadow-1', 'shadow-2', 'shadow-3', 'wordmark-filter',
];

function readThemes() {
  const css = fs.readFileSync(path.join(BROWSER, 'tokens.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  const themes = new Map();
  let shared = {};
  for (const [, selector, body] of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    const decls = Object.fromEntries([...body.matchAll(/--([\w-]+)\s*:\s*([^;]+);/g)].map(([, k, v]) => [k, v.trim()]));
    const ids = [...selector.matchAll(/\[data-theme="([\w-]+)"\]/g)].map((m) => m[1]);
    if (ids.length) for (const id of ids) themes.set(id, { ...(themes.get(id) || {}), ...decls });
    else if (selector.trim() === ':root' && decls['media-bg']) shared = decls;
  }
  return { themes, shared };
}

// ------------------------------------------------------------ the checks
// [label, foreground token, surface (array = layers, topmost first), minimum]
function pairs(t, shared) {
  const out = [];
  const text = (fg, bgs, label) => bgs.forEach((bg) => out.push([label ?? 'text', fg, bg, 4.5]));
  const bg = (n) => Array.from({ length: n + 1 }, (_, i) => 'bg' + i);
  text('fg', bg(5));
  text('fg2', bg(4));
  text('fg3', bg(3));
  text('txt', ['bg2', 'bg3']);
  text('amber', bg(3), 'accent text');
  text('amber', [['amber-soft', 'bg1'], ['amber-soft', 'bg3']], 'accent on accent-soft');
  text('amber-ink', ['amber'], 'accent ink on accent');
  text('live-ink', ['live'], 'live badge');
  text('mention', [['mention-bg', 'mention-row', 'bg2']], 'mention');
  text('green', bg(3), 'status text');
  text('red', bg(3), 'status text');
  text('red', [['red-soft', 'bg1'], ['red-soft', 'bg3']], 'danger on danger-soft');
  text('blue', ['bg2', 'bg3'], 'link');
  // Text chat (work package 3): code colouring on the code surface, and
  // message text on the mention and jump highlights.
  text('txt', ['bg0'], 'code');
  text('amber', ['bg0'], 'code keyword');
  text('green', ['bg0'], 'code string');
  text('blue', ['bg0'], 'code number');
  text('txt', [['mention-row', 'bg2'], ['blue-soft', 'bg2']], 'highlighted message');
  text('blue', [['mention-row', 'bg2']], 'link in a mention');
  // Unread and notifications (work package 4): the muted label and the menu
  // footer are fg3 (above), the mention count live-ink on live (above); the
  // checked level's tick is an accent glyph on the selected row (bg4).
  out.push(['checked menu tick', 'amber', 'bg4', 3]);
  // Work package 9: the palette's selected row (bg4) keeps its matched
  // letters in the accent and its meta in fg3; the keybind warning is fg /
  // fg2 on the accent wash over the settings surface.
  text('amber', ['bg4'], 'palette match on the selected row');
  text('fg3', ['bg4'], 'palette meta on the selected row');
  text('fg', [['amber-soft', 'bg2']], 'keybind warning title');
  text('fg2', [['amber-soft', 'bg2']], 'keybind warning text');
  text('amber', ['bg2'], 'global scope chip');
  // Message search (work package 5): a matched word (mark) on a result card
  // (bg2, the shown one bg3), and the feed's context bar. The card's name,
  // time, channel group and "In view" are fg, fg3 and blue on bg1-bg3 (above).
  text('fg', [['amber-soft', 'bg2'], ['amber-soft', 'bg3']], 'search match');
  text('fg2', [['blue-soft', 'bg2']], 'search context bar');
  // Phone (work package 13): the call chip in the header (on the chat's
  // bg2) with its green level bars; the stream speaker's pressed Listen is
  // accent on accent-soft over the popover's bg3 (above).
  text('fg', [['green-soft', 'bg2']], 'call chip');
  out.push(['call chip bars', 'green', ['green-soft', 'bg2'], 3]);
  // A queued (pending) message's text, in the feed and the room chat pane.
  text('msg-pending', ['bg1', 'bg2'], 'pending message');
  // Focus rings, against the surfaces they are actually drawn on (WCAG 1.4.11 / 2.4.13, 3:1).
  // Inset rings (outline-offset -2px) sit on the control's own fill: transparent
  // controls on bg0-bg3, chrome buttons on bg4 and bg5 (hover / pressed), toggles
  // on accent-soft, danger buttons on red-soft.
  for (const b of bg(5)) out.push(['focus ring (inset)', 'focus', b, 3]);
  for (const b of ['bg1', 'bg3', 'bg4']) out.push(['focus ring (inset)', 'focus', ['amber-soft', b], 3]);
  for (const b of ['bg1', 'bg3']) out.push(['focus ring (inset)', 'focus', ['red-soft', b], 3]);
  // The composer ring (outline-offset -1px over its border): bg3 inside, bg2 outside.
  for (const b of ['bg2', 'bg3']) out.push(['focus ring (composer)', 'focus', b, 3]);
  // Accent-filled controls draw the ring 2px outside, on the surface around them:
  // Send on the composer (bg3), Join and dialog/settings submits on bg2, popovers on bg3.
  for (const b of ['bg1', 'bg2', 'bg3']) out.push(['focus ring (offset)', 'focus', b, 3]);
  out.push(['danger glyph', 'red-ink', 'red', 3]);
  // Server health (work package 12, health.css): the status pills on the
  // dialog surface (bg2), commands on the code surface (txt on bg0, above),
  // the chart's tooltip (fg on bg4, above), and the chart's marks against
  // its card (bg1): the line and peak (green), the budget (amber), and the
  // crosshair hairline (line3) as graphics at 3:1.
  text('fg', [['green-soft', 'bg2']], 'text on status-soft');
  out.push(['status glyph on status-soft', 'green', ['green-soft', 'bg2'], 3]);
  text('amber', [['amber-soft', 'bg2']], 'accent on accent-soft');
  for (const mark of ['green', 'amber']) out.push(['health chart mark', mark, 'bg1', 3]);
  const values = { ...shared, ...t };
  // Gradient themes (live.css, "Gradient themes"): text over the brightest
  // point of each wash colour, through the tint of each surface it sits on.
  if (values['wash-a']) {
    const tint = (colour, mix) => {
      const [r, g, b] = [1, 3, 5].map((i) => parseInt(values[colour].slice(i, i + 2), 16));
      return `rgba(${r}, ${g}, ${b}, ${parseFloat(values[mix]) / 100})`;
    };
    const pane = tint('bg0', 'wash-pane-mix');
    for (const wash of ['wash-a', 'wash-b']) {
      const peak = tint(wash, wash + '-mix');
      const where = {
        conversation: [tint('bg0', 'wash-chat-mix'), peak, 'bg2'],
        rail: [tint('bg0', 'wash-rail-mix'), peak, 'bg2'],
        pane: [pane, peak, 'bg2'],
        'me strip': [pane, pane, peak, 'bg2'],
        composer: [tint('fg', 'wash-field-mix'), tint('bg0', 'wash-chat-mix'), peak, 'bg2'],
        jump: [tint('fg', 'wash-field-mix'), pane, peak, 'bg2'],
        'row hover': [tint('fg', 'wash-hover-mix'), pane, peak, 'bg2'],
        'current row': [tint('fg', 'wash-select-mix'), pane, peak, 'bg2'],
      };
      for (const [name, surface] of Object.entries(where)) {
        const label = `${wash} ${name}`;
        // As on the solid themes' bg4, the current row carries no muted text.
        for (const fg of name === 'current row' ? ['fg', 'fg2'] : ['fg', 'fg2', 'fg3']) out.push([label, fg, surface, 4.5]);
        out.push([label, 'focus', surface, 3]);
        if (['conversation', 'rail', 'pane', 'me strip'].includes(name)) {
          for (const fg of ['txt', 'amber', 'blue', 'green', 'red', 'mention']) out.push([label, fg, surface, 4.5]);
        }
      }
      // Menus, pickers and the palette: the float wash over bg3 and bg2.
      for (const base of ['bg2', 'bg3']) for (const fg of ['fg', 'fg2', 'fg3', 'amber']) out.push([`${wash} menu`, fg, [tint(wash, 'wash-float-mix'), base], 4.5]);
    }
  }
  // Aliases (--msg-pending: var(--fg3)) resolve against this theme.
  const value = (k, depth = 0) => {
    const v = values[k] ?? k;
    const alias = /^var\(--([\w-]+)\)$/.exec(v);
    return alias && depth < 8 ? value(alias[1], depth + 1) : v;
  };
  const resolve = (v) => Array.isArray(v) ? composite(...v.map((k) => value(k))) : composite(value(v));
  return out.map(([label, fg, surface, min]) => {
    const ratio = contrast(resolve(fg), resolve(surface));
    return { label, fg, surface: Array.isArray(surface) ? surface.join(' over ') : surface, min, ratio };
  });
}
// Stream controls sit on --glass-strong over the picture; check over black
// letterbox / dark footage and over bright (white) footage.
const FOOTAGE = [['dark footage', '#000000'], ['bright footage', '#ffffff']];
function mediaPairs(shared) {
  const r = (fg, layers, min = 4.5, label = 'on video') => ({ label, fg, surface: layers.join(' over '), min,
    ratio: contrast(composite(shared[fg] ?? fg), composite(...layers.map((k) => shared[k] ?? k))) });
  const out = [
    r('on-media', ['glass', '#ffffff']), r('on-media', ['glass', 'media-bg']),
    r('on-media2', ['glass-strong', '#ffffff']), r('on-media2', ['glass', 'media-bg']),
    r('on-media-red', ['glass-strong', '#ffffff']), r('on-media-red', ['media-red-soft', 'glass-strong', '#ffffff']),
    r('on-media-accent', ['on-media-accent-soft', 'glass-strong', '#ffffff']), r('on-media-accent', ['on-media-accent-soft', 'glass', 'media-bg']),
  ];
  for (const [, footage] of FOOTAGE) {
    const bar = ['glass-strong', footage];
    // Focus rings on stream buttons: inset on the button fill (plain, active, stop).
    out.push(r('media-focus', bar, 3, 'video focus ring'));
    out.push(r('media-focus', ['glass-fill', ...bar], 3, 'video focus ring'));
    out.push(r('media-focus', ['glass-hover', ...bar], 3, 'video focus ring'));
    out.push(r('media-focus', ['on-media-accent-soft', ...bar], 3, 'video focus ring'));
    out.push(r('media-focus', ['media-red-soft', ...bar], 3, 'video focus ring'));
    // Volume slider: fill and thumb against the bar, fill against the empty track.
    out.push(r('media-range-fill', bar, 3, 'video slider fill'));
    out.push(r('media-range-thumb', bar, 3, 'video slider thumb'));
    out.push({ label: 'video slider fill', fg: 'media-range-fill', surface: 'media-range-track over ' + bar.join(' over '), min: 3,
      ratio: contrast(composite(shared['media-range-fill']), composite(shared['media-range-track'], ...bar.map((k) => shared[k] ?? k))) });
  }
  return out;
}

// ------------------------------------------------------------ run
const { themes, shared } = readThemes();
let failures = 0;
const fmt = (n) => (Number.isFinite(n) ? n.toFixed(2) : '—').padStart(5);
function report(name, results, missing = []) {
  const bad = results.filter((r) => r.ratio < r.min);
  const worstText = Math.min(...results.filter((r) => r.min === 4.5).map((r) => r.ratio));
  const worstUi = Math.min(...results.filter((r) => r.min === 3).map((r) => r.ratio));
  failures += bad.length + missing.length;
  console.log(`${bad.length || missing.length ? 'FAIL' : 'ok  '} ${name.padEnd(28)} ${String(results.length).padStart(3)} pairs · lowest text ${fmt(worstText)}:1 · lowest focus/glyph ${fmt(worstUi)}:1`);
  if (missing.length) console.log('       missing tokens: ' + missing.join(', '));
  for (const r of verbose ? results : bad) console.log(`       ${r.ratio < r.min ? '✗' : ' '} ${r.label.padEnd(22)} --${r.fg} on ${r.surface}: ${fmt(r.ratio)}:1 (needs ${r.min})`);
}

console.log('Built-in themes (src/browser/tokens.css)');
for (const [id, tokens] of themes) {
  const missing = COLOUR_TOKENS.filter((k) => !(k in tokens));
  report(id, pairs(tokens, shared), missing);
}
console.log('\nOverlays on video (theme-independent)');
report('media', mediaPairs(shared));

console.log('\nCustom themes (palette.js derive)');
// The editor's starting palettes, read from themes.js, then edge cases.
const presetBlock = /const presets = \{([\s\S]*?)\};/.exec(fs.readFileSync(path.join(BROWSER, 'themes.js'), 'utf8'))[1];
const presets = [
  ...[...presetBlock.matchAll(/(\w+):\s*\['(#[0-9a-f]{6})',\s*'(#[0-9a-f]{6})'\]/gi)].map(([, n, c, a]) => [n + ' preset', c, a]),
  ['black / black', '#000000', '#000000'], ['white / white', '#ffffff', '#ffffff'], ['mid grey / mid grey', '#808080', '#808080'],
  ['#767676 / yellow', '#767676', '#ffff00'], ['white / yellow', '#ffffff', '#ffff00'], ['black / navy', '#000000', '#000080'],
  ['dark / near canvas', '#1e1e1e', '#2a2a2a'], ['light / near canvas', '#f0f0f0', '#e8e8e8'], ['saturated red / green', '#ff0000', '#00ff00'],
  ['blue / blue', '#0000ff', '#3366ff'], ['magenta / cyan', '#ff00ff', '#00ffff'],
];
for (const [name, canvas, accent] of presets) {
  const { tokens } = derive(canvas, accent);
  report(`${name} (${canvas} ${accent})`, pairs(tokens, shared), COLOUR_TOKENS.filter((k) => !(k in tokens)));
}
let seed = 0x5eed;
const rand = () => ((seed = (seed * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff);
const hex = () => '#' + Array.from({ length: 3 }, () => Math.floor(rand() * 256).toString(16).padStart(2, '0')).join('');
let sweepBad = 0, sweepWorst = Infinity;
const SWEEP = 2000;
for (let i = 0; i < SWEEP; i++) {
  const canvas = hex(), accent = hex();
  const results = pairs(derive(canvas, accent).tokens, shared);
  sweepWorst = Math.min(sweepWorst, ...results.filter((r) => r.min === 4.5).map((r) => r.ratio));
  const bad = results.filter((r) => r.ratio < r.min);
  if (bad.length) {
    sweepBad++;
    if (sweepBad <= 5) console.log(`FAIL random ${canvas} ${accent}: ` + bad.map((r) => `--${r.fg} on ${r.surface} ${r.ratio.toFixed(2)}`).join('; '));
  }
}
failures += sweepBad;
console.log(`${sweepBad ? 'FAIL' : 'ok  '} ${SWEEP} random canvas/accent pairs · ${sweepBad} failing · lowest text ${fmt(sweepWorst)}:1`);

console.log(failures ? `\n${failures} contrast failure(s).` : '\nAll contrast checks passed.');
process.exitCode = failures ? 1 : 0;
