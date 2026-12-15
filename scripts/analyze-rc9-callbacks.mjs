// Offline RC9 diagnostic: separate scheduled replay ticks into decoded-track
// observations, matched video callbacks and callbacks skipped between two
// observed callbacks, and test whether a presentedFrames jump can be tied to
// the skipped RTP timestamps (the "identity" assumption).
//
// DIAGNOSTIC ONLY. This never changes the canonical score: every eligible
// scheduled tick without its own callback timestamp remains a miss for the
// all-tick p95 <= 75 ms and <= 250 ms maximum-gap gates. The "credited" bound
// below bounds handoff to the compositor only if the identity assumption
// holds. Browser counters cannot prove frame identity or physical display.
//
//   node scripts/analyze-rc9-callbacks.mjs dayDecode1 dayDecodeOne dayDecodeDual
//   node scripts/analyze-rc9-callbacks.mjs --json h7Clean results/three-share-replay/h7One.json
//   node scripts/analyze-rc9-callbacks.mjs --counter-only h7Clean   (unverified, no decoded trace)
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

export const TICK_STRIDE = 1500; // RTP stamp = track + 1500 * tick (90 kHz / 60 fps)
export const TICKS = 720 * 60; // longest pre-encoded replay at 60 fps
export const LATE_US = 75000;
export const GAP_MS = 250;
const CALLBACK = 'scheduled replay to video callback ';
const DECODED = ['scheduled replay to decoded track ', 'decoded track observation '];

// Same schedule and first-seen rules as day-audit.py / the replay scorer.
export function schedule({ startMs, endMs, epochUs }, track) {
  const out = new Map();
  for (let i = 0; i < TICKS; i++) {
    const due = epochUs + Math.floor(i * 1000000 / 60);
    if (due >= endMs * 1000) break;
    if (startMs * 1000 <= due && due < (endMs - 75) * 1000) out.set(track + TICK_STRIDE * i, due);
  }
  return out;
}

export function firstSeen(details, track) {
  const { startMs, endMs, epochUs } = details;
  const first = new Map();
  const rows = [];
  let last = -1;
  for (const row of details.trace) {
    const [stamp, t] = row;
    if (!(startMs <= t && t < endMs)) continue;
    if (stamp % TICK_STRIDE !== track || stamp < last) throw new Error(`foreign or reversed stamp ${stamp}`);
    if ((t + 1) * 1000 < epochUs + Math.floor(stamp / TICK_STRIDE) * 1000000 / 60) throw new Error(`stamp ${stamp} seen before due`);
    if (!first.has(stamp)) first.set(stamp, t);
    rows.push(row);
    last = stamp;
  }
  return { first, rows };
}

export function score(sched, first, { startMs, endMs }) {
  const edges = [startMs, ...first.values(), endMs];
  let gapMs = 0;
  for (let i = 1; i < edges.length; i++) gapMs = Math.max(gapMs, edges[i] - edges[i - 1]);
  const latency = [];
  for (const [stamp, due] of sched) if (first.has(stamp)) latency.push((first.get(stamp) + 1) * 1000 - due);
  latency.sort((a, b) => a - b);
  const rank = Math.ceil(0.95 * sched.size);
  const p95Us = latency.length >= rank ? latency[rank - 1] : null;
  const onTime = latency.filter((l) => l <= LATE_US).length;
  return { eligible: sched.size, matched: latency.length, onTime, p95Us, gapMs, passed: onTime >= rank && gapMs <= GAP_MS };
}

// Classify every eligible scheduled tick for one watch.
//   cb: { rows, first } from the callback trace (rows carry presentedFrames)
//   dec: { first } from the decoded-track trace, or null for older runs
//   counterOnly: also credit exact jumps when no decoded trace exists (unverified)
export function classify(sched, cb, dec, { counterOnly = false } = {}) {
  const ticks = { matched: 0, identity: 0, exactNoDecodeTrace: 0, exactNotDecoded: 0, exactDecodedLate: 0,
    short: 0, excess: 0, unbracketed: 0 };
  // fastExact: an exact jump whose callbacks are closer than one 60 Hz
  // interval per presented frame. Such frames cannot each have had their own
  // display refresh, so "presented" there means handed to the compositor.
  const pairs = { exact: 0, short: 0, excess: 0, exactNotDecoded: 0, exactDecodedLate: 0, shortDecodedAll: 0, fastExact: 0 };
  const credit = new Map(); // stamp -> credited callback time (ms), identity-consistent only
  let legacyBracketed = 0;
  const track = [...sched.keys()][0] % TICK_STRIDE;
  const stampOf = (i) => track + TICK_STRIDE * i;
  const classOf = new Map();
  for (let n = 1; n < cb.rows.length; n++) {
    const [s0, t, p] = cb.rows[n - 1];
    const [s1, u, q] = cb.rows[n];
    const i = Math.floor(s0 / TICK_STRIDE), j = Math.floor(s1 / TICK_STRIDE);
    if (!(Number.isInteger(p) && Number.isInteger(q)) || q < p) throw new Error('presentedFrames missing or reversed');
    const gap = [];
    for (let k = i + 1; k < j; k++) gap.push(stampOf(k));
    const eligibleGap = gap.filter((s) => sched.has(s));
    const jump = q - p - 1;
    legacyBracketed += Math.min(eligibleGap.length, Math.max(0, jump)); // day-counter.py rule
    if (!gap.length) continue;
    let kind;
    if (jump === gap.length) {
      pairs.exact++;
      if (u - t < (jump + 1) * (1000 / 60) - 1) pairs.fastExact++;
      if (!dec) kind = 'exactNoDecodeTrace';
      else if (gap.some((s) => !dec.first.has(s))) { kind = 'exactNotDecoded'; pairs.exactNotDecoded++; }
      else if (gap.some((s) => dec.first.get(s) > u)) { kind = 'exactDecodedLate'; pairs.exactDecodedLate++; }
      else kind = 'identity';
    } else if (jump < gap.length) {
      pairs.short++;
      if (dec && gap.every((s) => dec.first.has(s) && dec.first.get(s) <= u)) pairs.shortDecodedAll++;
      kind = 'short';
    } else { pairs.excess++; kind = 'excess'; }
    for (const s of eligibleGap) {
      classOf.set(s, kind);
      if (kind === 'identity' || (counterOnly && kind === 'exactNoDecodeTrace')) credit.set(s, u);
    }
  }
  for (const s of sched.keys()) {
    if (cb.first.has(s)) ticks.matched++;
    else ticks[classOf.get(s) || 'unbracketed']++;
  }
  const stages = dec ? {
    decodedOnly: [...sched.keys()].filter((s) => dec.first.has(s) && !cb.first.has(s)).length,
    callbackOnly: [...sched.keys()].filter((s) => cb.first.has(s) && !dec.first.has(s)).length,
    neither: [...sched.keys()].filter((s) => !dec.first.has(s) && !cb.first.has(s)).length,
  } : null;
  return { ticks, pairs, legacyBracketed, credit, stages };
}

// Counter-credited bound: identity-consistent skips get the next callback
// time, every other missing tick stays a miss. Not release evidence.
export function creditedBound(sched, cbFirst, credit, details) {
  const merged = new Map(cbFirst);
  for (const [s, u] of credit) if (!merged.has(s)) merged.set(s, u);
  const sorted = new Map([...merged].sort((a, b) => a[0] - b[0]));
  const r = score(sched, sorted, details);
  let creditedLate = 0;
  for (const [s, u] of credit) if ((u + 1) * 1000 - sched.get(s) > LATE_US) creditedLate++;
  return { ...r, creditedLate };
}

export function analyzeRun(json, { requireClock = true, counterOnly = false } = {}) {
  const steps = json.steps || [];
  const byName = (pred) => new Map(steps.filter((s) => pred(s.name)).map((s) => [s.name.split(' ').pop(), s]));
  const cbs = byName((n) => n.startsWith(CALLBACK));
  const decs = byName((n) => DECODED.some((p) => n.startsWith(p)));
  const watches = [];
  for (const [name, step] of [...cbs].sort()) {
    const d = step.details;
    if (!Array.isArray(d?.trace)) { watches.push({ name, skipped: 'no trace' }); continue; }
    if (requireClock && !(d.clock && d.clock.rttMs <= 4)) { watches.push({ name, skipped: 'no aligned clock' }); continue; }
    const track = Number(name.split('/').pop());
    const sched = schedule(d, track);
    const cb = firstSeen(d, track);
    const canonical = score(sched, cb.first, d);
    for (const k of ['eligible', 'matched', 'onTime', 'p95Us', 'gapMs']) {
      if (k in d && d[k] !== canonical[k]) throw new Error(`${name} ${k} ${canonical[k]} != recorded ${d[k]}`);
    }
    if (typeof step.passed === 'boolean' && step.passed !== canonical.passed) throw new Error(`${name} verdict mismatch`);
    let dec = null;
    let decodedScore = null;
    const ds = decs.get(name);
    if (ds) {
      const dd = ds.details;
      for (const k of ['startMs', 'endMs', 'epochUs']) if (dd[k] !== d[k]) throw new Error(`${name} decoded ${k} differs`);
      if (requireClock && (!dd.clock || dd.clock.offsetMs !== d.clock.offsetMs || dd.clock.rttMs !== d.clock.rttMs)) {
        throw new Error(`${name} decoded clock differs`);
      }
      if (dd.error) throw new Error(`${name} decoded trace error ${dd.error}`);
      dec = firstSeen(dd, track);
      decodedScore = score(sched, dec.first, dd);
      if (typeof ds.passed === 'boolean' && ds.passed !== decodedScore.passed) throw new Error(`${name} decoded verdict mismatch`);
      for (const k of ['eligible', 'matched', 'onTime', 'p95Us', 'gapMs']) {
        if (k in dd && dd[k] !== decodedScore[k]) throw new Error(`${name} decoded ${k} ${decodedScore[k]} != recorded ${dd[k]}`);
      }
    }
    const c = classify(sched, cb, dec, { counterOnly });
    const bound = creditedBound(sched, cb.first, c.credit, d);
    watches.push({ name, canonical, decoded: decodedScore, ticks: c.ticks, pairs: c.pairs,
      legacyBracketed: c.legacyBracketed, stages: c.stages, bound });
  }
  return watches;
}

function resolveRun(arg, root) {
  if (arg.endsWith('.json')) return path.resolve(arg);
  return path.join(root, 'results', 'three-share-replay', arg + '.json');
}

function fmtUs(us) { return us == null ? 'none' : (us / 1000).toFixed(1); }

function main(argv) {
  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
  const asJson = argv.includes('--json');
  const counterOnly = argv.includes('--counter-only');
  const labels = argv.filter((a) => !a.startsWith('--'));
  if (!labels.length) { console.error('usage: analyze-rc9-callbacks.mjs [--json] [--counter-only] LABEL|FILE.json ...'); process.exit(2); }
  const out = {};
  const total = { eligible: 0, matched: 0, identity: 0, other: 0, canonicalPass: 0, boundPass: 0, watches: 0 };
  for (const label of labels) {
    const file = resolveRun(label, root);
    const json = JSON.parse(fs.readFileSync(file, 'utf8').replace(/^﻿/, ''));
    const watches = analyzeRun(json, { counterOnly });
    out[path.basename(file, '.json')] = watches;
    if (asJson) continue;
    console.log(path.basename(file, '.json'));
    for (const w of watches) {
      if (w.skipped) { console.log(`  ${w.name} skipped: ${w.skipped}`); continue; }
      const t = w.ticks;
      const missing = w.canonical.eligible - w.canonical.matched;
      total.watches++; total.eligible += w.canonical.eligible; total.matched += t.matched;
      total.identity += t.identity; total.other += missing - t.identity;
      total.canonicalPass += w.canonical.passed; total.boundPass += w.bound.passed;
      const stage = w.stages ? ` | decoded ${w.decoded.matched}/${w.decoded.eligible} on-time ${w.decoded.onTime} gap ${w.decoded.gapMs} ms, decoded-only ${w.stages.decodedOnly}, callback-only ${w.stages.callbackOnly}, neither ${w.stages.neither}` : '';
      console.log(`  ${w.name} eligible ${w.canonical.eligible} callbacks ${t.matched} missing ${missing}` +
        ` (identity ${t.identity}, exact-no-decode-trace ${t.exactNoDecodeTrace}, exact-not-decoded ${t.exactNotDecoded},` +
        ` exact-decoded-after-callback ${t.exactDecodedLate}, counter-short ${t.short}, counter-excess ${t.excess}, unbracketed ${t.unbracketed})` +
        ` legacy-bracketed ${w.legacyBracketed}${stage}`);
      console.log(`    canonical p95 ${fmtUs(w.canonical.p95Us)} ms gap ${w.canonical.gapMs} ms ${w.canonical.passed ? 'PASS' : 'FAIL'}` +
        ` | diagnostic credited-bound p95 ${fmtUs(w.bound.p95Us)} ms gap ${w.bound.gapMs} ms ${w.bound.passed ? 'would-pass' : 'would-fail'}` +
        ` (credited later than 75 ms: ${w.bound.creditedLate}) | pairs exact ${w.pairs.exact} short ${w.pairs.short} (all decoded ${w.pairs.shortDecodedAll}) excess ${w.pairs.excess} faster-than-60Hz ${w.pairs.fastExact}`);
    }
  }
  if (asJson) { console.log(JSON.stringify(out, null, 1)); return; }
  console.log(`TOTAL watches ${total.watches} eligible ${total.eligible} callbacks ${total.matched} identity-consistent ${total.identity} other-missing ${total.other}` +
    ` canonical-pass ${total.canonicalPass} diagnostic-bound-pass ${total.boundPass}`);
  if (counterOnly) console.log('--counter-only credits exact counter jumps without a decoded trace: unverified upper bound.');
  console.log('Diagnostic only: canonical verdicts are unchanged and remain the release gate.');
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main(process.argv.slice(2));
