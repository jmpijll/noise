import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { review } from './check-contribution.mjs';

const base = 'Journey: Join a room\nVerification: Ran Journeys\nRisk: No migration\nUI impact: ';
const client = [{ filename: 'src/browser/live.css' }];
const design = '\nDesign rationale: W70\nBefore: https://example.org/a\nAfter: https://example.org/b\nDesign checks: keyboard and touch';
const check = (body, files = client) => review({ body, changed_files: files.length }, files);

test('rejects incomplete lists and the unfilled template without exposing user input', () => {
  const template = readFileSync(new URL('../.github/pull_request_template.md', import.meta.url), 'utf8');
  assert.ok(check(template).length);
  assert.ok(review({ body: base+'unchanged', changed_files: 2 }, client).length);
  assert.ok(check('Journey:\nVerification: ran\nRisk: test\nUI impact: unchanged')[0].includes('Journey'));
});
test('client work and renames require a rationale even with no visible change', () => {
  assert.deepEqual(check(base+'unchanged', [{ filename: 'README.md' }]), []);
  assert.ok(check(base+'unchanged', [{ filename:'notes', previous_filename:client[0].filename }]).length);
  assert.deepEqual(check(base+'unchanged\nDesign rationale: release URL only'), []);
});
test('visible changes need separate links and checked states', () => {
  assert.deepEqual(check(base+'existing'+design), []);
  assert.ok(check(base+'existing'+design.replace('/b','/a')).length);
  assert.ok(check(base+'existing'+design.replace('https:', 'http:')).length);
  assert.ok(check(base+'existing'+design.replace('keyboard and touch','<!-- pending -->')).length);
});
test('new patterns require a decision, spec, working example and test', () => {
  const files = ['docs/design-system/decisions.md','docs/design-system/index.html','scripts/browser/design-system.mjs'].map(filename=>({ filename }));
  const body = base+'new'+design;
  assert.ok(check(body, files).length);
  assert.deepEqual(check(body+'\nDecision: https://example.org/decision', files), []);
  for (const file of files) assert.ok(check(body+'\nDecision: https://example.org/decision', files.map(f=>f === file ? {...f,status:'removed'} : f)).length);
});
