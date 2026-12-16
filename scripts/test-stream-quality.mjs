import test from 'node:test';
import assert from 'node:assert/strict';
import {setImmediate as flush} from 'node:timers/promises';
import {qualityReporter, qualitySample} from '../src/browser/stream-quality.mjs';
import {clientQualityRows, relayQualitySamples, relayQueuePeaks} from '../src/browser/health.mjs';

const room = {channel:2, qualityReports:true};
const track = {track:21,generation:12};
const newLeg = () => ({options:{fps:60, bitrate:18}, allocation:{effective_kbps:18000}, metrics:{fps:60}});
function fixture(transport,gamePeer) {
  const calls = [];
  const store = {cancel:new AbortController(),host(...args) { calls.push(args); return transport?.(); }};
  let now = 0, enabled = true;
  const report = qualityReporter(store,()=>enabled,()=>now,undefined,gamePeer);
  return {calls, store, report, setTime(t){now=t;},enable(value){enabled=value;}};
}

test('only a selected game receiver on a capable host adds interval counters to viewer reports',async()=>{
  const leg={connected:true};
  let time=0, reads=0, id=1, selected=leg;
  const pc={getStats:async()=>{
    reads++;
    return [{type:'inbound-rtp',kind:'audio',ssrc:id,timestamp:time,jitter:0.003,
      concealedSamples:480*time/5000,packetsLost:0,jitterBufferDelay:time/1000*48000*0.02,
      jitterBufferEmittedCount:time/1000*48000,audioLevel:0.31337,trackIdentifier:'private'}];
  }};
  const {report,calls,setTime,enable}=fixture(null,view=>view===selected?pc:null);
  const tick=async(t,gameReports=true)=>{
    setTime(time=t);
    leg.stats={fps:60};
    report({...room,gameReports},leg,track,false);
    await flush();
    return calls.at(-1)?.[1].sample.metrics;
  };
  await tick(0,false);
  assert.equal(reads,0);
  const base={fps:60,min_fps:60,game_jitter_ms:3};
  assert.deepEqual(await tick(5000),base);
  await tick(6000);
  assert.equal(reads,1);
  const metrics=await tick(10000);
  assert.deepEqual(metrics,{...base,game_concealed_ms:10,game_buffer_ms:20,game_lost:0});
  const rows=clientQualityRows([{path:'viewer',leg:1,track:21,codec:'h264',at_ms:10000,metrics}],10000);
  assert.match(rows[0][1],/game audio buffer 20 ms/);
  assert.match(rows[0][1],/game audio concealed since last report 10 ms/);
  id++;
  assert.deepEqual(await tick(15000),base);
  report.pause();
  assert.deepEqual(await tick(20000),base);
  selected=null;
  assert.deepEqual(await tick(25000),{fps:60,min_fps:60});
  selected=leg;
  assert.deepEqual(await tick(30000),base);
  enable(false);
  await tick(35000);
  assert.equal(reads,5);
  assert.equal(calls.length,7);
  assert.doesNotMatch(JSON.stringify(calls),/private|audioLevel|ssrc|concealedSamples/);
});

test('late game stats cannot follow a new peer or cross opt-out, and a stuck peer cannot block video',async()=>{
  const leg={connected:true}, catalog={...room,gameReports:true};
  let resolve,reads=0;
  const pc={getStats:()=>new Promise(done=>{reads++;resolve=done;})};
  let selected=pc;
  const {report,calls,setTime}=fixture(null,()=>selected);
  const tick=async t=>{
    setTime(t);
    leg.stats={fps:30};
    report(catalog,leg,track,false);
    await flush();
  };
  const row={type:'inbound-rtp',kind:'audio',ssrc:2,timestamp:1,jitter:0.02};
  await tick(0);
  selected=null;
  resolve([row]);
  await flush();
  assert.deepEqual(calls[0][1].sample.metrics,{fps:30,min_fps:30});
  selected=pc;
  await tick(5000);
  await new Promise(done=>setTimeout(done,210));
  assert.equal(calls.length,2);
  await tick(10000);
  assert.equal(reads,2,'a pending read cannot accumulate new calls');
  assert.equal(calls.length,3,'video can still report on schedule');
  resolve([row]);
  await flush();
  await tick(15000);
  assert.equal(reads,3);
  report.reset();
  resolve([row]);
  await flush();
  assert.equal(calls.length,3);
});

test('cached and reordered game snapshots cannot relabel old jitter or roll back the baseline',async()=>{
  const leg={connected:true};
  const times=[10000,10000,5000,10000,30000,35000];
  const pc={getStats:async()=>[{type:'inbound-rtp',kind:'audio',ssrc:2,timestamp:times.shift(),
    jitter:0.02,concealedSamples:480}]};
  const {report,calls,setTime}=fixture(null,()=>pc);
  for (const t of [0,5000,10000,15000,20000,25000]) {
    setTime(t);
    leg.stats={fps:30};
    report({...room,gameReports:true},leg,track,false);
    await flush();
  }
  const readings=calls.map(c=>c[1].sample.metrics);
  assert.deepEqual(readings.map(m=>m.game_jitter_ms),[20,undefined,undefined,undefined,20,20]);
  assert.deepEqual(readings.map(m=>m.game_concealed_ms),[undefined,undefined,undefined,undefined,undefined,0]);
});

test('browser samples contain only known measurements, never titles or encoder names',()=>{
  const sender = {...newLeg(), browserReason:'probe_failed', title:'private', session:'private'};
  const s = qualitySample({fps:24, mbps:3.72, captureWidth:2560, captureHeight:1440, width:960,height:540,
    captureFps:60, targetKbps:4200, availableKbps:24000, rttMs:16.1, lossPct:1.55,
    scale:2.666, encodeMs:3.5, hw:true, reason:'bandwidth', device:'private', codec:'private'},sender);
  assert.deepEqual(s,{path:'browser',browser_reason:'probe_failed',state:'bandwidth',hardware:true,metrics:{
    width:960,height:540,fps:24,kbps:3720,requested_fps:60,requested_kbps:18000,grant_kbps:18000,
    target_kbps:4200,capture_fps:60,capture_width:2560,capture_height:1440,available_kbps:24000,
    scale_pct:267,encode_us:3500,rtt_ms:16,loss_bp:155}});
  assert.deepEqual(qualitySample({reason:'private',fps:NaN,mbps:-1, hw:'private',lossPct:Infinity},
    {browserReason:'private'}),{path:'browser',metrics:{}});
});

test('native NVENC preserves zeroes and keeps host and peer limits separate',()=>{
  assert.deepEqual(qualitySample({fps:0,mbps:0,host_grant_kbps:0,uplink_ceiling_kbps:30000,
    viewer_ceiling_kbps:12000,effective_kbps:0}, {...newLeg(),nativeReady:true}),
    {path:'nvenc',metrics:{fps:0,kbps:0,requested_fps:60,requested_kbps:18000,grant_kbps:0,
      viewer_kbps:12000,uplink_kbps:30000,target_kbps:0}});
});

test('native pipeline retains one slow frame, accounts for each fresh interval once and respects host capability', async()=>{
  const {report, calls, setTime, enable} = fixture();
  const leg = {...newLeg(), nativeReady:true};
  const capable = {...room, pipelineReports:true};
  const peak = {total_us:211000,rate_us:500,input_us:205000,submit_us:1000,output_us:4500};
  const good = {total_us:12000,rate_us:0,input_us:1500,submit_us:500,output_us:10000};
  const tick = async (time, frame, to=capable) => {
    setTime(time);
    leg.metrics = {fps:frame === peak ? 5 : 60, pipeline:{
      span_ms:1000, peak:{...frame,private:'never forward'}, title:'never forward',
      fresh:0, repeats:10, capture_age_ms:time, minimized:true,
      queue_cuts:0, miss_cuts:1, rollbacks:0, drains:1,
      expired:1, short:2, failed:0, late:1, delivered:10, skipped:3,
      max_queue_us:1000, max_ack_us:frame === peak ? 55000 : 10000,
      rtt_ms:12,sent_packets:300,lost_packets:1,
    }};
    report(to,leg,track,true);
    report(to,leg,track,true);
    await flush();
    return calls.at(-1)[1].sample;
  };
  assert.equal((await tick(0,good,room)).pipeline,undefined);
  await tick(1000,peak);
  const sample = await tick(5000,good);
  assert.equal(calls.length,2);
  assert.deepEqual(sample.pipeline,{span_ms:2000,peak,expired:2,short:4,failed:0,late:2,
    fresh:0,repeats:20,capture_age_ms:5000,minimized:true,
    queue_cuts:0,miss_cuts:2,rollbacks:0,drains:2,
    delivered:20,skipped:6,max_queue_us:1000,max_ack_us:55000,rtt_ms:12,sent_packets:600,lost_packets:2});
  const text = clientQualityRows([{...sample,leg:1,at_ms:5000,codec:'h265'}],5000)[0][1];
  assert.match(text,/0 fresh, 20 repeated.*shared window minimized/);
  assert.match(text,/2 cuts for late or failed sends.*2 temporary queue drains/);
  assert.match(text,/slowest frame 211.*GPU input 205.*output wait 4[.,]5/);
  assert.match(text,/expired before send.*slowest ACK 55.*QUIC RTT 12 ms.*declared lost 2/);
  await tick(6000,peak);
  leg.switching = {};
  await tick(7000,peak);
  leg.switching = null;
  assert.deepEqual((await tick(10000,good)).pipeline.peak,good);
  assert.equal((await tick(15000,good,room)).pipeline,undefined);
  enable(false);
  await tick(20000,peak);
  assert.equal(calls.length,4);
});

test('a sample taken during a switch cannot describe the committed settings', async()=>{
  const {report,calls}=fixture();
  const leg={...newLeg(),switching:{id:1}};
  report(room,leg,track,true);
  leg.switching=null;
  leg.options.fps=30;
  report(room,leg,track,true);
  await flush();
  assert.equal(calls.length,0);
  leg.metrics={fps:29};
  report(room,leg,track,true);
  await flush();
  assert.equal(calls.length,1);
  assert.equal(calls[0][1].sample.metrics.fps,29);
  assert.equal(calls[0][1].sample.metrics.requested_fps,30);
});

test('a completed startup pause survives the first counter baseline without an early POST',async()=>{
  const {report,calls,setTime}=fixture();
  const view={connected:true,vfcSupported:true};
  const sample=()=>report({...room,gapReports:true},view,track,false);
  sample();
  report.frame(view,50);
  setTime(1000);
  view.stats={intervalMs:0};
  sample();
  await flush();
  assert.equal(calls.length,0);
  report.frame(view,1800);
  setTime(2000);
  view.stats={intervalMs:1000,fps:10};
  sample();
  await flush();
  assert.equal(calls[0][1].sample.metrics.max_callback_gap_ms,1750);
});

test('a visible callback gap spans an RTP reset and sampling resumes immediately',async()=>{
  const {report,calls,setTime}=fixture();
  const view={connected:true,vfcSupported:true};
  const tick=async(at,intervalMs)=>{
    setTime(at);
    view.stats={intervalMs,fps:30};
    report({...room,gapReports:true},view,track,false);
    await flush();
  };
  await tick(0,1000);
  report.frame(view,100);
  report.frame(view,3100);
  await tick(3200,0);
  report.frame(view,3300);
  await tick(5000,1000);
  assert.equal(calls[1][1].sample.metrics.max_callback_gap_ms,3000);
  report.frame(view,5100);
  await tick(9100,4100);
  report.frame(view,9200);
  await tick(10200,1100);
  assert.equal(calls[2][1].sample.metrics.max_callback_gap_ms,4100);
});

test('only the final reporting window of transport backoff retains callback gaps',async()=>{
  let first=true;
  const {report,calls,setTime}=fixture(()=>{if(first){first=false;throw Error('offline');}});
  const view={connected:true,vfcSupported:true};
  const tick=async at=>{
    setTime(at);
    view.stats={fps:30,intervalMs:1000};
    report({...room,gapReports:true},view,track,false);
    await flush();
  };
  await tick(0);
  report.frame(view,10);
  report.frame(view,5000);
  await tick(25000);
  report.frame(view,25100);
  report.frame(view,25700);
  await tick(30000);
  assert.equal(calls[1][1].sample.metrics.max_callback_gap_ms,600);
});

test('unknown recent packet loss does not reuse a session average',()=>{
  assert.equal(qualitySample({loss:3,recentLoss:null}).metrics.loss_bp,undefined);
  assert.equal(qualitySample({loss:3}).metrics.loss_bp,300);
});

test('callback gaps require host support, continuous visibility and fresh consent',async()=>{
  const {report,calls,setTime}=fixture();
  const view={connected:true,vfcSupported:true};
  const capable={...room,gapReports:true};
  const send=async(at,to=capable,state='active')=>{
    setTime(at);
    view.stats={fps:60,playbackState:state};
    report(to,view,track,false);
    await flush();
    return calls.at(-1)[1].sample.metrics;
  };
  const frames=(...times)=>times.forEach(at=>report.frame(view,at));
  await send(0,room);
  frames(10,1100);
  assert.equal((await send(5000)).max_callback_gap_ms,undefined);
  frames(5010,5027,5657.8,5674,null,9000,9017);
  const metrics=await send(10000);
  assert.equal(metrics.max_callback_gap_ms,631);
  const rows=clientQualityRows([{path:'viewer',leg:9,at_ms:10000,codec:'h264',metrics:{...metrics,freeze_ms:401}}],10000);
  assert.match(rows[0][1],/longest callback gap 631 ms .*total freeze time 401 ms/);
  frames(10001,10021);
  await send(11000,capable,'hidden');
  frames(12000,13600);
  assert.equal((await send(15000)).max_callback_gap_ms,undefined);
  frames(15020,15130);
  report.pause();
  frames(18000);
  assert.equal((await send(20000)).max_callback_gap_ms,undefined);
  frames(20100,20300);
  report.reset();
  frames(21200,21400);
  assert.equal((await send(22000)).max_callback_gap_ms,undefined);
  frames(22100,22120);
  assert.equal((await send(27000,room)).max_callback_gap_ms,undefined);
});

test('viewer interval preserves transient stalls and rejects stale repeated samples',async()=>{
  const {report, calls, setTime} = fixture();
  const view = {connected:true,stats:{fps:60,msSinceDecoded:15}};
  report(room,view,track,false);
  await flush();
  setTime(1100);
  view.stats={fps:0,msSinceDecoded:1090};
  report(room,view,track,false);
  setTime(4999);
  view.stats={fps:59,msSinceDecoded:12};
  report(room,view,track,false);
  assert.equal(calls.length,1);
  setTime(5000);
  report(room,view,track,false);
  assert.equal(calls.length,1);
  view.stats={fps:60,freezesDur:1.08,playbackState:'active',recentLoss:0,loss:3,msSinceDecoded:17};
  report(room,view,track,false);
  await flush();
  assert.equal(calls.length,2);
  assert.equal(calls[1][0],'streaming');
  assert.deepEqual(calls[1][1],{op:'report_quality',channel:2,...track,sample:{path:'viewer',state:'active',
    metrics:{fps:60,frame_age_ms:17,freeze_ms:1080,loss_bp:0,min_fps:0,max_frame_age_ms:1090}}});
  assert.equal(calls[1][2].purge,false);
});

test('legacy host, missing generation, opt out and signed-out client never send',async()=>{
  const {report,calls,enable,store} = fixture();
  const sender = newLeg();
  report({channel:2},sender,track,true);
  report(room,sender,{track:21},true);
  enable(false);
  report(room,sender,track,true);
  await flush();
  assert.equal(calls.length,0);
  enable(true);
  report(room,sender,track,true);
  store.cancel.abort();
  await flush();
  assert.equal(calls.length,0);
});

test('failed and outstanding requests are isolated per leg and publication',async()=>{
  let resolve;
  const {report,calls,setTime} = fixture(()=> {
    if (calls.length===1) return new Promise(r=>{resolve=r;});
    throw Error('refused');
  });
  const a = newLeg(), b = newLeg();
  const send = (leg, gen=12)=>{leg.metrics={fps:60}; report(room,leg,{...track,generation:gen},true);};
  send(a);send(b);
  await flush();
  setTime(5000);
  send(a);send(b);
  await flush();
  assert.equal(calls.length,2);
  resolve();
  await flush();
  send(a);send(b,13);
  await flush();
  assert.equal(calls.length,4);
  setTime(34999);send(a);
  await flush();
  assert.equal(calls.length,4);
  setTime(35000);send(a);
  await flush();
  assert.equal(calls.length,5);
});

test('revoking diagnostics cancels pending requests and discards queued and interval observations',async()=>{
  const {report,enable,calls,setTime} = fixture(()=>new Promise(()=>{}));
  const a=newLeg(), b=newLeg();
  report(room,a,track,true);
  await flush();
  a.metrics={fps:2};
  report(room,a,track,true);
  report(room,b,track,true);
  enable(false);
  report.reset();
  enable(true);
  await flush();
  assert.equal(calls.length,1);
  assert.ok(calls[0][2].signal.aborted);
  setTime(1100);
  a.metrics={fps:55};
  report(room,a,track,true);
  await flush();
  assert.equal(calls.length,2);
  assert.equal(calls[1][1].sample.metrics.min_fps,55);
  report.reset();
});

test('a replaced publisher cannot inherit an older in-flight request or stale metrics',async()=>{
  const {report,calls} = fixture(()=>new Promise(()=>{}));
  const a=newLeg();
  report(room,a,track,true);
  await flush();
  const next={...track,generation:track.generation+1};
  report(room,a,next,true);
  await flush();
  assert.ok(calls[0][2].signal.aborted);
  assert.equal(calls.length,1);
  a.metrics={fps:51};
  report(room,a,next,true);
  await flush();
  assert.equal(calls[1][1].generation,next.generation);
  assert.equal(calls[1][1].sample.metrics.fps,51);
  report.reset();
});

test('native playback reports its own watch id and separates decode and display rates', async()=>{
  const {report,calls}=fixture();
  const view={connected:true,nativeWatchId:71,stats:{fps:60,compositorFps:58,hw:true,mbps:10,intervalMs:1000}};
  report(room,view,track,false);
  await flush();
  const {sample}=calls[0][1];
  assert.equal(sample.watch_id,71);
  assert.equal(sample.path,'viewer');
  assert.equal(sample.metrics.fps,60);
  assert.equal(sample.metrics.compositor_fps,58);
  assert.equal(sample.metrics.kbps,10000);
  for(const [transport,label] of [['native','Native viewer'],['webrtc','WebRTC viewer'],[undefined,'Viewer']]){
    const [row]=clientQualityRows([{...sample,viewer_transport:transport,leg:2,track:21,codec:'h265',at_ms:1000}],1000);
    assert.ok(row[0].startsWith(label+' #2'));
  }
  report.reset();
});

test('a new watch on the same publication starts a new reporting interval', async()=>{
  const {report,calls}=fixture();
  const view={connected:true,peer:{watchId:123},stats:{fps:30}};
  report(room,view,track,false);
  await flush();
  view.stats={fps:1};
  report(room,view,track,false);
  view.peer={watchId:456};
  view.stats={fps:60};
  report(room,view,track,false);
  await flush();
  assert.deepEqual(calls.map(c=>[c[1].sample.watch_id,c[1].sample.metrics.min_fps]),[[123,30],[456,60]]);
});

test('slow ICE and premature zero dimensions do not consume the first report', async()=>{
  const {report,calls,setTime}=fixture();
  const view={stats:{width:0,height:0,fps:0}};
  report(room,view,track,false);
  await flush();
  assert.equal(calls.length,0);
  setTime(1100);
  view.connected=true;
  view.stats={width:0,height:0,fps:0};
  report(room,view,track,false);
  await flush();
  assert.deepEqual(calls[0][1].sample.metrics,{fps:0,min_fps:0});
});

test('viewer reports start with comparable counters and preserve genuine stalls',async()=>{
  const {report,calls,setTime}=fixture();
  const view={connected:true,sampleWindow:[],stats:{fps:74,mbps:null}};
  report(room,view,track,false);
  setTime(50);
  view.sampleWindow.push({dtMs:50});
  view.stats={fps:10,mbps:1};
  report(room,view,track,false);
  await flush();
  assert.equal(calls.length,0);
  setTime(1050);
  view.sampleWindow.push({dtMs:1000});
  view.stats={fps:60,mbps:18,compositorFps:59};
  report(room,view,track,false);
  await flush();
  assert.deepEqual(calls[0][1].sample.metrics,{fps:60,min_fps:60,kbps:18000,compositor_fps:59});
  const stalled={connected:true,sampleWindow:[],stats:{fps:0,sustainedFreeze:true,playbackState:'stalled'}};
  report(room,stalled,track,false);
  await flush();
  assert.equal(calls[1][1].sample.state,'stalled');
  assert.equal(calls[1][1].sample.metrics.fps,0);
});

test('browser baselines and stale intervals cannot spend a slot or mix pre-switch pressure',async()=>{
  const {report,calls,setTime}=fixture();
  const leg=newLeg();
  async function send(time,intervalMs,fps,packetDelayMs) {
    setTime(time);
    leg.metrics={intervalMs,fps,packetDelayMs};
    report({...room,pressureReports:true},leg,track,true);
    await flush();
  }
  await send(0,0,81,0);
  assert.equal(calls.length,0);
  await send(1000,1000,60,8);
  await send(2000,1000,4,150);
  await send(3000,0,0,0);
  await send(4000,1000,59,9);
  await send(6000,1000,60,3);
  assert.equal(calls[1][1].sample.metrics.min_fps,59);
  assert.equal(calls[1][1].sample.metrics.max_packet_delay_ms,9);
  await send(15000,9000,5,280);
  assert.equal(calls.length,2);
  await send(16000,1000,60,4);
  assert.equal(calls[2][1].sample.metrics.max_packet_delay_ms,4);
});

test('a short offline blip cancels transport without bypassing the five-second limit',async()=>{
  let now=0, online=true;
  const calls=[];
  const report=qualityReporter({cancel:new AbortController(),host(...args){
    calls.push(args);
    return new Promise(()=>{});
  }},()=>true,()=>now,()=>online);
  const leg=newLeg();
  async function tick(time,fps) {
    now=time;
    leg.metrics={fps};
    report(room,leg,track,true);
    await flush();
  }
  await tick(0,60);
  online=false;
  report.pause();
  assert.ok(calls[0][2].signal.aborted);
  await tick(1000,1);
  online=true;
  await tick(2000,50);
  assert.equal(calls.length,1);
  await tick(5000,60);
  assert.equal(calls[1][1].sample.metrics.min_fps,50);
  report.reset();
});

test('receiver resets the sampling window on counter rollback, stream replacement and stale polls',async()=>{
  const {recordReceiverSample}=await import('../src/browser/streaming.mjs');
  const view={video:{},publication:{codec:'h264'}};
  function tick(timestamp,framesDecoded,ssrc=1) {
    const stats={id:'a',timestamp,ssrc,type:'inbound-rtp',kind:'video',bytesReceived:framesDecoded*1000,framesDecoded};
    recordReceiverSample(view,new Map([['a',stats]]),{blocked:false,wallNow:timestamp});
  }
  tick(0,10);
  tick(1000,70);
  assert.equal(view.stats.mbps,0.48);
  for(const [at,count,ssrc] of [[2000,1,1],[4000,100,2],[14000,250,2]]) {
    tick(at,count,ssrc);
    assert.equal(view.sampleWindow.length,0);
    assert.equal(view.stats.mbps,null);
    tick(at+1000,count+60,ssrc);
    assert.equal(view.stats.fps,60);
    assert.equal(view.sampleWindow.length,1);
  }
});

test('brief uplink loss survives a zero latest reading on supporting hosts only',async()=>{
  const {report,calls,setTime}=fixture();
  const leg=newLeg();
  const capable={...room,lossPeakReports:true};
  async function send(time,lossPct,to=capable) {
    setTime(time);
    leg.metrics={fps:30,lossPct};
    report(to,leg,track,true);
    await flush();
    return calls.at(-1)[1].sample.metrics;
  }
  assert.equal((await send(0,0,room)).max_loss_bp,undefined);
  await send(1000,19.140625);
  await send(2000,21.484375);
  const metrics=await send(6000,0);
  assert.equal(metrics.loss_bp,0);
  assert.equal(metrics.max_loss_bp,2148);
  const rows=clientQualityRows([{path:'browser',leg:1,at_ms:6000,codec:'h264',metrics}],6000);
  assert.match(rows[0][1],/uplink loss 0% .*peak uplink loss 21.48%/);
  assert.equal((await send(11000,0)).max_loss_bp,0);
  await send(12000,14);
  assert.equal((await send(16000,1,room)).max_loss_bp,undefined);
  assert.equal((await send(21000,null)).max_loss_bp,undefined);
});

test('browser H.264 pressure reports keep queue peaks between samples only on capable hosts',async()=>{
  const {report,calls,setTime,enable}=fixture();
  const capable={...room,pressureReports:true};
  const leg=newLeg();
  async function send(to,at,packetDelayMs,qp,codec='h264') {
    setTime(at);
    leg.metrics={fps:60,packetDelayMs,qp,codec};
    report(to,leg,track,true);
    await flush();
  }
  await send(room,0,20,30);
  const fields=i=>calls[i][1].sample.metrics;
  assert.equal(fields(0).max_packet_delay_ms,undefined);
  assert.equal(fields(0).h264_qp,undefined);
  await send(capable,1000,250,51);
  await send(capable,5000,3,47.6);
  assert.equal(fields(1).packet_delay_ms,3);
  assert.equal(fields(1).max_packet_delay_ms,250);
  assert.equal(fields(1).h264_qp,48);
  const row=clientQualityRows([{path:'browser',codec:'h264',leg:1,track:21,at_ms:5000,metrics:fields(1)}],5000)[0][1];
  assert.match(row,/send queue 3 ms .*peak 250 ms .*H\.264 QP 48/);
  await send(capable,10000,0,52);
  assert.equal(fields(2).max_packet_delay_ms,0);
  assert.equal(fields(2).h264_qp,undefined);
  await send(capable,11000,201,48);
  enable(false);
  await send(capable,12000,500,40);
  enable(true);
  await send(capable,13000,4,30,'vp9');
  assert.equal(fields(3).max_packet_delay_ms,4);
  assert.equal(fields(3).h264_qp,undefined);
  await send(capable,14000,250,51);
  await send(room,18000,1,25);
  assert.equal(fields(4).max_packet_delay_ms,undefined);
});

test('playback counters are opt-in by host, bounded and sampled only on due reports',async()=>{
  const {report,calls,setTime,enable}=fixture();
  const capable={...room,playbackReports:true};
  let reads=0, dropped=38;
  const view={connected:true,video:{getVideoPlaybackQuality(){
    reads++;
    return {droppedVideoFrames:dropped,totalVideoFrames:960,extra:'private'};
  }}};
  async function send(to,at) {
    setTime(at);
    view.stats={fps:60,dropped:0};
    report(to,view,track,false);
    await flush();
  }
  await send(room,0);
  assert.equal(reads,0);
  assert.equal(calls[0][1].sample.metrics.playback_total,undefined);
  await send(capable,1000);
  assert.equal(reads,0);
  await send(capable,5000);
  assert.equal(reads,1);
  assert.deepEqual(calls[1][1].sample.metrics,{fps:60,min_fps:60,dropped:0,playback_dropped:38,playback_total:960});
  dropped=961;
  await send(capable,10000);
  assert.equal(calls[2][1].sample.metrics.playback_dropped,undefined);
  enable(false);
  await send(capable,15000);
  assert.equal(reads,2);
});

test('drop only the impossible fields at the host metric limits',()=>{
  assert.deepEqual(qualitySample({width:16385,height:16384,captureWidth:0,captureHeight:16385,
    fps:1001,captureFps:2000,lossPct:101,mbps:2},{options:{fps:1001}}).metrics,
    {height:16384,kbps:2000});
  assert.deepEqual(qualitySample({compositorFps:2000,fps:1000,loss:100}).metrics,
    {fps:1000,loss_bp:10000});
});

test('a transport ignoring abort cannot block later samples or cancel a replacement',async(t)=>{
  const timers=[];
  t.mock.method(globalThis,'setTimeout',(fn,ms)=>{
    assert.equal(ms,3000);
    timers.push(fn);
  });
  let rejectOld;
  const {report,calls,setTime}=fixture(()=>new Promise((_,reject)=>{
    rejectOld ??= reject;
  }));
  const sender=newLeg();
  const send=async at=>{
    setTime(at);
    sender.metrics={fps:60};
    report(room,sender,track,true);
    await flush();
  };
  await send(0);
  setTime(3000);
  timers[0]();
  assert.ok(calls[0][2].signal.aborted);
  await send(32999);
  assert.equal(calls.length,1);
  await send(33000);
  assert.equal(calls.length,2);
  rejectOld(new Error('late rejection'));
  await flush();
  await send(39000);
  assert.equal(calls.length,2);
  report.reset();
  assert.ok(calls[1][2].signal.aborted);
});

test('cancelling one watch aborts its pending request and leaves the other leg alone',async()=>{
  const {report,calls}=fixture(()=>new Promise(()=>{}));
  const a={connected:true,stats:{fps:30}}, b=newLeg();
  report(room,a,track,false);
  report(room,b,track,true);
  await flush();
  report.stop(a);
  assert.equal(calls[0][2].signal.aborted,true);
  assert.equal(calls[1][2].signal.aborted,false);
  report.reset();
  assert.equal(calls[1][2].signal.aborted,true);
});

test('legacy bridge, missing helper and failed encoder checks have separate causes',async(t)=>{
  const {ScreenShare}=await import('../src/browser/screen-share.mjs');
  const before=globalThis.window;
  t.after(()=>{if(before) globalThis.window=before; else delete globalThis.window;});
  const check=async(state,modern)=>{
    const bridge={startNativeShare(){},getState:async()=>state};
    if(modern) for(const key of ['openSharePicker','closeSharePicker','listShareSources','selectShareSource','updateNativeShare','cancelShareUpdate'])
      bridge[key]=()=>{};
    globalThis.window={__noiseDesktop:bridge,addEventListener(){}};
    const share=new ScreenShare({cancel:new AbortController()}, {}, ()=>{});
    share.draw=()=>{};
    await flush();
    return share.nativeCheck;
  };
  assert.equal(await check({nativeShareAvailable:true},false),'bridge_outdated');
  assert.equal(await check({nativeShareAvailable:true},true),'probe_failed');
  assert.equal(await check({nativeShareAvailable:false},true),'helper_missing');
  assert.equal(await check({nativeShareAvailable:true,streaming:{version:1,codecs:['h264']}},true),null);
});

test('owner can distinguish browser resizing from requested downscaling',()=>{
  const sender={leg:4,at_ms:1000,track:21,path:'browser',codec:'h264'};
  const row=metrics=>clientQualityRows([{...sender,metrics}],1000)[0][1];
  const full={capture_width:1280,capture_height:720,width:1280,height:720,scale_pct:100};
  assert.equal(row(full),'1280×720');
  assert.equal(row({...full,width:640,height:360}),'capture 1280×720 → encoded 640×360 · requested downscale 1×');
  assert.equal(row({...full,width:640,height:360,scale_pct:200}),'capture 1280×720 → encoded 640×360 · requested downscale 2×');
  assert.equal(row({capture_width:1280,capture_height:720}),'capture 1280×720');
});

test('owner relay rows expire on the host clock even with older hosts and keep simultaneous tracks',()=>{
  const first={leg:8,track:21,at_ms:1000};
  const other={...first,track:22,at_ms:999};
  const samples=[first,other,{...first,at_ms:800},{...first,leg:9,at_ms:400000}];
  assert.deepEqual(relayQualitySamples(samples,299999),[first,other]);
  assert.deepEqual(relayQualitySamples(samples,300999),[first]);
  assert.deepEqual(relayQualitySamples(samples,301000),[]);
});

test('owner keeps queue spikes after drain but excludes stale, future and unrelated readings',()=>{
  const sample = {leg:1,track:21,at_ms:1000,queue_ms:0,peak_queue_ms:383};
  const peaks = relayQueuePeaks([sample, {...sample,at_ms:61000,peak_queue_ms:0},
    {...sample,at_ms:999,peak_queue_ms:400}, {...sample,at_ms:61001,peak_queue_ms:500},
    {...sample,leg:2,peak_queue_ms:4}, {leg:1,track:22,at_ms:2000,queue_ms:35}], 61000);
  assert.deepEqual([...peaks], [['1/21',383], ['2/21',4], ['1/22',35]]);
  assert.equal(relayQueuePeaks([sample],61001).size,0);
});

test('owner display shows only the latest report per leg and expires old readings',()=>{
  const sender={leg:5,at_ms:400001,track:21,path:'browser',codec:'h264',browser_reason:'probe_failed',
    metrics:{fps:0, min_fps:0, capture_fps:60,kbps:0}};
  const viewer={...sender,leg:6,path:'viewer',at_ms:400000,metrics:{fps:30,compositor_fps:26,freezes:2,dropped:0,playback_dropped:38,playback_total:960}};
  const rows=clientQualityRows([sender,{...sender,at_ms:400000,metrics:{fps:10}},viewer],400001);
  assert.equal(rows.length,2);
  assert.match(rows[0][0],/Browser sender #5 .*H264/);
  assert.match(rows[0][1],/probe failed .*capture 60 fps .*encoded 0 fps .*payload 0 kbps/);
  assert.match(rows[1][1],/decoded 30 fps .*compositor 26 fps .*2 freezes/);
  assert.match(rows[1][1],/0 WebRTC drops .*player dropped 38 of 960/);
  assert.deepEqual(clientQualityRows([sender],700001),[]);
  assert.deepEqual(clientQualityRows(undefined,0),[]);
});

test('buffer durations follow interval deltas, remain unknown in a stall, and reset per SSRC', async()=>{
  const {recordReceiverSample} = await import('../src/browser/streaming.mjs');
  const view={video:{},publication:{codec:'h264'}};
  const tick=(id,timestamp,n,delay)=>{
    const inbound={id,timestamp,type:'inbound-rtp',kind:'video',bytesReceived:n*1000,framesDecoded:n,
      jitterBufferEmittedCount:n,jitterBufferDelay:delay,jitterBufferTargetDelay:delay*0.8,
      jitterBufferMinimumDelay:delay*0.5};
    recordReceiverSample(view,new Map([[id,inbound]]),{blocked:false, wallNow:timestamp});
    return qualitySample(view.stats,null).metrics;
  };
  view.compositorFrames=80;
  assert.equal(tick('a',1000,100,10).buffer_ms,100);
  view.compositorFrames=106;
  const recent=tick('a',2000,150,11);
  assert.equal(recent.compositor_fps,26);
  assert.equal(recent.buffer_ms,20);
  assert.equal(recent.buffer_target_ms,16);
  assert.equal(recent.buffer_min_ms,10);
  const stalled=tick('a',3000,150,11);
  assert.equal(stalled.buffer_ms,undefined);
  assert.equal(stalled.compositor_fps,undefined);
  view.compositorFrames=150;
  const switched=tick('b',4000,20,1);
  assert.equal(switched.buffer_ms,50);
  assert.equal(switched.compositor_fps,undefined);
});

test('submission cadence uses the callback clock independently of stats polling', async()=>{
  const {recordReceiverSample}=await import('../src/browser/streaming.mjs');
  const view={video:{},vfcSupported:true,publication:{codec:'h264'}};
  function tick(timestamp,compositorAt,count) {
    Object.assign(view,{compositorFrames:count,compositorAt,lastPresentedAt:compositorAt});
    const inbound={id:'a',timestamp,type:'inbound-rtp',kind:'video',bytesReceived:count*1000,framesDecoded:count};
    recordReceiverSample(view,new Map([['a',inbound]]),{blocked:false, wallNow:timestamp});
    return view.stats.compositorFps;
  }
  assert.equal(tick(1000,950,60),null);
  assert.equal(tick(2000,1550,96),60);
  assert.equal(tick(3000,2950,180),60);
  assert.equal(tick(4000,3000,183),null);
  assert.equal(tick(5000,4950,300),null);
});

test('receiver reports decoded deltas even when the browser fps field lags or the counter resets', async()=>{
  const {recordReceiverSample}=await import('../src/browser/streaming.mjs');
  const view={video:{},publication:{codec:'h264'}};
  function tick(timestamp,framesDecoded,framesPerSecond=60) {
    const stats={id:'a',timestamp,type:'inbound-rtp',kind:'video',bytesReceived:timestamp,framesDecoded,framesPerSecond};
    recordReceiverSample(view,new Map([['a',stats]]),{blocked:false, wallNow:timestamp});
    return view.stats.fps;
  }
  assert.equal(tick(1000,60),60);
  assert.equal(tick(2200,60),0);
  assert.equal(tick(3200,84),24);
  assert.equal(tick(4200,10,30),30);
  assert.equal(tick(5200,undefined,30),30);
  assert.equal(tick(6200,155,30),30);
});

test('motion audit detects dropped reports, stale telemetry and incorrect counter deltas',async()=>{
  const {compareLeg}=await import('./browser/quality-audit.mjs');
  const track=Array.from({length:7},(_,i)=>({statsMs:1000*i,frames:30*i,decoded:30*i,
    packets:250*i,bytes:250000*i,lost:0,hardware:false,packetDelaySeconds:0.25*i,
    emitted:30*i,bufferSeconds:0.9*i,decodeSeconds:0.06*i}));
  const sent=[1,6].map(tick=>({ok:true,at:tick*1000,tick,bytes:500,replyMs:4}));
  for(const path of ['viewer','browser']) {
    const owner=sent.map(()=>({path,leg:1,hardware:false,metrics:{fps:30,min_fps:30,kbps:2000,
      packet_delay_ms:1,max_packet_delay_ms:1,buffer_ms:30,decode_us:2000,loss_bp:0}}));
    const run=()=>compareLeg(path,track,sent,owner);
    assert.equal(run().fields.kbps,2);
    if(path==='browser') {
      Object.assign(track[6],{available:18e6,pairUnusable:true});
      assert.equal(run().fields.kbps,2);
      owner[1].metrics.available_kbps=18000;
      assert.throws(run,/unusable pair/);
      delete owner[1].metrics.available_kbps;
    }
    owner[1].metrics.min_fps=20;
    assert.throws(run,/min_fps at tick/);
    owner[1].metrics.min_fps=30;
    owner[1].metrics.kbps++;
    assert.throws(run,/kbps at tick/);
    owner.pop();
    assert.throws(run,/missing from Health/);
  }
});

test('sender trace tracks only accepted parameter updates and does not poll by itself',async()=>{
  const {traceSender,motionOptions}=await import('./browser/quality-motion.mjs');
  const {runInNewContext}=await import('node:vm');
  const base=['--motion','--fixed-resolution'];
  assert.equal(motionOptions(base).fixed,true);
  assert.throws(()=>motionOptions([...base,'--test-content-hint=motion']));
  let polls=0;
  class Sender {
    track={kind:'video',contentHint:'motion'};
    getParameters(){return {encodings:[{}]};}
    async setParameters(p){if(p.reject)throw Error('rejected');}
  }
  const sender=new Sender();
  class Peer {
    getSenders(){return [sender];}
    async getStats(){
      polls++;
      return new Map([
        ['a',{type:'outbound-rtp',kind:'video',framesEncoded:20,id:'omit-me',timestamp:10,
          transportId:'omit-me-transport',powerEfficientEncoder:true,encoderImplementation:'VideoEncodeAccelerator (omit-me)',codecId:'codec'}],
        ['codec',{mimeType:'video/H264',sdpFmtpLine:'extra=omit-me;profile-level-id=42e01f;packetization-mode=1'}],
        ['omit-me-transport',{type:'transport',selectedCandidatePairId:'omit-me-pair'}],
        ['omit-me-pair',{type:'candidate-pair',availableOutgoingBitrate:18e6}],
      ]);
    }
  }
  const window={};
  runInNewContext('('+traceSender.toString()+')()',{window,RTCPeerConnection:Peer,RTCRtpSender:Sender});
  sender.getParameters();
  await sender.setParameters({encodings:[{maxFramerate:60,scaleResolutionDownBy:2}],degradationPreference:'maintain-resolution'});
  await assert.rejects(sender.setParameters({reject:true}));
  const peer=new Peer();
  for(let i=0;i<602;i++) await peer.getStats();
  assert.equal(polls,602);
  assert.equal(window.senderTrace.length,600);
  assert.equal(window.senderTrace[0].scale,2);
  assert.equal(window.senderTrace[0].policy,'maintain-resolution');
  assert.equal(window.senderTrace[0].available,18e6);
  assert.equal(window.senderTrace[0].hardware,true);
  assert.equal(window.senderTrace[0].impl,'platform');
  assert.equal(window.senderTrace[0].profile,'42e01f');
  assert.ok(!JSON.stringify(window.senderTrace).includes('omit-me'));
});

test('viewer trace observes existing playback and WebRTC counters separately',async()=>{
  const {traceViewer}=await import('./browser/quality-motion.mjs');
  const {runInNewContext}=await import('node:vm');
  let polls=0;
  const video={getVideoPlaybackQuality:()=>({totalVideoFrames:50,droppedVideoFrames:4})};
  class Peer {
    async getStats(){
      polls++;
      const sample={type:'inbound-rtp',kind:'video',framesReceived:51,framesDecoded:50,framesDropped:1,
        jitterBufferDelay:0.250,jitterBufferTargetDelay:0.2,jitterBufferMinimumDelay:0.18,
        timestamp:1000,ssrc:831234,id:'private'};
      return new Map([[0,{...sample,kind:'audio'}],[1,{...sample,framesReceived:0}],[2,sample]]);
    }
  }
  const window={};
  runInNewContext('('+traceViewer.toString()+')()',{window,RTCPeerConnection:Peer,document:{querySelector:()=>video}});
  const peer=new Peer();
  peer.currentLocalDescription={sdp:'a=extmap:6 http://www.webrtc.org/experiments/rtp-hdrext/playout-delay\r\nprivate'};
  peer.currentRemoteDescription={sdp:'private'};
  assert.equal((await peer.getStats()).size,3);
  assert.equal(window.viewerTrace.length,1);
  assert.deepEqual({...window.playoutExtension},{offered:true,accepted:false});
  const row=window.viewerTrace[0];
  assert.equal(row.playerDrops,4);
  assert.equal(row.dropped,1);
  assert.equal(row.bufferTotalMs,250);
  assert.equal(row.targetTotalMs,200);
  assert.equal(row.minimumTotalMs,180);
  assert.ok(!JSON.stringify(row).match(/private|831234/));
  for(let i=1;i<602;i++) await peer.getStats();
  assert.equal(polls,602);
  assert.equal(window.viewerTrace.length,600);
});

test('motion scenarios isolate source changes, explicit rates and the saved automatic 4K30 regression',async()=>{
  const {motionOptions}=await import('./browser/quality-motion.mjs');
  const base=['--motion','--height=1080','--cadence=30','--sender-fps=30','--codec=auto','--switch-height=2160'];
  const cfg=motionOptions([...base,'--saved-auto-4k30']);
  assert.equal(cfg.savedAuto,true);
  assert.equal(cfg.switchHeight,2160);
  assert.equal(cfg.codec,'auto');
  assert.equal(motionOptions([...base,'--custom-mbps=20']).customMbps,20);
  for (const extra of [['--saved-auto-4k30','--custom-mbps=30'],['--custom-mbps=99'],
    ['--downlink-kbps=6000'],['--burst-ms=50'],['--compare-reports']])
    assert.throws(()=>motionOptions([...base,...extra]));
  assert.throws(()=>motionOptions(['--motion','--height=1080','--switch-height=1080']));
});

test('live rate checks exercise an uncapped host independently of a shaped viewer',async()=>{
  const {motionOptions}=await import('./browser/quality-motion.mjs');
  const base=['--motion','--live-tiers','--custom-mbps=5','--trace-sender'];
  assert.equal(motionOptions(base).hostKbps,0);
  assert.equal(motionOptions([...base,'--hold-sheet']).holdSheet,true);
  assert.equal(motionOptions([...base,'--wait-before-sheet']).waitBeforeSheet,true);
  assert.throws(()=>motionOptions([...base,'--hold-sheet','--wait-before-sheet']));
  assert.throws(()=>motionOptions(['--motion','--wait-before-sheet']));
  assert.throws(()=>motionOptions(['--motion','--hold-sheet']));
  const cfg=motionOptions([...base,'--host-kbps=10000','--downlink-kbps=6000','--leg-ms=20']);
  assert.equal(cfg.hostKbps,10000);
  assert.equal(cfg.downlink,6000);
  assert.equal(cfg.legMs,20);
  for (const extra of ['--host-kbps=-1','--host-kbps=NaN','--leg-ms=101','--leg-ms=-1',
    '--burst-ms=50','--compare-reports','--switch-height=1080','--height=2160'])
    assert.throws(()=>motionOptions([...base,extra]));
});

test('a constrained motion experiment only routes its local fixture candidate',async()=>{
  const {motionOptions,routeTestWatch}=await import('./browser/quality-motion.mjs');
  const {runInNewContext}=await import('node:vm');
  const base=['--motion','--downlink-kbps=4000'];
  assert.equal(motionOptions(base).downlink,4000);
  assert.equal(motionOptions(['--motion','--burst-ms=100']).burstMs,100);
  assert.throws(()=>motionOptions([...base,'--burst-ms=100']));
  assert.throws(()=>motionOptions(['--motion','--burst-ms=1001']));
  assert.throws(()=>motionOptions([...base,'--seconds=120']));
  assert.throws(()=>motionOptions(['--motion','--downlink-kbps=-1']));
  class Peer {setRemoteDescription(answer){return answer.sdp;}}
  const link={ip:'127.0.0.1',port:2345,proxyPort:3456};
  runInNewContext('('+routeTestWatch.toString()+')(link)',{link,RTCPeerConnection:Peer});
  const peer=new Peer();
  const sdp='v=0\r\na=candidate:1 1 UDP 12 127.0.0.1 2345 typ host\r\n';
  assert.equal(peer.setRemoteDescription({sdp}),sdp.replace('2345','3456'));
  for(const other of ['v=0',sdp.replace('UDP','tcp'),sdp.replace('2345','9876'),sdp+sdp.replace('127.0.0.1','192.0.2.1')])
    assert.throws(()=>peer.setRemoteDescription({sdp:other}));
});

test('motion marker separates callback age and readback cost while preserving the original latency gate',async()=>{
  const {markerReader}=await import('./browser/quality-motion.mjs');
  const {runInNewContext}=await import('node:vm');
  let at=1000, onFrame;
  const video={videoWidth:1280,videoHeight:720,requestVideoFrameCallback(fn){onFrame=fn;},cancelVideoFrameCallback(){},
    getVideoPlaybackQuality:()=>({totalVideoFrames:at/20,droppedVideoFrames:at/1000})};
  const ctx={drawImage(){at+=8;},getImageData(){
    const data=new Uint8ClampedArray(260*4);
    const ms=930, word=ms|(((ms^(ms>>>6)^(ms>>>12))&63)<<18)|(1<<24);
    for(let i=0;i<26;i++) if(word&(1<<i)) data[(i*10+5)*4]=255;
    return {data};
  }};
  const window={};
  runInNewContext('('+markerReader.toString()+')()',{window,performance:{now:()=>at,timeOrigin:0},
    document:{querySelector:()=>video,createElement:()=>({getContext:()=>ctx})}});
  onFrame(at,{presentedFrames:3});
  at=3000;
  const result=window.endMotion();
  assert.equal(result.callbackP95Ms,70);
  assert.equal(result.startedMs,1000);
  assert.deepEqual([...result.intervalCallbackP95Ms],[70]);
  assert.equal(result.readbackP95Ms,8);
  assert.equal(result.p95Ms,78);
  assert.equal(result.maxGapStartMs,0);
  assert.equal(result.maxGapMs,2000);
  assert.equal(result.playback.total,100);
  assert.equal(result.playback.dropped,2);
});

test('a three-second presentation hole counts against latency even when all observed markers arrive early',async()=>{
  const {markerReader,motionLatencyPass}=await import('./browser/quality-motion.mjs');
  const {runInNewContext}=await import('node:vm');
  for(const stalled of [false,true]) {
    let at=1000,onFrame;
    const video={videoWidth:1280,videoHeight:720,requestVideoFrameCallback(fn){onFrame=fn;},cancelVideoFrameCallback(){}};
    const ctx={drawImage(){},getImageData(){
      const data=new Uint8ClampedArray(260*4);
      const ms=at-40, word=ms|(((ms^(ms>>>6)^(ms>>>12))&63)<<18)|(1<<24);
      for(let i=0;i<26;i++) if(word&(1<<i)) data[(i*10+5)*4]=255;
      return {data};
    }};
    const window={};
    runInNewContext('('+markerReader.toString()+')()',{window,performance:{now:()=>at,timeOrigin:0},
      document:{querySelector:()=>video,createElement:()=>({getContext:()=>ctx})}});
    for(;at<31000;at+=20) {
      if(stalled && at>=11000 && at<14000) continue;
      onFrame(at,{presentedFrames:at/20});
    }
    const result=window.endMotion();
    assert.equal(result.p95Ms,40);
    assert.ok(result.markerCount>=90);
    assert.equal(result.minTwoSecondCallbackFps,stalled?0:50);
    assert.equal(result.missedMarkers,stalled?16:0);
    assert.equal(motionLatencyPass(result,30),!stalled);
  }
});

test('motion controls isolate background zoom and pan while retaining moving foreground', async()=>{
  const {motionOptions, syntheticCapture} = await import('./browser/quality-motion.mjs');
  const {runInNewContext} = await import('node:vm');
  const base=['--motion','--height=720','--cadence=60','--seconds=30'];
  assert.equal(motionOptions(base).background,'zoom');
  assert.throws(()=>motionOptions([...base,'--background=unknown']));
  async function drawsAtOneSecond(background,manual=false) {
    const calls=[],layers=[];
    let next,requests=0;
    const context={window:{},navigator:{mediaDevices:{}}, performance:{now:()=>0,timeOrigin:1000},
      requestAnimationFrame:fn=>{next=fn;}, document:{createElement:()=>({
        captureStream:fps=>{
          assert.equal(fps,manual?0:60);
          return {active:true,getVideoTracks:()=>[{requestFrame(){requests++;}}]};
        },
        getContext:()=>({createImageData:(w,h)=>({data:new Uint8ClampedArray(w*h*4)}),putImageData(){},fillRect(){},
          createLinearGradient:()=>({addColorStop(){}}),fillText(){},
          drawImage:(texture,...args)=>{if(args.length===8){calls.push(args); layers.push(texture);}}}),
      })}};
    runInNewContext('('+syntheticCapture.toString()+')(config)',{
      ...context,config:motionOptions([...base,'--background='+background,...(manual?['--request-frames']:[])])
    });
    await context.navigator.mediaDevices.getDisplayMedia();
    const first=calls.splice(0);
    next(0);
    next(1000);
    assert.equal(requests,manual?2:0);
    assert.equal(first.length,13);
    assert.equal(calls.length,13);
    assert.notDeepEqual(first.slice(1),calls.slice(1));
    if(background==='cuts'||background==='single-scene'){
      const switching=background==='cuts';
      const layer=layers[0];
      next(1600);
      assert.equal(layers[26],layer);
      assert.ok(calls[13][0]-calls[0][0]>250);
      next(3000);
      assert.equal(layers[39]!==layer,switching);
      next(6000);
      assert.equal(layers[52]!==layers[39],switching);
      next(9000);
      assert.equal(layers[65],layer);
      assert.equal(context.window.noiseCutCount(),switching?3:0);
      assert.equal(requests,6);
      return calls;
    }
    return {start:first[0],background:calls[0],foreground:calls.slice(1)};
  }
  const zoom=await drawsAtOneSecond('zoom');
  assert.deepEqual(await drawsAtOneSecond('cuts',true),await drawsAtOneSecond('single-scene',true));
  assert.deepEqual(await drawsAtOneSecond('zoom',true),zoom);
  const smooth=await drawsAtOneSecond('smooth-zoom');
  assert.deepEqual(smooth,zoom);
  const pan=await drawsAtOneSecond('pan');
  const aligned=await drawsAtOneSecond('pixel-pan');
  const fixed=await drawsAtOneSecond('fixed');
  assert.deepEqual(zoom.foreground,pan.foreground);
  assert.deepEqual(pan.foreground,fixed.foreground);
  assert.deepEqual(pan.foreground,aligned.foreground);
  for (const [axis,pixels] of [[0,1280],[1,720]]) {
    const ratio=pixels/pan.background[axis+2];
    assert.ok(Math.abs((aligned.background[axis]-pan.background[axis])*ratio)<=0.5);
    assert.ok(Math.abs(aligned.background[axis]*ratio-Math.round(pan.background[axis]*ratio))<1e-8);
  }
  assert.deepEqual(zoom.background.slice(0,2),pan.background.slice(0,2));
  assert.notEqual(zoom.background[2],pan.background[2]);
  assert.equal(pan.background[2],fixed.background[2]);
  assert.notEqual(pan.background[0],fixed.background[0]);
  assert.deepEqual(fixed.background,fixed.start);
});
