import assert from 'node:assert/strict';

// Independent checks on the host's exported samples against the counters
// observed on the corresponding getStats tick. Do not copy request bodies.
export function compareLeg(path, trace, sent, owner, stableSettings=true) {
  const sender=path==='browser';
  const reports=owner.filter(s=>s.path===path);
  assert.ok(sent.length>=2 && reports.length>=sent.length,path+' reports missing from Health');
  assert.equal(new Set(reports.map(s=>s.leg)).size,1);
  const fields={};
  let minIntervalMs=Infinity;
  for(const [index,request] of sent.entries()) {
    assert.equal(request.ok,true);
    if(index) minIntervalMs=Math.min(minIntervalMs,request.at-sent[index-1].at);
    const tick=request.tick;
    const s=trace[tick], prev=trace[tick-1];
    const sample=reports[index], m=sample.metrics;
    assert.ok(s && prev,path+' missing a baseline for report '+index);
    const dt=s.statsMs-prev.statsMs;
    assert.ok(dt>=500 && dt<4000,path+' reported stale or incomplete counters');
    const exact=(key,observed,expected)=>{
      if(!Number.isFinite(expected) && typeof expected!=='boolean') return;
      assert.equal(observed,expected,path+' '+key+' at tick '+tick);
      fields[key]=(fields[key]??0)+1;
    };
    const counter=sender?'frames':'decoded';
    const frames=s[counter]-prev[counter];
    exact('fps',m.fps,Math.round(frames*1000/dt));
    exact('kbps',m.kbps,Math.round(8*(s.bytes-prev.bytes)/dt));
    exact('hardware',sample.hardware,s.hardware);
    assert.ok(m.min_fps<=m.fps);
    // Explicit edits can clear the interval before the next report.
    // Automatic browser scaling and link changes must preserve extrema.
    if(index && stableSettings) {
      const rates=[], delays=[], losses=[];
      for(let j=sent[index-1].tick+1;j<=tick;j++) {
        const a=trace[j-1], b=trace[j];
        const ms=b.statsMs-a.statsMs;
        if(ms>=4000 || b[counter]<a[counter]) {
          rates.length=delays.length=losses.length=0;
          continue;
        }
        if(ms<500) continue;
        rates.push(Math.round(1000*(b[counter]-a[counter])/ms));
        if(sender && b.remoteAgeMs<4000 && b.remoteLoss!=null && b.remoteLoss>=0 && b.remoteLoss<=1)
          losses.push(Math.round(b.remoteLoss*10000));
        if(sender && b.packets>a.packets && b.packetDelaySeconds>=a.packetDelaySeconds)
          delays.push(Math.round(1000*(b.packetDelaySeconds-a.packetDelaySeconds)/(b.packets-a.packets)));
      }
      if(rates.length) exact('min_fps',m.min_fps,Math.min(...rates));
      if(delays.length) exact('max_packet_delay_ms',m.max_packet_delay_ms,Math.max(...delays));
      if(losses.length) exact('max_loss_bp',m.max_loss_bp,Math.max(...losses));
    }
    if(sender) {
      exact('height',m.height,s.height);
      exact('scale_pct',m.scale_pct,Math.round(s.scale*100));
      exact('capture_height',m.capture_height,s.source);
      exact('target_kbps',m.target_kbps,Math.round(s.target/1000));
      if(s.pairUnusable) assert.equal(m.available_kbps,undefined,'sender exported an unusable pair');
      else exact('available_kbps',m.available_kbps,Math.round(s.available/1000));
      if(s.remoteAgeMs>=4000) assert.equal(m.loss_bp,undefined,'sender exported stale feedback');
      else if(Number.isFinite(s.remoteLoss) && s.remoteLoss>=0 && s.remoteLoss<=1)
        exact('loss_bp',m.loss_bp,Math.round(s.remoteLoss*10000));
      if(frames>0) {
        exact('encode_us',m.encode_us,Math.round(1e6*(s.encodeSeconds-prev.encodeSeconds)/frames));
        if(sample.codec==='h264') exact('h264_qp',m.h264_qp,Math.round((s.qpSum-prev.qpSum)/frames));
      }
      if(s.packets>prev.packets) {
        const queue=Math.round(1000*(s.packetDelaySeconds-prev.packetDelaySeconds)/(s.packets-prev.packets));
        exact('packet_delay_ms',m.packet_delay_ms,queue);
        assert.ok(m.max_packet_delay_ms>=queue);
      }
    } else {
      exact('freezes',m.freezes,s.freezes);
      exact('dropped',m.dropped,s.dropped);
      if(s.emitted>prev.emitted) {
        exact('buffer_ms',m.buffer_ms,Math.round(1000*(s.bufferSeconds-prev.bufferSeconds)/(s.emitted-prev.emitted)));
      }
      // A rolling viewer window includes up to five consecutive deltas.
      // Compare only complete windows, excluding a prior discontinuity.
      const first=trace[tick-5];
      if(first && trace.slice(tick-4,tick+1).every((p,i)=>{
        const prior=trace[tick-5+i];
        return p.statsMs>prior.statsMs && p.statsMs-prior.statsMs<4000 && p.decoded>=prior.decoded;
      })) {
        if(s.decoded>first.decoded)
          exact('decode_us',m.decode_us,Math.round((s.decodeSeconds-first.decodeSeconds)*1e6/(s.decoded-first.decoded)));
        const received=s.packets-first.packets;
        let lost=0;
        for(let i=tick-4;i<=tick;i++) lost+=Math.max(0,Math.max(0,trace[i].lost)-Math.max(0,trace[i-1].lost));
        if(received+lost>0) exact('loss_bp',m.loss_bp,Math.round(10000*lost/(received+lost)));
      }
    }
  }
  assert.ok(minIntervalMs>=4900,'reports sent too frequently');
  const bytes=sent.reduce((sum,s)=>sum+s.bytes,0);
  return {path,reports:sent.length,fields,meanBytes:Math.round(bytes/sent.length),
    maxBytes:Math.max(...sent.map(s=>s.bytes)),minIntervalMs:Math.round(minIntervalMs),
    maxHeaderMs:Math.ceil(Math.max(...sent.map(s=>s.replyMs)))};
}

export async function auditReports(pub,view,samples,motion) {
  const captures=await Promise.all([pub,view].map(b=>b.evaluate(
    '({trace:window.senderTrace||window.viewerTrace,sent:qualityAudit.sent.filter(r=>r.replyMs!=null),unsafe:qualityAudit.unsafe})')));
  const owner=await samples();
  assert.equal(new Set(owner.map(s=>s.generation)).size,1);
  for(const [i,{trace,sent,unsafe}] of captures.entries()) {
    assert.equal(unsafe,false);
    console.log('Report audit',JSON.stringify(compareLeg(i?'viewer':'browser',trace,sent,owner,
      !motion.switchHeight && !motion.liveTiers)));
  }
}
