// Differential fuzz of @mention parsing: the client (src/browser/chat.mjs,
// this engine's URL parser and Unicode data) against the host
// (src/mentions.rs). Writes seeded random bodies with the names the client
// finds in each, then runs the host's ignored test that reads them back and
// reports every body where the two disagree.
//
//   node scripts/fuzz-mentions.mjs [count per generator] [seed]
//
// Generators: mixed markdown (code, quotes, lists, spoilers, emphasis,
// escapes, links, shortcodes), astral and other non-BMP or mark characters
// around @ and URLs, and URL-heavy text (IPv4 and IPv6 hosts, IDN, percent
// escapes, ports, user info, autolinks, lengths near the limits).
import { writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { spawnSync } from 'node:child_process';
import { parseMarkdown } from '../src/browser/chat.mjs';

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
const many = (n, f) => Array.from({ length: n }, f).join('');

const names = ['Jamie', 'Jo', 'Jojo', 'Mara Lee', 'Mara', 'Rik', 'Ünal', '𐐀ra', 'Zoë'];
const mention = () => '@' + pick([...names, 'jamie', 'JO', 'mara lee', '𐐨ra', 'Jamies', 'Ri', 'ünal']);
const astral = ['𐐀', '𐐨', '𝒜', '𝟏', '😀', '👍🏽', '𠀀', '🄰', '👩\u200d💻'];
const marks = ['ि', '्', '\u0301', 'Ⓐ', 'ⓩ', 'Ⅳ', '²', '٣', '\u200d', '\u00ad', '\ufeff'];
const letters = ['a', 'Z', 'é', '_', '1', 'ß', 'Ω', 'я', '中', 'ー'];
const punct = [' ', ' ', '\n', '.', ',', '!', '(', ')', '-', '/', ':', '*', '_', '~', '|', '`', '\\', '<', '>', '"', "'", '#', '>', '[', ']'];
const ipv4 = () => pick([
  () => [0, 0, 0, 0].map(() => Math.floor(rand() * 300)).join('.'),
  () => '0x' + Math.floor(rand() * 0xffffffff).toString(16),
  () => String(Math.floor(rand() * 5e9)),
  () => '0' + Math.floor(rand() * 400).toString(8) + '.1',
  () => many(2 + Math.floor(rand() * 4), () => Math.floor(rand() * 300) + '.').slice(0, -1),
  () => 'example.' + Math.floor(rand() * 999),
  () => '1.2.3.0' + Math.floor(rand() * 10),
])();
const ipv6 = () => '[' + pick(['::1', '1:2', '::ffff:1.2.3.4', 'fe80::1%25eth0', '1:2:3:4:5:6:7:8', '1::2::3', ':::', 'g::1', '::1.2.3.999']) + ']';
const idn = () => pick(['bücher.de', 'xn--bcher-kva.de', 'xn--a.com', '例え.テスト', '⒈.com', 'ab\u200dc.com', 'a\u00adb.com', '😀.com',
  'xn--', '-a.com', 'a..b', 'ＡＢＣ.com', 'faß.de', 'ς.gr', 'xn--zca.de', 'a\u0301.com', 'ⓐ.com', '𝒜.com', 'a%41.com', 'exa%00mple.com', 'a b.com', 'a^b.com', 'a|b.com']);
const host = () => pick([ipv4, ipv6, idn, () => pick(['example.com', 'x.y', 'localhost', 'a', ''])])();
const port = () => pick(['', '', ':80', ':65535', ':65536', ':', ':0x10', ':-1', ':99999999999']);
const userinfo = () => pick(['', '', '', 'user@', ':@', 'a:b@', '@', '%40@']);
const path = () => pick(['', '/', '/@Jamie', '/p/@Rik', '/a(b)', '/a)', '/?q=@Jo', '#@Mara', '/' + pick(astral) + '@Jamie', '\\@Jamie', '/a*b*', '/~~x~~']);
const url = () => pick(['http://', 'https://', 'http:/', 'HTTP://', 'http:///', 'http:\\\\']) + userinfo() + host() + port() + path() + pick(['', '.', ')', '!', '*', '|', '>', '`']);
const longUrl = () => 'https://x.y/' + many(1000 + Math.floor(rand() * 1100), () => (rand() < 0.3 ? pick(astral) : 'a')) + pick(['', '@Jamie', ' @Jamie']);

const generators = {
  formatting: () => many(1 + Math.floor(rand() * 10), () => {
    const tag = pick(['b', 'strong', 'i', 'em', 'u', 'ins', 's', 'del', 'code', 'kbd', 'sub', 'sup', 'mark', 'small', 'details', 'summary']);
    const who = mention();
    const linkLabel = pick([who, 'Patch notes', '**' + who + '**', 'bank.example', 'example.org', 'Release v2.3.0', '   ', '\u200b', '\u202e' + who, 'see:paypal.com', 'pay\u200bpal.com', 'аpple.com', '[' + who + ']']);
    return pick([
      '\n' + pick(['# ', '## ', '### ', '-# ', '>>> ', '---\n', '- [ ] ', '- [x] ', '- one\n  1. ', '1. two\n    * ']) + who,
      '<' + tag + '>' + who + '</' + tag + '>', '<' + tag + '>', '</' + tag + '>', '<' + tag + ' id="' + who + '">',
      '<br>' + who + '<hr>', '<code>' + who + '</code>', '<details><summary>' + who + '</summary>' + mention() + '</details>',
      '\n<details>\n<summary>' + who + '</summary>\n- ' + mention() + '\n</details>\n',
      '\n| ' + who + ' | `a|b` |\n|:--|--:|\n| ||' + mention() + '|| | ' + mention() + ' |\n',
      '\nA|B\n---|---\n' + who + '|<code>' + mention() + '</code>\n', '||', '\n||\n', '`', '\\|', '*', '__', who, url(),
      '[' + linkLabel + '](' + url() + ')', '[' + linkLabel + '](https://example.org/a_(b))' + who,
      '[' + linkLabel + '](https://аpple.com/x)', '**[' + linkLabel + '](' + url() + ')**',
    ]);
  }),
  mixed: () => many(1 + Math.floor(rand() * 14), () => pick([
    mention, mention, () => pick(letters), () => pick(punct), () => pick(punct), url, () => '`' + mention() + '`', () => '``' + pick(letters) + '`' + mention() + '``',
    () => '\n```\n' + mention() + '\n```\n', () => '\n> ', () => '\n- ', () => '\n1. ', () => '||', () => '**', () => '~~', () => '\\', () => ':wave:', () => '<' + url() + '>',
  ])()),
  astral: () => many(1 + Math.floor(rand() * 10), () => pick([
    mention, mention, () => pick(astral), () => pick(astral), () => pick(marks), () => pick(letters), () => pick(punct), () => 'https://x.y/', url, () => '_', () => '*',
  ])()),
  urls: () => many(1 + Math.floor(rand() * 5), () => pick([url, url, url, mention, () => pick(punct), () => pick(astral), () => '<' + url() + '>', () => (rand() < 0.02 ? longUrl() : url())])()),
};

const found = (x, out = new Set()) => {
  if (Array.isArray(x)) for (const y of x) found(y, out);
  else if (x && typeof x === 'object') {
    if (x.t === 'mention') out.add(x.name);
    for (const v of Object.values(x)) found(v, out);
  }
  return out;
};
const cases = [];
for (const [kind, gen] of Object.entries(generators)) {
  for (let i = 0; i < count; i++) {
    const body = gen();
    cases.push({ kind, body, expect: [...found(parseMarkdown(body, { names }))] });
  }
}
const file = join(tmpdir(), `noise-mentions-fuzz-${process.pid}.json`);
writeFileSync(file, JSON.stringify({ names, cases }));
console.log(`${cases.length} bodies (${Object.keys(generators).join(', ')}) in ${file}`);
const run = spawnSync('cargo', ['test', '--locked', '--lib', 'mentions::tests::differential', '--', '--ignored', '--nocapture'], {
  stdio: 'inherit', env: { ...process.env, NOISE_MENTIONS_FUZZ: file }, shell: process.platform === 'win32', windowsHide: true,
});
rmSync(file, { force: true });
process.exit(run.status ?? 1);
