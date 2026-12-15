import assert from 'node:assert/strict';
import {setTimeout as sleep} from 'node:timers/promises';
import {liveButton, menu, sheet} from './streaming-scenes.mjs';

// Instrument disposable clients only. Keep sizes and timings, never bodies.
export function watchReports(legacy, trace=false) {
  const rawFetch = window.fetch;
  const watches = new Set();
  const audit = window.qualityAudit = {legacy, hidden:0, supported:0, unsupported:0, sent:[], unsafe:false, watches:0};
  window.fetch = async (url, opts) => {
    if (typeof opts?.body !== 'string' || !opts.body.includes('"request"')) return rawFetch(url,opts);
    const request = JSON.parse(opts.body).request;
    if (!trace && request?.area === 'presence') {
      const response = await rawFetch(url,opts);
      if (!response.ok) return response;
      const data = await response.clone().json();
      if (!data.result) return response;
      if (data.result.stream_quality_version !== 1) {
        audit.unsupported++;
        return response;
      }
      audit.supported++;
      if (!audit.legacy) return response;
      delete data.result.stream_quality_version;
      audit.hidden++;
      return Response.json(data);
    }
    if (request?.command?.op !== 'report_quality') return rawFetch(url,opts);
    const sample = request.command.sample;
    if (sample.path==='viewer') {
      if (!Number.isSafeInteger(sample.watch_id)) audit.unsafe=true;
      watches.add(sample.watch_id);
      audit.watches=watches.size;
    }
    const destination = new URL(url, location.href);
    if (destination.origin !== location.origin || destination.pathname !== '/api/v1/request' ||
        opts.redirect !== 'error' || opts.priority !== 'low' || opts.credentials !== 'omit' ||
        opts.cache !== 'no-store' || opts.keepalive) audit.unsafe = true;
    const at = performance.now();
    const record = {at,bytes:new TextEncoder().encode(opts.body).length};
    if (trace) record.tick=(window.senderTrace || window.viewerTrace).length - 1;
    audit.sent.push(record);
    if (audit.holdNext) {
      audit.holdNext=false;
      audit.held=true;
      return new Promise((_,reject)=>opts.signal.addEventListener('abort',()=>{
        audit.aborted=performance.now()-at;
        reject(opts.signal.reason);
      },{once:true}));
    }
    const response = await rawFetch(url,opts);
    record.replyMs = performance.now()-at;
    record.ok = response.ok;
    return response;
  };
}

export async function checkMixedVersion({clients,view,samples,legacyHost}) {
  const marker = 'document.querySelector(".media-tile video").currentTime';
  const before = await view.evaluate(marker);
  await sleep(11500);
  const advance = (await view.evaluate(marker))-before;
  assert.ok(advance>8,'mixed-version video must continue playing');
  for (const b of clients) {
    const audit=await b.evaluate('window.qualityAudit');
    assert.equal(audit.sent.length,0);
    assert.equal(audit.hidden,0);
    assert.ok(legacyHost ? audit.unsupported>0 && !audit.supported : audit.supported>0);
    assert.equal(await b.evaluate("!!document.querySelector('#stream-reports')"),legacyHost);
  }
  assert.deepEqual((await samples()) ?? [],[]);
  console.log('PASS',legacyHost?'legacy host':'legacy client','playback advanced',advance.toFixed(1),'s, zero reports');
}

// Only run in the disposable viewer's origin. Exercise the real storage
// listener, including eviction while watching and denied preference writes.
export async function checkStorageLoss({view,click,until}) {
  const stopped=()=>view.evaluate("!document.querySelector('#stream-reports').checked");
  for (const clear of [false,true]) {
    await view.evaluate(`(() => {
      const frame=document.createElement('iframe');
      frame.hidden=true;
      document.body.append(frame);
      const storage=frame.contentWindow.localStorage;
      if (${clear}) storage.clear();
      else storage.removeItem('noise.web.stream-reports.v1');
      frame.remove();
    })()`);
    await until('storage loss disables diagnostics',stopped,2000);
    if (!clear) {
      await click(view,'#stream-reports');
      await until('viewer re-enabled reports',()=>view.evaluate(
        "localStorage.getItem('noise.web.stream-reports.v1')==='on'"));
    }
  }
  const before=await view.evaluate('window.qualityAudit.sent.length');
  await view.evaluate(`(() => {
    const write=Storage.prototype.setItem;
    Storage.prototype.setItem=function(key,value) {
      if(key!=='noise.web.stream-reports.v1') return write.call(this,key,value);
      Storage.prototype.setItem=write;
      window.qualityAudit.denied=true;
      throw new DOMException('disposable test','QuotaExceededError');
    };
  })()`);
  await click(view,'#stream-reports');
  await until('browser refused saving the preference',()=>view.evaluate('window.qualityAudit.denied'));
  assert.ok(await stopped());
  await sleep(6200);
  assert.equal(await view.evaluate('window.qualityAudit.sent.length'),before);
  console.log('PASS removing or clearing preferences and failed opt-in keep reports off in the active tab');
}

export async function checkLifecycle({pub,view,samples,click,until}) {
  const get = b => b.evaluate('window.qualityAudit');
  await sleep(6500);
  const initial = await samples();
  assert.ok(initial.some(s=>s.path==='browser'));
  assert.ok((await get(view)).hidden>0);
  assert.equal((await get(view)).sent.length,0);
  assert.ok(initial.every(s=>s.path==='browser'));
  console.log('PASS old presence response permits playback without diagnostics');
  const generation = initial[0].generation;
  const stop = '.media-tile [data-stream-action=stop]';
  const play = async()=>{
    await click(view,'.tile-watch:not(:disabled)');
    await until('playback after reconnect',()=>view.evaluate('document.querySelector(".media-tile video")?.videoWidth>0'));
  };
  await click(view,stop);
  // Let two sampler ticks pass before ICE can start. Neither should try
  // reporting on a leg that the host still considers pending.
  await view.evaluate(`(() => {
    const audit=window.qualityAudit;
    audit.legacy=false;
    const proto=RTCPeerConnection.prototype;
    const set=proto.setRemoteDescription;
    proto.setRemoteDescription=async function(...args) {
      proto.setRemoteDescription=set;
      await new Promise(resolve=>setTimeout(resolve,2200));
      audit.premature=audit.sent.length;
      return set.apply(this,args);
    };
  })()`);
  await play();
  assert.equal((await get(view)).premature,0);
  const first = await until('reports after host gains support', async()=>
    (await samples()).find(s=>s.path==='viewer' && s.generation===generation),7000);
  console.log('PASS slow negotiation sends no premature reports and reports after connect');
  await sleep(12000);
  for (const [label,b] of [['sender',pub],['viewer',view]]) {
    const {sent,unsafe} = await get(b);
    assert.ok(!unsafe && sent.length>=3, label+' report transport');
    const complete=sent.filter(s=>s.ok);
    assert.ok(complete.length>=3);
    const intervals=sent.slice(1).map((s,i)=>s.at-sent[i].at);
    assert.ok(Math.min(...intervals)>=4900,'reports sent too frequently');
    const meanBytes=complete.reduce((n,r)=>n+r.bytes,0)/complete.length;
    console.log('Report costs',label,JSON.stringify({requests:complete.length,
      meanBodyBytes:Math.round(meanBytes),maxBodyBytes:Math.max(...complete.map(s=>s.bytes)),
      minSpacingMs:Math.round(Math.min(...intervals)),maxReplyMs:Math.round(Math.max(...complete.map(s=>s.replyMs)))}));
  }
  await click(view,stop);
  await until('old video gone',()=>view.evaluate('!document.querySelector(".media-tile video")'));
  await sleep(600);
  await play();
  const next=await until('new watch leg',async()=>
    (await samples()).find(s=>s.path==='viewer' && s.generation===generation && s.leg!==first.leg));
  assert.notEqual(next.leg,first.leg);
  assert.equal((await get(view)).watches,2);
  console.log('PASS disconnected and rejoined viewer appears separately');
  await click(pub,liveButton);
  await click(pub,menu+' .danger');
  await until('publication retired',()=>view.evaluate('!document.querySelector(".media-tile video")'));
  const previous = (await samples()).length;
  await click(pub,liveButton);
  await click(pub,sheet+' .submit');
  await play();
  const fresh = await until('replacement publisher and viewer',async()=>{
    const entries=(await samples()).slice(previous);
    return entries.some(s=>s.path==='viewer') && entries.some(s=>s.path==='browser') && entries;
  });
  assert.ok(fresh.every(s=>s.generation!==generation));
  assert.ok(fresh.every(s=>!('watch_id' in s)));
  assert.equal((await get(view)).watches,3);
  assert.equal(new Set(fresh.map(s=>s.generation)).size,1);
  console.log('PASS replacement publication and viewer use a fresh generation');
  return fresh;
}
