// Pure Node regression tests. No browser process, devices, relay or network.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { RoomMedia } from '../src/browser/room-media.mjs';
import { ScreenShare } from '../src/browser/screen-share.mjs';
import { qualitySample } from '../src/browser/stream-quality.mjs';
import { sendMetrics, senderConstraintText, videoCandidatePair, selectVideoRtp } from '../src/browser/streaming.mjs';
import { publishStills } from '../src/browser/voice-preview.mjs';

function publisher(t, maintainFps = true) {
  let tick;
  t.mock.method(globalThis, 'setInterval', fn => { tick = fn; });
  let timestamp = 0, framesEncoded = 0, frames = 0;
  const updates = [];
  let params = { encodings:[{maxFramerate:60, maxBitrate:14e6, scaleResolutionDownBy:1}] };
  const sender = {
    track: Object.freeze({kind:'video', contentHint:'motion'}),
    getParameters: () => structuredClone(params),
    setParameters: async next => {
      params = next;
      updates.push(next);
    },
  };
  const pc = {getSenders: () => [sender]};
  const active = {peer:{pc}, codec:'h264', options:{fps:60, resolution:1080, maintainFps}};
  const share = Object.assign(Object.create(ScreenShare.prototype), {active, draw() {}});
  share.watchQuality(active);
  const sample = async (encoded, {input = 60, height = 1080, limit = 'none', sourceHeight = 1080} = {}) => {
    timestamp += 1000;
    framesEncoded += encoded;
    frames += input;
    pc.getStats = async () => new Map([
      ['video', {id:'video', type:'outbound-rtp', kind:'video', mediaSourceId:'source',
        frameHeight:height, frameWidth:Math.round(height * 16 / 9), qualityLimitationReason:limit,
        timestamp, framesEncoded, bytesSent:timestamp * 450, targetBitrate:3.6e6}],
      ['source', {id:'source', type:'media-source', kind:'video', height:sourceHeight, frames, timestamp}],
    ]);
    await tick();
  };
  return {sample, active, updates};
}

test('1080p60 H264 with sustained 23 fps takes one motion step and waits for real recovery', async t => {
  const {sample, active, updates} = publisher(t);
  await sample(60);
  for (let i = 0; i < 3; i++) await sample(23, {limit:'bandwidth'});
  assert.equal(updates.length, 0);
  await sample(23, {limit:'bandwidth'});
  assert.equal(active.metrics.fps, 23);
  assert.equal(active.metrics.mbps, 3.6);
  assert.equal(active.limit, 'bandwidth');
  assert.match(active.diagnostics, /Browser capture 60 fps · Encoded 23 fps/);
  assert.deepEqual(updates, [{encodings:[{maxFramerate:60, maxBitrate:14e6, scaleResolutionDownBy:1.5}],
    degradationPreference:'maintain-resolution'}]);
  // Quiet menus, a sticky limit, then a short unthrottled spell.
  for (let i = 0; i < 12; i++) await sample(1, {input:1, height:720});
  for (let i = 0; i < 14; i++) await sample(60, {limit:'bandwidth', height:720});
  for (let i = 0; i < 9; i++) await sample(60, {height:720});
  assert.equal(updates.length, 1);
  await sample(60, {height:720});
  assert.equal(updates[1].encodings[0].scaleResolutionDownBy, 1);
  assert.equal(updates[1].degradationPreference, 'maintain-framerate');
});

test('automatic size oscillations on a moving, constant-size source settle at the lower size', async t => {
  const {sample, updates} = publisher(t);
  for (const height of [1080, 720, 1080, 720]) await sample(55, {height});
  assert.equal(updates.length, 1);
  assert.equal(updates[0].encodings[0].scaleResolutionDownBy, 1.5);
  for (let i = 0; i < 60; i++) await sample(23, {height:720});
  assert.equal(updates.length, 1, 'moderate pressure should never shrink below 720p');
});

test('a steady browser reduction is left alone and an application reduction can recover on a slower source', async t => {
  const {sample, updates} = publisher(t);
  for (const height of [1080, 960, 840, 720]) await sample(60, {height});
  assert.equal(updates.length, 0);
  for (let i = 0; i < 4; i++) await sample(23);
  assert.equal(updates[0].encodings[0].scaleResolutionDownBy, 1.5);
  for (let i = 0; i < 29; i++) await sample(30, {input:30, height:720});
  assert.equal(updates.length, 1);
  await sample(30, {input:30, height:720});
  assert.equal(updates[1].encodings[0].scaleResolutionDownBy, 1);
});

test('capture paths and concrete server limits remain distinguishable in detailed stats', () => {
  const browser = {stream:{}, metrics:{codec:'h264', fps:23}, limit:'bandwidth'};
  assert.match(sendMetrics(browser, true), /^H264 · 23 fps · Browser capture$/);
  assert.match(sendMetrics({nativeReady:true}, true), /Native capture/);
  assert.equal(senderConstraintText(browser), 'Bandwidth is limiting quality');
  browser.allocation = {limiting_reason:'server_upload',requested_kbps:20000,effective_kbps:10000};
  browser.metrics.availableKbps=4000;
  browser.negotiatedCapWarning='Negotiated session cap (10.0 Mbps) limits this upgrade';
  browser.stream.getAudioTracks=()=>[];
  for (const limit of ['bandwidth',null]) {
    browser.limit=limit;
    const text='Server cap 10 Mbps of 20 Mbps requested';
    assert.equal(senderConstraintText(browser),text);
    assert.equal(ScreenShare.prototype.sharingStatus(browser),'Sharing picture only · '+text);
  }
  browser.allocation=undefined;
  browser.committedKbps=20000;
  assert.equal(senderConstraintText(browser),'');
  browser.allocation={requested_kbps:20000,effective_kbps:20000};
  assert.equal(senderConstraintText(browser),browser.negotiatedCapWarning);
  browser.allocation=undefined;
  delete browser.committedKbps;
  assert.equal(senderConstraintText(browser),browser.negotiatedCapWarning);
});

test('a zero host budget and a zero grant while waiting for viewers are distinct', () => {
  const active = {metrics:{requested_kbps:20000,host_grant_kbps:0,effective_kbps:0},
    allocation:{requested_kbps:20000,effective_kbps:0,limiting_reason:'server_upload'}};
  assert.equal(senderConstraintText(active), 'Server cap 0 Mbps of 20 Mbps requested');
  active.allocation.limiting_reason = 'no_viewers';
  assert.equal(senderConstraintText(active), 'Waiting for viewers');
  active.allocation = {requested_kbps:20000,effective_kbps:20000};
  assert.equal(senderConstraintText(active), 'Sender has 0 of 20 Mbps requested');
});

test('a previous sender grant during a live upgrade does not imply a server budget cap', () => {
  const active = {
    nativeReady:true,
    metrics:{requested_kbps:30000, host_grant_kbps:15000, effective_kbps:15000},
  };
  assert.equal(senderConstraintText(active), 'Sender has 15 of 30 Mbps requested');
  active.allocation = {requested_kbps:30000, effective_kbps:30000};
  assert.equal(senderConstraintText(active), 'Sender has 15 of 30 Mbps requested');
  assert.match(sendMetrics(active, true), /Sender grant 15 Mbps/);
  active.metrics.host_grant_kbps = active.metrics.effective_kbps = 30000;
  assert.equal(senderConstraintText(active), '');
  active.allocation = {requested_kbps:30000, effective_kbps:15000, limiting_reason:'server_upload'};
  assert.equal(senderConstraintText(active), 'Server cap 15 Mbps of 30 Mbps requested');
});

test('a late browser grant cannot reapply a previous server cap after a downgrade', async () => {
  const old={requested_kbps:20000,effective_kbps:10000,limiting_reason:'server_upload'};
  const active={channel:1,track:21,generation:7,allocation:old,limited:true};
  const root={track:21,member_id:1,kind:'video',generation:7,allocation:old};
  const store={host:async op=>op==='presence'?{tracks:[root]}:{}};
  let removed=0;
  const share=Object.assign(Object.create(ScreenShare.prototype),{active,memberId:()=>1,store,
    limitToast:{remove(){removed++;}}});
  await share.writeBrowserSettings(active,{bitrate:5},'Generated');
  assert.equal(active.allocation,undefined);
  assert.equal(removed,1);
  const current={requested_kbps:5000,effective_kbps:5000};
  share.observe(1,{tracks:[{...root,allocation:current}]});
  share.observe(1,{tracks:[root]});
  share.observe(1,{tracks:[{...root,generation:8,allocation:{...current,effective_kbps:2000}}]});
  assert.equal(active.allocation,current);
  assert.equal(senderConstraintText(active),'');
});

test('bitrate-only edits retain capture, scale and cooldown, including a rejected host update', async () => {
  let params={degradationPreference:'maintain-resolution',
    encodings:[{maxFramerate:60,maxBitrate:15e6,scaleResolutionDownBy:2}]};
  let configured=0;
  const track={kind:'video',readyState:'live',applyConstraints:async()=>{configured++;}};
  const video={track,getParameters:()=>structuredClone(params),setParameters:async p=>{params=p;}};
  const active={fps4kGen:7,options:{resolution:1440,fps:60,maintainFps:true,bitrate:15},
    peer:{pc:{getSenders:()=>[video]}}};
  const share=Object.assign(Object.create(ScreenShare.prototype),{active,room:()=>({streaming:true}),
    writeBrowserSettings:async()=>{throw Error('rejected');}});
  const edit=()=>share.changeBrowser(active,{...active.options,bitrate:20},'quality',{},{});
  await assert.rejects(edit(),/rejected/);
  assert.equal(params.encodings[0].maxBitrate,15e6);
  share.writeBrowserSettings=async()=>{};
  await edit();
  assert.equal(params.encodings[0].maxBitrate,20e6);
  assert.equal(params.degradationPreference,'maintain-resolution');
  assert.equal(params.encodings[0].scaleResolutionDownBy,2);
  assert.equal(configured,0);
  assert.equal(active.fps4kGen,7);
});

test('a large hardware H264 cut changes the rate and picture together and rolls back both on host rejection',async()=>{
  for (const [codec,hw,maintainFps,height,cap,expected] of [
    ['h264',true,true,1080,5,2],['h264',true,true,720,5,4/3],
    ['h264',false,true,1080,5,4/3],['h264',true,false,1080,5,4/3],
    ['h265',true,true,1080,5,4/3],['h264',true,true,1080,15,4/3],
  ]) {
    const before={degradationPreference:'maintain-resolution',
      encodings:[{maxFramerate:60,maxBitrate:20e6,scaleResolutionDownBy:4/3}]};
    let params=structuredClone(before);
    const changes=[];
    const video={track:{kind:'video',readyState:'live'},getParameters:()=>structuredClone(params),
      setParameters:async p=>{params=p;changes.push(p);}};
    const active={codec,metrics:{hw,height,captureHeight:1440},options:{resolution:1440,fps:60,maintainFps,bitrate:20},
      peer:{pc:{getSenders:()=>[video]}}};
    const share=Object.assign(Object.create(ScreenShare.prototype),{active,room:()=>({streaming:true}),
      writeBrowserSettings:async()=>{throw Error('refused');}});
    const edit=()=>share.changeBrowser(active,{...active.options,bitrate:cap},'quality',{},{});
    await assert.rejects(edit(),/refused/);
    assert.deepEqual(params,before);
    assert.equal(active.fps4kGen,undefined);
    share.writeBrowserSettings=async()=>{};
    changes.length=0;
    await edit();
    assert.equal(changes.length,1);
    assert.equal(params.encodings[0].scaleResolutionDownBy,expected);
    assert.equal(params.encodings[0].maxBitrate,cap*1e6);
    assert.equal(active.fps4kGen,expected===2 ? 1 : undefined,'only a committed picture change cancels a trial');
  }
});

test('naturally slow sources, window resizes, brief dips and settings changes do not trigger scaling', async t => {
  const {sample, active, updates} = publisher(t);
  for (let i = 0; i < 10; i++) await sample(23, {input:23});
  for (const height of [1080, 720, 1080, 720, 1080]) await sample(55, {height, sourceHeight:height});
  for (let i = 0; i < 3; i++) await sample(23);
  active.fps4kGen = 1;
  for (let i = 0; i < 3; i++) await sample(23);
  await sample(60);
  assert.deepEqual(updates, []);
});

test('turning frame-rate priority off leaves the user’s requested resolution alone', async t => {
  const {sample, updates} = publisher(t, false);
  for (let i = 0; i < 20; i++) await sample(23, {limit:'cpu'});
  assert.deepEqual(updates, []);
});

function richPublisher(t, {resolution = 1440, fps = 60, bitrate = 18, maintainFps = true, software = false} = {}) {
  let tick;
  t.mock.method(globalThis, 'setInterval', fn => { tick = fn; });
  let timestamp = 0, framesEncoded = 0, frames = 0, bytesSent = 0, totalEncodeTime = 0;
  let packetsSent = 0, totalPacketSendDelay = 0, qpSum = 0;
  const updates = [];
  let params = {
    degradationPreference: maintainFps ? 'maintain-framerate' : 'maintain-resolution',
    encodings: [{maxFramerate: fps, maxBitrate: bitrate * 1e6, scaleResolutionDownBy: 1}],
  };
  const sender = {
    track: Object.freeze({kind: 'video', contentHint: maintainFps ? 'motion' : 'detail'}),
    getParameters: () => structuredClone(params),
    setParameters: async next => {
      params = structuredClone(next);
      updates.push(structuredClone(next));
    },
  };
  const pc = {getSenders: () => [sender]};
  const active = {peer: {pc}, codec: 'h264', options: {fps, resolution, bitrate, maintainFps}};
  const share = Object.assign(Object.create(ScreenShare.prototype), {active, draw() {}});
  share.watchQuality(active);
  const sample = async (encoded, {
    input = fps,
    height = resolution,
    width = Math.round(height * 16 / 9),
    sourceHeight = resolution,
    sourceWidth = Math.round(sourceHeight * 16 / 9),
    limit = 'none',
    mbps = 4,
    targetBitrate = 3.6e6,
    bwe = 18_128_000,
    encMs = 4.5,
    packetMs = 0,
    qp,
    rtt = 0.02,
    loss = 0,
    includePair = true,
    includeRemote = true,
    reportAge = 0,
    power = !software,
    impl = software ? 'libvpx' : 'MediaFoundation',
    ssrc = 1,
    editStats,
  } = {}) => {
    timestamp += 1000;
    framesEncoded += encoded;
    frames += input;
    bytesSent += Math.round(mbps * 125_000);
    packetsSent += 1000;
    totalPacketSendDelay += packetMs;
    if(qp!=null) qpSum += encoded * qp;
    if (encMs != null) totalEncodeTime += (encoded * encMs) / 1000;
    const stats = new Map([
      ['video', {
        id: 'video', type: 'outbound-rtp', kind: 'video', mediaSourceId: 'source',
        transportId: 'transport', remoteId: 'remote',
        frameWidth: width, frameHeight: height, qualityLimitationReason: limit,
        timestamp, framesEncoded, bytesSent, targetBitrate, packetsSent, totalPacketSendDelay,
        qpSum:qp!=null ? qpSum : undefined,
        totalEncodeTime: encMs != null ? totalEncodeTime : undefined,
        powerEfficientEncoder: power, encoderImplementation: impl, ssrc,
      }],
      ['source', {
        id: 'source', type: 'media-source', kind: 'video',
        width: sourceWidth, height: sourceHeight, frames, timestamp,
      }],
    ]);
    if (includePair) {
      stats.set('transport', {id: 'transport', type: 'transport', selectedCandidatePairId: 'pair'});
      stats.set('pair', {
        id: 'pair', type: 'candidate-pair', selected: true, state: 'succeeded',
        availableOutgoingBitrate: bwe, currentRoundTripTime: rtt,
      });
    }
    if (includeRemote) {
      stats.set('remote', {
        id: 'remote', type: 'remote-inbound-rtp', kind: 'video', localId: 'video',
        timestamp:timestamp-reportAge,
        fractionLost: loss, packetsLost: Math.round(loss * 1000),
      });
    }
    editStats?.(stats);
    pc.getStats = async () => stats;
    await tick();
  };
  return {sample, active, updates, params: () => params};
}

test('only the current video transport can supply sender and viewer path estimates',()=>{
  const a={id:'a',type:'candidate-pair',nominated:true,state:'succeeded',transportId:'audio'};
  const b={id:'b',type:'candidate-pair',nominated:true,state:'succeeded',transportId:'video'};
  const report=new Map([['a',a],['b',b]]);
  const video={transportId:'video',timestamp:5000};
  assert.equal(videoCandidatePair(report,video),b);
  assert.equal(videoCandidatePair(report,{}),null);
  b.selected=true;
  assert.equal(videoCandidatePair(report,{}),b);
  report.set('video',{type:'transport',selectedCandidatePairId:'missing'});
  assert.equal(videoCandidatePair(report,video),null);
  report.get('video').selectedCandidatePairId='b';
  b.state='in-progress';
  assert.equal(videoCandidatePair(report,video),b);
  for (const state of ['failed','cancelled','frozen','waiting']) {
    b.state=state;
    assert.equal(videoCandidatePair(report,video),null);
  }
  b.state='succeeded';
  b.timestamp=1000;
  assert.equal(videoCandidatePair(report,video),null);
  b.timestamp=5000;
  assert.equal(videoCandidatePair(report,video),b);
  report.get('video').id='video';
  assert.equal(videoCandidatePair(report,{}),b);
  report.set('audio',{type:'transport',id:'audio'});
  assert.equal(videoCandidatePair(report,{}),null, 'unlinked video cannot select between two transports');
  report.delete('audio');
  report.get('video').selectedCandidatePairId='a';
  assert.equal(videoCandidatePair(report,{}),null, 'an inferred transport cannot select a foreign pair');
});

test('a retired video SSRC omitted for one poll does not mask a stalled live track',()=>{
  for (const outbound of [true,false]) {
    const state={};
    const tick=(timestamp,values)=>selectVideoRtp(values.map(([id,frames])=>({
      timestamp,id,kind:'video',type:outbound?'outbound-rtp':'inbound-rtp',
      framesDecoded:frames,framesEncoded:frames,ssrc:id,
    })),state,outbound).id;
    tick(1000,[[1,5000],[2,0]]);
    assert.equal(tick(2000,[[1,5000],[2,30]]),2);
    assert.equal(tick(3000,[[2,30]]),2);
    assert.equal(tick(4000,[[1,5000],[2,30]]),2);
    assert.equal(tick(5000,[[1,5001],[2,30]]),1);
    for(let i=6;i<100;i++) tick(i*1000,[[i,10]]);
    assert.ok(state.counters.size<=2);
  }
});

test('a late poll cannot make a retired video SSRC look active at the next tick',()=>{
  const state={};
  function tick(timestamp,oldFrames,liveFrames) {
    const records=[oldFrames,liveFrames].map((framesEncoded,i)=>({
      type:'outbound-rtp',kind:'video',timestamp,id:String(i),framesEncoded,ssrc:i+1,
    }));
    return selectVideoRtp(records,state,true).id;
  }
  tick(1000,90,0);
  assert.equal(tick(2000,90,30),'1');
  tick(1500,89,30);
  assert.equal(tick(3000,90,30),'1');
});

test('a replaced source, ICE transport and RTCP report cannot lend stats to the active encoding',async t=>{
  const {sample,active,updates}=richPublisher(t);
  const editStats=stats=>{
    const video=stats.get('video');
    video.transportId='new-transport';
    video.mediaSourceId='new-source';
    stats.set('new-transport',{type:'transport',id:'new-transport',selectedCandidatePairId:'new-pair'});
    stats.get('remote').localId='other-video';
  };
  for(let i=0;i<13;i++) await sample(60,{height:720,editStats});
  assert.equal(active.metrics.availableKbps,null);
  assert.equal(active.metrics.lossPct,null);
  assert.equal(active.metrics.captureFps,null);
  assert.equal(active.metrics.rttMs,null);
  assert.deepEqual(updates,[]);
});

test('stale candidate and frozen source timestamps do not trigger recovery or false idle capture',async t=>{
  const {sample,active,updates}=richPublisher(t);
  const editStats=stats=>{
    stats.get('pair').timestamp=0;
    Object.assign(stats.get('source'),{frames:60,timestamp:1000});
  };
  for(let i=0;i<14;i++) await sample(60,{height:720,editStats});
  assert.equal(active.metrics.captureFps,null);
  assert.equal(active.metrics.availableKbps,null);
  assert.deepEqual(updates,[]);
});

test('an SSRC replacement cannot leave a failed browser trial locked to full size',async t=>{
  const {sample,updates}=richPublisher(t);
  for(let i=0;i<11;i++) await sample(60,{height:1080});
  assert.equal(updates[0].degradationPreference,'maintain-resolution');
  for(let i=0;i<3;i++) await sample(24,{ssrc:2,limit:'cpu',encMs:34});
  assert.equal(updates.at(-1).degradationPreference,'maintain-framerate');
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,1);
});

test('a moving share gives up an unfunded full-size lock after a sustained grant cut',async t=>{
  const {sample,active,updates}=richPublisher(t,{resolution:1080,bitrate:20});
  for(let i=0;i<12;i++) await sample(60,{height:720,encMs:4,bwe:10e6});
  for(let i=0;i<9;i++) await sample(60,{height:1080,bwe:10e6});
  assert.equal(updates[0].degradationPreference,'maintain-resolution');
  active.allocation={requested_kbps:20000,effective_kbps:5000};
  await sample(60,{height:1080,bwe:10e6});
  assert.equal(updates.length,1);
  await sample(60,{height:1080,bwe:10e6});
  assert.equal(updates.at(-1).degradationPreference,'maintain-framerate');
});

for(const reason of ['send queue','grant cut']) {
  test('an intermediate 1080p trial returns to 720p without a full-resolution spike on '+reason,async t=>{
    const {sample,active,updates}=richPublisher(t);
    for(let i=0;i<11;i++) await sample(60,{height:720,bwe:10e6});
    assert.equal(updates[0].encodings[0].scaleResolutionDownBy,1440/1080);
    if(reason==='grant cut') {
      for(let i=0;i<8;i++) await sample(60,{height:1080,bwe:10e6});
      active.allocation={effective_kbps:5000};
    }
    for(let i=0;i<2;i++) await sample(60,{height:1080,packetMs:reason==='send queue'?155:0,bwe:10e6});
    assert.equal(updates.length,2);
    assert.equal(updates[1].encodings[0].scaleResolutionDownBy,2);
    assert.equal(updates[1].degradationPreference,'maintain-resolution');
    for(let i=0;i<14;i++) await sample(60,{height:720,bwe:10e6});
    assert.equal(updates.length,2);
  });
}

test('a busy sender holds its working size until packets clear and then tests the next tier',async t=>{
  const {sample,updates}=richPublisher(t,{resolution:1080});
  for(let i=0;i<15;i++) await sample(60,{height:720,bwe:10e6,packetMs:65});
  assert.equal(updates.length,0);
  for(let i=0;i<10;i++) await sample(60,{height:720,bwe:10e6,packetMs:3});
  assert.equal(updates[0].degradationPreference,'maintain-resolution');
  await sample(0,{input:0});
  for(let i=0;i<2;i++) await sample(60,{packetMs:130});
  assert.equal(updates[1].degradationPreference,'maintain-framerate');
});

test('30 fps recovery uses the funded HD tier and waits for real CPU headroom',async t=>{
  const {sample,updates}=richPublisher(t,{resolution:1440,fps:30});
  await sample(30);
  for(let i=0;i<2;i++) await sample(3,{bwe:3e6});
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,2);
  for(let i=0;i<12;i++) await sample(30,{height:720,limit:'cpu',encMs:34,bwe:14e6});
  assert.equal(updates.length,1);
  for(let i=0;i<5;i++) await sample(30,{height:720,bwe:8e6});
  assert.equal(updates.length,2);
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,1440/1080);
  for(let i=0;i<8;i++) await sample(30,{height:1080,bwe:8e6});
  assert.equal(updates.length,2);
  for(let i=0;i<5;i++) await sample(30,{height:1080,bwe:14e6});
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,1);
});

test('a near-boundary estimate counts as stable but cannot itself authorize a larger picture',async t=>{
  const {sample,active,updates}=richPublisher(t);
  active.allocation={effective_kbps:10000};
  await sample(60);
  for(let i=0;i<2;i++) await sample(3,{bwe:3e6});
  for(let i=0;i<13;i++) await sample(60,{height:720,bwe:9663000});
  assert.equal(updates.length,1);
  await sample(60,{height:720,bwe:10e6});
  assert.equal(updates.length,2);
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,1440/1080);
});

test('expired loss with no other estimate is insufficient evidence to increase resolution',async t=>{
  const {sample,updates}=richPublisher(t);
  await sample(60);
  for(let i=0;i<2;i++) await sample(3,{bwe:3e6});
  for(let i=0;i<15;i++) await sample(60,{height:720,includePair:false,reportAge:6000,loss:0.1});
  assert.equal(updates.length,1);
  for(let i=0;i<11;i++) await sample(60,{height:720,bwe:12e6,reportAge:6000,loss:0.1});
  assert.equal(updates.length,2);
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,1440/1080);
});

test('power changes override encoder names and old receiver feedback expires',async t=>{
  const {sample,active}=richPublisher(t);
  const opts={impl:'MediaFoundationVideoEncodeAccelerator',loss:0.1,includePair:false};
  await sample(60,{...opts,power:true});
  assert.equal(active.metrics.hw,true);
  await sample(60,{...opts,power:false});
  assert.equal(active.metrics.hw,false);
  assert.equal(active.metrics.lossPct,10);
  await sample(60,{...opts,reportAge:5000});
  assert.equal(active.metrics.lossPct,null);
  await sample(60,{...opts,ssrc:2});
  assert.equal(active.metrics.intervalMs,0);
  assert.ok(Number.isNaN(active.metrics.mbps));
  await sample(60,{...opts,ssrc:2});
  assert.equal(active.metrics.intervalMs,1000);
  assert.equal(active.metrics.mbps,4);
});

test('pipelined hardware at 56 fps still needs relief when each frame is delayed by 240 ms', async t => {
  const {sample,active,updates}=richPublisher(t);
  active.codec='h265';
  await sample(60);
  for(let i=0;i<3;i++) await sample(56,{encMs:240});
  assert.equal(updates.length,0);
  await sample(58,{encMs:7});
  for(let i=0;i<4;i++) await sample(56,{encMs:240});
  assert.deepEqual(updates.map(p=>p.encodings[0].scaleResolutionDownBy),[1440/1080]);
  for(let i=0;i<29;i++) await sample(60,{height:1080,encMs:7});
  assert.equal(updates.length,1);
  await sample(60,{height:1080,encMs:7});
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,1);
  for(let i=0;i<4;i++) await sample(56,{encMs:240});
  for(let i=0;i<59;i++) await sample(60,{height:1080,encMs:7});
  assert.equal(updates.length,3);
  await sample(60,{height:1080,encMs:7});
  assert.equal(updates.length,4);
});

test('a stale bandwidth flag does not mask sustained hardware latency with measured headroom', async t=>{
  const {sample,updates}=richPublisher(t);
  for(let i=0;i<6;i++) await sample(55,{encMs:249,limit:'bandwidth',bwe:18e6});
  assert.deepEqual(updates.map(p=>p.encodings[0].scaleResolutionDownBy),[1440/1080]);
  // At 1080p the encoder just fits a 60 Hz tick. Another 33% increase
  // in frame height led to a 200+ ms queue in the live-switch fixture.
  for(let i=0;i<40;i++) await sample(60,{height:1080,encMs:14});
  assert.equal(updates.length,1);
  for(let i=0;i<10;i++) await sample(60,{height:1080,encMs:7});
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,1);
});

test('hardware delay alone cannot lower quiet, fixed, already reduced or loss-limited pictures', async t=>{
  for(const [options,n,stats] of [[{},30,{input:30}],[{maintainFps:false},55,{}],[{},55,{height:1080}],
      [{},55,{limit:'bandwidth',bwe:4e6}],[{},55,{limit:'bandwidth',bwe:null}],
      [{},55,{loss:0.1}],[{},55,{encMs:45}]]) {
    const {sample,updates}=richPublisher(t,options);
    for(let i=0;i<8;i++) await sample(n,{encMs:240,...stats});
    assert.equal(updates.length,0);
    t.mock.reset();
  }
});

for (const [resolution,height,bwe,next] of [[2160,1080,15e6,1440],[1440,720,11e6,1080]]) {
  test(`stuck browser at ${height}p can test ${next}p below full ${resolution}p bandwidth`, async t=>{
    const {sample,updates}=richPublisher(t,{resolution,bitrate:30});
    for(let i=0;i<11;i++) await sample(60,{height,bwe,encMs:3});
    assert.deepEqual(updates.map(p=>p.encodings[0].scaleResolutionDownBy),[resolution/next]);
    for(let i=0;i<18;i++) await sample(60,{height:next,bwe,encMs:6});
    assert.equal(updates.length,1);
  });
}

test('1440p60 H264 breaks out of sticky browser 540p collapse and recovers with 18 Mbps BWE', async t => {
  const {sample, active, updates} = richPublisher(t);
  await sample(60, {height: 1440, mbps: 14, targetBitrate: 18e6});
  // Reproduce 1440 -> 1080 -> 540p at 28 fps and 2-5 Mbps with 18.1 Mbps REMB/BWE.
  await sample(30, {height: 1080, mbps: 4.5, targetBitrate: 4.5e6, limit: 'bandwidth'});
  for (let i = 0; i < 3; i++) {
    await sample(28, {height: 540, mbps: 3.0, targetBitrate: 3.2e6, limit: 'bandwidth'});
  }
  assert.equal(updates.length, 0);
  await sample(28, {height: 540, mbps: 3.0, targetBitrate: 3.2e6, limit: 'bandwidth'});
  assert.equal(updates.length, 1);
  assert.ok(Math.abs(updates[0].encodings[0].scaleResolutionDownBy - 1440 / 1080) < 1e-6);
  assert.equal(updates[0].degradationPreference, 'maintain-resolution');
  assert.equal(active.metrics.height, 540);
  assert.equal(active.metrics.scale, 1, 'sample describes the scale before the new request');
  // Once 1080p runs at 60 fps, a stale bandwidth reason with 18.1 Mbps BWE and 0% loss
  // must not trap the stream downscaled; after 10 s it returns to full 1440p.
  for (let i = 0; i < 9; i++) {
    await sample(60, {height: 1080, mbps: 13.5, targetBitrate: 14e6, limit: 'bandwidth'});
  }
  assert.equal(updates.length, 1);
  await sample(60, {height: 1080, mbps: 13.5, targetBitrate: 14e6, limit: 'bandwidth'});
  assert.equal(updates.length, 2);
  assert.equal(updates[1].encodings[0].scaleResolutionDownBy, 1);
  assert.equal(active.metrics.scale, 1440 / 1080);
  assert.equal(updates[1].degradationPreference, 'maintain-framerate');
});

for (const [fps,input,height] of [[30,24,540],[60,23.976,540],[60,24,1080]]) {
  test(`recovery from browser ${height}p on ${input} fps content under a ${fps} cap`,async t=>{
    const {sample,updates}=richPublisher(t,{fps});
    await sample(input,{input});
    for(let i=0;i<(height<720?4:10);i++) await sample(input,{input,height});
    assert.equal(updates.length,1);
    assert.equal(updates[0].encodings[0].scaleResolutionDownBy,height===540 ? 1440/1080 : 1);
    assert.equal(updates[0].degradationPreference,'maintain-resolution');
  });
}

test('a clean 720p encoder at 3.26 Mbps does not prove that the link can carry 1080p',async t=>{
  const {sample,updates}=richPublisher(t);
  await sample(60);
  for(let i=0;i<4;i++) await sample(31);
  for(let i=0;i<6;i++) await sample(58,{height:1080});
  for(let i=0;i<4;i++) await sample(31,{height:1080,bwe:3.26e6,limit:'bandwidth'});
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,2);
  for(let i=0;i<25;i++) await sample(60,{height:720,bwe:3.26e6});
  assert.equal(updates.length,2);
  for(let i=0;i<10;i++) await sample(60,{height:720,bwe:18e6});
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,1440/1080);
});

test('reaching a low Custom cap does not force Chromium from 720p to 1080p', async t=>{
  const {sample,updates}=richPublisher(t,{resolution:1440,fps:60,bitrate:5});
  for(const bwe of [5e6,20e6]) {
    for(let i=0;i<16;i++) await sample(60,{height:720,bwe,limit:'bandwidth'});
  }
  assert.deepEqual(updates,[]);
});

test('a live host grant limits upscales even while WebRTC still reports the old capacity',async t=>{
  const {sample,active,updates}=richPublisher(t,{resolution:1440,fps:60,bitrate:20});
  active.allocation={requested_kbps:20000,effective_kbps:5000,limiting_reason:'server_upload'};
  for(let i=0;i<16;i++) await sample(60,{height:720,bwe:20e6});
  assert.deepEqual(updates,[]);
  active.allocation.effective_kbps=10000;
  for(let i=0;i<11;i++) await sample(60,{height:720,bwe:20e6});
  assert.equal(updates.length,1);
  assert.equal(updates[0].encodings[0].scaleResolutionDownBy,1440/1080);
  for(let i=0;i<25;i++) await sample(60,{height:1080,bwe:20e6});
  assert.equal(updates.length,1);
  active.allocation.effective_kbps=20000;
  for(let i=0;i<12;i++) await sample(60,{height:1080,bwe:20e6});
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,1);
});

test('a later bandwidth collapse releases a successful full-size lock before the encoder starves',async t=>{
  const {sample,updates}=richPublisher(t);
  for(let i=0;i<11;i++) await sample(43,{input:43,height:1080,limit:'bandwidth',encMs:6});
  assert.equal(updates[0].degradationPreference,'maintain-resolution');
  for(let i=0;i<12;i++) await sample(44,{input:44,height:1440,encMs:7});
  await sample(17,{input:44,height:1440,bwe:3.1e6,targetBitrate:2.49e6,limit:'bandwidth'});
  assert.equal(updates.length,2);
  assert.equal(updates[1].degradationPreference,'maintain-framerate');
  assert.equal(updates[1].encodings[0].scaleResolutionDownBy,1);
  for(let i=0;i<20;i++) await sample(45,{input:45,height:1080});
  assert.equal(updates.length,2);
});

test('a full-size browser trial releases under sustained bandwidth pressure even at 60 fps',async t=>{
  const {sample,updates}=richPublisher(t);
  for(let i=0;i<11;i++) await sample(60,{height:1080});
  for(let i=0;i<9;i++) await sample(60,{height:1440});
  assert.equal(updates[0].degradationPreference,'maintain-resolution');
  const low={bwe:2.2e6,targetBitrate:1.9e6,mbps:2.4};
  await sample(60,low);
  await sample(60);
  await sample(60,low);
  assert.equal(updates.length,1,'an isolated dip is not sustained pressure');
  await sample(60,low);
  assert.equal(updates.length,2);
  assert.equal(updates[1].degradationPreference,'maintain-framerate');
  assert.equal(updates[1].encodings[0].scaleResolutionDownBy,1);
  for(let i=0;i<4;i++) await sample(29,{...low,height:1440});
  assert.equal(updates[2].encodings[0].scaleResolutionDownBy,1440/1080,'release must not block a needed downstep');
});

test('a queued full-size H.264 encoder can reach HD on the first severely starved sample',async t=>{
  const {sample,updates}=richPublisher(t);
  for(let i=0;i<11;i++) await sample(44,{input:44,height:1080});
  for(let i=0;i<8;i++) await sample(46,{input:46,height:1440});
  assert.equal(updates[0].degradationPreference,'maintain-resolution');
  // b4unlockClock. The source kept moving while queued packets from
  // the old grant occupied more than half a second at the new rate.
  await sample(39,{input:47,bwe:3.3e6,targetBitrate:2.4e6,mbps:5.6,packetMs:10,limit:'bandwidth'});
  await sample(2,{input:46,bwe:1.6e6,targetBitrate:1.37e6,mbps:4.9,packetMs:751,limit:'bandwidth'});
  assert.equal(updates.length,2);
  assert.equal(updates[1].encodings[0].scaleResolutionDownBy,2);
  assert.equal(updates[1].degradationPreference,'maintain-resolution');
  for(let i=0;i<4;i++) await sample(46,{input:46,height:720,bwe:3.1e6});
  assert.equal(updates.length,2);
});

test('early HD downshift needs a low estimate, full-size starvation and an excessive send queue together',async t=>{
  const {sample,updates}=richPublisher(t);
  const congested={input:46,bwe:1.7e6,targetBitrate:1.4e6,mbps:4.9,packetMs:751,limit:'bandwidth'};
  for(const other of [{packetMs:10},{bwe:18e6},{height:540},{input:16},{mbps:1.2},{includePair:false}]){
    await sample(45);
    await sample(2,{...congested,...other});
    assert.equal(updates.length,0);
  }
  await sample(45);
  await sample(39,congested);
  assert.equal(updates.length,0);
  await sample(3,congested);
  assert.equal(updates[0].encodings[0].scaleResolutionDownBy,2);
});

test('browser size trials reject sustained send queue growth but tolerate one slow keyframe',async t=>{
  const {sample,updates}=richPublisher(t);
  for(let i=0;i<11;i++) await sample(45,{input:45,height:1080});
  for(const packetMs of [96,3,7,82]) await sample(45,{input:45,packetMs});
  assert.equal(updates.length,1);
  await sample(45,{input:45,packetMs:88});
  assert.equal(updates.length,2);
  assert.equal(updates[1].degradationPreference,'maintain-framerate');
  for(let i=0;i<22;i++) await sample(45,{input:45,height:1080});
  assert.equal(updates.length,2,'a failed trial waits before retrying');
});

test('a 360p emergency tier promptly returns to 720p only after sustained HD payload recovery',async t=>{
  const {sample,updates}=richPublisher(t);
  await sample(60);
  for(const height of [1440,1440,720,720]) {
    await sample(2,{input:48,height,bwe:1.9e6,limit:'bandwidth',mbps:0.9});
  }
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,4);
  for(let i=0;i<12;i++) await sample(54,{input:54,height:360,bwe:2e6,mbps:1.5});
  for(let i=0;i<3;i++) await sample(54,{input:54,height:360,mbps:0.9});
  for(let i=0;i<2;i++) await sample(54,{input:54,height:360,mbps:14});
  assert.equal(updates.length,2);
  await sample(54,{input:54,height:360,mbps:14});
  assert.equal(updates.length,3);
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,2);
});

test('emergency scaling cannot race an ongoing browser downshift and force 540p back up on a bad link',async t=>{
  const {sample,updates}=richPublisher(t);
  await sample(44,{input:44});
  for (const [height,encoded] of [[1080,46],[1080,14],[1080,2],[1080,2],[540,2],[540,2],[540,2],[540,50]]) {
    await sample(encoded,{height,input:50,limit:'bandwidth',bwe:1.55e6});
  }
  assert.equal(updates.length,0);
  for(let i=0;i<4;i++) await sample(50,{height:540,input:50,bwe:8e6});
  assert.equal(updates.length,1);
  assert.equal(updates[0].encodings[0].scaleResolutionDownBy,2);
});

test('a failed 540p recovery trial hands size back to the browser and waits before trying again',async t=>{
  const {sample,updates}=richPublisher(t);
  await sample(60);
  for(let i=0;i<4;i++) await sample(27,{height:540});
  assert.equal(updates.length,1);
  for(let i=0;i<6;i++) await sample(11,{height:1080,encMs:28,limit:'cpu'});
  assert.equal(updates.length,2);
  assert.equal(updates[1].degradationPreference,'maintain-framerate');
  assert.equal(updates[1].encodings[0].scaleResolutionDownBy,1);
  for(let i=0;i<25;i++) await sample(27,{height:540});
  assert.equal(updates.length,2);
});

test('a cpu-limited encoder already busy at 540p is not forced up to 720p',async t=>{
  const {sample,updates}=richPublisher(t);
  for(let i=0;i<12;i++) await sample(30,{height:540,encMs:10,limit:'cpu'});
  assert.equal(updates.length,0);
});

test('30 fps content recovers after an app step despite isolated sampling dips',async t=>{
  const {sample,updates}=richPublisher(t);
  await sample(60);
  for(let i=0;i<4;i++) await sample(28);
  assert.equal(updates.length,1);
  for(let i=0;i<45;i++) await sample([24,26,29,30,32][i%5],{input:30,height:1080});
  assert.equal(updates.length,2);
  assert.equal(updates[1].encodings[0].scaleResolutionDownBy,1);
});

test('a window resize survives a missing source poll and SSRC restart while scaled', async t=>{
  const {sample,active,updates}=richPublisher(t);
  for(let i=0;i<5;i++) await sample(23,{sourceHeight:1080,height:1080,bwe:3e6,limit:'bandwidth'});
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,1.5);
  await sample(60,{height:720,editStats:stats=>stats.delete('source')});
  await sample(0,{height:720,ssrc:2,editStats:stats=>{
    stats.get('source').framesPerSecond=60;
    stats.get('video').framesPerSecond=60;
  }});
  assert.equal(active.metrics.captureFps,null);
  assert.equal(active.metrics.fps,null);
  await sample(60,{height:960,ssrc:2});
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,1);
  assert.equal(updates.at(-1).degradationPreference,'maintain-framerate');
});

test('switching to full screen clears stale downscale, backoff and sticky browser caps', async t => {
  const {sample, updates} = richPublisher(t, {resolution: 1440, fps: 60, bitrate: 18});
  // Start windowed at 1080p and step down to 720p.
  await sample(60, {height: 1080, sourceHeight: 1080, mbps: 12});
  for (let i = 0; i < 4; i++) {
    await sample(23, {height: 1080, sourceHeight: 1080, mbps: 3.5, limit: 'bandwidth', bwe: 3e6});
  }
  assert.equal(updates.length, 1);
  assert.equal(updates[0].encodings[0].scaleResolutionDownBy, 1.5);
  // Switch to 1440p full screen (even with a brief transition frame dip):
  // stale scale=1.5 must immediately clear rather than pinning full screen downscaled.
  await sample(4, {height: 720, sourceHeight: 1440, mbps: 2.5, bwe: 18_128_000});
  assert.equal(updates.length, 2);
  assert.equal(updates[1].encodings[0].scaleResolutionDownBy, 1);
  assert.equal(updates[1].degradationPreference, 'maintain-framerate');
  // If Chromium keeps clamping full screen to 1080p despite 60 fps and 18.1 Mbps BWE,
  // sender clears the stuck maintain-framerate pixel restriction after 10 s.
  for (let i = 0; i < 9; i++) {
    await sample(60, {height: 1080, sourceHeight: 1440, mbps: 8, bwe: 18_128_000});
  }
  assert.equal(updates.length, 2);
  await sample(60, {height: 1080, sourceHeight: 1440, mbps: 8, bwe: 18_128_000});
  assert.equal(updates.length, 3);
  assert.equal(updates[2].encodings[0].scaleResolutionDownBy, 1);
  assert.equal(updates[2].degradationPreference, 'maintain-resolution');
});

test('1440p60 starvation from 1080p steps to 720p instead of 540p and restores tier by tier', async t => {
  const {sample, updates} = richPublisher(t, {resolution: 1440, fps: 60, bitrate: 18});
  await sample(60, {height: 1440, mbps: 14});
  // Moderate pressure steps 1440 -> 1080 (scale 4/3).
  for (let i = 0; i < 4; i++) await sample(26, {height: 1440, mbps: 5, encMs: 28, limit: 'cpu'});
  assert.equal(updates.length, 1);
  assert.ok(Math.abs(updates[0].encodings[0].scaleResolutionDownBy - 1440 / 1080) < 1e-6);
  // Two ticks of severe starvation must hit 720p (scale 2) first, never jumping 4/3 -> 8/3 (540p).
  await sample(4, {height: 1080, mbps: 1.5, encMs: 30, limit: 'cpu'});
  await sample(4, {height: 1080, mbps: 1.5, encMs: 30, limit: 'cpu'});
  assert.equal(updates.length, 2);
  assert.equal(updates[1].encodings[0].scaleResolutionDownBy, 2);
  // Recovery steps 720p -> 1080p -> 1440p cleanly rather than jumping 720p -> 1440p.
  for (let i = 0; i < 10; i++) await sample(60, {height: 720, mbps: 8, encMs: 5, limit: 'none'});
  assert.equal(updates.length, 3);
  assert.ok(Math.abs(updates[2].encodings[0].scaleResolutionDownBy - 1440 / 1080) < 1e-6);
  assert.equal(updates[2].degradationPreference, 'maintain-resolution');
  for (let i = 0; i < 10; i++) await sample(60, {height: 1080, mbps: 13, encMs: 5, limit: 'none'});
  assert.equal(updates.length, 4);
  assert.equal(updates[3].encodings[0].scaleResolutionDownBy, 1);
  assert.equal(updates[3].degradationPreference, 'maintain-framerate');
});

test('ineffective downscale on a ~28-30 fps moving bottleneck reverts to full size and cools down', async t => {
  const {sample, updates} = richPublisher(t, {resolution: 1440, fps: 60, bitrate: 18});
  await sample(60, {height: 1440, mbps: 14});
  for (let i = 0; i < 4; i++) await sample(28, {height: 1440, mbps: 8, encMs: 5, limit: 'none'});
  assert.equal(updates.length, 1);
  assert.ok(Math.abs(updates[0].encodings[0].scaleResolutionDownBy - 1440 / 1080) < 1e-6);
  // 1080p produces the exact same ~29 fps: must not cascade down to 720p, and after 6 s
  // reverts to 1440p and cools down for 30 s.
  for (let i = 0; i < 5; i++) await sample(29, {height: 1080, mbps: 6, encMs: 5, limit: 'none'});
  assert.equal(updates.length, 1);
  await sample(29, {height: 1080, mbps: 6, encMs: 5, limit: 'none'});
  assert.equal(updates.length, 2);
  assert.equal(updates[1].encodings[0].scaleResolutionDownBy, 1);
  assert.equal(updates[1].degradationPreference, 'maintain-framerate');
  for (let i = 0; i < 20; i++) await sample(29, {height: 1440, mbps: 8, encMs: 5, limit: 'none'});
  assert.equal(updates.length, 2, 'cooldown prevents immediate 1440 <-> 1080 thrashing');
});

test('genuine congestion, packet loss, or CPU overload never triggers blind resolution forcing', async t => {
  // Real 2.5 Mbps uplink congestion at 540p
  {
    const {sample, updates} = richPublisher(t, {resolution: 1440, fps: 60, bitrate: 18});
    await sample(60, {height: 1440, mbps: 2.5, bwe: 2.5e6, limit: 'bandwidth'});
    for (let i = 0; i < 12; i++) {
      await sample(28, {height: 540, mbps: 2.2, targetBitrate: 2.3e6, bwe: 2.5e6, limit: 'bandwidth'});
    }
    assert.deepEqual(updates, []);
  }
  // Real CPU overload (35 ms/frame) at 540p
  {
    const {sample, updates} = richPublisher(t, {resolution: 1440, fps: 60, bitrate: 18});
    await sample(60, {height: 1440, mbps: 10, bwe: 18_128_000, encMs: 35, limit: 'cpu'});
    for (let i = 0; i < 12; i++) {
      await sample(28, {height: 540, mbps: 3.5, bwe: 18_128_000, encMs: 35, limit: 'cpu'});
    }
    assert.deepEqual(updates, []);
  }
  // Real packet loss (8%) at 540p
  {
    const {sample, updates} = richPublisher(t, {resolution: 1440, fps: 60, bitrate: 18});
    await sample(60, {height: 1440, mbps: 10, bwe: 18_128_000, loss: 0.08, limit: 'bandwidth'});
    for (let i = 0; i < 12; i++) {
      await sample(28, {height: 540, mbps: 3.5, bwe: 18_128_000, loss: 0.08, limit: 'bandwidth'});
    }
    assert.deepEqual(updates, []);
  }
});

test('browser watchQuality populates structured numeric/enum telemetry fields on active.metrics', async t => {
  const {sample, active} = richPublisher(t, {resolution: 1440, fps: 60, bitrate: 18});
  await sample(60, {
    height: 1440, sourceHeight: 1440, mbps: 12, targetBitrate: 18e6,
    bwe: 18_128_000, encMs: 4.5, rtt: 0.024, loss: 0.015, limit: 'none',qp:27,
  });
  await sample(58, {
    input: 60, height: 1080, sourceHeight: 1440, mbps: 11.2, targetBitrate: 14_500_000,
    bwe: 18_128_000, encMs: 6.25, rtt: 0.024, loss: 0.015, limit: 'bandwidth',qp:51,packetMs:117,
  });
  assert.equal(active.metrics.codec, 'h264');
  assert.equal(active.metrics.width, 1920);
  assert.equal(active.metrics.height, 1080);
  assert.equal(active.metrics.fps, 58);
  assert.equal(active.metrics.hw, true);
  assert.equal(active.metrics.captureFps, 60);
  assert.equal(active.metrics.captureWidth, 2560);
  assert.equal(active.metrics.captureHeight, 1440);
  assert.equal(active.metrics.targetKbps, 14500);
  assert.equal(active.metrics.qp,51);
  assert.equal(active.metrics.packetDelayMs,117);
  assert.equal(active.metrics.availableKbps, 18128);
  assert.ok(Math.abs(active.metrics.encodeMs - 6.25) < 1e-6);
  assert.equal(active.metrics.reason, 'bandwidth');
  assert.equal(active.metrics.scale, 1);
  assert.equal(active.metrics.rttMs, 24);
  assert.ok(Math.abs(active.metrics.lossPct - 1.5) < 1e-6);

  const report = qualitySample(active.metrics, active);
  assert.equal(report.path, 'browser');
  assert.equal(report.hardware, true);
  assert.equal(report.state, 'bandwidth');
  assert.equal(report.metrics.capture_fps, 60);
  assert.equal(report.metrics.capture_width, 2560);
  assert.equal(report.metrics.capture_height, 1440);
  assert.equal(report.metrics.target_kbps, 14500);
  assert.equal(report.metrics.available_kbps, 18128);
  assert.equal(report.metrics.encode_us, 6250);
  assert.equal(report.metrics.scale_pct, 100);
  assert.equal(report.metrics.rtt_ms, 24);
  assert.equal(report.metrics.loss_bp, 150);

  // Missing optional WebRTC records report null rather than NaN or fabricated zeroes.
  await sample(60, {
    includePair: false, includeRemote: false, encMs: null, targetBitrate: null, limit: null,
  });
  assert.equal(active.metrics.targetKbps, null);
  assert.equal(active.metrics.qp,null);
  assert.equal(active.metrics.availableKbps, null);
  assert.equal(active.metrics.encodeMs, null);
  assert.equal(active.metrics.reason, null);
  assert.equal(active.metrics.rttMs, null);
  assert.equal(active.metrics.lossPct, null);
});

class Element extends EventTarget {
  constructor(tag) {
    super();
    this.tag = tag;
    this.children = [];
    this.dataset = {};
    this.classList = {toggle() {}};
  }
  append(...nodes) {
    for (const n of nodes) {
      n.parent = this;
      this.children.push(n);
    }
  }
  replaceChildren(...nodes) { this.children = []; this.append(...nodes); }
  after(node) { this.parent.append(node); }
  remove() { this.parent.children = this.parent.children.filter(c => c !== this); }
  setAttribute(name, val) { this[name] = val; }
  removeAttribute(name) { delete this[name]; }
  pause() { this.paused = true; }
  querySelector(selector) {
    for (const child of this.children) {
      if (child.tag === selector || child.className?.split(' ').some(c => '.' + c === selector)) return child;
      const nested = child.querySelector(selector);
      if (nested) return nested;
    }
    return null;
  }
}

function room(t, observe = true) {
  let notify;
  const globals = {
    window:new EventTarget(),
    document:Object.assign(new EventTarget(), {
      createElement: tag => new Element(tag), createElementNS: (_, tag) => new Element(tag), getElementById: () => null, hasFocus: () => false,
    }),
    localStorage:{ getItem: () => null },
    MutationObserver:class { observe() {} disconnect() {} },
    IntersectionObserver: observe ? class {
      constructor(fn) { notify = fn; }
      observe() {}
      disconnect() {}
    } : undefined,
    MediaStream:class {
      constructor(tracks) { this.tracks = tracks; }
      getVideoTracks() { return this.tracks.filter(t => t.kind === 'video'); }
    },
  };
  for (const [key, val] of Object.entries(globals)) {
    const old = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, {value:val, configurable:true});
    t.after(() => old ? Object.defineProperty(globalThis, key, old) : delete globalThis[key]);
  }
  const store = {cancel:new AbortController(), host:t.mock.fn()};
  const media = new RoomMedia(store, 7, new Element('main'));
  media.selectedRoom = 3;
  media.memberBadge = () => new Element('b');
  const track = Object.freeze({kind:'video', readyState:'live', enabled:true});
  const active = {channel:3, live:true, stream:new MediaStream([track, {kind:'audio'}])};
  media.screenShare = {active};
  return {media, active, track, intersect:ratio => notify([{intersectionRatio:ratio}])};
}

test('only a previously selected, working game track resumes after a listing gap', t => {
  const {media} = room(t);
  const view = {channel:3,key:'v',connected:true,autoSound:false,paintWho(){},
    volumeBox:{},figure:{classList:{toggle(){}}}};
  const video = {kind:'video',track:21,member_id:8,game_audio_track:121};
  const audio = {kind:'audio',track:121,member_id:8,generation:4,audio_kind:'game',codec:'opus'};
  const key = '3/121/4/8';
  const render = (...tracks) => media.updateGameAudio(view,video,{tracks});
  media.watching.set(view.key,view);
  media.paintSpeaker = () => {};
  media.stopGame = () => { media.game = null; };
  media.toggleGame = t.mock.fn();
  // Explicit mute, then a failed peer. Neither may restart on redraw.
  render(audio);
  media.gameSelection = {view,key};
  render();
  render(audio);
  assert.equal(media.toggleGame.mock.callCount(),0);
  media.game = {view,key};
  render();
  assert.equal(media.game,null);
  media.networkOffline = true;
  render(audio);
  media.networkOffline = false;
  render({...audio,member_id:9});
  render({...audio,audio_kind:'microphone'});
  assert.equal(media.toggleGame.mock.callCount(),0);
  render(audio);
  assert.equal(media.toggleGame.mock.callCount(),1);
  assert.equal(media.toggleGame.mock.calls[0].arguments[0],view);
});

test('raw encoder details leave the preview tooltip when developer details are turned off', t => {
  const {media, active} = room(t);
  active.diagnostics = 'Simulated encoder implementation';
  document.body = new Element('body');
  media.drawSender(active);
  const chip = media.senderTile.querySelector('.sender-chip');
  assert.ok(!chip.title);
  document.body.dataset.shareDetails = 'on';
  media.drawSender(active);
  assert.equal(chip.title, active.diagnostics);
  document.body.dataset.shareDetails = 'off';
  media.drawSender(active);
  assert.ok(!chip.title);
});

test('local audio edits do not wait on a video change or publish metadata', async () => {
  const sound = {kind:'audio', enabled:true, readyState:'live'};
  const active = {stream:{getAudioTracks:()=>[sound]}, motionUpdate:Promise.resolve(),
    peer:{get pc(){ throw Error('audio edits should not touch video'); }}};
  const share = Object.assign(Object.create(ScreenShare.prototype),{active});
  const edit = (opts, op = {}) => share.changeBrowser(active,opts,'audio',op,{});
  share.networkOffline = true;
  await assert.rejects(share.changeBrowser(active,{},'source',{},{}),/Reconnect/);
  const muting = edit({audioMode:'off'});
  assert.equal(sound.enabled,false);
  await muting;
  await edit({audioMode:'source'},{cancel:true});
  assert.equal(sound.enabled,false);
  sound.readyState = 'ended';
  const opts = {audioMode:'source'};
  await edit(opts);
  assert.equal(opts.audioMode,'off');
  assert.equal(sound.enabled,false);
});

test('local sender follows actual focus, visibility, fullscreen, source and stage without touching publication', t => {
  const {media, active, track, intersect} = room(t);
  media.drawSender(active);
  const tile = media.senderTile, video = tile.querySelector('video');
  const paused = tile.querySelector('.sender-preview-paused');
  assert.ok(!video.srcObject);
  intersect(1);
  assert.deepEqual(video.srcObject.tracks, [track]);
  const initial = video.srcObject;
  media.drawSender(active);
  assert.equal(video.srcObject, initial, 'a stats refresh must not restart preview');
  assert.ok(video.muted && video.disableRemotePlayback && paused.hidden);
  window.dispatchEvent(new Event('blur'));
  assert.ok(!paused.hidden && video.paused && video.srcObject === null);
  document.hidden = true;
  window.dispatchEvent(new Event('focus'));
  assert.equal(video.srcObject, null);
  document.hidden = false;
  document.dispatchEvent(new Event('visibilitychange'));
  assert.equal(video.srcObject.tracks[0], track);
  document.fullscreenElement = {contains:() => false};
  document.dispatchEvent(new Event('fullscreenchange'));
  assert.equal(video.srcObject, null);
  document.fullscreenElement = null;
  document.dispatchEvent(new Event('fullscreenchange'));
  assert.equal(video.srcObject.tracks[0], track);
  intersect(0);
  assert.equal(video.srcObject, null);
  const replacement = Object.freeze({kind:'video'});
  active.stream = new MediaStream([replacement]);
  intersect(1);
  assert.equal(video.srcObject.tracks[0], replacement);
  media.drawSender(null);
  intersect(1);
  assert.equal(video.srcObject, null);
  assert.equal(media.store.host.mock.callCount(), 0);
});

test('native sender removes its local frame while hidden and resumes without an observer or initial focus', t => {
  const {media, active} = room(t, false);
  delete active.stream;
  active.previewFrame = 'https://picker.noise.invalid/preview.html';
  media.drawSender(active);
  const frame = () => media.senderTile.querySelector('iframe');
  assert.equal(frame().src, active.previewFrame);
  window.dispatchEvent(new Event('blur'));
  assert.equal(frame(), null);
  window.dispatchEvent(new Event('focus'));
  assert.equal(frame().src, active.previewFrame);
  media.selectedRoom = null;
  media.syncSenderPreview();
  assert.equal(frame(), null);
  assert.equal(media.store.host.mock.callCount(), 0);
});

test('only the desktop bundle can provide a native preview frame', async t => {
  room(t, false);
  window.__noiseDesktop = {startNativeShare:async () => ({shareId:8})};
  const local = 'https://picker.noise.invalid/preview.html';
  for (const previewFrame of [local, 'https://room.example/preview.html', local + '?source=room']) {
    const share = Object.assign(Object.create(ScreenShare.prototype), {
      preferences:{nativeGpu:true}, nativeAvailable:true, caps:{previewFrame,codecs:['av1']},
      store:{host:async () => ({tracks:[]})}, getNativeCredentials:() => ({}), draw() {},
    });
    await share.start(3, {preset:'Auto', fps:60, bitrate:15});
    assert.equal(share.active.nativeId, 8);
    assert.equal(share.active.previewFrame, previewFrame === local ? local : undefined);
  }
});

test('own Watch and room stills never request a loopback, mixed rooms explicitly exclude self', async t => {
  const {media} = room(t);
  const own = {kind:'video', member_id:7, track:10, generation:1};
  const other = {...own, member_id:8, track:11};
  const channel = {channel:3, tracks:[own], preview:{stills:[own, other]}};
  media.rooms.set(3, channel);
  media.paintStills = () => {};
  assert.equal(await media.startWatching(3, own), false);
  assert.equal(await media.watch(3, own), false);
  assert.deepEqual(media.playableVideos(3), []);
  media.syncStills(channel, [own]);
  assert.equal(media.store.host.mock.callCount(), 0);
  media.syncStills(channel, [own, other]);
  media.stopStills();
  assert.deepEqual(media.store.host.mock.calls[0].arguments[1], {op:'stills',channel:3,exclude_self:true});
});

test('opt-in room stills release their separate video before upload', async t => {
  const {track} = room(t);
  const jpg = readFileSync(new URL('../tests/fixtures/stills/baseline.jpg', import.meta.url)).toString('base64');
  const video = Object.assign(new Element('video'), {
    videoWidth:1920, videoHeight:1080,
    play() { this.onloadeddata(); return Promise.resolve(); },
  });
  document.createElement = tag => tag === 'video' ? video : {
    getContext: () => ({drawImage() {}, fillRect() {}}),
    toDataURL: () => 'data:image/jpeg;base64,' + jpg,
  };
  const send = t.mock.fn(() => video.srcObject);
  const stop = publishStills(track, send);
  await new Promise(resolve => setImmediate(resolve));
  stop();
  assert.equal(send.mock.callCount(), 1);
  assert.equal(send.mock.calls[0].result, null);
  assert.ok(video.paused);
});

test('browser oscillating under 720p on a constrained link must not be forced back above it',async t=>{
  const {sample,updates}=richPublisher(t,{resolution:1440,fps:60,bitrate:18});
  for (const height of [1080,540,720,540,720,540,720]) {
    await sample(30,{height,bwe:2500000,mbps:2,limit:'bandwidth',loss:0.06});
  }
  assert.equal(updates.length,0);
});

test('loss blocks the 540p recovery attempt even with unavailable bandwidth stats',async t=>{
  const {sample,updates}=richPublisher(t,{resolution:1440,fps:60,bitrate:18});
  for(let i=0;i<8;i++) await sample(28,{height:540,includePair:false,loss:0.08});
  assert.equal(updates.length,0);
});

test('ineffective downscaling cannot undo itself while packet loss is still high',async t=>{
  const {sample,updates}=richPublisher(t,{resolution:1440,fps:60,bitrate:18});
  await sample(60,{height:1440});
  for(let i=0;i<4;i++) await sample(29,{height:1440});
  assert.equal(updates.length,1);
  for(let i=0;i<6;i++) await sample(29,{height:1080,loss:0.08});
  assert.equal(updates.length,1);
});

test('expensive software encode can slow the measured capture itself, step once and require a real gain',async t=>{
  const {sample,updates}=richPublisher(t,{software:true});
  await sample(60);
  for (const input of [40,47,43,36,41]) await sample(input,{input,encMs:16});
  assert.equal(updates.length,1);
  assert.equal(updates[0].encodings[0].scaleResolutionDownBy,1440/1080);
  for(let i=0;i<15;i++) await sample(59,{input:60,encMs:12,height:1080});
  assert.equal(updates.length,1,'hold the working tier while the next tier would saturate software encoding');
  for(let i=0;i<10;i++) await sample(59,{input:60,encMs:5,height:1080});
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,1);
});

test('a saturated software encoder near 51 fps can try one tier on a fast source',async t=>{
  const {sample,updates}=richPublisher(t,{software:true});
  await sample(60);
  for (const [input,sent,encMs] of [[58,48,19],[58,51,18],[59,51,18],[57,51,18]]) {
    await sample(sent,{input,encMs});
  }
  assert.equal(updates.length,1);
  assert.equal(updates[0].encodings[0].scaleResolutionDownBy,1440/1080);
  for(let i=0;i<10;i++) await sample(57,{input:59,encMs:15,height:1080});
  assert.equal(updates.length,1);
});

test('a 51 fps source or spare encoder time does not trigger a speculative size change',async t=>{
  const {sample,updates}=richPublisher(t,{software:true});
  await sample(60);
  for(let i=0;i<8;i++) await sample(52,{input:52,encMs:18});
  for(let i=0;i<8;i++) await sample(52,{input:59,encMs:15});
  for(let i=0;i<8;i++) await sample(55,{input:59,encMs:17});
  assert.equal(updates.length,0);
});

test('software encoding pressure leaves 24/30 fps sources alone and undoes an ineffective trial',async t=>{
  const {sample,updates}=richPublisher(t,{software:true});
  for(const input of [24,30,31,24,30,30,29,30]) await sample(input,{input,encMs:17});
  assert.equal(updates.length,0);
  for(let i=0;i<4;i++) await sample(41,{input:41,encMs:16});
  assert.equal(updates.length,1);
  for(let i=0;i<6;i++) await sample(41,{input:41,encMs:11,height:1080});
  assert.equal(updates.length,2);
  assert.equal(updates.at(-1).encodings[0].scaleResolutionDownBy,1);
  for(let i=0;i<25;i++) await sample(41,{input:41,encMs:16});
  assert.equal(updates.length,2);
});
