import test from 'node:test';
import assert from 'node:assert/strict';
import { RoomMedia } from '../src/browser/room-media.mjs';
import { DeviceProfiles, knownDefaultInput } from '../src/browser/device-profiles.mjs';

const out = (deviceId, label = deviceId) => ({kind:'audiooutput', deviceId, label});
const mic = (deviceId, groupId, label = deviceId) => ({kind:'audioinput', deviceId, groupId, label});
const speakers = out('desk', 'Desk speakers');
const a = out('a', 'Studio headset'), b = out('b', 'Travel headset');
const headsetMic = mic('headset', 'a');

async function client(t) {
  const local = new Map(), actions = new Map();
  const audio = {dataset:{}, paused:false, muted:false, srcObject:{}, pause() { this.paused = true; },
    async setSinkId(id) { if (id === 'broken') throw Error('Disconnected'); this.sinkId = id; }};
  const m = Object.assign(Object.create(RoomMedia.prototype), {
    life:new AbortController(), outputId:'a', outputs:{querySelectorAll:() => [audio]},
    call:{listening:true, muted:true, mic:{value:'headset'}, inputId:'headset'},
    preferences:{outputId:'a', inputId:'headset', ns:'standard', echo:true, agc:false, voiceVolume:75},
    play(el) { el.paused = false; }, canRouteOutput:() => true,
    deviceNotice(kind, title, detail, entries) { actions.set(kind,{title,detail,...Object.fromEntries(entries)}); },
    clearDeviceNotice(kind) { actions.delete(kind); },
    requestMic() { assert.fail('Unexpected capture'); }, capture() { assert.fail('Unexpected capture'); },
  });
  const devices = { list:[speakers,a,headsetMic], async enumerateDevices() { return this.list; } };
  const storage = () => ({ getItem:k => local.get(k), setItem:(k,v) => local.set(k,v) });
  const profiles = m.profiles = new DeviceProfiles(m, devices, storage);
  const connect = (...list) => { devices.list = list; return profiles.refresh(); };
  const doc = globalThis.document;
  globalThis.document = {createElement:() => ({setSinkId:async () => {}})};
  t.after(() => { if (doc) globalThis.document = doc; else delete globalThis.document; });
  await profiles.refresh();
  return {m, profiles, devices, storage, actions, connect, audio};
}

test('the default must identify one labelled, concrete input', () => {
  const alias = mic('default','g'), desk = mic('desk','g');
  assert.equal(knownDefaultInput([alias,headsetMic,desk]), desk);
  assert.equal(knownDefaultInput([alias,headsetMic]), null);
  assert.equal(knownDefaultInput([alias,desk,mic('duplicate','g')]), null);
  assert.equal(knownDefaultInput([mic('hidden','',''),desk]), null);
  assert.equal(knownDefaultInput([desk,headsetMic]), desk);
});

test('restart loads only local preferences. A disabled device never steals playback', async t => {
  const {m, profiles, devices, storage, connect} = await client(t);
  profiles.enable(a.deviceId, a.label, false);
  await m.setOutput('desk');
  await connect(speakers);
  await connect(speakers,a);
  assert.equal(m.outputId,'desk');
  const restarted = new DeviceProfiles(m, devices, storage);
  await restarted.refresh();
  assert.deepEqual(restarted.list(), [{id:'a',label:a.label,enabled:false,connected:true,inputId:'headset',echo:true,agc:false,ns:'standard'}]);
  const undo = restarted.forget('a');
  assert.equal(restarted.list().length,0);
  undo();
  assert.equal(restarted.list()[0].label,a.label);
  assert.equal(m.outputId,'desk');
});

test('loss pauses playback. Speaker recovery is explicit. Partial restore and Undo never capture', async t => {
  const {m, profiles, actions, connect, audio} = await client(t);
  profiles.enable('a',a.label,true);
  await m.setOutput('desk');
  await m.setOutput('a');
  await connect(speakers);
  assert.ok(m.outputPaused && audio.paused && audio.muted);
  assert.equal(m.outputId,'a');
  await actions.get('output')['Use Desk speakers']();
  assert.equal(audio.sinkId,'desk');
  assert.ok(!audio.paused && !audio.muted);
  await m.setInput('other');
  await m.setNoise('off');
  await connect(speakers,a);
  assert.equal(audio.sinkId,'a');
  assert.equal(m.preferences.ns,'standard');
  assert.equal(m.preferences.inputId,'headset');
  assert.match(actions.get('setup').detail,/unavailable/);
  assert.ok(actions.get('setup')['Choose input']);
  await connect(speakers,a,headsetMic);
  assert.ok(m.call.listening && m.call.muted);
  await actions.get('setup').Undo();
  assert.equal(m.outputId,'desk');
  assert.equal(m.preferences.ns,'off');
  assert.equal(m.preferences.inputId,'other');
  assert.equal(m.preferences.voiceVolume,75);
  assert.ok(m.call.listening && m.call.muted);
});

test('Undo returns to paused state, including if previous speakers disappeared', async t => {
  const {m,profiles,connect,actions,audio} = await client(t);
  profiles.enable('a',a.label,true);
  await connect(speakers);
  await connect(a,speakers);
  await actions.get('setup').Undo();
  assert.ok(m.outputPaused && audio.muted);
  await m.setOutput('desk');
  await connect(speakers);
  await connect(speakers,a);
  await connect(a);
  await actions.get('setup').Undo();
  assert.ok(m.outputPaused && audio.paused);
  assert.equal(m.outputId,'desk');
  assert.deepEqual(Object.keys(actions.get('output')),['title','detail','Choose speaker']);
});

test('an opted-in working headset wins over a second headset. Old switch offers expire', async t => {
  const {m,profiles,connect,actions} = await client(t);
  profiles.enable('a',a.label,true);
  await connect(a,b);
  await m.setOutput('b');
  profiles.enable('b',b.label,true);
  await m.setOutput('a');
  await connect(a);
  await connect(a,b);
  assert.equal(m.outputId,'a');
  const switchTo = actions.get('setup')['Switch to Travel headset'];
  await switchTo();
  assert.equal(m.outputId,'b');
  await m.setOutput('desk');
  await switchTo();
  assert.equal(m.outputId,'desk');
});

test('processing changes persist to the active setup and Undo restores both, including in Listen only', async t => {
  const {m,profiles,actions} = await client(t);
  profiles.enable('a',a.label,true);
  await m.setAgc(true);
  assert.equal(profiles.get('a').agc,true);
  assert.equal(actions.get('saved').title,a.label);
  await actions.get('saved').Undo();
  assert.equal(profiles.get('a').agc,false);
  assert.equal(m.preferences.agc,false);
  actions.clear();
  profiles.storage = () => { throw Error('blocked'); };
  await assert.rejects(m.setNoise('off'), /blocked/);
  assert.equal(profiles.get('a').ns,'standard');
  assert.equal(m.preferences.ns,'standard');
  assert.equal(actions.size,0);
});

test('ending a call with a temporary output cannot unpause a stream on the default route', async t => {
  const {m,audio,actions} = await client(t);
  m.preferences.outputId = '';
  m.game = {};
  m.call.joinOutputId = 'a';
  m.pauseOutput();
  m.setOutput = () => assert.fail('Must not route a paused stream to speakers');
  m.restoreCallOutput(m.call);
  assert.equal(m.outputId,'');
  assert.ok(m.outputPaused && audio.muted && audio.paused);
  assert.ok(actions.get('output')['Use system default']);
  assert.ok(actions.get('output')['Choose speaker']);
});

test('a failed preferences write rolls back live processing as well as local settings', async t => {
  const {m,profiles,actions} = await client(t);
  profiles.enable('a',a.label,true);
  const states = [];
  m.call.stream = { getAudioTracks:() => [{applyConstraints:async c => states.push(c.echoCancellation)}] };
  m.onVoiceChange = () => false;
  await assert.rejects(m.setEcho(false), /save/);
  assert.deepEqual(states,[false,true]);
  assert.equal(m.preferences.echo,true);
  assert.equal(profiles.get('a').echo,true);
  assert.equal(actions.size,0);
});

test('a same-name output remains separate until linked explicitly, and linking is reversible', async t => {
  const {m,profiles,connect} = await client(t);
  profiles.enable('a',a.label,true);
  await connect(speakers,out('replacement',a.label));
  assert.equal(m.outputId,'a');
  assert.equal(profiles.get('replacement'),undefined);
  await m.setOutput('replacement');
  await m.setNoise('off');
  const undo = await profiles.relink('a','replacement',a.label);
  assert.equal(profiles.get('replacement').enabled,true);
  assert.equal(m.preferences.ns,'standard');
  await undo();
  assert.equal(m.preferences.ns,'off');
  assert.equal(profiles.get('a').enabled,true);
  assert.equal(profiles.get('replacement'),undefined);
});

test('a failed sink change leaves the previous route intact', async t => {
  const {m,audio} = await client(t);
  await assert.rejects(m.setOutput('broken'), /Disconnected/);
  assert.equal(audio.sinkId,'a');
  assert.equal(m.preferences.outputId,'a');
  assert.equal(m.outputId,'a');
});
