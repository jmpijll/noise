// Pure-Node checks for the offline callback/decoded-track diagnostic.
//   node --test scripts/test-rc9-callbacks.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import { schedule, firstSeen, score, classify, creditedBound, analyzeRun } from './analyze-rc9-callbacks.mjs';

const TRACK = 21;
const EPOCH = 1_000_000_000; // us
const due = (i) => EPOCH + Math.floor(i * 1000000 / 60);
const ms = (i, late = 10) => Math.floor((due(i) + late * 1000) / 1000);
const stamp = (i) => TRACK + 1500 * i;
const base = { startMs: EPOCH / 1000, endMs: EPOCH / 1000 + 200, epochUs: EPOCH };

// Callback rows [stamp, ms, presentedFrames]; frames listed are presented.
function callbacks(list) {
  let presented = 0;
  return list.map(([i, skippedPresented = 0, late = 10]) => {
    presented += 1 + skippedPresented;
    return [stamp(i), ms(i, late), presented];
  });
}

function run(cbRows, decRows) {
  const d = { ...base, trace: cbRows };
  const sched = schedule(d, TRACK);
  const cb = firstSeen(d, TRACK);
  const dec = decRows ? firstSeen({ ...base, trace: decRows }, TRACK) : null;
  return { d, sched, cb, dec };
}

const allDecoded = (n, late = 5) => Array.from({ length: n }, (_, i) => [stamp(i), ms(i, late)]);

test('canonical score keeps skipped callbacks as misses', () => {
  const { d, sched, cb } = run(callbacks([[0], [1], [3, 1], [4], [5], [6], [7], [8], [9], [10]]));
  const s = score(sched, cb.first, d);
  assert.equal(s.eligible, 8); // 200 ms window minus 75 ms tail: ticks 0..7
  assert.equal(s.matched, 7);
  assert.equal(s.p95Us, null);
  assert.equal(s.passed, false);
});

test('exact counter jump with decoded frames is identity-consistent and credited at next callback', () => {
  const { d, sched, cb, dec } = run(callbacks([[0], [1], [3, 1], [4], [5], [6], [7], [8]]), allDecoded(9));
  const c = classify(sched, cb, dec);
  assert.equal(c.ticks.identity, 1);
  assert.equal(c.credit.get(stamp(2)), ms(3));
  const b = creditedBound(sched, cb.first, c.credit, d);
  assert.equal(b.matched, 8);
  assert.equal(b.passed, true);
  assert.equal(b.creditedLate, 0);
  // The canonical verdict is untouched by the diagnostic.
  assert.equal(score(sched, cb.first, d).passed, false);
});

test('exact jump without a decoded skipped frame contradicts identity and earns no credit', () => {
  const decoded = allDecoded(9).filter(([s]) => s !== stamp(2));
  const { sched, cb, dec } = run(callbacks([[0], [1], [3, 1], [4], [5], [6], [7], [8]]), decoded);
  const c = classify(sched, cb, dec);
  assert.equal(c.ticks.exactNotDecoded, 1);
  assert.equal(c.credit.size, 0);
});

test('skipped frame decoded only after the next callback earns no credit', () => {
  const decoded = allDecoded(9).map(([s, t]) => (s === stamp(2) ? [s, ms(3) + 5] : [s, t]));
  // Decoded trace must stay in stamp order for firstSeen; timing alone is late.
  const { sched, cb, dec } = run(callbacks([[0], [1], [3, 1], [4], [5], [6], [7], [8]]), decoded);
  const c = classify(sched, cb, dec);
  assert.equal(c.ticks.exactDecodedLate, 1);
  assert.equal(c.credit.size, 0);
});

test('short counter jump (compositor drop) earns no credit even when decoded', () => {
  const { sched, cb, dec } = run(callbacks([[0], [1], [4, 1], [5], [6], [7], [8]]), allDecoded(9));
  const c = classify(sched, cb, dec);
  assert.equal(c.ticks.short, 2);
  assert.equal(c.pairs.shortDecodedAll, 1);
  assert.equal(c.credit.size, 0);
  assert.equal(c.legacyBracketed, 1); // day-counter.py min() rule still counts one
});

test('without a decoded trace nothing is credited unless --counter-only is chosen', () => {
  const rows = callbacks([[0], [1], [3, 1], [4], [5], [6], [7], [8]]);
  const { sched, cb } = run(rows);
  assert.equal(classify(sched, cb, null).credit.size, 0);
  assert.equal(classify(sched, cb, null, { counterOnly: true }).credit.size, 1);
});

test('fast exact jumps are flagged when callbacks are closer than one refresh per frame', () => {
  const rows = callbacks([[0], [1], [3, 1, 0], [4], [5], [6], [7], [8]]);
  rows[1][1] = rows[2][1] - 10; // tick 1 late: two more frames within 10 ms
  const { sched, cb, dec } = run(rows, allDecoded(9, 0));
  assert.equal(classify(sched, cb, dec).pairs.fastExact, 1);
});

test('analyzeRun rejects a recorded verdict that the trace does not reproduce', () => {
  const rows = callbacks([[0], [1], [2], [3], [4], [5], [6], [7], [8]]);
  const details = { ...base, trace: rows, clock: { rttMs: 0.5 }, eligible: 8, matched: 8, onTime: 8, gapMs: 999 };
  const json = { steps: [{ name: 'scheduled replay to video callback 1/21', passed: true, details }] };
  assert.throws(() => analyzeRun(json), /gapMs/);
  details.gapMs = score(schedule(details, TRACK), firstSeen(details, TRACK).first, details).gapMs;
  assert.equal(analyzeRun(json)[0].canonical.passed, true);
  const decoded = { name: 'decoded track observation 1/21', passed: false, details: { ...details } };
  json.steps.push(decoded);
  assert.throws(() => analyzeRun(json), /decoded verdict mismatch/);
  decoded.passed = true;
  decoded.details.clock = { rttMs: 1.5 };
  assert.throws(() => analyzeRun(json), /decoded clock differs/);
  const unaligned = { steps: [{ name: 'scheduled replay to video callback 1/21', details: { ...details, clock: undefined } }] };
  assert.equal(analyzeRun(unaligned)[0].skipped, 'no aligned clock');
});
