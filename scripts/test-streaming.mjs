import test from 'node:test';
import assert from 'node:assert/strict';
import {launchBrowser} from './browser/cdp.mjs';
import {allocate} from './dev-fixture-streaming.mjs';
import {startDevUi,installCleanup,confirmBotShare} from './dev-ui.mjs';

// Choose deterministic publication IDs. The soundboard owns 240–254 even
// when no clips appear in the presence snapshot.
const publicationIds = Array.from({length:256},(_,id)=>id).filter(id=>id<240 || id===255);

test('allocation scenarios use decimal payload rates and count each subscriber',()=>{
  const source=(key,requested,...subscribers)=>({key,requested,subscribers});
  const base=source('Mara',25000,'Theo','Jules');
  const projected=allocate([base,source('Jamie',15000,'Theo','Jules')],81000);
  assert.equal(projected.total,80000); assert.equal(projected.grants.get('Jamie'),15000);
  const extra=allocate([base,source('Jamie',15000,'Theo','Jules','Mara')],81000);
  assert.equal(extra.total,81000); assert.equal(extra.grants.get('Mara'),18000);
  const copies=allocate([source('a',50000,'one','one'),source('b',50000,'two')],60000);
  assert.equal(copies.grants.get('a'),15000); assert.equal(copies.grants.get('b'),30000);
  assert.equal(allocate([source('idle',50000)],81000).total,0);
});
// The conformance cases run twice: through the development proxy with the
// fixture over a stock host (NOISE_VOICE_PREVIEW=0, NOISE_STREAMING_V1=0), and
// against the real host's own streaming v1 (NOISE_STREAMING_V1=1 — on unless
// =0 — `--streaming-host`; `node --test --test-name-pattern "real host"` runs
// only that one). Cases that drive the fixture's desktop simulator
// (`fixture_stream`) are fixture-only: the native IPC is the Windows app's,
// not the host's.
for (const source of ['fixture','host']) {
const real=source==='host';
test(real ? 'streaming v1 conformance against the real host (NOISE_STREAMING_V1=1)' : 'streaming v1 conformance through the development proxy', {timeout:300000},async t=>{
  installCleanup();
  const h=await startDevUi({port:0,seed:'demo',voice:true,sessionFile:false,log:()=>{},...(real ? {streaming:'host'} : {fixture:'streaming'})});
  try {
    const channel=h.channels.lounge;
    const sleep=ms=>new Promise(r=>setTimeout(r,ms));
    // `server_busy` is the host's retryable back-pressure (its read slots
    // were full: the voice bots poll too), retried here as the client
    // retries it. Before, an ignored busy setup write left Theo without a
    // publication under load, and the estimate assumed him as a viewer.
    const post=async(who,area,command,base=h.origin,pin=h.pin)=>{
      for (let attempt=0;;attempt++) {
        const r=await fetch(base+'/api/v1/request',{method:'POST',headers:{'Content-Type':'application/json','X-Noise-Server-Pin':pin},body:JSON.stringify({session:h.members[who]?.token ?? who,request:{area,command}})});
        const reply={status:r.status,cache:r.headers.get('cache-control'),body:await r.json()};
        if (reply.body?.error!=='server_busy' || attempt>=20) return reply;
        await sleep(25*(attempt+1));
      }
    };
    const preview={op:'preview',channel,width:2560,height:1440,fps:60,codec:'av1',requested_kbps:15000};
    // A member's voice lease: its occupancy id and the client that joined it.
    const proof=async who=>{
      if (!real) {
        const occ=h.fixture.state.occupancy.get(channel+'/'+h.members[who].member_id);
        return {occupancy:occ?.id,client_id:occ?.clientId};
      }
      const members=(await post('jamie','presence',{channel})).body.result.voice_preview?.members || [];
      return {occupancy:members.find(m=>m.member_id===h.members[who].member_id)?.occupancy,
        client_id:await h.botOf[who].evaluate('window.__noiseClientId ?? null')};
    };
    const rootOf=async who=>(await post(who,'presence',{channel})).body.result.tracks
      .find(t=>t.kind==='video' && t.rendition_of==null && t.member_id===h.members[who].member_id);
    const until=async (what,fn,ms=30000)=>{
      for (const end=Date.now()+ms;Date.now()<end;await sleep(100)) { const v=await fn(); if (v) return v; }
      throw Error('timed out: '+what);
    };
    // A second publisher in the room (Theo), nobody watching it: the
    // fixture's simulated desktop share, or a real browser share on the host.
    const shareControl="document.querySelector('#voice-room-"+channel+" [data-action=share-screen]')";
    const secondShare=async()=>{
      if (!real) {
        const second={op:'sync',channel,startId:crypto.randomUUID(),track:229,audioTrack:230,audioMode:'off',color:'sdr',
          codec:'av1',title:'Second source',kbps:15000,format:{width:1280,height:720,fps:30}};
        assert.ok((await post('theo','fixture_stream',second)).body.ok);
        return async()=>{ await post('theo','fixture_stream',{...second,op:'stop'}); };
      }
      const bot=h.botOf.theo;
      await bot.evaluate(shareControl+'.click()');
      await confirmBotShare(bot);
      // The RTC track is visible before writeBrowserSettings commits the
      // publication. Wait for that same track's first grant, never for a
      // particular rate or a replacement stream to make the assertions pass.
      const live = await until('Theo live',()=>rootOf('theo'));
      if (!live.allocation) await until('Theo committed the publication',async()=>{
        const current = await rootOf('theo');
        assert.ok(current, 'publication ended before its first grant');
        assert.deepEqual([current.track,current.generation],[live.track,live.generation]);
        return current.allocation;
      });
      return async()=>{
        await bot.evaluate(shareControl+".click();document.querySelector('.sharing-menu:popover-open .danger')?.click()");
        await until('Theo stopped',async()=>!await rootOf('theo'));
      };
    };
    await t.test('advertisement and private estimate only on the new host',async()=>{
      assert.equal((await post('jamie','presence',{channel})).body.result.streaming_version,1);
      assert.equal((await post('jamie','presence',{channel},h.hostBase)).body.result.streaming_version,real ? 1 : undefined);
      const r=await post('jamie','streaming',preview);assert.equal(r.cache,'no-store');
      const p=r.body.result;
      assert.deepEqual([p.budget_kbps,p.current_kbps,p.projected_kbps],[81000,50000,80000]);
      assert.deepEqual(p.assumed_viewers,[h.members.theo.member_id,h.members.jules.member_id].sort((a,b)=>a-b));
      assert.deepEqual([p.grant_kbps,p.forwarded_kbps],[15000,30000]);
      assert.equal(p.consequence.after_kbps,18000);
      assert.equal(p.current_streams[0].viewers,2);
      const sharp=(await post('jamie','streaming',{...preview,requested_kbps:30000})).body.result;
      assert.deepEqual([sharp.grant_kbps,sharp.forwarded_kbps,sharp.consequence.own_kbps],[20250,40500,16200]);
      const stop=await secondShare();
      try {
        const multi=(await post('jamie','streaming',{...preview,requested_kbps:50000})).body.result;
        assert.deepEqual(multi.assumed_viewers,[h.members.jules.member_id]);
        assert.equal(multi.consequence.viewer,Math.min(h.members.mara.member_id,h.members.theo.member_id));
        assert.equal(multi.current_streams.find(x=>x.publisher===h.members.theo.member_id).copies,0);
      } finally { await stop(); }
    });
    await t.test('reports belong to the authenticated occupant and feed that codec’s estimate',async()=>{
      assert.equal((await post('jamie','streaming',{op:'report_decoders',channel,reports:[]})).body.error,'forbidden');
      for (const stale of [{...await proof('theo'),occupancy:-1},{...await proof('theo'),client_id:'old-tab'}])
        assert.equal((await post('theo','streaming',{op:'report_decoders',channel,...stale,reports:[]})).body.error,'forbidden');
      // Another member's own session cannot use Theo's lease proof.
      assert.equal((await post('mara','streaming',{op:'report_decoders',channel,...await proof('theo'),reports:[]})).body.error,'forbidden');
      assert.ok((await post('theo','streaming',{op:'report_decoders',channel,...await proof('theo'),reports:[{codec:'av1',state:'software'}]})).body.ok);
      const r=await post('jamie','streaming',preview);
      assert.equal(r.body.result.decoders.find(d=>d.member_id===h.members.theo.member_id).state,'software');
      assert.equal(r.body.result.decoders.find(d=>d.member_id===h.members.jules.member_id).state,'unknown');
    });
    await t.test('target and report bounds',async()=>{
      for(const fields of [{fps:121},{requested_kbps:0},{width:7681},{codec:'other'}])
        assert.equal((await post('jamie','streaming',{...preview,...fields})).body.error,'invalid_request');
      const report={codec:'av1',state:'hardware'};
      for(const reports of [[report,report],[{codec:'av1',state:'yes'}],Array(6).fill(report)])
        assert.equal((await post('mara','streaming',{channel,op:'report_decoders',...await proof('mara'),reports})).body.error,'invalid_request');
    });
    await t.test('room access, session and pin refusals come from the real host',async()=>{
      for(const [who,id,pin] of [['mara',h.channels.mods,h.pin],['no-session',channel,h.pin],['jamie',channel,'f'.repeat(64)]]) {
        const expected=await post(who,'presence',{channel:id},h.hostBase,pin);
        const actual=await post(who,'streaming',{...preview,channel:id},h.origin,pin);
        assert.equal(expected.body.ok,false);assert.equal(actual.status,expected.status);assert.deepEqual(actual.body,expected.body);
      }
    });
    await t.test('committed browser metadata belongs to the publisher and generation',async()=>{
      const root=(await post('mara','presence',{channel})).body.result.tracks.find(t=>t.kind==='video' && t.rendition_of==null);
      const write={op:'set_publication',channel,track:root.track,generation:root.generation,requested_kbps:5000,title:'Selected picture'};
      assert.equal((await post('theo','streaming',write)).body.error,'forbidden');
      assert.equal((await post('mara','streaming',{...write,generation:-1})).body.error,'forbidden');
      assert.ok((await post('mara','streaming',write)).body.ok);
      const read=(await post('mara','presence',{channel})).body.result.tracks.find(t=>t.track===root.track);
      assert.deepEqual([read.title,read.viewers,read.allocation.requested_kbps],['Selected picture',2,5000]);
    });
    await t.test('the Stop fence answers {} for another member, an old generation or no root',async()=>{
      const root=(await post('mara','presence',{channel})).body.result.tracks.find(t=>t.kind==='video' && t.rendition_of==null);
      const end={op:'end_publication',channel,track:root.track,generation:root.generation};
      for (const [who,command] of [['theo',end],['mara',{...end,generation:root.generation+1}],['mara',{...end,track:-1}],['mara',{...end,track:300}]])
        assert.deepEqual((await post(who,'streaming',command)).body,{ok:true,result:{}});
      for (const bad of [{track:'x'},{generation:1.5},{track:null}])
        assert.equal((await post('mara','streaming',{...end,...bad})).body.error,'invalid_request');
      const after=(await post('mara','presence',{channel})).body.result.tracks.find(t=>t.track===root.track && t.kind==='video');
      assert.equal(after?.generation,root.generation,'nothing ended');
    });
    if (real) await t.test('private grant, committed target and stable generation on the real host',async()=>{
      const stop=await secondShare();
      try {
        const own=await rootOf('theo');
        assert.deepEqual(own.allocation,{requested_kbps:25000,effective_kbps:0,limiting_reason:'no_viewers'});
        assert.equal((await post('mara','presence',{channel})).body.result.tracks.find(x=>x.track===own.track).allocation,undefined);
        const write={op:'set_publication',channel,track:own.track,generation:own.generation,requested_kbps:15000,title:'Code editor'};
        for (const bad of [{title:''},{title:'x'.repeat(129)},{requested_kbps:1000001},{requested_kbps:1.5}])
          assert.equal((await post('theo','streaming',{...write,...bad})).body.error,'invalid_request');
        assert.equal((await post('theo','streaming',{...write,generation:own.generation+1})).body.error,'forbidden');
        assert.ok((await post('theo','streaming',write)).body.ok);
        const updated=await rootOf('theo');
        assert.deepEqual([updated.generation,updated.title,updated.allocation.requested_kbps],[own.generation,'Code editor',15000]);
      } finally { await stop(); }
    });
    if (!real) await t.test('desktop picker scope, one-use handles, bound transport and Stop over update',async()=>{
      const b=await launchBrowser({label:'wp8-contract-picker',disableGpu:true,profileRoot:h.profiles});
      try {
        await b.navigate(h.hostBase+'/client/');
        assert.equal(await b.evaluate("typeof window.__noiseDesktop?.listShareSources"),'undefined');
        await b.navigate(h.origin+'/client/');
        // Demo peers choose their own track numbers. Reserve distinct test
        // IDs from the physical presence snapshot, including hidden lanes.
        const busy = new Set((await post('jamie','presence',{channel},h.hostBase)).body.result.tracks.map(t=>t.track));
        const free = publicationIds.filter(i=>!busy.has(i)).reverse();
        assert.ok(free.length>=4);
        const [first, audio, second, nextAudio] = free;
        const setup=`window.bridge=window.__noiseDesktop;
          window.select=async id=>{const picker=await bridge.openSharePicker();await bridge.listShareSources(picker);
            return bridge.selectShareSource(picker,id)};
          window.config={channel:${channel},track:${first},audioTrack:${audio},session:${JSON.stringify(h.members.jamie.token)},
            pin:${JSON.stringify(h.pin)},codec:'av1',resolution:720,fps:30,kbps:5000,color:'sdr',audioMode:'app'};`;
        await b.evaluate(setup);
        assert.equal(await b.evaluate("bridge.listShareSources().then(()=>true,()=>false)"),false);
        const stale=await b.evaluate("select('2')");
        await b.navigate(h.origin+'/client/'); await b.evaluate(setup);
        assert.equal(await b.evaluate("bridge.startNativeShare({...config,startId:crypto.randomUUID(),sourceHandle:"+JSON.stringify(stale)+"}).then(()=>true,()=>false)"),false);
        const ready=await b.evaluate(`(async()=>{window.handle=await select('2');window.startId=crypto.randomUUID();
          return bridge.startNativeShare({...config,startId,sourceHandle:handle})})()`);
        assert.ok(ready.shareId);
        const root=async()=>(await post('jamie','presence',{channel})).body.result.tracks.find(t=>t.track===first);
        assert.equal((await root()).game_audio_track,audio);
        const physical=(await post('jamie','presence',{channel},h.hostBase)).body.result.tracks;
        assert.ok(physical.some(t=>t.track===audio && t.audio_kind==='game'));
        await b.evaluate(`window.update={shareId:${JSON.stringify(ready.shareId)},requestId:crypto.randomUUID(),change:'audio',
          color:'sdr',codec:'av1',audioMode:'off',kbps:5000,resolution:720,fps:30};`);
        assert.equal(await b.evaluate("bridge.updateNativeShare({...update,channel:999}).then(()=>true,()=>false)"),false);
        assert.equal(await b.evaluate("bridge.updateNativeShare({...update,codec:'h264'}).then(()=>true,()=>false)"),false);
        await b.evaluate(`window.realFetch=window.fetch;window.fetch=async(u,o)=>{
          if(o?.body?.includes('"op":"sync"')) await new Promise(r=>window.releaseCommit=r);
          return realFetch(u,o)};window.pendingUpdate=bridge.updateNativeShare(update);void 0`);
        for(let i=0;i<100 && !await b.evaluate('!!window.releaseCommit');i++) await new Promise(r=>setTimeout(r,50));
        assert.ok(await b.evaluate('!!window.releaseCommit'));
        await b.evaluate('bridge.stopNativeShare({startId})');
        assert.deepEqual(await b.evaluate('releaseCommit();pendingUpdate'),{state:'cancelled'});
        assert.equal(await root(),undefined);
        assert.equal(await b.evaluate("bridge.startNativeShare({...config,startId:crypto.randomUUID(),sourceHandle:handle}).then(()=>true,()=>false)"),false);
        await b.evaluate(`window.fetch=realFetch;window.newId=crypto.randomUUID();window.readyEvents=[];
          addEventListener('noise-desktop-share',e=>readyEvents.push(e.detail));
          bridge.startNativeShare({...config,track:${second},audioTrack:${nextAudio},startId:newId,sourceHandle:null,audioMode:'app'})`);
        assert.equal(await b.evaluate("readyEvents.find(e=>e.state==='ready')?.audioMode"),'off');
        assert.match(await b.evaluate("readyEvents.find(e=>e.state==='ready')?.audioNotice"),/App audio unavailable/);
        await b.evaluate("bridge.stopNativeShare({startId})");
        const newer=(await post('jamie','presence',{channel})).body.result.tracks.find(t=>t.track===second);
        assert.ok(newer); assert.equal(newer.game_audio_track,undefined);
        await b.evaluate("bridge.stopNativeShare({startId:newId})");
      } finally {await b.close();}
    });
    if (!real) await t.test('private grant and stable generation across reconfiguration',async()=>{
      const tracks=(await post('jamie','presence',{channel})).body.result.tracks;
      const [track,audioTrack,otherLane]=publicationIds.filter(id=>tracks.every(t=>t.track!==id));
      assert.ok(Number.isInteger(otherLane));
      const sync={op:'sync',channel,track,audioTrack,startId:crypto.randomUUID(),audioMode:'app',color:'sdr',codec:'av1',title:'Code editor',kbps:15000,format:{width:2560,height:1440,fps:60}};
      const read=async who=>(await post(who,'presence',{channel})).body.result.tracks.find(t=>t.track===track);
      assert.ok((await post('jamie','fixture_stream',sync)).body.ok);
      const own=await read('jamie');assert.deepEqual(own.allocation,{requested_kbps:15000,effective_kbps:0,limiting_reason:'no_viewers'});
      assert.equal((await read('mara')).allocation,undefined);
      assert.equal(own.game_audio_track,audioTrack);
      const bound=(await post('mara','presence',{channel})).body.result.tracks.find(t=>t.track===audioTrack);
      assert.deepEqual([bound.audio_kind,bound.video_generation,bound.member_id],['game',own.generation,own.member_id]);
      for (const change of [{codec:'h264'},{color:'hdr'}]) assert.equal((await post('jamie','fixture_stream',{...sync,...change})).body.error,'new_publication_required');
      assert.ok((await post('jamie','fixture_stream',{...sync,audioMode:'off'})).body.ok);
      assert.equal((await read('jamie')).game_audio_track,undefined);
      assert.equal((await post('theo','fixture_stream',{...sync,startId:'collision',track:audioTrack,audioTrack:otherLane})).body.error,'track_busy');
      assert.ok((await post('jamie','fixture_stream',{...sync,title:'Display 1',limited:true})).body.ok);
      const updated=await read('jamie');assert.equal(updated.generation,own.generation);
      assert.deepEqual(updated.allocation,{requested_kbps:15000,effective_kbps:10000,limiting_reason:'server_upload'});
      assert.ok((await post('jamie','fixture_stream',{op:'stop',channel,startId:sync.startId})).body.ok);
      assert.equal(await read('jamie'),undefined);
      assert.equal((await post('jamie','fixture_stream',sync)).body.error,'cancelled');
      const delayed={...sync,startId:crypto.randomUUID()};
      await post('jamie','fixture_stream',{...delayed,op:'stop'});
      assert.equal((await post('jamie','fixture_stream',delayed)).body.error,'cancelled');
    });
    await t.test('a delayed decoder report cannot cross an actual leave and rejoin',async()=>{
      const old=await proof('theo'),bot=h.botOf.theo;
      await bot.evaluate("document.querySelector('[data-action=leave-voice]').click()");
      await bot.evaluate("document.querySelector('#voice-room-"+channel+" [data-action=join-voice]').click()");
      await bot.evaluate("document.querySelector('.join-prompt [data-action=confirm-voice]')?.click()");
      for(let i=0;i<150;i++){
        const current=await proof('theo');
        if (current.client_id && current.occupancy!==old.occupancy) break;
        await new Promise(r=>setTimeout(r,100));
      }
      const current=await proof('theo');
      assert.ok(current.client_id); assert.notEqual(current.occupancy,old.occupancy);
      const late=await post('theo','streaming',{op:'report_decoders',channel,...old,reports:[]});
      assert.equal(late.body.error,'forbidden');
    });
  } finally {await h.close();}
});
}
