// Installed only on the synthetic publisher by stream-quality.mjs. The
// Windows events are simulated. The H.264 media join, session checks,
// publication identity, owner reports and WebRTC receiver use the real host.
export function syntheticBridge() {
  let live;
  const title = 'DO-NOT-REPORT synthetic window';
  const source = {id:'1',kind:'window',title,width:1920,height:1080};
  window.__noiseDesktop = {
    getState:async()=>({nativeShareAvailable:true,
      streaming:{version:1,codecs:['h264'],hdr:false,encoder:'NVENC'}}),
    openSharePicker:async()=>'picker', closeSharePicker:async()=>{},
    listShareSources:async()=>({sources:[source]}),
    selectShareSource:async()=>'DO-NOT-REPORT synthetic handle',
    updateNativeShare:async()=>{}, cancelShareUpdate:async()=>{},
    async startNativeShare(opts) {
      if (live || opts.codec !== 'h264') throw Error('Unexpected simulated share');
      const {Peer} = await import('/client/room-media.mjs');
      const {channel,session,pin,startId,track} = opts;
      const shareId = crypto.randomUUID();
      const store = {
        async host(area, command) {
          if (area !== 'rtc') throw Error('Unexpected media request');
          const response = await fetch('/api/v1/request', {
            method:'POST', redirect:'error', credentials:'omit',
            headers:{'Content-Type':'application/json','X-Noise-Server-Pin':pin},
            body:JSON.stringify({session, request:{area,command}}),
          });
          const answer = await response.json();
          if (!answer.ok) throw Error(answer.error);
          return answer.result;
        },
      };
      const canvas = document.createElement('canvas');
      canvas.width=640; canvas.height=360;
      const ctx = canvas.getContext('2d');
      const stream = canvas.captureStream(15);
      let n=0;
      const paint = setInterval(()=>{
        ctx.fillStyle='#182a2e'; ctx.fillRect(0,0,640,360);
        ctx.fillStyle='#fab860'; ctx.fillRect((n++ * 7)%600,80,40,90);
      },66);
      const peer = new Peer(store,channel,()=>this.stopNativeShare({startId}));
      const emit = (state,extra={}) => window.dispatchEvent(new CustomEvent('noise-desktop-share',{detail:{
        state, shareId, startId, title, ...extra, audioMode:'off',metrics:{
          codec:'h264', width:1920, height:1080, fps:59.9, mbps:10.22, hw:true,
          captureFps:31.2, encodeMs:1.234,
          requested_kbps:opts.kbps, host_grant_kbps:opts.kbps, effective_kbps:11000,
          viewer_ceiling_kbps:11000, uplink_ceiling_kbps:22000,
          device:'DO-NOT-REPORT synthetic device',
        },
      }}));
      live = {startId, peer, stream, paint, emit};
      try {
        await peer.start([{track:stream.getVideoTracks()[0],sendEncodings:[{maxBitrate:opts.kbps*1000}],
          map:{kind:'video',direction:'publish',track,codec:'h264'}}]);
        emit('ready'); // IPC events may precede the start reply.
        live.metrics = setInterval(()=>emit('metrics'),1000);
        return {shareId};
      } catch (e) { await this.stopNativeShare({startId}); throw e; }
    },
    async simulateHelperFailure() {
      if (!live) throw Error('Expected an active bridge');
      const {startId,emit} = live;
      await this.stopNativeShare({startId});
      emit('error',{message:'Synthetic helper exited.',retryWithBrowser:true});
    },
    async stopNativeShare({startId}) {
      if (!live || live.startId !== startId) return;
      const old = live;
      live = null;
      clearInterval(old.paint); clearInterval(old.metrics);
      old.stream.getTracks().forEach(t=>t.stop());
      old.peer.close();
    },
  };
}
