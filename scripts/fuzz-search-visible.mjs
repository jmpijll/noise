// Differential fuzz of what search indexes (UX work package 5): the host's
// visible text (src/mentions.rs `visible`, what src/search.rs indexes and
// excerpts) against the client's (src/browser/chat.mjs visibleText, what a
// message shows with its spoilers closed). Bodies are seeded markdown with
// spoilers, code, quotes, lists, emphasis, escapes and links around unique
// secret words (s1, s2, ...); the host must never index a secret word the
// client does not show. Runs the host's ignored test that reads them back.
//
//   node scripts/fuzz-search-visible.mjs [count] [seed]
import { writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { spawnSync } from 'node:child_process';
import { parseMarkdown, visibleLinks, visibleText } from '../src/browser/chat.mjs';

const count = Number(process.argv[2] || 50_000);
let seed = Number(process.argv[3] || 1) >>> 0;
const rand = () => {
  seed = (seed + 0x6d2b79f5) >>> 0;
  let t = seed;
  t = Math.imul(t ^ (t >>> 15), t | 1);
  t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = (list) => list[Math.floor(rand() * list.length)];
let n = 0;
const secret = () => 's' + ++n + 'x';
const tagged = () => {
  const tag = pick(['b', 'strong', 'i', 'em', 'u', 'ins', 's', 'del', 'code', 'kbd', 'sub', 'sup', 'mark', 'small', 'details', 'summary']);
  return pick(['<' + tag + '>', '</' + tag + '>', '<' + tag + ' title="x">', '<' + tag + '>' + secret() + '</' + tag + '>',
    '<' + tag + '>||' + secret() + '||</' + tag + '>', '<code>**' + secret() + '**</code>', '<br>', '<hr>',
    '<details><summary>' + secret() + '</summary>' + secret() + '</details>']);
};
const table = () => '\n| A | B |\n| :--- | ---: |\n| ' + pick(['||', '`', '\\|', '<code>', '']) + secret() +
  ' | ' + secret() + pick(['||', '`', '</code>', '']) + ' |\n';
const piece = () => pick([
  tagged, tagged, tagged, table, () => '\n' + pick(['# ', '## ', '### ', '-# ', '>>> ', '---\n', '- [ ] ', '- [x] ', '- one\n  1. ', '1. two\n    * ']) + secret(),
  () => '\n<details>' + pick(['', '\n']) + '<summary>' + secret() + '</summary>\n- ||' + secret() + '||\n</details>\n',
  () => '\nA|B\n---|---\n' + secret() + '|<code>' + secret() + '</code>\n',
  secret, secret, secret, () => ' ', () => ' ', () => '\n', () => '\n\n', () => '||', () => '||', () => '|', () => '`', () => '``', () => '\n```\n', () => '```',
  () => '\n> ', () => '> ', () => '\n- ', () => '\n1. ', () => '**', () => '*', () => '_', () => '~~', () => '\\', () => '\\||', () => '@Jamie ',
  () => 'https://x.y/' + secret(), () => '<https://x.y/' + secret() + '>', () => '[' + secret() + '](https://x.y/' + secret() + ')',
  () => '[**' + secret() + '**](https://x.y/' + secret() + ')', () => '[' + secret() + '](https://аpple.com/' + secret() + ')',
  () => '[bank.example ' + secret() + '](https://x.y/' + secret() + ')', () => '[||' + secret() + '||](https://x.y/' + secret() + ')',
  () => '[' + secret() + '](https://x.y/a_(b)/' + secret() + ')', () => '[  \u200b  ](https://x.y/' + secret() + ')',
  () => ':wave:', () => '\n||\n', () => '   ',
]);
const words = (text) => new Set((text.toLowerCase().match(/s\d+x/g) || []));
const cases = [];
let hidden = 0;
for (let i = 0; i < count; i++) {
  const body = Array.from({ length: 1 + Math.floor(rand() * 16) }, () => piece()()).join('');
  const blocks = parseMarkdown(body);
  const text = visibleText(blocks).trimEnd();
  const shown = words(text);
  hidden += [...words(body)].filter((w) => !shown.has(w)).length;
  cases.push({ body, shown: [...shown], text, links: visibleLinks(blocks) });
}
const file = join(tmpdir(), `noise-visible-fuzz-${process.pid}.json`);
writeFileSync(file, JSON.stringify({ cases }));
console.log(`${cases.length} bodies, ${hidden} secret words the client hides, in ${file}`);
const run = spawnSync('cargo', ['test', '--locked', '--lib', 'mentions::tests::visible_differential', '--', '--ignored', '--nocapture'], {
  stdio: 'inherit', env: { ...process.env, NOISE_VISIBLE_FUZZ: file }, shell: process.platform === 'win32', windowsHide: true,
});
rmSync(file, { force: true });
process.exit(run.status ?? 1);
