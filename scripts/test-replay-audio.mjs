import test from 'node:test';
import assert from 'node:assert/strict';
import { audioContinuity, audioPacketCadence, audioWindow, replayGameLane, steadyPayload } from './browser/three-shares.mjs';

test('Opus cadence checks the configured packet duration and keeps the 95% floor',()=>{
  assert.equal(audioPacketCadence(100,2,20),true);
  assert.equal(audioPacketCadence(100,2,10),false);
  assert.equal(audioPacketCadence(200,2,20),false);
  assert.equal(audioPacketCadence(190,2,10),true);
  assert.equal(audioPacketCadence(94,2,20),false);
  assert.throws(()=>audioPacketCadence(100,2,40));
});

test('first audio interval includes early concealment and later buffers use only new samples', () => {
  const a = {intervalMs:2000, concealed:480, lost:0, unreadable:0, foreign:0, jitterMs:3,
    jitterBufferDelay:960, jitterBufferTargetDelay:1920, jitterBufferEmittedCount:96000};
  const b = {...a, jitterMs:2, intervalMs:4000, jitterBufferDelay:3840, jitterBufferTargetDelay:3840,
    jitterBufferEmittedCount:192000};
  const first = audioWindow(null, a, false);
  assert.equal(first.concealedMs,10);
  assert.equal(first.pass,false);
  assert.equal(first.bufferMs,10);
  const next = audioWindow(a,b,false);
  assert.equal(next.bufferMs,30);
  assert.equal(next.targetMs,20);
  assert.equal(next.jitterMs,2);
  assert.equal(next.minimumMs,null);
  assert.equal(next.pass,true);
  assert.equal(audioWindow(a,{...b,jitterBufferEmittedCount:96000},false).bufferMs,null);
});

test('one sustained double-rate second fails even when the network masks it', () => {
  const ok = { second: 12, stable: true, pictures: 60, targetKbps: 7500, payloadKbps: 7800 };
  const spike = { ...ok, second: 69, payloadKbps: 29649 };
  assert.equal(steadyPayload([]).pass, false);
  assert.equal(steadyPayload([ok, spike]).pass, false);
  assert.equal(steadyPayload([ok, { ...spike, payloadKbps: 15000 }]).pass, false);
  for (const patch of [{ stable: false }, { pictures: 29 }, { second: 3 }]) {
    assert.deepEqual(steadyPayload([ok, { ...spike, ...patch }]), { pass: true, seconds: 1, peakRatio: 1.04 });
  }
});

test('synthetic game sound is bound to the exact member, publication and audio generation', () => {
  const video = { track: 21, kind: 'video', game_audio_track: 121, member_id: 7 };
  const game = { track: 121, kind: 'audio', audio_kind: 'game', member_id: 7, generation: 4, codec: 'opus' };
  assert.deepEqual(replayGameLane([video, game], 21), { track: 121, generation: 4, codec: 'opus' });
  for (const change of [{ track: 122 }, { member_id: 8 }, { generation: 0 }, { generation: null },
    { codec: 'av1' }, { audio_kind: 'microphone' }, { kind: 'video' }]) {
    assert.equal(replayGameLane([video, { ...game, ...change }], 21), null);
  }
  assert.equal(replayGameLane([{ ...video, game_audio_track: null }, game], 21), null);
});

test('a steady tone cannot mask a long concealment or an unreadable observation', () => {
  const ok = { concealed: 0, unreadable: 0, foreign: 0, lost: 0 };
  for (const field of Object.keys(ok)) {
    assert.equal(audioContinuity({ ...ok, [field]: 1 }, false, 0).pass, false);
  }
  assert.equal(audioContinuity(ok, false, 0).pass, true);
  for (const [burst, budget] of [[0, 150], [100, 150], [50, 100]]) {
    const report = { ...ok, lost: 3, concealed: budget * 48 };
    assert.deepEqual(audioContinuity(report, true, burst), { pass: true, concealedMs: budget, budgetMs: budget });
    for (const concealed of [report.concealed + 1, null, NaN, -1]) {
      assert.equal(audioContinuity({ ...report, concealed }, true, burst).pass, false);
    }
  }
});
