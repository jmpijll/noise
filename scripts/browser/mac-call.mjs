// Synthetic Mac bridge, permissions and device identities. No hardware capture.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { launchBrowser } from './cdp.mjs';

const server = createServer(async (req,res) => {
  if (req.url === '/') {
    const styles = ['tokens','client','live','room-media','streaming','mobile','mac-viewer'];
    res.setHeader('content-type','text/html');
    res.end('<!doctype html><meta charset="utf-8">' +
      styles.map(s => '<link rel="stylesheet" href="/'+s+'.css">').join('') + '<body><main></main>');
    return;
  }
  if (/^\/[a-z0-9-]+\.(mjs|js|css)$/.test(req.url)) {
    res.setHeader('content-type',req.url.endsWith('.css') ? 'text/css' : 'text/javascript');
    try { res.end(await readFile(new URL('../../src/browser'+req.url,import.meta.url))); return; } catch {}
  }
  res.writeHead(404).end();
});
await new Promise(resolve => server.listen(0,'127.0.0.1',resolve));
let browser;
try {
  browser = await launchBrowser({label:'mac-call',disableGpu:true});
  await browser.navigate('http://127.0.0.1:'+server.address().port);
  const js = code => browser.evaluate(code);
  await js(`Promise.all([import('/room-media.mjs'),import('/mac-call.mjs')]).then(([a,b]) => {
    Object.assign(window,{RoomMedia:a.RoomMedia,Peer:a.Peer,installMacCall:b.installMacCall});
  })`);
  await js(`
    const noop = () => {}, get = s => document.querySelector(s);
    const pause = () => new Promise(resolve => setTimeout(resolve,0));
    const emit = async (type,action,id) => {
      dispatchEvent(new CustomEvent('noise-mac',{detail:{type,action,id}})); await pause();
    };
    const act = (action,id) => emit('action',action,id);
    const mic = (deviceId,label,groupId=deviceId) => ({kind:'audioinput',deviceId,label,groupId});
    const list = [mic('desk','Desk mic'),mic('buds','AirPods mic'),mic('laptop','Built-in'),
      {kind:'audiooutput',deviceId:'bt',groupId:'buds',label:'AirPods'}];
    let active=true, permitted=true, moderator=false, wakeResult='ok', permission='granted';
    const events=[], captures=[], messages=[];
    const md = navigator.mediaDevices;
    md.enumerateDevices = async () => list;
    HTMLMediaElement.prototype.setSinkId = async id => {
      if (id && !list.some(d=>d.kind==='audiooutput' && d.deviceId===id)) throw Error('Output lost');
    };
    navigator.permissions.query = async () => ({state:permission});
    const audio = new AudioContext();
    const trackFor = id => {
      const stream = audio.createMediaStreamDestination().stream;
      stream.getAudioTracks()[0].getSettings = () => ({deviceId:id});
      return stream;
    };
    let pending;
    md.getUserMedia = async c => {
      const id = c.audio.deviceId.exact;
      captures.push(id);
      return pending || trackFor(id);
    };
    const account = {cancel:new AbortController(), host:async (area,{op}) => ({
      whoami:{member_id:1}, list_channels:{channels:[{channel_id:7,name:'Lounge',kind:'voice',accessible:true}]},
      my_permissions:{channels:{7:permitted?['view_channels','connect_voice']:[]}}
    })[op]};
    const m = new RoomMedia(account,1,get('main'));
    const room = {channel:7,name:'Lounge', members:new Map([[2,'Mara']]),tracks:[],occupants:[]};
    m.rooms.set(7,room);
    Object.assign(m,{preferences:{inputId:'buds',outputId:'bt'},outputId:'bt',
      cue:noop, redraw:() => m.reportDesktopVoice(), drawStage:noop, drawCall:noop, paintControls:noop,
      syncMics:noop, connectedSound:noop, onMicFeedback:t => messages.push(t), serverMuted:() => moderator,
      memberBadge:() => Object.assign(document.createElement('span'),{className:'avatar',textContent:'M'})});
    window.noiseMac = {features:['voiceHotkeys'],request:async (method,value) => {
      if (method === 'callState') events.push(value);
      if (method === 'outputName') return 'AirPods';
    }};
    const state = () => events.at(-1);
    const device = name => state().inputs.find(d => d.name === name).id;
    installMacCall(m,{valid:()=>active,remoteVoice:()=>null,verifyVoice:async()=>wakeResult});
    m.showJoin(7); get('[data-action=check-devices]').click();
    audio.resume(); pause();
  `);
  assert.match(await js("get('.join-devices .join-route-note').textContent"),/Bluetooth/);
  assert.deepEqual(await js(`const choose = get('select[aria-label=Microphone]');
    choose.value='desk'; choose.dispatchEvent(new Event('change'));
    [get('.join-route-note').hidden, get('select[aria-label=Speaker]').value, captures.length]`),[true,'bt',0]);
  // A pending join blocks updates without claiming the connected call's menu.
  assert.deepEqual(await js(`m.dismissJoin(); m.listen=noop;
    const joining=m.beginCall(7,'listen'), pendingState=state();
    delete m.listen; m.endCall();
    joining.then(ok=>[pendingState,ok,state()])`),[{connected:false,busy:true},false,{connected:false}]);
  await js(`
    const source=trackFor('desk'), node=audio.createMediaStreamSource(source);
    const call=m.call={channel:7,name:'Lounge',connected:true,publisherUp:true,echo:{checked:false},mic:{value:'desk'},
      net:'',inputId:'desk',stream:source,settled:{done:noop},life:new AbortController(),listeners:new Map(),
      inputNode:node,gainNode:audio.createGain(),transmit:audio,sendTrack:trackFor('send').getAudioTracks()[0]};
    node.connect(call.gainNode);
    m.speakingMembers.add(1); m.reportDesktopVoice(); pause();
  `);
  assert.equal(await js('state().status'),'Speaking');
  // A native hold can only gate an existing PTT track. Every key-up must
  // be acknowledged in the dispatch stack, including duplicates and late IDs.
  await js(`call.mode='ptt'; m.setSpeaking(call,false);
    const talkId=()=>state()?.pttId;
    const talk=(pressed,pttId=talkId(),expiresAt=Date.now()+30000) => {
      const e=new CustomEvent('noise-mac',{cancelable:true,detail:{type:'ptt',pttId,pressed,expiresAt}});
      let atAck;
      e.preventDefault=()=>{atAck=call.sendTrack.enabled; Event.prototype.preventDefault.call(e)};
      dispatchEvent(e);
      return [e.defaultPrevented,call.sendTrack.enabled,call.stream.getTracks()[0].enabled,atAck??null];
    };
    const firstId=talkId()`);
  assert.match(await js('firstId'),/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  const closed = [true,false,false,false], open = [false,true,true,null];
  assert.deepEqual(await js('talk(true)'), open);
  assert.deepEqual(await js('talk(false)'), closed);
  assert.deepEqual(await js("talk(false,'already-retired')"), closed);
  assert.deepEqual(await js('talk(false)'), closed);
  assert.deepEqual(await js('talk(true,firstId,Date.now()-1)'),[false,false,false,null]);
  assert.deepEqual(await js('talk(false); m.setSpeaking(call,true); talk(true); talk(false)'),[true,true,true,true]);
  assert.deepEqual(await js('m.setSpeaking(call,false); talk(true); m.setSpeaking(call,false); [call.sendTrack.enabled,call.pressed]'),[true,false]);
  assert.deepEqual(await js(`talk(false); talk(true,firstId,Date.now()+35);
    new Promise(r=>setTimeout(()=>r([call.sendTrack.enabled,call.stream.getTracks()[0].enabled,talk(true)[1]]),90))`),[false,false,false]);
  assert.deepEqual(await js("talk(false); talk(true); emit('lock').then(()=>[!!talkId(),call.sendTrack.enabled,talk(false,firstId)])"),[false,false,closed]);
  await js("emit('unlock')");
  assert.deepEqual(await js(`const nextId=talkId(); talk(true); m.setNet(call,'retry');
    [nextId!==firstId,!!talkId(),call.sendTrack.enabled,talk(false,nextId)]`),[true,false,false,closed]);
  assert.deepEqual(await js('[state().connected,state().busy]'),[true,true]);
  assert.deepEqual(await js(`m.setNet(call,''); [talkId()!==nextId,talk(true,nextId)[1],talk(true)[1]]`),[true,false,true]);
  assert.equal(await js('!!state().busy'),false);
  assert.deepEqual(await js(`const lateId=talkId(); m.call=null; m.reportDesktopVoice();
    [call.sendTrack.enabled,talk(false,lateId)]`),[false,closed]);
  assert.deepEqual(await js(`m.call=call; m.reportDesktopVoice();
    const guarded=[];
    for(const field of ['muted','listening','activation','busy']){
      call[field]=true; guarded.push(talk(true)[1]); talk(false); call[field]=false;
    }
    moderator=true; guarded.push(talk(true)[1]); talk(false); moderator=false;
    call.mode='vad'; m.setSpeaking(call,false);
    [!!talkId(),captures.length,...guarded]`),[false,0,false,false,false,false,false]);
  await js(`const old=device('AirPods mic'); act('toggle-mute')`);
  assert.equal(await js('state().status'),'Muted');
  await js("act('toggle-deafen')");
  assert.equal(await js('state().status'),'Deafened');
  await js("act('toggle-deafen').then(()=>act('toggle-mute')).then(()=>act('select-input',old))");
  assert.equal(await js('captures.length'),0);
  await js("permission='denied'; act('select-input',device('AirPods mic'))");
  assert.equal(await js('captures.length'),0);
  await js("permission='granted'; act('select-input',device('AirPods mic'))");
  assert.deepEqual(await js('[captures,call.inputId,source.getTracks()[0].readyState]'),[['buds'],'buds','ended']);
  // W197: the window's own list switches a live mic too, once the app agrees.
  // An app without the command keeps pointing at the menu bar.
  assert.match(await js(`m.setInput('laptop').then(()=>'',e=>e.message)`),/menu bar/);
  assert.deepEqual(await js(`const asked=[], request=noiseMac.request;
    noiseMac.features=['servers','voiceKey','liveInputSwitch'];
    noiseMac.request=async(method,value)=>{ if (['switchLiveInput','voiceKey'].includes(method)) { asked.push([method,value]); return true; } return request(method,value); };
    const laptop=device('Built-in');
    m.setInput('laptop').then(()=>[asked[0][0],asked[0][1].id===laptop,call.inputId,call.sendTrack.enabled])`),
  ['switchLiveInput',true,'laptop',true]);
  assert.match(await js(`noiseMac.request=async(method,value)=>{ if (method==='switchLiveInput') throw Error('Your microphone isn’t live or the device list changed.'); return request(method,value); };
    m.setInput('buds').then(()=>'',e=>e.message+call.inputId)`),/list changed.*laptop/);
  await js(`noiseMac.request=async(method,value)=>{ if (['switchLiveInput','voiceKey'].includes(method)) { asked.push([method,value]); return true; } return request(method,value); };
    m.setInput('buds').then(()=>{captures.length=1})`);
  assert.equal(await js('call.inputId'),'buds');
  // Voice keys pressed here while another server is in voice go to the app
  // (A06), and push-to-talk held there reaches this call.
  assert.deepEqual(await js(`asked.length=0; import('/mac-settings.mjs').then(({sendVoiceKey})=>{
    const alone=sendVoiceKey({action:'toggle-mute'});
    document.body.dataset.voiceElsewhere='true';
    const sent=[sendVoiceKey({action:'toggle-mute'}),sendVoiceKey({ptt:true}),sendVoiceKey({ptt:false})];
    noiseMac.features=['servers'];
    const older=sendVoiceKey({action:'toggle-mute'});
    delete document.body.dataset.voiceElsewhere;
    return [alone,...sent,older,asked.map(a=>a[1])];
  })`),[false,true,true,true,false,[{action:'toggle-mute'},{ptt:true},{ptt:false}]]);
  assert.deepEqual(await js(`const spoke=[], speak=m.setSpeaking;
    m.setSpeaking=(c,on)=>spoke.push(on); m.isPtt=()=>true;
    const hold=pressed=>dispatchEvent(new CustomEvent('noise-mac',{detail:{type:'ptt',pressed}}));
    hold(true); hold(false); m.setSpeaking=speak; delete m.isPtt; pause().then(()=>spoke)`),[true,false]);
  await js(`let resolve; pending=new Promise(r=>resolve=r);
    act('select-input',device('Built-in')).then(()=>act('toggle-mute'))`);
  assert.deepEqual(await js(`const delayed=trackFor('laptop'); resolve(delayed);
    pause().then(()=>[delayed.getTracks()[0].readyState,call.inputId,call.muted])`),['ended','buds',true]);
  await js("moderator=true; act('toggle-mute')");
  assert.equal(await js('call.muted'),true);
  await js("moderator=false; m.reportDesktopVoice(); act('select-input', device('Desk mic'))");
  assert.deepEqual(await js('[captures.length,call.inputId,call.listening]'),[2,'desk',true]);
  assert.deepEqual(await js('call.activation={}; m.reportDesktopVoice(); [state().activating,state().canToggle]'),[true,false]);
  assert.equal(await js('moderator=true; m.reportDesktopVoice(); state().activating'),false);
  await js('call.activation=null; moderator=false; m.reportDesktopVoice()');
  await js("emit('sleep').then(()=>emit('wake'))");
  assert.equal(await js('m.call===call'),true);
  await js(`const wake = () => get('[data-kind=device-wake]');
    wakeResult='partial'; emit('sleep').then(()=>emit('wake'))`);
  assert.match(await js('wake().textContent'),/Lounge.*AirPods.*DismissRejoin muted/);
  await js(`wake().querySelector('button').click(); pause()`);
  assert.deepEqual(await js('[!!m.call,!!wake()]'),[false,false]);
  await js(`m.confirmJoin(7,'listen').then(()=>emit('sleep')).then(()=>emit('wake'))`);
  await js(`permitted=false; wake().querySelector('button:last-child').click(); pause()`);
  assert.deepEqual(await js('[!!m.call,captures.length]'),[false,2]);
  await js(`permitted=true; m.confirmJoin(7,'listen').then(()=>emit('sleep')).then(()=>emit('wake'))`);
  assert.deepEqual(await js(`const headset=list.pop(); wake().querySelector('button:last-child').click();
    pause().then(()=>[!!m.call,wake().querySelector('button:last-child').textContent])`),[false,'Choose speaker']);
  await js(`list.push(headset); md.dispatchEvent(new Event('devicechange')); pause()`);
  await js(`wake().querySelector('button:last-child').click(); pause()`);
  assert.deepEqual(await js('[m.call.listening,m.call.muted,captures.length]'),[true,true,2]);
  await js(`m.endCall(); m.stage.hidden=false;
    m.stage.className='voice-stage is-stream-focus';
    m.stage.style.cssText='display:block;width:100%;height:100%';
    m.selectedRoom=7;
    m.decodeState=async()=>null;
    const canvas=document.createElement('canvas'), ctx=canvas.getContext('2d');
    const frames=canvas.captureStream(0).getVideoTracks()[0];
    const frame = color => { ctx.fillStyle=color; ctx.fillRect(0,0,canvas.width,canvas.height); frames.requestFrame(); };
    Peer.prototype.start=async(entries,connected)=>{ entries[0].receive(frames); connected(); frame('blue'); };
    const video={track:9,member_id:2,generation:1,kind:'video',codec:'h264',title:'Private window'};
    room.tracks=[video]; m.watch(7,video);`);
  await js(`const view=m.activeViews()[0];
    const paused = {...video,paused:true};
    view.video.poster='about:blank'; m.updateGameAudio(view,paused,room);
    const shown = el => el.checkVisibility({opacityProperty:true,visibilityProperty:true});
    const snapshot = () => [shown(view.video),shown(view.stop),shown(view.cover),view.video.hasAttribute('poster'),
      view.cover.textContent,view.picture.innerText.includes('Private window')];`);
  for (const [width,layout,theme] of [[320,'phone','dark'],[820,'compact','paper'],[1440,'wide','contrast']]) {
    await browser.send('Emulation.setDeviceMetricsOverride',{width,height:800,deviceScaleFactor:1.5,mobile:false});
    await js(`document.documentElement.dataset.theme='${theme}'; document.body.dataset.layout='${layout}';
      view.figure.style.cssText='width:${width}px;height:${width*9/16}px';`);
    assert.deepEqual(await js('snapshot()'),[false,true,true,false,'MMaraSharing paused',false]);
    assert.equal(await js(`(() => {
      const cover = view.cover.getBoundingClientRect(), stop = view.stop.getBoundingClientRect();
      const message = view.cover.lastChild.getBoundingClientRect();
      return stop.width > 0 && stop.height > 0 && message.width > 0 && stop.bottom <= cover.bottom &&
        stop.right <= cover.right && (message.bottom <= stop.top || message.right <= stop.left);
    })()`),true,'The pause message and Stop watching both fit at '+width);
  }
  assert.deepEqual(await js(`m.updateGameAudio(view,video,room);
    const before=shown(view.video);
    (async()=> {
      for (let i=0; i<30 && !shown(view.video); ++i) {
        frame(i%2 ? 'red' : 'green');
        await new Promise(resolve=>setTimeout(resolve,50));
      }
      return [before,shown(view.video)];
    })()`),[false,true]);
  assert.equal(await js(`m.updateGameAudio(view,paused,room); view.stop.click(); m.watching.size`),0);
  // Removed from the server: the app closes a page that still reports its
  // call, so Leave works in every state of it.
  assert.deepEqual(await js(`const left=[];
    const leaving=async setup=>{ await m.confirmJoin(7,'listen'); m.reportDesktopVoice(); const on=state().connected; await setup(); await act('leave-call'); left.push([on,!!m.call,state().connected,!!m.interruptedCall]); };
    leaving(()=>{}).then(()=>leaving(()=>{ m.call.net='retry'; })).then(()=>leaving(()=>{ m.call.connected=false; m.call.net='connecting'; }))
      .then(()=>leaving(()=>emit('sleep'))).then(()=>left)`),
  Array(4).fill([true,false,false,false]));
  await js("emit('wake')");
  await js("m.confirmJoin(7,'listen')");
  // A menu that opens releases a key this page saw go down; the held key's
  // repeats do not open the mic again, a new press does.
  assert.deepEqual(await js(`const own=m.call; own.mode='ptt'; own.muted=own.listening=false;
    for (const id of ['voice-volume','soundboard-volume','cue-volume']) document.body.insertAdjacentHTML('beforeend','<input hidden type=range id='+id+'>');
    RoomMedia.prototype.drawCall.call(m,own);
    const key=(type,repeat=false)=>document.body.dispatchEvent(new KeyboardEvent(type,{key:'v',code:'KeyV',bubbles:true,cancelable:true,repeat}));
    const held=[]; const see=()=>held.push(!!own.pressed);
    key('keydown'); see();
    dispatchEvent(new CustomEvent('noise-mac',{detail:{type:'ptt',pressed:false}})); see();
    key('keydown',true); see(); key('keyup'); key('keydown'); see(); key('keyup'); see();
    held`),[true,false,false,true,false]);
  await js("act('leave-call')");
  assert.deepEqual(await js(`m.confirmJoin(7,'listen').then(()=>emit('sleep')).then(()=> {
    active=false; m.life.abort(); return emit('wake');
  }).then(()=>[state().connected,!!wake(),captures.length])`),[false,false,2]);
  // A native key-up can still arrive on this document after sign-out.
  assert.deepEqual(await js(`[true,false,false].map(pressed=>!dispatchEvent(new CustomEvent('noise-mac',{
    cancelable:true,detail:{type:'ptt',pttId:firstId,pressed}
  })))`),[false,true,true]);
  // The host may have ended the old hold without this page seeing key-up.
  // A repeat never extends it, but a fresh press can start another hold.
  assert.deepEqual(await js(`asked.length=0; noiseMac.features=['voiceKey'];
    document.body.dataset.voiceElsewhere='true';
    const front=new RoomMedia(account,1,get('main'));
    key('keydown'); key('keydown',true); key('keydown'); key('keyup');
    asked.map(a=>a[1].ptt)`),[true,false,true,false]);
  // Closing a controller can remove its key-up listener while the key is down.
  assert.deepEqual(await js(`asked.length=0; key('keydown'); front.close(); key('keyup'); front.close();
    asked.map(a=>a[1])`),[{ptt:true},{ptt:false}]);
  console.log('Mac call state, device guards, Bluetooth hint, muted wake rejoin and paused viewer passed.');
} finally {
  await browser?.close();
  server.close();
}
