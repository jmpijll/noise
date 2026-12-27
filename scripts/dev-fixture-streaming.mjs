// WP8 adds only the future IPC and streaming requests. All voice, identity,
// room permissions and subscriptions still go through the WP7 harness.
import fs from 'node:fs';

const ok = result => ({ok:true,result});
const err = error => ({ok:false,error});
const codecs = ['av1','h264','vp9','vp8','h265'];
const states = ['hardware','software','unsupported','unknown'];
// A copy is one receiver binding. Multiple bindings in a session share its
// budget. Every subscriber to a publication receives the same encoded rate.
export function allocate(snapshot, budget) {
  function at(share) {
    const sessions = new Map(), grants = new Map(), copies = new Map();
    for (const {key, requested, subscribers} of snapshot) {
      grants.set(key,subscribers.length ? requested : 0); copies.set(key,subscribers.length);
      for (const session of subscribers) {
        if (!sessions.has(session)) sessions.set(session,[]);
        sessions.get(session).push({key,requested});
      }
    }
    for (const entries of sessions.values()) {
      entries.sort((a,b)=>a.requested-b.requested || a.key.localeCompare(b.key));
      let left = share;
      entries.forEach(({key,requested},i)=>{
        const grant = Math.min(requested,Math.floor(left/(entries.length-i)));
        grants.set(key,Math.min(grants.get(key),grant)); left -= grant;
      });
    }
    const total = [...grants].reduce((n,[k,v])=>n+v*copies.get(k),0);
    return {grants,total};
  }
  let lo=0, hi=budget;
  while (lo<hi) { const mid=Math.ceil((lo+hi)/2); if(at(mid).total<=budget) lo=mid; else hi=mid-1; }
  return at(lo);
}

function renditionTrack(tracks) {
  const occupied = new Set(tracks.map(track => track.track));
  for (let id = 255; id >= 0; id--) if (!occupied.has(id)) return id;
  return null;
}

export function streamingFixture(h,voice) {
  const reports = new Map(), publications = new Map();
  const stopped = new Set(), cancelled = new Set(), owners = new Map(), metadata = new Map();
  const pubKey = (channel,t)=>[channel,t.member_id,t.track,t.generation].join('/');
  const subscribers = key=>[...(voice.state.viewers.get(key)?.values() || [])].flatMap(peers=>Array.from(peers,p=>p.session));
  // Hide a prepared native transport until its host transaction commits. The
  // generation also hides a closed transport during the RTC disconnect grace.
  const transports = new Map(), preparing = new Set();
  const lane=(channel,t)=>[channel,t.member_id,t.track].join('/');
  const budget = 81000;
  function snapshot() {
    const roots = [...voice.state.pubs.entries()].filter(([key])=>!transports.has(key)).map(([key,p])=>{
      return {key,publisher:p.member,channel:p.channel,track:p.track,subscribers:subscribers(key),
        requested:metadata.get(key)?.requested_kbps ?? owners.get(key)?.requested ?? 30000};
    });
    for (const p of publications.values()) roots.push({key:pubKey(p.channel,p.track),channel:p.channel,track:p.track.track,
      publisher:p.track.member_id,subscribers:subscribers(pubKey(p.channel,p.track)),requested:p.track.allocation.requested_kbps});
    return roots;
  }
  let generation = 5000;
  async function handle(body, request) {
    const {area,command} = body.request || {};
    const channel = command?.channel;
    if (area === 'rtc' && h.voiceScene === 'decode' && command.tracks?.some(t=>t.kind==='video' && t.direction==='watch')) {
      // The fixture uses Mara's real AV1 video as the low rendition.
      // Resolve the synthetic track to the current source, generation checked,
      // and use the normal host SDP negotiation and media path.
      const current = await request('presence',{channel});
      if (!current.ok) return current;
      const rendition = renditionTrack(current.result.tracks);
      if (rendition === null || !command.tracks.some(t=>t.track===rendition && t.direction==='watch')) return voice(body,request);
      const root = current.result.tracks.find(t=>t.member_id===h.members.mara.member_id && t.kind==='video' && t.rendition_of==null);
      if (!root || root.codec!=='av1') return err('unsupported_codec');
      const maps = command.tracks.map(t=>t.direction==='watch' && t.track===rendition && t.generation===root.generation ? {...t,track:root.track} : t);
      return voice({...body,request:{area,command:{...command,tracks:maps}}},request);
    }
    if (area === 'rtc') {
      // Only committed bindings are subscribable, including the reserved audio
      // lane that exists in the transport while its public binding is Off.
      if (command.tracks?.some(t=>t.direction==='watch' && [...transports.entries()].some(([key,id])=>{
        const [ch,,track,gen]=key.split('/').map(Number);
        if(ch!==channel || track!==t.track || gen!==t.generation) return false;
        const p=[...publications.values()].find(p=>p.id===id);
        return !(p && [p.track,p.audio].some(b=>b?.track===track && b.generation===gen));
      }))) return err('stale_publication');
      const reserved=[...publications.values()].filter(p=>p.channel===channel);
      if (command.tracks?.some(t=>t.direction==='publish' && reserved.some(p=>p.track.track===t.track || p.audioTrack===t.track))) {
        const access=await request('presence',{channel});
        return access.ok ? err('track_busy') : access;
      }
      const reply = await voice(body,request);
      if (reply?.ok) {
        const me=(await voice.whoami(body.session,request)).result?.member_id;
        const offered = command.tracks.filter(t=>t.direction==='publish' && t.kind==='video');
        if (offered.length) {
          const current = await request('presence',{channel});
          for (const t of current.result?.tracks || []) if (t.member_id===me && offered.some(o=>o.track===t.track)) {
            owners.set(pubKey(channel,t),{session:body.session,requested:command.video_target_kbps});
          }
        }
      }
      return reply;
    }
    if (!['streaming','fixture_stream','presence'].includes(area)) return voice(body,request);
    const presence = await voice({...body,request:{area:'presence',command:{channel}}},request);
    if (!presence?.ok) return presence;
    const me=(await voice.whoami(body.session,request)).result?.member_id;
    const key = channel + '/' + me;
    const occupancy = id => presence.result.voice_preview?.members.find(m=>m.member_id===id)?.occupancy;
    if (area === 'presence') {
      const physical=presence.result.tracks;
      const grants=allocate(snapshot(),budget).grants;
      const allocationFor=(key,requested)=>{
        const effective=grants.get(key) ?? 0;
        return {requested_kbps:requested,effective_kbps:effective,...(effective<requested && {limiting_reason:effective?'server_upload':'no_viewers'})};
      };
      const tracks = physical.filter(t=>!transports.has(pubKey(channel,t)) && !preparing.has(lane(channel,t))).map(t=>{
        const key=pubKey(channel,t);
        if(t.kind==='video' && t.rendition_of==null) t={...t,viewers:new Set(subscribers(key)).size};
        const m = metadata.get(key);
        if (owners.has(key) && owners.get(key).session!==body.session) delete t.allocation;
        return m ? {...t,title:m.title,...(owners.get(key)?.session===body.session && {allocation:allocationFor(key,m.requested_kbps)})} : {...t};
      });
      for (const p of publications.values()) if (p.channel === channel) {
        const {allocation,...track} = p.track;
        const copies=subscribers(pubKey(channel,track));
        track.viewers=new Set(copies).size;
        const grant=p.limited ? allocation : allocationFor(pubKey(channel,track),allocation.requested_kbps);
        tracks.push(p.session===body.session ? {...track,allocation:grant} : track);
        if (p.audio) tracks.push(p.audio);
      }
      if (['decode','decode-none','decode-unsupported'].includes(h.voiceScene)) {
        const source = tracks.find(t=>t.kind==='video' && t.rendition_of==null);
        if (source) {
          const rendition = renditionTrack(tracks);
          if (h.voiceScene==='decode' && rendition!==null) tracks.push({...source,rendition_of:source.track,track:rendition,codec:'av1',format:{width:1920,height:1080,fps:60}});
          source.codec='av1'; source.format={width:3840,height:2160,fps:60};
        }
      }
      return ok({...presence.result,streaming_version:1,tracks});
    }
    if (me == null || !Number.isSafeInteger(channel)) return err('forbidden');
    if (area === 'fixture_stream') {
      // Dev IPC simulator only. The actual desktop helper owns its relay
      // publication. The simulator advertises it to this disposable host.
      const id = body.session+'/'+command.startId;
      if (!command.startId) return err('invalid_request');
      const previous = publications.get(key);
      if (command.op==='bind') {
        const offer=command.offer, maps=offer?.tracks;
        if (stopped.has(id) || previous || offer?.channel!==channel || !Array.isArray(maps) || maps.length!==2 ||
            maps.some(t=>t.direction!=='publish') || maps[0].kind!=='video' || maps[1].kind!=='audio' ||
            maps[0].track===maps[1].track || maps[1].audio_source?.video_track!==maps[0].track) return err('forbidden');
        const lanes=maps.map(t=>lane(channel,{...t,member_id:me}));
        if (lanes.some(k=>preparing.has(k))) return err('track_busy');
        lanes.forEach(k=>preparing.add(k));
        try {
          const result=await voice({...body,request:{area:'rtc',command:offer}},request);
          if (!result?.ok) return result;
          const current=await request('presence',{channel});
          for (const t of current.result.tracks.filter(t=>t.member_id===me && maps.some(o=>o.track===t.track)))
            transports.set(pubKey(channel,t),id);
          return stopped.has(id) ? err('cancelled') : result;
        } finally { lanes.forEach(k=>preparing.delete(k)); }
      }
      if (command.op==='stop') {
        stopped.add(id);
        if (previous?.id===id) publications.delete(key);
      } else if (command.op==='cancel') {
        cancelled.add(id+'/'+command.requestId);
      } else if (command.op==='sync') {
        if (stopped.has(id) || cancelled.has(id+'/'+command.requestId)) return err('cancelled');
        if (previous && previous.id!==id) return err('track_busy');
        if (previous && (previous.track.codec!==command.codec || previous.color!==command.color ||
            previous.track.track!==command.track || previous.audioTrack!==command.audioTrack)) return err('new_publication_required');
        if (!previous && command.requestId) return err('stale_publication');
        const occupied = [...presence.result.tracks.filter(t=>transports.get(pubKey(channel,t))!==id),...[...publications.values()].filter(p=>p.channel===channel && p.id!==id)
          .flatMap(p=>[{track:p.track.track},{track:p.audioTrack}])];
        if (![command.track,command.audioTrack].every(n=>Number.isInteger(n) && n>=0 && n<=255) ||
            command.track===command.audioTrack || occupied.some(t=>t.track===command.track || t.track===command.audioTrack)) return err('track_busy');
        const bound=n=>presence.result.tracks.find(t=>t.track===n && transports.get(pubKey(channel,t))===id);
        const videoGeneration = previous?.track.generation ?? bound(command.track)?.generation ?? ++generation;
        const audio = command.audioMode==='off' ? null : previous?.audio || {kind:'audio',codec:'opus',audio_kind:'game',
          member_id:me,track:command.audioTrack,generation:bound(command.audioTrack)?.generation ?? ++generation,video_track:command.track,video_generation:videoGeneration};
        const track = {kind:'video',track:command.track,member_id:me,generation:videoGeneration,
          codec:command.codec,title:command.title,viewers:0,format:command.format,
          ...(audio && {game_audio_track:audio.track}),
          allocation:{requested_kbps:command.kbps,effective_kbps:command.limited?Math.min(command.kbps,10000):command.kbps,...(command.limited?{limiting_reason:'server_upload'}:{})}};
        publications.set(key,{id,session:body.session,channel,track,audio,limited:command.limited,audioTrack:command.audioTrack,color:command.color});
      } else return err('invalid_request');
      voice.invalidate(channel); return ok({});
    }
    if (command.op==='end_publication') {
      // The Stop fence (the host's `end_publication`): the caller's own root
      // ends, a simulated desktop publication (and its game audio) at once;
      // another member's, an old generation or none at all answers {}.
      if (!Number.isInteger(command.track) || !Number.isInteger(command.generation)) return err('invalid_request');
      const sim=publications.get(key);
      if (sim?.session===body.session && sim.track.track===command.track && sim.track.generation===command.generation) {
        publications.delete(key); stopped.add(sim.id);
        voice.invalidate(channel); return ok({});
      }
      const root = presence.result.tracks.find(t=>t.kind==='video' && t.rendition_of==null && t.member_id===me &&
        t.track===command.track && t.generation===command.generation);
      if (!root || owners.get(pubKey(channel,root))?.session!==body.session) return ok({});
      // A browser root: its publisher closes its own media; its title and
      // rate go with the generation.
      metadata.delete(pubKey(channel,root)); owners.delete(pubKey(channel,root));
      voice.invalidate(channel); return ok({});
    }
    if (command.op==='set_publication') {
      const root = presence.result.tracks.find(t=>t.kind==='video' && t.rendition_of==null && t.member_id===me &&
        t.track===command.track && t.generation===command.generation);
      if (!root || owners.get(pubKey(channel,root))?.session!==body.session) return err('forbidden');
      if (typeof command.title!=='string' || [...command.title].length>128 || !Number.isInteger(command.requested_kbps) ||
          command.requested_kbps<1 || command.requested_kbps>1000000) return err('invalid_request');
      metadata.set(pubKey(channel,root),{title:command.title,requested_kbps:command.requested_kbps});
      voice.invalidate(channel); return ok({});
    }
    if (command.op==='report_decoders') {
      if (!(presence.result.voice_members ?? presence.result.members).includes(me) || !Number.isSafeInteger(command.occupancy) || command.occupancy!==occupancy(me) || typeof command.client_id!=='string' || voice.state.occupancy.get(key)?.clientId!==command.client_id || voice.state.occupancy.get(key)?.session!==body.session) return err('forbidden');
      if (!Array.isArray(command.reports) || command.reports.length>5 || new Set(command.reports.map(r=>r?.codec)).size!==command.reports.length || command.reports.some(r=>!codecs.includes(r?.codec)||!states.includes(r.state))) return err('invalid_request');
      reports.set(key,{occupancy:occupancy(me),values:command.reports}); return ok({});
    }
    if (command.op!=='preview' || !Number.isInteger(command.requested_kbps) || command.requested_kbps<1 || command.requested_kbps>1000000 ||
      !codecs.includes(command.codec) || ![command.width,command.height,command.fps].every(v=>Number.isSafeInteger(v)&&v>0) || command.fps>120 || command.height>4320 || command.width>7680) return err('invalid_request');
    const present = presence.result.voice_members ?? presence.result.members;
    const remote=present.filter(id=>id!==me).map(member_id=>({member_id,
      token:voice.state.occupancy.get(channel+'/'+member_id)?.session}));
    const roots=snapshot();
    const visible = roots.filter(r=>r.channel===channel).sort((a,b)=>a.publisher-b.publisher || a.track-b.track);
    const assumed = remote.filter(m=>m.token && visible.every(r=>r.publisher!==m.member_id)).sort((a,b)=>a.member_id-b.member_id);
    const proposal = {key:'proposal',requested:command.requested_kbps,subscribers:assumed.map(m=>m.token)};
    const current = allocate(roots,budget), projected = allocate([...roots,proposal],budget);
    const viewer = visible.find(r=>remote.some(m=>m.member_id===r.publisher && m.token))?.publisher;
    const extra = remote.find(m=>m.member_id===viewer);
    const next = extra && allocate([...roots,{...proposal,subscribers:[...proposal.subscribers,extra.token]}],budget);
    const affected = next && visible.find(r=>next.grants.get(r.key)<projected.grants.get(r.key));
    const decoders = remote.map(m=>{
      const report=reports.get(channel+'/'+m.member_id);
      const state=report?.occupancy===occupancy(m.member_id) ? report?.values.find(r=>r.codec===command.codec)?.state : null;
      return {member_id:m.member_id,state:state || 'unknown'};
    });
    return ok({codec:command.codec,budget_kbps:budget,current_kbps:current.total,projected_kbps:projected.total,
      grant_kbps:projected.grants.get('proposal'),forwarded_kbps:projected.grants.get('proposal')*assumed.length,
      current_streams:visible.map(r=>({publisher:r.publisher,track:r.track,grant_kbps:current.grants.get(r.key),
        viewers:new Set(r.subscribers).size,copies:r.subscribers.length})),
      assumed_viewers:assumed.map(m=>m.member_id),decoders,
      consequence:affected ? {viewer,publisher:affected.publisher,own_kbps:next.grants.get('proposal'),
        before_kbps:projected.grants.get(affected.key),after_kbps:next.grants.get(affected.key)}:null});
  }
  return Object.assign(handle,voice);
}

// Material used by the desktop simulator, sourced from the reference art.
export function bridgeScript() {
  const art = fs.readFileSync(new URL('./browser/stream-fixture.svg',import.meta.url),'utf8');
  const start = art.indexOf('<linearGradient id="sky"'), end = art.indexOf('</defs>',start);
  return '(' + installBridge.toString() + ')(' + JSON.stringify(art.slice(start,end)) + ',__STREAM_FIXTURE_ORIGIN__);\n';
}
function installBridge(art, trustedOrigin) {
  if (window.__noiseBot || window.__noiseDesktop || window.__plainBrowser) return;
  if (location.origin!==trustedOrigin || window !== top || location.pathname !== '/client/') return;
  let active, starting, pending, sources, picker, retired=false;
  const handles = new Map(), cancelledUpdates=new Set();
  function gesture() {
    if (retired || !navigator.userActivation.isActive) throw Error('Open the picker from a click');
  }
  addEventListener('pagehide',()=>{
    retired=true; picker=null; handles.clear();
    const share=active || starting;
    if (share) window.__noiseDesktop.stopNativeShare({startId:share.config.startId}).catch(()=>{});
  });
  const caps={version:1,codecs:['av1','h264'],hdr:true,encoder:'NVENC'};
  const event = detail => window.dispatchEvent(new CustomEvent('noise-desktop-share',{detail}));
  async function picture(id) {
    const svg='<svg xmlns="http://www.w3.org/2000/svg" width="480" height="270"><defs>'+art+'</defs><use href="#'+id+'"/></svg>';
    const url=URL.createObjectURL(new Blob([svg],{type:'image/svg+xml'}));
    try {
      const img=new Image(); img.src=url; await img.decode();
      const canvas=document.createElement('canvas'); canvas.width=480; canvas.height=270;
      canvas.getContext('2d').drawImage(img,0,0);
      return canvas.toDataURL('image/jpeg',.85).split(',')[1];
    } finally { URL.revokeObjectURL(url); }
  }
  async function list() {
    const [game,code,desk]=await Promise.all(['starfall','code','desk'].map(picture));
    return ['Starfall','Code editor','Display 1','Music','Terminal','Chat','Notes','Browser','Files','Mail','Calendar','Display 2'].map((title,i)=>{
      const screen=i===2 || i===11;
      return {id:String(i+1),title,kind:!i?'game':screen?'screen':'window',width:!i||screen?3840:2560,height:!i||screen?2160:1440,
        fps:i===0?142:null,jpeg:i===0?game:screen?desk:code};
    });
  }
  async function sync(op,share,requestId) {
    const {config:c,source:s}=share;
    const r=await fetch('/api/v1/request',{method:'POST',keepalive:op==='stop',headers:{'Content-Type':'application/json','X-Noise-Server-Pin':c.pin},
      body:JSON.stringify({session:c.session,request:{area:'fixture_stream',command:{op,startId:c.startId,requestId,audioMode:c.audioMode,audioTrack:c.audioTrack,color:c.color,channel:c.channel,track:c.track,codec:c.codec==='auto'?'av1':c.codec,
        title:s?.title,kbps:c.kbps,limited:!!window.streamScene?.limited,format:{width:Math.round(c.resolution*16/9),height:c.resolution,fps:c.fps}}}})});
    const answer=await r.json();
    if (!answer.ok) throw Error(answer.error);
    return answer.result;
  }
  function metrics(share,state) {
    const {config:c,source:s,id}=share;
    event({shareId:id,startId:c.startId,state,audioMode:c.audioMode,audioNotice:share.audioNotice,title:s.title,jpeg:s.jpeg,metrics:{codec:c.codec==='auto'?'av1':c.codec,width:Math.round(c.resolution*16/9),
      height:c.resolution,fps:c.fps,mbps:Math.max(0,c.kbps/1000-.2),hw:true}});
  }
  async function preparePicture(source) {
    const img=new Image(), blob=new Blob([Uint8Array.from(atob(source.jpeg),c=>c.charCodeAt(0))],{type:'image/jpeg'});
    const url=URL.createObjectURL(blob);
    try { img.src=url; await img.decode(); return img; } finally { URL.revokeObjectURL(url); }
  }
  async function publishMedia(share) {
    const {Peer}=await import('/client/room-media.mjs');
    if (starting!==share) throw Error('cancelled');
    const c=share.config, media=share.media={};
    const canvas=document.createElement('canvas'); canvas.width=480; canvas.height=270;
    media.image=await preparePicture(share.source);
    if (starting!==share) throw Error('cancelled');
    const render=()=>canvas.getContext('2d').drawImage(media.image,0,0);
    render(); media.timer=setInterval(render,125);
    media.stream=canvas.captureStream(8);
    media.context=new AudioContext();
    const osc=media.context.createOscillator(), gain=media.context.createGain(), dest=media.context.createMediaStreamDestination();
    gain.gain.value=.025; osc.connect(gain); gain.connect(dest); osc.start();
    const [audio]=dest.stream.getAudioTracks(); audio.enabled=c.audioMode!=='off'; media.stream.addTrack(audio);
    const store={host:async(area,offer)=>{
      const r=await fetch('/api/v1/request',{method:'POST',headers:{'Content-Type':'application/json','X-Noise-Server-Pin':c.pin},
        body:JSON.stringify({session:c.session,request:{area:'fixture_stream',command:{op:'bind',startId:c.startId,channel:c.channel,offer}}})});
      const answer=await r.json(); if (!answer.ok) throw Error(answer.error); return answer.result;
    }};
    media.peer=new Peer(store,c.channel,()=>window.__noiseDesktop.stopNativeShare({startId:c.startId}));
    await media.peer.start([{track:media.stream.getVideoTracks()[0],sendEncodings:[{maxBitrate:c.kbps*1000}],
      map:{kind:'video',direction:'publish',track:c.track,codec:c.codec==='auto'?'av1':c.codec}},
      {track:audio,map:{kind:'audio',direction:'publish',track:c.audioTrack,codec:'opus',audio_source:{kind:'game',video_track:c.track}}}]);
  }
  function release(share) {
    const media=share.media; if (!media) return;
    clearInterval(media.timer); media.peer?.close(); media.stream?.getTracks().forEach(t=>t.stop());
    if (media.context?.state!=='closed') media.context?.close().catch(()=>{});
  }
  async function selected(handle) {
    if (handle===null) return (await (sources ||= list()))[2];
    const s=handles.get(handle); handles.delete(handle);
    if (!s || retired) throw Error('Source selection expired');
    return s;
  }
  function bindAudio(share) {
    const {config:c,source:s}=share;
    if (!['off','app','system'].includes(c.audioMode)) throw Error('Invalid audio mode');
    if (s.kind==='screen') {
      share.audioNotice='App audio unavailable for this source';
      if (c.audioMode==='app') c.audioMode='off';
    } else delete share.audioNotice;
  }
  window.__noiseDesktop={
    getState:async()=>({nativeShareAvailable:true,streaming:caps}),
    openSharePicker:async()=>{gesture(); return picker=crypto.randomUUID();},
    closeSharePicker:async id=>{if (id===picker) picker=null;},
    listShareSources:async id=>{
      if (!id || id!==picker || retired) throw Error('Picker closed');
      const items=await (sources ||= list());
      if (id!==picker || retired) throw Error('Picker closed');
      return {sources:items};
    },
    selectShareSource:async (id,sourceId)=>{
      gesture();
      const items=await sources;
      const s=items?.find(x=>x.id===sourceId);
      if (!id || id!==picker || !s || retired) throw Error('Invalid selection');
      const handle=crypto.randomUUID(); handles.set(handle,s); picker=null; return handle;
    },
    startNativeShare:async c=>{
      if (active || starting || retired || !c.startId) throw Error('Already sharing or invalid document');
      const share=starting={id:crypto.randomUUID(),config:{...c}};
      try {
        share.source=await selected(c.sourceHandle);
        bindAudio(share);
        if (c.audioTrack===c.track || c.color==='hdr' && c.codec==='h264') throw Error('Invalid capture settings');
        if (starting!==share) throw Error('cancelled');
        await publishMedia(share);
        if (starting!==share) throw Error('cancelled');
        await sync('sync',share);
        if (starting!==share) throw Error('cancelled');
        active=share; metrics(share,'ready'); return {shareId:share.id};
      } catch(e) { release(share); throw e; }
      finally { if (starting===share) starting=null; }
    },
    stopNativeShare:async ({startId})=>{
      const old=active || starting;
      if (!old || old.config.startId!==startId) return;
      starting=null; active=null; pending=null; release(old);
      await sync('stop',old); event({state:'ended',shareId:old.id,startId});
    },
    updateNativeShare:async c=>{
      const old=active;
      if (!old || retired || c.shareId!==old.id || pending ||
          ['startId','session','pin','channel','track','audioTrack'].some(k=>k in c)) throw Error('Invalid update');
      const codec=old.config.codec==='auto'?'av1':old.config.codec;
      if (codec!==c.codec || c.color!==old.config.color) throw Error('Start a new publication');
      pending=c.requestId;
      try {
        const source=c.change==='source'?await selected(c.sourceHandle):old.source;
        const changed={...old,source,config:{...old.config,...c}};
        bindAudio(changed);
        await new Promise(resolve=>setTimeout(resolve,window.streamScene?.delay ?? 200));
        if (cancelledUpdates.has(c.requestId) || pending!==c.requestId || old!==active) return {state:'cancelled'};
        if (window.streamScene?.fail) throw Error('Capture unavailable');
        const image=await preparePicture(source);
        await sync('sync',changed,c.requestId);
        if (old!==active) return {state:'cancelled'};
        changed.media.image=image; changed.media.stream.getAudioTracks()[0].enabled=changed.config.audioMode!=='off';
        active=changed; metrics(changed,'metrics');
        // The app measures once a second, so a reading also follows the reply
        // (the page drops its old reading when the reply arrives).
        setTimeout(()=>{ if (active===changed) metrics(changed,'metrics'); },300);
        return {state:'ready',title:source.title,audioMode:changed.config.audioMode,audioNotice:changed.audioNotice};
      } catch(e) { if(e.message==='cancelled') return {state:'cancelled'}; throw e; }
      finally { cancelledUpdates.delete(c.requestId); if (pending===c.requestId) pending=null; }
    },
    cancelShareUpdate:async c=>{
      if (c.shareId!==active?.id || c.requestId!==pending) return;
      cancelledUpdates.add(c.requestId); await sync('cancel',active,c.requestId);
    },
  };
  window.streamFixtureLimit=async()=>{if(active) await sync('sync',active);};
}
