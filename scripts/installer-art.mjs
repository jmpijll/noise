// Artwork for the Windows setup's theme (desktop/setup-theme/theme.xml),
// rasterised from assets/icon.svg and assets/wordmark.svg in headless
// Chromium (scripts/browser/cdp.mjs), like scripts/pwa-icons.mjs. Re-run after
// changing the brand assets, the colours below or a size in theme.xml:
//
//   node scripts/installer-art.mjs
//
// Writes desktop/setup-theme/, one file per scale: thmutil scales the theme
// with the monitor's DPI and draws the image whose size matches the control
// exactly (theme.xml lists the -125/-150/-200 files as AlternateResolution):
//   sidebar-<scale>.png                     left brand panel, 208 × 400 at 100 %
//   primary-<state>-<scale>.png             amber button, 140 × 36
//   secondary-<state>-<scale>.png           grey button, 96 × 36
//   progress.png                            4 × 6 progress bar strip (thmutil
//                                           stretches its columns: edge, done,
//                                           to do, edge)
// <state> is normal, hover, pressed or focus. Every image is opaque: the
// corners carry the window colour, because owner-drawn buttons have nothing
// behind them to blend with.
//
//   node scripts/installer-art.mjs --preview <dir>
//
// Renders mock PNGs of each setup page into <dir> instead: an HTML
// reproduction of theme.xml + theme.wxl (positions, fonts, colours, images,
// conditions) for reviewing the layout without running the installer. They
// are mocks; thmutil draws the real window with GDI.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { launchBrowser } from './browser/cdp.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const OUT = path.join(ROOT, 'desktop', 'setup-theme');

// tokens.css, Dark theme (the default).
const C = {
  window: '#121214', // --bg2: the window and every label's background
  sidebar: '#0b0b0d',
  amber: '#ffb562', // --amber
  bg3: '#18181b',
  bg4: '#1f1f23',
  bg5: '#27272c',
  line2: '#2a2a2e', // --line2 over --bg4
  fg: '#ececef', // --fg
};
const SCALES = [100, 125, 150, 200];
const BUTTONS = {
  primary: {
    width: 140,
    normal: { fill: C.amber },
    hover: { fill: '#ffc078' }, // --amber at brightness(1.06), as .btn.pri:hover
    pressed: { fill: '#f2a650' },
    focus: { fill: C.amber, ring: C.amber },
  },
  secondary: {
    width: 96,
    normal: { fill: C.bg4, border: C.line2 },
    hover: { fill: C.bg5, border: C.line2 },
    pressed: { fill: C.bg3, border: C.line2 },
    focus: { fill: C.bg4, border: C.line2, ring: C.amber },
  },
};
const BUTTON_HEIGHT = 36;
const SIDEBAR = { width: 208, height: 400 };

const read = (file) => fs.readFileSync(path.join(ROOT, file), 'utf8');
const dataUrl = (type, text) => `data:${type};base64,${Buffer.from(text).toString('base64')}`;

// The button: a --r-md (7 px) rounded rectangle inset 3 px, so the focus
// ring (2 px with a 1 px gap, like :focus-visible's outline) fits inside the
// same bounds and focus never changes the button's size.
function buttonHtml({ fill, border, ring }) {
  return `<div style="position:absolute;inset:0;background:${C.window}">
    ${ring ? `<div style="position:absolute;inset:0;border-radius:10px;border:2px solid ${ring}"></div>` : ''}
    <div style="position:absolute;inset:3px;border-radius:7px;background:${fill};
      ${border ? `border:1px solid ${border};` : ''}"></div></div>`;
}

function sidebarHtml() {
  const icon = read('assets/icon.svg');
  const wordmark = read('assets/wordmark.svg').replace('fill="#19191c"', `fill="${C.fg}"`);
  return `<div style="position:absolute;inset:0;overflow:hidden;
      background:radial-gradient(120% 70% at 50% 36%, rgba(255,181,98,.17), rgba(255,181,98,0) 62%),
                 linear-gradient(180deg, #0f0f11 0%, ${C.sidebar} 100%)">
    <img src="${dataUrl('image/svg+xml', icon)}" style="position:absolute;left:62px;top:116px;width:84px;height:84px;
      filter:drop-shadow(0 10px 24px rgba(255,181,98,.28))">
    <img src="${dataUrl('image/svg+xml', wordmark)}" style="position:absolute;left:52px;top:222px;width:104px">
    <div style="position:absolute;top:0;right:0;bottom:0;width:1px;background:rgba(255,255,255,.06)"></div>
  </div>`;
}

function progressHtml() {
  return ['#27272c', C.amber, '#27272c', '#27272c']
    .map((color, i) => `<div style="position:absolute;left:${i}px;top:0;width:1px;height:6px;background:${color}"></div>`)
    .join('');
}

function pngSize(buffer) {
  if (buffer.readUInt32BE(0) !== 0x89504e47 || buffer.toString('ascii', 12, 16) !== 'IHDR') throw Error('not a PNG');
  return [buffer.readUInt32BE(16), buffer.readUInt32BE(20)];
}

async function render(browser, html, width, height, scale) {
  await browser.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: scale / 100, mobile: false });
  const page = `<!doctype html><html><body style="margin:0;width:${width}px;height:${height}px;position:relative;overflow:hidden">${html}</body></html>`;
  await browser.navigate(dataUrl('text/html', page));
  await browser.evaluate('Promise.all([...document.images].map((i) => i.decode())).then(() => document.fonts.ready).then(() => true)');
  const { data } = await browser.send('Page.captureScreenshot', { format: 'png', clip: { x: 0, y: 0, width, height, scale: 1 } });
  const png = Buffer.from(data, 'base64');
  const [w, h] = pngSize(png);
  const expected = [Math.round(width * scale / 100), Math.round(height * scale / 100)];
  if (w !== expected[0] || h !== expected[1]) throw Error(`rendered ${w} × ${h}, expected ${expected.join(' × ')}`);
  return png;
}

async function writeArt(browser) {
  fs.mkdirSync(OUT, { recursive: true });
  const jobs = [{ file: 'progress.png', html: progressHtml(), width: 4, height: 6, scale: 100 }];
  for (const scale of SCALES) {
    jobs.push({ file: `sidebar-${scale}.png`, html: sidebarHtml(), ...SIDEBAR, scale });
    for (const [kind, spec] of Object.entries(BUTTONS)) {
      for (const state of ['normal', 'hover', 'pressed', 'focus']) {
        jobs.push({ file: `${kind}-${state}-${scale}.png`, html: buttonHtml(spec[state]), width: spec.width, height: BUTTON_HEIGHT, scale });
      }
    }
  }
  for (const { file, html, width, height, scale } of jobs) {
    const png = await render(browser, html, width, height, scale);
    fs.writeFileSync(path.join(OUT, file), png);
    const [w, h] = pngSize(png);
    console.log(`${path.relative(ROOT, path.join(OUT, file))}  ${w} × ${h}`);
  }
}

// ---------- --preview: an HTML mock of the theme ----------

// A minimal XML reader for theme.xml and theme.wxl (elements, attributes,
// text; no DTDs or CDATA).
function parseXml(source) {
  const unescape = (s) => s.replace(/&(lt|gt|quot|apos|amp|#x([0-9a-f]+)|#(\d+));/gi, (_, name, hex, dec) =>
    hex ? String.fromCodePoint(parseInt(hex, 16)) : dec ? String.fromCodePoint(+dec)
      : { lt: '<', gt: '>', quot: '"', apos: "'", amp: '&' }[name]);
  const root = { name: '#root', attrs: {}, children: [], text: '' };
  const stack = [root];
  const re = /<!--[\s\S]*?-->|<\?[\s\S]*?\?>|<\/([\w:]+)\s*>|<([\w:]+)((?:\s+[\w:]+\s*=\s*"[^"]*")*)\s*(\/?)>|([^<]+)/g;
  for (let m; (m = re.exec(source));) {
    const top = stack[stack.length - 1];
    if (m[1]) stack.pop();
    else if (m[2]) {
      const attrs = {};
      for (const a of m[3].matchAll(/([\w:]+)\s*=\s*"([^"]*)"/g)) attrs[a[1]] = unescape(a[2]);
      const node = { name: m[2], attrs, children: [], text: '' };
      top.children.push(node);
      if (!m[4]) stack.push(node);
    } else if (m[5]) top.text += unescape(m[5]);
  }
  return root.children.find((n) => n.name !== '#text');
}

// Burn conditions as the theme uses them: NOT, AND, OR, parentheses, the
// comparison operators, numbers, "strings" and variables (unset is false).
function evaluate(condition, vars) {
  const tokens = condition.match(/"[^"]*"|<>|>=|<=|[()=<>]|[\w.]+/g) || [];
  let i = 0;
  const value = (t) => (t.startsWith('"') ? t.slice(1, -1) : /^\d+$/.test(t) ? +t : vars[t]);
  const primary = () => {
    const t = tokens[i++];
    if (t === 'NOT') return !primary();
    if (t === '(') { const v = or(); i++; return v; }
    const left = value(t);
    const op = tokens[i];
    if (['=', '<>', '>=', '<=', '>', '<'].includes(op)) {
      i++;
      const right = value(tokens[i++]);
      if (left === undefined) return false;
      const [a, b] = typeof right === 'number' ? [Number(left), right] : [String(left), String(right)];
      return { '=': a === b, '<>': a !== b, '>=': a >= b, '<=': a <= b, '>': a > b, '<': a < b }[op];
    }
    return left !== undefined && left !== '' && left !== 0 && left !== '0';
  };
  const and = () => { let v = primary(); while (tokens[i] === 'AND') { i++; v = primary() && v; } return v; };
  const or = () => { let v = and(); while (tokens[i] === 'OR') { i++; v = and() || v; } return v; };
  return or();
}

const SCENARIOS = [
  { file: '01-welcome', page: 'Install', vars: {} },
  {
    file: '02-progress', page: 'Progress', progress: 0.42, packageText: 'Microsoft Edge WebView2 Runtime',
    vars: { VCRuntimeInstalled: 1, VCRuntimeMinor: 44 },
  },
  { file: '03-success', page: 'Success', vars: { WixBundleAction: 6 }, enabled: ['LaunchButton'] },
  { file: '04-modify', page: 'Modify', vars: { WixBundleInstalled: 1 }, enabled: ['RepairButton'] },
  { file: '05-uninstalled', page: 'Success', vars: { WixBundleInstalled: 1, WixBundleAction: 4 } },
  {
    file: '06-failure', page: 'Failure', vars: { WixBundleAction: 6 }, enabled: ['FailureLogFileLink', 'FailureMessageText'],
    failureMessage: '0x80070643 - Fatal error during installation.',
  },
  { file: '07-loading', page: 'Loading', vars: {} },
  { file: '08-help', page: 'Help', vars: {} },
];
const BASE_VARS = { WixBundleName: 'Noise', NoiseDisplayVersion: '2.0.0-rc.9', WixStdBAShowVersion: 1, WixStdBASuppressOptionsUI: 1 };
// Controls WixStdBA enables per page in code; others with HideWhenDisabled stay hidden.
const CODE_DISABLED = new Set(['LaunchButton', 'SuccessRestartButton', 'FailureRestartButton', 'RepairButton', 'FailureLogFileLink', 'FailureMessageText']);

function previewHtml(theme, loc, scenario) {
  const vars = { ...BASE_VARS, ...scenario.vars };
  const window = theme.children.find((n) => n.name === 'Window');
  const W = +window.attrs.Width;
  const H = +window.attrs.Height;
  const fonts = {};
  for (const f of theme.children.filter((n) => n.name === 'Font')) fonts[f.attrs.Id] = f;
  const images = {};
  for (const img of theme.children.filter((n) => n.name === 'Image')) images[img.attrs.Id] = img.attrs.ImageFile;
  const bgr = (c) => (/^[0-9a-f]{6}$/i.test(c || '') ? `#${c.slice(4, 6)}${c.slice(2, 4)}${c.slice(0, 2)}` : null);
  const fontCss = (id) => {
    const f = fonts[id];
    if (!f) return '';
    const weight = f.attrs.Weight || 400;
    return `font-family:'${f.text.trim()}','Segoe UI',sans-serif;font-size:${-f.attrs.Height}px;font-weight:${weight};`
      + `color:${bgr(f.attrs.Foreground) || '#000'};${bgr(f.attrs.Background) ? `background:${bgr(f.attrs.Background)};` : ''}`;
  };
  const localize = (s) => s.replace(/#\(loc\.(\w+)\)/g, (_, id) => loc[id] ?? `!(${id})`);
  const format = (s) => localize(s).replace(/\[(\w+)\]/g, (_, v) => vars[v] ?? '');
  const esc = (s) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;');
  const textOf = (node) => {
    let text = node.text.trim();
    for (const t of node.children.filter((c) => c.name === 'Text')) {
      if (!t.attrs.Condition) text = t.text.trim();
    }
    for (const t of node.children.filter((c) => c.name === 'Text' && c.attrs.Condition)) {
      if (evaluate(t.attrs.Condition, vars)) { text = t.text.trim(); break; }
    }
    return format(text);
  };
  const box = (a) => {
    const x = +a.X; const y = +a.Y; const w = +a.Width; const h = +a.Height;
    const left = x < 0 ? W + x - w : x;
    const top = y < 0 ? H + y - h : y;
    const width = w <= 0 ? W - left + w : w;
    const height = h <= 0 ? H - top + h : h;
    return `position:absolute;left:${left}px;top:${top}px;width:${width}px;height:${height}px;`;
  };
  const visible = (a) => {
    if (a.Visible === 'no') return false;
    if (a.VisibleCondition && !evaluate(a.VisibleCondition, vars)) return false;
    if (a.HideWhenDisabled === 'yes') {
      if (a.EnableCondition && !evaluate(a.EnableCondition, vars)) return false;
      if (CODE_DISABLED.has(a.Name) && !(scenario.enabled || []).includes(a.Name)) return false;
    }
    return true;
  };
  const control = (n) => {
    const a = n.attrs;
    if (!visible(a)) return '';
    switch (n.name) {
      case 'ImageControl':
        return `<img style="${box(a)}" src="${a.ImageFile || images[a.ImageId]}">`;
      case 'Label': {
        const text = a.Name === 'OverallProgressPackageText' && scenario.packageText ? scenario.packageText : textOf(n);
        return `<div style="${box(a)}${fontCss(a.FontId)}white-space:pre-wrap;line-height:1.3;${a.Center === 'yes' ? 'text-align:center;' : ''}">${esc(text)}</div>`;
      }
      case 'Hypertext': {
        const text = a.Name === 'FailureMessageText' ? scenario.failureMessage || '' : textOf(n);
        const html = esc(text).replace(/&lt;a href="[^"]*">([^<]*)&lt;\/a>/g, '<span style="color:#0066cc;text-decoration:underline">$1</span>');
        return `<div style="${box(a)}${fontCss(a.FontId)}white-space:pre-wrap;line-height:1.3">${html}</div>`;
      }
      case 'Button': {
        const image = n.children.find((c) => c.name === 'ButtonImage');
        return `<div style="${box(a)}${fontCss(a.FontId)}display:flex;align-items:center;justify-content:center;
          background:url(${images[image.attrs.ImageId]}) 0 0/100% 100%">${esc(textOf(n))}</div>`;
      }
      case 'Progressbar': {
        const strip = n.children.find((c) => c.name === 'ProgressbarImage');
        const file = strip.attrs.ImageFile || images[strip.attrs.ImageId];
        const done = Math.round((scenario.progress || 0) * 100);
        // Columns 2 (to do) and 1 (done) of the strip, stretched as thmutil does.
        const column = (i) => `background:url(${file}) ${(i * 100) / 3}% 0/400% 100%;image-rendering:pixelated;`;
        return `<div style="${box(a)}${column(2)}"><div style="height:100%;width:${done}%;${column(1)}"></div></div>`;
      }
      default:
        throw Error(`preview: no mock for <${n.name}>`);
    }
  };
  const page = window.children.find((n) => n.name === 'Page' && n.attrs.Name === scenario.page);
  if (!page) throw Error(`theme.xml has no page ${scenario.page}`);
  const shared = window.children.filter((n) => n.name !== 'Page');
  const body = [...shared, ...page.children].map(control).join('\n');
  const windowFont = fontCss(window.attrs.FontId);
  const caption = format(window.attrs.Caption);
  // A Windows 11 style light caption bar (thmutil keeps the system caption)
  // and a label that this is a mock.
  return {
    width: W + 48,
    height: H + 32 + 48 + 36,
    html: `<div style="position:absolute;inset:0;background:#3a3f4b;font-family:'Segoe UI',sans-serif">
      <div style="position:absolute;left:24px;top:24px;width:${W}px;height:${H + 32}px;box-shadow:0 12px 40px rgba(0,0,0,.45);outline:1px solid rgba(0,0,0,.4)">
        <div style="height:32px;background:#f3f3f3;display:flex;align-items:center;font-size:12px;color:#1a1a1a">
          <span style="width:16px;height:16px;margin:0 8px 0 12px;border-radius:4px;background:${C.amber}"></span>${esc(caption)}
          <span style="margin-left:auto;width:46px;text-align:center">&#x2013;</span><span style="width:46px;text-align:center;color:#999">&#x25a1;</span><span style="width:46px;text-align:center">&#x2715;</span></div>
        <div style="position:relative;width:${W}px;height:${H}px;${windowFont}overflow:hidden">${body}</div>
      </div>
      <div style="position:absolute;left:24px;bottom:10px;font-size:13px;color:#ffd9ad;font-weight:600">MOCK of theme.xml, ${scenario.page} page: an HTML reproduction, not the installer.</div>
    </div>`,
  };
}

async function writePreviews(browser, dir) {
  const theme = parseXml(read('desktop/setup-theme/theme.xml'));
  const loc = {};
  for (const s of parseXml(read('desktop/setup-theme/theme.wxl')).children) {
    if (s.name === 'String') loc[s.attrs.Id] = s.attrs.Value;
  }
  fs.mkdirSync(dir, { recursive: true });
  for (const scenario of SCENARIOS) {
    const { width, height, html } = previewHtml(theme, loc, scenario);
    // Relative image paths resolve against the art folder.
    const file = path.join(OUT, `.preview-${scenario.file}.html`);
    fs.writeFileSync(file, `<!doctype html><html><body style="margin:0;width:${width}px;height:${height}px;position:relative;overflow:hidden">${html}</body></html>`);
    try {
      await browser.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
      await browser.navigate('file:///' + file.replace(/\\/g, '/'));
      await browser.evaluate('Promise.all([...document.images].map((i) => i.decode().catch(() => {}))).then(() => true)');
      const { data } = await browser.send('Page.captureScreenshot', { format: 'png', clip: { x: 0, y: 0, width, height, scale: 1 } });
      const out = path.join(dir, `${scenario.file}.png`);
      fs.writeFileSync(out, Buffer.from(data, 'base64'));
      console.log(out);
    } finally {
      fs.rmSync(file, { force: true });
    }
  }
}

const previewIndex = process.argv.indexOf('--preview');
const browser = await launchBrowser({ label: 'installer-art', disableGpu: true });
try {
  if (previewIndex >= 0) {
    const dir = process.argv[previewIndex + 1];
    if (!dir) throw Error('usage: node scripts/installer-art.mjs --preview <dir>');
    await writePreviews(browser, path.resolve(dir));
  } else {
    await writeArt(browser);
  }
} finally {
  await browser.close();
}
