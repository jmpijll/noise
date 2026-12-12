// Home-screen icons for the web app (UX work package 13), rasterised from
// assets/icon.svg in headless Chromium (scripts/browser/cdp.mjs), so no image
// library is needed. Re-run after changing the icon, then rebuild the server
// (src/web/assets.rs embeds the files):
//
//   node scripts/pwa-icons.mjs
//
// Writes assets/pwa/:
//   icon-192.png, icon-512.png   the icon as drawn (rounded corners, transparent outside)
//   icon-maskable-512.png        full-bleed tile, glyph inside the 80 % safe circle
//                                (Android launchers crop it to their own shape)
//   apple-touch-icon.png         180 × 180 full-bleed tile (iOS rounds the corners)
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { launchBrowser } from './browser/cdp.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const OUT = path.join(ROOT, 'assets', 'pwa');
const source = fs.readFileSync(path.join(ROOT, 'assets', 'icon.svg'), 'utf8');

const viewBox = /viewBox="([^"]+)"/.exec(source)?.[1];
const fill = /<rect[^>]*fill="([^"]+)"/.exec(source)?.[1];
const glyph = /<g[\s\S]*<\/g>/.exec(source)?.[0];
if (viewBox !== '0 0 64 64' || !fill || !glyph) throw Error('assets/icon.svg changed shape: expected a 64 × 64 viewBox, one rect and one <g> glyph');

// The glyph's box in icon units (its paths span x 8.6–55.4, y 11.6–51.3).
// A tile scales it about that centre: `scale` 1 is the icon as drawn.
const tile = (scale) => `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
  <rect width="64" height="64" fill="${fill}"/>
  <g transform="translate(32 32) scale(${scale}) translate(-32 -31.45)">${glyph}</g>
</svg>`;

const ICONS = [
  { file: 'icon-192.png', size: 192, svg: source },
  { file: 'icon-512.png', size: 512, svg: source },
  // Safe zone: a circle of radius 0.4 × size. The glyph's half-diagonal is
  // about 30.9 units, so 0.78 keeps it at 24.1 of the allowed 25.6.
  { file: 'icon-maskable-512.png', size: 512, svg: tile(0.78) },
  { file: 'apple-touch-icon.png', size: 180, svg: tile(0.9) },
];

function pngSize(buffer) {
  if (buffer.readUInt32BE(0) !== 0x89504e47 || buffer.toString('ascii', 12, 16) !== 'IHDR') throw Error('not a PNG');
  return [buffer.readUInt32BE(16), buffer.readUInt32BE(20)];
}

fs.mkdirSync(OUT, { recursive: true });
const browser = await launchBrowser({ label: 'pwa-icons', disableGpu: true });
try {
  for (const { file, size, svg } of ICONS) {
    await browser.send('Emulation.setDeviceMetricsOverride', { width: size, height: size, deviceScaleFactor: 1, mobile: false });
    await browser.send('Emulation.setDefaultBackgroundColorOverride', { color: { r: 0, g: 0, b: 0, a: 0 } });
    const page = `<!doctype html><html style="margin:0;background:transparent"><body style="margin:0;background:transparent">
      <img id="i" width="${size}" height="${size}" style="display:block" src="data:image/svg+xml;base64,${Buffer.from(svg).toString('base64')}"></body></html>`;
    await browser.navigate('data:text/html;base64,' + Buffer.from(page).toString('base64'));
    await browser.evaluate("document.getElementById('i').decode().then(() => true)");
    const { data } = await browser.send('Page.captureScreenshot', { format: 'png', clip: { x: 0, y: 0, width: size, height: size, scale: 1 } });
    const png = Buffer.from(data, 'base64');
    const [w, h] = pngSize(png);
    if (w !== size || h !== size) throw Error(`${file}: rendered ${w} × ${h}, expected ${size} × ${size}`);
    fs.writeFileSync(path.join(OUT, file), png);
    console.log(`${path.relative(ROOT, path.join(OUT, file))}  ${size} × ${size}  ${png.length} bytes`);
  }
} finally {
  await browser.close();
}
