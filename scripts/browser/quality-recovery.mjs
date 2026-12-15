import assert from 'node:assert/strict';
import {setTimeout as sleep} from 'node:timers/promises';
import {liveButton, menu, sheet} from './streaming-scenes.mjs';

// Only installed on the two synthetic pages. Hold the application's stats
// snapshots while real packets continue, without polling any extra stats.
export function installRecovery() {
  const getStats=RTCPeerConnection.prototype.getStats;
  const previous=new WeakMap();
  const control=window.recovery={hw:false, repeat:false, duplicates:0};
  // Withhold JS notifications for a known interval without starving the
  // decoder. Measure the actual gap independently of the app's reporter.
  const request=HTMLVideoElement.prototype.requestVideoFrameCallback;
  HTMLVideoElement.prototype.requestVideoFrameCallback=function(callback) {
    const deliver=(now,info)=>{
      if(control.skipUntil && now<control.skipUntil) {
        request.call(this,deliver);
        return;
      }
      if(control.skipUntil) {
        control.observedGap=Math.round(now-control.last);
        control.skipUntil=0;
      }
      control.last=now;
      callback(now,info);
    };
    return request.call(this,deliver);
  };
  RTCPeerConnection.prototype.getStats=async function(...args) {
    const report=await getStats.apply(this,args);
    const video=[...report.values()].find(s=>s.kind==='video' && ['outbound-rtp','inbound-rtp'].includes(s.type));
    if(!video) return report;
    if(control.repeat && previous.has(this)) {
      control.duplicates++;
      return previous.get(this);
    }
    const sender=this.getSenders().find(s=>s.track?.kind==='video');
    if(sender) control.sender=sender;
    const result=new Map(report);
    result.set(video.id,video.type==='outbound-rtp' ?
      {...video,powerEfficientEncoder:control.hw, encoderImplementation:'MediaFoundationVideoEncodeAccelerator'} :
      {...video,powerEfficientDecoder:control.hw});
    if(video.type==='outbound-rtp' && control.feedbackAge!=null) {
      const id=video.remoteId || 'test-feedback';
      result.set(id,{...report.get(id),id,localId:video.id,kind:'video',type:'remote-inbound-rtp',
        timestamp:video.timestamp-control.feedbackAge,fractionLost:0.0125});
    }
    previous.set(this,result);
    return result;
  };
  control.scale=async factor=>{
    const params=control.sender.getParameters();
    params.encodings[0].scaleResolutionDownBy=factor;
    await control.sender.setParameters(params);
  };
  control.offline=offline=>{
    if(offline) Object.defineProperty(navigator,'onLine',{configurable:true,value:false});
    else delete navigator.onLine;
    window.dispatchEvent(new Event(offline?'offline':'online'));
  };
}

export async function checkRecovery({clients,host,pub,view,ready,samples,click,until,join,expiry}) {
  const current='document.querySelector(".media-tile video")?.currentTime';
  const inspect=async()=>Promise.all(clients.map(b=>b.evaluate('qualityAudit.sent.length')));
  const both=(rows,hw,scale)=>['browser','viewer'].every(path=>rows.some(s=>
    s.path===path && s.hardware===hw && s.metrics.height===720/scale &&
    (path==='viewer' || (s.metrics.capture_height===720 && s.metrics.scale_pct===100*scale))));
  const initial=ready[0].generation;
  const legs=[...new Set(ready.map(s=>s.leg))].sort();
  const before=await view.evaluate(current);
  await Promise.all(clients.map(b=>b.evaluate('recovery.repeat=true')));
  await sleep(350);
  const counts=await inspect();
  await sleep(6700);
  const advance=await view.evaluate(current)-before;
  assert.ok(advance>5,'video stopped during repeated stats');
  for(const b of clients) assert.ok(await b.evaluate('recovery.duplicates')>=5);
  assert.deepEqual(await inspect(),counts,'repeated stats generated reports');
  console.log('PASS repeated snapshots suppressed, playback advanced seconds',advance.toFixed(2));
  await Promise.all(clients.map(b=>b.evaluate('recovery.feedbackAge=6000;recovery.hw=true;recovery.repeat=false')));
  await pub.evaluate('recovery.scale(2)');
  await until('hardware flags and 2x downscale',async()=>both(await samples(),true,2));
  const staleFeedback=(await samples()).filter(s=>s.hardware && s.path==='browser');
  assert.ok(staleFeedback.length && staleFeedback.every(s=>s.metrics.loss_bp==null && s.metrics.max_loss_bp==null));
  const offset=(await samples()).length;
  await Promise.all(clients.map(b=>b.evaluate('recovery.feedbackAge=100;recovery.hw=false')));
  await pub.evaluate('recovery.scale(1)');
  await until('software flags and full size',async()=>both((await samples()).slice(offset),false,1),14000);
  assert.ok((await samples()).slice(offset).some(s=>s.path==='browser' && s.metrics.loss_bp===125 && s.metrics.max_loss_bp===125));
  console.log('PASS synthetic loss omitted at 6s age and reported at 100ms age');
  console.log('PASS synthetic power flag switch and real sender 720→360→720 in owner history');
  const cursor=(await samples()).length;
  await view.evaluate('recovery.skipUntil=performance.now()+450');
  const expected=await until('resume callbacks',()=>view.evaluate('recovery.observedGap'),3000);
  assert.ok(expected>=430);
  await until('completed callback gap in Health',async()=>
    (await samples()).slice(cursor).some(s=>s.path==='viewer' && s.metrics.max_callback_gap_ms===expected),13000);
  console.log('PASS exact visible callback gap in owner history ms',expected);
  const held=await Promise.all(clients.map(async b=>{
    await b.evaluate('qualityAudit.holdNext=true');
    await until('withheld request',()=>b.evaluate('qualityAudit.held'),9000);
    const n=await b.evaluate('recovery.offline(true);qualityAudit.sent.length');
    await sleep(2000);
    const state=await b.evaluate('({n:qualityAudit.sent.length,ms:qualityAudit.aborted})');
    await b.evaluate('recovery.offline(false)');
    assert.equal(state.n,n);
    assert.ok(state.ms>=0 && state.ms<1000,'offline did not cancel held report');
    return Math.round(state.ms);
  }));
  const time=Date.now();
  const after=await until('both reports resumed',async()=>{
    const rows=(await samples()).filter(s=>s.at_ms>=time);
    return both(rows,false,1) && rows;
  },15000);
  assert.ok(after.every(s=>s.generation===initial));
  assert.deepEqual([...new Set(after.map(s=>s.leg))].sort(),legs);
  for(const b of clients) {
    assert.equal(await b.evaluate('qualityAudit.unsafe'),false);
    const arrivals=await b.evaluate('qualityAudit.sent.map(s=>s.at)');
    assert.ok(arrivals.slice(1).every((at,i)=>at-arrivals[i]>=4900),'offline reset the report cadence');
  }
  console.log('PASS two-second offline events, same publication and legs, abort ms',held);
  await host.restartHost();
  const health=async()=>(await host.api('jamie','health',{op:'overview'})).video;
  const reset=await health();
  assert.equal(reset.client_samples.length,0);
  assert.equal(reset.watch_samples.length,0);
  const stale=()=>host.api('jamie','streaming',{op:'report_quality',channel:host.channels.lounge,
    track:ready[0].track,generation:initial,sample:{path:'browser',metrics:{fps:1}}});
  await assert.rejects(stale,/forbidden/);
  console.log('PASS host restart cleared volatile history and rejected stale publisher');
  // A new call on the same origin and temporary database, never a request
  // to resume sharing without a new gesture.
  for(const b of clients) await b.navigate('about:blank');
  await join(pub,'jamie');
  await join(view,'mara');
  await click(pub,liveButton);
  await click(pub,sheet+' .submit');
  await click(view,'.tile-watch:not(:disabled)');
  await until('reporting after restart',async()=>both(await samples(),false,1));
  assert.ok((await samples()).every(s=>s.generation!==initial));
  await assert.rejects(stale,/forbidden/);
  console.log('PASS new publication after explicit rejoin rejects old generation');
  const overview=await host.api('jamie','health',{op:'overview'});
  const payloadBytes=Buffer.byteLength(JSON.stringify(overview));
  delete overview.video.client_samples;
  delete overview.video.watch_samples;
  console.log('Health result bytes',payloadBytes,'excluding both histories',Buffer.byteLength(JSON.stringify(overview)));
  await click(pub,liveButton);
  await click(pub,menu+' .danger');
  if(expiry) {
    for(const b of clients) await b.navigate('about:blank');
    await sleep(3000);
    const last=await health();
    assert.ok(last.client_samples.length>=2 && last.watch_samples.length>0);
    const count=v=>[v.client_samples.length,v.watch_samples.length];
    console.log('Retention at rest',count(last));
    await sleep(270000);
    const early=await health();
    assert.deepEqual(count(early),count(last));
    await sleep(33000);
    assert.deepEqual(count(await health()),[0,0]);
    console.log('PASS client and relay history retained at 270s and expired by 303s idle');
  }
}
