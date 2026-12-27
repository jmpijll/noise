// Real sender and watcher through Noise's regular app, local host and owner
// overview. Only the share source is replaced with a generated canvas.
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import {setTimeout as sleep} from 'node:timers/promises';
import {findBrowser,launchBrowser} from './cdp.mjs';
import {startDevUi,installCleanup} from '../dev-ui.mjs';
import {liveButton, menu, sheet} from './streaming-scenes.mjs';

import {motionOptions, syntheticCapture, testMotion, testPlayout, compareReports, traceSender, traceViewer, routeTestWatch} from './quality-motion.mjs';
import {makeTestDownlink, makeTestUplink} from './test-downlink.mjs';
import {syntheticBridge} from './quality-bridge.mjs';
import {watchReports, checkLifecycle, checkMixedVersion, checkStorageLoss} from './quality-lifecycle.mjs';
import {installRecovery, checkRecovery} from './quality-recovery.mjs';
import {auditReports} from './quality-audit.mjs';

const motion=motionOptions(process.argv);
const browser = process.argv.find(arg=>arg.startsWith('--browser='))?.slice(10) ?? 'auto';
if (!['auto','edge','chrome'].includes(browser)) throw Error('Use --browser=edge, chrome or auto');
console.log('Test browser',findBrowser(browser).name);
const trace=motion && process.argv.includes('--trace-sender');
const viewerTrace=motion && process.argv.includes('--trace-viewer');
const blackout=motion && (motion.burstMs || motion.upBurstMs);
const impaired=motion && (motion.downlink || motion.uplink || motion.lossBp || motion.upLossBp || blackout);
const relayTrace=viewerTrace && (impaired || motion.liveTiers || motion.legMs || motion.upLegMs || process.argv.includes('--trace-relay'));
const omitPlayout=process.argv.includes('--without-playout-extension');
if (omitPlayout && !viewerTrace) throw Error('Use --without-playout-extension with a traced motion viewer');
const compare=process.argv.includes('--compare-reports');
const audit=process.argv.includes('--audit-reports');
if (audit && (!trace || !viewerTrace || compare)) throw Error('Audit one traced motion call with both traces enabled');
if (compare && impaired) throw Error('Run link and reporting comparisons separately');
const checkPressure=process.argv.includes('--check-pressure');
const preScale=process.argv.includes('--test-pre-scale');
const holdRestored=process.argv.includes('--test-hold-restored');
if(holdRestored && (!motion?.savedAuto || preScale))
  throw Error('Use hold-restored only with the generated saved 4K30 switch');
if(preScale && (!motion?.switchHeight || motion.switchHeight<=motion.height || motion.fixed))
  throw Error('Use pre-scaling only for a generated source upgrade with motion priority');
const softwareSender=process.argv.includes('--software-sender');
if (softwareSender && (!trace || motion?.codec!=='h264' || process.env.NOISE_TEST_BROWSER_SOFTWARE!=='0'))
  throw Error('Use --software-sender in a traced H.264 motion trial with GPU rendering enabled');
if (checkPressure && (!motion || motion.codec!=='h264' || compare))
  throw Error('Check packet delay and H.264 quantization in a single motion trial');
if (compare && (!motion || motion.testPlayoutMs>=0 || motion.contentHint || motion.seconds>60))
  throw Error('Compare reports with --motion, default playout and 12–60 seconds per interval');
const bridge=process.argv.includes('--bridge');
const retryBridge=process.argv.includes('--retry-bridge');
if (retryBridge && !bridge) throw Error('Use --retry-bridge with --bridge');
const lifecycle=process.argv.includes('--lifecycle');
const legacyHost=process.argv.includes('--legacy-host');
const legacyClient=process.argv.includes('--legacy-client');
const mixed=legacyHost||legacyClient;
const resilience=process.argv.includes('--resilience');
const expiry=process.argv.includes('--verify-expiry');
if (expiry && !resilience) throw Error('Use --verify-expiry with --resilience');
if (resilience && (mixed || lifecycle || bridge || motion)) throw Error('Run resilience checks separately');
if (mixed && (lifecycle || bridge || motion || (legacyHost && legacyClient)))
  throw Error('Run one mixed-version pairing at a time');
if (lifecycle && (bridge || motion)) throw Error('Run lifecycle checks separately');
if (bridge && motion) throw Error('Simulated bridge is for diagnostics only');
const senderPath=bridge?'nvenc':'browser';
const codec=motion?.codec ?? 'h264';
installCleanup();
const host = await startDevUi({binary:process.env.NOISE_TEST_SERVER_BINARY, port:0, seed:'demo',
  allowHostRestart:resilience,
  env:{
    ...(relayTrace ? {NOISE_RTC_DIAG:'1'} : {}),
    // An empty value is an uncapped host. Zero forbids any video.
    ...(motion?.liveTiers ? {NOISE_VIDEO_BUDGET_KBPS:motion.hostKbps ? String(motion.hostKbps) : ''} : {}),
  },
  streaming:'host', voice:false, sessionFile:false, log:()=>{}});
const clients = [];
let link, up;
function measureLinks({limit=false,burst=false,reset=false}={}) {
  for(const [name,proxy,rate,loss,outage] of [
    ['Uplink',up,motion.uplink,motion.upLossBp,motion.upBurstMs],
    ['Downlink',link,motion.downlink,motion.lossBp,motion.burstMs],
  ]) {
    if(!proxy) continue;
    const interval=proxy.measureAndSet(limit?rate:0,burst?outage:0,limit?loss:0);
    if(reset) continue;
    console.log(name+' interval',JSON.stringify(interval));
    assert.ok(interval.deliveredBytes>0,name+' did not carry media');
    if(interval.lossBp || (outage && !burst))
      assert.ok(interval.injectedDrops>0,name+' did not inject the requested loss');
  }
}
const query = selector => 'document.querySelector('+JSON.stringify(selector)+')';
async function until(label, read, ms=20000) {
  const end = Date.now()+ms;
  while (Date.now()<end) {
    const value = await read();
    if (value) return value;
    await sleep(150);
  }
  throw Error('Timed out waiting for '+label);
}
async function click(b, selector) {
  await until(selector,()=>b.evaluate('!!'+query(selector)+' && !'+query(selector)+'.disabled'));
  await b.evaluate(query(selector)+'.click()');
}
const samples = async () => (await host.api('jamie','health',{op:'overview'})).video.client_samples;
async function open(key) {
  const b = await launchBrowser({browser,label:'quality-'+key, disableGpu:process.env.NOISE_TEST_BROWSER_SOFTWARE!=='0',
    disableVideoEncodeAcceleration:softwareSender && key==='jamie',headless:true,profileRoot:host.profiles});
  clients.push(b);
  const proxy=key==='mara'?link:up;
  if (proxy) {
    await b.send('Page.addScriptToEvaluateOnNewDocument',{source:'if(window===top) ('+routeTestWatch.toString()+')('+JSON.stringify(proxy.link)+')'});
  }
  if (key==='jamie' && trace) {
    await b.send('Page.addScriptToEvaluateOnNewDocument',{source:'if(window===top) ('+traceSender.toString()+')()'});
  }
  if (key==='mara' && viewerTrace) {
    await b.send('Page.addScriptToEvaluateOnNewDocument',{source:'if(window===top) ('+traceViewer.toString()+')('+omitPlayout+')'});
  }
  await b.send('Page.addScriptToEvaluateOnNewDocument',{source:`
    if (window === window.top) {
    localStorage.setItem('noise.web.media.v1', JSON.stringify(${JSON.stringify({
      codec, fps:motion?.senderFps ?? 60, audio:false,
      ...(motion?.senderFps === 30 ? {resolution:motion.savedAuto?2160:1440} : {}),
    })}));
    (${syntheticCapture.toString()})(${JSON.stringify(motion)});
    }
  `});
  if (key==='mara' && motion?.testPlayoutMs>=0) {
    await b.send('Page.addScriptToEvaluateOnNewDocument',{source:'('+testPlayout.toString()+')('+motion.testPlayoutMs+')'});
  }
  if (bridge && key==='jamie') {
    await b.send('Page.addScriptToEvaluateOnNewDocument',{source:'if(window===top) ('+syntheticBridge.toString()+')()'});
  }
  if (lifecycle || mixed || resilience || audit) {
    await b.send('Page.addScriptToEvaluateOnNewDocument',{source:'if(window===top) ('+watchReports.toString()+')('+(lifecycle && key==='mara')+','+audit+')'});
  }
  if (resilience) await b.send('Page.addScriptToEvaluateOnNewDocument',{source:'if(window===top) ('+installRecovery.toString()+')()'});
  return join(b,key);
}
async function join(b,key) {
  await b.navigate(host.signInUrl(key));
  await click(b,'#channels button[data-id="'+host.channels.lounge+'"]');
  await until('join card or voice connection',()=>b.evaluate("!!document.querySelector('.join-prompt [data-action=confirm-voice]') || !!document.querySelector('.media-call')?.textContent.includes('Voice connected')"));
  if (await b.evaluate("!!document.querySelector('.join-prompt [data-action=confirm-voice]')"))
    await click(b,'.join-prompt [data-action=confirm-voice]');
  await until('voice connection',()=>b.evaluate("document.querySelector('.media-call')?.textContent.includes('Voice connected')"));
  return b;
}
async function chooseRate(pub,mbps) {
  await until('Custom rate controls',()=>pub.evaluate(`(() => {
    const root=document.querySelector(${JSON.stringify(sheet)});
    root?.querySelector('.share-presets [aria-expanded=false]')?.click();
    const custom=root?.querySelector('[data-preset=Custom]');
    if(!custom) return false;
    custom.click();
    const [,resolution,fps,bitrate]=root.querySelectorAll('.share-custom select');
    for (const [field,value] of [[resolution,${motion.height}],[fps,${motion.senderFps}],[bitrate,${mbps}]]) {
      if(!field.checkVisibility() || field.disabled) throw Error('Custom control unavailable');
      field.value=String(value);
      if(!field.value) throw Error('Missing Custom choice');
      field.dispatchEvent(new Event('change',{bubbles:true}));
    }
    return true;
  })()`));
}
async function startGap(view) {
  await view.evaluate(`(() => {
    const video=document.querySelector('.media-tile video');
    let last=performance.now(),gap=0,id,prior;
    const record=(now,info)=>{
      if(now-last>gap) {
        gap=now-last;
        window.switchGapAt=Math.round(performance.timeOrigin+last);
        window.switchGapDetail=null;
        if (info && prior) {
          const elapsed=key=>Number.isFinite(info[key]-prior[key]) ? Math.round(info[key]-prior[key]) : null;
          window.switchGapDetail={before:prior.height,after:info.height,received:elapsed('receiveTime'),
            submitted:elapsed('presentationTime'),capture:elapsed('captureTime'),
            media:Math.round((info.mediaTime-prior.mediaTime)*1000),frames:elapsed('presentedFrames'),
            decode:Math.round(info.processingDuration*1000)};
        }
      }
    };
    const tick=(_,info)=>{const now=performance.now();record(now,info);last=now;prior=info;id=video.requestVideoFrameCallback(tick);};
    id=video.requestVideoFrameCallback(tick);
    window.switchGap=(finish=true)=>{if(finish)video.cancelVideoFrameCallback(id);record(performance.now());return gap;};
    // Keep 'last' across a rate or outage boundary. A pause can start
    // before endMotion and finish after the next reader is installed.
    window.resetGap=()=>{gap=0;};
  })()`);
}
async function liveRates(pub,view,ready) {
  const cases=[5,20,5,20];
  const [first]=ready;
  const checks={};
  await pub.evaluate(`(() => {
    window.rateWarnings={};
    const collect=()=>{
      for (const [k,s] of Object.entries({toast:'.stream-toast[data-kind=grant]',chip:'.sender-constraint'})) {
        const element=document.querySelector(s);
        if (!element || element.hidden) continue;
        const text=element.textContent;
        if(k==='toast' || /server/i.test(text)) {
          rateWarnings[k]=true;
          rateWarnings.lastServerMs=Math.round(performance.now()-window.rateStart);
        }
        if(/Server upload budget is limiting quality/i.test(text)) rateWarnings.causal=true;
        if(/Negotiated session cap/.test(text)) rateWarnings.session=true;
      }
    };
    window.rateStart=performance.now();
    window.collectRateWarnings=collect;
    new MutationObserver(collect).observe(document.body,{childList:true,subtree:true,characterData:true});
    collect();
  })()`);
  link?.measureAndSet(0);
  for (const [i,selected] of cases.entries()) {
    const mbps=motion.cancelEdits ? cases[0] : selected;
    const cap=i===1 || i===2 ? motion.downlink : 0;
    console.log('Tier phase',i,'request',mbps,'hostKbps',motion.hostKbps,'viewerKbps',cap);
    if(i) {
      await startGap(view);
      // Same six-second observation as --hold-sheet, before opening any UI.
      if (motion.waitBeforeSheet) {
        await sleep(6000);
        console.log('Tier gap before opening ms',await view.evaluate('switchGap(false)'));
      }
      await click(pub,liveButton);
      await click(pub,menu+' [data-control=chart]');
      await chooseRate(pub,selected);
      if(motion.holdSheet) await sleep(6000);
      console.log('Tier gap before submit ms',await view.evaluate('switchGap(false)'));
      await pub.evaluate('window.rateStart=performance.now();window.rateWarnings={}');
      link?.measureAndSet(cap);
      await click(pub,sheet+(motion.cancelEdits?' .cancel':' .submit'));
      await until('applied quality',()=>pub.evaluate('!'+query(sheet)));
    }
    const result=await testMotion({...motion,customMbps:mbps},pub,view,samples);
    if(i) {
      const gap=await view.evaluate('switchGap()');
      console.log('Tier transition and interval gap ms',gap,'startedMs',await view.evaluate('window.switchGapAt'));
      result.transition=gap<=250;
    }
    if(link) {
      const interval=link.measureAndSet(cap);
      console.log('Downlink interval',JSON.stringify(interval));
      assert.ok(interval.deliveredBytes>0);
    }
    const reports=await samples();
    assert.ok(reports.every(s=>s.generation===first.generation && s.codec===first.codec));
    assert.deepEqual([...new Set(reports.map(s=>s.leg))].sort(),[...new Set(ready.map(s=>s.leg))].sort());
    assert.deepEqual(await pub.evaluate('fixtureSources()'),['live']);
    const last=reports.filter(s=>s.path==='browser').at(-1).metrics;
    const params=await pub.evaluate('senderTrace.at(-1)');
    await click(pub,liveButton);
    const grant=await until('sender health grant',()=>pub.evaluate(query(menu+' [data-grant]')+'?.textContent.split(" · Grant ").at(-1)'));
    await pub.evaluate(query(menu)+'.hidePopover()');
    const warnings=await pub.evaluate('collectRateWarnings();window.rateWarnings');
    const expected=Math.min(mbps*1000,motion.hostKbps || Infinity);
    const limited=expected<mbps*1000;
    console.log('Tier settled',JSON.stringify({grant,warnings,request:last.requested_kbps,allocated:last.grant_kbps,
      max:params.maxBitrate,scale:params.scale,available:last.available_kbps,actual:last.kbps}));
    result.request=last.requested_kbps===mbps*1000 && params.maxBitrate===mbps*1e6 && params.maxFps===motion.senderFps;
    result.grant=last.grant_kbps===expected && grant===expected/1000+' of '+mbps+' Mbps'+(limited?' · server video budget full':'');
    // At downgrade the previous grant can still be on screen until commit.
    // Require it to disappear within one sender sample, and no server
    // attribution at any point in a run with an unlimited host.
    result.warning=limited ? !!warnings.toast && !warnings.causal && !warnings.session :
      (!warnings.toast && !warnings.chip) || (i===2 && motion.hostKbps>0 && warnings.lastServerMs<=1000);
    console.log('Motion checks',JSON.stringify(result));
    checks['tier'+i]=Object.values(result).every(Boolean);
  }
  return checks;
}
async function exercise() {
  const pub = await open('jamie');
  const view = await open('mara');
  if (process.argv.includes('--decoder-matrix')) {
    const matrix = await view.evaluate(`(async () => {
      const {RoomMedia} = await import('/client/room-media.mjs');
      const media = Object.create(RoomMedia.prototype);
      const caps = RTCRtpReceiver.getCapabilities('video').codecs;
      const rows = [];
      for (const codec of ['av1','h264','h265']) {
        const advertised = caps.some(c=>c.mimeType.toLowerCase()==='video/'+codec);
        for (const [width,height] of [[2560,1440],[3840,2160]]) {
          const format = {width,height,fps:60};
          const info = await media.decoderInfo(codec,format);
          const warning = await media.decodeState({codec,format});
          rows.push({codec,height,advertised,available:info?.supported ?? null,
            smooth:info?.smooth ?? null,efficient:info?.powerEfficient ?? null,warning});
        }
      }
      return rows;
    })()`);
    console.log('Decoder matrix',JSON.stringify(matrix));
    assert.equal(matrix.length,6);
    for (const row of matrix) {
      if (!row.advertised) assert.equal(row.warning,'unsupported');
      else if (row.height===1440) assert.equal(row.warning,null);
    }
  }
  await click(pub, liveButton);
  if (bridge) {
    // W239: picking a source in the Windows picker goes live immediately.
    await click(pub,'.capture-source[data-id="1"]');
    await until('simulated native publication',async()=>(await samples()).some(s=>s.path==='nvenc'));
  } else {
    // W239: video-only browser capture goes live straight after the picker.
    await until('video publication',()=>pub.evaluate('!!document.querySelector(".sender-tile")'));
    if (motion) {
      await click(pub, liveButton);
      await click(pub, menu+' [data-control=chart]');
      if(motion?.customMbps) await chooseRate(pub,motion.customMbps);
      if (motion?.fixed) {
        await until('Custom share options',()=>pub.evaluate(`(() => {
          const root=document.querySelector(${JSON.stringify(sheet)});
          root?.querySelector('.share-presets [aria-expanded=false]')?.click();
          const custom=root?.querySelector('[data-preset=Custom]');
          if(!custom) return false;
          if(custom.getAttribute('aria-pressed')!=='true') custom.click();
          const box=[...root.querySelectorAll('.share-advanced label')].find(l=>l.textContent.trim()==='Prioritize frame rate')?.querySelector('input');
          if(!box?.checkVisibility() || box.disabled) throw Error('Priority checkbox unavailable');
          if(box.checked) box.click();
          return !box.checked;
        })()`));
      }
      if (motion?.senderFps === 30 && !motion.customMbps && !motion.savedAuto) {
        // 18 Mbps is a per-share choice, not a saved bitrate preference.
        await until('custom bitrate',()=>pub.evaluate(`(() => {
          const option = [...document.querySelectorAll(${JSON.stringify(sheet+' select option')})]
            .find(o=>o.textContent==='18 Mbps');
          if (!option) return false;
          option.selected=true;
          option.parentElement.dispatchEvent(new Event('change',{bubbles:true}));
          return true;
        })()`));
      }
      const preset=await until('active preset',()=>pub.evaluate(query(sheet+' .share-quality [data-preset][aria-pressed=true] b')+'?.textContent'));
      assert.equal(preset,motion.customMbps || motion.senderFps===30 || motion.fixed ? 'Custom':'High');
      console.log('Applied preset',preset);
      await click(pub, sheet+' .submit');
      await until('applied quality',()=>pub.evaluate('!'+query(sheet)));
    }
  }
  await click(view,'.tile-watch:not(:disabled)');
  await until('viewer playback',()=>view.evaluate('document.querySelector(".media-tile video")?.videoWidth>0'));
  if (mixed) {
    await checkMixedVersion({clients,view,samples,legacyHost});
    await click(pub,liveButton);
    await click(pub,menu+' .danger');
    for (const b of clients) assert.deepEqual(b.pageErrors,[]);
    return;
  }
  const ready = lifecycle ? await checkLifecycle({pub,view,samples,click,until}) : await until('reports for both peers',async()=>{
    const entries = await samples();
    return [senderPath,'viewer'].every(path=>entries.some(s=>s.path===path && s.metrics.fps>0 && s.metrics.kbps>0)) && entries;
  });
  assert.equal(new Set(ready.map(s=>s.generation)).size,1);
  assert.equal(new Set(ready.map(s=>s.leg)).size,2);
  assert.ok(ready.every(s=>Math.abs(Date.now()-s.at_ms) < 30000));
  const actualCodec=ready.find(s=>s.path===senderPath).codec;
  if (codec==='auto') assert.ok(['av1','h265','h264','vp9','vp8'].includes(actualCodec));
  else assert.equal(actualCodec,codec);
  assert.ok(ready.every(s=>s.codec===actualCodec && !('peer' in s)));
  if (resilience) {
    await checkRecovery({clients,host,pub,view,ready,samples,click,until,join,expiry});
    return;
  }
  if (bridge) {
    assert.ok(!JSON.stringify(ready).includes('DO-NOT-REPORT'));
    const native=ready.find(s=>s.path==='nvenc');
    assert.equal(native.hardware,true);
    assert.equal(native.metrics.kbps,10220);
    assert.equal(native.metrics.capture_fps,31);
    assert.equal(native.metrics.encode_us,1234);
    assert.equal(native.metrics.target_kbps,11000);
    assert.equal(native.metrics.viewer_kbps,11000);
    if (retryBridge) {
      await pub.evaluate('window.__noiseDesktop.simulateHelperFailure()');
      await until('manual browser retry',()=>pub.evaluate(query(liveButton+'.needs-picker')+'?.title==="Use the system picker"'));
      assert.equal(await pub.evaluate('typeof window.noisePaintCount'),'undefined');
      await click(pub,liveButton);
      const retry=await until('browser publication after helper failure',async()=>
        (await samples()).find(s=>s.path==='browser' && s.metrics.fps>0));
      assert.equal(retry.browser_reason,'native_retry');
      assert.notEqual(retry.generation,native.generation);
      await click(view,'.tile-watch:not(:disabled)');
      await until('playback after retry',()=>view.evaluate('document.querySelector(".media-tile video")?.videoWidth>0'));
      await until('new viewer telemetry',async()=>(await samples()).some(s=>
        s.path==='viewer' && s.generation===retry.generation && s.metrics.fps>0));
      await click(pub,liveButton);
      await click(pub,menu+' .danger');
      for (const b of clients) assert.deepEqual(b.pageErrors,[]);
      console.log('PASS committed helper failure requires a new gesture and yields a fresh browser stream and viewer');
      return;
    }
    assert.equal(native.metrics.uplink_kbps,22000);
    assert.equal(native.metrics.grant_kbps,native.metrics.requested_kbps);
    console.log('PASS simulated native IPC rates and privacy through real Rust host');
  }
  if (!motion) {
    await until('compositor rate in owner telemetry',async()=>
      (await samples()).some(s=>s.path==='viewer' && s.metrics.compositor_fps>0));
    console.log('PASS viewer compositor cadence in owner health');
  }
  console.log('Both legs in owner health',JSON.stringify(ready.slice(-2)));
  if(motion) {
    const sender = ready.find(s=>s.path==='browser');
    const custom4k60=motion.customMbps && motion.height===2160 && motion.senderFps===60;
    if (custom4k60) assert.ok([30,60].includes(sender.metrics.requested_fps));
    else assert.equal(sender.metrics.requested_fps, motion.senderFps);
    assert.equal(sender.metrics.requested_kbps,(motion.savedAuto?10:motion.customMbps || 18)*1000);
    console.log('Applied target',actualCodec,sender.metrics.requested_fps,sender.metrics.requested_kbps);
    if (compare) {
      await compareReports(motion,pub,view,samples,click);
      await click(pub,liveButton);
      await click(pub,menu+' .danger');
      for (const b of clients) assert.deepEqual(b.pageErrors,[]);
      return;
    }
    if (impaired && !motion.liveTiers) {
      await startGap(view);
      measureLinks({reset:true});
      const phases=blackout ? ['baseline'] : ['baseline','limited'];
      for (const phase of phases) {
        console.log('Link phase',phase);
        const checks=await testMotion(motion,pub,view,samples);
        const gap=await view.evaluate('(()=>{const gap=switchGap(false);resetGap();return gap;})()');
        console.log('Link interval gap ms',gap);
        checks.transition=gap<=250;
        measureLinks({limit:phase==='baseline' && !blackout,burst:!!blackout});
        console.log('Motion checks',JSON.stringify(checks));
        if(!Object.values(checks).every(Boolean)) process.exitCode=1;
      }
      console.log('Link phase',blackout?'burst':'recovery');
    }
    if(motion.switchHeight) {
      console.log('Switch phase window');
      const before=await testMotion(motion,pub,view,samples);
      console.log('Motion checks',JSON.stringify(before));
      if(!Object.values(before).every(Boolean)) process.exitCode=1;
      if(holdRestored) {
        console.log('Experimental resolution preference after 4K restoration');
        await pub.evaluate(`(() => {
          const proto=RTCRtpSender.prototype, set=proto.setParameters;
          proto.setParameters=async function(p) {
            if(this.track?.kind==='video' && this.track.getSettings().height===2160 &&
               p.encodings[0].scaleResolutionDownBy===1 && p.degradationPreference==='maintain-framerate') {
              proto.setParameters=set;
              p.degradationPreference='maintain-resolution';
              window.heldRestore=true;
            }
            return set.call(this,p);
          };
        })()`);
      }
      if(preScale) {
        console.log('Experimental scale before source replacement');
        await pub.evaluate(`(() => {
          const proto=RTCRtpSender.prototype, replace=proto.replaceTrack;
          proto.replaceTrack=async function(next) {
            if(next?.kind==='video' && this.track?.kind==='video') {
              proto.replaceTrack=replace;
              const p=this.getParameters();
              p.encodings[0].scaleResolutionDownBy=next.getSettings().height / this.track.getSettings().height;
              p.degradationPreference='maintain-resolution';
              await this.setParameters(p);
              window.preScaled=p.encodings[0].scaleResolutionDownBy;
            }
            return replace.call(this,next);
          };
        })()`);
      }
      await startGap(view);
      await click(pub,liveButton);
      await click(pub,menu+' [data-control=win]');
      await until('old track stopped',()=>pub.evaluate('fixtureSources().join() === "ended,live"'));
      await sleep(2000);
      const gap=await view.evaluate('switchGap()');
      console.log('Switch max callback gap ms',gap);
      console.log('Switch gap detail',JSON.stringify(await view.evaluate('window.switchGapDetail ?? null')));
      if(preScale) assert.equal(await pub.evaluate('window.preScaled'),motion.switchHeight/motion.height);
      if(gap>250) process.exitCode=1;
      console.log('Switch phase monitor');
    }
    const outcomes=motion.liveTiers ? await liveRates(pub,view,ready) : await testMotion(motion.switchHeight ? {...motion,height:motion.switchHeight} : motion,pub,view,samples);
    if(motion.switchHeight) {
      if(holdRestored) assert.equal(await pub.evaluate('window.heldRestore'),true);
      const after=await samples();
      assert.ok(after.length && after.every(s=>s.generation===sender.generation && s.codec===actualCodec));
      assert.deepEqual([...new Set(after.map(s=>s.leg))].sort(),[...new Set(ready.map(s=>s.leg))].sort());
      const last=after.filter(s=>s.path==='browser').at(-1);
      console.log('Switch final target',last.metrics.requested_kbps,'grant',last.metrics.grant_kbps);
      assert.equal(last.metrics.requested_kbps,motion.savedAuto?21000:sender.metrics.requested_kbps);
      if (motion.savedAuto) assert.equal(last.metrics.grant_kbps,21000);
      if(!motion.savedAuto) assert.ok(after.filter(s=>s.path==='browser').every(s=>s.metrics.requested_kbps===sender.metrics.requested_kbps));
    }
    if((link || up) && !motion.liveTiers) {
      if(impaired) {
        const gap=await view.evaluate('switchGap()');
        console.log('Link interval gap ms',gap);
        outcomes.transition=gap<=250;
      }
      measureLinks();
    }
    if(viewerTrace) {
      const rows=await view.evaluate('window.viewerTrace');
      const extension=await view.evaluate('window.playoutExtension');
      console.log('Playout extension',JSON.stringify(extension));
      if(omitPlayout) assert.deepEqual(extension,{offered:false,accepted:false});
      console.log('Viewer trace',JSON.stringify(rows));
      assert.ok(rows.some(r=>r.decoded>0 && r.playback>0),'Missing decoded or video playback samples');
      if(relayTrace) {
        // The temporary host log also contains non-public fixture details.
        // Only copy complete numeric diagnostics and closed reason codes.
        const log=(await readFile(host.logFile,'utf8')).split(/\r?\n/);
        const lines=log.filter(line=>/^RTC_DIAG leg=\d+ track=\d+(?: [A-Za-z_]+=-?\d+)+ pli_in=\d+$/.test(line));
        for(const line of log) {
          if(/^RTC_PUB track=\d+ age_ms=\d+ gap_ms=\d+ arrival_ms=\d+ media_ms=\d+ assembly_ms=\d+ (?:frame_bytes=\d+ )?contiguous=[01] keyframe=[01] remb_kbps=\d+$/.test(line) ||
              /^RTC_REPAIR track=\d+ age_ms=\d+ cause=(Connected|Browser|OrderGap|Retry|Shed|Burst|Refused)$/.test(line) ||
              /^RTC_REORDER track=\d+ skipped=\d+ held=\d+ waited_ms=\d+$/.test(line))
            console.log(line);
        }
        for(const line of lines) console.log(line);
        assert.ok(lines.length,'No relay diagnostics from the local host');
      }
    }
    if (trace) {
      const traceRows=await pub.evaluate('window.senderTrace');
      console.log('Sender trace',JSON.stringify(traceRows));
      const first=traceRows.find(r=>r.maxFps!=null);
      console.log('Capture settings',JSON.stringify(first));
      assert.equal(first?.maxFps,custom4k60 ? 30 : motion.senderFps);
      assert.equal(first?.maxBitrate,sender.metrics.requested_kbps*1000);
      if (motion.savedAuto) assert.equal(traceRows.at(-1)?.maxBitrate,21e6);
      assert.equal(first?.policy,motion.fixed?'maintain-resolution':'maintain-framerate');
      if (softwareSender) {
        assert.equal(first.hardware,false,'Browser did not confirm software H.264');
        assert.equal(first.impl,'openh264','Unexpected software encoder implementation');
      }
      if (!motion.contentHint) assert.equal(first?.hint,motion.fixed?'detail':'motion');
    }
    if (motion.contentHint) {
      const hint=await pub.evaluate('window.hintCheck');
      console.log('Experimental capture hint',hint);
      assert.equal(hint?.requested,'motion');
      assert.equal(hint.applied,motion.contentHint);
    }
    if (motion.testPlayoutMs>=0) {
      const actual=await view.evaluate('window.hintProof');
      console.log('Experimental video playout override',actual);
      assert.ok(Object.keys(actual).length>0);
      for(const [key,value] of Object.entries(actual))
        assert.ok(Math.abs(value-(key==='jitterBufferTarget'?motion.testPlayoutMs:motion.testPlayoutMs/1000))<0.0001);
    }
    console.log('Motion checks',JSON.stringify(outcomes));
    if (audit) await auditReports(pub,view,samples,motion);
    if (trace && motion.codec === 'h264') {
      // Check profile-specific predictions after the timed phases. Never
      // export capabilities, SDP or platform names from the production app.
      const profiles=await pub.evaluate(`(async()=>{
        const predictions={};
        for(const c of RTCRtpSender.getCapabilities('video').codecs) {
          if(!/^video\\/h264$/i.test(c.mimeType)||!c.sdpFmtpLine?.includes('packetization-mode=1')) continue;
          const id=/profile-level-id=([a-f0-9]{6})/i.exec(c.sdpFmtpLine)?.[1];
          if(!id||predictions[id]) continue;
          try {
            const {supported,smooth,powerEfficient}=await Promise.race([
              navigator.mediaCapabilities.encodingInfo({type:'webrtc',video:{
                contentType:'video/H264; profile-level-id='+id,width:1920,height:1080,framerate:60,bitrate:5000000}}),
              new Promise(resolve=>setTimeout(()=>resolve({}),800))
            ]);
            predictions[id]={supported,smooth,powerEfficient};
          } catch { predictions[id]={}; }
        }
        return predictions;
      })()`);
      console.log('H264 1080p60 5 Mbps profile estimates',JSON.stringify(profiles));
      // The negotiated level can differ from getCapabilities(). Compare
      // the startup prediction at the applied sender limits, separately
      // from the fixed 5 Mbps reference above.
      const actual=await pub.evaluate(`(async()=>{
        const first=window.senderTrace.find(r=>r.profile && r.width>0 && r.height>0 && r.maxFps>0 && r.maxBitrate>0);
        if (!first) return null;
        const {profile,width,height,maxFps:framerate,maxBitrate:bitrate,hardware,impl}=first;
        const video={contentType:'video/H264; profile-level-id='+profile,width,height,framerate,bitrate};
        const result={video,hardware,impl};
        try {
          const info=await Promise.race([
            navigator.mediaCapabilities.encodingInfo({type:'webrtc',video}),
            new Promise(resolve=>setTimeout(()=>resolve(null),800))
          ]);
          if (info) result.predicted={supported:info.supported,smooth:info.smooth,powerEfficient:info.powerEfficient};
        } catch { /* Missing capability data leaves the prediction unknown. */ }
        return result;
      })()`);
      console.log('H264 initial negotiated profile and configured limits',JSON.stringify(actual));
    }
    const video=(await host.api('jamie','health',{op:'overview'})).video;
    console.log('Relay',JSON.stringify(video.metrics));
    if(checkPressure) {
      const pressure=video.client_samples.filter(s=>s.path==='browser').map(s=>s.metrics)
        .filter(m=>m.h264_qp!=null && m.packet_delay_ms!=null);
      assert.ok(pressure.length>=2,'Missing repeat browser pressure readings');
      assert.ok(pressure.every(m=>m.h264_qp>=0 && m.h264_qp<=51 && m.max_packet_delay_ms>=m.packet_delay_ms));
      console.log('Pressure samples',pressure.length,'peak ms',Math.max(...pressure.map(m=>m.max_packet_delay_ms)));
    }
    if(viewerTrace && (link || up)) console.log('Watch trace',JSON.stringify(video.watch_samples));
    if(!Object.values(outcomes).every(Boolean)) process.exitCode=1;
  }
  await click(pub,'#open-settings');
  await click(pub,'button[data-page=health]');
  const reports = '[data-part="stream-clients"]';
  await until('owner report rows',()=>pub.evaluate('!!'+query(reports)));
  if (!await pub.evaluate('!!document.querySelector("#health-advanced")?.open'))
    await click(pub,'#health-advanced > summary');
  if (!await pub.evaluate('!!document.querySelector("#health-streams")?.open'))
    await click(pub,'summary[data-key=diagnostics]');
  const summary=await pub.evaluate(query(reports)+'.innerText');
  const expectedCodec=codec==='auto'?actualCodec:codec;
  assert.match(summary,new RegExp((bridge?"NVENC sender .*":"Browser sender .*")+expectedCodec.toUpperCase()));
  // The bridge changes only the publisher. The receiving browser still uses WebRTC.
  assert.match(summary,new RegExp("WebRTC viewer .*"+expectedCodec.toUpperCase()));
  assert.match(summary,bridge?/encoded 60 fps/:/capture [0-9]+ fps/);
  if(audit) {
    assert.match(summary,/longest callback gap \d+ ms/);
    console.log('PASS owner UI shows completed callback gaps');
  }
  if (checkPressure) {
    assert.match(summary,/H\.264 QP \d+/);
    assert.match(summary,/peak \d+ ms/);
  }
  if (bridge) assert.match(summary,/capture 31 fps .*encode 1[.,]2 ms/);
  if (motion?.contentHint) {
    const sizes=summary.match(/capture \d+×\d+ → encoded \d+×\d+/);
    if (sizes) {
      const factor=summary.match(/requested downscale [\d.]+×/);
      assert.ok(factor,'changed dimensions should show the requested scale');
      console.log('Owner scale check',sizes[0],factor[0]);
    }
  }
  console.log('PASS owner UI shows sender, viewer, codec and frame rate');
  for (const b of clients) {
    if (b!==pub) await click(b,'#open-settings');
    await click(b,'button[data-page=media]');
    if (await b.evaluate("document.querySelector('#prefs-more').hidden")) await click(b,'#more-voice');
    await click(b,'#stream-reports');
    await until('preference saved',()=>b.evaluate("JSON.parse(localStorage.getItem('noise.web.media.v1')).streamReports === false"));
  }
  await sleep(600);
  const count = (await samples()).length;
  await sleep(6200);
  assert.equal((await samples()).length,count);
  await click(view,'#stream-reports');
  await until('viewer resumed',async()=>(await samples()).length>count);
  assert.ok((await samples()).slice(count).every(s=>s.path==='viewer'));
  if (lifecycle) {
    await view.evaluate('window.qualityAudit.holdNext=true');
    await until('pending report',()=>view.evaluate('window.qualityAudit.held'),8000);
  }
  if (!motion) {
    // A second document on the same origin opts out. A legacy page then
    // saves a preferences blob without the streamReports field.
    await view.evaluate(`(() => {
      const frame = document.createElement('iframe');
      frame.hidden = true;
      document.body.append(frame);
      const storage = frame.contentWindow.localStorage;
      storage.setItem('noise.web.stream-reports.v1','off');
      storage.setItem('noise.web.media.v1',JSON.stringify({voiceVolume:70}));
      frame.remove();
    })()`);
    await until('cross-tab opt out',()=>view.evaluate("!document.querySelector('#stream-reports').checked"),2500);
    if (lifecycle) {
      const elapsed=await until('pending report aborted',()=>view.evaluate('window.qualityAudit.aborted'),1500);
      assert.ok(elapsed<2000,'pending request should abort before the timeout');
      console.log('PASS opt out cancelled held request within',Math.round(elapsed),'ms of request start');
    }
    await sleep(500);
    const paused = (await samples()).length;
    await sleep(6200);
    assert.equal((await samples()).length,paused);
    await click(view,'#stream-reports');
    await until('viewer reports resume after explicit opt in',async()=>(await samples()).length>paused);
    console.log('PASS cross-tab opt out survives a legacy preferences save');
  }
  if (lifecycle) await checkStorageLoss({view,click,until});
  await click(pub,'button[data-page=desktop]');
  await click(pub,'#desktop-advanced summary');
  await click(pub,'#share-details-on');
  await click(pub,'#settings-close');
  await click(pub,liveButton);
  if (!bridge) {
    await click(pub,menu+' .share-diagnostics:not(.share-health) summary');
    assert.match(await pub.evaluate(query(menu+' .share-diagnostics:not(.share-health) div')+'.innerText'),/Browser capture/);
  }
  await click(pub,menu+' .danger');
  for(const b of clients) assert.deepEqual(b.pageErrors,[]);
  console.log('PASS client settings stop reports during live media and independently resume');
}
try {
  if (motion && (motion.downlink || motion.burstMs || motion.lossBp || motion.legMs))
    link=await makeTestDownlink(host.localRtc,Date.now,motion.legMs);
  if (motion && (motion.uplink || motion.upBurstMs || motion.upLossBp || motion.upLegMs))
    up=await makeTestUplink(host.localRtc,Date.now,motion.upLegMs);
  await exercise();
} catch (error) {
  for (const b of clients) console.error('Client',b.pageErrors.slice(-3),await b.evaluate(`[...document.querySelectorAll('.media-call,.tile-watch,.media-source small,.stream-toast,.voice-stage button')].map(e=>e.textContent).slice(0,14)`).catch(()=>[]));
  const recent = await samples().catch(()=>[]);
  console.error('Latest synthetic reports',JSON.stringify(recent?.slice(-2)));
  throw error;
} finally {
  link?.close();
  up?.close();
  for (const b of clients) await b.close();
  await host.close();
}
