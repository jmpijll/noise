// Track remaining literal geometry per file. New stylesheets start with no allowance.
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { test } from 'node:test';
import { Script } from 'node:vm';
import { file as soundFile, renderSounds } from './design-sound-preview.mjs';

test('offline sound comparisons use the client synthesizer', () => {
  assert.equal(readFileSync(soundFile, 'utf8').replaceAll('\r\n', '\n'), renderSounds(),
    'Refresh the example with node scripts/design-sound-preview.mjs');
});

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

test('all 18 voice trials retain three options and match the 2.2 design record', () => {
  const spec = read('../../docs/design-system/README.md');
  const page = read('../../docs/design-system/quickfire/voice.html');
  for (let n = 145; n <= 162; n++) {
    const id = 'W' + n;
    const decision = spec.match(new RegExp('^\\*\\*' + id + ' · Option ([ABC]) · Selected', 'm'));
    assert.ok(decision, id + ' is missing from the design record');
    const trial = page.split('<section id="' + id + '"')[1]?.split('</section>')[0];
    assert.ok(trial, id + ' has no comparison');
    const options = [...trial.matchAll(/<strong>([ABC])<\/strong>(<em>Selected<\/em>)?/g)];
    assert.deepEqual(options.map(match => match[1]), ['A', 'B', 'C'], id);
    assert.deepEqual(options.filter(match => match[2]).map(match => match[1]), [decision[1]], id);
  }
});

test('all 32 Mac trials retain their alternatives and match the 2.3 design record', () => {
  const spec = read('../../docs/design-system/README.md');
  const page = read('../../docs/design-system/quickfire/mac.html');
  const script = page.split('<script>')[1].split('</script>')[0];
  new Script(script, { filename: 'mac.html' }); // Parse without running the DOM code.
  const selections = script.match(/const selected=\{([^}]+)\}/)[1];
  const selected = new Map([...selections.matchAll(/(\d+):(\d+)/g)].map(([, id, index]) => [id, Number(index)]));
  const trials = script.split('const pages={')[1].split('\n};')[0].split(/\n\s*(?=\w+:\[)/);
  const options = key => {
    const trial = trials.find(block => block.startsWith(key + ':['));
    assert.ok(trial, key + ' has no comparison');
    return [...trial.matchAll(/\['([A-F]) · /g)].map(match => match[1]).join('');
  };
  assert.equal(options('original'), 'ABC', 'W163 original alternatives');
  for (let n = 163; n <= 194; n++) {
    const id = 'W' + n;
    assert.ok(page.includes('id="' + id + '" data-page="' + n + '"'), id + ' is unreachable');
    const choices = options(n);
    assert.equal(choices, n === 163 ? 'DEF' : 'ABC', id);
    const choice = choices[selected.get(String(n))];
    assert.ok(choice && spec.includes('**' + id + ' · Option ' + choice + ' · Selected'), id);
  }
});

test('shared examples and quickfire comparisons ship with the design system', () => {
  const library = new URL('../../docs/design-system/', client);
  const html = readFileSync(new URL('index.html', library), 'utf8');
  assert.doesNotMatch(html, /(?:src|href)="[^"]*\/results\//);
  const pages = new Map();
  for (const [, path, anchor] of html.matchAll(/href="(quickfire\/[^"#]+)(?:#([^"]+))?"/g)) {
    const page = new URL(path, library);
    const example = readFileSync(page, 'utf8');
    pages.set(path, example);
    if (anchor) assert.ok(example.includes('id="' + anchor + '"'), path + '#' + anchor);
    for (const [, image] of example.matchAll(/<img[^>]* src="([^"]+\.png)"/g)) {
      assert.ok(readFileSync(new URL(image, page)).length > 0, image);
    }
  }
  const quickfire = [...pages.values()].join('\n');
  for (let i = 93; i <= 107; i++) assert.match(quickfire, new RegExp('W' + i + '\\b'));
  const workspace = pages.get('quickfire/workspace.html');
  for (const [id, selected] of [['W110', 'B'], ['W111', 'B'], ['W112', 'A']])
    assert.ok(workspace.includes(`['${id}',`) && workspace.split(`['${id}',`)[1].split('\n')[0].includes(`'${selected}', [`), id);
  for (const name of ['current', 'A', 'B', 'C', 'logo-plain', 'logo-tile', 'inbox-a', 'inbox-b', 'inbox-c']) {
    for (const suffix of ['', '-phone']) {
      const file = new URL('quickfire/workspace/' + name + suffix + '.png', library);
      const png = readFileSync(file);
      assert.equal(png.readUInt32BE(0), 0x89504e47);
      assert.equal(png.readUInt32BE(16), suffix ? 390 : 1152, file.href);
      assert.equal(png.readUInt32BE(20), suffix ? 750 : 625, file.href);
    }
  }
  const ids = pages.get('quickfire/noise-id.html');
  for (const id of ['W113', 'W114', 'W115', 'W118']) {
    const section = ids.split('id="' + id + '"')[1].split('</article>')[0];
    assert.match(section, /A · Selected/);
    assert.match(section, /B · /);
    assert.match(section, /C · /);
  }
});
