import test from 'node:test';
import assert from 'node:assert/strict';
import { ScreenShare, videoCodecOrder, chooseVideoCodec, preferMotionBaseline } from '../src/browser/screen-share.mjs';
import { RoomMedia, preferredCodecs } from '../src/browser/room-media.mjs';

const all = ['av1','h265','h264','vp9','vp8'];
const hd = {height:1080, fps:60, bitrate:12_000_000};
const room = (...people) => ({
  codec:'h264',
  decoders: people.map((p,i)=>({member_id:i+1,state:p.h264 ?? 'unknown'})),
  decoder_states: Object.fromEntries(all.map(codec => [codec, people.map(p=>p[codec] ?? 'unknown')])),
});
const modern = {av1:'hardware', h265:'hardware', h264:'hardware', vp9:'software', vp8:'software'};
function replace(t, object, name, value) {
  const descriptor = Object.getOwnPropertyDescriptor(object,name);
  Object.defineProperty(object,name,{value,configurable:true});
  t.after(() => {
    if (descriptor) Object.defineProperty(object,name,descriptor);
    else delete object[name];
  });
}
function sender(t, hardware, available=all) {
  const calls = [];
  replace(t, globalThis, 'RTCRtpSender', { getCapabilities:()=>({
    codecs: available.map(c=>({mimeType:'video/'+c.toUpperCase()})),
  }) });
  replace(t,globalThis,'navigator',{mediaCapabilities:{
    encodingInfo:async ({video})=>{
      calls.push(video);
      const codec=video.contentType.split(';')[0].slice(6).toLowerCase();
      return { supported:true, smooth:true, powerEfficient:hardware.includes(codec) };
    },
  }});
  return calls;
}

test('4K watch checks the actual decoder and cadence and recovers from hung driver queries', async t => {
  const media = Object.create(RoomMedia.prototype);
  const format = {width:3840,height:2160,fps:30};
  const calls = [];
  replace(t,globalThis,'RTCRtpReceiver',{getCapabilities:()=>({
    codecs:['av1','h264','h265'].map(codec=>({mimeType:'video/'+codec}))})});
  replace(t,globalThis,'navigator',{mediaCapabilities:{decodingInfo:async({video})=>{
    calls.push(video);
    return {supported:true,powerEfficient:false,smooth:false};
  }}});
  for (const codec of ['av1','h264','h265']) {
    assert.equal(await media.decodeState({codec,format:hd}),null);
    assert.equal(await media.decodeState({codec,format}),'heavy');
    assert.deepEqual(calls.at(-1),{contentType:'video/'+codec.toUpperCase(),
      width:3840,height:2160,framerate:30,bitrate:15_000_000});
  }
  assert.equal(calls.length,3);
  navigator.mediaCapabilities.decodingInfo = async()=>({supported:false});
  assert.equal(await media.decodeState({codec:'h265',format}),'heavy');
  assert.equal(await media.decodeState({codec:'av1',format}),'unsupported');
  assert.equal(await media.decodeState({codec:'vp9',format}),'unsupported');
  navigator.mediaCapabilities.decodingInfo = async()=>({supported:true,smooth:true,powerEfficient:false});
  assert.equal(await media.decodeState({codec:'h264',format}),null);
  t.mock.timers.enable({apis:['setTimeout']});
  navigator.mediaCapabilities.decodingInfo = ()=>new Promise(()=>{});
  const pending = media.decodeState({codec:'h265',format});
  t.mock.timers.tick(1000);
  assert.equal(await pending,null);
});

test('only constrained Windows motion shares with a smooth Baseline profile prefer it', async t => {
  const calls = sender(t, []);
  navigator.userAgentData = { platform: 'Windows' };
  const opts = { maintainFps:true, fps:60, resolution:1080, bitrate:5 };
  const capture = { width:1920, height:1080 };
  const choose = (change={}, size=capture) => preferMotionBaseline({...opts, ...change}, size);
  assert.equal(await choose(), false); // No advertised profile.
  const profile = { mimeType:'video/H264', sdpFmtpLine:'packetization-mode=1;profile-level-id=42e01f' };
  RTCRtpSender.getCapabilities = () => ({ codecs:[profile] });
  for (const change of [{maintainFps:false}, {resolution:1440}, {fps:24}, {fps:120}, {bitrate:2}, {bitrate:10}])
    assert.equal(await choose(change), false);
  for (const size of [{}, {height:720,width:1280}, {height:1440,width:2560}, {height:1080,width:2560}])
    assert.equal(await choose({}, size), false);
  navigator.userAgentData.platform = 'Android';
  assert.equal(await choose(), false);
  assert.equal(calls.length, 0);
  navigator.userAgentData.platform = 'Windows';
  assert.equal(await choose(), true);
  assert.deepEqual(calls, [{ contentType:'video/H264; profile-level-id=42e01f', ...capture,
    framerate:60, bitrate:5_000_000 }]);
  assert.equal(await choose({fps:30}), true);
  assert.equal(calls.at(-1).framerate,30);
  navigator.mediaCapabilities.encodingInfo = async () => ({supported:true,smooth:false});
  assert.equal(await choose(), false);
  navigator.mediaCapabilities.encodingInfo = () => { throw Error('unavailable'); };
  assert.equal(await choose(), false);
  t.mock.timers.enable({apis:['setTimeout']});
  navigator.mediaCapabilities.encodingInfo = () => new Promise(()=>{});
  const pending = choose();
  t.mock.timers.tick(300);
  assert.equal(await pending, false);
});

function decoderFixture(t) {
  const member = {member_id:1, occupancy:7};
  const call = {connected:true, channel:12};
  const stats = {probes:0, posts:[], client:'one'};
  t.mock.timers.enable({apis:['setTimeout']});
  const tick = async ms => {
    t.mock.timers.tick(ms);
    await new Promise(resolve=>setImmediate(resolve));
  };
  replace(t, globalThis, 'RTCRtpReceiver', {getCapabilities:()=>({
    codecs:all.map(codec=>({mimeType:'video/'+codec})),
  })});
  const media = Object.assign(Object.create(RoomMedia.prototype), {
    call, memberId:1, clientId:()=>stats.client,
    rooms:new Map([[12,{streaming:true,preview:{members:[member]}}]]),
    decoderInfo:async codec=>{
      stats.probes++;
      if (codec==='h265') return stats.hevc;
      return {supported:codec!=='av1', powerEfficient:false};
    },
    store:{host:async (api,payload)=>{
      stats.posts.push({api,...payload});
      if (stats.fail) throw Error('forbidden');
    }},
  });
  return {media,member,stats,tick,refresh:()=>media.reportDecoders(call)};
}

test('a complete Windows playback bridge adds hardware HEVC even when browser playback is unavailable',async t=>{
  const {media,stats,refresh,member}=decoderFixture(t);
  const desktop = {platform:'windows',nativeWatchCodecs:async()=>['h265','vp9'],
    startNativeWatch(){},stopNativeWatch(){},placeNativeWatch(){}};
  replace(t,globalThis,'window',{__noiseDesktop:desktop});
  media.getNativeCredentials=()=>({});
  stats.hevc={supported:false};
  await refresh();
  assert.deepEqual(Object.fromEntries(stats.posts[0].reports.map(r=>[r.codec,r.state])),
    {av1:'unsupported',h264:'software',vp9:'hardware',vp8:'software',h265:'hardware'});
  delete desktop.placeNativeWatch;
  member.occupancy++;
  await refresh();
  assert.equal(stats.posts[1].reports.find(r=>r.codec==='h265').state,'unsupported');
});

function macReceiver(t) {
  const {media,stats,refresh,member} = decoderFixture(t);
  delete media.decoderInfo;
  const bridge = {request(){}, av1HardwareDecode:true, hevcHardwareDecode:true};
  replace(t,globalThis,'window',{noiseMac:bridge});
  const profile = n => ({mimeType:'video/AV1',sdpFmtpLine:'level-idx=13;profile='+n});
  const caps = {codecs:[profile(1),profile(0),{mimeType:'video/H265'},{mimeType:'video/rtx'}]};
  RTCRtpReceiver.getCapabilities = () => caps;
  replace(t,globalThis,'RTCRtpSender',RTCRtpReceiver);
  replace(t,globalThis,'navigator',{mediaCapabilities:{
    decodingInfo:async()=>({supported:true,powerEfficient:false,smooth:false}),
  }});
  const rtc = {opened:0, closed:0};
  replace(t,globalThis,'RTCPeerConnection',class {
    constructor() { rtc.opened++; }
    addTransceiver(kind,{direction}) {
      if (kind === 'video' && direction === 'recvonly')
        return {setCodecPreferences:allowed=>{
          if (rtc.reject) throw new DOMException('Denied','NotSupportedError');
          this.codec = allowed[0].mimeType.slice(6);
        }};
    }
    async createOffer() {
      if (rtc.hang) return new Promise(()=>{});
      return {sdp:'m=video 9 UDP/TLS/RTP/SAVPF 96\r\na='+(rtc.direction ?? 'recvonly')+
        '\r\na=rtpmap:96 '+(rtc.codec ?? this.codec)+'/90000\r\n'};
    }
    close() { rtc.closed++; }
  });
  const reports = async () => {
    member.occupancy++;
    await refresh();
    clearTimeout(media.call.decoderReporting.timer);
    return Object.fromEntries(stats.posts.at(-1).reports.map(r=>[r.codec,r.state]));
  };
  const watch = () => media.decodeState({codec:'av1',format:{width:3840,height:2160,fps:60}});
  return {rtc,caps,bridge,reports,watch};
}

test('Mac room reports combine VideoToolbox and WebRTC without granting an encoder',async t=>{
  const {rtc,caps,bridge,reports,watch} = macReceiver(t);
  assert.deepEqual(preferredCodecs('video','av1'),[caps.codecs[1],caps.codecs[3]]);
  assert.deepEqual(preferredCodecs('video','av1',true),[caps.codecs[0],caps.codecs[1],caps.codecs[3]]);
  const states = await reports();
  assert.equal(states.av1,'hardware');
  assert.equal(states.h265,'hardware');
  assert.equal(await watch(),null);
  const first = async state => (await videoCodecOrder('auto',{height:2160},
    room({...state,h264:'hardware'}),['av1','h264']))[0];
  assert.equal(await first(states),'av1');
  bridge.av1HardwareDecode = false;
  assert.equal(await watch(),'heavy');
  navigator.mediaCapabilities.decodingInfo = async()=>({supported:true,powerEfficient:true,smooth:true});
  delete bridge.hevcHardwareDecode;
  const software = await reports();
  assert.equal(software.av1,'software');
  assert.equal(software.h265,'software');
  assert.equal(await first(software),'h264');
  assert.equal(rtc.opened,rtc.closed);
});

test('Mac AV1 requires Main, accepted preferences and an actual AV1 offer',async t=>{
  const {rtc,caps,reports,watch} = macReceiver(t);
  caps.codecs.splice(1,1);
  assert.equal((await reports()).av1,'unsupported');
  assert.equal(await watch(),'unsupported');
  caps.codecs.push({mimeType:'video/AV1'});
  assert.equal((await reports()).av1,'hardware');
  rtc.reject = true;
  assert.equal((await reports()).av1,'unsupported');
  rtc.reject = false;
  rtc.codec = 'H264';
  assert.equal(await watch(),'unsupported');
  delete rtc.codec;
  navigator.mediaCapabilities.decodingInfo = async()=>({supported:false});
  assert.equal(await watch(),'unsupported');
  delete navigator.mediaCapabilities;
  assert.equal((await reports()).av1,'unknown');
  navigator.mediaCapabilities = {decodingInfo:async()=>({supported:true})};
  rtc.hang = true;
  const pending = watch();
  assert.equal(rtc.opened,rtc.closed+1);
  t.mock.timers.tick(1000);
  assert.equal(await pending,null);
  assert.equal(rtc.opened,rtc.closed);
});

test('M4 WebKit empty file result cannot veto a working WebRTC AV1 offer',async t=>{
  const {rtc,bridge,reports,watch} = macReceiver(t);
  navigator.mediaCapabilities.decodingInfo = async()=>({
    supported:false,smooth:false,powerEfficient:false,configuration:{type:'file'},
  });
  assert.equal((await reports()).av1,'hardware');
  assert.equal(await watch(),null);
  bridge.av1HardwareDecode = false;
  assert.equal((await reports()).av1,'unknown');
  bridge.av1HardwareDecode = true;
  rtc.direction = 'inactive';
  assert.equal((await reports()).av1,'unsupported');
  rtc.direction = 'recvonly';
  rtc.codec = 'H264';
  assert.equal(await watch(),'unsupported');
  delete rtc.codec;
  navigator.mediaCapabilities.decodingInfo = async()=>({supported:false,configuration:{type:'webrtc'}});
  assert.equal((await reports()).av1,'unsupported');
  assert.equal(await watch(),'unsupported');
});

test('a transient HEVC unknown can recover without posting identical reports on refresh',async t=>{
  const {stats,refresh,tick}=decoderFixture(t);
  await Promise.all(Array.from({length:50},refresh));
  assert.equal(stats.probes,5);
  assert.equal(stats.posts[0].reports.find(r=>r.codec==='h265').state,'unknown');
  await tick(999);
  assert.equal(stats.probes,5);
  await tick(1);
  assert.equal(stats.probes,10);
  assert.equal(stats.posts.length,1);
  stats.hevc={supported:true,powerEfficient:true};
  await tick(5000);
  assert.equal(stats.posts.length,2);
  assert.deepEqual(Object.fromEntries(stats.posts[1].reports.map(r=>[r.codec,r.state])),
    {av1:'unsupported',h264:'software',vp9:'software',vp8:'software',h265:'hardware'});
  await tick(90000);
  await refresh();
  assert.equal(stats.probes,15);
});

test('decoder post failures back off per client and occupancy',async t=>{
  const {member,stats,refresh,tick}=decoderFixture(t);
  stats.fail=true;
  for (let i=0;i<100;i++) { await refresh(); await tick(1000); }
  assert.equal(stats.posts.length,4);
  assert.equal(stats.probes,20);
  stats.fail=false;
  stats.client='two';
  await refresh();
  assert.equal(stats.posts[4].client_id,'two');
  member.occupancy++;
  await refresh();
  assert.equal(stats.posts[5].occupancy,8);
});

test('decoder probes finishing after lease turnover or disconnect cannot write',async t=>{
  const {member,media,stats,refresh,tick}=decoderFixture(t);
  const first=refresh();
  member.occupancy++;
  await Promise.all([first,refresh()]);
  assert.deepEqual(stats.posts.map(p=>p.occupancy),[8]);
  member.occupancy++;
  const stale=refresh();
  media.networkOffline=true;
  await stale;
  const probes=stats.probes;
  await tick(5000);
  assert.equal(stats.probes,probes);
  media.networkOffline=false;
  await refresh();
  assert.equal(stats.posts.length,2);
  media.call=null;
  await tick(60000);
  assert.equal(stats.probes,probes+5);
  assert.equal(stats.posts.length,2);
});

test('AV1-capable GPU and a compatible room prefer AV1, then HEVC, then AVC', async t=>{
  sender(t, ['av1','h264','h265']);
  const order = await videoCodecOrder('auto',hd,room(modern,modern));
  assert.deepEqual(order.slice(0,3),['av1','h265','h264']);
  assert.equal(await chooseVideoCodec('auto',hd,room()),'h264');
  assert.equal(await chooseVideoCodec('av1',hd,room()),'av1');
  for (const snapshot of [null, {}, {...room(),decoder_truncated:true}, {...room(modern),decoder_truncated:true}]) {
    assert.equal(await chooseVideoCodec('auto',hd,snapshot),'h264');
    assert.equal((await videoCodecOrder('auto',hd,snapshot,['av1','h265','h264']))[0],'h264');
    assert.equal((await videoCodecOrder('av1',hd,snapshot,['av1','h264']))[0],'av1');
  }
  assert.equal(await chooseVideoCodec('auto',hd,room(modern,{})),'h264');
  assert.equal(await chooseVideoCodec('auto',hd,room({...modern,av1:'unsupported'})),'h265');
});

test('3080-like capabilities use HEVC only with positive room reports',async t=>{
  sender(t,['h265','h264']);
  assert.equal(await chooseVideoCodec('auto',hd,room(modern)),'h265');
  for(const p of [null,room(),room({}),room(modern,{h265:'unsupported'}),{...room(modern),decoder_truncated:true},
    {codec:'h264',decoders:[{member_id:7,state:'hardware'}]}]){
    const order=await videoCodecOrder('auto',hd,p);
    assert.equal(order[0],'h264');
    assert.ok(!order.includes('h265'));
  }
  assert.equal(await chooseVideoCodec('auto',{...hd,height:2160},room({...modern,h265:'software'})),'h264');
  assert.deepEqual(await videoCodecOrder('h265',hd,room({h265:'unsupported'})), ['h265']);
});

test('incompatible viewers, missing or rejected capability probes and software-only sending', async t=>{
  sender(t,[]);
  assert.equal(await chooseVideoCodec('auto',hd,room(modern)),'h264');
  navigator.mediaCapabilities.encodingInfo=async () => { throw Error('unavailable'); };
  assert.equal(await chooseVideoCodec('auto',hd,room(modern)),'h264');
  delete navigator.mediaCapabilities;
  const order=await videoCodecOrder('auto',hd,room({...modern,h264:'unsupported',av1:'unsupported'}));
  assert.deepEqual(order,['vp9','vp8']);
  assert.equal(await chooseVideoCodec('auto',{height:720, fps:30, bitrate:2e6, maintainFps:true},room(modern)),'vp8');
});

test('rejects unsmooth HEVC and does not invent codecs missing from WebRTC', async t=>{
  sender(t,['h265'],['h265','vp8']);
  navigator.mediaCapabilities.encodingInfo=async ()=>({supported:true,smooth:false,powerEfficient:true});
  assert.deepEqual(await videoCodecOrder('auto',hd,room(modern)),['vp8']);
  RTCRtpSender.getCapabilities=()=>({codecs:[]});
  assert.deepEqual(await videoCodecOrder('auto',hd),[]);
});

test('the preview uses the current source size and falls back when the estimate fails', async t=>{
  const probes=sender(t,['h265','h264']);
  const requests=[];
  const share=Object.assign(Object.create(ScreenShare.prototype), {
    room:()=>({streaming:true}),
    store:{host:async (area,payload)=>{requests.push([area,payload]);return room(modern);}},
    active:{stream:{getVideoTracks:()=>[{getSettings:()=>({width:1600,height:900})}]}},
  });
  const opts={resolution:1440,fps:60,bitrate:18,codec:'auto'};
  assert.equal((await share.previewShare(7,opts)).order[0],'h265');
  assert.equal(requests.length,1);
  assert.equal(requests[0][1].channel,7);
  assert.ok(probes.every(c=>c.width===1600 && c.height===900 && c.bitrate===18000000));
  share.store.host=async ()=>{throw Error('preview unavailable');};
  assert.equal((await share.previewShare(7,opts)).order[0],'h264');
});

test('native NVENC preference is independent of browser encoders and respects HDR and manual settings', async t=>{
  const probes = sender(t, [], ['vp8']);
  let preview = room(modern);
  const share = Object.assign(Object.create(ScreenShare.prototype), {
    caps:{codecs:['h265','h264']}, room:()=>({streaming:true}), store:{host:async ()=>preview},
  });
  const pick = async (extra={}) => (await share.previewShare(7, {
    resolution:1440, fps:60, bitrate:15, codec:'auto', ...extra,
  }, true)).order[0];
  assert.equal(await pick(),'h265');
  assert.equal(await pick({codec:'h264'}),'h264');
  preview = room(modern,{});
  assert.equal(await pick(),'h264');
  preview = room({...modern,h265:'software'});
  assert.equal(await pick(),'h264');
  assert.equal(await pick({resolution:1080}),'h265');
  preview = room();
  assert.equal(await pick(),'h264');
  share.caps.codecs.unshift('av1');
  assert.equal(await pick(),'h264');
  assert.equal(await pick({hdr:true}),'av1');
  assert.equal(await pick({codec:'av1'}),'av1');
  preview = room(modern);
  assert.equal(await pick(),'av1');
  preview = room({...modern,av1:'unsupported'});
  assert.equal(await pick(),'h265');
  assert.equal(await pick({hdr:true}),'av1');
  assert.equal(probes.length,0);
});

test('W57: browser picker, options, presence and offer waits all recheck the active call before publishing', async t => {
  for (const at of ['picker','options','presence','offer','host']) {
    let blocked = false, picked = 0, sent = 0, stopped = 0;
    const wait = async point => { await Promise.resolve(); if (at === point) blocked = true; };
    const video = {kind:'video',label:'Example window',getSettings:()=>({height:720,...(at === 'options' ? {displaySurface:'monitor'} : {})}),applyConstraints:async()=>{},stop(){ stopped++; }};
    const audio = {kind:'audio',readyState:'live',addEventListener(){},stop(){ stopped++; }};
    const stream = {getVideoTracks:()=>[video],getAudioTracks:()=>[audio],getTracks:()=>[video,audio]};
    replace(t, globalThis, 'navigator', { mediaDevices: {
      getSupportedConstraints:()=>({}),
      getDisplayMedia:async()=>{ await wait('picker'); return stream; },
    }});
    replace(t, globalThis, 'RTCRtpSender', {getCapabilities:kind=>({codecs:[{mimeType:kind === 'video' ? 'video/VP8' : 'audio/opus'}]})});
    replace(t, globalThis, 'RTCPeerConnection', class {
      iceGatheringState = 'complete';
      addTransceiver(){ return {mid:'0',setCodecPreferences(){}}; }
      async createOffer(){ await wait('offer'); return {sdp:'test'}; }
      async setLocalDescription(description){ this.localDescription = description; }
      close(){}
    });
    const share = Object.assign(Object.create(ScreenShare.prototype), {
      preferences:{codec:'vp8',resolution:720,fps:30}, draw(){}, blocked:()=>blocked,
      configure:async()=>{ picked++; await wait('options'); return {codec:'vp8',resolution:720,fps:30,bitrate:3,audioMode:'source'}; },
      store:{host:async area=>{
        if (area === 'presence') { await wait('presence'); return {tracks:[]}; }
        sent++;
        throw Error('conflict:voice_share_channel');
      }},
    });
    const pending = share.start(7), settled = share.active.settled.promise;
    await pending;
    assert.equal(await settled,false,at);
    // W239: only a wider-sound monitor capture opens the options sheet.
    assert.deepEqual([share.active,picked,stopped,sent],[null,at === 'options' ? 1 : 0,2,at === 'host' ? 1 : 0],at);
    assert.match(share.error.text,/Share in your call’s channel/,at);
  }
});

test('W57: a changed call or host conflict prevents native sharing and any encoder or browser fallback', async t => {
  for (const at of ['presence','preview','startup','event']) {
    let blocked = false, starts = 0;
    replace(t, globalThis, 'window',{__noiseDesktop:{
      async startNativeShare(){
        starts++;
        if (at === 'startup') throw Error('conflict:voice_share_channel');
        return {shareId:8};
      },
    }});
    const share = Object.assign(Object.create(ScreenShare.prototype), {
      caps:{codecs:['av1','h264']}, nativeAvailable:true, preferences:{nativeGpu:true}, draw(){},
      getNativeCredentials:()=>({}), blocked:()=>blocked,
      store:{host:async()=>{ blocked = at === 'presence'; return {tracks:[]}; }},
      previewShare:async()=>{ blocked = at === 'preview'; return {order:['av1','h264']}; },
    });
    const pending = share.start(7,{codec:'auto',resolution:720,fps:30,bitrate:3}), settled = share.active.settled.promise;
    await pending;
    if (at === 'event') share.nativeStatus({state:'error',startId:share.active.startId,shareId:8,
      message:'Host refused: conflict:voice_share_channel',retryWithBrowser:true});
    assert.equal(await settled,false,at);
    assert.equal(starts,['presence','preview'].includes(at) ? 0 : 1,at);
    assert.deepEqual([share.active,share.retryH264,share.browserRetry],[null,null,null],at);
    assert.match(share.error.text,/Share in your call’s channel/,at);
  }
});

test('W57: a blocked rejoin preserves its card and previous mute until a new explicit action', async () => {
  let blocked = true, joined = false, announcement;
  const ic = {channel:7,name:'Lounge',wasMuted:true};
  const media = Object.assign(Object.create(RoomMedia.prototype), {
    interruptedCall:ic, premuted:true, rooms:new Map([[7,{name:'Lounge'}]]),
    joinBlocked:(_, {accessOnly} = {}) => !accessOnly && blocked ? 'Stop sharing first.' : null,
    announce:message=>{ announcement = message; }, drawIssue(){}, drawRejoinBar(){}, hostReachability:()=>true,
    confirmJoin:async()=>{ joined = true; return true; },
  });
  media.handleOnlineValidated([7]);
  assert.equal(ic.validated,true);
  assert.equal(await media.rejoinInterrupted('mic'),false);
  assert.equal(announcement,'Stop sharing first.');
  assert.equal(media.interruptedCall,ic);
  assert.equal(media.premuted,true);
  blocked = false;
  assert.equal(joined,false);
  assert.equal(await media.rejoinInterrupted('mic'),true);
  assert.equal(joined,true);
  assert.equal(media.interruptedCall,null);
});

test('native start rechecks compatibility and pins the resolved codec in the bridge request and updates', async t=>{
  const sent = [];
  replace(t, globalThis, 'window',{__noiseDesktop:{
    startNativeShare:async opts=>{sent.push(opts);return {shareId:8};},
  }});
  let preview = room(modern);
  const share = Object.assign(Object.create(ScreenShare.prototype), {
    caps:{codecs:['av1','h265','h264']}, nativeAvailable:true,
    preferences:{nativeGpu:true}, room:()=>({streaming:true}), draw(){},
    getNativeCredentials:()=>({}), store:{host:async area=>area==='presence'?{tracks:[]}:preview},
  });
  const options = {resolution:1440,fps:60,bitrate:15,codec:'auto',preset:'Auto'};
  assert.equal((await share.previewShare(7,options,true)).order[0],'av1');
  preview = room({...modern,av1:'unsupported'});
  await share.start(7,options);
  assert.equal(sent.length,1);
  assert.equal(sent[0].codec,'h265');
  assert.equal(sent[0].mode,'auto');
  assert.equal(share.active.codec,'h265');
  assert.equal(share.nativeOptions(share.active.options).codec,'h265');
  assert.equal(options.codec,'auto');
});

for (const [codec,label] of [['h265','HEVC'],['av1','AV1']]) {
for (const saved of ['auto',codec === 'h265' ? 'av1' : 'h265']) {
test('a failed Auto '+label+' start offers native H.264 with saved '+saved, async t=>{
  const requests = [];
  replace(t, globalThis, 'window',{__noiseDesktop:{
    startNativeShare:async opts=>{
      requests.push(opts);
      if (opts.codec === codec) throw Error(label+' open failed');
      return {shareId:8};
    },
    stopNativeShare:async()=>{},
  }});
  const share = Object.assign(Object.create(ScreenShare.prototype), {
    caps:{codecs:[codec,'h264']}, nativeAvailable:true,
    preferences:{nativeGpu:true,codec:saved}, room:()=>({streaming:true}), draw(){},
    getNativeCredentials:()=>({}), store:{cancel:new AbortController(),
      host:async area=>area==='presence'?{tracks:[]}:room(modern)},
  });
  const options = {resolution:1440,fps:60,bitrate:15,codec:'auto',preset:'Auto',sourceHandle:'first'};
  await share.start(7,options);
  assert.equal(share.active,null);
  assert.equal(requests.length,1);
  assert.equal(share.nativeSuggestion(7).codec,'h264');
  assert.ok(share.nativeSuggestion(7).notice.startsWith(label+' couldn’t start'));
  assert.notEqual(share.nativeSuggestion(8)?.reason,'native_retry');
  share.preferences.codec=codec;
  assert.equal(share.nativeSuggestion(7),null);
  share.preferences.codec=saved;
  assert.equal(share.browserRetry,null);
  await share.start(7,{...options,codec:share.nativeSuggestion(7).codec,sourceHandle:'second'});
  assert.deepEqual(requests.map(r=>[r.codec,r.sourceHandle]),[[codec,'first'],['h264','second']]);
  assert.notEqual(share.nativeSuggestion(7)?.reason,'native_retry');
  assert.equal(share.preferences.codec,saved);
  share.nativeStatus({state:'ready',shareId:8,startId:share.active.startId,audioMode:'app'});
  assert.equal(share.active.nativeReady,true);
  assert.match(share.active.status,/H264/);
});
}
}

test('only an unexpected live helper exit offers a new picker on the next gesture', async t=>{
  let captures = 0;
  replace(t,globalThis,'window',{__noiseDesktop:{startNativeShare:async()=>({shareId:8})}});
  replace(t,globalThis,'navigator',{mediaDevices:{getDisplayMedia:async()=>{captures++;}}});
  for (const [state, retryWithBrowser, offline, want] of [
    ['ended', true, false, null], ['cancelled', true, false, null],
    ['error', false, false, null], ['error', true, true, null], ['error', true, false, 7],
  ]) {
    const share = Object.assign(Object.create(ScreenShare.prototype), {
      active:{channel:7,startId:'live',nativeId:8,nativeReady:true,nativePending:true,retryPreference:'auto'},
      browserRetry:null, networkOffline:offline, draw(){}, preferences:{nativeGpu:true},
    });
    share.nativeStatus({state,startId:'live',shareId:9,retryWithBrowser});
    assert.ok(share.active, 'wrong helper ignored');
    share.nativeStatus({state,startId:'live',shareId:8,retryWithBrowser});
    assert.equal(share.active,null);
    assert.equal(share.browserRetry,want);
    assert.equal(captures,0);
    if (want) {
      assert.match(share.error.text,/system picker/);
      let request;
      share.start=async (...args)=>{request=args;};
      await share.begin(7,null);
      assert.equal(request[0],7);
      assert.equal(request[1],undefined);
      assert.equal(request[4],'native_retry');
    }
  }
});

test('another server owning capture does not offer a codec or browser retry', async t=>{
  replace(t,globalThis,'window',{__noiseDesktop:{startNativeShare:async()=>{throw Error('Inactive server');}}});
  const share=Object.assign(Object.create(ScreenShare.prototype),{
    caps:{codecs:['h265','h264']},nativeAvailable:true,preferences:{nativeGpu:true,codec:'auto'},
    room:()=>({streaming:true}),draw(){},getNativeCredentials:()=>({}),
    store:{cancel:new AbortController(),host:async area=>area==='presence'?{tracks:[]}:room(modern)},
  });
  await share.start(7,{resolution:1440,fps:60,bitrate:15,codec:'auto',preset:'Auto'});
  assert.equal(share.active,null);
  assert.equal(share.browserRetry,null);
  assert.equal(share.retryH264,null);
  assert.match(share.error.text,/Another server/);
});

test('HEVC alone still requires decoder confirmation in Auto, with no silent browser handoff',async t=>{
  let opened=0;
  replace(t,globalThis,'window',{__noiseDesktop:{startNativeShare:async()=>{opened++;return {shareId:8};}}});
  const share=Object.assign(Object.create(ScreenShare.prototype),{
    caps:{codecs:['h265']},nativeAvailable:true,preferences:{nativeGpu:true},room:()=>({streaming:true}),
    store:{host:async area=>area==='presence'?{tracks:[]}:room({})},draw(){},
    getNativeCredentials:()=>({}),
  });
  const options={resolution:1440,bitrate:15,fps:60,codec:'auto'};
  await share.start(7,options);
  assert.equal(opened,0);
  assert.equal(share.browserRetry,7);
  assert.match(share.error.text,/No compatible automatic native codec/);
  await share.start(8,{...options,codec:'h265'});
  assert.equal(opened,1);
});

test('late native checks and expired activation preserve the actual capture reason',async t=>{
  replace(t,globalThis,'navigator',{userActivation:{isActive:false}});
  const share=Object.assign(Object.create(ScreenShare.prototype),{
    preferences:{nativeGpu:true},draw(){},nativeNotice:'Probe failed',nativeCheck:'probe_failed',
    active:{channel:7,browserReason:'pending',captureNotice:'Waiting'},
  });
  share.nativeCheckFinished();
  assert.equal(share.active.browserReason,'probe_failed');
  assert.equal(share.active.captureNotice,'Probe failed');
  await share.startBrowser(share.active);
  assert.equal(share.active,null);
  let args;
  share.start=async (...values)=>{args=values;};
  await share.begin(7,{});
  assert.equal(args[4],'probe_failed');
  assert.equal(args[3],'Probe failed');
  share.nativeNotice='';
  share.nativeCheck=null;
  share.active={channel:8,browserReason:'pending'};
  share.nativeCheckFinished();
  assert.match(share.active.captureNotice,/available on your next share/);
});
