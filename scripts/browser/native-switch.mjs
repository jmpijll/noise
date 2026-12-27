// Usage: node scripts/browser/native-switch.mjs <cargo test --test rtc --no-run executable> h264|h265|auto [--tcp] [--sharp] [--software-decode]
// Generated NV12 -> NVENC -> native QUIC publisher -> dev host -> real web client.
// No desktop capture, physical microphone, or persisted browser account.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import fs from 'node:fs';
import {setTimeout as sleep} from 'node:timers/promises';
import {launchBrowser} from './cdp.mjs';
import {startDevUi,installCleanup} from '../dev-ui.mjs';
import {rendererClock,replayOrigin} from './three-shares.mjs';

import {ScreenShare} from '../../src/browser/screen-share.mjs';

const [, , binary, preference] = process.argv;
assert.ok(binary && fs.existsSync(binary) && ['h264','h265','auto'].includes(preference));
const transport=process.argv.includes('--tcp')?'tcp':'udp';
const env={NOISE_NATIVE_TRANSPORT:transport};
const sharp=process.argv.includes('--sharp');
const softwareDecode=process.argv.includes('--software-decode');
if (softwareDecode) assert.notEqual(process.env.NOISE_TEST_BROWSER_SOFTWARE,'1','Keep GPU compositing enabled for this control');
const fullHeight=sharp?2160:1440;
installCleanup();
const host = await startDevUi({binary:process.env.NOISE_TEST_SERVER_BINARY, port:0, seed:'demo',env,
  streaming:'host', voice:false, sessionFile:false, log:()=>{}});
let viewer, child, done, output = '';
async function waitFor(label, expression) {
  for (let i=0; i<100; i++) {
    if (await viewer.evaluate(expression)) return;
    if (child?.exitCode != null) break;
    await sleep(120);
  }
  throw Error('Missing '+label);
}
async function click(selector) {
  const button = 'document.querySelector('+JSON.stringify(selector)+')';
  await waitFor(selector,'!!'+button+' && !'+button+'.disabled');
  await viewer.evaluate(button+'.click()');
}
function traceVideo() {
  // Keep the receiver only in this throwaway renderer for one final
  // counter snapshot, after the last scheduled picture. Never credit
  // a decoded or submitted frame as a video callback.
  const peers=[];
  window.RTCPeerConnection=class extends window.RTCPeerConnection {
    constructor(...args) { super(...args); peers.push(this); }
  };
  window.delivery=async()=>{
    const video=document.querySelector('.media-tile video');
    const track=video?.srcObject?.getVideoTracks()[0];
    const pc=peers.find(p=>p.getReceivers().some(r=>r.track===track));
    if (!pc || !track) return null;
    const reports=await pc.getStats(track);
    const inbound=[...reports.values()].filter(r=>r.type==='inbound-rtp' && r.kind==='video')
      .sort((a,b)=>(b.framesDecoded||0)-(a.framesDecoded||0))[0];
    if (!inbound) return null;
    const {framesReceived,framesDecoded,framesDropped,freezeCount,packetsLost,nackCount}=inbound;
    const {totalVideoFrames,droppedVideoFrames}=video.getVideoPlaybackQuality();
    return {framesReceived,framesDecoded,framesDropped,freezeCount,packetsLost,nackCount,totalVideoFrames,droppedVideoFrames};
  };
  const seen = new WeakSet();
  window.trace = [];
  window.tones = [];
  const ctx = new AudioContext({sampleRate:48000});
  const meter = ctx.createAnalyser();
  meter.fftSize=2048;
  meter.smoothingTimeConstant=0;
  const bins = new Float32Array(meter.frequencyBinCount);
  let input;
  setInterval(()=>{
    const sound = document.querySelector('audio[data-source="game"]');
    if (!sound?.srcObject || sound.paused || sound.muted) return;
    if (input?.mediaStream!==sound.srcObject) {
      input?.disconnect();
      input=ctx.createMediaStreamSource(sound.srcObject);
      input.connect(meter);
      ctx.resume();
    }
    meter.getFloatFrequencyData(bins);
    const loud = hz=>bins[Math.round(hz*meter.fftSize/ctx.sampleRate)] > -40;
    window.tones.push([performance.now(),loud(600),loud(1100)]);
  },25);
  function watch() {
    for (const video of document.querySelectorAll('.media-tile video')) {
      if (seen.has(video)) continue;
      seen.add(video);
      video.requestVideoFrameCallback(function sample(_, info) {
        video.requestVideoFrameCallback(sample);
        window.trace.push([info.rtpTimestamp,performance.now(),info.presentedFrames,info.width,info.height]);
      });
    }
  }
  new MutationObserver(watch).observe(document.body,{subtree:true,childList:true});
  watch();
}
function scoreAudio(samples,offset,epoch) {
  const tones=samples.map(([t,a,b])=>[t+offset-epoch,a,b]);
  // Omit warm-up and allow at most 250 ms for the previous sound to drain.
  for (const [from,to,hz] of [[2000,8000,600],[8250,8500,0],[8750,16000,1100],[16250,20000,600]]) {
    const interval=tones.filter(([t])=>t>=from && t<to);
    const matching=interval.filter(([,a,b])=>a===(hz===600) && b===(hz===1100));
    const gaps=[from,...matching.map(([t])=>t),to];
    const maxGap=Math.max(...gaps.slice(1).map((t,i)=>t-gaps[i]));
    console.log('Game audio',{from,to,hz,correct:matching.length,total:interval.length,maxGap});
    assert.ok(interval.length>=(to-from)/50 && matching.length===interval.length && maxGap<=100,
      'Unexpected game sound or missing observation');
  }
}
function score(trace,offset,epoch) {
  for (let i=1;i<trace.length;i++) {
    assert.ok(trace[i][0]>trace[i-1][0] && trace[i][1]>=trace[i-1][1],'Out-of-order frame');
  }
  const times = new Map(trace.map(([stamp,at,,width,height]) => [stamp, {at:at+offset-epoch,width,height}]));
  const phases = [[60,fullHeight],[60,fullHeight],[30,1080],[30,1080],[60,fullHeight]];
  let previous=0, ok=true;
  for (const [phase, [fps,height]] of phases.entries()) {
    const count=fps*4, ages=[];
    let gap=0, wrongSize=0;
    for (let i=0; i<count; i++) {
      const stamp=90000+phase*360000+i*(90000/fps);
      const frame=times.get(stamp);
      if (!frame) continue;
      if (frame.height!==height || frame.width!==height*16/9) wrongSize++;
      ages.push(frame.at-(stamp-90000)/90);
      gap=Math.max(gap,frame.at-previous);
      previous=frame.at;
    }
    ages.sort((a,b)=>a-b);
    const p95=ages[Math.ceil(.95*count)-1] ?? Infinity;
    const matched95=ages[Math.ceil(.95*ages.length)-1] ?? Infinity;
    gap=Math.max(gap,4000*(phase+1)-previous);
    console.log({phase,height,fps,observed:ages.length,count,wrongSize,matched95,p95,gap});
    ok &&= p95<=75 && gap<=250 && wrongSize===0 && ages[0]>=0;
  }
  assert.ok(ok,'Missed 75 ms all-picture p95, 250 ms gap, clock or size check');
}
try {
  const address=fs.readFileSync(host.logFile,'utf8').match(/Starting the Noise host on (127\.0\.0\.1:\d+)/)?.[1];
  assert.ok(address,'No loopback native listener');
  viewer=await launchBrowser({browser:'edge',label:'native-switch',headless:true,
    disableVideoDecodeAcceleration:softwareDecode});
  await viewer.navigate(host.signInUrl('mara'));
  await click('#channels button[data-id="'+host.channels.lounge+'"]');
  await click('.join-prompt [data-action=confirm-voice]');
  await waitFor('synthetic voice',"document.querySelector('.media-call')?.textContent.includes('Voice connected')");
  const available=await viewer.evaluate("RTCRtpReceiver.getCapabilities('video').codecs.map(c=>c.mimeType.toLowerCase())");
  let codec=preference;
  if (preference==='auto') {
    // Limit only the offered set, as on a sender without AV1. The viewer
    // reports its actual capabilities through the normal room API.
    const share=Object.assign(Object.create(ScreenShare.prototype),{
      room:()=>({streaming:true}),caps:{codecs:['h265','h264']},
      store:{host:(op,body)=>host.api('jamie',op,body)},
    });
    for (let attempt=0;attempt<15;attempt++) {
      const {preview,order}=await share.previewShare(host.channels.lounge,
        {codec:'auto',resolution:fullHeight,fps:60,bitrate:sharp?30:18},true);
      const states=preview?.decoder_states;
      if (states?.h264?.some(s=>s!=='unknown')) {
        console.log('Auto reports',states.h264,states.h265,'order',order);
        codec=order[0];
        break;
      }
      await sleep(200);
    }
    assert.ok(['h264','h265'].includes(codec),'Missing real decoder report');
    if (!available.includes('video/h265')) assert.equal(codec,'h264');
  }
  assert.ok(available.includes('video/'+codec),'Headless viewer lacks '+codec);
  await viewer.evaluate('('+traceVideo.toString()+')()');
  const login={address,pin:host.pin,session:host.members.jamie.token};
  child=spawn(binary,['--ignored','--exact','native_switch::emit_to_local_edge','--nocapture'],{
    windowsHide:true,stdio:['ignore','pipe','pipe'],
    env:{...process.env,...env,NOISE_TEST_H26X:JSON.stringify([login,host.channels.lounge,codec,sharp])},
    timeout:50000,
  });
  let delivery;
  for (const pipe of [child.stdout,child.stderr]) pipe.on('data',chunk=>{
    output+=chunk;
    if (!delivery && output.includes('sent=960')) {
      delivery=sleep(500).then(()=>viewer.evaluate('window.delivery()')).catch(()=>null);
    }
  });
  done=new Promise(resolve=>{
    child.once('error',()=>resolve(-1));
    child.once('close',resolve);
  });
  await click('.tile-watch:not(:disabled), .media-source [data-action="watch-stream"]:not(:disabled)');
  const origin=replayOrigin();
  const clock=await rendererClock(viewer,()=>performance.now()+origin);
  assert.equal(await done,0,'Native publisher failed');
  assert.match(output,/sent=960\b/);
  const epoch=Number(output.match(/epoch_us=(\d+)/)?.[1])/1000;
  const counters=await delivery;
  console.log('Final receiver counters',counters);
  const trace=await viewer.evaluate('window.trace');
  console.log(transport,codec,'clock RTT',clock.rttMs,'ms, callbacks',trace.length,'first',trace[0],'last',trace.at(-1));
  const reports=(await host.api('jamie','health',{op:'overview'})).video.client_samples.filter(s=>s.path==='viewer');
  console.log('Owner reports',reports.map(({codec,hardware,metrics:m})=>[codec,hardware,m.height,m.fps,m.compositor_fps,m.kbps,m.dropped,m.freezes,m.playback_dropped,m.playback_total]));
  assert.ok(reports.some(({metrics:m})=>m.playback_total>0 && m.playback_dropped>=0 &&
    m.playback_dropped<=m.playback_total && m.playback_total<=counters?.totalVideoFrames &&
    m.playback_dropped<=counters?.droppedVideoFrames),'No matching player counters in owner health');
  if (softwareDecode) assert.ok(reports.some(s=>s.hardware===false) && !reports.some(s=>s.hardware===true),
    'Browser did not confirm software decoding');
  scoreAudio(await viewer.evaluate('window.tones'),clock.offsetMs,epoch);
  score(trace,clock.offsetMs,epoch);
  assert.ok(counters?.framesDecoded>0,'Missing final receiver counters');
  assert.ok(reports.every(s=>s.codec===codec));
  assert.ok(reports[0]?.metrics.kbps>0,'Viewer report lacks initial rate delta');
  for (const [height,rate] of [[fullHeight,60],[1080,30]]) {
    assert.ok(reports.some(({metrics:m})=>m.height===height && m.kbps>0 &&
      Math.abs(m.fps-rate)<=2 && Math.abs(m.compositor_fps-rate)<=2),
      'No owner sample at '+height+'p'+rate);
  }
  assert.equal(new Set(reports.map(s=>s.generation)).size,1);
  assert.ok(reports.length>=3,'Missing viewer reports');
} finally {
  if (child && child.exitCode==null) child.kill();
  await done;
  console.log(output.trim());
  try { await viewer?.close(); } finally { await host.close(); }
}
