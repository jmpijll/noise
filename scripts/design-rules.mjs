// The design system in one place for the checks: the named rules in
// docs/design-system/README.md and the decisions behind them in decisions.md.
// The index table in decisions.md owns the link between the two.
//   node scripts/design-rules.mjs           list what does not agree
//   node scripts/design-rules.mjs --write   refresh the citation under each rule
import { readFile, writeFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';

const docs = new URL('../docs/design-system/', import.meta.url);
/** Every decision ID ever given out. Add to the end of a series, never remove. */
export const series = { W: 245, V: 38, R: 20 };
/** Headings in README.md that hold rules. Each `### Name` below them is one. */
const RULE_SECTIONS = ['Foundations', 'Layout', 'Components', 'Behaviour', 'Journeys'];

/** GitHub's heading anchor. */
export const slug = (heading) => heading.trim().toLowerCase().replace(/[^\w\s-]/g, '').replace(/\s/g, '-');

export function parseRules(readme) {
  const rules = new Map();
  let section = '';
  let current = null;
  for (const line of readme.split(/\r?\n/)) {
    if (line.startsWith('## ')) { section = line.slice(3).trim(); current = null; continue; }
    if (line.startsWith('### ')) {
      current = null;
      if (!RULE_SECTIONS.includes(section)) continue;
      const name = slug(line.slice(4));
      if (rules.has(name)) throw Error(`Two rules are called ${name}`);
      rules.set(name, current = { name, section, body: [], cited: null });
      continue;
    }
    if (!current) continue;
    if (line.startsWith('Decisions: ')) current.cited = line;
    else current.body.push(line);
  }
  return rules;
}

export function parseDecisions(text) {
  const index = new Map();
  const entries = new Map();
  for (const line of text.split(/\r?\n/)) {
    const row = line.match(/^\| \[([WVR]\d+)\]\(#(\w+)\) \| (.+?) \| (.+?) \| (.+?) \| (.+?) \|$/);
    if (row) {
      const [, id, anchor, subject, choice, rules, role] = row;
      if (index.has(id)) throw Error(`${id} is in the index twice`);
      index.set(id, { id, anchor, subject, choice, role, rules: [...rules.matchAll(/\[([\w-]+)\]\(README\.md#([\w-]+)\)/g)].map((m) => ({ name: m[1], target: m[2] })) });
      continue;
    }
    const entry = line.match(/^<a id="(\w+)"><\/a>\*\*([WVR]\d+) · (.+?) · (Selected|Clarified) (\d{1,2} \w+ \d{4})\.\*\* ?(.*)$/);
    if (entry) {
      const [, anchor, id, choice, state, date, body] = entry;
      if (entries.has(id)) throw Error(`${id} is recorded twice`);
      entries.set(id, { id, anchor, choice: choice + (state === 'Clarified' ? ' (clarified)' : ''), date, body });
    }
  }
  return { index, entries };
}

const byId = (a, b) => 'WVR'.indexOf(a[0]) - 'WVR'.indexOf(b[0]) || Number(a.slice(1)) - Number(b.slice(1));

/** The line under a rule: which decisions it states in full, which add detail
    for one surface, and which depart from it. */
export function citation(name, index) {
  const groups = { rule: [], detail: [], except: [] };
  for (const { id, role, rules } of index.values()) {
    if (!rules.some((rule) => rule.name === name)) continue;
    groups[role === 'Rule' ? 'rule' : role === 'Exception' ? 'except' : 'detail'].push(id);
  }
  const list = (ids) => ids.sort(byId).join(' ');
  const parts = [
    groups.rule.length && list(groups.rule),
    groups.detail.length && 'detail ' + list(groups.detail),
    groups.except.length && 'exception ' + list(groups.except),
  ].filter(Boolean);
  return parts.length ? 'Decisions: ' + parts.join(' · ') : null;
}

export const allIds = Object.entries(series).flatMap(([letter, count]) =>
  Array.from({ length: count }, (_, i) => letter + String(i + 1).padStart(2, '0')));

export async function load() {
  const [readme, record] = await Promise.all(['README.md', 'decisions.md'].map((name) => readFile(new URL(name, docs), 'utf8')));
  return { readme, record, rules: parseRules(readme), ...parseDecisions(record) };
}

export function problems({ rules, index, entries }) {
  const found = [];
  for (const id of allIds) {
    const row = index.get(id);
    const entry = entries.get(id);
    if (!row) { found.push(`${id} is missing from the index`); continue; }
    if (!entry) { found.push(`${id} has no entry in the record`); continue; }
    if (row.anchor !== id.toLowerCase() || entry.anchor !== id.toLowerCase()) found.push(`${id} has a wrong anchor`);
    if (row.choice !== entry.choice) found.push(`${id} is "${row.choice}" in the index and "${entry.choice}" in the record`);
    if (!row.rules.length) found.push(`${id} names no rule`);
    if (!/^(Rule|Detail|Exception|Detail, refined by [WVR]\d+)$/.test(row.role)) found.push(`${id} has an unknown role "${row.role}"`);
    const later = row.role.match(/refined by (\w+)/)?.[1];
    if (later && !entries.has(later)) found.push(`${id} is refined by ${later}, which does not exist`);
    for (const { name, target } of row.rules) {
      if (name !== target) found.push(`${id} links ${name} to #${target}`);
      if (!rules.has(name)) found.push(`${id} names the unknown rule ${name}`);
    }
  }
  for (const id of new Set([...index.keys(), ...entries.keys()])) if (!allIds.includes(id)) found.push(`${id} is outside the series. Raise the count in scripts/design-rules.mjs`);
  for (const rule of rules.values()) {
    const want = citation(rule.name, index);
    if (rule.cited !== want) found.push(`Rule ${rule.name} cites "${rule.cited}", the index says "${want}"`);
  }
  return found;
}

export function refresh(readme, index) {
  const out = [];
  let section = '';
  let pending = null;
  const flush = () => {
    if (!pending) return;
    while (out.at(-1) === '') out.pop();
    const line = citation(pending, index);
    if (line) out.push('', line);
    out.push('');
    pending = null;
  };
  for (const line of readme.split(/\r?\n/)) {
    if (/^##+ /.test(line)) flush();
    if (line.startsWith('## ')) section = line.slice(3).trim();
    if (line.startsWith('### ') && RULE_SECTIONS.includes(section)) pending = slug(line.slice(4));
    if (pending && line.startsWith('Decisions: ')) continue;
    out.push(line);
  }
  flush();
  return out.join('\n');
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  let data = await load();
  if (process.argv.includes('--write')) {
    await writeFile(new URL('README.md', docs), refresh(data.readme, data.index));
    data = await load();
  }
  const found = problems(data);
  for (const line of found) console.error(line);
  console.log(`${data.rules.size} rules, ${data.index.size} decisions, ${found.length} problems`);
  if (found.length) process.exitCode = 1;
}
