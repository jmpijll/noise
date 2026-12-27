// Optional load for stream-quality.mjs. Paint generated scrolling terrain,
// moving panels and periodic cuts. Never request a real capture device.
export function motionOptions(argv) {
  if (!argv.includes('--motion')) return null;
  const get = (key, fallback) => Number(argv.find(a=>a.startsWith('--'+key+'='))?.split('=')[1] ?? fallback);
  const height=get('height',1440), fps=get('cadence',60), seconds=get('seconds',30);
  if (![720,1080,1440,2160].includes(height) || ![24,30,60].includes(fps) ||
      !Number.isInteger(seconds) || seconds<12 || seconds>300) throw Error('Bad motion settings');
  const codec=argv.find(a=>a.startsWith('--codec='))?.split('=')[1] ?? 'h264';
  if (!['auto','h264','h265','vp8','vp9','av1'].includes(codec)) throw Error('Bad source codec');
  // Isolate whole-frame resampling from camera translation. The foreground,
  // marker, frame clock and assertions remain identical in all modes.
  const background=argv.find(a=>a.startsWith('--background='))?.split('=')[1] ?? 'zoom';
  if (!['zoom','smooth-zoom','pan','pixel-pan','fixed','cuts','single-scene'].includes(background)) throw Error('Bad motion background');
  const hint = get('test-playout-ms', -1);
  if (![-1,0,10,25,50].includes(hint)) throw Error('Unsupported test hint');
  const senderFps = get('sender-fps',60);
  if (![30,60].includes(senderFps) || senderFps < fps) throw Error('Sender must support the requested source cadence');
  const contentHint=argv.find(a=>a.startsWith('--test-content-hint='))?.split('=')[1] ?? null;
  if (contentHint!==null && !['motion','detail','text'].includes(contentHint))
    throw Error('Unsupported test content hint');
  const fixed=argv.includes('--fixed-resolution');
  if (fixed && contentHint) throw Error('Use the real priority setting without a content hint override');
  const bounded=(name,max)=>{
    const n=get(name,0);
    if(!Number.isInteger(n) || n<0 || n>max) throw Error('Invalid --'+name);
    return n;
  };
  const downlink=bounded('downlink-kbps',100000), uplink=bounded('uplink-kbps',100000);
  const legMs=bounded('leg-ms',100), upLegMs=bounded('up-leg-ms',100);
  const burstMs=bounded('burst-ms',1000), upBurstMs=bounded('up-burst-ms',1000);
  const lossBp=bounded('loss-bp',1000), upLossBp=bounded('up-loss-bp',1000);
  const blackout=burstMs || upBurstMs, limit=downlink || uplink || lossBp || upLossBp;
  if ((blackout && limit) || ((blackout || limit) && seconds>90))
    throw Error('Run a short test outage separately from caps and steady loss');
  const manualFrames=argv.includes('--request-frames');
  const customMbps=get('custom-mbps',0), switchHeight=get('switch-height',0);
  if (![0,2,5,10,15,18,20,30].includes(customMbps)) throw Error('Unsupported Custom bitrate');
  if (![0,720,1080,1440,2160].includes(switchHeight) ||
      (switchHeight && (switchHeight===height || limit || blackout || seconds>90 || argv.includes('--compare-reports'))))
    throw Error('Use two different heights for a standalone source switch');
  const savedAuto=argv.includes('--saved-auto-4k30');
  if(savedAuto && (senderFps!==30 || customMbps || !switchHeight || height!==1080 || switchHeight!==2160))
    throw Error('Use saved 4K30 for a 1080 to 2160 automatic-rate source switch at 30 fps');
  const liveTiers=argv.includes('--live-tiers');
  const cancelEdits=argv.includes('--cancel-edits');
  if (cancelEdits && !liveTiers) throw Error('Use --cancel-edits with --live-tiers');
  const holdSheet=argv.includes('--hold-sheet');
  if (holdSheet && !liveTiers) throw Error('Use --hold-sheet with --live-tiers');
  const waitBeforeSheet=argv.includes('--wait-before-sheet');
  if (waitBeforeSheet && (!liveTiers || holdSheet))
    throw Error('Use --wait-before-sheet with --live-tiers alone');
  const hostKbps=get('host-kbps',0);
  if (!Number.isInteger(hostKbps) || hostKbps<0 || hostKbps>100000 || (hostKbps && !liveTiers))
    throw Error('Use a valid host video budget with --live-tiers');
  if (liveTiers && (customMbps!==5 || switchHeight || blackout || uplink || lossBp || upLossBp || seconds>60 || height>1440 ||
      argv.includes('--compare-reports') || !argv.includes('--trace-sender')))
    throw Error('Use --live-tiers --trace-sender --custom-mbps=5 at up to 1440p for 12–60 seconds per phase');
  return {height,fps,seconds,codec,testPlayoutMs:hint,senderFps,background,contentHint,fixed,
    downlink,legMs,burstMs,lossBp,uplink,upLegMs,upBurstMs,upLossBp,
    manualFrames,customMbps,switchHeight,savedAuto,liveTiers,hostKbps,cancelEdits,holdSheet,waitBeforeSheet};
}

// Route just the generated watch through the local test FIFO. No replacement
// is allowed for a non-fixture destination, bundled or otherwise.
export function routeTestWatch(link) {
  const proto=RTCPeerConnection.prototype;
  const apply=proto.setRemoteDescription;
  proto.setRemoteDescription=function(answer,...args) {
    let count=0;
    const sdp=answer.sdp.replace(/^a=candidate:[^\r\n]+/gm,line=>{
      const fields=line.split(' ');
      if(fields[4]!==link.ip || Number(fields[5])!==link.port || fields[2].toLowerCase()!=='udp')
        throw Error('Unexpected non-fixture candidate');
      fields[5]=String(link.proxyPort);
      count++;
      return fields.join(' ');
    });
    if(!count) throw Error('Missing local UDP candidate');
    return apply.call(this,{type:answer.type,sdp},...args);
  };
}

// Read the existing sender polls in the disposable publisher. No extra
// getStats/getParameters calls, no raw reports or identifiers in the log.
export function traceSender() {
  const read=RTCPeerConnection.prototype.getStats;
  const params=RTCRtpSender.prototype.getParameters;
  const apply=RTCRtpSender.prototype.setParameters;
  const samples=window.senderTrace=[];
  const last=new WeakMap();
  const firstProfile=new WeakMap();
  const prefer=globalThis.RTCRtpTransceiver?.prototype.setCodecPreferences;
  if (prefer) RTCRtpTransceiver.prototype.setCodecPreferences=function(codecs) {
    const result=prefer.call(this,codecs);
    if (/^video\/h264$/i.test(codecs[0]?.mimeType)) {
      firstProfile.set(this.sender, /profile-level-id=([0-9a-f]{6})/i.exec(codecs[0].sdpFmtpLine)?.[1]);
    }
    return result;
  };
  function remember(sender,p) {
    if (sender.track?.kind==='video') {
      const e=p.encodings?.[0];
      last.set(sender,{policy:p.degradationPreference,scale:e?.scaleResolutionDownBy??1,
        maxFps:e?.maxFramerate,maxBitrate:e?.maxBitrate});
    }
  }
  RTCRtpSender.prototype.setParameters=async function(p,...args) {
    const result=await apply.call(this,p,...args);
    remember(this,p);
    return result;
  };
  RTCRtpSender.prototype.getParameters=function(...args) {
    const p=params.apply(this,args);
    remember(this,p);
    return p;
  };
  RTCPeerConnection.prototype.getStats=async function(...args) {
    const report=await read.apply(this,args);
    const sender=this.getSenders().find(s=>s.track?.kind==='video');
    if (sender && samples.length<600) for(const s of report.values()) {
      if(s.type!=='outbound-rtp'||s.kind!=='video'||!s.framesEncoded) continue;
      const src=report.get(s.mediaSourceId);
      const transport=report.get(s.transportId);
      const pair=report.get(transport?.selectedCandidatePairId);
      const feedback=report.get(s.remoteId);
      // Only record known implementation families in the local test trace.
      // Some platforms append device-specific information to the name.
      const impl=/openh264/i.test(s.encoderImplementation) ? 'openh264' :
        /accelerator|mediafoundation|externalencoder/i.test(s.encoderImplementation) ? 'platform' :
        /libvpx/i.test(s.encoderImplementation) ? 'libvpx' : 'unknown';
      const codec=report.get(s.codecId);
      const profile=/^video\/h264$/i.test(codec?.mimeType)
        ? /(?:^|;\s*)profile-level-id=([0-9a-f]{6})(?:;|$)/i.exec(codec.sdpFmtpLine)?.[1] : undefined;
      samples.push({at:Math.round(s.timestamp),statsMs:s.timestamp,hint:sender.track.contentHint,...last.get(sender),
        remoteAgeMs:s.timestamp-feedback?.timestamp,remoteLost:feedback?.packetsLost,remoteLoss:feedback?.fractionLost,
        available:pair?.availableOutgoingBitrate,hardware:s.powerEfficientEncoder,impl,profile,
        pairUnusable:!!pair && (s.timestamp-pair.timestamp>=4000 ||
          (pair.state!=null && !['succeeded','in-progress'].includes(pair.state)) ||
          (!!pair.transportId && pair.transportId!==s.transportId)),
        preferredProfile:firstProfile.get(sender),
        pairAgeMs:s.timestamp-pair?.timestamp,pairRechecking:pair?.state==='in-progress',
        pairSucceeded:pair?.state==='succeeded',pairTransportMatches:pair?.transportId===s.transportId,
        captured:src?.frames,source:src?.height,frames:s.framesEncoded,width:s.frameWidth,height:s.frameHeight,
        bytes:s.bytesSent,keys:s.keyFramesEncoded,plis:s.pliCount,nacks:s.nackCount,
        packets:s.packetsSent,rtx:s.retransmittedPacketsSent,
        transportBytes:transport?.bytesSent,transportPackets:transport?.packetsSent,
        lastCutAt:window.noiseLastCutAt,sceneStart:window.noiseSceneStart,
        pairRttMs:pair?.currentRoundTripTime*1000,
        packetDelayTotalMs:Math.round(s.totalPacketSendDelay*1000),packetDelaySeconds:s.totalPacketSendDelay,
        encodeSeconds:s.totalEncodeTime,
        encodeMs:Math.round(s.totalEncodeTime*1000),reason:s.qualityLimitationReason,
        qpSum:s.qpSum,target:s.targetBitrate});
    }
    return report;
  };
}

// Observe the app's normal receiver samples in the synthetic page only.
// Keep the growing video counters, never expose an SDP, address or SSRC.
export function traceViewer(omitPlayout=false) {
  if(omitPlayout) {
    // Control for older receivers. Keep the final local and remote SDP
    // checks independent of this offer edit.
    const offer=RTCPeerConnection.prototype.createOffer;
    RTCPeerConnection.prototype.createOffer=async function(...args) {
      const {type,sdp}=await offer.apply(this,args);
      return {type,sdp:sdp.replace(/^a=extmap:[^\r\n]*rtp-hdrext\/playout-delay[^\r\n]*\r?\n/gm,'')};
    };
  }
  const read=RTCPeerConnection.prototype.getStats;
  const samples=window.viewerTrace=[];
  RTCPeerConnection.prototype.getStats=async function(...args) {
    const report=await read.apply(this,args);
    for (const s of report.values()) {
      if(samples.length>=600) break;
      if(s.type!=='inbound-rtp'||s.kind!=='video'||!s.framesReceived) continue;
      const quality=document.querySelector('.media-tile video')?.getVideoPlaybackQuality?.();
      if (!samples.length) {
        const supports = desc => !!desc?.sdp?.includes('rtp-hdrext/playout-delay');
        window.playoutExtension = {offered:supports(this.currentLocalDescription),
          accepted:supports(this.currentRemoteDescription)};
      }
      samples.push({at:Math.round(s.timestamp),statsMs:s.timestamp,height:s.frameHeight,hardware:s.powerEfficientDecoder,
        bufferSeconds:s.jitterBufferDelay,decodeSeconds:s.totalDecodeTime,
        packets:s.packetsReceived,lost:s.packetsLost,bytes:s.bytesReceived,
        received:s.framesReceived,decoded:s.framesDecoded,dropped:s.framesDropped,
        keyframes:s.keyFramesDecoded,freezes:s.freezeCount,nacks:s.nackCount,plis:s.pliCount,
        rtx:s.retransmittedPacketsReceived,emitted:s.jitterBufferEmittedCount,
        bufferTotalMs:Math.round(s.jitterBufferDelay*1000),decodeTotalMs:Math.round(s.totalDecodeTime*1000),
        targetTotalMs:Math.round(s.jitterBufferTargetDelay*1000),
        minimumTotalMs:Math.round(s.jitterBufferMinimumDelay*1000),
        playback:quality?.totalVideoFrames,playerDrops:quality?.droppedVideoFrames});
    }
    return report;
  };
}

// Serialized into the isolated sender. Keep all dependencies local.
export function syntheticCapture(config) {
  const tracks=[];
  let artwork;
  if(config?.switchHeight || config?.liveTiers) window.fixtureSources=()=>tracks.map(t=>t.readyState);
  function prepareArtwork() {
    const texture=document.createElement('canvas');
    texture.width=1600;texture.height=960;
    const t=texture.getContext('2d',{alpha:false});
    if (config) {
      let seed=113;
      const rand=()=>((seed=Math.imul(seed,1664525)+1013904223>>>0) / 4294967296);
      const img=t.createImageData(1600,960);
      for(let y=0;y<960;y++) for(let x=0;x<1600;x++) {
        const grain=rand();
        const i=4*(y*1600+x), v=(config.background==='smooth-zoom'?0.5:grain)*50+42+24*Math.sin(x/47+y/28)+20*Math.sin(y/11);
        img.data[i]=v*0.68; img.data[i+1]=v; img.data[i+2]=v*1.3; img.data[i+3]=255;
      }
      t.putImageData(img,0,0);
      for(let i=0;i<700;i++) {
        t.fillStyle='hsl('+Math.floor(rand()*100+145)+' 40% '+(20+rand()*55)+'%)';
        t.fillRect(rand()*1600,rand()*960,rand()*60+8,rand()*20+4);
      }
    }
    // Three prebuilt environments. Alternate between them at hard cuts,
    // with an independent foreground and a fast camera turn within each shot.
    // Keep asset generation out of the measured frame loop.
    const shots=[];
    if (config?.background==='cuts' || config?.background==='single-scene') {
      for (let scene=0;scene<3;scene++) {
        const shot=document.createElement('canvas');
        shot.width=1600; shot.height=960;
        const c=shot.getContext('2d',{alpha:false});
        let seed=scene+79;
        const random=()=>((seed=Math.imul(seed,1664525)+1013904223>>>0)/4294967296);
        const hue=[207,22,279][scene];
        const sky=c.createLinearGradient(0,0,0,960);
        sky.addColorStop(0,'hsl('+hue+' 55% 32%)');
        sky.addColorStop(0.55,'hsl('+(hue+30)+' 60% 83%)');
        sky.addColorStop(1,'#141920');
        c.fillStyle=sky; c.fillRect(0,0,1600,960);
        for(let layer=0;layer<3;layer++) {
          for(let left=0;left<1600;) {
            const w=30+Math.floor(random()*96),top=90+layer*115+random()*260;
            c.fillStyle='hsl('+(hue+random()*40)+' 28% '+(50-layer*15+random()*12)+'%)';
            c.fillRect(left,top,w,960-top);
            c.fillStyle='hsl('+(40+random()*30)+' 65% 82% / 65%)';
            for(let y=top+8;y<710;y+=14) for(let x=left+5;x<left+w-6;x+=12)
              if(random()<0.4) c.fillRect(x,y,6,6);
            left+=w;
          }
        }
        c.globalAlpha=0.34;
        c.drawImage(texture,0,0);
        shots.push(shot);
      }
    }
    return {texture,shots};
  }
  navigator.mediaDevices.getDisplayMedia = async () => {
    const canvas=document.createElement('canvas');
    const height=canvas.height=(tracks.length && config?.switchHeight) || config?.height || 720, width=canvas.width=height*16/9;
    const ctx=canvas.getContext('2d',{alpha:false});
    const fps=config?.fps ?? 60;
    // Building the same 1.5M-pixel texture synchronously on the second
    // picker click would stop the first source painting during the switch.
    const {texture,shots}=artwork??=prepareArtwork();
    const start=performance.now();
    window.noiseSceneStart=Math.round(performance.timeOrigin+start);
    let index=-1, paints=0;
    let shotIndex=0, cuts=0;
    window.noiseLastCutAt=undefined;
    window.noisePaintCount=()=>paints;
    window.noiseCutCount=()=>cuts;
    let lastPaint, maxPaintGapMs=0;
    window.noisePaintGap=()=>{
      const gap=maxPaintGapMs;
      maxPaintGapMs=0;
      return gap;
    };
    // A/B only. The canvas timer and the animation clock can be out of
    // phase, so compare them with one explicit request per complete paint.
    const stream=canvas.captureStream(config?.manualFrames ? 0 : 60);
    if(config?.switchHeight || config?.liveTiers) {
      const [track]=stream.getVideoTracks();
      const displaySurface=tracks.length?'monitor':'window';
      const settings=track.getSettings.bind(track);
      track.getSettings=()=>({...settings(),displaySurface});
      tracks.push(track);
    }
    const manual=config?.manualFrames ? stream.getVideoTracks()[0] : null;
    if(config?.manualFrames && !manual?.requestFrame) throw Error('Explicit canvas frames unavailable');
    if (config?.contentHint) {
      // Only the generated track. Use the actual browser setter and verify
      // its getter without changing the product's degradation preference.
      const [track]=stream.getVideoTracks();
      const d=Object.getOwnPropertyDescriptor(MediaStreamTrack.prototype,'contentHint');
      if (!d?.get || !d?.set) throw Error('Missing native content hint accessors');
      Object.defineProperty(track,'contentHint',{
        get:()=>d.get.call(track),
        set:value=>{
          d.set.call(track,config.contentHint);
          window.hintCheck={requested:value, applied:d.get.call(track)};
        },
      });
    }
    const paint=now=>{
      if(!stream.active) return;
      requestAnimationFrame(paint);
      const frame=Math.floor((now-start)*fps/1000+0.1);
      if(frame<=index) return;
      index=frame; paints++;
      const at=performance.now();
      if (lastPaint!=null) maxPaintGapMs=Math.max(maxPaintGapMs,at-lastPaint);
      lastPaint=at;
      if(!config) {
        ctx.fillStyle='#15394b';ctx.fillRect(0,0,width,height);
        ctx.fillStyle='#fc9';ctx.fillRect((frame*7)%1200,154,80,224);
        return;
      }
      const sec=frame/fps;
      const camera=config.background==='fixed' ? 0 : sec;
      let x=150+143*Math.sin(1.43*camera), y=99+92*Math.cos(1.94*camera);
      const zoom=(config.background==='zoom'||config.background==='smooth-zoom') ? 1+0.045*Math.sin(camera*2) : 1;
      if (config.background==='pixel-pan') {
        // Same pan, rounded to whole destination pixels so matching areas
        // don't change their interpolation weights from frame to frame.
        x=Math.round(x*width/1240)*1240/width;
        y=Math.round(y*height/697.5)*697.5/height;
      }
      if(shots.length) {
        const shot=Math.floor(sec/3), local=sec-shot*3;
        // The control keeps the exact camera path, texture and foreground
        // schedule, changing only whether the environment is replaced.
        const scene=config.background==='single-scene' ? 0 : shot;
        if(scene!==shotIndex) {
          cuts++; shotIndex=scene;
          window.noiseLastCutAt=Math.round(performance.timeOrigin+at);
        }
        const turn=Math.tanh((local-1.5)*7)*(shot%2?-1:1);
        const z=1+0.12*Math.sin(local*Math.PI/3);
        ctx.drawImage(shots[scene%shots.length],180+170*turn,100+80*Math.sin(sec*3),
          1240/z,697.5/z,0,0,width,height);
      } else {
        ctx.drawImage(texture,x,y,1240/zoom,697.5/zoom,0,0,width,height);
      }
      for(let j=0;j<12;j++) {
        const dx=(0.44+0.43*Math.sin(1.3*sec+j*1.9))*width;
        const dy=(0.44+0.39*Math.cos(sec+j*4.3))*height;
        ctx.drawImage(texture,((j+Math.floor(sec/3))%9)*154,80*j,152,86,dx,dy,width/9,height/9);
      }
      if(shots.length) {
        ctx.fillStyle='#111928';
        ctx.fillRect(0,height*0.94,width,height*0.06);
        ctx.fillStyle='#fcba6d';
        ctx.fillRect(0,height*0.94,width*(sec%3)/3,3);
        ctx.font=Math.round(height/35)+'px monospace';
        ctx.fillText('CAM '+(shotIndex%3+1)+'   '+frame,24,height*0.98);
      }
      // Stamp after drawing the scene. The sample includes encoding, both
      // transports, decoding, callback scheduling and marker readback.
      const ms=Math.floor(performance.timeOrigin+performance.now()) & 0x3ffff;
      const word=ms | (((ms^(ms>>>6)^(ms>>>12)) & 63)<<18) | (1<<24);
      const step=width/32;
      for(let i=0;i<26;i++){
        ctx.fillStyle=word&(1<<i)?'#fff':'#000';
        ctx.fillRect(i*step,0,step,step);
      }
      manual?.requestFrame();
    };
    paint(start);
    return stream;
  };
}

export function markerReader() {
  const video=document.querySelector('.media-tile video');
  const canvas=document.createElement('canvas');
  canvas.width=260;canvas.height=10;
  const ctx=canvas.getContext('2d',{willReadFrequently:true});
  const started=performance.now(), ages=[], callbackAges=[], readbacks=[], bins=[], dimensions=[], markerBins=[];
  const initial=video.getVideoPlaybackQuality?.();
  const markerInterval=180, callbackBins=[];
  let previous,first,presented=0,maxGap=0,maxGapStartMs=0,count=0,invalid=0,next=started,id,missedMarkers=0;
  // Keep the existing minimum spacing between pixel reads. A due read
  // with no callback for an entire interval counts as a missed deadline.
  const missedThrough=now=>Math.max(0,Math.floor((now-next)/markerInterval));
  let previousReadMs=0,readAtMaxGapMs=0,submittedDuringGap=null;
  let priorInfo, gapTiming;
  function recordGap(now,info) {
    const from=previous??started;
    if(now-from>maxGap) {
      maxGap=now-from;
      maxGapStartMs=Math.round(from-started);
      readAtMaxGapMs=previousReadMs;
      submittedDuringGap=info && previous!=null ? info.presentedFrames-first+1-presented : null;
      gapTiming=null;
      if (info && priorInfo) {
        const delta=key=>Number.isFinite(info[key]-priorInfo[key]) ? Math.round(info[key]-priorInfo[key]) : null;
        gapTiming={received:delta('receiveTime'),capture:delta('captureTime'),submitted:delta('presentationTime'),
          media:Math.round((info.mediaTime-priorInfo.mediaTime)*1000),
          decode:Math.round(info.processingDuration*1000),age:Math.round(now-info.receiveTime)};
      }
    }
  }
  const onFrame=(_,info)=>{
    id=video.requestVideoFrameCallback(onFrame);
    const now=performance.now();
    first??=info.presentedFrames;
    recordGap(now,info);
    priorInfo=info;
    previousReadMs=0;
    const bin=Math.floor((now-started)/2000);
    callbackBins[bin]=(callbackBins[bin]||0)+1;
    const total=info.presentedFrames-first+1;
    bins[bin]=(bins[bin]||0)+(total-presented);
    presented=total;
    if (dimensions.at(-1)?.height !== video.videoHeight || dimensions.at(-1)?.width !== video.videoWidth)
      dimensions.push({atMs:Math.round(now-started),width:video.videoWidth,height:video.videoHeight});
    previous=now; count++;
    if(now<next) return;
    missedMarkers+=missedThrough(now);
    next=now+markerInterval;
    const step=video.videoWidth/32;
    if(!step) {invalid++;return;}
    ctx.drawImage(video,0,0,step*26,step,0,0,260,10);
    const pixels=ctx.getImageData(0,5,260,1).data;
    previousReadMs=performance.now()-now;
    let word=0;
    for(let i=0;i<26;i++) if(pixels[(i*10+5)*4]>127) word|=1<<i;
    const ms=word&0x3ffff;
    if(word>>>24!==1 || ((word>>>18)&63)!==((ms^(ms>>>6)^(ms>>>12))&63)) {invalid++;return;}
    const end=performance.now();
    ages.push((Math.floor(performance.timeOrigin+end)-ms)&0x3ffff);
    callbackAges.push((Math.floor(performance.timeOrigin+now)-ms)&0x3ffff);
    (markerBins[bin]??=[]).push(callbackAges.at(-1));
    readbacks.push(end-now);
  };
  id=video.requestVideoFrameCallback(onFrame);
  window.endMotion=()=>{
    video.cancelVideoFrameCallback(id);
    const now=performance.now();
    const seconds=(now-started)/1000;
    recordGap(now);
    missedMarkers+=missedThrough(now);
    const onTimeMarkers=ages.filter(age=>age<=75).length;
    ages.sort((a,b)=>a-b);
    const p95=list=>list.sort((a,b)=>a-b)[Math.ceil(list.length*0.95)-1];
    // Use all complete two-second intervals, including missed intervals.
    const intervalFps=Array.from({length:Math.floor(seconds/2)},(_,i)=>(bins[i]||0)/2);
    const intervalCallbackFps=intervalFps.map((_,i)=>(callbackBins[i]||0)/2);
    const final=video.getVideoPlaybackQuality?.();
    const playback=initial && final && final.totalVideoFrames>=initial.totalVideoFrames &&
      final.droppedVideoFrames>=initial.droppedVideoFrames ?
      {total:final.totalVideoFrames-initial.totalVideoFrames,dropped:final.droppedVideoFrames-initial.droppedVideoFrames}:null;
    return {seconds,presentedFps:presented/seconds,callbackFps:count/seconds,playback,
      startedMs:Math.round(performance.timeOrigin+started),
      intervalCallbackP95Ms:intervalFps.map((_,i)=>markerBins[i]?.length ? p95(markerBins[i]) : null),
      minTwoSecondFps:Math.min(...intervalFps),intervalFps,dimensions,
      minTwoSecondCallbackFps:Math.min(...intervalCallbackFps),intervalCallbackFps,
      missedMarkers,onTimeMarkers,
      maxGapMs:maxGap,maxGapStartMs,readAtMaxGapMs,submittedDuringGap,gapTiming,markerCount:ages.length,invalid,
      callbackP95Ms:p95(callbackAges),readbackP95Ms:p95(readbacks),
      p50Ms:ages[Math.floor(ages.length/2)],p95Ms:ages[Math.ceil(ages.length*0.95)-1]};
  };
}

export function motionLatencyPass(result,seconds) {
  return result.markerCount>=seconds*3 && result.invalid===0 && result.p95Ms<=75 &&
    result.onTimeMarkers*100>=95*(result.markerCount+result.missedMarkers);
}

export async function testMotion(config,pub,view,samples) {
  const start=Date.now();
  const beforeCuts=await pub.evaluate('noiseCutCount()');
  const paints=await pub.evaluate('noisePaintCount()');
  await pub.evaluate('noisePaintGap()');
  await view.evaluate('('+markerReader.toString()+')()');
  await new Promise(resolve=>setTimeout(resolve,config.seconds*1000));
  const result=await view.evaluate('endMotion()');
  const paintedFps=(await pub.evaluate('noisePaintCount()')-paints)/result.seconds;
  const maxPaintGapMs=await pub.evaluate('noisePaintGap()');
  const cuts=await pub.evaluate('noiseCutCount()')-beforeCuts;
  const reports=(await samples()).filter(s=>s.at_ms>=start);
  console.log('Motion samples',JSON.stringify(reports));
  console.log('Motion result',JSON.stringify({config,paintedFps,maxPaintGapMs,cuts,...result}));
  if(config.background==='cuts' && cuts<Math.floor(config.seconds/3)-1) throw Error('Missing synthetic scene cuts');
  // A diagnostic with explicit outcomes. A slow generator must never count
  // as evidence of a healthy encoder under the requested load.
  return {generator:paintedFps>=config.fps*0.95, fps:result.presentedFps>=config.fps*0.95,
    floor:result.presentedFps>=Math.min(30,config.fps)*0.95,
    steadyFloor:result.minTwoSecondFps>=(config.fps>30?30:config.fps*0.95),
    latency:motionLatencyPass(result,config.seconds), continuity:result.maxGapMs<=250};
}

// Compare the cost of sending diagnostics within one continuous call.
// Keep the generator and all motion checks identical in every interval.
export async function compareReports(config, pub, view, samples, click) {
  const settle = () => new Promise(resolve=>setTimeout(resolve,3000));
  const initial = await samples();
  const generation = initial[0].generation;
  for (const [index,enabled] of [true,false,false,true].entries()) {
    if (index===1 || index===3) {
      for (const b of [pub,view]) {
        await click(b,'#open-settings');
        await click(b,'button[data-page=media]');
        if (await b.evaluate("document.querySelector('#prefs-more').hidden")) await click(b,'#more-voice');
        await click(b,'#stream-reports');
        if (await b.evaluate("document.querySelector('#stream-reports').checked") !== enabled)
          throw Error('Diagnostics setting did not change');
        await click(b,'#settings-close');
      }
    }
    await settle();
    const before=(await samples()).length;
    console.log('Diagnostics interval',index+1,enabled?'on':'off');
    const checks=await testMotion(config,pub,view,samples);
    const interval=(await samples()).slice(before);
    const paths=new Set(interval.map(s=>s.path));
    if (interval.some(s=>s.generation!==generation) ||
        (enabled ? !paths.has('viewer') || !paths.has('browser') : interval.length!==0))
      throw Error('Unexpected reporting state or new publication');
    console.log('Motion checks',JSON.stringify(checks),'reports',interval.length);
    if (!Object.values(checks).every(Boolean)) process.exitCode=1;
  }
}

// A/B experiment only. Write the requested video receiver hints through
// their real browser setters. The client continues reporting its own intent
// under playout_ms. No getStats results, clocks or video callbacks are faked.
export function testPlayout(ms) {
  const proto = RTCRtpReceiver.prototype;
  window.hintProof = {};
  for(const name of ['jitterBufferTarget','playoutDelayHint']) {
    const d = Object.getOwnPropertyDescriptor(proto,name);
    if (!d?.set || !d.configurable) continue;
    Object.defineProperty(proto,name,{...d,set(value) {
      if(this.track?.kind !== 'video') return d.set.call(this,value);
      d.set.call(this, name==='jitterBufferTarget' ? ms : ms/1000);
      window.hintProof[name] = d.get.call(this);
    }});
  }
}
