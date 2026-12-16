// Track remaining literal geometry per file. New stylesheets start with no allowance.
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { test } from 'node:test';

const client = new URL('../src/browser/', import.meta.url);
const read = file => readFileSync(new URL(file, client), 'utf8');
const files = readdirSync(client).filter(name => name.endsWith('.css') && name !== 'tokens.css');
function counts(css) {
  css = css.replace(/\/\*[\s\S]*?\*\//g, '').replace(/url\([^)]*\)/gi, '');
  const result = { spacing: 0, radius: 0, type: 0, colour: 0 };
  for (const [, property, value] of css.matchAll(/(?:^|[;{])\s*([\w-]+)\s*:\s*([^;{}]+)/g)) {
    const n = value.match(/(?:\d*\.)?\d+px\b/gi)?.length || 0;
    if (/^(?:(?:row-|column-)?gap|(?:padding|margin)(?:-.+)?)$/.test(property)) result.spacing += n;
    if (/^border(?:-.+)?-radius$/.test(property)) result.radius += n;
    if (/^font(?:-size)?$/.test(property)) result.type += n;
    result.colour += value.match(/#[a-f\d]{3,8}\b|\b(?:rgba?|hsla?|oklch|oklab|hwb|lab|lch)\(/gi)?.length || 0;
  }
  return result;
}

test('design inventory counts declarations, ignoring comments, ids, SVG urls and borders', () => {
  assert.deepEqual(counts('#fff{ padding: 4px var(--sp-3); /* gap:7px; */ border: 1px solid var(--line);' +
    'color: #ffe; font: 600 12px sans-serif; background:url(#fff); column-gap:3.5px; border-top-left-radius:7px }'),
    { spacing: 2, radius: 1, type: 1, colour: 1 });
});

const current = Object.fromEntries(files.map(file => [file, counts(read(file))]));
if (process.env.NOISE_DESIGN_INVENTORY) console.log(JSON.stringify(current, null, 2));
test('component CSS stays inside the reviewed design inventory', () => {
  const limits = JSON.parse(read('../../docs/design-system/css-baseline.json'));
  const excess = [];
  for (const [file, groups] of Object.entries(current)) {
    for (const [group, count] of Object.entries(groups)) {
      const allowed = limits[file]?.[group] ?? 0;
      if (count > allowed) excess.push(file + ' ' + group + ' ' + count + ' > ' + allowed);
    }
  }
  assert.deepEqual(excess, [], 'Use tokens.css for new styles. See docs/design-system. ' + excess.join(', '));
});

test('the library loads the client stylesheets in production order', () => {
  const sheets = html => Array.from(html.matchAll(/<link rel="stylesheet" href="[^"]*\/([^"]+\.css)"/g), m => m[1]);
  const app = sheets(read('index.html'));
  assert.ok(app.includes('tokens.css'));
  assert.deepEqual(sheets(read('../../docs/design-system/index.html')), app);
});
