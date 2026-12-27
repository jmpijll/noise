// Lightweight pure-Node regression tests for RC9 browser reliability fixes
// (audit sections 1, 4, and 5). Runs without Chrome, Cargo, GPU, or network.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

import { Peer, RoomMedia, SpeakingHold, parseNegotiatedVideoMaxKbps, preferredCodecs } from '../src/browser/room-media.mjs';
import {
  ScreenShare,
  reset4k60State,
  step4k60Gate,
  begin4k60Transition,
  commit4k60Gate,
  fail4k60Gate,
} from '../src/browser/screen-share.mjs';
import { sendMetrics, senderConstraintText } from '../src/browser/streaming.mjs';

function makeElement(tag = 'div') {
  const classes = new Set();
  const attrs = new Map();
  const el = {
    tagName: tag.toUpperCase(),
    textContent: '',
    hidden: false,
    title: '',
    tabIndex: 0,
    dataset: {},
    children: [],
    childNodes: [],
    className: '',
    classList: {
      add: (...names) => names.forEach((n) => classes.add(n)),
      remove: (...names) => names.forEach((n) => classes.delete(n)),
      toggle: (name, force) => {
        const next = force === undefined ? !classes.has(name) : Boolean(force);
        if (next) classes.add(name);
        else classes.delete(name);
        return next;
      },
      contains: (name) => classes.has(name),
    },
    getAttribute: (k) => (attrs.has(k) ? attrs.get(k) : null),
    setAttribute: (k, v) => attrs.set(k, String(v)),
    removeAttribute: (k) => attrs.delete(k),
    append: (...nodes) => {
      for (const n of nodes) {
        el.children.push(n);
        el.childNodes.push(n);
      }
    },
    replaceChildren: (...nodes) => {
      el.children = [...nodes];
      el.childNodes = [...nodes];
    },
    querySelector: (sel) => {
      const cls = sel.startsWith('.') ? sel.slice(1) : null;
      const walk = (node) => {
        for (const child of node.children || []) {
          if (cls && (child.className?.split(/\s+/).includes(cls) || child.classList?.contains(cls))) return child;
          if (!cls && child.tagName?.toLowerCase() === sel.toLowerCase()) return child;
          const nested = walk(child);
          if (nested) return nested;
        }
        return null;
      };
      return walk(el);
    },
    querySelectorAll: () => [],
    contains: () => false,
    addEventListener: () => {},
    removeEventListener: () => {},
    remove: () => {},
  };
  return el;
}

test('motion protection reacts only to sustained encoder starvation, then restores detail', async () => {
  const { motionScale } = await import('../src/browser/screen-share.mjs');
  const sample = { sourceFps: 30, encodedFps: 2, sourceHeight: 720, keepMotion: true };
  assert.equal(motionScale({ ...sample, keepMotion: false }, 1, 0), 1);
  assert.equal(motionScale({ ...sample, sourceFps: 3 }, 1, 0), 1);
  assert.equal(motionScale({ ...sample, encodedFps: 15 }, 1, 0), 1);
  assert.equal(motionScale({ ...sample, sourceFps: NaN }, 1, 0), 1);
  assert.equal(motionScale(sample, 1, 0), 1);
  assert.equal(motionScale(sample, 1, 0, 2), 2);
  assert.equal(motionScale(sample, 2, 0, 1), 2);
  assert.equal(motionScale(sample, 2, 0, 2), 4);
  assert.equal(motionScale({ ...sample, sourceHeight: 360 }, 1, 0, 2), 2);
  assert.equal(motionScale({ ...sample, encodedFps: 29 }, 4, 1), 4);
  assert.equal(motionScale({ ...sample, encodedFps: 29 }, 4, 3), 2);
  assert.equal(motionScale({ ...sample, encodedFps: 29 }, 2, 3), 1);
  assert.equal(motionScale({ ...sample, encodedFps: 17 }, 4, 3), 4);
  assert.equal(motionScale({ ...sample, encodedFps: 2, sourceFps: 2 }, 4, 3), 2);
});

test('motion controller ignores a single dip, steps down gradually, and restores at the applied FPS cap', async t => {
  const nativeInterval = globalThis.setInterval;
  let sample;
  globalThis.setInterval = fn => { sample = fn; };
  t.after(() => { globalThis.setInterval = nativeInterval; });
  let scale = 1, ticks = 0, frames = 0;
  const sender = {
    track: {kind: 'video'},
    getParameters: () => ({encodings: [{scaleResolutionDownBy: scale, maxFramerate: 30}]}),
    setParameters: async params => { scale = params.encodings[0].scaleResolutionDownBy; },
  };
  const pc = {
    getSenders: () => [sender],
    getStats: async () => new Map([
      ['unused', {id:'unused', kind:'video', type:'outbound-rtp', framesEncoded:0, bytesSent:ticks}],
      ['video', {id:'video', kind:'video', type:'outbound-rtp', timestamp:ticks*1000,
        framesEncoded:frames, bytesSent:frames*500, mediaSourceId:'source'}],
      ['source', {id:'source', kind:'video', type:'media-source', frames:ticks*60, height:1440}],
    ]),
  };
  const share = Object.create(ScreenShare.prototype);
  share.draw = () => {};
  share.active = {peer:{pc}, options:{fps:60,maintainFps:true}};
  share.watchQuality(share.active);
  for (const [advance, expected] of [[30,1],[2,1],[30,1],[2,1],[2,2],[2,2],[2,4],[30,4],[30,4],[30,2],[30,2],[30,2],[30,1]]) {
    ticks++;
    frames += advance;
    await sample();
    assert.equal(scale, expected, 'scale at sample ' + ticks);
  }
  async function advance(count) {
    ticks++;
    frames += count;
    await sample();
  }
  // An unsuccessful return to full size must not create a 2 s down / 3 s up loop.
  for (const delay of [12, 24, 48, 48]) {
    await advance(2);
    await advance(2);
    assert.equal(scale, 2);
    for (let i = 1; i < delay; i++) {
      await advance(30);
      assert.equal(scale, 2, 'premature restore after ' + i + ' s');
    }
    await advance(30);
    assert.equal(scale, 1);
  }
});

test('4K60 promotion requires consecutive healthy full-size samples, not a bandwidth spike', async t => {
  let tick;
  t.mock.method(globalThis, 'setInterval', fn => { tick = fn; });
  let now = 1000, frames = 0, bwe = 30e6, height=1080, totalEncodeTime=0, powerEfficientEncoder;
  t.mock.method(Date, 'now', () => now);
  const changes = [];
  const sender = {track:{kind:'video',getSettings:()=>({height:2160})},getParameters:()=>({encodings:[{maxFramerate:30}]})};
  const pc = {
    getSenders: () => [sender],
    getStats: async () => new Map([
      ['out', {id:'out', kind:'video', type:'outbound-rtp', timestamp:now,
        framesEncoded:frames, bytesSent:frames*500, frameHeight:height, totalEncodeTime, powerEfficientEncoder}],
      ['pair', {type:'candidate-pair', nominated:true, availableOutgoingBitrate:bwe}],
    ]),
  };
  const share = Object.create(ScreenShare.prototype);
  share.draw = () => {};
  share.apply4k60Transition = (_, fps) => changes.push(fps);
  share.active = {peer:{pc}, options:{fps:60}, want4k60:true};
  share.watchQuality(share.active);
  for(let i=0;i<6;i++) {
    now+=1000;
    frames+=30;
    await tick();
  }
  assert.deepEqual(changes, [],'a browser-downscaled stream is not evidence for 4K60');
  height=2160;
  for(let i=0;i<6;i++) {
    now+=1000;
    frames+=30;
    totalEncodeTime+=30*0.021;
    await tick();
  }
  assert.equal(share.active.slow4kEncode,true);
  assert.deepEqual(changes, [],'bandwidth alone cannot justify doubling an overloaded 4K encoder');
  powerEfficientEncoder=false;
  for(let i=0;i<6;i++) {
    now+=1000;
    frames+=30;
    totalEncodeTime+=30*0.010;
    await tick();
  }
  assert.deepEqual(changes, [],'runtime software fallback overrides an optimistic hardware probe');
  powerEfficientEncoder=true;
  for (const [rate, count] of [[30,30],[20,30],[30,30],[20,30],[30,30],[30,3],[30,30],[30,30]]) {
    now += 1000;
    frames += count;
    totalEncodeTime+=count*0.012;
    bwe = rate * 1e6;
    await tick();
    assert.deepEqual(changes, []);
  }
  now += 1000;
  frames += 30;
  totalEncodeTime+=30*0.012;
  await tick();
  assert.equal(share.active.slow4kEncode,false);
  assert.deepEqual(changes, [60]);
});

test('only low-rate motion Auto prefers VP8 to software H264 when both are available', async t => {
  const { chooseVideoCodec } = await import('../src/browser/screen-share.mjs');
  const saved = Object.getOwnPropertyDescriptor(globalThis, 'RTCRtpSender');
  t.after(() => {
    if (saved) Object.defineProperty(globalThis, 'RTCRtpSender', saved);
    else delete globalThis.RTCRtpSender;
  });
  const codecs = [{ mimeType: 'video/H264' }, { mimeType: 'video/VP8' }];
  globalThis.RTCRtpSender = { getCapabilities: () => ({ codecs }) };
  const low = { height: 720, fps: 30, bitrate: 2_000_000, maintainFps: true };
  assert.equal(await chooseVideoCodec('auto', low), 'vp8');
  assert.equal(await chooseVideoCodec('h264', low), 'h264');
  for (const change of [{ height: 1080 }, { bitrate: 20_000_000 }, { maintainFps: false }]) {
    assert.equal(await chooseVideoCodec('auto', { ...low, ...change }), 'h264');
  }
  codecs.pop();
  assert.equal(await chooseVideoCodec('auto', low), 'h264');
});

async function withFakeDocument(fn) {
  const prevDoc = globalThis.document;
  const doc = {
    hidden: false,
    activeElement: null,
    body: makeElement('body'),
    createElement: (tag) => makeElement(tag),
    createElementNS: (_ns, tag) => makeElement(tag),
    createTextNode: (text) => ({ nodeType: 3, textContent: String(text) }),
    getElementById: () => null,
    addEventListener: () => {},
    removeEventListener: () => {},
  };
  globalThis.document = doc;
  try {
    return await fn(doc);
  } finally {
    if (prevDoc === undefined) delete globalThis.document;
    else globalThis.document = prevDoc;
  }
}

test('ending source audio in the chooser leaves a working picture-only publication', async t => {
  // W239: the chooser only opens for sound wider than the picture, so share a whole screen.
  const picture = {kind:'video', readyState:'live', label:'Screen', getSettings:()=>({height:720,displaySurface:'monitor'}),
    applyConstraints:async()=>{}, stop(){}};
  const audio = Object.assign(new EventTarget(), {kind:'audio', readyState:'live', stop(){}});
  const stream = {getVideoTracks:()=>[picture], getAudioTracks:()=>[audio], getTracks:()=>[picture,audio]};
  let published;
  t.mock.method(Peer.prototype, 'start', async entries => { published = entries.map(e=>e.track.kind); });
  const share = Object.assign(Object.create(ScreenShare.prototype), {
    nativeAvailable:false, preferences:{fps:30,bitrate:5,resolution:720,codec:'h264',audio:true},
    rooms:new Map(), nativeRooms:new Set(), draw(){},
    store:{host:async()=>({tracks:[]}),cancel:new AbortController()},
    configure:async()=>{
      audio.readyState='ended';
      return {preset:'Custom',resolution:720,fps:30,bitrate:5,codec:'h264',audioMode:'source',maintainFps:true};
    },
  });
  await withFakeNavigator({mediaDevices:{getSupportedConstraints:()=>({}),getDisplayMedia:async()=>stream}},
    ()=>share.start(7, undefined, null));
  assert.equal(share.active.options.audioMode, 'off');
  assert.deepEqual(published, ['video']);
});

for (const refused of [true,false]) test(refused
  ? 'a refused motion profile retries full H.264 once with the same live picture'
  : 'a constrained profile does not inherit 4K60 hardware support from High', async t => {
  const picture={ kind:'video', readyState:'live', label:'Window',
    getSettings:()=>({width:1920,height:1080}), applyConstraints:async()=>{}, stop(){} };
  const stream={getVideoTracks:()=>[picture],getAudioTracks:()=>[],getTracks:()=>[picture]};
  const attempts=[];
  let captures=0;
  t.mock.method(Peer.prototype,'start',async ([entry])=>{
    assert.equal(entry.track,picture);
    attempts.push([entry.map.codec,entry.preferBaseline]);
    if (refused && attempts.length===1) throw Error('unsupported_codec');
  });
  const share=Object.assign(Object.create(ScreenShare.prototype), {
    nativeAvailable:false,preferences:{fps:60,bitrate:5,resolution:1080,codec:'h264',audio:false},
    rooms:new Map(),nativeRooms:new Set(),draw(){},
    store:{host:async()=>({tracks:[]}),cancel:new AbortController()},
    configure:async()=>({preset:'Custom',resolution:1080,fps:60,bitrate:5,codec:'h264',audioMode:'off',maintainFps:true}),
  });
  const prev=Object.getOwnPropertyDescriptor(globalThis,'RTCRtpSender');
  globalThis.RTCRtpSender={getCapabilities:()=>({codecs:[
    {mimeType:'video/H264',sdpFmtpLine:'packetization-mode=1;profile-level-id=42e01f'},
    {mimeType:'video/H264',sdpFmtpLine:'packetization-mode=1;profile-level-id=640033'},
  ]})};
  t.after(()=>{if(prev) Object.defineProperty(globalThis,'RTCRtpSender',prev); else delete globalThis.RTCRtpSender;});
  await withFakeNavigator({userAgentData:{platform:'Windows'},
    mediaCapabilities:{encodingInfo:async({video})=>({supported:true,smooth:true,powerEfficient:video.width===3840})},
    mediaDevices:{getSupportedConstraints:()=>({}),getDisplayMedia:async()=>{captures++;return stream;}}},
    ()=>share.start(7,undefined,null));
  assert.deepEqual(attempts,refused ? [['h264',true],['h264',false]] : [['h264',true]]);
  assert.equal(share.active.hw4k60,refused);
  const active=share.active;
  let params={encodings:[{maxFramerate:60,maxBitrate:5e6}]};
  share.room=()=>({streaming:false});
  const sender={track:picture,getParameters:()=>structuredClone(params),setParameters:async p=>{params=p;}};
  active.peer.pc={getSenders:()=>[sender]};
  await withFakeNavigator({mediaDevices:{getSupportedConstraints:()=>({})}},
    ()=>share.changeBrowser(active,{...active.options,resolution:2160,bitrate:30},'quality',{},{}));
  assert.equal(active.want4k60,refused,'only the broad offer can arm promotion on this device');
  assert.equal(params.encodings[0].maxFramerate,30,'both start 4K cautiously');
  if (!refused) assert.match(active.fpsWarning,/hardware 4K60 was not confirmed/);
  assert.equal(captures,1);
});

async function withFakeNavigator(value, fn) {
  const desc = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  Object.defineProperty(globalThis, 'navigator', { value, configurable: true, writable: true });
  try {
    return await fn();
  } finally {
    if (desc) Object.defineProperty(globalThis, 'navigator', desc);
    else delete globalThis.navigator;
  }
}

function makeMockReceiver() {
  const receiver = Object.create(RoomMedia.prototype);
  receiver.watching = new Map();
  receiver.nextLegSeq = 0;
  receiver.legTraces = new Map();
  receiver.blocked = new Set();
  return receiver;
}

function makeMockView(report, overrides = {}) {
  return {
    key: '55/31/1/2',
    channel: 55,
    started: 0,
    connected: true,
    peer: { pc: { getStats: async () => report } },
    video: { videoWidth: 3840, videoHeight: 2160, paused: false },
    figure: { hidden: false },
    track: { member_id: 2, track: 31, format: { width: 3840, height: 2160, fps: 120 }, codec: 'av1' },
    publication: { member_id: 2, track: 31, format: { width: 3840, height: 2160, fps: 120 }, codec: 'av1' },
    statsBox: makeElement('div'),
    full: makeElement('span'),
    short: makeElement('span'),
    duoQuality: makeElement('span'),
    chip: makeElement('button'),
    dot: makeElement('span'),
    ...overrides,
  };
}

// ============================================================================
// Section 1: Real FPS, ongoing stalls, attribution, sender constraints, trace
// ============================================================================

test('S1: a delayed stats reply cannot update a replacement watch leg or peer', async () => {
  const receiver = makeMockReceiver();
  for (const replacePeer of [false, true]) {
    const view = makeMockView(new Map());
    receiver.watching.set(view.key, view);
    const pending = receiver.sampleView(view);
    if (replacePeer) view.peer = makeMockView(new Map()).peer;
    else receiver.watching.set(view.key, makeMockView(new Map()));
    await pending;
    assert.equal(view.stats, undefined);
    assert.equal(receiver.legTraces.size, 0);
  }
});

test('S1: a silent RTP record cannot hide the active video or a replacement SSRC', async () => {
  await withFakeDocument(async () => {
    const receiver = makeMockReceiver();
    const video = (id, frames) => ({ id, type: 'inbound-rtp', kind: 'video', mid: '0',
      timestamp: 1000, framesDecoded: frames, bytesReceived: frames * 100 });
    const report = new Map([['a', video('a', 39)], ['b', video('b', 0)]]);
    const view = makeMockView(report);
    receiver.watching.set(view.key, view);
    await receiver.sampleView(view);
    assert.equal(view.prev.id, 'a');
    report.set('b', { ...video('b', 5), timestamp: 2000 });
    report.delete('a');
    report.set('a', { ...video('a', 39), timestamp: 2000 });
    await receiver.sampleView(view);
    assert.equal(view.prev.id, 'b');
    await receiver.sampleView(view);
    assert.equal(view.prev.id, 'b', 'stay on the last active source during silence');
  });
});

test('S1: padding cannot displace a silent stream and missing first presentation is observable', async () => {
  const { recordReceiverSample, selectVideoRtp } = await import('../src/browser/streaming.mjs');
  const v = {connected: true, vfcSupported: true, video: { paused: false }};
  const report = new Map([
    ['a', {id:'a', kind:'video', type:'inbound-rtp', timestamp:0, framesDecoded:30, bytesReceived:9000}],
    ['b', {id:'b', kind:'video', type:'inbound-rtp', timestamp:0, framesDecoded:0, bytesReceived:0}],
  ]);
  recordReceiverSample(v,report,{wallNow:100});
  report.get('b').bytesReceived = 1;
  report.get('a').timestamp = 3000;
  recordReceiverSample(v,report,{wallNow:3100});
  assert.equal(v.prev.id,'a');
  assert.equal(v.stats.playbackState,'waiting');
  assert.equal(v.stats.sustainedFreeze,false);
  Object.assign(report.get('a'), {timestamp:4000,framesDecoded:70,bytesReceived:19000});
  recordReceiverSample(v,report,{wallNow:4100});
  assert.equal(v.stats.playbackState,'stalled');
  assert.match(v.stats.limitingReason,/presentation/i);
  const state = {};
  const records = (a,b) => [a,b].map((framesEncoded,id) => ({type:'outbound-rtp',kind:'video',id:String(id),framesEncoded,bytesSent:framesEncoded*50}));
  assert.equal(selectVideoRtp(records(0,39),state,true).id,'1');
  assert.equal(selectVideoRtp(records(4,39),state,true).id,'0');
  assert.equal(selectVideoRtp(records(4,39).reverse(),state,true).id,'0');
});

test('S1: preserves zero FPS and detects ongoing stall even with flat freezeCount', async () => {
  await withFakeDocument(async () => {
    const receiver = makeMockReceiver();
    const report = new Map([
      [
        'video',
        {
          type: 'inbound-rtp',
          kind: 'video',
          id: 'v1',
          timestamp: 0,
          bytesReceived: 5000,
          framesDecoded: 1,
          framesPerSecond: 60,
          freezeCount: 0,
          totalFreezesDuration: 0,
          powerEfficientDecoder: true,
        },
      ],
    ]);
    const view = makeMockView(report);
    view.statsBox.hidden = false;
    receiver.watching.set(view.key, view);

    await receiver.sampleView(view);
    for (let i = 1; i <= 8; i++) {
      Object.assign(report.get('video'), { timestamp: 1000 * i, framesPerSecond: 0, packetsReceived: i + 1, bytesReceived: 5000+i*100 });
      await receiver.sampleView(view);
    }

    assert.equal(view.stats.fps, 0, 'measured 0 fps must not fall back to source 120 fps');
    assert.equal(view.stats.sustainedFreeze, true, 'ongoing stall with flat freezeCount must alarm');
    assert.equal(view.stats.playbackState, 'stalled');
    assert.equal(view.stats.limitingReason, 'Waiting for frames');
    assert.equal(view.stats.msSinceDecoded, 8000);
    assert.match(view.full.textContent, /0 fps/);
    assert.match(view.full.textContent, /0\.0 Mbps/);
    assert.doesNotMatch(view.full.textContent, /120 fps/);
    assert.equal(view.dot.hidden, false);
    assert.equal(view.dot.classList.contains('amber'), true);

    // The fake element cannot replace ':scope > div', so each paint appends
    // a list: the newest one is what the panel shows.
    const rows = view.statsBox.children.at(-1).children.map((c) => c.textContent);
    assert.ok(rows.includes('0 / 120 fps'), 'stats panel and chip must agree on 0 fps: ' + rows.join(' | '));
    assert.ok(rows.includes('8.0s ago'), 'stats panel must show elapsed time since last decoded frame');
    assert.ok(rows.includes('Waiting for frames'), 'stats panel must explain ambiguous stall');
  });
});

test('S1: marks missing measurements unknown instead of fabricating source metadata', async () => {
  await withFakeDocument(async () => {
    const receiver = makeMockReceiver();
    const report = new Map([
      ['video', { type: 'inbound-rtp', kind: 'video', id: 'v2', timestamp: 0 }],
    ]);
    const view = makeMockView(report, { video: { videoWidth: 0, videoHeight: 0, paused: false } });
    view.statsBox.hidden = false;
    receiver.watching.set(view.key, view);

    await receiver.sampleView(view);
    assert.equal(view.stats.fps, null);
    assert.equal(view.stats.width, 0);
    assert.equal(view.stats.height, 0);
    assert.equal(view.stats.playbackState, 'startup');
    assert.equal(view.stats.sustainedFreeze, false);
    assert.doesNotMatch(view.full.textContent, /120 fps/);
    assert.doesNotMatch(view.full.textContent, /3840×2160/);
  });
});

test('S1: uses matching 5-sample window for packet loss and decoder attribution', async () => {
  await withFakeDocument(async () => {
    // Packet loss occurred earlier in the 5-sample window; latest interval has 0% loss
    // while sustained freeze is still active.
    const receiver = makeMockReceiver();
    const videoStat = {
      type: 'inbound-rtp',
      kind: 'video',
      id: 'v3',
      timestamp: 0,
      bytesReceived: 10000,
      framesDecoded: 30,
      framesPerSecond: 30,
      totalDecodeTime: 0.1,
      framesDropped: 0,
      freezeCount: 0,
      totalFreezesDuration: 0,
      packetsReceived: 100,
      packetsLost: 0,
      powerEfficientDecoder: true,
    };
    const report = new Map([['video', videoStat]]);
    const view = makeMockView(report);
    receiver.watching.set(view.key, view);
    await receiver.sampleView(view);

    // Interval 1-2: heavy loss + freeze
    Object.assign(videoStat, {
      timestamp: 1000,
      bytesReceived: 15000,
      framesDecoded: 35,
      framesPerSecond: 5,
      freezeCount: 1,
      totalFreezesDuration: 0.6,
      packetsReceived: 140,
      packetsLost: 20,
    });
    await receiver.sampleView(view);
    // Interval 3: latest interval has 0 new loss, still inside 5-sample window
    Object.assign(videoStat, {
      timestamp: 2000,
      bytesReceived: 25000,
      framesDecoded: 65,
      framesPerSecond: 30,
      packetsReceived: 240,
      packetsLost: 20,
    });
    await receiver.sampleView(view);

    assert.equal(view.stats.sustainedFreeze, true);
    assert.ok(view.stats.recentLoss >= 2, 'windowed loss must retain earlier loss in 5s window');
    assert.equal(view.stats.limitingReason, 'Packet loss is causing freezes');

    // Software decoder falling behind across the window
    const swStat = {
      type: 'inbound-rtp',
      kind: 'video',
      id: 'v4',
      timestamp: 0,
      bytesReceived: 10000,
      framesDecoded: 10,
      framesPerSecond: 10,
      totalDecodeTime: 0.25,
      framesDropped: 0,
      freezeCount: 0,
      totalFreezesDuration: 0,
      packetsReceived: 200,
      packetsLost: 0,
      powerEfficientDecoder: false,
    };
    const swView = makeMockView(new Map([['video', swStat]]), { key: '55/32/1/3' });
    receiver.watching.set(swView.key, swView);
    await receiver.sampleView(swView);
    Object.assign(swStat, {
      timestamp: 1000,
      bytesReceived: 20000,
      framesDecoded: 20,
      totalDecodeTime: 0.50,
      framesDropped: 4,
      freezeCount: 1,
      totalFreezesDuration: 0.7,
      packetsReceived: 400,
    });
    await receiver.sampleView(swView);
    assert.equal(swView.stats.sustainedFreeze, true);
    assert.equal(swView.stats.limitingReason, 'Software decoder is falling behind');
  });
});

test('S1: distinguishes hidden, paused, startup, static, active, and presented stall states', async () => {
  await withFakeDocument(async (doc) => {
    const receiver = makeMockReceiver();
    const stat = {
      type: 'inbound-rtp',
      kind: 'video',
      id: 'v5',
      timestamp: 0,
      bytesReceived: 5000,
      framesDecoded: 1,
      framesPerSecond: 60,
      totalDecodeTime: 0.005,
      framesDropped: 0,
      freezeCount: 0,
      totalFreezesDuration: 0,
      packetsReceived: 100,
      packetsLost: 0,
      powerEfficientDecoder: true,
    };
    const report = new Map([['video', stat]]);
    const view = makeMockView(report);
    receiver.watching.set(view.key, view);
    await receiver.sampleView(view);

    // Hidden view must NOT alarm during flat counters
    doc.hidden = true;
    Object.assign(stat, { timestamp: 4000, framesPerSecond: 0 });
    await receiver.sampleView(view);
    assert.equal(view.stats.playbackState, 'hidden');
    assert.equal(view.stats.sustainedFreeze, false);
    doc.hidden = false;

    // Paused video must NOT alarm
    view.video.paused = true;
    Object.assign(stat, { timestamp: 5000, framesPerSecond: 0 });
    await receiver.sampleView(view);
    assert.equal(view.stats.playbackState, 'paused');
    assert.equal(view.stats.sustainedFreeze, false);
    view.video.paused = false;

    // Static screen: low fps (2 fps) advancing smoothly, zero loss, zero drops
    Object.assign(stat, {
      timestamp: 6000,
      bytesReceived: 7000,
      framesDecoded: 3,
      framesPerSecond: 2,
      totalDecodeTime: 0.01,
      packetsReceived: 120,
    });
    await receiver.sampleView(view);
    assert.equal(view.stats.playbackState, 'static');
    assert.equal(view.stats.sustainedFreeze, false);

    // Active motion: 60 fps advancing smoothly
    Object.assign(stat, {
      timestamp: 7000,
      bytesReceived: 107000,
      framesDecoded: 63,
      framesPerSecond: 60,
      totalDecodeTime: 0.25,
      packetsReceived: 620,
    });
    await receiver.sampleView(view);
    assert.equal(view.stats.playbackState, 'active');
    assert.equal(view.stats.sustainedFreeze, false);

    // Presentation stall (rVFC reports no presented frame for 2.5s even if frames decoded)
    view.vfcSupported = true;
    view.lastPresentedAt = Date.now() - 2500;
    Object.assign(stat, {
      timestamp: 8000,
      bytesReceived: 207000,
      framesDecoded: 123,
      framesPerSecond: 60,
      totalDecodeTime: 0.45,
      packetsReceived: 1120,
    });
    await receiver.sampleView(view);
    assert.equal(view.stats.sustainedFreeze, true);
    assert.ok(view.stats.msSincePresented >= 2000);
  });
});

test('S1: uses live video dimensions on resize and actual rendition metadata', async () => {
  await withFakeDocument(async () => {
    const receiver = makeMockReceiver();
    const stat = {
      type: 'inbound-rtp',
      kind: 'video',
      id: 'v6',
      timestamp: 1000,
      bytesReceived: 50000,
      framesDecoded: 60,
      framesPerSecond: 60,
      frameWidth: 1920,
      frameHeight: 1080,
      powerEfficientDecoder: true,
    };
    const report = new Map([['video', stat]]);
    const view = makeMockView(report, {
      video: { videoWidth: 1920, videoHeight: 1080, paused: false },
      track: { member_id: 2, track: 31, format: { width: 3840, height: 2160, fps: 120 }, codec: 'av1' },
      publication: { member_id: 2, track: 32, rendition_of: 31, format: { width: 1920, height: 1080, fps: 60 }, codec: 'h264' },
    });
    receiver.watching.set(view.key, view);
    await receiver.sampleView(view);

    assert.equal(view.stats.codec, 'H264');
    assert.equal(view.stats.sourceFps, 60);
    assert.match(view.full.textContent, /H264 · 1920×1080 · 60 fps/);

    // Resize video before next stats sample: paintChip must reflect actual new video dimensions immediately
    view.video.videoWidth = 1280;
    view.video.videoHeight = 720;
    receiver.paintChip(view);
    assert.match(view.full.textContent, /1280×720/);
    assert.doesNotMatch(view.full.textContent, /1920×1080/);
  });
});

test('S1: sender constraints appear on publishing tile and sendMetrics preserves 0 fps', async () => {
  await withFakeDocument(() => {
    const zeroText = sendMetrics({ metrics: { codec: 'av1', height: 2160, fps: 0, mbps: 0 } });
    assert.match(zeroText, /0 fps/);
    assert.match(zeroText, /0\.0 Mbps up/);

    assert.equal(senderConstraintText({ metrics: { host_grant_kbps: 0, requested_kbps: 5000 } }), 'Waiting for viewers');
    assert.equal(senderConstraintText({ metrics: { host_grant_kbps: 4000, requested_kbps: 5000, viewer_ceiling_kbps: 2500, effective_kbps: 2500 } }), 'Viewer bandwidth is limiting quality');
    assert.equal(senderConstraintText({ limit: 'cpu' }), 'The sender’s CPU is limiting the frame rate');
    assert.equal(senderConstraintText({ limit: 'bandwidth' }), 'Upload bandwidth is limiting quality');
    assert.equal(senderConstraintText({ allocation: { limiting_reason: 'server_upload' } }), '');
    assert.equal(senderConstraintText({ fpsWarning: 'Couldn’t switch to 4K60; staying at 4K30' }), 'Couldn’t switch to 4K60; staying at 4K30');

    const media = Object.create(RoomMedia.prototype);
    media.memberId = 1;
    media.tiles = makeElement('div');
    media.memberBadge = () => makeElement('span');
    media.bindFocusTile = () => {};
    media.fitStreams = () => {};
    media.drawSender({
      title: 'Game',
      viewers: 2,
      limit: 'cpu',
      metrics: { codec: 'h264', height: 1440, fps: 45, mbps: 12.4, hw: true },
      diagnostics: 'Capture 60 fps · Encoded 45 fps',
    });
    const constraintEl = media.senderTile.querySelector('.sender-constraint');
    assert.equal(constraintEl.hidden, false);
    assert.equal(constraintEl.textContent, 'The sender’s CPU is limiting the frame rate');
    assert.equal(media.senderTile.querySelector('.gd').classList.contains('amber'), true);
  });
});

test('S1: bounded anonymous leg trace keeps counters and omits PII/chat/video/addresses', async () => {
  await withFakeDocument(async () => {
    const receiver = makeMockReceiver();
    for (let leg = 1; leg <= 10; leg++) {
      const stat = {
        type: 'inbound-rtp',
        kind: 'video',
        id: 'v-' + leg,
        timestamp: 0,
        bytesReceived: 1000,
        framesDecoded: 1,
        framesPerSecond: 30,
        framesDropped: 0,
        keyFramesDecoded: 1,
        jitterBufferDelay: 0.05,
        jitterBufferEmittedCount: 1,
      };
      const view = makeMockView(new Map([['video', stat]]), {
        key: `55/${leg}/1/${leg}`,
        name: 'SecretUser' + leg,
        track: { member_id: 900 + leg, track: leg, title: 'Private Title', codec: 'av1' },
      });
      receiver.watching.set(view.key, view);
      const count = leg === 10 ? 135 : 2;
      for (let i = 1; i <= count; i++) {
        Object.assign(stat, {
          timestamp: i * 1000,
          bytesReceived: 1000 + i * 50000,
          framesDecoded: 1 + i * 30,
          jitterBufferEmittedCount: 1 + i * 30,
          jitterBufferDelay: (1 + i * 30) * 0.05,
          keyFramesDecoded: 1 + Math.floor(i / 10),
        });
        await receiver.sampleView(view);
      }
    }

    const traces = receiver.getDiagnosticTraces();
    const legIds = Object.keys(traces);
    assert.equal(legIds.length, 8, 'leg trace map must stay bounded to 8 legs');
    const lastLeg = traces[legIds[legIds.length - 1]];
    assert.equal(lastLeg.length, 120, 'per-leg trace must stay bounded to 120 samples');
    const sample = lastLeg[lastLeg.length - 1];
    assert.equal(typeof sample.t, 'number');
    assert.equal(sample.queueMs, 50);
    assert.equal(typeof sample.droppedTotal, 'number');
    assert.equal(typeof sample.keyFramesTotal, 'number');
    assert.equal(typeof sample.mbps, 'number');
    const serialized = JSON.stringify(traces);
    assert.doesNotMatch(serialized, /SecretUser|Private Title|member_id|127\.0\.0\.1/);
  });
});

// ============================================================================
// Section 4: Transactional 4K framerate controller & negotiated SDP caps
// ============================================================================

test('S4: 4K60 gate commits only on success, rolls back partial apply, retries with bound', async () => {
  await withFakeNavigator({ mediaDevices: { getSupportedConstraints: () => ({}) } }, async () => {
    let appliedTrackFps = 30;
    let appliedSenderFps = 30;
    let rejectSetParams = true;
    const sender = {
      track: {
        kind: 'video',
        contentHint: 'detail',
        applyConstraints: async (c) => {
          appliedTrackFps = c.frameRate?.max ?? c.frameRate?.ideal;
        },
      },
      getParameters: () => ({ encodings: [{ maxFramerate: appliedSenderFps }] }),
      setParameters: async (p) => {
        if (rejectSetParams) throw Error('rejected by encoder');
        appliedSenderFps = p.encodings[0].maxFramerate;
      },
    };
    const share = Object.create(ScreenShare.prototype);
    share.draw = () => {};
    const active = {
      peer: { pc: { getSenders: () => [sender] } },
      options: { resolution: 2160, maintainFps: false },
    };
    share.active = active;
    reset4k60State(active, true);

    // Attempt 1: plan 60, apply fails on setParameters -> partial track change rolled back to 30
    const req1 = step4k60Gate(active, { bwe: 30e6, rawLimit: null, now: 1_000 });
    assert.equal(req1, 60);
    assert.equal(active.promoted4k60, false, 'must not mark promoted before applying');
    const ok1 = await share.apply4k60Transition(active, req1, 1_000);
    assert.equal(ok1, false);
    assert.equal(active.promoted4k60, false);
    assert.equal(appliedTrackFps, 30, 'partial applyConstraints must roll back to 30 fps');
    assert.equal(appliedSenderFps, 30);
    assert.match(active.fpsWarning, /retrying/i);

    // During 5 s backoff: no retry
    assert.equal(step4k60Gate(active, { bwe: 30e6, rawLimit: null, now: 4_000 }), null);
    // After 5 s backoff: retry 2 fails -> 10 s backoff
    const req2 = step4k60Gate(active, { bwe: 30e6, rawLimit: null, now: 6_000 });
    assert.equal(req2, 60);
    assert.equal(await share.apply4k60Transition(active, req2, 6_000), false);
    assert.equal(step4k60Gate(active, { bwe: 30e6, rawLimit: null, now: 15_000 }), null);
    // After 10 s backoff: retry 3 fails -> retries exhausted (bounded)
    const req3 = step4k60Gate(active, { bwe: 30e6, rawLimit: null, now: 16_000 });
    assert.equal(req3, 60);
    assert.equal(await share.apply4k60Transition(active, req3, 16_000), false);
    assert.equal(active.fps4kRetryExhausted, true);
    assert.match(active.fpsWarning, /staying at 4K30/);
    assert.equal(step4k60Gate(active, { bwe: 30e6, rawLimit: null, now: 300_000 }), null, 'bounded retries must stop thrashing');

    // Now test demotion partial apply rollback (60 -> 30 fails on setParameters)
    reset4k60State(active, true);
    rejectSetParams = false;
    const pReq = step4k60Gate(active, { bwe: 30e6, rawLimit: null, now: 1_000 });
    assert.equal(await share.apply4k60Transition(active, pReq, 1_000), true);
    assert.equal(active.promoted4k60, true);
    assert.equal(appliedTrackFps, 60);
    assert.equal(appliedSenderFps, 60);

    rejectSetParams = true;
    step4k60Gate(active, { bwe: 10e6, rawLimit: null, now: 12_000 });
    step4k60Gate(active, { bwe: 10e6, rawLimit: null, now: 14_000 });
    const dReq = step4k60Gate(active, { bwe: 10e6, rawLimit: null, now: 16_000 });
    assert.equal(dReq, 30);
    assert.equal(active.promoted4k60, true, 'must not mark demoted before applying');
    assert.equal(await share.apply4k60Transition(active, dReq, 16_000), false);
    assert.equal(active.promoted4k60, true, 'failed demotion keeps promoted4k60=true');
    assert.equal(appliedTrackFps, 60, 'failed demotion rolls back track constraints to 60 fps');
    assert.equal(appliedSenderFps, 60);
  });
});

test('S4: switching sources invalidates stale in-flight 4K60 operations', async () => {
  await withFakeNavigator({ mediaDevices: { getSupportedConstraints: () => ({}) } }, async () => {
    let releaseApply;
    let setParamsCalls = 0;
    const oldTrack = {
      kind: 'video',
      contentHint: 'detail',
      applyConstraints: () => new Promise((resolve) => { releaseApply = resolve; }),
    };
    const newTrack = {
      kind: 'video',
      contentHint: 'motion',
      applyConstraints: async () => {},
    };
    const sender = {
      track: oldTrack,
      getParameters: () => ({ encodings: [{ maxFramerate: 30 }] }),
      setParameters: async () => { setParamsCalls++; },
    };
    const share = Object.create(ScreenShare.prototype);
    share.draw = () => {};
    const active = {
      peer: { pc: { getSenders: () => [sender] } },
      options: { resolution: 2160, maintainFps: false },
    };
    share.active = active;
    reset4k60State(active, true);

    const inflight = share.apply4k60Transition(active, 60, 1_000);
    // Source switches mid-flight before old applyConstraints resolves
    sender.track = newTrack;
    reset4k60State(active, false);
    releaseApply();

    const committed = await inflight;
    assert.equal(committed, false, 'stale 4K transition must not commit');
    assert.equal(setParamsCalls, 0, 'stale 4K transition must not touch new source parameters');
    assert.equal(active.promoted4k60, false);

    // Stale direct commit/fail calls are also ignored
    const op = begin4k60Transition(active, 60, 2_000);
    reset4k60State(active, true);
    assert.equal(commit4k60Gate(active, op, 3_000), false);
    assert.equal(fail4k60Gate(active, op, Error('late'), 3_000), false);
  });
});

test('S4: parses negotiated SDP video ceiling and separates startup rate from ceiling in sdp.rs', () => {
  const sdpLow = [
    'v=0',
    'm=audio 9 UDP/TLS/RTP/SAVPF 111',
    'b=AS:128',
    'm=video 9 UDP/TLS/RTP/SAVPF 96',
    'b=AS:2000',
    'a=fmtp:96 profile=0;x-google-start-bitrate=2000;x-google-min-bitrate=150;x-google-max-bitrate=2000',
  ].join('\r\n');
  assert.equal(parseNegotiatedVideoMaxKbps(sdpLow), 2000);

  const sdpHeadroom = [
    'v=0',
    'm=video 9 UDP/TLS/RTP/SAVPF 96',
    'b=AS:100000',
    'a=fmtp:96 profile=0;x-google-start-bitrate=2000;x-google-min-bitrate=150;x-google-max-bitrate=100000',
  ].join('\r\n');
  assert.equal(parseNegotiatedVideoMaxKbps(sdpHeadroom), 100000);

  const sdpRs = fs.readFileSync('src/rtc/sdp.rs', 'utf8');
  assert.match(sdpRs, /const MAX_NEGOTIATED_VIDEO_KBPS: u32 = 100_000;/);
  assert.match(sdpRs, /pub\(super\) fn tune_sdp_with_ceiling\(/);
  assert.match(sdpRs, /target\.max\(ceiling\)/);
});

// ============================================================================
// Section 5: SW transient 5xx backoff & consolidated offline call continuity
// ============================================================================

function loadServiceWorkerHarness({ completeCache = false, fetchImpl, clients = new Map() } = {}) {
  const swSource = fs.readFileSync('src/browser/sw.js', 'utf8');
  const listeners = new Map();
  let updateCalls = 0;
  let buildShellCalls = 0;
  let nowMs = 10_000;

  const cacheStore = new Map();
  if (completeCache) {
    const entries = new Map([
      ['/client/', new Response('<html>Noise Cached Shell</html>', { status: 200, headers: { 'content-type': 'text/html' } })],
      ['/client/v/0123456789abcdef/client/app.mjs', new Response('export {}', { status: 200 })],
    ]);
    cacheStore.set('noise-shell-0123456789abcdef', entries);
  }

  const caches = {
    has: async (name) => cacheStore.has(name),
    keys: async () => [...cacheStore.keys()],
    delete: async (name) => cacheStore.delete(name),
    open: async (name) => {
      if (!cacheStore.has(name)) cacheStore.set(name, new Map());
      const map = cacheStore.get(name);
      return {
        keys: async () => [...map.keys()].map((p) => ({ url: 'https://noise.test' + p })),
        put: async (at, res) => { map.set(at, res); },
        delete: async (req) => map.delete(new URL(req.url).pathname),
      };
    },
    match: async (at, { cacheName } = {}) => {
      const map = cacheStore.get(cacheName);
      return map?.get(at) || null;
    },
  };

  const SwRequest = class extends Request {
    constructor(input, init) {
      const resolved = typeof input === 'string' && input.startsWith('/') ? 'https://noise.test' + input : input;
      super(resolved, init);
    }
  };

  const sandbox = {
    URL,
    Request: SwRequest,
    Response,
    Headers,
    Set,
    Map,
    Uint8Array,
    Promise,
    Error,
    Number,
    Math,
    Date: { now: () => nowMs },
    crypto: globalThis.crypto,
    caches,
    fetch: async (req) => {
      const url = typeof req === 'string' ? req : req.url;
      if (url.includes('/client/v/')) buildShellCalls++;
      return fetchImpl(req);
    },
  };
  sandbox.self = sandbox;
  sandbox.location = { origin: 'https://noise.test' };
  sandbox.NOISE_SHELL = {
    version: '0123456789abcdef',
    files: ['/client/', '/client/app.mjs'],
    hashes: { '/client/': 'a'.repeat(64), '/client/app.mjs': 'b'.repeat(64) },
  };
  sandbox.registration = {
    scope: 'https://noise.test/client/',
    installing: null,
    waiting: null,
    update: async () => { updateCalls++; },
  };
  sandbox.clients = {
    claim: async () => {},
    matchAll: async () => [],
    get: async (id) => clients.get(id) || null,
  };
  sandbox.addEventListener = (type, fn) => listeners.set(type, fn);
  vm.runInNewContext(swSource, sandbox);

  const dispatchFetch = async (request, clientId = '') => {
    let responsePromise = null;
    const waitPromises = [];
    listeners.get('fetch')({
      request,
      clientId,
      respondWith: (p) => { responsePromise = p; },
      waitUntil: (p) => { waitPromises.push(Promise.resolve(p).catch(() => {})); },
    });
    const res = responsePromise ? await responsePromise : null;
    await Promise.all(waitPromises);
    return res;
  };

  return {
    dispatchFetch,
    advanceTime: (ms) => { nowMs += ms; },
    stats: () => ({ updateCalls, buildShellCalls }),
  };
}

test('S5: SW handles transient 502/503/504/522 with retry page & backoff, preserves 4xx/500 and cached shell', async () => {
  // 1. Incomplete cache: transient gateway codes + network throw return Noise retry page with backoff
  for (const code of [502, 503, 504, 522, 'throw']) {
    const sw = loadServiceWorkerHarness({
      completeCache: false,
      fetchImpl: async () => {
        if (code === 'throw') throw TypeError('Failed to fetch');
        return new Response('Bad Gateway', { status: code });
      },
    });
    const req = { method: 'GET', mode: 'navigate', url: 'https://noise.test/client/' };
    const res = await sw.dispatchFetch(req);
    assert.equal(res.status, 503, `expected 503 retry page for ${code}`);
    const html = await res.text();
    assert.match(html, /id="offline-retry"/);
    assert.match(html, /DELAYS = \[2000, 4000, 8000, 16000, 30000\]/);
    if (typeof code === 'number') {
      assert.match(html, new RegExp(`HTTP ${code}`));
      assert.match(html, /Saved data on this device is preserved/);
    }
  }

  // 2. Meaningful application errors (401/403/404/500) pass through untouched
  for (const code of [401, 403, 404, 500]) {
    const sw = loadServiceWorkerHarness({
      completeCache: false,
      fetchImpl: async () => new Response(`app error ${code}`, { status: code }),
    });
    const req = { method: 'GET', mode: 'navigate', url: 'https://noise.test/client/' };
    const res = await sw.dispatchFetch(req);
    assert.equal(res.status, code, `must preserve meaningful HTTP ${code}`);
    assert.equal(await res.text(), `app error ${code}`);
  }

  // 3. Complete cached shell is served immediately even when proxy is down
  let fetched = 0;
  const cachedSw = loadServiceWorkerHarness({
    completeCache: true,
    fetchImpl: async () => { fetched++; return new Response('502', { status: 502 }); },
  });
  const cachedRes = await cachedSw.dispatchFetch({ method: 'GET', mode: 'navigate', url: 'https://noise.test/client/' });
  assert.equal(cachedRes.status, 200);
  assert.match(await cachedRes.text(), /Noise Cached Shell/);
  assert.equal(fetched, 0);
});

test('S5: an interrupted navigation body gets a retry document, intact HTML keeps headers and body', async () => {
  const request = { method: 'GET', mode: 'navigate', url: 'https://noise.test/client/' };
  const page = '<!doctype html><title>Noise</title>';
  for (const cut of [true, false]) {
    const sw = loadServiceWorkerHarness({
      fetchImpl: async (req) => {
        if (req !== request) throw new TypeError('Background rebuild unavailable');
        const body = cut ? new ReadableStream({
          start(controller) { controller.enqueue(new TextEncoder().encode('<!doctype html>')); },
          pull(controller) { controller.error(new TypeError('Transfer interrupted')); },
        }) : page;
        return new Response(body, { headers: { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' } });
      },
    });
    const res = await sw.dispatchFetch(request);
    assert.equal(res.status, cut ? 503 : 200);
    if (cut) assert.match(await res.text(), /id="offline-retry"/);
    else {
      assert.equal(res.headers.get('cache-control'), 'no-store');
      assert.equal(await res.text(), page);
    }
  }
});

test('S5: detect silent EOF on Noise shells and preserve an upstream sign-in form', async () => {
  const request = { method: 'GET', mode: 'navigate', url: 'https://noise.test/client/' };
  const head = '<html><meta name="noise-build" content="0123456789abcdef">';
  for (const [html, status] of [['', 503], [head, 503], [head + '</html>', 200], ['<form>Sign in</form>', 200]]) {
    const sw = loadServiceWorkerHarness({ fetchImpl: async (req) => {
      if (req !== request) throw new TypeError('Background rebuild unavailable');
      return new Response(html, { headers: { 'Content-Type': 'text/html' } });
    }});
    const response = await sw.dispatchFetch(request);
    assert.equal(response.status, status);
    if (status === 200) assert.equal(await response.text(), html);
    else assert.match(await response.text(), /id="offline-retry"/);
  }
});

test('S5: SW backs off shell rebuilds during transient 5xx and avoids false build-gone', async () => {
  const posted = [];
  const clients = new Map([['c1', { postMessage: (msg) => posted.push(msg) }]]);
  let mode = '503';
  const sw = loadServiceWorkerHarness({
    completeCache: false,
    clients,
    fetchImpl: async (req) => {
      const url = typeof req === 'string' ? req : req.url;
      if (mode === '503') return new Response('Service Unavailable', { status: 503 });
      if (mode === 'cut') return new Response(new ReadableStream({
        start(controller) { controller.error(new TypeError('connection reset after headers')); },
      }));
      if (mode === '404') return new Response('Not Found', { status: 404 });
      return new Response('ok ' + url, { status: 200 });
    },
  });

  // First navigation hits 503 and starts backoff (2 s)
  await sw.dispatchFetch({ method: 'GET', mode: 'navigate', url: 'https://noise.test/client/' });
  const afterFirst = sw.stats().buildShellCalls;
  assert.ok(afterFirst >= 1);

  // Immediate second navigation inside backoff window must NOT trigger another buildShell storm
  sw.advanceTime(500);
  await sw.dispatchFetch({ method: 'GET', mode: 'navigate', url: 'https://noise.test/client/' });
  assert.equal(sw.stats().buildShellCalls, afterFirst, 'buildShell must be suppressed during transient backoff window');
  assert.equal(sw.stats().updateCalls, 0, 'transient 503 must not spam registration.update()');

  // Uncached build file returning 503 must NOT falsely emit build-gone
  await sw.dispatchFetch({ method: 'GET', mode: 'cors', url: 'https://noise.test/client/v/0123456789abcdef/client/app.mjs' }, 'c1');
  assert.equal(posted.length, 0, 'transient 503 must not emit build-gone');

  // A page fetch, its shared background build and multiple failed file
  // loads are one retry interval. Requests inside it cannot slide it.
  const afterAsset = sw.stats().buildShellCalls;
  sw.advanceTime(1500);
  await sw.dispatchFetch({ method: 'GET', mode: 'navigate', url: 'https://noise.test/client/' });
  const afterSecond = sw.stats().buildShellCalls;
  assert.ok(afterSecond > afterAsset, 'first retry must run at 2 s');
  sw.advanceTime(3999);
  await sw.dispatchFetch({ method: 'GET', mode: 'navigate', url: 'https://noise.test/client/' });
  assert.equal(sw.stats().buildShellCalls, afterSecond, 'second backoff is 4 s');
  sw.advanceTime(1);
  await sw.dispatchFetch({ method: 'GET', mode: 'navigate', url: 'https://noise.test/client/' });
  assert.ok(sw.stats().buildShellCalls > afterSecond, 'second retry must run at 6 s');

  mode = 'cut';
  await sw.dispatchFetch({ method: 'GET', mode: 'cors', url: 'https://noise.test/client/v/0123456789abcdef/client/app.mjs' }, 'c1');
  assert.equal(posted.length, 0, 'interrupted 200 body must not emit build-gone');

  const otherBuild = await sw.dispatchFetch({ method: 'GET', mode: 'cors', url: 'https://noise.test/client/v/aaaaaaaaaaaaaaaa/client/app.mjs' }, 'c1');
  assert.equal(otherBuild.type, 'error');
  assert.equal(posted.length, 0, 'interrupted cross-build file must not emit build-gone');

  // Genuine 404 on uncached build file DOES emit build-gone
  mode = '404';
  await sw.dispatchFetch({ method: 'GET', mode: 'cors', url: 'https://noise.test/client/v/0123456789abcdef/client/app.mjs' }, 'c1');
  assert.equal(posted.length, 1);
  assert.equal(posted[0].type, 'build-gone');
});

test('S5: offline handling is consolidated with 5s grace, room intent, validation, mute & explicit consent', async () => {
  // Static check: RoomMedia no longer has a duplicate window offline->reset listener
  const roomMediaSrc = fs.readFileSync('src/browser/room-media.mjs', 'utf8');
  assert.doesNotMatch(roomMediaSrc, /window\.addEventListener\('offline',\s*\(\)\s*=>\s*this\.reset\(\)/);
  const appSrc = fs.readFileSync('src/browser/app.mjs', 'utf8');
  assert.match(appSrc, /media\.handleOffline\(\)/);
  assert.match(appSrc, /media\.handleOnlineValidated\(/);

  await withFakeDocument(() => {
    const makeMedia = () => {
      const m = Object.create(RoomMedia.prototype);
      m.store = { host: async () => ({ tracks: [] }) };
      m.memberId = 1;
      m.rooms = new Map([[7, { channel: 7, name: 'Lounge', unavailable: false, occupants: [1], tracks: [] }]]);
      m.watching = new Map();
      m.selectedRoom = 7;
      m.hostDown = false;
      m.networkOffline = false;
      m.offlineGraceTimer = null;
      m.offlineGraceMs = 5000;
      m.interruptedCall = null;
      m.premuted = false;
      m.deafened = false;
      m.stateBar = makeElement('div');
      m.voiceBar = makeElement('div');
      m.stage = makeElement('section');
      m.callDock = makeElement('div');
      m.joinArea = makeElement('div');
      m.tiles = makeElement('div');
      m.viewerBar = makeElement('div');
      m.notice = makeElement('p');
      m.outputs = makeElement('div');
      m.mount = makeElement('div');
      m.focusFirst = () => false;
      m.rescueFocus = () => {};
      m.blocked = new Set();
      m.memberPipes = new Map();
      m.announcements = [];
      m.announce = (msg) => m.announcements.push(msg);
      m.redraw = () => { m.drawIssue(); };
      m.drawStage = () => { m.drawIssue(); };
      m.paintStatus = () => {};
      m.syncMics = () => {};
      m.stopSpeakingMonitor = () => {};
      m.stopPreview = () => {};
      m.onStateChange = () => {};
      m.onRoomChange = () => {};
      m.joins = [];
      m.confirmJoin = (channel, mode) => {
        m.joins.push({ channel, mode, premuted: m.premuted });
        return Promise.resolve(true);
      };
      m.shareStops = 0;
      m.shareStarts = 0;
      m.screenShare = {
        active: { channel: 7, title: 'Editor', live: true },
        stop: () => { m.shareStops++; m.screenShare.active = null; },
        begin: () => { m.shareStarts++; },
        bindDock: () => {},
      };
      m.call = {
        channel: 7,
        name: 'Lounge',
        connected: true,
        listening: false,
        muted: true,
        publisher: { close() {} },
        publisherUp: true,
        net: '',
        attempt: 0,
        life: new AbortController(),
        settled: { done: () => {} },
        listeners: new Map(),
      };
      return m;
    };

    // Case 1: Brief offline blip (< 5 s grace) preserves active call, share, and mute state
    const brief = makeMedia();
    try {
      brief.handleOffline();
      assert.ok(brief.call, 'call must stay alive during 5s grace window');
      assert.equal(brief.call.net, 'retry', 'call shows reconnecting while offline');
      assert.equal(brief.shareStops, 0, 'screen share must not stop immediately on brief blip');
      assert.equal(brief.call.muted, true);
      let attempts = 0;
      brief.reconnect = () => { attempts++; };
      brief.hostReachability(true);
      assert.equal(attempts, 0, 'heartbeat cannot reconnect before room validation');
      assert.equal(brief.hostDown, true);
      brief.handleOnlineValidated([7]);
      assert.equal(attempts, 1);
      brief.handleOnlineValidated([7]);
      assert.equal(attempts, 1);
      assert.equal(brief.networkOffline, false);
      assert.equal(brief.offlineGraceTimer, null);
      assert.ok(brief.call, 'call survives brief blip');
      assert.equal(brief.call.muted, true, 'mute state preserved across brief blip');
      assert.equal(brief.shareStops, 0);
    } finally {
      clearTimeout(brief.call?.deadline);
      clearTimeout(brief.call?.retry);
      clearTimeout(brief.offlineGraceTimer);
    }

    // Case 2: Extended outage (>= 5 s grace) pauses call, stops share, requires validation & explicit consent
    const extended = makeMedia();
    extended.handleOffline();
    clearTimeout(extended.offlineGraceTimer);
    extended.expireOfflineGrace();

    assert.equal(extended.call, null, 'call torn down after grace expiry');
    assert.equal(extended.shareStops, 1, 'screen share stopped after grace expiry');
    assert.equal(extended.premuted, true, 'mute state preserved');
    assert.equal(extended.interruptedCall.channel, 7);
    assert.equal(extended.interruptedCall.wasMuted, true);
    assert.equal(extended.interruptedCall.hadShare.title, 'Editor');
    assert.equal(extended.interruptedCall.validated, false);
    assert.equal(extended.joins.length, 0, 'must never auto-rejoin');

    // Rejoin refused before validation
    extended.rejoinInterrupted('muted');
    assert.equal(extended.joins.length, 0, 'rejoin must be refused before host validation');

    // Validation succeeds -> offers rejoin WITHOUT auto-joining or restarting share
    extended.handleOnlineValidated([7]);
    assert.equal(extended.interruptedCall.validated, true);
    assert.equal(extended.joins.length, 0, 'validation alone must not auto-start mic or rejoin');
    assert.equal(extended.shareStarts, 0, 'validation must never auto-restart capture');
    assert.equal(extended.stateBar.dataset.issue, 'rejoin-ready');

    // Explicit user consent: rejoin muted preserves mute state and never auto-restarts share
    extended.rejoinInterrupted('muted');
    assert.deepEqual(extended.joins, [{ channel: 7, mode: 'mic', premuted: true }]);
    assert.equal(extended.shareStarts, 0);
    assert.equal(extended.interruptedCall, null);

    // Case 3: Validation fails / room access revoked -> room intent cleared, no rejoin offered
    const revoked = makeMedia();
    revoked.handleOffline();
    clearTimeout(revoked.offlineGraceTimer);
    revoked.expireOfflineGrace();
    revoked.handleOnlineValidated([]);
    assert.equal(revoked.interruptedCall, null, 'revoked room must not offer rejoin');

    // Case 4: Unmuted call interrupted -> explicit consent distinguishes muted vs resume mic
    const unmuted = makeMedia();
    unmuted.call.muted = false;
    unmuted.handleOffline();
    clearTimeout(unmuted.offlineGraceTimer);
    unmuted.expireOfflineGrace();
    unmuted.handleOnlineValidated([7]);
    assert.equal(unmuted.joins.length, 0);
    // Reject unknown consent token
    unmuted.rejoinInterrupted('auto');
    assert.equal(unmuted.joins.length, 0);
    // Explicit consent to resume mic
    unmuted.rejoinInterrupted('mic');
    assert.deepEqual(unmuted.joins, [{ channel: 7, mode: 'mic', premuted: false }]);
    assert.equal(unmuted.shareStarts, 0);
  });
});

test('S4: 4K60 transactional hysteresis (10s hold, doubling backoff) and negotiated cap warning', async () => {
  await withFakeNavigator({ mediaDevices: { getSupportedConstraints: () => ({}) } }, async () => {
    const active = {};
    reset4k60State(active, true);
    assert.equal(step4k60Gate(active, { bwe: 20e6, rawLimit: null, now: 1_000 }), null);
    assert.equal(step4k60Gate(active, { bwe: 26e6, rawLimit: null, now: 2_000 }), 60);
    const p1 = begin4k60Transition(active, 60, 2_000);
    assert.equal(commit4k60Gate(active, p1, 2_000), true);
    assert.equal(active.promoted4k60, true);
    assert.equal(step4k60Gate(active, { bwe: 12e6, rawLimit: null, now: 4_000 }), null);
    assert.equal(step4k60Gate(active, { bwe: 12e6, rawLimit: null, now: 6_000 }), null);
    assert.equal(step4k60Gate(active, { bwe: 12e6, rawLimit: null, now: 8_000 }), null);
    assert.equal(step4k60Gate(active, { bwe: 12e6, rawLimit: null, now: 12_000 }), 30);
    const d1 = begin4k60Transition(active, 30, 12_000);
    assert.equal(commit4k60Gate(active, d1, 12_000), true);
    assert.equal(active.promoted4k60, false);
    assert.equal(step4k60Gate(active, { bwe: 28e6, rawLimit: null, now: 18_000 }), null);
    assert.equal(step4k60Gate(active, { bwe: 28e6, rawLimit: null, now: 22_000 }), 60);
    const p2 = begin4k60Transition(active, 60, 22_000);
    assert.equal(commit4k60Gate(active, p2, 22_000), true);
    step4k60Gate(active, { bwe: 12e6, rawLimit: null, now: 26_000 });
    step4k60Gate(active, { bwe: 12e6, rawLimit: null, now: 28_000 });
    assert.equal(step4k60Gate(active, { bwe: 12e6, rawLimit: null, now: 32_000 }), 30);
    const d2 = begin4k60Transition(active, 30, 32_000);
    assert.equal(commit4k60Gate(active, d2, 32_000), true);
    assert.equal(step4k60Gate(active, { bwe: 28e6, rawLimit: null, now: 45_000 }), null);
    assert.equal(step4k60Gate(active, { bwe: 28e6, rawLimit: null, now: 52_000 }), 60);

    // Negotiated cap warning in changeBrowser
    let currentParams = { encodings: [{ maxBitrate: 2_000_000, maxFramerate: 30 }], degradationPreference: 'maintain-resolution' };
    const track = { kind: 'video', readyState: 'live', label: 'Screen', applyConstraints: async () => {}, getSettings: () => ({}) };
    const sender = {
      track,
      getParameters: () => structuredClone(currentParams),
      setParameters: async (p) => { currentParams = structuredClone(p); },
    };
    const share = Object.create(ScreenShare.prototype);
    share.room = () => ({ streaming: false });
    share.memberId = () => 1;
    share.draw = () => {};
    const live = {
      channel: 1,
      track: 11,
      hw4k60: false,
      title: 'Screen',
      options: { preset: 'Custom', resolution: 720, fps: 30, bitrate: 2, codec: 'h264', audioMode: 'off', maintainFps: false },
      peer: { negotiatedVideoMaxKbps: 2000, pc: { getSenders: () => [sender] } },
      stream: { getAudioTracks: () => [], getTracks: () => [track] },
    };
    share.active = live;
    await share.changeBrowser(live, { preset: 'Custom', resolution: 720, fps: 30, bitrate: 20, codec: 'h264', audioMode: 'off', maintainFps: false }, 'quality', {}, { disabled: false });
    assert.match(live.negotiatedCapWarning, /2\.0 Mbps/);

    live.peer.negotiatedVideoMaxKbps = 100000;
    await share.changeBrowser(live, { preset: 'Custom', resolution: 720, fps: 30, bitrate: 20, codec: 'h264', audioMode: 'off', maintainFps: false }, 'quality', {}, { disabled: false });
    assert.equal(live.negotiatedCapWarning, null);
  });
});

test('a same-picture quality edit retains a proven 4K60 rate and cancelling the chooser preserves an in-flight transition', async () => {
  const mediaDevices = {getSupportedConstraints:()=>({}),getDisplayMedia:async()=>{throw Error('chooser dismissed');}};
  await withFakeNavigator({mediaDevices}, async () => {
    let params = {encodings:[{maxFramerate:60,maxBitrate:30e6}]};
    const applied = [];
    const track = {kind:'video',readyState:'live',applyConstraints:async c=>applied.push(c.frameRate.max)};
    const video = {track,getParameters:()=>structuredClone(params),setParameters:async p=>{params=p;}};
    const opts = {preset:'Custom',resolution:2160,bitrate:30,fps:60,maintainFps:true,audioMode:'off'};
    const active = {options:opts,codec:'h264',hw4k60:true,peer:{pc:{getSenders:()=>[video]}}};
    const share = Object.assign(Object.create(ScreenShare.prototype),{active,room:()=>({streaming:false})});
    reset4k60State(active,true);
    const promote = begin4k60Transition(active,60,2000);
    commit4k60Gate(active,promote,2000);
    await share.changeBrowser(active,{...opts,bitrate:25},'quality',{},{});
    assert.deepEqual(applied,[60]);
    assert.equal(params.encodings[0].maxFramerate,60);
    assert.equal(params.encodings[0].maxBitrate,25e6);
    assert.equal(active.promoted4k60,true);
    assert.equal(active.last4kSwitchAt,2000);
    const op=begin4k60Transition(active,30,15000);
    await assert.rejects(share.changeBrowser(active,{...opts},'source',{},{}),/chooser dismissed/);
    assert.equal(active.pending4kOp,op);
    assert.equal(active.fps4kGen,op.gen);
    const capped={...opts,bitrate:20,fps:120};
    await share.changeBrowser(active,capped,'quality',{},{});
    active.options=capped;
    assert.equal(active.promoted4k60,false);
    assert.equal(capped.fps,60);
    assert.equal(params.encodings[0].maxFramerate,30);
    assert.equal(step4k60Gate(active,{bwe:32e6}),null);
    assert.match(share.sharingStatus(active),/24 Mbps/);
  });
});

test('a same-size source switch keeps an active app downscale while a fresh encoder proves capacity',async()=>{
  const picture=()=>({kind:'video',readyState:'live',label:'Synthetic',getSettings:()=>({height:1440}),
    applyConstraints:async()=>{},stop(){this.readyState='ended';}});
  const old=picture(), next=picture();
  const stream={getVideoTracks:()=>[next],getAudioTracks:()=>[],getTracks:()=>[next]};
  await withFakeNavigator({mediaDevices:{getSupportedConstraints:()=>({}),getDisplayMedia:async()=>stream}},async()=>{
    let params={degradationPreference:'maintain-resolution',encodings:[{maxBitrate:18e6,maxFramerate:60,scaleResolutionDownBy:2}]};
    const video={track:old,getParameters:()=>structuredClone(params),setParameters:async p=>{params=p;},
      async replaceTrack(t){this.track=t;}};
    const options={resolution:1440,fps:60,bitrate:18,audioMode:'off',maintainFps:true};
    const active={options,peer:{pc:{getSenders:()=>[video]}},stream:{getTracks:()=>[old]}};
    const share=Object.assign(Object.create(ScreenShare.prototype),{active,room:()=>({streaming:false})});
    await share.changeBrowser(active,{...options},'source',{},{});
    assert.equal(params.encodings[0].scaleResolutionDownBy,2);
    assert.equal(params.degradationPreference,'maintain-resolution');
    assert.equal(video.track,next);
  });
});

test('a 4K cadence switch retains the H.264 starvation workaround on a fixed-size share',async()=>{
  await withFakeNavigator({mediaDevices:{getSupportedConstraints:()=>({})}},async()=>{
    let params={encodings:[{maxFramerate:30}]};
    const track={kind:'video',contentHint:'motion',applyConstraints:async()=>{}};
    const video={track,getParameters:()=>structuredClone(params),setParameters:async p=>{params=p;}};
    const active={options:{resolution:2160,maintainFps:false},codec:'h264',peer:{pc:{getSenders:()=>[video]}}};
    const share=Object.assign(Object.create(ScreenShare.prototype),{active});
    await share.setBrowserFps(active,60);
    assert.equal(params.encodings[0].maxFramerate,60);
    assert.equal(track.contentHint,'motion');
  });
});

test('changing a browser source recomputes automatic limits only on capable hosts and commits audio teardown atomically', async () => {
  for (const [sourceRate,streaming,fail,expected,ended=false] of [
    [true,true,false,21],[false,true,false,10],[true,false,false,10],
    [true,true,true,10],[true,true,true,10,true],
  ]) {
    const picture = height => ({kind:'video',readyState:'live',label:'Synthetic',
      getSettings:()=>({height,displaySurface:'monitor'}),applyConstraints:async()=>{},stop(){this.readyState='ended';}});
    const old = picture(1080), next = picture(2160);
    const sound = {kind:'audio',stop(){this.readyState='ended';}};
    const stream={getVideoTracks:()=>[next],getAudioTracks:()=>[],getTracks:()=>[next]};
    const mediaDevices={getSupportedConstraints:()=>({}),getDisplayMedia:async()=>stream};
    await withFakeNavigator({mediaDevices},async()=>{
      const options={preset:'Custom',sourceRate,resolution:2160,fps:30,bitrate:10,audioMode:'source',maintainFps:true};
      let params={encodings:[{maxBitrate:10e6,maxFramerate:30}]};
      const video={track:old,getParameters:()=>structuredClone(params),setParameters:async p=>{params=p;},
        async replaceTrack(t){this.track=t;}};
      const audio={track:sound,async replaceTrack(t){this.track=t;}};
      let retired=0;
      const active={options,peer:{pc:{getSenders:()=>[video]}},stream:{getTracks:()=>[old,sound]},
        audioPeer:{close(){retired++;}},audioSender:audio};
      const rates=[];
      const share=Object.assign(Object.create(ScreenShare.prototype),{active,room:()=>({streaming}),
        writeBrowserSettings:async (_,o)=>{
          rates.push(o.bitrate);
          if (ended) { assert.equal(audio.track,null); sound.stop(); }
          if (fail) throw Error('host refused');
        }});
      const update=share.changeBrowser(active,{...options},'source',{},{});
      if(fail) await assert.rejects(update,/host refused/); else await update;
      assert.deepEqual(rates,streaming?[sourceRate?21:10]:[]);
      assert.equal(params.encodings[0].maxBitrate,expected*1e6);
      if(!fail) {
        assert.equal(params.encodings[0].scaleResolutionDownBy,2);
        assert.equal(params.degradationPreference,'maintain-resolution');
      }
      assert.equal(video.track,fail?old:next);
      assert.equal((fail?next:old).readyState,'ended');
      const restored = fail && !ended;
      assert.equal(retired,restored?0:1);
      assert.equal(active.audioSender,restored?audio:null);
      assert.equal(audio.track,restored?sound:null);
      if (ended) assert.equal(active.options.audioMode,'off');
    });
  }
});

test('S4: stale 4K60 transition cannot clobber concurrent quality change or mutate state after stop', async () => {
  await withFakeNavigator({ mediaDevices: { getSupportedConstraints: () => ({}) } }, async () => {
    let releaseOldApply;
    const applyLog = [];
    const track = {
      kind: 'video',
      contentHint: 'detail',
      applyConstraints: (c) => {
        applyLog.push(c);
        if (applyLog.length === 1) {
          return new Promise((resolve) => { releaseOldApply = resolve; });
        }
        return Promise.resolve();
      },
    };
    let setParamsCalls = 0;
    const sender = {
      track,
      getParameters: () => ({ encodings: [{ maxFramerate: 30 }] }),
      setParameters: async () => { setParamsCalls++; },
    };
    const share = Object.create(ScreenShare.prototype);
    let draws = 0;
    share.draw = () => { draws++; };
    const active = {
      peer: { pc: { getSenders: () => [sender] } },
      options: { resolution: 2160, maintainFps: false },
    };
    share.active = active;
    reset4k60State(active, true);

    const inflight = share.apply4k60Transition(active, 60, 1_000);
    // Concurrent same-track quality change takes ownership of the track
    active.fps4kGen++;
    active.pending4kOp = null;
    track.contentHint = 'motion';
    releaseOldApply();

    assert.equal(await inflight, false);
    assert.equal(applyLog.length, 1, 'stale transition must not roll back constraints on the same track');
    assert.equal(track.contentHint, 'motion', 'stale transition must not overwrite newer contentHint');
    assert.equal(setParamsCalls, 0);
    assert.equal(draws, 0);

    // Rejecting setParameters after stop() must not warn, draw, or mutate status
    let rejectSetParams, markSetParamsStarted;
    const setParamsStarted = new Promise((resolve) => { markSetParamsStarted = resolve; });
    const stopTrack = { kind: 'video', contentHint: 'detail', applyConstraints: async () => {} };
    const stopSender = {
      track: stopTrack,
      getParameters: () => ({ encodings: [{ maxFramerate: 30 }] }),
      setParameters: () => {
        markSetParamsStarted();
        return new Promise((_, reject) => { rejectSetParams = reject; });
      },
    };
    const stopActive = {
      peer: { pc: { getSenders: () => [stopSender] } },
      options: { resolution: 2160, maintainFps: false },
      status: 'Sharing picture only',
    };
    share.active = stopActive;
    reset4k60State(stopActive, true);
    const inflightStop = share.apply4k60Transition(stopActive, 60, 2_000);
    await setParamsStarted;
    share.active = null;
    stopActive.fps4kGen++;
    rejectSetParams(Error('InvalidStateError'));
    assert.equal(await inflightStop, false);
    assert.equal(draws, 0, 'stopped share must not redraw on stale failure');
    assert.equal(stopActive.fpsWarning, null, 'stopped share must not record fpsWarning');
    assert.equal(stopActive.status, 'Sharing picture only');
  });
});

test('motion controller survives timer jitter, blocks 4K60 promotion while scaled, and recovers without media-source', async (t) => {
  // 4K60 promotion is blocked while motion downscaling is active; demotion still works
  const gated = {};
  reset4k60State(gated, true);
  assert.equal(step4k60Gate(gated, { bwe: 30e6, rawLimit: null, motionScaled: true, now: 1_000 }), null);
  assert.equal(step4k60Gate(gated, { bwe: 30e6, rawLimit: null, motionScaled: false, now: 1_000 }), 60);
  const op = begin4k60Transition(gated, 60, 1_000);
  assert.equal(commit4k60Gate(gated, op, 1_000), true);
  step4k60Gate(gated, { bwe: 10e6, rawLimit: null, motionScaled: true, now: 12_000 });
  step4k60Gate(gated, { bwe: 10e6, rawLimit: null, motionScaled: true, now: 14_000 });
  assert.equal(step4k60Gate(gated, { bwe: 10e6, rawLimit: null, motionScaled: true, now: 16_000 }), 30);

  // Jittered 2.5 s samples (e.g. background tab / CPU load) must not wipe motion streaks
  const nativeInterval = globalThis.setInterval;
  let sample;
  globalThis.setInterval = (fn) => { sample = fn; };
  t.after(() => { globalThis.setInterval = nativeInterval; });
  let scale = 1, ts = 0, frames = 0, srcFrames = 0, includeSource = true;
  const sender = {
    track: { kind: 'video', getSettings: () => ({ height: 720 }) },
    getParameters: () => ({ encodings: [{ scaleResolutionDownBy: scale, maxFramerate: 30 }] }),
    setParameters: async (p) => { scale = p.encodings[0].scaleResolutionDownBy; },
  };
  const pc = {
    getSenders: () => [sender],
    getStats: async () => {
      const m = new Map([
        ['video', { id: 'video', kind: 'video', type: 'outbound-rtp', timestamp: ts, framesEncoded: frames, bytesSent: frames * 500, mediaSourceId: 'source' }],
      ]);
      if (includeSource) m.set('source', { id: 'source', kind: 'video', type: 'media-source', timestamp: ts, frames: srcFrames, height: 720 });
      return m;
    },
  };
  const share = Object.create(ScreenShare.prototype);
  share.draw = () => {};
  share.active = { peer: { pc }, options: { fps: 30, maintainFps: true } };
  share.watchQuality(share.active);
  // Baseline sample
  ts = 1000; frames = 30; srcFrames = 30;
  await sample();
  assert.equal(scale, 1);
  // Two consecutive starved 2.5 s samples -> scale steps to 2
  ts += 2500; frames += 5; srcFrames += 75;
  await sample();
  assert.equal(scale, 1);
  ts += 2500; frames += 5; srcFrames += 75;
  await sample();
  assert.equal(scale, 2, '2.5 s jittered starved samples must still step down scale');

  // Even if media-source disappears while downscaled, healthy encoded FPS still recovers scale to 1
  includeSource = false;
  for (let i = 0; i < 3; i++) {
    ts += 1000; frames += 28;
    await sample();
  }
  assert.equal(scale, 1, 'downscaled share must still recover when media-source stats are missing');
});

test('S1: sender watchQuality reports honest 0 fps on stall, resets on reconfigure, and guards null ceilings', async (t) => {
  // sendMetrics must not coerce null ceilings < host_grant_kbps into false labels
  const mText = sendMetrics({
    metrics: {
      codec: 'av1', height: 1440, width: 2560, fps: 60, mbps: 12.0,
      host_grant_kbps: 15000, viewer_ceiling_kbps: null, uplink_ceiling_kbps: null, effective_kbps: null,
    },
  }, true);
  assert.doesNotMatch(mText, /Viewer bandwidth|Upload bandwidth/);

  const nativeInterval = globalThis.setInterval;
  let sample;
  globalThis.setInterval = (fn) => { sample = fn; };
  t.after(() => { globalThis.setInterval = nativeInterval; });
  let ts = 1000, frames = 30, bytes = 50_000, reason = 'none', releaseStats = null;
  const pc = {
    getSenders: () => [{ track: { kind: 'video' }, getParameters: () => ({ encodings: [{ maxFramerate: 30 }] }) }],
    getStats: async () => {
      if (releaseStats) await releaseStats;
      return new Map([
        ['video', {
          id: 'video', kind: 'video', type: 'outbound-rtp', timestamp: ts,
          framesEncoded: frames, bytesSent: bytes, framesPerSecond: 30,
          frameWidth: 1280, frameHeight: 720, qualityLimitationReason: reason,
        }],
        ['pair', { id: 'pair', type: 'candidate-pair', selected: true, state: 'succeeded', availableOutgoingBitrate: 12_000_000, currentRoundTripTime: 0.02 }],
      ]);
    },
  };
  const share = Object.create(ScreenShare.prototype);
  share.draw = () => {};
  const active = { peer: { pc }, codec: 'h264', fps4kGen: 1, options: { fps: 30, maintainFps: false } };
  share.active = active;
  share.watchQuality(active);

  // Baseline at 30 fps
  await sample();
  assert.equal(active.metrics.fps, 30);
  assert.match(active.diagnostics, /BWE 12\.0 Mbps/, 'candidate-pair fallback must populate BWE without transportId');

  // Encoder stalls (framesEncoded flat) while browser leaves outbound.framesPerSecond stuck at 30
  for (let i = 0; i < 3; i++) {
    ts += 1000;
    await sample();
  }
  assert.equal(active.metrics.fps, 0, 'stale outbound.framesPerSecond must not mask 0 encoded frames');
  assert.match(active.statsSummary, /720p0/);

  // 4 consecutive cpu samples raise active.limit, then reconfigure resets stale limitStreak & active.limit
  reason = 'cpu';
  for (let i = 0; i < 4; i++) { ts += 1000; frames += 20; bytes += 20_000; await sample(); }
  assert.equal(active.limit, 'cpu');
  active.fps4kGen++;
  reason = 'none';
  ts += 1000; frames += 30; bytes += 30_000;
  await sample();
  assert.equal(active.limit, null, 'reconfigure must clear stale limit streak');

  // Overlapping tick while getStats is in flight is skipped rather than racing
  let resolveGate;
  releaseStats = new Promise((r) => { resolveGate = r; });
  ts += 1000; frames += 30; bytes += 30_000;
  const first = sample();
  ts += 1000; frames += 30; bytes += 30_000;
  const overlapped = sample();
  await overlapped;
  resolveGate();
  releaseStats = null;
  await first;
  assert.equal(active.metrics.fps, 30);
});

test('S1: receiver ignores duplicate cached timestamps and avoids false presentation stalls on unhide/static wake-up', async () => {
  const { recordReceiverSample } = await import('../src/browser/streaming.mjs');
  await withFakeDocument(async (doc) => {
    const view = {
      connected: true,
      vfcSupported: true,
      lastPresentedAt: 1000,
      video: { paused: false, videoWidth: 1280, videoHeight: 720 },
      figure: { hidden: false },
      track: { format: { fps: 30 }, codec: 'h264' },
    };
    const stat = {
      id: 'v1', type: 'inbound-rtp', kind: 'video', timestamp: 1000,
      bytesReceived: 50_000, framesDecoded: 30, framesPerSecond: 30, packetsReceived: 100, packetsLost: 0,
    };
    const report = new Map([['v1', stat]]);
    recordReceiverSample(view, report, { blocked: false, wallNow: 1000 });
    Object.assign(stat, { timestamp: 2000, bytesReceived: 150_000, framesDecoded: 60 });
    view.lastPresentedAt = 2000;
    recordReceiverSample(view, report, { blocked: false, wallNow: 2000 });
    const prevMbps = view.stats.mbps;
    const prevTraceLen = view.trace.length;
    assert.ok(prevMbps > 0);

    // Duplicate cached timestamp must not wipe mbps or push a zero-dt trace entry
    recordReceiverSample(view, report, { blocked: false, wallNow: 2020 });
    assert.equal(view.stats.mbps, prevMbps);
    assert.equal(view.trace.length, prevTraceLen);

    // Tab hidden for 10 s: rVFC suspends so lastPresentedAt stays at 2000
    doc.hidden = true;
    Object.assign(stat, { timestamp: 5000, bytesReceived: 250_000, framesDecoded: 150 });
    recordReceiverSample(view, report, { blocked: false, wallNow: 5000 });
    assert.equal(view.stats.playbackState, 'hidden');

    // User returns to tab at t=12000 before next vsync rVFC: must NOT false-alarm presentation stall
    doc.hidden = false;
    Object.assign(stat, { timestamp: 12000, bytesReceived: 350_000, framesDecoded: 180 });
    recordReceiverSample(view, report, { blocked: false, wallNow: 12000 });
    assert.equal(view.stats.sustainedFreeze, false, 'returning from hidden tab must not false-alarm presentStall');
    assert.equal(view.stats.playbackState, 'active');

    // If presentation stays broken for >= 2 s after returning, real presentStall DOES trigger
    Object.assign(stat, { timestamp: 14000, bytesReceived: 450_000, framesDecoded: 240 });
    recordReceiverSample(view, report, { blocked: false, wallNow: 14000 });
    assert.equal(view.stats.sustainedFreeze, true);
    assert.match(view.stats.limitingReason, /presentation/i);

    // The decoder also stalls. This cannot count as a presentation recovery.
    stat.timestamp = 14750;
    recordReceiverSample(view, report, { blocked: false, wallNow: 14750 });
    assert.equal(view.stats.playbackState, 'stalled');
    assert.match(view.stats.limitingReason, /presentation/i);

    // Fresh presentation clears stall; then 5 s static screen followed by 1 frame must not false-alarm
    view.lastPresentedAt = 15000;
    Object.assign(stat, { timestamp: 15000, bytesReceived: 460_000, framesDecoded: 241 });
    recordReceiverSample(view, report, { blocked: false, wallNow: 15000 });
    assert.equal(view.stats.sustainedFreeze, false);

    Object.assign(stat, { timestamp: 20000, bytesReceived: 460_000, framesDecoded: 241, framesPerSecond: 0 });
    recordReceiverSample(view, report, { blocked: false, wallNow: 20000 });
    assert.equal(view.stats.playbackState, 'waiting');

    Object.assign(stat, { timestamp: 21000, bytesReceived: 465_000, framesDecoded: 242, framesPerSecond: 1 });
    recordReceiverSample(view, report, { blocked: false, wallNow: 21000 });
    assert.equal(view.stats.sustainedFreeze, false, 'first frame after static screen must not false-alarm presentStall');

    // Overlapping sampleView calls on the same pc are suppressed
    const receiver = makeMockReceiver();
    let releaseGetStats, getStatsCalls = 0;
    const asyncView = makeMockView(new Map(), {
      peer: {
        pc: {
          getStats: () => {
            getStatsCalls++;
            return new Promise((resolve) => { releaseGetStats = () => resolve(new Map()); });
          },
        },
      },
    });
    receiver.watching.set(asyncView.key, asyncView);
    const p1 = receiver.sampleView(asyncView);
    const p2 = receiver.sampleView(asyncView);
    await p2;
    assert.equal(getStatsCalls, 1, 'overlapping sampleView on same pc must be skipped');
    releaseGetStats();
    await p1;
  });
});

test('S5: reconnect races handle repeated outages, brief revoked access, connecting calls, and partial leave', async () => {
  await withFakeDocument(async () => {
    const makeMedia = () => {
      const m = Object.create(RoomMedia.prototype);
      m.store = { host: async () => ({ tracks: [] }) };
      m.memberId = 1;
      m.rooms = new Map([[7, { channel: 7, name: 'Lounge', unavailable: false, occupants: [1], tracks: [] }]]);
      m.watching = new Map();
      m.selectedRoom = 7;
      m.hostDown = false;
      m.networkOffline = false;
      m.offlineGraceTimer = null;
      m.offlineGraceMs = 5000;
      m.interruptedCall = null;
      m.premuted = false;
      m.deafened = false;
      m.stateBar = makeElement('div');
      m.voiceBar = makeElement('div');
      m.stage = makeElement('section');
      m.callDock = makeElement('div');
      m.joinArea = makeElement('div');
      m.tiles = makeElement('div');
      m.viewerBar = makeElement('div');
      m.notice = makeElement('p');
      m.outputs = makeElement('div');
      m.mount = makeElement('div');
      m.focusFirst = () => false;
      m.rescueFocus = () => {};
      m.blocked = new Set();
      m.memberPipes = new Map();
      m.announce = () => {};
      m.redraw = () => { m.drawIssue(); };
      m.drawStage = () => { m.drawIssue(); };
      m.paintStatus = () => {};
      m.stopSpeakingMonitor = () => {};
      m.stopPreview = () => {};
      m.onStateChange = () => {};
      m.onRoomChange = () => {};
      m.shareStops = 0;
      m.screenShare = {
        active: { channel: 7, title: 'Editor', live: true },
        stop: () => { m.shareStops++; m.screenShare.active = null; },
        bindDock: () => {},
      };
      m.call = {
        channel: 7,
        name: 'Lounge',
        connected: true,
        listening: false,
        muted: false,
        publisher: { close() {} },
        publisherUp: true,
        net: '',
        attempt: 0,
        life: new AbortController(),
        settled: { done: () => {} },
        listeners: new Map(),
      };
      return m;
    };

    // 1. Second offline outage while rejoin-ready must revoke validated flag & hide active rejoin prompt
    const repeat = makeMedia();
    repeat.handleOffline();
    clearTimeout(repeat.offlineGraceTimer);
    repeat.expireOfflineGrace();
    repeat.handleOnlineValidated([7]);
    assert.equal(repeat.interruptedCall.validated, true);
    assert.equal(repeat.stateBar.dataset.issue, 'rejoin-ready');
    repeat.handleOffline();
    assert.equal(repeat.interruptedCall.validated, false, 'second offline must unvalidate pending rejoin');
    assert.equal(repeat.stateBar.dataset.issue, 'offline-paused');
    assert.equal(repeat.voiceBar.querySelector('.rejoin-card'), null);

    // 2. Brief offline blip with revoked access must tear down call & share instead of reconnecting
    const briefRevoked = makeMedia();
    try {
      let reconnects = 0;
      briefRevoked.reconnect = () => { reconnects++; };
      briefRevoked.handleOffline();
      briefRevoked.handleOnlineValidated([]);
      assert.equal(reconnects, 0, 'revoked room must never reconnect after brief blip');
      assert.equal(briefRevoked.call, null);
      assert.equal(briefRevoked.shareStops, 1);
    } finally {
      clearTimeout(briefRevoked.offlineGraceTimer);
    }

    // 3. Connecting call with deferred publish resumes on online validation, and offline blocks syncMics/publish
    const connecting = makeMedia();
    try {
      let presenceCalls = 0, reconnects = 0;
      connecting.store = { host: async () => { presenceCalls++; return { tracks: [] }; } };
      connecting.call.connected = false;
      connecting.call.publisher = null;
      connecting.call.publisherUp = false;
      connecting.call.net = 'connecting';
      connecting.handleOffline();
      await connecting.publish(connecting.call);
      connecting.syncMics(connecting.rooms.get(7));
      assert.equal(presenceCalls, 0, 'publish must not call host while offline');
      connecting.reconnect = () => { reconnects++; };
      connecting.handleOnlineValidated([7]);
      assert.equal(reconnects, 1, 'connecting call without publisher must resume on online validation');
    } finally {
      clearTimeout(connecting.offlineGraceTimer);
    }

    // 4. Manual endCall during offline grace keeps timer armed when watched streams remain
    const partial = makeMedia();
    try {
      const stoppedWatches = [];
      partial.watching.set('7/9/1/2', { key: '7/9/1/2', channel: 7 });
      partial.stopWatch = (k) => { stoppedWatches.push(k); partial.watching.delete(k); };
      partial.handleOffline();
      assert.ok(partial.offlineGraceTimer);
      partial.endCall();
      assert.equal(partial.call, null);
      assert.ok(partial.offlineGraceTimer, 'grace timer must remain armed for remaining watches');
      clearTimeout(partial.offlineGraceTimer);
      partial.expireOfflineGrace();
      assert.deepEqual(stoppedWatches, ['7/9/1/2']);
      assert.equal(partial.interruptedCall, null, 'explicit leave must not create interruptedCall');
    } finally {
      clearTimeout(partial.offlineGraceTimer);
    }
  });
});

test('offline grace preserves Stop, but a delayed picker cannot restart a share', async () => {
  const button = makeElement('button');
  button.dataset.action = 'share-screen';
  const share = Object.assign(Object.create(ScreenShare.prototype), {
    nativeAvailable: true, preferences: {}, caps: {}, active: {channel: 8},
    draw() { this.updateControl(8, button); },
  });
  share.setNetworkOffline(true);
  assert.equal(button.disabled, false);
  share.active = null;
  share.draw();
  assert.equal(button.disabled, true);
  assert.equal(await share.begin(8, button), false);
  await share.start(8, {source: {}}, button);
  assert.equal(share.active, null);
  share.setNetworkOffline(false);
  assert.equal(button.disabled, false);
});

test('browser pixel scoring keeps missing frames in the deadline and rejects clock and identity errors', async () => {
  const { scorePixels } = await import('./browser/three-shares.mjs');
  const presents = Array.from({ length: 23 }, (_, id) => [id, 1000000 + id * 50000]);
  const trace = presents.slice(0, 20).map(([id]) => [0xa10000 + id, 1000 + id * 50 + 74]);
  const score = data => scorePixels(21, presents, data, 1000, 2075);
  assert.equal(score(trace).eligible, 20);
  assert.equal(score(trace).p95Us, 75000);
  assert.equal(score(trace.slice(1)).pass, true);
  assert.equal(score(trace.slice(2)).p95Us, null);
  assert.equal(score(trace.slice(2)).pass, false);
  assert.equal(score([trace[0], ...trace]).duplicates, 1);
  assert.equal(score([[0xa20000, 1040], ...trace]).pass, false);
  assert.equal(score([[0xa10002, 1040], ...trace]).reversed, 1);
  assert.equal(score([[-1, 1040], ...trace]).pass, false);
  assert.equal(scorePixels(21, presents.slice(0, 20), trace, 1000, 2075).pass, false);
  const disordered = [...presents];
  [disordered[5], disordered[6]] = [disordered[6], disordered[5]];
  assert.equal(scorePixels(21, disordered, trace, 1000, 2075).complete, false);
  const stale = [...presents];
  stale[6] = [6, presents[5][1]];
  assert.equal(scorePixels(21, stale, trace, 1000, 2075).complete, false);
});

test('replay aligns renderer time conservatively and rejects an unbounded local round trip', async () => {
  const { rendererClock, replayOrigin } = await import('./browser/three-shares.mjs');
  // A read late in a millisecond must not credit an early observation.
  const offset = replayOrigin(() => 123.75, () => Math.floor(1023.99));
  assert.equal(123.75 + offset, 1024);
  let monotonic = 1000;
  const now = () => monotonic;
  const probe = (delays) => ({
    async evaluate() {
      const dt = delays.shift() ?? 10;
      monotonic += dt;
      return monotonic - 900 - dt / 2;
    },
  });
  assert.deepEqual(await rendererClock(probe([5, 1, 0.5, 2, 4, 3]), now), { offsetMs: 900.25, rttMs: 0.5 });
  await assert.rejects(rendererClock(probe([]), now), /align local renderer/);
});

test('replay counts every scheduled tick and checks RTP source identity', async () => {
  const { scoreReplay } = await import('./browser/three-shares.mjs');
  const trace = Array.from({ length: 60 }, (_, i) => [21 + 1500 * i, 1040 + Math.floor(i * 1000 / 60)]);
  const score = data => scoreReplay(21, 1000000, data, 1000, 2075);
  assert.equal(score(trace).eligible, 60);
  assert.equal(score(trace.slice(3)).pass, true);
  assert.equal(score(trace.slice(4)).pass, false);
  assert.equal(score([[22, 1040], ...trace]).foreign, 1);
  assert.equal(score([trace[0], ...trace]).duplicates, 1);
  assert.equal(score([[1521, 1000], ...trace]).reversed, 1);
  assert.equal(score([[-1, 1030], ...trace]).unreadable, 1);
  assert.throws(() => scoreReplay(21, null, [], 1000, 2075));
});

test('decoded replay trace closes each frame and cannot supply missing presentation times', async () => {
  const { scoreReplay } = await import('./browser/three-shares.mjs');
  const html = fs.readFileSync('scripts/browser/fixture.html', 'utf8');
  const code = html.slice(html.indexOf('async function traceDecoded('), html.indexOf('function attachRemoteTrack('));
  for (const metadata of [true, false]) {
    let closed = 0, cancelled = 0, released = 0, tick = 0;
    const reader = {
      async read() {
        if (tick >= 60) return { done: true };
        const stamp = 21 + 1500 * tick++;
        return { done: false, value: {
          metadata: metadata ? () => ({ rtpTimestamp: stamp }) : undefined,
          close: () => { closed++; },
        } };
      },
      async cancel() { cancelled++; },
      releaseLock() { released++; },
    };
    const trace = vm.runInNewContext(code + '\ntraceDecoded', {
      MediaStreamTrackProcessor: class { readable = { getReader: () => reader }; },
    });
    const entry = { rtpTrace: [] };
    await trace(entry, {}, () => 1020 + Math.floor((tick - 1) * 1000 / 60));
    assert.equal(entry.decoded.error, metadata ? null : 'missing RTP metadata');
    assert.equal(scoreReplay(21, 1000000, entry.decoded.frames, 1000, 2075).pass, metadata);
    assert.equal(scoreReplay(21, 1000000, entry.rtpTrace, 1000, 2075).pass, false);
    assert.equal(closed, metadata ? 60 : 1);
    assert.equal(cancelled, 1);
    assert.equal(released, 1);
    assert.equal(entry.decodedReader, null);
  }
});

test('short video playout needs measured low jitter, low RTT and zero recent loss', async () => {
  const { updateVideoPlayout } = await import('../src/browser/streaming.mjs');
  const receiver = { jitterBufferTarget: 50, playoutDelayHint: 0.05 };
  const clean = { playbackState: 'active', recentLoss: 0, rtt: 5, jitterMs: 4 };
  const view = { videoReceiver: receiver, stats: clean };
  for (const bad of [{ rtt: null }, { jitterMs: null }, { recentLoss: null },
                     { rtt: 36 }, { jitterMs: 20 }, { recentLoss: 0.1 }, { playbackState: 'stalled' }]) {
    view.stats = clean;
    updateVideoPlayout(view);
    assert.equal(receiver.jitterBufferTarget, 25);
    assert.equal(receiver.playoutDelayHint, 0.025);
    view.stats = { ...clean, rtt: 15, jitterMs: 9 };
    updateVideoPlayout(view);
    assert.equal(receiver.jitterBufferTarget, 25, 'hold in the hysteresis band');
    view.stats = { ...clean, ...bad };
    updateVideoPlayout(view);
    assert.equal(receiver.jitterBufferTarget, 50);
    assert.equal(receiver.playoutDelayHint, 0.05);
    view.stats = { ...clean, rtt: 15, jitterMs: 9 };
    updateVideoPlayout(view);
    assert.equal(receiver.jitterBufferTarget, 50);
  }
  assert.doesNotThrow(() => updateVideoPlayout({ stats: clean, videoReceiver: {
    set jitterBufferTarget(ms) { throw new Error('unsupported'); }
  } }));
});

test('moderate RTT needs two healthy video samples before shorter playout', async () => {
  const { updateVideoPlayout } = await import('../src/browser/streaming.mjs');
  const good = { dtMs: 1000, received: 900, decoded: 60, lost: 0, freezes: 0 };
  const stats = { playbackState: 'active', recentLoss: 0, rtt: 48, jitterMs: 4 };
  for (const bad of [{ lost: 1 }, { received: 0 }, { decoded: 0 }, { freezes: 1 }, { dtMs: 3000 }]) {
    const view = { videoReceiver: { jitterBufferTarget: 50 }, sampleWindow: [good], stats };
    const check = (expected) => {
      updateVideoPlayout(view);
      assert.equal(view.videoReceiver.jitterBufferTarget, expected);
    };
    check(50);
    view.sampleWindow.push(good);
    check(25);
    view.stats = { ...stats, rtt: 65, jitterMs: 7 };
    check(25);
    view.sampleWindow.push({ ...good, ...bad });
    check(50);
    view.sampleWindow = [good, good];
    check(50);
    for (const unsafe of [{ rtt: 80 }, { rtt: null }, { jitterMs: 14 }, { recentLoss: 1 }, { playbackState: 'stalled' }]) {
      view.stats = stats;
      check(25);
      view.stats = { ...stats, ...unsafe };
      check(50);
    }
    const loss = { ...good, lost: 100 };
    view.stats = { ...stats, recentLoss: 2 };
    view.sampleWindow = [loss, good];
    check(50);
    view.sampleWindow.push(good);
    check(25);
    view.sampleWindow.unshift(loss);
    check(50);
  }
});

test('playout can start tight on measured cadence and stay tight through one repaired interval', async () => {
  const { updateVideoPlayout } = await import('../src/browser/streaming.mjs');
  const good = { dtMs: 1000, received: 900, decoded: 58, dropped: 0, lost: 0, freezes: 0 };
  const loss = { ...good, lost: 80 };
  function target(samples, previous, stats) {
    const view = { videoReceiver: { jitterBufferTarget: previous }, playoutMs: previous,
      stats: { playbackState: 'active', recentLoss: samples.includes(loss) ? 1.6 : 0,
        dropped: 0, recentDropped: 0, rtt: 48, jitterMs: 3, ...stats },
      sampleWindow: samples };
    updateVideoPlayout(view);
    return view.videoReceiver.jitterBufferTarget;
  }
  assert.equal(target([good], 50), 25);
  for (const patch of [{ rtt: 62 }, { dropped: null }, { jitterMs: 5 }, { recentLoss: 1 }]) {
    assert.equal(target([good], 50, patch), 50);
  }
  assert.equal(target([{ ...good, decoded: 20 }], 50), 50);
  assert.equal(target([good, good, loss], 25), 25);
  assert.equal(target([good, good, loss], 50), 50);
  assert.equal(target([loss, good, loss], 25), 50);
  assert.equal(target([good, good, loss], 25, { recentDropped: 1 }), 50);
  assert.equal(target([good, good, loss], 25, { playbackState: 'stalled' }), 50);
});

test('a short path with packet jitter needs continuous decoded video and zero drops', async () => {
  const { updateVideoPlayout } = await import('../src/browser/streaming.mjs');
  const good = { dtMs: 1000, received: 500, decoded: 59, lost: 0, freezes: 0, dropped: 0 };
  const stats = { playbackState: 'active', recentLoss: 0, dropped: 3, rtt: 28, jitterMs: 10 };
  const view = { videoReceiver: { jitterBufferTarget: 50 } };
  function target(changes, sample = {}) {
    view.stats = { ...stats, ...changes };
    view.sampleWindow = [{ ...good, ...sample }, good];
    updateVideoPlayout(view);
    return view.videoReceiver.jitterBufferTarget;
  }
  assert.equal(target({}), 25);
  assert.equal(target({ jitterMs: 12, rtt: 42 }), 25);
  assert.equal(target({ jitterMs: 13 }), 50);
  assert.equal(target({ dropped: null }), 50);
  assert.equal(target({}, { decoded: 22 }), 50);
  assert.equal(target({}, { decoded: 23 }), 25);
  assert.equal(target({}, { decoded: 24, dtMs: 1010 }), 25);
  assert.equal(target({}, { dropped: 1 }), 50);
  assert.equal(target({ recentLoss: 0.1 }), 50);
  assert.equal(target({ rtt: 44 }), 50);
  const loss = { ...good, lost: 100 };
  view.stats = { ...stats, rtt: 46, jitterMs: 3, recentLoss: 1.7 };
  for (const [samples, expected] of [
    [[good, loss], 50], [[loss, good], 25],
    [[loss, { ...good, dropped: 1 }], 50], [[loss, loss, good], 50],
  ]) {
    view.sampleWindow = samples;
    updateVideoPlayout(view);
    assert.equal(view.videoReceiver.jitterBufferTarget, expected);
  }
});

test('S5: offline blocks beginCall/watch/toggleGame, preserves grace timer, and clears stale rejoin card on room switch & reset', async () => {
  await withFakeDocument(async () => {
    const makeMedia = () => {
      const m = Object.create(RoomMedia.prototype);
      m.store = { host: async () => ({ tracks: [] }) };
      m.memberId = 1;
      m.rooms = new Map([
        [7, { channel: 7, name: 'Lounge', unavailable: false, occupants: [1], controls: makeElement('div'), tracks: [{ kind: 'video', track: 10, generation: 1, member_id: 2, codec: 'vp8' }] }],
        [8, { channel: 8, name: 'Gaming', unavailable: false, occupants: [], controls: makeElement('div'), tracks: [] }],
      ]);
      m.watching = new Map();
      m.selectedRoom = 7;
      m.hostDown = false;
      m.networkOffline = false;
      m.offlineGraceTimer = null;
      m.offlineGraceMs = 5000;
      m.interruptedCall = null;
      m.premuted = false;
      m.deafened = false;
      m.life = new AbortController();
      m.stateBar = makeElement('div');
      m.voiceBar = makeElement('div');
      m.stage = makeElement('section');
      m.callDock = makeElement('div');
      m.joinArea = makeElement('div');
      m.tiles = makeElement('div');
      m.viewerBar = makeElement('div');
      m.notice = makeElement('p');
      m.outputs = makeElement('div');
      m.mount = makeElement('div');
      m.focusFirst = () => false;
      m.rescueFocus = () => {};
      m.blocked = new Set();
      m.memberPipes = new Map();
      m.announcements = [];
      m.announce = (msg) => m.announcements.push(msg);
      m.redraw = () => { m.drawIssue(); };
      m.drawStage = () => { m.drawIssue(); };
      m.paintStatus = () => {};
      // W238: beginCall draws the call card at once. The card is not under test
      // and its mixer reads settings fields this fake document lacks.
      m.drawCall = () => {};
      m.syncMics = () => {};
      m.stopSpeakingMonitor = () => {};
      m.stopPreview = () => {};
      m.onStateChange = () => {};
      m.onRoomChange = () => {};
      m.shareOfflineStates = [];
      m.screenShare = {
        active: null,
        stop: () => {},
        bindDock: () => {},
        setNetworkOffline: (v) => m.shareOfflineStates.push(v),
      };
      m.call = {
        channel: 7,
        name: 'Lounge',
        connected: true,
        listening: false,
        muted: false,
        publisher: { close() {} },
        publisherUp: true,
        net: '',
        attempt: 0,
        life: new AbortController(),
        settled: { done: () => {} },
        listeners: new Map(),
      };
      return m;
    };

    const m = makeMedia();
    let captureCalls = 0;
    m.capture = () => { captureCalls++; };
    try {
      m.handleOffline();
      const armedTimer = m.offlineGraceTimer;
      assert.ok(armedTimer);

      // Joining, watching, or enabling game audio while offline must be rejected without touching grace timer
      assert.equal(await m.beginCall(8, 'mic'), false);
      assert.equal(captureCalls, 0, 'beginCall must not open mic while offline');
      assert.equal(m.offlineGraceTimer, armedTimer, 'rejected offline beginCall must preserve grace timer');
      assert.equal(m.call.channel, 7, 'rejected offline beginCall must keep existing call');
      assert.equal(await m.watch(7, m.rooms.get(7).tracks[0]), false, 'watch must refuse while offline');

      const fakeView = { key: '7/10/1/2', channel: 7, gameTrack: { kind: 'audio', track: 11, generation: 1, member_id: 2, codec: 'opus' } };
      m.watching.set(fakeView.key, fakeView);
      m.toggleGame(fakeView);
      assert.equal(m.game, undefined, 'toggleGame must not open peer while offline');
      m.watching.clear();

      // Expire grace and validate online -> rejoin card appears and survives periodic re-validation untouched
      clearTimeout(m.offlineGraceTimer);
      m.expireOfflineGrace();
      m.handleOnlineValidated([7, 8]);
      const card = m.voiceBar.querySelector('.rejoin-card');
      assert.ok(card, 'validated interrupted call renders rejoin card');
      const announceCount = m.announcements.length;
      m.handleOnlineValidated([7, 8]);
      assert.equal(m.voiceBar.querySelector('.rejoin-card'), card, 'periodic refresh must not recreate validated rejoin card');
      assert.equal(m.announcements.length, announceCount, 'periodic refresh must not re-announce validated rejoin');

      // Switching to another room via beginCall clears stale rejoin card immediately even while capture is pending
      m.beginCall(8, 'mic');
      assert.equal(captureCalls, 1);
      assert.equal(m.voiceBar.querySelector('.rejoin-card'), null, 'joining another room must clear stale rejoin card immediately');
      assert.equal(m.interruptedCall, null);

      // Revoked connect_voice permission (joinBlocked) during validation clears interruptedCall
      m.endCall();
      m.interruptedCall = { channel: 7, name: 'Lounge', wasListening: false, wasMuted: false, validated: false };
      m.joinBlocked = (ch) => (ch === 7 ? 'No connect permission' : null);
      m.handleOnlineValidated([7, 8]);
      assert.equal(m.interruptedCall, null, 'joinBlocked room must not offer rejoin');
      assert.equal(m.voiceBar.querySelector('.rejoin-card'), null);

      // reset() clears hostDown, notifies screenShare offline=false, and removes any rejoin card
      m.joinBlocked = null;
      m.interruptedCall = { channel: 7, name: 'Lounge', wasListening: false, wasMuted: false, validated: false };
      m.handleOnlineValidated([7, 8]);
      assert.ok(m.voiceBar.querySelector('.rejoin-card'));
      m.hostDown = true;
      m.networkOffline = true;
      m.reset();
      assert.equal(m.hostDown, false);
      assert.equal(m.networkOffline, false);
      assert.equal(m.shareOfflineStates.at(-1), false);
      assert.equal(m.voiceBar.querySelector('.rejoin-card'), null, 'reset() must remove rejoin card');
    } finally {
      clearTimeout(m.offlineGraceTimer);
      clearTimeout(m.call?.deadline);
      clearTimeout(m.call?.retry);
    }
  });
});

test('S5: brief offline recovery resumes listening calls, flushes deferred mute, and guards stale reconnect/listener timers', async (t) => {
  await withFakeDocument(async () => {
    const muteWrites = [];
    const presenceResolvers = [];
    const m = Object.create(RoomMedia.prototype);
    m.store = {
      host: (area, payload) => {
        if (area === 'voice_preview' && payload.op === 'set_muted') {
          muteWrites.push(payload.muted);
          return Promise.resolve({});
        }
        if (area === 'presence') {
          return new Promise((resolve, reject) => presenceResolvers.push({ resolve, reject }));
        }
        return Promise.resolve({ tracks: [] });
      },
    };
    m.memberId = 1;
    m.clientId = () => 'client-1';
    m.rooms = new Map([
      [7, { channel: 7, name: 'Lounge', unavailable: false, occupants: [1], tracks: [], preview: { members: [{ member_id: 1, occupancy: 42 }] } }],
    ]);
    m.watching = new Map();
    m.selectedRoom = 7;
    m.hostDown = false;
    m.networkOffline = false;
    m.offlineGraceTimer = null;
    m.offlineGraceMs = 5000;
    m.interruptedCall = null;
    m.premuted = false;
    m.deafened = false;
    m.stateBar = makeElement('div');
    m.voiceBar = makeElement('div');
    m.stage = makeElement('section');
    m.callDock = makeElement('div');
    m.joinArea = makeElement('div');
    m.tiles = makeElement('div');
    m.viewerBar = makeElement('div');
    m.notice = makeElement('p');
    m.outputs = makeElement('div');
    m.mount = makeElement('div');
    m.blocked = new Set();
    m.memberPipes = new Map();
    m.announce = () => {};
    m.redraw = () => { m.drawIssue(); };
    m.paintStatus = () => {};
    m.onStateChange = () => {};
    m.onRoomChange = () => {};
    let syncMicsCount = 0;
    m.syncMics = () => { syncMicsCount++; };
    m.call = {
      channel: 7,
      name: 'Lounge',
      connected: true,
      listening: true,
      muted: false,
      publisher: null,
      publisherUp: false,
      net: 'connecting',
      attempt: 0,
      hostOk: true,
      life: new AbortController(),
      settled: { done: () => {} },
      listeners: new Map(),
    };

    try {
      // 1. Offline blocks publishMuteState and stops mediaFailed from burning attempt budget
      m.handleOffline();
      await m.publishMuteState();
      assert.equal(muteWrites.length, 0, 'publishMuteState must not send while offline');
      m.mediaFailed(m.call, Error('The media connection was lost.'));
      assert.equal(m.call.attempt, 0, 'mediaFailed while offline must not burn retry attempts');

      // 2. Listening-only call in connecting state resumes via reconnect + flushes deferred mute on online validation
      m.call.net = 'connecting';
      m.handleOnlineValidated([7]);
      assert.equal(syncMicsCount, 1, 'listening-only connecting call must syncMics on recovery');
      await Promise.resolve();
      assert.deepEqual(muteWrites, [true], 'deferred mute state must flush after online validation');

      // 3. Stale reconnect presence rejection cannot overwrite hostOk after a newer reconnect succeeded
      m.reconnect(m.call);
      assert.equal(presenceResolvers.length, 2);
      presenceResolvers[1].resolve({ tracks: [] });
      await Promise.resolve();
      assert.equal(m.call.hostOk, true);
      presenceResolvers[0].reject(Error('stale timeout'));
      await Promise.resolve();
      assert.equal(m.call.hostOk, true, 'stale presence rejection must not mark recovered host down');
    } finally {
      clearTimeout(m.offlineGraceTimer);
      clearTimeout(m.call?.deadline);
      clearTimeout(m.call?.retry);
    }

    // 4. Stale listener failure 1.5s timer is cleared on retryNow/failCall/endCall
    const realSetTimeout = globalThis.setTimeout;
    const realClearTimeout = globalThis.clearTimeout;
    const scheduled = new Map();
    let nextId = 1;
    globalThis.setTimeout = (fn, ms) => {
      const id = nextId++;
      scheduled.set(id, { fn, ms });
      return id;
    };
    globalThis.clearTimeout = (id) => { scheduled.delete(id); };
    t.after(() => {
      globalThis.setTimeout = realSetTimeout;
      globalThis.clearTimeout = realClearTimeout;
    });

    let failCalls = 0;
    const call = {
      channel: 7, name: 'Lounge', connected: true, listening: true, muted: false,
      publisher: null, publisherUp: false, net: '', attempt: 0,
      life: new AbortController(), settled: { done: () => {} }, listeners: new Map(),
      listenerTimers: new Set(),
    };
    const m2 = Object.create(RoomMedia.prototype);
    m2.call = call;
    m2.networkOffline = false;
    m2.rooms = new Map([[7, { channel: 7, name: 'Lounge', tracks: [] }]]);
    m2.mediaFailed = () => { failCalls++; };
    m2.syncMics = () => {};
    m2.checkHealth = () => {};
    m2.redraw = () => {};
    m2.setNet = (c, n) => { c.net = n; };
    m2.setSpeaking = () => {};
    m2.onRoomChange = () => {};
    // Simulate a listener failure timer armed at mediaGen 0
    const staleGen = call.mediaGen || 0;
    const timer = setTimeout(() => {
      if (m2.call !== call || (call.mediaGen || 0) !== staleGen || call.net === 'failed' || m2.networkOffline) return;
      m2.mediaFailed(call, Error('stale'));
    }, 1500);
    call.listenerTimers.add(timer);
    m2.retryNow(call);
    assert.equal(scheduled.has(timer), false, 'retryNow must clear pending listener failure timers');
    assert.equal(failCalls, 0);
  });
});

test('S5: stale async completions in connectionStats, capture, setInput, and play/enableAudioBoost do not corrupt state', async () => {
  await withFakeDocument(async () => {
    // 1. Stale connectionStats after switching rooms does not mutate old call or return old room name
    let releaseStats;
    const m = Object.create(RoomMedia.prototype);
    m.watching = new Map();
    m.selectedRoom = 8;
    let paintedCalls = 0;
    m.paintStatus = () => { paintedCalls++; };
    const oldCall = {
      channel: 7, name: 'OldRoom', connected: true, net: '',
      publisher: { pc: { getStats: () => new Promise((r) => { releaseStats = r; }) } },
      listeners: new Map(),
    };
    const newCall = { channel: 8, name: 'NewRoom', connected: true, net: '', listeners: new Map() };
    m.call = oldCall;
    const pendingStats = m.connectionStats();
    m.call = newCall;
    releaseStats(new Map([
      ['p', { type: 'candidate-pair', nominated: true, state: 'succeeded', currentRoundTripTime: 0.025 }],
    ]));
    const statsResult = await pendingStats;
    assert.equal(paintedCalls, 0, 'stale connectionStats must not paint old call');
    assert.equal(oldCall.pingText, undefined, 'stale connectionStats must not mutate old call');
    assert.equal(statsResult.room, 'NewRoom');
    assert.equal(statsResult.rtt, null);

    // 2. capture(call) bails if mic disconnects (transmit replaced/cleared) during context.resume()
    let releaseResume;
    const prevAudioContext = globalThis.AudioContext;
    globalThis.AudioContext = class FakeAudioContext {
      constructor() { this.state = 'running'; this.currentTime = 0; this.sampleRate = 48000; }
      createMediaStreamSource() { return { connect() {}, disconnect() {} }; }
      createGain() { return { gain: { value: 1, setTargetAtTime() {} }, connect() {}, disconnect() {} }; }
      createBiquadFilter() { return { frequency: { value: 10, setTargetAtTime() {} }, connect() {}, disconnect() {} }; }
      createAnalyser() { return { fftSize: 1024, getFloatTimeDomainData() {}, connect() {} }; }
      createMediaStreamDestination() { return { stream: { getAudioTracks: () => [{ enabled: true, stop() {} }] } }; }
      resume() { return new Promise((r) => { releaseResume = r; }); }
      close() { this.state = 'closed'; return Promise.resolve(); }
    };
    try {
      let connectCalls = 0;
      const capMedia = Object.create(RoomMedia.prototype);
      capMedia.rooms = new Map();
      capMedia.preferences = { ns: 'off', agc: true };
      capMedia.stopPreview = () => {};
      capMedia.monitorMic = () => {};
      capMedia.startGate = () => {};
      capMedia.setSpeaking = () => {};
      capMedia.shapeVoice = async () => {};
      capMedia.rememberVoice = () => {};
      capMedia.drawCall = () => {};
      capMedia.connectCall = () => { connectCalls++; };
      capMedia.requestMic = async () => ({ getAudioTracks: () => [{ label: 'Mic', stop() {}, getSettings: () => ({}) }], getTracks: () => [] });
      const capCall = {
        channel: 7, name: 'Lounge', listening: true, micIssue: '', gain: 1,
        mic: { value: '' }, echo: { checked: false },
      };
      capMedia.call = capCall;
      const capPromise = capMedia.capture(capCall);
      for (let i = 0; i < 20 && !releaseResume; i++) await Promise.resolve();
      assert.ok(releaseResume, 'capture is waiting on context.resume()');
      // Simulate unplug (lost()) clearing transmit & sendTrack while context.resume() is pending
      capCall.transmit = null;
      capCall.sendTrack = null;
      capCall.listening = true;
      capCall.micIssue = 'unplug';
      releaseResume();
      await capPromise;
      assert.equal(connectCalls, 0, 'capture must not connectCall after unplug cleared transmit');
      assert.equal(capCall.micIssue, 'unplug', 'capture must preserve unplug issue');
      assert.equal(capCall.listening, true, 'capture must stay in listening mode after unplug');
    } finally {
      globalThis.AudioContext = prevAudioContext;
    }

    // 3. setInput() rejects stale concurrent requestMic and closed transmit without throwing
    let resolveMic1, resolveMic2;
    let mic1Stopped = false, mic2Connected = false;
    const inputMedia = Object.create(RoomMedia.prototype);
    inputMedia.setSpeaking = () => {};
    inputMedia.monitorMic = () => {};
    inputMedia.preferences = { inputId: 'original' };
    const savedInputs = [];
    inputMedia.onVoiceChange = () => { savedInputs.push(inputMedia.preferences.inputId); return true; };
    let reqCount = 0;
    inputMedia.requestMic = () => new Promise((r) => {
      if (++reqCount === 1) resolveMic1 = r;
      else resolveMic2 = r;
    });
    const inputCall = {
      channel: 7, listening: false, gainNode: {}, inputNode: { disconnect() {} },
      stream: { getTracks: () => [] }, mic: { value: 'a' },
      transmit: {
        state: 'running',
        createMediaStreamSource: (s) => ({ connect() { if (s.id === 'mic2') mic2Connected = true; } }),
      },
    };
    inputMedia.call = inputCall;
    const p1 = inputMedia.setInput('id-1');
    const p2 = inputMedia.setInput('id-2');
    resolveMic2({ id: 'mic2', getTracks: () => [{ stop() {} }] });
    await p2;
    assert.equal(mic2Connected, true);
    assert.equal(inputCall.inputId, 'id-2');
    resolveMic1({ id: 'mic1', getTracks: () => [{ stop() { mic1Stopped = true; } }] });
    await p1;
    assert.equal(mic1Stopped, true, 'stale requestMic stream must be stopped');
    assert.equal(inputCall.inputId, 'id-2', 'stale setInput must not overwrite newer inputId');
    assert.deepEqual(savedInputs, ['id-2'], 'only the winning microphone request may save a default');
    assert.equal(inputMedia.preferences.inputId, 'id-2');

    // 4. play() with null srcObject (discarded element) must not mark element blocked
    const playMedia = Object.create(RoomMedia.prototype);
    playMedia.blocked = new Set();
    playMedia.playButton = makeElement('button');
    playMedia.playButton.hidden = true;
    let playInvoked = 0;
    playMedia.play({ srcObject: null, dataset: {}, play: () => { playInvoked++; return Promise.reject(Error('NotSupportedError')); } });
    await Promise.resolve();
    assert.equal(playInvoked, 0);
    assert.equal(playMedia.blocked.size, 0);
    assert.equal(playMedia.playButton.hidden, true);
  });
});

test('S5: interrupted shares clean up late native start, stale browser configure/change, and revoked room retry state', async () => {
  await withFakeDocument(async () => {
    const prevWindow = globalThis.window;
    const stopNativeCalls = [];
    let resolveNativeStart;
    globalThis.window = {
      __noiseDesktop: {
        startNativeShare: () => new Promise((r) => { resolveNativeStart = r; }),
        stopNativeShare: async (arg) => { stopNativeCalls.push(arg); },
        retireShares: async () => {},
      },
    };
    try {
      // 1. Late-resolving startNativeShare after stop() immediately calls stopNativeShare with shareId
      const share = Object.assign(Object.create(ScreenShare.prototype), {
        nativeAvailable: true,
        preferences: { fps: 60, bitrate: 15, resolution: 1440, nativeGpu: true },
        caps: { encoder: 'NVENC', codecs: ['av1'] },
        rooms: new Map(),
        nativeRooms: new Set(),
        store: { host: async () => ({ tracks: [] }), cancel: new AbortController() },
        getNativeCredentials: () => ({ pin: 'p', session: 's' }),
        draw() {},
      });
      const startP = share.start(7, { preset: 'Auto', fps: 60, bitrate: 15, resolution: 1440, codec: 'auto', audioMode: 'off' }, null);
      await Promise.resolve();
      await Promise.resolve();
      assert.ok(share.active?.nativePending);
      const startId = share.active.startId;
      share.stop();
      assert.equal(stopNativeCalls.length, 1);
      resolveNativeStart({ shareId: 42 });
      await startP;
      assert.equal(stopNativeCalls.length, 2, 'late-resolving startNativeShare must invoke stopNativeShare');
      assert.equal(stopNativeCalls[1].shareId, 42);
      assert.equal(stopNativeCalls[1].startId, startId);

      // 2. Native share going offline during presence does not launch startNativeShare or set browserRetry
      let nativeStartLaunched = 0;
      let resolvePresence;
      globalThis.window.__noiseDesktop.startNativeShare = async () => { nativeStartLaunched++; return { shareId: 99 }; };
      share.store = { host: () => new Promise((r) => { resolvePresence = r; }), cancel: new AbortController() };
      const offlineStart = share.start(7, { preset: 'Auto', fps: 60, bitrate: 15, resolution: 1440, codec: 'auto', audioMode: 'off' }, null);
      share.setNetworkOffline(true);
      resolvePresence({ tracks: [] });
      await offlineStart;
      assert.equal(nativeStartLaunched, 0, 'offline during presence must not start native share');
      assert.equal(share.active, null);
      assert.equal(share.browserRetry, null, 'offline abort must not flip button to browser retry');
      share.setNetworkOffline(false);

      // 3. Browser startBrowser() stopped while configurePicture is pending must not call presence
      let presenceCalls = 0;
      let releaseApply;
      let stoppedTracks = 0;
      const fakeVideoTrack = {
        kind: 'video',
        readyState: 'live',
        label: 'Window',
        contentHint: '',
        getSettings: () => ({ height: 720 }),
        applyConstraints: () => new Promise((r) => { releaseApply = r; }),
        stop: () => { stoppedTracks++; },
      };
      await withFakeNavigator({
        mediaDevices: {
          getSupportedConstraints: () => ({}),
          getDisplayMedia: async () => ({
            getVideoTracks: () => [fakeVideoTrack],
            getAudioTracks: () => [],
            getTracks: () => [fakeVideoTrack],
          }),
        },
      }, async () => {
        const bShare = Object.assign(Object.create(ScreenShare.prototype), {
          nativeAvailable: false,
          preferences: { fps: 30, bitrate: 5, resolution: 720, codec: 'h264', audio: false },
          rooms: new Map(),
          nativeRooms: new Set(),
          store: { host: async () => { presenceCalls++; return { tracks: [] }; }, cancel: new AbortController() },
          configure: async () => ({ preset: 'Custom', resolution: 720, fps: 30, bitrate: 5, codec: 'h264', audioMode: 'off', maintainFps: true }),
          draw() {},
        });
        const bStart = bShare.start(7, undefined, null);
        for (let i = 0; i < 6 && !releaseApply; i++) await Promise.resolve();
        assert.ok(releaseApply, 'expected configurePicture to be awaiting applyConstraints');
        bShare.stop();
        releaseApply();
        await bStart;
        assert.equal(presenceCalls, 0, 'stopped share must not call presence after configurePicture resolves');
        assert.equal(fakeVideoTrack.contentHint, '', 'stopped share must not mutate contentHint');
        assert.equal(stoppedTracks, 1);

        // Old video.onended cannot stop a newer active share
        const replacement = { channel: 8, live: true };
        bShare.active = replacement;
        fakeVideoTrack.onended?.();
        assert.equal(bShare.active, replacement, 'stale video.onended must not stop newer share');
      });

      // 4. changeBrowser() stopped mid-configurePicture does not touch sender or host settings and stops new stream
      let newStreamStopped = false, replaceCalls = 0, setParamsCalls = 0, writeSettingsCalls = 0, releaseChangeApply;
      const oldTrack = { kind: 'video', readyState: 'live', label: 'Old', applyConstraints: async () => {}, getSettings: () => ({}), stop() {} };
      const nextTrack = {
        kind: 'video', readyState: 'live', label: 'New',
        applyConstraints: () => new Promise((r) => { releaseChangeApply = r; }),
        getSettings: () => ({}),
        stop: () => { newStreamStopped = true; },
      };
      const sender = {
        track: oldTrack,
        getParameters: () => ({ encodings: [{ maxBitrate: 5e6, maxFramerate: 30 }], degradationPreference: 'maintain-framerate' }),
        replaceTrack: async () => { replaceCalls++; },
        setParameters: async () => { setParamsCalls++; },
      };
      await withFakeNavigator({
        mediaDevices: {
          getSupportedConstraints: () => ({}),
          getDisplayMedia: async () => ({
            getVideoTracks: () => [nextTrack],
            getAudioTracks: () => [],
            getTracks: () => [nextTrack],
          }),
        },
      }, async () => {
        const cShare = Object.assign(Object.create(ScreenShare.prototype), {
          room: () => ({ streaming: true }),
          writeBrowserSettings: async () => { writeSettingsCalls++; },
          draw() {},
        });
        const live = {
          channel: 7, track: 11, hw4k60: false, title: 'Old',
          options: { preset: 'Custom', resolution: 720, fps: 30, bitrate: 5, codec: 'h264', audioMode: 'off', maintainFps: true },
          peer: { pc: { getSenders: () => [sender] } },
          stream: { getAudioTracks: () => [], getTracks: () => [oldTrack] },
        };
        cShare.active = live;
        const changeP = cShare.changeBrowser(live, { ...live.options }, 'source', {}, { disabled: false });
        for (let i = 0; i < 6 && !releaseChangeApply; i++) await Promise.resolve();
        assert.ok(releaseChangeApply);
        cShare.active = null;
        releaseChangeApply();
        await changeP;
        assert.equal(replaceCalls, 0, 'stopped share must not call replaceTrack');
        assert.equal(setParamsCalls, 0, 'stopped share must not call setParameters');
        assert.equal(writeSettingsCalls, 0, 'stopped share must not write host settings');
        assert.equal(newStreamStopped, true, 'abandoned changeBrowser stream must be stopped');
      });

      // 5. retainRooms() clears browserRetry and error for revoked rooms
      share.browserRetry = 7;
      share.error = { channel: 7, text: 'Old error' };
      share.retainRooms([8]);
      assert.equal(share.browserRetry, null);
      assert.equal(share.error, null);
    } finally {
      if (prevWindow === undefined) delete globalThis.window;
      else globalThis.window = prevWindow;
    }
  });
});

test('S5: app.mjs guards offlineEpoch on refreshes and avoids false host-reachable on event loop exit', () => {
  const appSrc = fs.readFileSync('src/browser/app.mjs', 'utf8');
  assert.match(appSrc, /let offlineEpoch = 0;/);
  assert.match(appSrc, /offlineEpoch\+\+;/);
  assert.match(appSrc, /const offlineStale = \(\) =>/);
  assert.match(appSrc, /sinceLeave\(fence \|\| leaveFence\(\)/);
  assert.match(appSrc, /leaveHeard = null;/);
  assert.match(appSrc, /if \(hostDown \|\| media\?\.hostDown\)/);
  // Event loop exit must not unconditionally dispatch reachable:true when aborted/hidden
  const loopMatch = appSrc.match(/async function runEventLoop[\s\S]*?\r?\n\}\r?\n/);
  assert.ok(loopMatch, 'runEventLoop must exist');
  assert.doesNotMatch(loopMatch[0], /setTimeout\(r, 2000\)\)[\s\S]*if \(hostDown\) dispatchEvent/);
});

test('S5: reconnect replaces only a proven missing microphone, never a healthy or superseded publisher', async () => {
  const absent = [{ kind: 'audio', audio_kind: 'game', member_id: 7 }, { kind: 'audio', audio_kind: 'microphone', member_id: 8 }];
  const healthy = [...absent, { kind: 'audio', audio_kind: 'microphone', member_id: 7 }];
  for (const scenario of ['gone', 'healthy', 'unknown', 'offline', 'newer', 'listening', 'replaced', 'left', 'failed', 'connecting']) {
    const media = Object.create(RoomMedia.prototype);
    const pending = [];
    let closed = 0, published = 0, soundboardClosed = 0, soundboardRebuilt = 0;
    const peer = { close() { closed++; } };
    const call = {
      soundboardListener: { close() { soundboardClosed++; } },
      channel: 5, publisher: peer, connected: true, publisherUp: scenario !== 'connecting',
      listening: scenario === 'listening', muted: true, net: 'retry', listeners: new Map(),
    };
    Object.assign(media, {
      memberId: 7, call, rooms: new Map(), store: {
        host() { return new Promise(resolve => pending.push(resolve)); },
      },
      publish(c) { assert.equal(c, call); assert.equal(c.muted, true); published++; },
      setNet(c, state) { c.net = state; },
      ensureSoundboardListener(c, channel) {
        assert.equal(c, call);
        assert.equal(channel, call.channel);
        soundboardRebuilt++;
      },
    });
    media.reconnect(call);
    if (!call.listening) assert.equal(call.net, 'retry', 'presence check still pending');
    if (scenario === 'newer') {
      media.reconnect(call);
      pending[1]({ tracks: healthy });
      await Promise.resolve();
    }
    if (scenario === 'offline') media.networkOffline = true;
    if (scenario === 'replaced') call.publisher = { close() { throw Error('replaced publisher'); } };
    if (scenario === 'failed') call.net = 'failed';
    if (scenario === 'left') media.call = null;
    pending[0](scenario === 'unknown' ? {} : { tracks: scenario === 'healthy' ? healthy : absent });
    await Promise.resolve();
    assert.equal(closed, Number(scenario === 'gone'), scenario);
    assert.equal(published, Number(scenario === 'gone'), scenario);
    assert.equal(soundboardClosed, Number(scenario === 'gone'), scenario);
    assert.equal(soundboardRebuilt, Number(scenario === 'gone'), scenario);
    if (scenario === 'healthy' || scenario === 'newer') assert.equal(call.net, '');
    if (scenario === 'gone') assert.equal(call.net, 'retry');
    if (scenario === 'gone') {
      assert.equal(call.publisher, null);
      assert.equal(call.publisherUp, false);
    }
  }
});

test('decoded replay trace offloads to a worker with aligned clock, closes frames, falls back on transfer failure, and never credits presentation', async () => {
  const { scoreReplay } = await import('./browser/three-shares.mjs');
  const html = fs.readFileSync('scripts/browser/fixture.html', 'utf8');
  const code = html.slice(html.indexOf('async function traceDecoded('), html.indexOf('function attachRemoteTrack('));

  // 1. Worker offload path: aligned monotonic clock, frame closing, snapshot & clean stop.
  for (const metadata of [true, false]) {
    let closed = 0, cancelled = 0, released = 0, tick = 0, terminated = 0, revoked = 0;
    const blobs = new Map();
    const windowTimeOrigin = 500_000;
    const workerTimeOrigin = 500_250; // worker spawned 250 ms after window
    const traceOffset = 1_000_000;
    const reader = {
      async read() {
        if (tick >= 60) return { done: true };
        const stamp = 21 + 1500 * tick++;
        return {
          done: false,
          value: {
            metadata: metadata ? () => ({ rtpTimestamp: stamp }) : undefined,
            close: () => { closed++; },
          },
        };
      },
      async cancel() { cancelled++; },
      releaseLock() { released++; },
    };
    class FakeBlob {
      constructor(parts) { this.text = parts.join(''); }
    }
    class FakeWorker {
      constructor(url) {
        const src = blobs.get(url);
        this.self = {
          performance: {
            timeOrigin: workerTimeOrigin,
            // Worker performance.now() matches window clock minus 250 ms spawn offset.
            now: () => 20 + Math.floor((tick - 1) * 1000 / 60) - (workerTimeOrigin - windowTimeOrigin),
          },
          Date,
          postMessage: (data) => {
            queueMicrotask(() => this.onmessage?.({ data }));
          },
        };
        vm.runInNewContext(src, { self: this.self, performance: this.self.performance, Date });
      }
      postMessage(data) {
        queueMicrotask(() => this.self.onmessage?.({ data }));
      }
      terminate() { terminated++; }
    }
    const trace = vm.runInNewContext(code + '\ntraceDecoded', {
      MediaStreamTrackProcessor: class { readable = { getReader: () => reader }; },
      Worker: FakeWorker,
      Blob: FakeBlob,
      URL: {
        createObjectURL: (blob) => { const u = 'blob:test-' + blobs.size; blobs.set(u, blob.text); return u; },
        revokeObjectURL: (u) => { blobs.delete(u); revoked++; },
      },
      performance: { timeOrigin: windowTimeOrigin },
      setTimeout,
      clearTimeout,
    });
    const entry = { rtpTrace: [] };
    await trace(entry, {}, () => { throw new Error('main-thread clock must not be used when worker succeeds'); }, traceOffset);
    // Wait for the worker microtask loop to finish draining and release its reader.
    for (let i = 0; i < 400 && released === 0; i++) await Promise.resolve();
    const snap = await entry.readDecoded();
    assert.equal(snap.error, metadata ? null : 'missing RTP metadata');
    assert.equal(scoreReplay(21, 1_000_000_000, snap.frames, 1_000_000, 1_001_075).pass, metadata);
    assert.equal(scoreReplay(21, 1_000_000_000, entry.rtpTrace, 1_000_000, 1_001_075).pass, false);
    assert.equal(closed, metadata ? 60 : 1);
    assert.equal(cancelled, 1);
    assert.equal(released, 1);
    await entry.stopDecoded();
    assert.equal(terminated, 1);
    assert.equal(revoked, 1);
  }

  // 2. Transfer failure (DataCloneError) terminates worker, revokes URL, and falls back to main thread.
  let closed = 0, cancelled = 0, released = 0, tick = 0, terminated = 0, revoked = 0;
  const reader = {
    async read() {
      if (tick >= 60) return { done: true };
      const stamp = 21 + 1500 * tick++;
      return { done: false, value: { metadata: () => ({ rtpTimestamp: stamp }), close: () => { closed++; } } };
    },
    async cancel() { cancelled++; },
    releaseLock() { released++; },
  };
  const fallbackTrace = vm.runInNewContext(code + '\ntraceDecoded', {
    MediaStreamTrackProcessor: class { readable = { getReader: () => reader }; },
    Worker: class {
      postMessage() { throw new Error('DataCloneError'); }
      terminate() { terminated++; }
    },
    Blob: class { constructor(parts) { this.parts = parts; } },
    URL: {
      createObjectURL: () => 'blob:fallback',
      revokeObjectURL: () => { revoked++; },
    },
    performance: { timeOrigin: 1000 },
    setTimeout,
    clearTimeout,
  });
  const entry = { rtpTrace: [] };
  await fallbackTrace(entry, {}, () => 1020 + Math.floor((tick - 1) * 1000 / 60), 1000);
  assert.equal(terminated, 1);
  assert.equal(revoked, 1);
  assert.equal(entry.readDecoded, null);
  assert.equal(entry.stopDecoded, null);
  assert.equal(entry.decoded.error, null);
  assert.equal(scoreReplay(21, 1_000_000, entry.decoded.frames, 1000, 2075).pass, true);
  assert.equal(closed, 60);
  assert.equal(cancelled, 1);
  assert.equal(released, 1);
});

test('fixture sampleMedia(analyzePixels:false) skips canvas readbacks/empty polls, re-arms rVFC early, and guards playoutTimer', async () => {
  const html = fs.readFileSync('scripts/browser/fixture.html', 'utf8');
  const scriptMatch = html.match(/<script>([\s\S]*?)<\/script>/);
  assert.ok(scriptMatch, 'fixture.html script block not found');

  let canvasCreates = 0;
  let drawImageCalls = 0;
  let getImageDataCalls = 0;
  let cancelVfcCalls = 0;
  let nextVfcHandle = 1;
  let rvfcQueue = [];
  let onTrackListener = null;
  let statsResolve = null;
  let getStatsCalls = 0;
  let playoutTick = null;
  let setTimeoutCalls = [];
  let perfNow = 100;
  let dateNow = 10_000;

  const localCanvas = { hidden: true, width: 320, height: 240, getContext: () => ({ fillRect() {}, fillText() {} }), captureStream: () => ({ getVideoTracks: () => [{ label: 'c', readyState: 'live', stop() {} }] }) };
  const remoteContainer = { children: [], appendChild(el) { this.children.push(el); } };
  const makeVideo = () => ({
    autoplay: false,
    playsInline: false,
    muted: false,
    dataset: {},
    srcObject: null,
    videoWidth: 2560,
    videoHeight: 1440,
    readyState: 4,
    play: () => Promise.resolve(),
    remove() {},
    getVideoPlaybackQuality: () => ({ totalVideoFrames: 120, droppedVideoFrames: 0 }),
    requestVideoFrameCallback(cb) {
      const h = nextVfcHandle++;
      rvfcQueue.push({ h, cb });
      return h;
    },
    cancelVideoFrameCallback() { cancelVfcCalls++; },
  });

  const windowObj = {
    location: { origin: 'https://127.0.0.1:1234', href: 'https://127.0.0.1:1234/' },
    isSecureContext: true,
    updateVideoPlayout(view) { view.playoutMs = 25; },
    recordReceiverSample() {},
  };
  const sandbox = {
    window: windowObj,
    navigator: { userAgent: 'test' },
    location: windowObj.location,
    Date: { now: () => dateNow },
    performance: { now: () => perfNow, timeOrigin: 1000 },
    MediaStream: class { constructor(tracks) { this.tracks = tracks; } },
    RTCRtpReceiver: { getCapabilities: () => ({ codecs: [{ mimeType: 'video/AV1' }] }) },
    RTCRtpSender: { getCapabilities: () => ({ codecs: [{ mimeType: 'video/AV1' }] }) },
    RTCPeerConnection: class {
      constructor() { this.connectionState = 'connected'; this.iceConnectionState = 'connected'; this.signalingState = 'stable'; }
      addEventListener(name, fn) { if (name === 'track') onTrackListener = fn; }
      addTransceiver() { return { mid: '0', setCodecPreferences() {} }; }
      async getStats() {
        getStatsCalls++;
        if (statsResolve) return new Promise((r) => { statsResolve.push(r); });
        return new Map([
          ['c1', { id: 'c1', type: 'codec', mimeType: 'video/AV1' }],
          ['v1', { id: 'v1', type: 'inbound-rtp', kind: 'video', mid: '0', codecId: 'c1', timestamp: dateNow,
            packetsReceived: getStatsCalls * 10, bytesReceived: getStatsCalls * 5000,
            framesDecoded: getStatsCalls * 60, framesReceived: getStatsCalls * 60,
            keyFramesDecoded: 1, framesDropped: 0, nackCount: 0, pliCount: 0, frameWidth: 2560, frameHeight: 1440 }],
        ]);
      }
      close() {}
    },
    document: {
      getElementById: (id) => (id === 'local-canvas' ? localCanvas : id === 'remote-media' ? remoteContainer : null),
      createElement: (tag) => {
        if (tag === 'video') return makeVideo();
        if (tag === 'canvas') {
          canvasCreates++;
          return {
            width: 0, height: 0,
            getContext: () => ({
              imageSmoothingEnabled: true,
              drawImage: () => { drawImageCalls++; },
              getImageData: () => { getImageDataCalls++; return { data: new Uint8ClampedArray(64 * 48 * 4) }; },
            }),
          };
        }
        return { dataset: {}, play: () => Promise.resolve(), remove() {} };
      },
    },
    setTimeout: (fn, ms) => {
      setTimeoutCalls.push(ms);
      dateNow += ms;
      perfNow += ms;
      fn();
      return 1;
    },
    clearTimeout: () => {},
    setInterval: (fn, ms) => { if (ms === 1000) playoutTick = fn; return 7; },
    clearInterval: () => {},
    Float32Array,
    Uint8ClampedArray,
    Map,
    Set,
    Number,
    Math,
    Promise,
    Error,
    Array,
    JSON,
    String,
    Boolean,
  };
  vm.runInNewContext(scriptMatch[1], sandbox);
  const harness = windowObj.__noiseMediaHarness;

  await harness.initSession({
    profile: 'watch-0',
    traceRtp: true,
    traceOffset: 5000,
    watch: [{ kind: 'video', track: 21, codec: 'av1' }],
  });
  onTrackListener({
    track: { kind: 'video', id: 't1' },
    transceiver: { mid: '0' },
    receiver: { jitterBufferTarget: 50, playoutDelayHint: 0.05 },
    streams: [],
  });

  // Verify rVFC re-arms BEFORE body work and uses traceNow() (performance.now + offset), not presentationTime.
  assert.equal(rvfcQueue.length, 1);
  const firstCb = rvfcQueue.shift().cb;
  perfNow = 120.4;
  firstCb(119.0, { rtpTimestamp: 21, presentedFrames: 1, presentationTime: 100.0, width: 2560, height: 1440 });
  assert.equal(rvfcQueue.length, 1, 'rVFC must re-arm for next frame');
  const [traceBefore] = harness.readRtpTrace();
  assert.deepEqual([...traceBefore[0]], [21, 5120, 1], 'rtpTrace must record traceNow(), not presentationTime');

  // Verify sampleMedia({ analyzePixels: false }) skips canvas readbacks and empty 200ms poll wakeups,
  // and initializes playoutMs before the first playoutTimer tick.
  canvasCreates = drawImageCalls = getImageDataCalls = 0;
  setTimeoutCalls = [];
  const statsBeforeFirst = getStatsCalls;
  const resNoPx = await harness.sampleMedia({ durationMs: 2000, pollMs: 200, analyzePixels: false });
  assert.equal(getStatsCalls, statsBeforeFirst + 2, 'first sampleMedia must take fresh t0 and t1 stats');
  assert.equal(canvasCreates, 0, 'analyzePixels:false must not allocate scratch canvas');
  assert.equal(drawImageCalls, 0, 'analyzePixels:false must not drawImage video');
  assert.equal(getImageDataCalls, 0, 'analyzePixels:false must not read back pixels');
  assert.deepEqual(setTimeoutCalls, [2000], 'empty poll loop must sleep once instead of 10 wakeups');
  assert.equal(resNoPx.videoAnalysis[0].videoWidth, 2560);
  assert.equal(resNoPx.videoAnalysis[0].videoHeight, 1440);
  assert.equal(resNoPx.videoAnalysis[0].totalVideoFrames, 120);
  assert.equal(resNoPx.videoAnalysis[0].minWidth, 2560);
  assert.equal(resNoPx.videoAnalysis[0].playoutMs, 50, 'playoutMs must be initialized before first playoutTimer tick');

  // Consecutive round with reuseBaseline:true skips redundant t0 getStats(), tiles rvfcCount cleanly,
  // and ignores a wall-clock Date.now() jump because the wait uses monotonic performance.now().
  const secondCb = rvfcQueue.shift().cb;
  perfNow += 5; // within 250 ms freshness window
  dateNow += 60_000; // simulated NTP jump must not shorten the monotonic 2000 ms wait
  secondCb(perfNow, { rtpTimestamp: 1521, presentedFrames: 2, presentationTime: perfNow, width: 2560, height: 1440 });
  setTimeoutCalls = [];
  const statsBeforeReuse = getStatsCalls;
  const resReuse = await harness.sampleMedia({ durationMs: 2000, pollMs: 200, analyzePixels: false, reuseBaseline: true });
  assert.equal(getStatsCalls, statsBeforeReuse + 1, 'reuseBaseline:true must reuse fresh t1 instead of double getStats()');
  assert.deepEqual(setTimeoutCalls, [2000], 'monotonic wait must not be truncated by Date.now() slew');
  assert.equal(resReuse.videoAnalysis[0].rvfcCountDelta, 1, 'reuseBaseline:true must count callbacks occurring between rounds');

  // Stale cache (>= 250 ms gap, e.g. after hitKey wait) must fall back to fresh t0 getStats().
  perfNow += 300;
  const statsBeforeStale = getStatsCalls;
  await harness.sampleMedia({ durationMs: 2000, pollMs: 200, analyzePixels: false, reuseBaseline: true });
  assert.equal(getStatsCalls, statsBeforeStale + 2, 'stale baseline >=250ms must take fresh t0 stats');

  // Default analyzePixels:true still captures T0 and T1 video frames for other tests.
  canvasCreates = drawImageCalls = getImageDataCalls = 0;
  const resWithPx = await harness.sampleMedia({ durationMs: 200, pollMs: 100 });
  assert.equal(drawImageCalls, 2, 'default sampleMedia must still capture T0 and T1 frames');
  assert.equal(getImageDataCalls, 2);
  assert.equal(resWithPx.videoAnalysis[0].capturedBoth, true);

  // Verify playoutTimer guards overlapping getStats() and post-closePeer completion without setting playoutError.
  statsResolve = [];
  const beforeStats = getStatsCalls;
  const p1 = playoutTick();
  const p2 = playoutTick();
  assert.equal(getStatsCalls, beforeStats + 1, 'overlapping playoutTimer tick must be skipped');
  await harness.closePeer();
  assert.equal(cancelVfcCalls, 1, 'closePeer must cancel active rVFC handle');
  statsResolve[0](new Map());
  await Promise.all([p1, p2]);
});

test('decoded trace worker timeout reports explicit error instead of silent empty trace', async () => {
  const html = fs.readFileSync('scripts/browser/fixture.html', 'utf8');
  const code = html.slice(html.indexOf('async function traceDecoded('), html.indexOf('function attachRemoteTrack('));
  let terminated = 0;
  const trace = vm.runInNewContext(code + '\ntraceDecoded', {
    MediaStreamTrackProcessor: class { readable = { getReader: () => ({ async read() { return { done: true }; } }) }; },
    Worker: class {
      postMessage() { /* hung worker never replies to snapshot/stop */ }
      terminate() { terminated++; }
    },
    Blob: class { constructor(parts) { this.parts = parts; } },
    URL: { createObjectURL: () => 'blob:hung', revokeObjectURL: () => {} },
    performance: { timeOrigin: 1000 },
    setTimeout: (fn) => { queueMicrotask(fn); return 1; },
    clearTimeout: () => {},
  });
  const entry = {};
  await trace(entry, {}, () => 1000, 1000);
  const snap = await entry.readDecoded();
  assert.equal(snap.error, 'worker timeout', 'hung decoded worker must surface explicit timeout error');
  await entry.stopDecoded();
  assert.equal(terminated, 1);
});

test('RoomMedia sampleView and rVFC guard against async view.stopping teardown', async () => {
  const receiver = makeMockReceiver();
  let getStatsCalls = 0;
  let releaseStats;
  const view = makeMockView(new Map(), {
    peer: { pc: { getStats: () => { getStatsCalls++; return new Promise((r) => { releaseStats = r; }); } } },
  });
  receiver.watching.set(view.key, view);
  view.stopping = Promise.resolve();
  await receiver.sampleView(view);
  assert.equal(getStatsCalls, 0, 'sampleView must bail immediately while view.stopping is active');

  // If view.stopping is set while getStats() is in flight, completion must not record stats or traces.
  view.stopping = null;
  const pending = receiver.sampleView(view);
  assert.equal(getStatsCalls, 1);
  view.stopping = Promise.resolve();
  releaseStats(new Map([
    ['v1', { id: 'v1', type: 'inbound-rtp', kind: 'video', timestamp: 1000, framesDecoded: 60, bytesReceived: 10000 }],
  ]));
  await pending;
  assert.equal(view.stats, undefined);
  assert.equal(receiver.legTraces.size, 0);

  const src = fs.readFileSync('src/browser/room-media.mjs', 'utf8');
  assert.match(src, /if \(this\.watching\.get\(key\) !== view \|\| view\.stopping\) \{\s*view\.vfcHandle = null;\s*return;\s*\}/);
});

test('preferredCodecs preserves video/rtx and ranks H.264 profiles consistently with shipping Peer', () => {
  const prevSender = Object.getOwnPropertyDescriptor(globalThis, 'RTCRtpSender');
  const prevReceiver = Object.getOwnPropertyDescriptor(globalThis, 'RTCRtpReceiver');
  const videoCaps = [
    { mimeType: 'video/H264', sdpFmtpLine: 'packetization-mode=0;profile-level-id=640034' },
    { mimeType: 'video/H264', sdpFmtpLine: 'packetization-mode=1;profile-level-id=42001f' },
    { mimeType: 'video/H264', sdpFmtpLine: 'packetization-mode=1;profile-level-id=42e01f' },
    { mimeType: 'video/H264', sdpFmtpLine: 'packetization-mode=1;profile-level-id=4d0032' },
    { mimeType: 'video/H264', sdpFmtpLine: 'packetization-mode=1;profile-level-id=640032' },
    { mimeType: 'video/AV1' },
    { mimeType: 'video/rtx', sdpFmtpLine: 'apt=96' },
  ];
  const audioCaps = [{ mimeType: 'audio/opus' }];
  const fake = { getCapabilities: (kind) => ({ codecs: kind === 'video' ? videoCaps : audioCaps }) };
  globalThis.RTCRtpSender = fake;
  globalThis.RTCRtpReceiver = fake;
  try {
    for (const sending of [true, false]) {
      const h264 = preferredCodecs('video', 'h264', sending);
      assert.deepEqual(
        h264.map((c) => c.sdpFmtpLine || c.mimeType),
        [
          'packetization-mode=1;profile-level-id=640032',
          'packetization-mode=1;profile-level-id=4d0032',
          'packetization-mode=1;profile-level-id=42e01f',
          'packetization-mode=1;profile-level-id=42001f',
          'packetization-mode=0;profile-level-id=640034',
          'apt=96',
        ],
      );
      const motion = preferredCodecs('video', 'h264', sending, true);
      assert.deepEqual(motion, sending
        ? [videoCaps[2], videoCaps[6]]
        : h264, 'only senders prefer constrained baseline, keeping RTX and leaving receivers alone');
      const av1 = preferredCodecs('video', 'av1', sending);
      assert.deepEqual(av1.map((c) => c.mimeType), ['video/AV1', 'video/rtx']);
      const opus = preferredCodecs('audio', 'opus', sending);
      assert.deepEqual(opus.map((c) => c.mimeType), ['audio/opus']);
    }
  } finally {
    if (prevSender) Object.defineProperty(globalThis, 'RTCRtpSender', prevSender);
    else delete globalThis.RTCRtpSender;
    if (prevReceiver) Object.defineProperty(globalThis, 'RTCRtpReceiver', prevReceiver);
    else delete globalThis.RTCRtpReceiver;
  }
});

test('three-shares.mjs passes analyzePixels:false, reuses fresh baselines safely, and protects strict replay callback/decoded separation', () => {
  const src = fs.readFileSync('scripts/browser/three-shares.mjs', 'utf8');
  assert.match(src, /const reuseBaseline = round > 0 && !\(hitKey && round === rounds\) && !\(release && round === rounds\);/);
  assert.match(src, /sampleMedia',\s*\{\s*durationMs:\s*2000,\s*pollMs:\s*200,\s*analyzePixels:\s*false,\s*reuseBaseline\s*\}/);
  assert.match(src, /scheduled replay to video callback /);
  assert.match(src, /decoded track observation /);
  assert.match(src, /onTime >= rank && gapMs <= 250/);
});

test('either playout hint can succeed when the other receiver setter rejects it',async()=>{
  const {updateVideoPlayout}=await import('../src/browser/streaming.mjs');
  for(const broken of ['jitterBufferTarget','playoutDelayHint']) {
    const receiver={jitterBufferTarget:50,playoutDelayHint:0.05};
    Object.defineProperty(receiver,broken,{set(){throw Error('unavailable');}});
    const view={videoReceiver:receiver,sampleWindow:[{dtMs:1000,decoded:30,received:100,freezes:0,dropped:0,lost:0}],
      stats:{playbackState:'active',recentLoss:0,dropped:0,rtt:14,jitterMs:3}};
    updateVideoPlayout(view);
    assert.equal(view.playoutMs,25);
    if(broken==='jitterBufferTarget') assert.equal(receiver.playoutDelayHint,0.025);
    else assert.equal(receiver.jitterBufferTarget,25);
  }
});

test('fixed-resolution H264 protects motion only during sustained keyframe starvation', async t => {
  const saved = globalThis.setInterval;
  let tick;
  globalThis.setInterval = fn => { tick = fn; };
  t.after(() => { globalThis.setInterval = saved; });
  const track = { kind: 'video', contentHint: 'detail' };
  const sender = { track, getParameters: () => ({ encodings: [{ maxFramerate: 30 }] }) };
  let ts = 1000, frames = 0, keys = 0, captured = 0;
  const pc = {
    getSenders: () => [sender],
    getStats: async () => new Map([
      ['video', { id: 'video', kind: 'video', type: 'outbound-rtp', timestamp: ts,
        framesEncoded: frames, keyFramesEncoded: keys, bytesSent: frames * 2000, mediaSourceId: 'src' }],
      ['src', { id: 'src', kind: 'video', type: 'media-source', timestamp: ts, frames: captured }],
    ]),
  };
  const share = Object.create(ScreenShare.prototype);
  share.draw = () => {};
  share.active = { peer: { pc }, codec: 'h264', options: { fps: 30, maintainFps: false } };
  share.watchQuality(share.active);
  async function step(source, sent, key) {
    ts += 1000; captured += source; frames += sent; keys += key;
    await tick();
  }
  await tick();
  await step(4, 4, 4); await step(4, 4, 4);
  await step(30, 4, 0); await step(30, 4, 0);
  await step(30, 4, 4); await step(30, 30, 1);
  assert.equal(track.contentHint, 'detail');
  await step(30, 5, 5);
  assert.equal(track.contentHint, 'detail');
  await step(30, 4, 4);
  assert.equal(track.contentHint, 'motion');
  for (let i = 0; i < 6; i++) await step(30, 28, 1);
  for (let i = 0; i < 4; i++) await step(2, 2, 0);
  assert.equal(track.contentHint, 'motion');
  await step(2, 2, 0);
  assert.equal(track.contentHint, 'detail');
});

test('Windows tray tracks and stops a browser capture even before publication', async t => {
  const previous = globalThis.window;
  const reports = [];
  globalThis.window = { __noiseDesktop: { reportBrowserShare: active => reports.push(active) } };
  t.after(() => {
    if (previous === undefined) delete globalThis.window;
    else globalThis.window = previous;
  });
  let stopped = 0;
  const picture = { kind:'video', readyState:'live', label:'Window', getSettings:()=>({height:720}), stop() { stopped++; } };
  const stream = { getVideoTracks:()=>[picture], getAudioTracks:()=>[], getTracks:()=>[picture] };
  const share = Object.assign(Object.create(ScreenShare.prototype), {
    nativeAvailable:false, preferences:{fps:30,bitrate:5,resolution:720,codec:'h264',audio:false},
    rooms:new Map(), nativeRooms:new Set(), draw(){},
    store:{host:async()=>({tracks:[]}),cancel:new AbortController()},
    configure:async()=>{ media.desktopAction('stop-browser-share'); return null; },
  });
  const media = Object.assign(Object.create(RoomMedia.prototype), {screenShare:share});
  await withFakeNavigator({mediaDevices:{getSupportedConstraints:()=>({}),getDisplayMedia:async()=>stream}},
    ()=>share.start(7, undefined, null));
  assert.deepEqual(reports, [{active:true, canPause:false, paused:false, screen:false}, false]);
  assert.equal(stopped, 1);
});

test('Windows tray follows push-to-talk, mute, deafen and release without changing the mute toggle', t => {
  const previous = globalThis.window;
  const reports = [];
  globalThis.window = { __noiseDesktop: { reportVoiceState: s => reports.push(s) } };
  t.after(() => {
    if (previous === undefined) delete globalThis.window;
    else globalThis.window = previous;
  });
  const call = { connected:true, mode:'ptt', sendTrack:{ enabled:false } };
  const media = Object.assign(Object.create(RoomMedia.prototype), {
    call, cue() {}, resumeMic() {}, updateGameOverlay() {},
  });
  media.setSpeaking(call, false);
  media.setSpeaking(call, true);
  media.setSpeaking(call, true);
  media.setSpeaking(call, false);
  call.muted = true;
  media.applyTransmit(call);
  media.deafened = true;
  media.applyTransmit(call);
  media.call = null;
  media.reportDesktopVoice();
  assert.deepEqual(reports.map(s => [s.connected, s.muted, s.deafened, s.micOn]), [
    [true, false, false, false], [true, false, false, true], [true, false, false, false],
    [true, true, false, false], [true, true, true, false], [false, false, false, false],
  ]);
});

test('Windows overlay mirrors the call, never a preview, and drops late portraits on leave', async t => {
  const previous = globalThis.window;
  const reports = [];
  globalThis.window = { __noiseDesktop: {
    reportVoiceState: s => reports.push(s.connected),
    reportGameOverlay: rows => reports.push(rows),
  }};
  const room = { occupants: [1, 2, 3], members: new Map([[1, 'Rowan'], [2, 'Mira'], [3, 'Ellis']]),
    preview: { members: [{member_id: 3, speaking: true, server_muted: true}] } };
  let late;
  const media = Object.assign(Object.create(RoomMedia.prototype), {
    memberId: 1, life: new AbortController(), speakingHold: new SpeakingHold(() => {}, 0),
    speakingMembers: new Set([2, 3]), selectedRoom: 8,
    rooms: new Map([[7, room], [8, {occupants: [42]}]]),
    call: {channel: 7, connected: false, sendTrack: {enabled:true}},
    overlayAvatar: async id => id === 3 ? new Promise(resolve => { late = resolve; }) : 'avatar' + id,
  });
  t.after(() => {
    media.setGameOverlay(false);
    media.speakingHold.clear();
    if (previous === undefined) delete globalThis.window;
    else globalThis.window = previous;
  });
  media.updateGameOverlay();
  media.setGameOverlay(true);
  assert.deepEqual(reports, []);
  media.call.connected = true;
  media.reportDesktopVoice();
  assert.equal(reports[0], true);
  assert.deepEqual(reports[1].map(r => [r.name, r.speaking, r.muted]),
    [['Rowan', false, false], ['Mira', true, false], ['Ellis', false, true]]);
  await new Promise(resolve => setImmediate(resolve));
  media.updateGameOverlay(true);
  assert.equal(reports.at(-1)[1].avatar, 'avatar2');
  const sent = reports.length;
  media.updateGameOverlay();
  assert.equal(reports.length, sent);
  media.speakingMembers = new Set([1]);
  media.updateGameOverlay();
  assert.equal(reports.at(-1)[0].speaking, true);
  assert.ok(reports.at(-1).every(row => !('avatar' in row)));
  media.call.sendTrack.enabled = false;
  media.updateGameOverlay();
  assert.equal(reports.at(-1)[0].speaking, false);
  media.call.muted = true;
  media.reportDesktopVoice();
  assert.equal(reports.at(-1)[0].muted, true);
  media.call = null;
  media.updateGameOverlay();
  assert.deepEqual(reports.at(-1), []);
  assert.equal(media.overlayTimer, null);
  const count = reports.length;
  late('old image');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(reports.length, count);
});

test('Windows overlay promotes active speakers in large calls and stops when disabled', t => {
  const previous = globalThis.window;
  let latest;
  globalThis.window = { __noiseDesktop: { reportGameOverlay: rows => { latest = rows; } } };
  const room = { occupants: Array.from({length: 12}, (_, i) => i + 1) };
  const media = Object.assign(Object.create(RoomMedia.prototype), {
    memberId: 1, life: new AbortController(), speakingHold: new SpeakingHold(),
    speakingMembers: new Set([11, 12]), rooms: new Map([[7, room]]),
    call: {channel: 7, connected: true},
  });
  t.after(() => {
    media.setGameOverlay(false);
    media.speakingHold.clear();
    if (previous === undefined) delete globalThis.window;
    else globalThis.window = previous;
  });
  media.updateGameOverlay();
  assert.equal(latest, undefined);
  media.setGameOverlay(true);
  assert.equal(latest.length, 8);
  assert.deepEqual(latest.filter(r => r.speaking).map(r => r.id).sort(), [11,12]);
  media.setGameOverlay(false);
  assert.deepEqual(latest, []);
  assert.equal(media.overlayTimer, null);
});

test('Mac game overlay gates the bridge, sanitizes scalars and sends complete heartbeats and a final empty roster', async t => {
  const previous = globalThis.window, messages = [];
  const mac = { features: [], request: async (method, payload) => messages.push([method, payload]) };
  globalThis.window = { noiseMac: mac };
  const room = { occupants: [0,-5,2.1,Number.MAX_SAFE_INTEGER+1,1,2,3,4,5,6,7,8,9],
    members: new Map([[1, '\u2066\u202e\u0000\n\u2028' + '🪐'.repeat(50)], [2, '\r\n']]),
    preview: { members: [{ member_id: 2, muted: true }] } };
  const rgba = Buffer.alloc(32*32*4, 42).toString('base64');
  const media = Object.assign(Object.create(RoomMedia.prototype), {
    memberId: 1, life: new AbortController(), speakingHold: new SpeakingHold(() => {}, 0),
    speakingMembers: new Set([2,9]), rooms: new Map([[7, room]]), call: {channel: 7, connected: true},
    overlayAvatar: async id => id === 1 ? rgba : 'x'.repeat(5464),
  });
  t.after(() => {
    media.setGameOverlay(false);
    media.speakingHold.clear();
    if (previous === undefined) delete globalThis.window;
    else globalThis.window = previous;
  });
  media.setGameOverlay(true);
  assert.deepEqual(messages, []);
  mac.features.push('gameOverlay');
  media.updateGameOverlay();
  await new Promise(resolve => setImmediate(resolve));
  const size = messages.length;
  media.updateGameOverlay();
  assert.equal(messages.length, size);
  media.updateGameOverlay(true);
  assert.equal(messages.length, size + 1);
  const [method, payload] = messages.at(-1);
  assert.equal(method, 'reportGameOverlay');
  assert.deepEqual(Object.keys(payload), ['members']);
  assert.deepEqual(payload.members.map(row => row.id), [1,2,3,4,5,6,7,9]);
  assert.deepEqual(payload.members[0], {id:1, name:'🪐'.repeat(48), muted:false, speaking:false, avatar:rgba});
  assert.deepEqual(payload.members[1], {id:2, name:'Member', muted:true, speaking:false});
  assert.equal(payload.members[7].speaking, true);
  media.call = null;
  media.updateGameOverlay();
  assert.deepEqual(messages.at(-1), ['reportGameOverlay', {members:[]}]);
  assert.equal(media.overlayTimer, null);
});
