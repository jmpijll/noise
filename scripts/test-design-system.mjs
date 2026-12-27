// Track remaining literal geometry per file. New stylesheets start with no allowance.
import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { test } from 'node:test';
import { Script } from 'node:vm';
import * as design from './design-rules.mjs';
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
  const spec = read('../../docs/design-system/decisions.md');
  const page = read('../../docs/design-system/quickfire/voice.html');
  for (let n = 145; n <= 162; n++) {
    const id = 'W' + n;
    const decision = spec.match(new RegExp('^<a id="w' + n + '"></a>\\*\\*' + id + ' · Option ([ABC]) · Selected', 'm'));
    assert.ok(decision, id + ' is missing from the design record');
    const trial = page.split('<section id="' + id + '"')[1]?.split('</section>')[0];
    assert.ok(trial, id + ' has no comparison');
    const options = [...trial.matchAll(/<strong>([ABC])<\/strong>(<em>Selected<\/em>)?/g)];
    assert.deepEqual(options.map(match => match[1]), ['A', 'B', 'C'], id);
    assert.deepEqual(options.filter(match => match[2]).map(match => match[1]), [decision[1]], id);
  }
});

test('all 32 Mac trials retain their alternatives and match the 2.3 design record', () => {
  const spec = read('../../docs/design-system/decisions.md');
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

// The rules and the record. scripts/design-rules.mjs reads both.
const system = await design.load();

test('every decision has one entry, one index row and at least one rule, and every rule cites it', () => {
  assert.equal(design.allIds.length, 303);
  assert.deepEqual(design.problems(system), [], 'Run node scripts/design-rules.mjs --write after changing the index.');
});

test('the record check notices a lost, renumbered or unmapped decision', () => {
  const broken = (from, to) => design.problems({ rules: system.rules, ...design.parseDecisions(system.record.replace(from, to)) });
  assert.match(broken(/^\| \[W104\].*\r?\n/m, '').join(), /W104 is missing from the index/);
  assert.match(broken('**W104 · Option', '**W104 - Option').join(), /W104 has no entry/);
  assert.match(broken('**W103 · Option A', '**W103 · Option B').join(), /W103 is "Option A" in the index/);
  assert.match(broken('[confirm](README.md#confirm) |', '[ask](README.md#ask) |').join(), /unknown rule ask/);
});

test('links inside the design documents resolve', () => {
  const headings = text => [...text.matchAll(/^#+ (.+)$/gm)].map(m => design.slug(m[1]));
  const anchors = { 'README.md': headings(system.readme), 'decisions.md': [...headings(system.record), ...design.allIds.map(id => id.toLowerCase())] };
  const missing = [];
  for (const [name, text] of [['README.md', system.readme], ['decisions.md', system.record]]) {
    for (const [, path, anchor] of text.matchAll(/\]\(([^)#:\s]*)(?:#([^)\s]+))?\)/g)) {
      const target = path || name;
      if (!existsSync(new URL('../../docs/design-system/' + target, client))) missing.push(name + ' -> ' + target);
      else if (anchor && anchors[target] && !anchors[target].includes(anchor)) missing.push(name + ' -> ' + target + '#' + anchor);
    }
  }
  for (const [file, text] of [['CONTRIBUTING.md', read('../../CONTRIBUTING.md')], ['ROADMAP.md', read('../../ROADMAP.md')], ['index.html', read('../../docs/design-system/index.html')]]) {
    for (const [, target, anchor] of text.matchAll(/(README\.md|decisions\.md)#([\w-]+)/g)) {
      if (!text.includes('design-system/' + target + '#' + anchor) && file !== 'index.html') continue;
      if (!anchors[target].includes(anchor)) missing.push(file + ' -> ' + target + '#' + anchor);
    }
  }
  assert.deepEqual(missing, []);
});

test('the system page lists exactly the recorded exceptions', () => {
  const table = system.readme.split('\n## Exceptions')[1].split('\n## ')[0];
  const listed = [...table.matchAll(/^\| ([WVR]\d+(?:, [WVR]\d+)*) \|/gm)].flatMap(m => m[1].split(', ')).sort();
  assert.deepEqual(listed, [...system.index.values()].filter(row => row.role === 'Exception').map(row => row.id).sort());
});

test('decisions and rules cited in the client exist', () => {
  const unknown = [];
  for (const file of readdirSync(client).filter(name => /\.(?:css|mjs|js)$/.test(name))) {
    for (const [i, line] of read(file).split('\n').entries()) {
      for (const [id] of line.replace(/ d="[^"]*"|'[^']*V44[^']*'/g, '').matchAll(/\b[WVR]\d{2,3}\b/g)) if (!system.entries.has(id)) unknown.push(file + ':' + (i + 1) + ' ' + id);
      for (const [, name] of line.matchAll(/design: ([a-z][a-z-]*)/g)) if (!system.rules.has(name)) unknown.push(file + ':' + (i + 1) + ' design: ' + name);
    }
  }
  assert.deepEqual(unknown, []);
});

// design: the checkable half of the Words, Button, Confirm, Keys and Focus rules.
const sources = readdirSync(client).filter(name => /\.(?:mjs|js|html)$/.test(name) && name !== 'emoji-data.mjs');
/** Shipped text by line: no comments, console output or errors that code matches on. */
function copy(source, html = false) {
  const blank = text => text.replace(/[^\n]/g, '');
  source = source.replace(/<!--[\s\S]*?-->/g, blank).replace(/(^|[\s;{(,])\/\*[\s\S]*?\*\//g, blank);
  if (html) return source.split('\n');
  return source.split('\n').map(line => /^\s*(?:\/\/|\*)|console\.|new TypeError\(|statusText|'Failed to fetch'/.test(line) ? '' : line.replace(/(^|\s)\/\/.*$/, ''));
}
const quoted = '[\'"`>]';
const WORDS = [
  [/\b(?:[Cc]ould not|[Cc]annot|[Uu]nable to|[Ff]ailed to)\b/, 'write Couldn’t or Can’t'],
  [/(?:['"`>.] ?|, )[Pp]lease\b|\bplease (?:try|check|enter|choose|sign)\b|\b(?:[Ss]uccessfully|Oops|Whoops)\b/, 'leave it out'],
  [new RegExp(quoted + '(?:OK|Ok|Okay)[\'"`<]'), 'name what the button does'],
  [/\w \u2192 \w[^=]*['"`<]/, 'write a path with ›'],
  [/>[^<=]*\bemojis\b|['"`][^'"`,:]*\s[Ee]mojis\b(?!:)|['"`][Ee]mojis [^'"`]*['"`]/, 'write emoji'],
  [/[a-z] [a-z]+!(?:['"`]\s*[,;)]|<\/)/, 'no exclamation mark'],
  [/[a-z]\.\.\.(?:['"`]\s*[,;):]|<\/)/, 'write …'],
  [/['"`>](?:Hang up|Disconnect|Log in|Log out|No thanks|Resend)['"`<]/, 'see the Words table'],
  [/Settings > /, 'write a path with ›'],
  [/["`][^"`]*[a-z]'(?:t|re|s|ll|ve) [^"`]*["`]/, 'write ’'],
  [/['"`>](?:Saved|Done|Copied|Sent|Welcome|Sorry)!['"`<]/, 'no exclamation mark'],
  [/\b(?:[Aa]sk|[Rr]each|[Jj]oin|[Ll]eave|[Rr]efused by) (?:the|this) host\b/, 'the community is a server'],
];
const wording = (lines, file) => lines.flatMap((line, i) => WORDS.filter(([pattern]) => pattern.test(line)).map(([, fix]) => `${file}:${i + 1} ${fix}: ${line.trim().slice(0, 120)}`));

test('the wording check finds each habit and leaves code alone', () => {
  for (const bad of ["say('Could not save.')", "'Please try again.'", "b.textContent = 'OK';", "'Settings → Voice'", "'No custom emojis yet'",
    '<p>Custom emojis</p>', "toast('All done!');", "'Loading...';", "'Can’t reach the host.'", "'Cannot connect'", "'Saved!'", '`It isn\'t saved yet`']) assert.equal(wording(copy(bad), 'x').length, 1, bad);
  for (const good of ['// Could not is wrong', '//Failed to retry', "console.warn('could not read stats')", 'const { emojis = [] } = reply;', "op: 'list_emojis'", 'f(...args)', 'if (!ok) {}',
    "'Host a server'", 'new Map(); // id → row', "bans: ['Bans'], emojis: ['Emoji & sounds']"]) assert.deepEqual(wording(copy(good), 'x'), [], good);
});

test('shipped text follows the wording table', () => {
  assert.deepEqual(sources.flatMap(file => wording(copy(read(file), file.endsWith('.html')), file)), [], 'See Words in docs/design-system/README.md.');
});

test('questions use the shared dialog and their title asks the question', () => {
  const wrong = [];
  for (const file of sources.filter(name => !name.endsWith('.html'))) {
    const lines = copy(read(file));
    lines.forEach((line, i) => {
      if (/(?:window|globalThis)\.(?:alert|confirm|prompt)\(|(?<![.\w])(?:alert\(|(?:confirm|prompt)\(\s*['"`])/.test(line)) wrong.push(`${file}:${i + 1} opens a browser dialog`);
      // A destructive action in a dialog, not a red menu row (those have a symbol).
      if (!/kind: 'danger'|^\s*(?:confirm: .*)?danger: true|askConfirm\(.*danger: true/.test(line) || /symbol:/.test(line)) return;
      // Back to the call this belongs to, however long its body is.
      const from = lines.slice(0, i + 1).findLastIndex(text => /\b(?:askConfirm|openDialog|ask)\(/.test(text));
      const title = lines.slice(Math.max(0, from), i + 1).find(text => /\btitle(?::|,)/.test(text));
      if (!title || !title.includes('?')) wrong.push(`${file}:${i + 1} title is not a question: ${title?.trim().slice(0, 100)}`);
    });
  }
  assert.deepEqual(wrong, [], 'design: confirm');
});

test('markup leaves shortcut labels to shortcuts.mjs', () => {
  const html = copy(read('index.html'), true).join('\n');
  const fixed = [...html.matchAll(/<(?:kbd|button|input|span|a|p|li|small)\b[^>]*>(?:[^<]*)/g)].map(m => m[0])
    .filter(tag => /\b(?:Ctrl|Cmd|Alt|Option)\b|aria-keyshortcuts="[^"]*(?:Control|Meta|Alt)/.test(tag) && !/data-shortcut(?:-for)?=|data-keys=/.test(tag));
  assert.deepEqual(fixed, [], 'design: keys. Use data-keys or data-shortcut-for.');
});

test('filled accent buttons and hidden focus outlines stay on the reviewed list', () => {
  const rules = files.flatMap(file => [...read(file).replace(/\/\*[\s\S]*?\*\//g, '').matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .map(([, selector, body]) => ({ file, selector: selector.trim().replace(/\s+/g, ' '), body })));
  const reviewed = JSON.parse(read('../../docs/design-system/css-baseline.json')).reviewed;
  const pick = test => rules.filter(test).map(rule => rule.file + ' ' + rule.selector).sort();
  // design: button. `.btn-accent` is the primary. The others are send, call and sign-in controls.
  assert.deepEqual(pick(({ body }) => /background(?:-color)?:\s*var\(--amber\)/.test(body) && /(?:^|[;\s])color:\s*var\(--amber-ink\)/.test(body)), reviewed.accent,
    'Use .btn-accent for a primary button.');
  // design: focus. Each of these draws its ring on a wrapper, a pseudo-element or a handle, or is a heading focused by script.
  assert.deepEqual(pick(({ body }) => /outline(?:-style|-width)?:\s*(?:none|0(?:px)?)\s*(?:!important\s*)?(?:;|$)/.test(body.trim())), reviewed.outline, 'Keep a visible focus outline.');
});
