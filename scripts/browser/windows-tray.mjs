// Synthetic Windows tray, permissions and device identities. No hardware capture.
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
  browser = await launchBrowser({label:'windows-tray',disableGpu:true});
  await browser.navigate('http://127.0.0.1:'+server.address().port);
  const js = code => browser.evaluate(code);
  await js(`Promise.all([import('/room-media.mjs'),import('/mac-call.mjs')]).then(([a,b]) =>
    void Object.assign(window,{RoomMedia:a.RoomMedia,installWindowsTray:b.installWindowsTray}))`);
  await js(`
    const noop=()=>{}, pause=()=>new Promise(r=>setTimeout(r,0)), reports=[], requests=[], errors=[];
    const state=()=>reports.at(-1), gates=()=>[state().connected,state().busy];
    window.__noiseDesktop={reportVoiceState: s=>reports.push(s)};
    const md=navigator.mediaDevices, permission={state:'granted'};
    const input=(deviceId,label)=>({deviceId,kind:'audioinput',label,groupId:deviceId});
    let list=[input('private-desk','Desk mic'),input('private-usb','USB mic'),
      ...Array.from({length:18},(_,i)=>input('private-'+i,'Device '+i+'x'.repeat(90))),
      {kind:'audiooutput',deviceId:'private-output',label:'Headphones',groupId:'private-usb'}];
    md.enumerateDevices=async()=>list;
    navigator.permissions.query=async()=>permission;
    let capture, sink, opened=0;
    md.getUserMedia=async c=>{ requests.push(c); return capture(c.audio.deviceId?.exact) };
    HTMLMediaElement.prototype.setSinkId=async id=>sink?.(id);
    const m=new RoomMedia({cancel:new AbortController()},1,document.querySelector('main'));
    m.rooms.set(7,{channel:7,name:'Lounge',tracks:[],occupants:[],members:new Map()});
    Object.assign(m,{preferences:{inputId:'private-desk'},outputId:'',cue:noop,
      redraw:()=>m.reportDesktopVoice(), drawStage:noop, drawCall:noop, paintControls:noop,
      syncMics:noop, connectedSound:noop, micDeniedNotice:noop, openPreferences:()=>opened++,
      onMicFeedback:t=>errors.push(t), serverMuted:()=>false});
    installWindowsTray(m,{valid:()=>true,remoteVoice:()=>null,verifyVoice:async()=>'ok'});
    const tray=async(action,id)=>{dispatchEvent(new CustomEvent('noise-desktop-tray',{detail:{action,id}}));await pause()};
    const find=(group,label)=>state()[group].find(r=>r.label===label)?.id;
    const choose=name=>tray('select-input',find('inputs',name));
    const route=name=>tray('select-output',find('outputs',name));
    const change=async()=>{md.dispatchEvent(new Event('devicechange'));await pause()};
    let resolve;
    capture=()=>new Promise(r=>resolve=r);
    const start=m.beginCall(7,'mic');`);
  assert.deepEqual(await js('gates()'),[false,true]);
  assert.deepEqual(await js(`m.endCall(); start.then(ok=>[ok,...gates()])`),[false,false,false]);
  assert.deepEqual(await js(`capture=()=>{throw new DOMException('Denied','NotAllowedError')};
    m.beginCall(7,'mic').then(async ok=>{await pause();return [ok,...gates(),state().listening,m.call.micIssue]})`),
    [true,true,false,true,'denied']);
  assert.deepEqual(await js(`const listenId=state().callId;
    choose('USB mic').then(()=>[requests.length,!!m.call.stream,m.call.listening,m.call.inputId])`),[2,false,true,'private-usb']);
  assert.deepEqual(await js(`m.setNet(m.call,'retry'); const busy=state().busy;
    m.setNet(m.call,'');const ready=gates();
    m.call.connected=false; m.setNet(m.call,'failed');const failed=gates();
    m.setNet(m.call,'connecting');const retry=gates();m.endCall();
    [busy,...ready,...failed,...retry,...gates(),!!state().inputs]`),[true,true,false,false,false,false,true,false,false,false]);
  console.log('Windows update gate covers pending join, cancellation, denied microphone, listening, retry and leave');
  await js(`
    const audio=new AudioContext(), trackFor=id=>{
      const s=audio.createMediaStreamDestination().stream;
      s.getAudioTracks()[0].getSettings=()=>({deviceId:id,groupId:id});
      return s;
    };
    const source=trackFor('private-desk'), node=audio.createMediaStreamSource(source);
    const call=m.call={channel:7,name:'Lounge',connected:true,publisherUp:true,echo:{checked:false},mic:{value:'private-desk'},
      net:'',inputId:'private-desk',stream:source,settled:{done:noop},life:new AbortController(),listeners:new Map(),
      inputNode:node,gainNode:audio.createGain(),transmit:audio,sendTrack:trackFor('send').getAudioTracks()[0]};
    node.connect(call.gainNode); call.muted=true;
    capture=trackFor; m.applyTransmit(call); m.reportDesktopVoice(); pause()`);
  assert.deepEqual(await js(`const callId=state().callId,old=find('inputs','USB mic');
    [!!callId,callId!==listenId,state().inputs.length,
    !JSON.stringify(state()).includes('private-'),state().inputs.every(r=>r.id&&r.id.length<=128&&r.label.length<=64),
    state().inputId===find('inputs','Desk mic'),state().outputId===find('outputs','System default')]`),[true,true,16,true,true,true,true]);
  assert.deepEqual(await js(`permission.state='prompt'; choose('USB mic').then(()=>[requests.length,call.stream===source])`),[2,true]);
  assert.deepEqual(await js(`permission.state='granted'; capture=()=>{throw Error('Missing device')};
    choose('USB mic').then(()=>[requests.length,call.stream===source,source.active])`),[3,true,true]);
  assert.deepEqual(await js(`capture=()=>new Promise(r=>resolve=r); const late=trackFor('private-usb');
    choose('USB mic').then(async()=>{const saved=list;list=list.filter(d=>d.label!=='USB mic');await change();
      resolve(late);await pause();list=saved;await change();return [call.stream===source,late.active,old!==find('inputs','USB mic')]})`),[true,false,true]);
  assert.deepEqual(await js(`capture=trackFor; tray('select-input',old).then(()=>requests.length)`),4);
  assert.deepEqual(await js(`const was=find('inputs','USB mic');
    choose('USB mic').then(()=>[call.inputId,call.muted,call.sendTrack.enabled,call.stream.getTracks()[0].enabled,
      source.active,callId===state().callId,was!==state().inputId,state().inputId===find('inputs','USB mic')])`),
      ['private-usb',true,false,false,false,true,true,true]);
  assert.deepEqual(await js(`sink=()=>{throw Error('No output')}; route('Headphones').then(()=>m.outputId)`),'');
  assert.deepEqual(await js(`sink=null; route('Headphones').then(()=>[m.outputId,state().outputId===find('outputs','Headphones'),call.muted])`),['private-output',true,true]);
  assert.deepEqual(await js(`tray('open-audio-settings').then(()=>opened)`),1);
  assert.deepEqual(await js(`sink=()=>new Promise(r=>resolve=r);
    route('System default').then(async()=>{m.endCall();resolve();await pause();await tray('open-audio-settings');
      return [m.outputId,opened,...gates(),!!state().outputs]})`),['private-output',1,false,false,false]);
  assert.deepEqual(browser.pageErrors,[]);
  console.log('Windows tray scoped handles, muted routing, permissions, failed switches, stale devices and settings passed');
} finally {
  await browser?.close();
  server.close();
}
