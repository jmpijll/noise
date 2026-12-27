import test from 'node:test';
import assert from 'node:assert/strict';
import { roomCues, cueEnabled, cueGroups, playChime } from '../src/browser/extras.mjs';
import { RoomMedia } from '../src/browser/room-media.mjs';

test('room tones follow voice membership and streamer identity through track changes', () => {
  const call = { channel: 7 };
  const video = { kind:'video', member_id:3, track:9, generation:1 };
  const sample = (ids, tracks = []) => roomCues(call,{voice_members:ids, tracks},1);
  assert.deepEqual(sample([1,2,3], [video]), []);
  assert.deepEqual(sample([1,3,2], [{...video, generation:2}]), []);
  assert.deepEqual(sample([1,3,2]), ['ended']);
  assert.deepEqual(sample([1,3,2], [video]), ['live']);
  assert.deepEqual(sample([1,2,4,5]), ['memberJoin','memberLeave']);
  assert.deepEqual(sample([1,2,4,5]), []);
  assert.deepEqual(sample([]), []);
  assert.deepEqual(sample([1,2]), []);
});
test('viewer cues only for this publication, ignore unknown viewer counts', () => {
  const call = { channel: 7 }, share = {channel:7, live:true, track:3, generation:2};
  const sample = viewers => roomCues(call, { voice_members:[1,2],
    tracks:[{kind:'video',member_id:1,track:3,generation:2,viewers}] }, 1, share);
  assert.deepEqual(sample(0), []);
  assert.deepEqual(sample(2), ['viewerJoin']);
  assert.deepEqual(sample(1), ['viewerLeave']);
  assert.deepEqual(sample(undefined), []);
  assert.deepEqual(sample(0), []);
  share.live = false;
  assert.deepEqual(sample(2), []);
});
test('master, group and individual controls, with opt-in PTT', () => {
  for (const [group, list] of Object.entries(cueGroups)) for (const kind of Object.keys(list)) {
    assert.equal(cueEnabled({}, kind), !['press','release'].includes(kind));
    const cueChoices = { [kind]:true };
    assert.equal(cueEnabled({cueChoices}, kind), true);
    assert.equal(cueEnabled({sounds:false,cueChoices}, kind), false);
    assert.equal(cueEnabled({[group]:false,cueChoices}, kind), false);
    assert.equal(cueEnabled({cueChoices:{[kind]:false}}, kind), false);
  }
});
test('every preview plays at the selected volume, deafen silences local cues', async t => {
  const gains = [];
  class Context {
    createGain() { return { gain:{setValueAtTime(){},linearRampToValueAtTime(g){gains.push(g);},exponentialRampToValueAtTime(){}},connect(){} }; }
    createOscillator() { return { frequency:{setValueAtTime(){}},connect:g=>g,start(){},stop(){} }; }
  }
  const old = globalThis.AudioContext;
  globalThis.AudioContext = Context;
  t.after(() => { globalThis.AudioContext = old; });
  for (const group of Object.values(cueGroups)) for (const kind of Object.keys(group)) {
    await playChime(kind,true,'',0);
    assert.equal(gains.length,0);
    await playChime(kind);
    const original = gains.splice(0);
    assert.ok(original.length,kind);
    await playChime(kind,true,'',50);
    assert.deepEqual(gains.splice(0), original.map(g=>g/2));
  }
  RoomMedia.prototype.cue.call({deafened:true},'memberJoin');
  assert.equal(gains.length,0);
});
test('PTT confirms the transmit edges only, including a held key', () => {
  const events = [];
  const call = {mode:'ptt', connected:true, sendTrack:{}};
  const media = {call, cue:kind=>events.push(kind), isPtt:()=>true, resumeMic(){}};
  for (const pressed of [false,true,true,false,false]) {
    call.pressed = pressed;
    RoomMedia.prototype.applyTransmit.call(media,call);
  }
  call.muted = call.pressed = true;
  RoomMedia.prototype.applyTransmit.call(media,call);
  assert.deepEqual(events,['press','release']);
});
test('one loss and recovery tone per outage and no join storm on return', () => {
  const events = [];
  const call = { joinedOnce:true, connected:true, net:'', channel:4, cueRoster:{} };
  const media = {call,memberId:1,drawIssue(){},announce(){},reportDesktopVoice(){},cue:k=>events.push(k)};
  for (const net of ['retry','connecting','retry','','unstable',''])
    RoomMedia.prototype.setNet.call(media,call,net);
  RoomMedia.prototype.observeSounds.call(media,4,{voice_members:[1,2,3]});
  RoomMedia.prototype.observeSounds.call(media,5,{voice_members:[1,2]});
  assert.deepEqual(events,['lost','restored']);
});
