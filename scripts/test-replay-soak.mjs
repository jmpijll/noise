import assert from 'node:assert/strict';
import test from 'node:test';
import { cycleAudio, replayCycles, replayQueues, replayRecovery, verifiedDownlink, scoreReplay } from './browser/three-shares.mjs';
import { schedule } from './analyze-rc9-callbacks.mjs';

test('a late cycle scores every scheduled tick beyond the old five-minute bound', () => {
  const timing = {epochUs:1e6, startMs:661000, endMs:721000};
  const expected = schedule(timing, 21);
  const trace = [...expected].map(([stamp, due]) => [stamp, Math.floor(due / 1000) + 10]);
  const result = scoreReplay(21, timing.epochUs, trace, timing.startMs, timing.endMs);
  assert.equal(result.eligible, 3596);
  assert.equal(result.matched, result.eligible);
  assert.equal(result.pass, true);
  assert.throws(() => scoreReplay(21, timing.epochUs, trace, timing.startMs, timing.endMs + 1));
});

test('a cycle measures fresh audio damage without carrying over the previous cap', () => {
  const before = {lost:2, concealed:7200, unreadable:1, foreign:0, intervalMs:12000};
  const after = {...before, intervalMs:56000};
  assert.equal(cycleAudio(before, after, false).pass, true);
  assert.equal(cycleAudio(before, {...after, concealed:7201}, false).pass, false);
  assert.equal(cycleAudio(before, {...after, concealed:14400}, true).pass, true);
  assert.equal(cycleAudio(before, {...after, concealed:14401}, true).pass, false);
  assert.equal(cycleAudio(before, {...after, unreadable:2}, true).pass, false);
  assert.throws(() => cycleAudio(before, {...after, lost:null}, true));
  assert.throws(() => cycleAudio(before, before, true));
});

test('repeat the cap only after all recovery rounds and preserve single bursts', () => {
  assert.deepEqual(replayCycles(6, 10, 2, 1, 0), [
    {start:6, lift:16, end:28}, {start:28, lift:38, end:50},
  ]);
  assert.deepEqual(replayCycles(6, 10, 1, 2, 100), [{start:6, lift:7, end:16}]);
  assert.deepEqual(replayCycles(90, 10, 1, 0, 0), []);
  assert.equal(replayCycles(11, 10, 15, 2, 0).at(-1).end, 341);
  assert.throws(() => replayCycles(12, 10, 15, 2, 0), /720 s/);
  for (const n of [0, 1.5, 16, NaN]) assert.throws(() => replayCycles(6, 10, n, 2, 0));
  assert.throws(() => replayCycles(6, 10, 2, 0, 0));
  assert.throws(() => replayCycles(6, 10, 2, 1, 100));
});

test('a later good recovery cannot cover an earlier missing or stalled sample', () => {
  const [a, b] = replayCycles(6, 10, 2, 2, 0);
  const rows = Array.from({length:b.end}, () => ({kbps:10200, intervalGapMs:250}));
  const score = cycle => replayRecovery(rows, cycle, 12000);
  rows[a.lift].kbps = 10199;
  assert.equal(score(a).firstThreeStartRound, 1);
  assert.equal(score(a).pass, true);
  for (const gap of [null, 251]) {
    rows[a.end - 1].intervalGapMs = gap;
    assert.equal(score(a).pass, false);
    assert.equal(score(b).pass, true);
  }
  rows.pop();
  assert.equal(score(b).pass, false);
});

test('one stale queue series fails even with all leg IDs and both watches on a track', () => {
  const legs = [{track:21}, {track:21}, {track:22}];
  const rows = legs.flatMap(({track}, leg) => [3500, 2500, 1500, 500, -500, 4500].map(at_ms =>
    ({track, leg, at_ms, queue_ms:at_ms === 1500 ? 70 : 0, queued_frames:1})));
  const score = data => replayQueues(data, legs, 0, 4000);
  assert.equal(score(rows).pass, true);
  assert.deepEqual(score(rows).summary[1], {leg:1, track:21, count:4, peakMs:70, peakFrames:1, gapMs:1000});
  for (const drop of [[500, 1500], [2500], [2500, 3500]]) {
    assert.equal(score(rows.filter(r => r.leg !== 1 || !drop.includes(r.at_ms))).pass, false);
  }
  assert.equal(score(rows.with(0, {...rows[0], queue_ms:null})).pass, false);
  assert.equal(score(rows.with(0, {...rows[0], peak_queue_ms:383})).summary[0].peakMs, 383);
  assert.equal(score(rows.with(2, {...rows[2], peak_queue_ms:0})).pass, false);
  assert.equal(score(rows.with(0, {...rows[0], track:22})).pass, false);
  assert.equal(score(rows.map(r => r.leg === 1 ? {...r, track:22} : r)).pass, false);
});

test('every cap and every clear phase must be independently measured', () => {
  const cycles = replayCycles(6, 10, 2, 1, 0);
  const clear = {capKbps:0, meanKbps:12000};
  const limited = {capKbps:6000, meanKbps:6100};
  const measures = [clear, limited, clear, limited, clear];
  assert.equal(verifiedDownlink(measures, cycles, 0), true);
  assert.equal(verifiedDownlink(measures.slice(0, -1), cycles, 0), false);
  for (let i = 0; i < measures.length; i++) {
    const invalid = measures.with(i, {...measures[i], meanKbps:i % 2 ? 6101 : 6000});
    assert.equal(verifiedDownlink(invalid, cycles, 0), false);
  }
  const burst = {capKbps:0, droppedPackets:1, firstDrop:1, lastDrop:100};
  assert.equal(verifiedDownlink([clear, burst, clear], replayCycles(6, 10, 1, 1, 100), 100), true);
});

test('one bad interval can miss its deadline while the aggregate passes', () => {
  const trace = Array.from({length:60 * 100}, (_, i) =>
    [i * 1500 + 21, 1000 + Math.floor(i * 1000 / 60) + 10]);
  const partial = trace.filter((_, i) => i >= 60 * 44 || i % 16 !== 0);
  assert.equal(scoreReplay(21, 1e6, partial, 1000, 101000).pass, true);
  assert.equal(scoreReplay(21, 1e6, partial, 1000, 45000).pass, false);
  assert.equal(scoreReplay(21, 1e6, partial, 45000, 89000).pass, true);
});
