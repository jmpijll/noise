// Unit tests for the chat parser, code colouring, grouping, slash commands and
// read states (src/browser/chat.mjs). Pure functions only; the DOM renderer is
// covered by scripts/browser/chat.mjs in headless Chromium.
//
//   node --test scripts/test-chat.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  parseMarkdown, visibleText, excerpt, mentions, visibleLinks, hasSpoiler, safeHref, highlight, continuesGroup, GROUP_GAP_MS, formattingEdit,
  slashMatches, parseSlash, SLASH_COMMANDS, mentionQuery, mentionMatches, emojiRank, emojiSearch,
  readState, newerReadState, withLocalRead, unreadView, railCounts, badgeCount, arrival, inboxEntries, inboxAgo,
} from '../src/browser/chat.mjs';

const inline = (text, opts) => {
  const blocks = parseMarkdown(text, opts);
  assert.equal(blocks.length, 1, 'one paragraph for ' + JSON.stringify(text));
  assert.equal(blocks[0].type, 'para');
  return blocks[0].children;
};
// Every node type the parser can emit; anything else would be a bug.
const KNOWN = new Set(['text', 'code', 'strong', 'em', 'del', 'u', 'spoiler', 'link', 'mention', 'emoji',
  'kbd', 'sub', 'sup', 'small', 'mark', 'details', 'summary', 'br', 'hr', 'task', 'list']);
function walk(blocks, visit) {
  const inl = (nodes) => { for (const n of nodes) { visit(n); if (n.c) inl(n.c); if (n.list) walk([n.list], visit); } };
  for (const b of blocks) {
    if (b.type === 'para') inl(b.children);
    else if (b.type === 'quote' || b.type === 'details') walk(b.children, visit);
    else if (b.type === 'list') b.items.forEach(inl);
    else if (b.type === 'table') for (const row of b.rows) row.forEach(inl);
    else if (b.type === 'rule') continue;
    else if (b.type === 'spoiler') walk(b.children, visit);
    else assert.equal(b.type, 'code');
  }
}
// The tree with every spoiler subtree cut out: all that may leave a message.
const exposed = (blocks) => JSON.stringify(blocks, (k, v) => v && (v.type === 'spoiler' || v.t === 'spoiler') ? undefined : v);
// Every code text in reading order, spoilers included.
function codes(blocks) {
  const out = [];
  walk(blocks, (n) => { if (n.t === 'code') out.push(n.v); });
  const fences = (list) => {
    for (const b of list) {
      if (b.type === 'code') out.push(b.text);
      else if (b.children && b.type !== 'para') fences(b.children);
    }
  };
  fences(blocks);
  return out.sort();
}
// Compact tree form for nesting checks: strong(em(x)) etc.
const shape = (nodes) => nodes.map((n) => n.c ? n.t + '(' + shape(n.c) + ')' : n.t === 'text' ? n.v : n.t + ':' + n.v).join(' + ');
const CONCEALED = '▒'.repeat(5);

test('emphasis, strike, underline, spoiler and inline code', () => {
  assert.deepEqual(inline('the path is **so** much smoother'), [
    { t: 'text', v: 'the path is ' }, { t: 'strong', c: [{ t: 'text', v: 'so' }] }, { t: 'text', v: ' much smoother' },
  ]);
  assert.deepEqual(inline('*a* _b_ ~~c~~ __d__ ||e||').filter((n) => n.t !== 'text').map((n) => n.t),
    ['em', 'em', 'del', 'u', 'spoiler']);
  assert.deepEqual(inline('**bold *both* bold**')[0].c.map((n) => n.t), ['text', 'em', 'text']);
  assert.deepEqual(inline('`Ctrl K` → `lo`').map((n) => n.t), ['code', 'text', 'code']);
  assert.deepEqual(inline('``a ` b``'), [{ t: 'code', v: 'a ` b' }]);
  // Markdown inside code stays literal.
  assert.deepEqual(inline('`**not bold**`'), [{ t: 'code', v: '**not bold**' }]);
});

test('literal cases: snake_case, lone delimiters, escapes', () => {
  assert.deepEqual(inline('snake_case_name stays'), [{ t: 'text', v: 'snake_case_name stays' }]);
  assert.deepEqual(inline('2 * 3 * 4'), [{ t: 'text', v: '2 * 3 * 4' }]);
  assert.deepEqual(inline('\\*not italic\\*'), [{ t: 'text', v: '*not italic*' }]);
  assert.deepEqual(inline('** nope**'), [{ t: 'text', v: '** nope**' }]);
  assert.deepEqual(inline('unclosed `code'), [{ t: 'text', v: 'unclosed `code' }]);
  // a_b then a valid _c_: the failed opener must not hide the later span.
  assert.deepEqual(inline('a_b _c_').map((n) => n.t), ['text', 'em']);
});

test('fenced code with a language, unclosed and one-line fences', () => {
  const blocks = parseMarkdown('config:\n```toml\n# Settings\ncodec = "auto"\nfps   = 60\n```\nafter');
  assert.deepEqual(blocks.map((b) => b.type), ['para', 'code', 'para']);
  assert.equal(blocks[1].lang, 'toml');
  assert.equal(blocks[1].text, '# Settings\ncodec = "auto"\nfps   = 60');
  const open = parseMarkdown('```js\nlet a = 1');
  assert.deepEqual(open, [{ type: 'code', lang: 'js', text: 'let a = 1' }]);
  assert.deepEqual(parseMarkdown('```x = **1**```'), [{ type: 'code', lang: '', text: 'x = **1**' }]);
  // A fence language is a short identifier; anything else is code text.
  assert.equal(parseMarkdown('```<img src=x>\nhi\n```')[0].type, 'para');
});

test('quotes and lists', () => {
  const blocks = parseMarkdown('> quoted **line**\n> second\nplain\n- one\n- two\n3. three\n4. four');
  assert.deepEqual(blocks.map((b) => b.type), ['quote', 'para', 'list', 'list']);
  assert.equal(visibleText(blocks[0].children), 'quoted line\nsecond');
  assert.equal(blocks[2].ordered, false);
  assert.equal(blocks[2].items.length, 2);
  assert.equal(blocks[3].ordered, true);
  assert.equal(blocks[3].start, 3);
});

test('composer selections, continued markers and empty items are each one edit', () => {
  for (const mark of ['**', '*', '__']) {
    assert.deepEqual(formattingEdit('A word!', 2, 6, mark), { start: 2, end: 6, text: mark + 'word' + mark, select: mark.length });
    assert.equal(formattingEdit('A word!', 2, 2, mark), null);
  }
  for (const [before, after] of [
    ['- a', '- a\n- '], ['   9) b', '   9) b\n   10) '], ['3. b', '3. b\n4. '], ['• ok', '• ok\n• '],
    ['- [X] Done', '- [X] Done\n- [ ] '], ['> quote', '> quote\n> '], ['> > more', '> > more\n> > '],
    ['> - done', '> - done\n> - '], ['> - ', '> '], ['> ', ''], ['> > ', '> '], ['text\n  * ', 'text\n'],
    ['- [ ] ', ''], ['- [x]', ''], ['1. ', ''], ['>>> ', ''],
  ]) {
    const change = formattingEdit(before, before.length, before.length);
    assert.ok(change, before);
    assert.equal(before.slice(0, change.start) + change.text + before.slice(change.end), after);
  }
  for (const raw of ['plain', '```\n- a', '> ```js\n> - a', '```\n>>>', '```js\n  >>> ', '>>> already continues']) {
    assert.equal(formattingEdit(raw, raw.length, raw.length), null);
  }
  assert.equal(formattingEdit('- item', 2, 6), null);
});

test('the design library keeps both message views and its keyboard-scrollable table', () => {
  const library = readFileSync(new URL('../docs/design-system/index.html', import.meta.url), 'utf8');
  const sample = library.slice(library.indexOf('<details id="message-formatting"'), library.indexOf('<details><summary>Message actions and recovery'));
  for (const id of ['formatting-source', 'formatting-view', 'formatting-rendered']) assert.ok(sample.includes('id="' + id + '"'));
  assert.match(sample, /class="md-table"[^>]+tabindex="0"/);
  assert.match(sample, /<details class="md-details"><summary>Route notes<\/summary>/);
  assert.doesNotMatch(sample, /<h[1-6]\b/);
});

test('message heading levels, small text, a divider and one quote through the last line', () => {
  const blocks = parseMarkdown('# One\n## Two\n### Three\n-# Note\n---\n>>> **four**\nfive\n\nsix');
  assert.deepEqual(blocks.map(b => b.style || b.type), ['h1', 'h2', 'h3', 'small', 'rule', 'quote']);
  assert.equal(visibleText(blocks), 'One\nTwo\nThree\nNote\nfour\nfive\n\nsix');
  assert.equal(excerpt(blocks), 'One Two Three Note four five six');
  for (const body of ['#general', '#### Four', '-#small', '--- after', '#\u00a0text', '\\# One']) {
    assert.equal(visibleText(parseMarkdown(body)), body.replace('\\', ''));
  }
});

test('nested lists keep mixed numbering, task states, mentions, links and plain text', () => {
  const [b] = parseMarkdown('- [X] Done\n  3. @Alex\n    * https://example.org/x\n  4. go\n- [ ] Later', { names: ['Alex'] });
  assert.deepEqual(b.items.map(c => c[0].checked), [true, false]);
  const sub = b.items[0].at(-1).list;
  assert.equal(sub.start, 3);
  assert.equal(sub.items.length, 2);
  assert.equal(sub.items[0].at(-1).list.ordered, false);
  assert.ok(mentions([b], 'Alex'));
  assert.deepEqual(visibleLinks([b]), ['https://example.org/x']);
  assert.equal(visibleText([b]), 'Done\n@Alex\nhttps://example.org/x\ngo\nLater');
  const body = Array.from({ length: 10 }, (_, n) => '  '.repeat(n) + '- x').join('\n');
  let depth = 1;
  walk(parseMarkdown(body), n => { if (n.list) depth++; });
  assert.equal(depth, 6);
});

test('table separators respect escaped pipes, code, spoilers, links and bounds', () => {
  const blocks = parseMarkdown('| Time | Who |\n|:-----|----:|\n| `a|b` | @Alex |\n| x\\|y | ||secret|| |\n1|https://example.org/x', { names: ['Alex'] });
  assert.equal(blocks[0].type, 'table');
  assert.equal(blocks[0].rows.length, 4);
  assert.equal(visibleText(blocks), 'Time\tWho\na|b\t@Alex\nx|y\t' + CONCEALED + '\n1\thttps://example.org/x');
  assert.ok(mentions(blocks, 'Alex') && hasSpoiler(blocks));
  assert.deepEqual(visibleLinks(blocks), ['https://example.org/x']);
  const long = parseMarkdown('a|b\n---|---\n' + 'x|y\n'.repeat(60));
  assert.equal(long[0].rows.length, 51);
  assert.equal(visibleText(long).split('\n').length, 61);
  assert.equal(parseMarkdown('a|'.repeat(13) + '\n' + '---|'.repeat(13))[0].type, 'para');
  assert.equal(parseMarkdown('a|b|c\n---|---')[0].type, 'para');
});

test('only paired, attribute-free tags style text and literal code stays inert', () => {
  for (const [tag, t] of Object.entries({ b: 'strong', strong: 'strong', i: 'em', em: 'em', u: 'u', ins: 'u', s: 'del', del: 'del',
    kbd: 'kbd', sub: 'sub', sup: 'sup', mark: 'mark', small: 'small' })) {
    assert.equal(shape(inline('<' + tag + '>value</' + tag + '>')), t + '(value)');
    assert.equal(visibleText(parseMarkdown('<' + tag + '>open')), '<' + tag + '>open');
  }
  const code = parseMarkdown('<code>@Alex **bold** https://example.org/ <b>text</b> `a`</code>', { names: ['Alex'] });
  assert.equal(visibleText(code), '@Alex **bold** https://example.org/ <b>text</b> `a`');
  assert.deepEqual(visibleLinks(code), []);
  assert.equal(mentions(code, 'Alex'), false);
  const text = '<details><summary>Read <b>more</b></summary>Line<br>next<hr>last</details>';
  assert.equal(visibleText(parseMarkdown(text)), 'Read more\nLine\nnext\nlast');
  assert.equal(inline(text)[0].c[0].t, 'summary');
  for (const raw of ['<b id=x>foo</b>', '<i class="a">foo</i>', '<kbd onclick="run()">x</kbd>', '<img src=https://example.org/a.png>',
    '<a href="https://example.org">x</a>', '<summary>text</summary>', '<br title="x">', '<style>red</style>', '<svg onload=run()>',
    '<video>', '<audio>', '<iframe>', '<script>', '<form>', '<input>', '<math>', '<b>unclosed']) {
    const b = parseMarkdown(raw);
    assert.equal(visibleText(b), raw);
    assert.deepEqual(visibleLinks(b), []);
  }
  assert.equal(visibleText(parseMarkdown('<details>'.repeat(7) + 'x' + '</details>'.repeat(7))), '<details>x</details>');
});

test('a details disclosure can hold a list, a table, fenced code and spoilers', () => {
  for (const join of ['', '\n']) {
    const body = '<details>' + join + '<summary>More **info**</summary>\n- @Alex\nA|B\n---|---\n1|2\n```\n</details>\n```\n||\nsecret\n||\n</details>\nend';
    const blocks = parseMarkdown(body, { names: ['Alex'] });
    assert.deepEqual(blocks.map(b => b.type), ['details', 'para']);
    assert.deepEqual(blocks[0].children.map(b => b.type), ['para', 'list', 'table', 'code', 'spoiler']);
    assert.ok(mentions(blocks, 'Alex') && hasSpoiler(blocks));
    assert.equal(visibleText(blocks), 'More info\n@Alex\nA\tB\n1\t2\n</details>\n' + CONCEALED + '\nend');
  }
  assert.equal(visibleText(parseMarkdown('<details>\n- item')), '<details>\nitem');
});

test('extracting a summary cannot expose text after an old spoiler opener', () => {
  for (const body of [
    '<details>\n<summary>||</summary>\nQuiet test word\n</details>',
    '<DETAILS><SUMMARY>||</SUMMARY>\nQuiet test word\n</DETAILS>',
  ]) {
    const blocks = parseMarkdown(body);
    assert.ok(hasSpoiler(blocks));
    assert.doesNotMatch(exposed(blocks), /Quiet test word/);
    assert.doesNotMatch(visibleText(blocks), /Quiet test word/);
  }
});

test('spoilers conceal every new block and inline pattern before tags can pair', () => {
  const hidden = 'secret @Alex https://example.org/private';
  for (const source of [
    '||\n# H\n-# ' + hidden + '\n---\nA|B\n---|---\n' + hidden + '|cell\n||',
    '>>> Note\n||\n' + hidden + '\n||',
    '<details>\n<summary>||' + hidden + '||</summary>\n- ||' + hidden + '\n</details>\n' + hidden,
    'A|B\n---|---\n||' + hidden + '|more\n' + hidden + '|last\n# ' + hidden,
    '- [x] ||' + hidden + '\n  1. ' + hidden + '\n- [ ] ' + hidden,
    '<details><summary>||' + hidden + '||</summary>||' + hidden + '</details>',
    '<mark>||' + hidden + '</mark>||', '||<small>' + hidden + '||</small>',
    '<code>||' + hidden + '||</code>', '<b title="||' + hidden + '">', '<b>||' + hidden,
    '`before\n# older ` ||' + hidden + '`', '||<code>' + hidden + '</code>||',
    '||\n' + '<details>'.repeat(300) + hidden + '</details>'.repeat(300) + '\n||',
    '||\n- [x] ' + hidden + '\n>>> ' + hidden + '\n||',
  ]) {
    const blocks = parseMarkdown(source, { names: ['Alex'] });
    assert.ok(hasSpoiler(blocks), source);
    assert.equal(mentions(blocks, 'Alex'), false, source);
    assert.deepEqual(visibleLinks(blocks), [], source);
    for (const view of [visibleText(blocks), excerpt(blocks), exposed(blocks)]) assert.doesNotMatch(view, /secret|@Alex|private/, source);
  }
});

test('autolinks: http(s) only, trailing punctuation trimmed, balanced parentheses kept', () => {
  assert.deepEqual(visibleLinks(parseMarkdown('see https://example.com/a_(b), and <https://x.test/p?q=1>.')),
    ['https://example.com/a_(b)', 'https://x.test/p?q=1']);
  assert.deepEqual(visibleLinks(parseMarkdown('(https://example.com/path)')), ['https://example.com/path']);
  assert.deepEqual(visibleLinks(parseMarkdown('http://lan.local:8080/x!')), ['http://lan.local:8080/x']);
  assert.equal(safeHref('javascript:alert(1)'), null);
  assert.equal(safeHref('data:text/html,<script>alert(1)</script>'), null);
  assert.equal(safeHref('https://user:pw@evil.test/'), null);
  assert.equal(safeHref('https://ok.test/\u0000'), null);
  assert.equal(safeHref('vbscript:x'), null);
  assert.equal(safeHref('https://ok.test/a b'), null);
});

test('XSS attempts parse to plain text, never markup or unsafe links', () => {
  const attacks = [
    '<img src=x onerror=alert(1)>',
    '<script>alert(document.cookie)</script>',
    '[click](javascript:alert(1))',
    '<javascript:alert(1)>',
    'javascript:alert(1)',
    'JaVaScRiPt:alert(1)',
    '<a href="javascript:alert(1)">x</a>',
    '"><svg onload=alert(1)>',
    '**<b onmouseover=alert(1)>bold</b>**',
    '`</code><script>alert(1)</script>`',
    '```html\n<script>alert(1)</script>\n```',
    'https://ok.test/"onmouseover="alert(1)',
    "https://ok.test/'><script>",
    '<data:text/html;base64,PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg==>',
    '||<iframe src=javascript:alert(1)>||',
    '@<img src=x onerror=alert(1)>',
    ':<script>:',
  ];
  for (const attack of attacks) {
    const blocks = parseMarkdown(attack, { names: ['Jamie'] });
    walk(blocks, (n) => {
      assert.ok(KNOWN.has(n.t), 'unknown node ' + n.t);
      if (n.t === 'link') {
        assert.match(n.href, /^https?:\/\//, attack);
        assert.doesNotMatch(n.href, /["'<>\s]/, attack);
        assert.equal(safeHref(n.href), n.href);
      }
    });
    // Nothing is lost or invented: the plain text is the input minus markdown syntax.
    assert.ok(visibleText(blocks).length <= attack.length);
  }
  assert.deepEqual(visibleLinks(parseMarkdown('[click](javascript:alert(1))')), []);
  assert.equal(visibleText(parseMarkdown('<img src=x onerror=alert(1)>')), '<img src=x onerror=alert(1)>');
});

test('mentions of known names only, at word starts', () => {
  const names = ['Jamie', 'Mara Lee', 'Jules'];
  const nodes = inline('@Jamie can you and @mara lee look? not @Jamiex or me@Jules', { names });
  assert.deepEqual(nodes.filter((n) => n.t === 'mention').map((n) => n.name), ['Jamie', 'Mara Lee']);
  assert.ok(mentions(parseMarkdown('hey @jamie!', { names }), 'Jamie'));
  assert.ok(!mentions(parseMarkdown('`@Jamie` in code', { names }), 'Jamie'));
  assert.ok(!mentions(parseMarkdown('no mention', { names }), 'Jamie'));
  // A mention inside a concealed spoiler does not count until it is revealed.
  for (const body of ['||@Jamie||', 'look ||at @Jamie|| now', '||line one\n@Jamie||']) {
    const blocks = parseMarkdown(body, { names });
    assert.ok(!mentions(blocks, 'Jamie'), body);
    assert.ok(mentions(blocks, 'Jamie', { has: () => true }), body + ' revealed');
  }
  assert.ok(mentions(parseMarkdown('@Jamie ||and more||', { names }), 'Jamie'));
});

test('shortcodes become emoji nodes', () => {
  assert.deepEqual(inline('nice :fire: :not a code:').filter((n) => n.t === 'emoji'), [{ t: 'emoji', code: 'fire', v: ':fire:' }]);
});

test('nested emphasis closes on shared and adjacent delimiters', () => {
  const cases = {
    '***x***': 'em(strong(x))',
    '**_x_**': 'strong(em(x))',
    '_**x**_': 'em(strong(x))',
    '**a *b***': 'strong(a  + em(b))',
    '*a **b***': 'em(a  + strong(b))',
    '***a* b**': 'strong(em(a) +  b)',
    '~~**x**~~': 'del(strong(x))',
    '||**x**||': 'spoiler(strong(x))',
    '__*x*__': 'u(em(x))',
    '**a** **b**': 'strong(a) +   + strong(b)',
    '||a||||b||': 'spoiler(a) + spoiler(b)',
    '|||a|||': '| + spoiler(a) + |',
    '*a `*` b*': 'em(a  + code:* +  b)',
    '2*3*4': '2 + em(3) + 4',
  };
  for (const [text, want] of Object.entries(cases)) assert.equal(shape(inline(text)), want, text);
  // Intraword underscores, lone or spaced delimiters and unclosed runs stay literal.
  for (const text of ['snake_case_name', 'a__b__c', '2 * 3 * 4', '~a~', '|a|', '**a', 'a**', '** a **', '~~~']) {
    assert.deepEqual(inline(text), [{ t: 'text', v: text }], text);
  }
  // Nesting is bounded (MAX_DEPTH): the innermost pairs win, the rest is text.
  const deep = '*a *b *c *d *e *f *g *h* g* f* e* d* c* b* a*';
  const nest = (nodes) => Math.max(0, ...nodes.map((n) => n.c ? 1 + nest(n.c) : 0));
  assert.equal(nest(inline(deep)), 6);
  assert.equal(visibleText(parseMarkdown(deep)).replaceAll('*', '').replace(/\s+/g, ''), deep.replaceAll('*', '').replace(/\s+/g, ''));
});

test('code spans close only on a run of the same length', () => {
  assert.deepEqual(inline('`` a ` b ``'), [{ t: 'code', v: 'a ` b' }]);
  assert.deepEqual(inline('``a ` b``'), [{ t: 'code', v: 'a ` b' }]);
  assert.deepEqual(inline('`a``'), [{ t: 'text', v: '`a``' }]);
  // A single ` skips the `` run and closes on the next single one.
  assert.deepEqual(inline('`a `` b` c'), [{ t: 'code', v: 'a `` b' }, { t: 'text', v: ' c' }]);
  assert.deepEqual(inline('```a`` b```').map((n) => n.t), ['code']);
  assert.equal(shape(inline('**`**`**')), 'strong(code:**)');
});

test('spoilers never leak into previews, plain text or excerpts', () => {
  const urls = ['https://x.test/a.png', 'https://x.test/a.mp4', 'https://youtu.be/dQw4w9WgXcQ'];
  for (const url of urls) {
    assert.deepEqual(visibleLinks(parseMarkdown('look ||' + url + '||')), [], url);
    assert.deepEqual(visibleLinks(parseMarkdown('||**nested <' + url + '>**||')), [], url);
    assert.deepEqual(visibleLinks(parseMarkdown('> quoted ||' + url + '||')), [], url);
    assert.deepEqual(visibleLinks(parseMarkdown('look ' + url)), [url], url);
    assert.deepEqual(visibleLinks(parseMarkdown('**look** ' + url + ' ||secret||')), [url], url);
  }
  const blocks = parseMarkdown('the killer is ||Colonel Mustard in the library|| ok');
  assert.equal(visibleText(blocks), 'the killer is ' + CONCEALED + ' ok');
  assert.equal(excerpt(blocks), 'the killer is ' + CONCEALED + ' ok');
  // The placeholder is the same whatever the hidden length.
  assert.equal(visibleText(parseMarkdown('||a||')), visibleText(parseMarkdown('||' + 'a'.repeat(500) + '||')));
  assert.ok(!visibleText(parseMarkdown('> ||hidden||\n- ||also hidden||')).includes('hidden'));
});

test('a URL stops where an open spoiler, strike or emphasis closes', () => {
  const yt = 'https://youtu.be/dQw4w9WgXcQ';
  const cases = {
    ['||' + yt + '||x']: ['spoiler(link:' + yt + ') + x', []],
    ['||' + yt + '||.']: ['spoiler(link:' + yt + ') + .', []],
    ['||' + yt + '||, then more']: ['spoiler(link:' + yt + ') + , then more', []],
    ['see ||' + yt + '||and ' + yt]: ['see  + spoiler(link:' + yt + ') + and  + link:' + yt, [yt]],
    ['||**' + yt + '**||x']: ['spoiler(strong(link:' + yt + ')) + x', []],
    ['**||' + yt + '||**x']: ['strong(spoiler(link:' + yt + ')) + x', []],
    ['~~' + yt + '~~x']: ['del(link:' + yt + ') + x', [yt]],
    ['*' + yt + '*x']: ['em(link:' + yt + ') + x', [yt]],
    ['||a ' + yt + '?t=1||b']: ['spoiler(a  + link:' + yt + '?t=1) + b', []],
  };
  for (const [text, [want, previews]] of Object.entries(cases)) {
    const blocks = parseMarkdown(text);
    assert.equal(shape(blocks[0].children), want, text);
    assert.deepEqual(visibleLinks(blocks), previews, text);
    if (!previews.length) assert.ok(!excerpt(blocks).includes('youtu'), text);
  }
  // A bare URL running into an opener is not linked: a link to its first
  // half would go somewhere else. The opener still hides the rest.
  assert.equal(shape(inline('https://x.test/a||b')), 'https://x.test/a + spoiler(b)');
  assert.equal(shape(inline('see (https://x.test/a|||b c')), 'see (https://x.test/a| + spoiler(b c)');
  assert.deepEqual(visibleLinks(parseMarkdown('go https://x.test/a||b.gif now')), []);
  // <https://…> is one token: it links to the whole URL, bars and all, and
  // never pairs with anything.
  assert.equal(shape(inline('<https://x.test/a||b>')), 'link:https://x.test/a||b');
  assert.equal(inline('<https://x.test/a||b>')[0].href, 'https://x.test/a||b');
  assert.equal(shape(inline('x ||<https://x.test/a||b>|| y')), 'x  + spoiler(link:https://x.test/a||b) +  y');
  assert.equal(shape(inline('||a <https://x.test/||> b||')), 'spoiler(a  + link:https://x.test/|| +  b)');
  // A bare URL with a bar anywhere in it (literal or escaped) links nowhere:
  // all of it stays plain text, since any link would be to a cut-down
  // address. <https://…> is the way to link one.
  const plain = (text, want) => {
    const blocks = parseMarkdown(text);
    assert.equal(shape(blocks[0].children), want, text);
    assert.deepEqual(visibleLinks(blocks), [], text);
  };
  plain('https://x.test/a\\||b.gif', 'https://x.test/a||b.gif');
  plain('see https://x.test/a\\|\\|b.gif now', 'see https://x.test/a||b.gif now');
  plain('https://x.test/a|b.gif', 'https://x.test/a|b.gif');
  plain('(https://x.test/a)|', '(https://x.test/a)|');
  plain('go https://x.test/a.gif\\| now', 'go https://x.test/a.gif| now');
  // An escape right after a URL cuts it the same way.
  plain('https://x.test/a\\_b.gif', 'https://x.test/a_b.gif');
  // The rejected candidate runs on across escapes to its boundary, so no
  // later part of it links (round 7).
  plain('https://x.test/a\\|https://y.test/b.gif', 'https://x.test/a|https://y.test/b.gif');
  plain('https://x.test/a\\|\\|https://y.test/b.gif', 'https://x.test/a||https://y.test/b.gif');
  plain('https://x.test/a\\_x\\_https://y.test/b.gif', 'https://x.test/a_x_https://y.test/b.gif');
  plain('https://x.test/a|b\\|https://y.test/c.gif', 'https://x.test/a|b|https://y.test/c.gif');
  plain('see https://x.test/a\\|*https://y.test/b.gif* now', 'see https://x.test/a|*https://y.test/b.gif* now');
  // Its boundary ends the carry: what follows white space is a URL again.
  const after = parseMarkdown('https://x.test/a\\|b https://y.test/c.gif');
  assert.equal(shape(after[0].children), 'https://x.test/a|b  + link:https://y.test/c.gif');
  assert.deepEqual(visibleLinks(after), ['https://y.test/c.gif']);
  // An escape before a URL is not part of it.
  assert.deepEqual(visibleLinks(parseMarkdown('x\\|https://y.test/b.gif')), ['https://y.test/b.gif']);
  // Many escapes in one candidate stay linear.
  const escapes = parseMarkdown('https://x.test/a' + '\\|b'.repeat(9000) + ' https://y.test/c.gif');
  assert.deepEqual(visibleLinks(escapes), ['https://y.test/c.gif']);
  // Inside a block spoiler bars are content: a URL holding them is text too,
  // before and after the reveal.
  for (const body of ['https://x.test/a||b', 'https://x.test/a||', 'https://x.test/a.gif||']) {
    const inBlock = parseMarkdown('||\n' + body + '\n||');
    assert.equal(shape(inBlock[0].children[0].children), body);
    assert.deepEqual(visibleLinks(inBlock), []);
  }
  // Bars beside a URL but outside it leave it linked: a closer ends it, and
  // a bar before it or after white space is not part of it.
  assert.equal(shape(inline('a|https://x.test/b c')), 'a| + link:https://x.test/b +  c');
  assert.equal(shape(inline('https://x.test/b |c')), 'link:https://x.test/b +  |c');
  assert.equal(shape(inline('\\|https://x.test/b')), '| + link:https://x.test/b');
  // Many URL candidates and one bar at the end: still one pass.
  const many = 'https://x.test/a '.repeat(2000) + '|';
  assert.equal(visibleLinks(parseMarkdown(many)).length, 2000);
  // The spoiler's own reply excerpt shows only the placeholder.
  assert.equal(excerpt(parseMarkdown('watch ||' + yt + '||now')), 'watch ' + CONCEALED + 'now');
});

test('a spoiler across lines hides every block inside it', () => {
  const url = 'https://example.invalid/reveal.png';
  const spoiler = SLASH_COMMANDS.find((c) => c.name === 'spoiler').text;
  const cases = [
    // /spoiler with a quote, a list and a code fence inside.
    spoiler('look\n> ' + url + '\n- item ' + url + '\n```js\nlet x = "' + url + '" || 1\n```\nend'),
    // A fence the command left open is closed first.
    spoiler('a\n```\n' + url),
    // Typed by hand.
    '||secret line\n> ' + url + '||',
    '||\n- ' + url + '\n1. two\n||',
    'before ||start\n```\n' + url + '\n```\nend|| after',
    '> ||quoted start\n> ' + url + '||',
  ];
  for (const text of cases) {
    const blocks = parseMarkdown(text);
    assert.deepEqual(visibleLinks(blocks), [], text);
    assert.ok(!visibleText(blocks).includes('example.invalid'), text);
    assert.ok(!excerpt(blocks).includes('example.invalid'), text);
    assert.ok(!exposed(blocks).includes('example.invalid') && !exposed(blocks).includes('secret'), text);
  }
  // /spoiler: one block holding the same blocks as without it.
  const inside = parseMarkdown(spoiler('look\n> quoted\n- item\n```js\na || b\n```'));
  assert.deepEqual(inside.map((b) => b.type), ['spoiler']);
  assert.deepEqual(inside[0].children.map((b) => b.type), ['para', 'quote', 'list', 'code']);
  assert.equal(inside[0].children[3].text, 'a || b', 'code inside keeps its bars, unescaped');
  // Pieces of one spoiler in different blocks share its g (one reveal).
  const pieces = parseMarkdown('||secret line\n> ' + url + '||');
  assert.deepEqual(pieces.map((b) => b.type), ['para', 'spoiler']);
  assert.equal(pieces[0].children[0].g, pieces[1].g);
  // Inline pairs stay on one line: an opener without a closer on its line
  // hides the rest of the message (fail closed), its later bars included.
  const around = parseMarkdown('before ||a\nb|| after');
  assert.equal(shape(around[0].children), 'before  + spoiler(a\nb|| after)');
  assert.equal(visibleText(around), 'before ' + CONCEALED);
  // Bars alone on their lines make a block between them.
  assert.deepEqual(parseMarkdown('intro\n||\nhidden\n||\noutro').map((b) => b.type), ['para', 'spoiler', 'para']);
  assert.deepEqual(parseMarkdown('x ||y|| z')[0].children.map((n) => n.t), ['text', 'spoiler', 'text']);
  // Bars in code, escaped bars and spaced bars do not open a spoiler.
  for (const text of ['`a || b`\nnext ` || c`', 'a \\|| b\nc \\||', 'x || y\nz || w', '```\n||\nmid\n||\n```']) {
    const blocks = parseMarkdown(text);
    assert.equal(exposed(blocks), JSON.stringify(blocks), text);
  }
  // Nested on one line: an inline spoiler inside a longer one is part of it.
  assert.equal(shape(inline('||a ||b|| c||')), 'spoiler(a  + spoiler(b) +  c)');
  assert.equal(shape(inline('||a ||b|| c\nd||')), 'spoiler(a  + spoiler(b) +  c\nd||)');
  // Only a top-level line of bars delimits a block: not one in a quote, a
  // list or a fence, and every other bar inside a block is content.
  const nested = parseMarkdown('||\n> ||\n- ||\n```\n||\n```\nin ||a|| b||\n||\nafter');
  assert.deepEqual(nested.map((b) => b.type), ['spoiler', 'para']);
  assert.deepEqual(nested[0].children.map((b) => b.type), ['quote', 'list', 'code', 'para']);
  assert.equal(shape(nested[0].children[3].children), 'in ||a|| b||');
  assert.equal(visibleText(nested), CONCEALED + '\nafter');
});

// Sol's round-4 repros, kept as fixed cases. None may show the GIF, in the
// text, the links (previews, GIF index) or anywhere outside a spoiler node.
test('spoiler regressions: code that crosses the edges, the emphasis cap, /spoiler code', () => {
  const gif = 'https://x.test/leak.gif';
  const spoiler = SLASH_COMMANDS.find((c) => c.name === 'spoiler').text;
  const cases = [
    // A: bars inside a quoted fence inside a spoiler, the image after the fence.
    '||\n> ```\n> expression||\n> ```\n' + gif + '\n||',
    '||\n> ```\n> expression||\n> ```\n> ' + gif + '\n||',
    'see ||this\n> ```\n> expression||\n> ```\n' + gif + '||',
    spoiler('> ```\n> expression||\n> ```\n' + gif),
    // B: a code span across a newline holding bars.
    '||secret `a\nb||` ' + gif + '||',
    '||\nx `a\nb||` y\n' + gif + '\n||',
    '> ||secret `a\n> b||` ' + gif + '||',
    // The emphasis cap: 128 and more unmatched openers before the URL.
    spoiler('**open '.repeat(128) + gif),
    spoiler('**open '.repeat(300) + gif),
    '||' + '**open '.repeat(200) + gif + '||',
    '||' + '~~a '.repeat(200) + '*b '.repeat(200) + gif + '||',
  ];
  for (const text of cases) {
    const blocks = parseMarkdown(text);
    assert.deepEqual(visibleLinks(blocks), [], text);
    assert.ok(!visibleText(blocks).includes('x.test') && !excerpt(blocks, 500).includes('x.test'), text);
    assert.ok(!exposed(blocks).includes('x.test'), text);
  }
  // /spoiler keeps code exactly: no escapes inside fences, quoted fences or spans.
  const typed = '> ```\n> left || right\n> ```\nand `left || right` and ``a|`|b``';
  const sent = parseMarkdown(spoiler(typed));
  assert.equal(visibleText(sent), CONCEALED);
  assert.deepEqual(codes(sent), codes(parseMarkdown(typed)));
  assert.deepEqual(codes(sent), ['a|`|b', 'left || right', 'left || right']);
  // And a single line with a code span takes the block form, unescaped.
  assert.deepEqual(codes(parseMarkdown(spoiler('use `a || b` here'))), ['a || b']);
});

// Sol's round-5 repros: a line separator inside a quoted fence, and bars
// with a quote or list prefix inside a block spoiler.
test('spoiler regressions: one line splitter, block spoilers closed only by a top-level || line', () => {
  const gif = 'https://x.test/private.gif';
  const odd = ['\u2028', '\u2029', '\u0085', '\v', '\f', '\r'];
  const cases = [
    '||\n> - ||\n> - ' + gif + '\n||',
    '||\n> ||\n' + gif + '\n||',
    '||\n> ||\n' + gif,
    '||\n- ||\n' + gif + '\n||',
    '||\n1. a ||\n> > ||\n' + gif + '\n||',
    '||\n  > ||  \n' + gif + '\n||',
  ];
  for (const ch of odd) {
    cases.push('||\n> ```\n> a' + ch + 'b||\n> ```\n' + gif + '\n||');
    cases.push('||\n> a' + ch + 'b||\n' + gif + '\n||');
    cases.push('||\n' + ch + '||\n' + gif + '\n||');
    cases.push('||\n||' + ch + '\n' + gif + '\n||');
    cases.push('x ||a' + ch + '\n' + gif);
    cases.push('||' + ch + '\n' + gif + '\n||');
  }
  // (\r right before \n is a real \r\n line break, so not a case of its own.)
  for (const text of cases.filter((t) => !t.includes('\r\n'))) {
    const blocks = parseMarkdown(text);
    assert.deepEqual(visibleLinks(blocks), [], JSON.stringify(text));
    assert.ok(!exposed(blocks).includes('x.test') && !excerpt(blocks, 500).includes('x.test'), JSON.stringify(text));
  }
  // Those characters are ordinary: they do not end a quote, a list item or a
  // fence line, and \r is a line break only as \r\n.
  for (const ch of odd) {
    const quoted = parseMarkdown('> a' + ch + 'b\n> c');
    assert.deepEqual(quoted.map((b) => b.type), ['quote'], JSON.stringify(ch));
    assert.equal(visibleText(quoted), 'a' + ch + 'b\nc');
    assert.equal(parseMarkdown('- a' + ch + 'b')[0].type, 'list');
    assert.equal(parseMarkdown('```\na' + ch + 'b\n```')[0].text, 'a' + ch + 'b');
  }
  assert.deepEqual(parseMarkdown('> a\r\n> b').map((b) => b.type), ['quote']);
  assert.equal(visibleText(parseMarkdown('> a\r\n> b')), 'a\nb');
});

test('fail closed: an opener without a closer hides the rest of the message', () => {
  const gif = 'https://x.test/leak.gif';
  for (const text of ['x ||y ' + gif, 'x ||y\n\n> ' + gif + '\n- ' + gif, '||\n' + gif, 'ok\n||\n```\ncode\n```\n' + gif,
    // Stray bars inside a block spoiler stay inside it.
    '||\nfoo|| bar\n' + gif + '\n||', '||\na||b ' + gif + ' c||\n' + gif + '\n||', '||\n> foo||\n' + gif + '\n||']) {
    const blocks = parseMarkdown(text);
    assert.deepEqual(visibleLinks(blocks), [], text);
    assert.ok(!exposed(blocks).includes('x.test'), text);
  }
  // Nothing after an opener: nothing to hide, so the bars are text.
  assert.equal(visibleText(parseMarkdown('ok ||')), 'ok ||');
  assert.equal(visibleText(parseMarkdown('ok\n||')), 'ok\n||');
});

// Property test: random spoilers built from quotes, fences, code spans (also
// across lines), long unmatched emphasis runs, bars in code, escaped bars,
// URLs, lists, mentions and emoji. Every token inside a spoiler is "zq<n>x";
// none may reach the visible text, the visible links, an excerpt or any part
// of the tree outside a spoiler node. /spoiler must also keep all code exact.
test('fuzz: nothing inside a spoiler is ever visible, and /spoiler keeps code', () => {
  // CHAT_FUZZ_SEED=<n> tries another seed.
  let seed = Number(process.env.CHAT_FUZZ_SEED) || 0x5eed;
  const rand = () => { seed = (seed * 1664525 + 1013904223) >>> 0; return seed / 2 ** 32; };
  const pick = (list) => list[Math.floor(rand() * list.length)];
  const spoiler = SLASH_COMMANDS.find((c) => c.name === 'spoiler').text;
  const body = (stray) => {
    let n = 0;
    const z = () => 'zq' + (n++) + 'x';
    const frags = [
      () => z(),
      () => 'https://leak.test/' + z() + '.gif',
      () => '<https://leak.test/' + z() + '.png>',
      () => '`' + z() + ' || ' + z() + '`',
      () => '`' + z() + '\n' + z() + '||`',
      () => '``' + z() + '||`||``',
      () => '\\||' + z(),
      () => z() + '\\|\\|',
      () => '**open '.repeat(Math.floor(rand() * 300)) + z(),
      () => '__' + z() + ' ~~' + z() + ' _' + z() + ' *' + z(),
      () => '||' + z() + '||',
      () => '|' + z() + '|',
      () => '\n```\n' + z() + '||\n||\nhttps://leak.test/' + z() + '.gif\n```\n',
      () => '\n> ```\n> expression||\n> ' + z() + '\n> ```\n',
      () => '\n> ' + z() + ' `a\n> b||` https://leak.test/' + z() + '.gif\n',
      () => '\n- ' + z() + '\n1. ' + z() + '\n',
      () => '\n\n',
      () => ':' + z() + ':',
      () => '@Jamie ' + z(),
      // Bars behind a quote or list prefix: never a block spoiler's edge.
      () => '\n> ||\n' + z(),
      () => '\n> - ||\n> - https://leak.test/' + z() + '.gif\n',
      () => '\n- ||\n- ' + z() + '\n',
      () => '\n1. ||' + z() + '\n',
      () => '\n> > ||\nhttps://leak.test/' + z() + '.gif',
      () => '\n  > ||  \n' + z(),
      // Quote, list and fence nested in each other.
      () => '\n> - ' + z() + '\n> > ```\n> > ' + z() + '||\n> > ||\n> > ```\n> > - ||' + z() + '\n',
      () => '\n> 1. `' + z() + '\n> 2. ||`\n> ```\n> ||\n> ```\n',
    ];
    // Unbalanced bars: only where a block spoiler must keep them inside.
    if (stray) frags.push(() => z() + '|| ' + z(), () => 'a||' + z(), () => z() + '||');
    const parts = [z()];
    for (let i = 1 + Math.floor(rand() * 8); i > 0; i--) parts.push(sprinkle(pick(frags)()));
    parts.push(z());
    return parts.join(' ');
  };
  // U+2028, U+2029, U+0085, \v, \f and \r are ordinary characters: drop them
  // anywhere in a fragment, except where they would change what the fragment
  // is (inside a ``` line, a backtick or bar run, after a backslash, right
  // before bars, which a non-space lets close, or \r before \n, which is a
  // line break).
  const ODD = [' ', ' ', '\u0085', '\v', '\f', '\r'];
  const sprinkle = (frag) => {
    for (let k = Math.floor(rand() * 4); k > 0; k--) {
      const at = Math.floor(rand() * (frag.length + 1));
      const ch = pick(ODD);
      const lineStart = frag.lastIndexOf('\n', at - 1) + 1, lineEnd = frag.indexOf('\n', at);
      const line = frag.slice(lineStart, lineEnd < 0 ? frag.length : lineEnd);
      const a = frag[at - 1], b = frag[at];
      if (line.includes('```') || (a === b && a === '`') || b === '|' || a === '\\' || (ch === '\r' && b === '\n')) continue;
      frag = frag.slice(0, at) + ch + frag.slice(at);
    }
    return frag;
  };
  const odd = () => (rand() < 0.5 ? pick(ODD).replace('\r', ' ') : '');
  const forms = [
    [false, (b) => 'VISIBLE ||' + b + '|| AFTER'],
    [false, (b) => 'VISIBLE ||' + odd() + b + odd() + '||' + odd() + ' AFTER'],
    [true, (b) => 'VISIBLE\n||\n' + b + '\n||\nAFTER'],
    [true, (b) => 'VISIBLE\n||\n' + odd() + b + odd() + '\n||\nAFTER'],
    [true, (b) => 'VISIBLE\n\n' + spoiler(b)],
    [false, (b) => 'VISIBLE ||' + b],
    [true, (b) => 'VISIBLE\n||\n' + b],
    [false, (b) => ('VISIBLE ||' + b + '||').split('\n').map((line) => '> ' + line).join('\n')],
  ];
  for (let round = 0; round < 3000; round++) {
    const [stray, wrap] = pick(forms);
    const inner = body(stray);
    const text = wrap(inner);
    const blocks = parseMarkdown(text, { names: ['Jamie'] });
    const shown = [visibleText(blocks), ...visibleLinks(blocks), excerpt(blocks, 1000), exposed(blocks)].join('\n');
    assert.ok(!/zq\d/.test(shown), 'leak in ' + JSON.stringify(text));
    assert.ok(visibleText(blocks).includes('VISIBLE'), 'over-concealed ' + JSON.stringify(text));
    if (round % 3 === 0) {
      const sent = parseMarkdown(spoiler(inner), { names: ['Jamie'] });
      assert.equal(visibleText(sent), CONCEALED, JSON.stringify(inner));
      assert.deepEqual(codes(sent), codes(parseMarkdown(inner, { names: ['Jamie'] })), 'code changed in ' + JSON.stringify(inner));
    }
  }
});

test('excerpt: one line, code kept, word-boundary cut with an ellipsis', () => {
  assert.equal(excerpt(parseMarkdown('  hello\n\n**world**  `a  b`\n```js\nlet x\n```')), 'hello world a b let x');
  const long = parseMarkdown('The quick brown fox jumps over the lazy dog and keeps running far beyond the end of the line');
  const short = excerpt(long, 40);
  assert.ok(short.length <= 40, short);
  assert.ok(short.endsWith('…'));
  assert.equal(short, 'The quick brown fox jumps over the lazy…');
  assert.equal(excerpt(long).length <= 80, true);
  // No space to cut at: a hard cut.
  assert.equal(excerpt(parseMarkdown('x'.repeat(100)), 10), 'x'.repeat(9) + '…');
  // Never half a surrogate pair.
  assert.equal(excerpt(parseMarkdown('😀'.repeat(10)), 6), '😀😀…');
  assert.equal(excerpt(parseMarkdown('short')), 'short');
  assert.equal(excerpt([]), '');
});

// The host caps bodies at 32 KiB. Each hostile pattern is timed at that size
// and at a quarter of it: linear parsing takes ~4x as long, quadratic ~16x.
const BODY_LIMIT = 32768;
const fill = (unit, len, prefix = '') => prefix + unit.repeat(Math.ceil(len / unit.length)).slice(0, len - prefix.length);
const PATHOLOGICAL = [
  ['*a'], ['a* '], ['**a'], ['a** '], ['***a'], ['a*b'], ['_a '], [' a_'], ['__a '], ['~~a'], ['a~~ '], ['||a'], ['a|| '],
  ['*a _b ~~c ||d **e __f '], ['*a _b ~~c ||d **e __f *g h* f__ e** d|| c~~ b_ a* '], ['*_~~||**__x__**||~~_* '],
  ['\\*'], ['`a'], ['``a`'], ['` ``a'], ['`'.repeat(7) + 'a'], ['[a'], ['[a](b'], [':a'], [':ab'], ['@'], ['@Jami '],
  ['<http://a'], ['<https://x.test/a '], ['<http://a<'], ['<http://a>'],
  ['(', 'https://x.test/'], [')', 'https://x.test/'], ['()', 'https://x.test/'], ['a(', 'https://x.test/'],
  ['https://x.test/'], ['http://a@'], ['http://a@'.repeat(150) + ' '], ['https://x.test/a.'.repeat(100) + ' '],
  ['h'], ['\n'], ['> '], ['>\n'], ['- a\n'], ['```\n'], ['1. **a\n'],
  ['||a\n'], ['a||\n'], ['||\n'], ['||a\nb||\n'], ['> ||a\n'], ['||a\n```\n'], ['`||`\n||a\n'],
  ['- ||x\n'], ['1. ||x\n'], ['- ||x ||y\n'], ['> - ||x\n'], ['- ||x\n\n'], ['- ||x\n> ||y\n'],
];

// The fastest of nine parses of each text, the texts taken in turn, so a
// burst of load on the machine slows every size alike instead of one.
function fastest(...texts) {
  const parse = (text) => {
    const t0 = performance.now();
    parseMarkdown(text, { names: ['Jamie'] });
    return performance.now() - t0;
  };
  texts.forEach(parse); // warm up
  const best = texts.map(() => Infinity);
  for (let k = 0; k < 9; k++) texts.forEach((text, i) => { best[i] = Math.min(best[i], parse(text)); });
  return best;
}
// Times the texts and checks them with `ok(times)`; measured again (at most
// three times in all) only while the check fails, so a stall of the machine
// does not fail it. The bounds stay those of one measurement: quadratic
// parsing misses them every time, however often it is measured.
function scaling(texts, ok) {
  let times;
  for (let round = 0; round < 3; round++) {
    times = fastest(...texts);
    if (ok(times)) break;
  }
  return times;
}

test('parsing scales linearly up to the body limit', () => {
  for (const [unit, prefix] of PATHOLOGICAL) {
    const label = JSON.stringify((prefix || '') + unit.slice(0, 24));
    const linear = ([quarter, full]) => full < 200 && full < quarter * 8 + 3;
    const [quarter, full] = scaling([fill(unit, BODY_LIMIT / 4, prefix), fill(unit, BODY_LIMIT, prefix)], linear);
    assert.ok(full < 200, `${label}: ${full.toFixed(1)} ms at 32 KiB`);
    assert.ok(full < quarter * 8 + 3, `${label}: ${quarter.toFixed(2)} ms at 8 KiB but ${full.toFixed(2)} ms at 32 KiB`);
  }
});

test('bounded tags, tables and nested lists scale up to the body limit', () => {
  for (const unit of ['<i>', '<details>\n', '<details><summary>x</summary>\n- x\n</details>\n',
    '<kbd>**x**</kbd>', '<i a', '<br>', '| A | B |\n| -- | -- |\n| a | ||hidden|| |\n\n', '- [ ] a\n  1. b\n    * c\n',
    'a|b\n--|--\n' + 'x '.repeat(24) + '| x\n\n', '>>> a\n', '## `a\n||x`\n']) {
    const [small, large] = scaling([fill(unit, 8192), fill(unit, BODY_LIMIT)], ([a, b]) => b < 200 && b < a * 8 + 3);
    assert.ok(large < 200 && large < small * 8 + 3, JSON.stringify(unit) + ' ' + small + ' / ' + large + ' ms');
  }
});

test('a trailing bare bar cannot undo concealment across split code spans', () => {
  const unit = '## `a\n||x`\n';
  // 8192 ends at the standalone ||, 32768 ends at the closing backtick.
  // Both need the same block grammar, including when cut in the next line.
  for (const n of [8192, 16384, 32768]) {
    const blocks = parseMarkdown(fill(unit, n));
    assert.equal(blocks[0].style, 'h2');
    assert.ok(hasSpoiler(blocks));
    assert.doesNotMatch(visibleText(blocks), /x/);
    assert.doesNotMatch(excerpt(blocks), /x/);
  }
});

test('split code spans and open bars scale in quotes, lists, tables and tags', () => {
  for (const unit of ['> ## `a\n> ||x`\n', '- `a\n- ||x`\n', 'A|B\n---|---\n`a|b\n||x`|y\n\n',
    '<details>\n<summary>`a</summary>\n||x`\n</details>\n']) {
    const [small, large] = scaling([fill(unit, 8192), fill(unit, BODY_LIMIT)], ([a, b]) => b < 200 && b < a * 8 + 3);
    assert.ok(large < 200 && large < small * 8 + 3, JSON.stringify(unit) + ' ' + small + ' / ' + large + ' ms');
  }
});

test('unclosed spoilers in list items stay linear and hidden', () => {
  // Each item's opener stays open to the end; a later item is nested in the
  // first MAX_DEPTH of them only, never rebuilt for every earlier one.
  const body = (n) => fill('- ||x\n', n);
  const times = scaling([8192, 16384, 32768].map(body), ([a, , c]) => c < 50 && c < a * 8 + 3);
  const label = times.map((t) => t.toFixed(2)).join(' / ') + ' ms at 8/16/32 KiB';
  assert.ok(times[2] < 50, label);
  assert.ok(times[2] < times[0] * 8 + 3, label);
  const blocks = parseMarkdown(body(32768));
  assert.equal(visibleText(blocks).includes('x'), false);
  assert.equal(excerpt(blocks).includes('x'), false);
  // Every item still renders: the first in one spoiler, the deepest in six.
  const depth = (nodes) => nodes.reduce((d, n) => Math.max(d, n.t === 'spoiler' ? 1 + depth(n.c) : 0), 0);
  const items = blocks[0].items;
  assert.equal(items.length, Math.floor(32768 / 6));
  assert.deepEqual([depth(items[0]), depth(items[1]), depth(items[5]), depth(items[items.length - 1])], [1, 2, 6, 6]);
});

test('interior blank lines stay linear', () => {
  const body = (n) => 'a'.repeat(n) + '\n'.repeat(n - 2) + 'b';
  const [quarter, full] = scaling([body(8192), body(32768)], ([q, f]) => f < 200 && f < q * 8 + 3);
  assert.ok(full < 200, `${full.toFixed(1)} ms`);
  assert.ok(full < quarter * 8 + 3, `${quarter.toFixed(2)} ms at 8 KiB but ${full.toFixed(2)} ms at 32 KiB`);
  for (const text of ['a' + '\n'.repeat(39998) + 'b', '||\na' + '\n'.repeat(39990) + 'b\n||', '> a' + '\n> '.repeat(13000) + 'b']) {
    const t0 = performance.now();
    visibleText(parseMarkdown(text));
    assert.ok(performance.now() - t0 < 200, JSON.stringify(text.slice(0, 6)));
  }
});

test('named links show the real host, enforce security rules and never drop the site in excerpts (W244)', () => {
  const nodes = inline('[Patch notes](https://example.org/patch) are out');
  assert.deepEqual(nodes.map((n) => n.t), ['link', 'text']);
  assert.equal(nodes[0].named, true);
  assert.equal(nodes[0].v, 'Patch notes');
  assert.equal(nodes[0].host, 'example.org');
  assert.equal(nodes[0].href, 'https://example.org/patch');
  assert.equal(visibleText(parseMarkdown('[Patch notes](https://example.org/patch) are out')),
    'Patch notes (https://example.org/patch) are out');
  // The word cut lands inside a link that itself still fits.
  const near = excerpt(parseMarkdown('12345678901234567890123456 [Click](https://evil.example/abc). More words here to fill'), 60);
  assert.ok(near.includes('evil.example') && near.length <= 60, near);
  for (let max = 12; max < 90; max++) {
    const cut = excerpt(parseMarkdown('Look at this [Click me](https://evil.example/abc)!!! More words here to fill the line up'), max);
    assert.ok(cut.length <= max && (!cut.includes('Click') || cut.includes('evil.example')), max + ': ' + cut);
  }
  assert.deepEqual(visibleLinks(parseMarkdown('[Patch notes](https://example.org/patch)')),
    ['https://example.org/patch']);
  // Balanced parentheses, non-default ports, default ports, IDN look-alikes.
  const wiki = inline('[Noise](https://en.wikipedia.org/wiki/Noise_(software))');
  assert.equal(wiki[0].named, true);
  assert.equal(wiki[0].href, 'https://en.wikipedia.org/wiki/Noise_(software)');
  assert.equal(wiki[0].host, 'en.wikipedia.org');
  assert.equal(inline('[Local](http://example.org:8080/a)')[0].host, 'example.org:8080');
  assert.equal(inline('[HTTPS](https://example.org:443/a)')[0].host, 'example.org');
  const idn = inline('[Look-alike](https://аpple.com/login)');
  assert.equal(idn[0].named, true);
  assert.equal(idn[0].host, 'xn--pple-43d.com');
  assert.equal(idn[0].href, 'https://xn--pple-43d.com/login');
  assert.equal(visibleText(parseMarkdown('[Look-alike](https://аpple.com/login)')),
    'Look-alike (https://xn--pple-43d.com/login)');
  // Innocent names, same host, and inline emphasis inside or around a named link.
  for (const ok of [
    '[Release v2.3.0](https://example.org/v2.3.0)',
    '[Dr. Smith](https://example.org/bio)',
    '[example.org](https://example.org/patch)',
    '[**Patch** notes](https://example.org/patch)',
    '**[Patch notes](https://example.org/patch)**',
  ]) {
    const blocks = parseMarkdown(ok);
    const links = [];
    walk(blocks, (n) => { if (n.t === 'link' && n.named) links.push(n); });
    assert.equal(links.length, 1, ok);
  }
  // Security rejections: non-http(s), userinfo, hidden/empty/bidi/control names,
  // misleading address-like names, spoilers inside names, nested links.
  for (const bad of [
    '[click](javascript:alert(1))',
    '[click](data:text/html,hi)',
    '[click](file:///etc/passwd)',
    '[click](mailto:a@example.org)',
    '[click](//evil.example/x)',
    '[click](/relative)',
    '[click](https://good.example@evil.example/)',
    '[click](https://user:pass@evil.example/)',
    '[](https://example.org/)',
    '[   ](https://example.org/)',
    '[\u200b](https://example.org/)',
    '[\u2800](https://example.org/)',
    '[\u3164](https://example.org/)',
    '[\u202ePatch notes](https://example.org/)',
    '[Patch\nnotes](https://example.org/)',
    '[**\u200b**](https://example.org/)',
    '[https://bank.example](https://evil.example/login)',
    '[https://example.org/safe](https://example.org/evil)',
    '[bank.example](https://evil.example/login)',
    '[paypal.com — sign in](https://evil.example/)',
    '[paypal\u2024com](https://evil.example/)',
    '[' + String.fromCodePoint(...[...'paypal'].map(c => 0x1d41a + c.charCodeAt(0) - 97)) + '.' + String.fromCodePoint(...[...'com'].map(c => 0x1d41a + c.charCodeAt(0) - 97)) + '](https://evil.example/)',
    '[\u24df\u24d0\u24e8.\u24d2\u24de\u24dc](https://evil.example/)',
    '[pay\u200bpal.com](https://evil.example/)',
    '[bank**.**example](https://evil.example/)',
    '[аpple.com](https://apple.com/)',
    '[apple.com](https://аpple.com/)',
    '[192.168.1.1](https://evil.example/)',
    '[localhost:8080](https://evil.example/)',
    '[::1](https://evil.example/)',
    '[user@paypal.com](https://evil.example/)',
    '[example.org/safe](https://example.org/evil)',
    '[see:paypal.com](https://evil.example/)',
    '[||secret||](https://example.org/)',
  ]) {
    const blocks = parseMarkdown(bad);
    let namedCount = 0;
    walk(blocks, (n) => { if (n.t === 'link' && n.named) namedCount++; });
    assert.equal(namedCount, 0, 'must reject named link: ' + JSON.stringify(bad));
  }
  // Spoilers around named links hide both label and target.
  const concealed = parseMarkdown('||[secret label](https://secret.example/x)||');
  assert.equal(visibleText(concealed), CONCEALED);
  assert.deepEqual(visibleLinks(concealed), []);
  // Truncated excerpts never show a named link's name without its real site.
  const longLink = parseMarkdown('[Click here right now to claim your very long reward before midnight](https://evil.example/phish)');
  const short = excerpt(longLink, 60);
  assert.ok(short.length <= 60, short);
  assert.ok(short.includes('evil.example'), short);
  const midLink = parseMarkdown('Look at [a very long misleading link title that keeps going](https://evil.example/x)');
  const midShort = excerpt(midLink, 36);
  assert.ok(midShort.length <= 36, midShort);
  assert.ok(midShort.includes('evil.example'), midShort);
  const tinyRoom = parseMarkdown('Prefix text before [some link](https://very-long-hostname.example.org/path)');
  const tinyShort = excerpt(tinyRoom, 25);
  assert.ok(tinyShort.length <= 25, tinyShort);
  assert.ok(!tinyShort.includes('some link'), tinyShort);
  // Whitespace padding inside a label collapses so it cannot push the host away.
  assert.equal(inline('[Patch   notes   ](https://example.org/patch)')[0].v, 'Patch notes');
});

test('pathological input stays fast', () => {
  for (const text of ['*'.repeat(30000), '_a'.repeat(15000), '`'.repeat(30000), '**a'.repeat(10000), '||'.repeat(15000),
    '> '.repeat(5000), 'https://x.test/' + '('.repeat(20000), '@'.repeat(30000), '~~a'.repeat(10000),
    '['.repeat(20000), '[a](https://x.y/'.repeat(2000), '[a](https://user@x.y/a)'.repeat(1400)]) {
    const t0 = performance.now();
    const blocks = parseMarkdown(text, { names: ['Jamie'] });
    visibleText(blocks);
    assert.ok(performance.now() - t0 < 1500, 'slow on ' + text.slice(0, 12) + '…');
  }
});

test('code colouring: comments, strings, numbers, keywords; text round-trips', () => {
  const code = '# Settings → Streaming (browser)\ncodec = "auto"  # hardware AV1\nfps   = 60';
  const tokens = highlight(code, 'toml');
  assert.equal(tokens.map((t) => t[1]).join(''), code);
  assert.deepEqual(tokens.filter((t) => t[0]).map((t) => t[0] + ':' + t[1]),
    ['cm:# Settings → Streaming (browser)', 's:"auto"', 'cm:# hardware AV1', 'n:60']);
  const js = highlight('const x = 0x1F; // note\nreturn "a\\"b"', 'js');
  assert.deepEqual(js.filter((t) => t[0]).map((t) => t[0]), ['k', 'n', 'cm', 'k', 's']);
  assert.equal(highlight('<script>', 'html').map((t) => t[1]).join(''), '<script>');
});

test('grouping follows Discord: author, gap, day, replies and events break', () => {
  const t = new Date(2026, 11, 5, 20, 14).getTime();
  const m = (o) => ({ author_id: 2, created_at_ms: t, ...o });
  assert.ok(continuesGroup(m({}), m({ created_at_ms: t + 60_000 })));
  assert.ok(!continuesGroup(m({}), m({ created_at_ms: t + GROUP_GAP_MS })), 'time gap');
  assert.ok(!continuesGroup(m({}), m({ author_id: 3 })), 'other author');
  assert.ok(!continuesGroup(m({}), m({ reply_to_seq: 4 })), 'reply');
  assert.ok(!continuesGroup(m({ kind: 'live' }), m({})), 'after an event');
  assert.ok(!continuesGroup(m({}), m({ kind: 'live' })), 'an event');
  assert.ok(!continuesGroup(m({}), m({}), { breakBefore: true }), 'NEW divider');
  assert.ok(!continuesGroup(m({ author_id: null }), m({ author_id: null })), 'former members');
  const late = new Date(2026, 11, 5, 23, 58).getTime();
  assert.ok(!continuesGroup(m({ created_at_ms: late }), m({ created_at_ms: late + 3 * 60_000 })), 'midnight');
});

test('slash commands: matching, parsing and text commands', () => {
  assert.deepEqual(slashMatches('/').map((c) => c.name), SLASH_COMMANDS.map((c) => c.name));
  assert.deepEqual(slashMatches('/s').map((c) => c.name), ['stream', 'sound', 'stats', 'shrug', 'spoiler']);
  assert.deepEqual(slashMatches('/gol').map((c) => c.name), ['stream']);
  assert.deepEqual(slashMatches('/shrug x'), []);
  assert.deepEqual(slashMatches('hello'), []);
  assert.equal(parseSlash('/nick  New Name ').args, 'New Name');
  assert.equal(parseSlash('/GOLIVE').command.name, 'stream');
  assert.equal(parseSlash('/unknown thing'), null);
  assert.equal(parseSlash('not / a command'), null);
  const shrug = parseSlash('/shrug ok').command.text('ok');
  assert.equal(visibleText(parseMarkdown(shrug)), 'ok ¯\\_(ツ)_/¯');
  const me = parseSlash('/me waves_hi').command.text('waves_hi \\');
  assert.deepEqual(parseMarkdown(me)[0].children.map((n) => n.t), ['em']);
  assert.equal(visibleText(parseMarkdown(me)), 'waves_hi \\');
  const spoiler = SLASH_COMMANDS.find((c) => c.name === 'spoiler').text('a || b');
  assert.deepEqual(parseMarkdown(spoiler)[0].children.map((n) => n.t), ['spoiler']);
  assert.equal(visibleText([{ type: 'para', children: parseMarkdown(spoiler)[0].children[0].c }]), 'a || b');
  assert.equal(visibleText(parseMarkdown(spoiler)), CONCEALED);
});

const rs = (o = {}) => ({ channel_id: 1, last_read_seq: 0, latest_seq: 0, unread: 0, mentions: 0, level: null, muted: false, mute_left_ms: null, version: 0, change_seq: 0, ...o });

test('read states: the newest of each channel wins', () => {
  const held = rs({ version: 2, latest_seq: 10, change_seq: 5, unread: 3 });
  assert.ok(newerReadState(null, held));
  assert.ok(newerReadState(held, rs({ version: 2, latest_seq: 10, change_seq: 5 })), 'equal counters: accepted');
  assert.ok(newerReadState(held, rs({ version: 3, latest_seq: 11, change_seq: 5 })));
  assert.ok(!newerReadState(held, rs({ version: 1, latest_seq: 12, change_seq: 9 })), 'an older marker version loses');
  assert.ok(!newerReadState(held, rs({ version: 9, latest_seq: 9, change_seq: 9 })), 'an older message view loses');
  assert.ok(!newerReadState(held, rs({ version: 9, latest_seq: 10, change_seq: 4 })), 'an older edit view loses');
  // Equal counters: the later sample wins (a slow reply with a timed mute
  // the host has since seen end does not bring it back).
  const ended = rs({ version: 2, latest_seq: 10, change_seq: 5, sampled_ms: 2_000, muted: false });
  assert.ok(!newerReadState(ended, rs({ version: 2, latest_seq: 10, change_seq: 5, sampled_ms: 1_000, muted: true, muted_until_ms: 1_500, mute_left_ms: 500 })), 'an older sample with tied counters loses');
  assert.ok(newerReadState(ended, rs({ version: 2, latest_seq: 10, change_seq: 5, sampled_ms: 2_000 })), 'the same sample');
  assert.ok(newerReadState(ended, rs({ version: 3, latest_seq: 10, change_seq: 5, sampled_ms: 1_000 })), 'a newer counter wins whatever its sample');
  for (const bad of [null, {}, rs({ unread: -1 }), rs({ level: 'loud' }), rs({ channel_id: 'x' }), rs({ version: 1.5 })]) assert.equal(readState(bad), null);
  assert.equal(readState(rs({ level: 'mentions' })).level, 'mentions');
});

test('read states: a local read hides what it covers until the host confirms', () => {
  const s = rs({ last_read_seq: 4, latest_seq: 9, unread: 5, mentions: 2 });
  assert.equal(withLocalRead(s, undefined), s);
  assert.equal(withLocalRead(s, 3), s);
  assert.deepEqual([withLocalRead(s, 9).unread, withLocalRead(s, 9).mentions, withLocalRead(s, 9).last_read_seq], [0, 0, 9]);
  assert.equal(withLocalRead(s, 7).unread, 5, 'a partial read waits for the host count');
});

test('read states: what the sidebar shows per level and mute', () => {
  const s = (o) => rs({ unread: 4, mentions: 0, ...o });
  assert.deepEqual(unreadView(s()), { level: 'all', muted: false, mentions: 0, bold: true });
  assert.deepEqual(unreadView(s({ mentions: 2 })), { level: 'all', muted: false, mentions: 2, bold: true });
  assert.equal(unreadView(s(), { open: true }).bold, false, 'the open channel shows nothing new');
  assert.equal(unreadView(s({ mentions: 1 }), { open: true }).mentions, 0);
  assert.equal(unreadView(s({ level: 'mentions' })).bold, false, 'only mentions: plain messages stay quiet');
  assert.deepEqual(unreadView(s({ level: 'mentions', mentions: 1 })), { level: 'mentions', muted: false, mentions: 1, bold: true });
  assert.deepEqual(unreadView(s({ level: 'nothing', mentions: 3 })), { level: 'nothing', muted: false, mentions: 0, bold: false });
  assert.deepEqual(unreadView(s({ muted: true })), { level: 'all', muted: true, mentions: 0, bold: false }, 'muted: no bold');
  assert.deepEqual(unreadView(s({ muted: true, mentions: 2 })), { level: 'all', muted: true, mentions: 2, bold: true }, 'muted: a mention its level allows');
  assert.equal(unreadView(s({ muted: true, level: 'nothing', mentions: 2 })).bold, false);
  assert.deepEqual(unreadView(null), { level: 'all', muted: false, mentions: 0, bold: false });
  assert.equal(badgeCount(7), '7');
  assert.equal(badgeCount(100), '99+');
});

test('read states: rail counts', () => {
  const states = new Map([
    [1, rs({ channel_id: 1, unread: 3, mentions: 2 })],
    [2, rs({ channel_id: 2, unread: 1, mentions: 1, muted: true })],
    [3, rs({ channel_id: 3, unread: 5, level: 'nothing', mentions: 4 })],
    [10, rs({ channel_id: 10, unread: 2 })],
    [11, rs({ channel_id: 11, unread: 1, muted: true })],
    [12, rs({ channel_id: 12, unread: 0 })],
  ]);
  assert.deepEqual(railCounts(states, [10, 11, 12]), { dms: 1, mentions: 3 });
  assert.deepEqual(railCounts(states, [10, 11, 12], 1), { dms: 1, mentions: 1 }, 'the open channel counts nothing');
  assert.deepEqual(railCounts(states, [10, 11, 12], 10), { dms: 0, mentions: 3 });
});

test('read states: notifications follow arrivals, not counts (which stop at the cap)', () => {
  const at = (o) => rs({ last_read_seq: 10, latest_seq: 300, unread: 100, mentions: 100, last_other_seq: 300, last_mention_seq: 300, ...o });
  const capped = at();
  assert.equal(arrival(capped, at({ latest_seq: 301, last_other_seq: 301, last_mention_seq: 301 })).kind, 'mention', 'the 101st mention, counts unchanged');
  assert.equal(arrival(capped, at({ latest_seq: 301, last_other_seq: 301 })).kind, 'message', 'a message past the cap');
  assert.equal(arrival(capped, at({ latest_seq: 301 })).kind, null, "the reader's own message");
  assert.equal(arrival(capped, at({ change_seq: 9 })).kind, null, 'an edit: nothing new arrived');
  assert.equal(arrival(capped, at({ latest_seq: 301, last_other_seq: 301, level: 'mentions' })).kind, null, 'level: only @mentions');
  assert.equal(arrival(capped, at({ latest_seq: 301, last_other_seq: 301, last_mention_seq: 301, level: 'nothing' })).kind, null, 'level: nothing');
  const muted = arrival(capped, at({ latest_seq: 301, last_mention_seq: 301, muted: true }));
  assert.deepEqual(muted, { kind: null, notified: 301 }, 'muted: none, but it was seen');
  assert.equal(arrival(capped, at({ latest_seq: 302, last_other_seq: 301 }), muted.notified).kind, null, 'not again once unmuted');
  assert.equal(arrival(capped, at({ last_read_seq: 301, latest_seq: 301, last_other_seq: 301 })).kind, null, 'already read here');
  // A held state saved by an older page names no arrivals: its newest
  // message stands in.
  const old = { channel_id: 1, last_read_seq: 10, latest_seq: 300, unread: 5, mentions: 0, version: 0, change_seq: 0 };
  assert.equal(arrival(old, at({ latest_seq: 300, last_other_seq: 300 })).kind, null);
  assert.equal(arrival(old, at({ latest_seq: 301, last_other_seq: 301, last_mention_seq: 0 })).kind, 'message');
  // A conversation this page did not list yet: anything unread is new.
  assert.equal(arrival({ unread: 0, mentions: 0, last_other_seq: 0, last_mention_seq: 0 }, at({ last_read_seq: 0, latest_seq: 1, last_other_seq: 1, last_mention_seq: 0 })).kind, 'message');
});

test('mentions: the host and the client agree (tests/fixtures/mentions.json)', () => {
  const fixture = JSON.parse(readFileSync(new URL('../tests/fixtures/mentions.json', import.meta.url), 'utf8'));
  const found = (x, out = new Set()) => {
    if (Array.isArray(x)) for (const y of x) found(y, out);
    else if (x && typeof x === 'object') {
      if (x.t === 'mention') out.add(x.name);
      for (const v of Object.values(x)) found(v, out);
    }
    return out;
  };
  for (const { body, expect } of fixture.cases)
    assert.deepEqual([...found(parseMarkdown(body, { names: fixture.names }))].sort(), [...expect].sort(), JSON.stringify(body));
});

test('mentions: the host\'s word table is this engine\'s [\\p{L}\\p{N}_] on every BMP code point', () => {
  const src = readFileSync(new URL('../src/mentions.rs', import.meta.url), 'utf8');
  const body = src.slice(src.indexOf('const WORD_BMP'), src.indexOf('];', src.indexOf('const WORD_BMP')));
  const ranges = [...body.matchAll(/\(0x([0-9A-F]+), 0x([0-9A-F]+)\)/g)].map((m) => [parseInt(m[1], 16), parseInt(m[2], 16)]);
  assert.ok(ranges.length > 100, 'table found');
  const inTable = (c) => ranges.some(([lo, hi]) => lo <= c && c <= hi);
  const word = /[\p{L}\p{N}_]/u;
  const wrong = [];
  for (let c = 0; c < 0x10000; c++) {
    if (c >= 0xD800 && c <= 0xDFFF) continue;
    if (inTable(c) !== word.test(String.fromCharCode(c))) wrong.push(c.toString(16));
  }
  assert.deepEqual(wrong.slice(0, 20), [], wrong.length + ' code points differ');
});

// feedback-1: an image's placeholder takes its exact place; the emoji set
// is the full current one, each with a name, group and (where Unicode has
// them) five skin tones.
test('mediaBox fits an image in 400 × 300 at its shape, 4:3 when unknown', async () => {
  const { mediaBox } = await import('../src/browser/attachments.mjs');
  assert.deepEqual(mediaBox(840, 280), { width: 400, height: 133, known: true });
  assert.deepEqual(mediaBox(300, 900), { width: 100, height: 300, known: true });
  assert.deepEqual(mediaBox(120, 80), { width: 120, height: 80, known: true });
  assert.deepEqual(mediaBox(0, 80), { width: 280, height: 210, known: false });
  assert.deepEqual(mediaBox(undefined, undefined), { width: 280, height: 210, known: false });
});
test('emoji data: the full RGI set, named, grouped, with skin tones', async () => {
  const { EMOJI, EMOJI_GROUPS, EMOJI_UNICODE } = await import('../src/browser/emoji-data.mjs');
  assert.ok(Number(EMOJI_UNICODE) >= 16, EMOJI_UNICODE);
  assert.equal(EMOJI_GROUPS.length, 9);
  assert.ok(EMOJI.length > 1850, String(EMOJI.length));
  const rgi = /^\p{RGI_Emoji}$/v;
  const seen = new Set();
  for (const [emoji, name, keywords, group, tones] of EMOJI) {
    assert.ok(rgi.test(emoji), 'not RGI: ' + emoji);
    assert.ok(!seen.has(emoji), 'twice: ' + emoji);
    seen.add(emoji);
    assert.ok(name && typeof name === 'string', 'unnamed: ' + emoji);
    assert.equal(typeof keywords, 'string');
    assert.ok(Number.isInteger(group) && group >= 0 && group < EMOJI_GROUPS.length);
    if (tones) {
      assert.equal(tones.length, 5, emoji);
      for (const t of tones) assert.ok(rgi.test(t), 'tone not RGI: ' + t);
    }
  }
  for (const e of ['😀', '👍', '🇳🇱', '🏴󠁧󠁢󠁳󠁣󠁴󠁿', '🧑‍🧑‍🧒', '🫩', '❤️‍🔥']) assert.ok(seen.has(e), 'missing ' + e);
  assert.ok(EMOJI.find((r) => r[0] === '👍')[4].includes('👍🏽'));
});
test('/stats is offered (the call screen exists); why it cannot run is said at the time', () => {
  assert.equal(SLASH_COMMANDS.find((c) => c.name === 'stats').needs, undefined);
});

test('mention autocomplete: the "@" being typed, and members best first (W2)', () => {
  const names = ['Rik', 'Mara Lee', 'Jules'];
  assert.deepEqual(mentionQuery('hi @Ri', 6, names), { start: 3, query: 'Ri' });
  assert.deepEqual(mentionQuery('@', 1, names), { start: 0, query: '' });
  // A name with a space keeps the list open while some name starts with it.
  assert.deepEqual(mentionQuery('@Mara L', 7, names), { start: 0, query: 'Mara L' });
  assert.equal(mentionQuery('@Rik is', 7, names), null);
  // Not in an email address, inline code or after a newline.
  assert.equal(mentionQuery('mail me@ri', 10, names), null);
  assert.equal(mentionQuery('`@ri', 4, names), null);
  assert.equal(mentionQuery('@ri\nx', 5, names), null);
  assert.equal(mentionQuery('no mention', 10, names), null);
  const people = [{ id: 1, name: 'Bram' }, { id: 2, name: 'Mara Lee' }, { id: 3, name: 'Rik' }, { id: 4, name: 'Erik' }, { id: 5, name: 'Lee Ann' }];
  assert.deepEqual(mentionMatches(people, 'ri').map((p) => p.name), ['Rik', 'Erik']);
  // The name's start, then a word's start, then anywhere.
  assert.deepEqual(mentionMatches(people, 'lee').map((p) => p.name), ['Lee Ann', 'Mara Lee']);
  assert.equal(mentionMatches(people, '').length, 5);
  assert.equal(mentionMatches(people, '', 2).length, 2);
  assert.deepEqual(mentionMatches(people, 'zz'), []);
});

test('the direct messages inbox orders by activity and finds by name (inbox option A)', () => {
  const dms = [
    { channel_id: 9, name: 'Noor' },
    { channel_id: 8, name: 'Théo', last_activity_ms: 2_000 },
    { channel_id: 7, name: 'Mara', last_activity_ms: 5_000 },
    { channel_id: 6, name: 'Jules', last_activity_ms: 2_000 },
  ];
  // Newest activity first; equal times keep the host's order; no time last.
  assert.deepEqual(inboxEntries(dms).map((d) => d.channel_id), [7, 8, 6, 9]);
  // Without times the host's order stands (newest conversation first).
  assert.deepEqual(inboxEntries(dms.map(({ channel_id, name }) => ({ channel_id, name }))).map((d) => d.channel_id), [9, 8, 7, 6]);
  // Find: case and accents ignored, anywhere in the name.
  assert.deepEqual(inboxEntries(dms, 'theo').map((d) => d.name), ['Théo']);
  assert.deepEqual(inboxEntries(dms, ' AR ').map((d) => d.name), ['Mara']);
  assert.deepEqual(inboxEntries(dms, 'zz'), []);
  assert.deepEqual(inboxEntries(null), []);
  // The input is left as it was.
  assert.equal(dms[0].channel_id, 9);
  const now = 10 * 86_400_000;
  assert.equal(inboxAgo(undefined, now), '');
  assert.equal(inboxAgo(now - 30_000, now), 'now');
  assert.equal(inboxAgo(now + 5_000, now), 'now');
  assert.equal(inboxAgo(now - 8 * 60_000, now), '8m');
  assert.equal(inboxAgo(now - 2 * 3_600_000, now), '2h');
  assert.equal(inboxAgo(now - 86_400_000, now), '1d');
  assert.equal(inboxAgo(now - 15 * 86_400_000, now + 0), '2w');
});

test('emoji search ranks the obvious pick first (W8)', async () => {
  const { EMOJI } = await import('../src/browser/emoji-data.mjs');
  const first = (q) => emojiSearch(EMOJI, q.toLowerCase().split(/\s+/).filter(Boolean))[0]?.[0];
  assert.equal(first('eyes'), '👀');
  assert.equal(first('lol'), '😂');
  assert.equal(first('thumbs up'), '👍');
  assert.equal(first('fire'), '🔥');
  assert.equal(first('heart'), '❤️');
  assert.deepEqual(emojiSearch(EMOJI, ['lol']).slice(0, 3).map((r) => r[0]), ['😂', '🤣', '😆']);
  // A match anywhere still counts, after the whole-word ones.
  const eyes = emojiSearch(EMOJI, ['eye']).map((r) => r[0]);
  assert.ok(eyes.includes('👀') && eyes.length > 3);
  assert.equal(emojiRank(EMOJI.find((r) => r[0] === '👀'), ['qqq']), -1);
});
