// WP8 client acceptance. Run against the dev proxy and its real Rust host.
import assert from 'node:assert/strict';
import {launchBrowser} from './cdp.mjs';
import * as harness from '../dev-ui.mjs';
import {goLiveSheet,changeSource,decodeScene,menu,sheet,liveButton} from './streaming-scenes.mjs';

const {installCleanup,startDevUi}=harness;
const q=s=>'document.querySelector('+JSON.stringify(s)+')';
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
let checks=0;
function pass(label){ checks++; console.log('ok '+checks+' '+label); }
function driver(b,h) {
  const app={
    eval:s=>b.evaluate(s),
    async waitFor(label,expr,ms=20000) {
      const end=Date.now()+ms;
      while(Date.now()<end) { if(await b.evaluate(expr).catch(()=>false)) return; await sleep(100); }
      throw Error(label+' timed out: '+expr+' / '+b.pageErrors.slice(-2).join(', ')+' / '+await b.evaluate("[...document.querySelectorAll('.media-source small,[data-action=share-screen]+small,.share-switch')].map(e=>e.textContent).join(' ').slice(-300)"));
    },
    async click(s) {await app.waitFor(s,q(s)+' && !'+q(s)+'.disabled');await b.evaluate(q(s)+'.click()');},
    async ready(){await app.waitFor('channel list',q('#voice-room-'+h.channels.lounge));},
    // One voice lease per member: a page that reloads or closes mid-call keeps
    // it until it expires, and the next join is refused. Leave first and wait
    // for the host to hear it.
    async leave() {
      await b.evaluate("['on','connecting'].includes(document.body?.dataset.call) && document.querySelector('.dock-leave')?.click()");
      const client_id=crypto.randomUUID(), end=Date.now()+20000;
      while(Date.now()<end) {
        const r=await h.api('jamie','account',{op:'online_members',client_id,voice_channel:null,takeover:false}).catch(()=>null);
        if(r && !r.voice_elsewhere) return;
        await sleep(200);
      }
      throw Error('the host still has this member in voice');
    },
    async openChannel(key){await app.click('#channels button[data-id="'+h.channels[key]+'"]');},
    async joinVoice(key){await app.ready();await app.openChannel(key); await b.evaluate("document.querySelector('[data-action=confirm-voice], .join-actions button:last-child')?.click()"); await app.waitFor('call',"document.querySelector('.media-call')?.textContent.includes('Voice connected')");},
    async key(key,code,vk,mods=0) { const data={key,code,windowsVirtualKeyCode:vk,modifiers:mods}; for(const type of ['keyDown','keyUp']) await b.send('Input.dispatchKeyEvent',{type,...data,...(key === 'Enter' && type === 'keyDown' ? {text:'\r'} : {})}); },
  };
  return app;
}
// The Go live sheet and Sharing menu as the design mockup draws them (measured
// from it; the mockup is not part of this repository).
const REFERENCE={width:760,menuWidth:280,menuBg:'rgb(24, 24, 27)',menuRadius:'12px'};
const textOf=s=>q(s)+'?.textContent';
installCleanup();
const binary=process.env.NOISE_TEST_SERVER_BINARY;
const proofOnly=process.argv.includes('--regressions-only');
const h=await startDevUi({binary,port:0,seed:'demo',voice:true,fixture:'streaming',sessionFile:false,log:console.log});
const failures=[];
async function check(label,test) {
  try { await test(); pass(label); }
  catch(e) { failures.push(label); console.error('FAIL '+label+': '+e.message); }
}
async function tap(b,selector) {
  const box=await b.evaluate(`(()=>{const e=document.querySelector(${JSON.stringify(selector)}),r=e.getBoundingClientRect();
    const x=r.left+r.width/2,y=r.top+r.height/2;return {x,y,w:r.width,h:r.height,hit:e.contains(document.elementFromPoint(x,y))};})()`);
  assert.ok(box.w>=44 && box.h>=44 && box.hit,JSON.stringify(box));
  await b.send('Emulation.setTouchEmulationEnabled',{enabled:true});
  await b.send('Input.dispatchTouchEvent',{type:'touchStart',touchPoints:[{x:box.x,y:box.y}]});
  await b.send('Input.dispatchTouchEvent',{type:'touchEnd',touchPoints:[]});
}
async function publication(h) {
  const {members,channels}=h;
  const r=await fetch(h.origin+'/api/v1/request',{method:'POST',headers:{'Content-Type':'application/json','X-Noise-Server-Pin':h.pin},
    body:JSON.stringify({session:members.jamie.token,request:{area:'presence',command:{channel:channels.lounge}}})});
  return (await r.json()).result.tracks.find(t=>t.kind==='video' && t.member_id===members.jamie.member_id);
}
async function nativeChecks(h) {
  const b=await launchBrowser({label:'wp8-regressions',disableGpu:true,autoSelectDesktop:true,profileRoot:h.profiles}),a=driver(b,h);
  const fresh=async()=>{await a.leave();await b.navigate('about:blank');await b.navigate(h.signInUrl());await a.ready();};
  try {
    await b.send('Emulation.setDeviceMetricsOverride',{width:1440,height:900,mobile:false,deviceScaleFactor:1});
    await fresh(); await goLiveSheet(a); await a.click('.capture-source[data-id="2"]');
    await a.waitFor('live sender',q('.sender-tile'));
    for (const [width,height] of [[1440,900],[820,560],[390,844]]) await check('R1 focus geometry @'+width,async()=>{
      await b.send('Emulation.setDeviceMetricsOverride',{width,height,mobile:false,deviceScaleFactor:1});
      await a.eval("new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(r)))");
      await a.click('#stage-view-grid');
      await a.waitFor('two tiles in Grid',q('.voice-stage.stream-duo'));
      const size=()=>a.eval("[...document.querySelectorAll('.media-tiles .media-tile .stream-picture')].map(e=>e.getBoundingClientRect().width)");
      const grid=await size();
      // A phone pages one stream at a time and a tap reaches only the page in
      // view: swipe to your own stream first.
      const ownPage="(()=>{const r=document.querySelector('.voice-stage .sender-tile').getBoundingClientRect();return r.left>=-1&&r.right<=innerWidth+1&&r.width>=innerWidth*0.9})()";
      if(width<600){await a.eval(q('.voice-stage .sender-tile')+".scrollIntoView({block:'nearest',inline:'start'})"); await a.waitFor('own stream swiped to',ownPage);}
      await a.click('.sender-tile'); await a.waitFor('focused sender',q('.solo-focus .sender-tile.primary-stream')); const focus=await size();
      if(width<600){
        // Phone (WP13 decision, round 11): two upright streams are a pager, one
        // stream at a time at full width; a focused stream moves to the front
        // and its page stays in view.
        await a.waitFor('pager',"document.body.dataset.streamPager==='true'");
        await a.waitFor('focused page in view',"document.querySelector('.voice-stage .media-tiles').firstElementChild.matches('.sender-tile.primary-stream') && "+ownPage);
      } else assert.ok(focus[0]>grid[1]+4 && focus[0]>focus[1]*1.4,JSON.stringify({grid,focus}));
      console.log(width+' px, picture widths in Grid / Focus: '+grid.join('/')+' → '+focus.join('/'));
    });
    await a.eval('window.streamScene={fail:true}'); await changeSource(a); await a.waitFor('switch error',q('.share-switch.failed'));
    await check('R7 failed switch fill',async()=>{
      assert.ok(await a.eval("(()=>{const e=document.querySelector('.share-switch.failed'),v=document.createElement('i');e.append(v);v.style.background='var(--red-soft)';return getComputedStyle(e).backgroundColor===getComputedStyle(v).backgroundColor})()"));
    });
    await a.click(liveButton);await a.click(menu+' .danger');
    h.voiceScene='decode-none'; h.fixture.invalidate(h.channels.lounge); await fresh(); await decodeScene(a,'decode-none');
    await check('R7 decoder call line and ghost Why',async()=>{
      assert.ok(await a.eval("(()=>{const e=document.querySelector('.decode-state'),why=[...e.querySelectorAll('button')].find(x=>x.textContent==='Why?');return e.querySelector('small:last-child')?.textContent.includes('Squad up · Back to #general') && getComputedStyle(why).backgroundColor==='rgba(0, 0, 0, 0)'})()"));
    });
    await a.eval("document.querySelector('.decode-state .why').focus()");
    assert.equal(await a.eval('document.activeElement?.textContent'), 'Why?');
    await a.key('Enter','Enter',13);
    await a.waitFor('focused decoder guidance', "document.activeElement.matches('.why[aria-expanded=true]') && [...document.querySelectorAll('.decode-state small')].some(s=>s.checkVisibility() && s.textContent.includes('software decoding at the source resolution'))");
    h.voiceScene=null; await fresh(); await goLiveSheet(a,false);
    await a.eval(`window.realFetch=window.fetch;window.fetch=async(u,o)=>{
      if(o?.body?.includes('"area":"fixture_stream"') && o.body.includes('"op":"sync"'))
        await new Promise(resolve=>window.releaseCommit=resolve);
      return realFetch(u,o)}`);
    await a.click('.capture-source[data-id="1"]');await a.waitFor('held publication',"!!window.releaseCommit");
    await a.click(liveButton); await a.eval("releaseCommit()"); await sleep(350);
    await check('R5 Stop wins over delayed native start',async()=>assert.equal(await publication(h),undefined));
    await a.eval('window.__noiseDesktop.stopNativeShare().catch(()=>{})');
    await fresh(); await goLiveSheet(a,false);
    await a.eval(`window.fallbackCalls=0; navigator.mediaDevices.getDisplayMedia=async()=>{fallbackCalls++;throw Error('chooser')};
      window.__noiseDesktop.startNativeShare=async c=>{setTimeout(()=>window.dispatchEvent(new CustomEvent('noise-desktop-share',
        {detail:{shareId:123,startId:c.startId,state:'error'}})),5500);return {shareId:123}}`);
    await a.click('.capture-source[data-id="1"]'); await sleep(6000);
    await check('R6 late failure waits for Use the system picker',async()=>{
      assert.equal(await a.eval('fallbackCalls'),0);
      assert.match(await a.eval(textOf(liveButton)),/Use the system picker/);
      await a.click(liveButton); assert.equal(await a.eval('fallbackCalls'),1);
    });
    await a.leave();
  } finally { await b.close(); }
}
async function browserChecks(h) {
  const b=await launchBrowser({label:'wp8-browser-update',disableGpu:true,autoSelectDesktop:true,profileRoot:h.profiles}), a=driver(b,h);
  try {
    await b.send('Page.addScriptToEvaluateOnNewDocument',{source:`window.__plainBrowser=true;
      const picker=navigator.mediaDevices.getDisplayMedia.bind(navigator.mediaDevices);
      window.lastOptions=null;navigator.mediaDevices.getDisplayMedia=async o=>{lastOptions=o;
        const s=await picker(o);if(!s.getAudioTracks().length && o.audio){const ctx=new AudioContext(),d=ctx.createMediaStreamDestination();s.addTrack(d.stream.getAudioTracks()[0]);}return s;};
      const add=RTCPeerConnection.prototype.addTransceiver;RTCPeerConnection.prototype.addTransceiver=function(...args){
        const tx=add.apply(this,args);if(args[0]?.kind==='video')window.sender=tx.sender;if(args[0]?.kind==='audio'){window.audioSender=tx.sender;window.soundPc=this;}return tx;};`});
    await b.navigate(h.signInUrl()); await a.ready();await a.joinVoice('lounge');
    await a.click('#voice-room-'+h.channels.lounge+' [data-action=share-screen]');
    await a.waitFor('capture request','!!window.lastOptions');
    await sleep(500);
    await check('R4 room action confirms audio scope',async()=>{
      assert.equal(await a.eval('lastOptions.systemAudio'),'exclude'); assert.ok(await a.eval(q(sheet)));
      // rc.8: the source's game or music sound gets no voice processing.
      assert.deepEqual(await a.eval('[lastOptions.audio.echoCancellation,lastOptions.audio.noiseSuppression,lastOptions.audio.autoGainControl]'),[false,false,false]);
    });
    if(await a.eval(q(sheet)+'!==null')) await a.click(sheet+' .submit');
    await a.waitFor('browser live',q('.sender-tile video')+'?.videoWidth>0');
    await check('A1 no sharing line under your live row: the detail is the share control’s and your LIVE tag’s tooltip',async()=>{
      const room='#voice-room-'+h.channels.lounge;
      await a.waitFor('share detail in the tooltip',q(room+' [data-action=share-screen]')+"?.title.includes('Sharing picture')");
      assert.equal(await a.eval(q(room+' > small')+"?.textContent ?? ''"),'','nothing under the row');
      await a.waitFor('own LIVE tag',`[...document.querySelectorAll('${room} .occupant-live-tag')].some((t)=>t.title.startsWith('You’re live · Sharing picture'))`);
    });
    await a.click(liveButton);
    await check('R4 live audio: Off keeps the picture and silences the source sound',async()=>{
      const sel=menu+' [data-control=vol]';
      const sound=await a.eval("!!window.audioSender?.track");
      if(!sound){assert.ok(!await a.eval(q(sel)+'.disabled'),'Audio opens the picker to ask for sound again');assert.match(await a.eval(textOf(sel)),/Change source/);return;}
      assert.ok(!await a.eval(q(sel)+'.disabled'),'Audio is usable while the source has sound');
      await a.eval('window.beforeAudio=sender.track.id');
      await a.click(sel);
      await a.eval("(()=>{const s=document.querySelector('.share-opts select');s.value='off';s.dispatchEvent(new Event('input'));s.dispatchEvent(new Event('change'))})()");
      await a.click(sheet+' .submit');await a.waitFor('audio off applied','!'+q('.share-switch')+' && audioSender.track && !audioSender.track.enabled');
      assert.equal(await a.eval('sender.track.id'),await a.eval('beforeAudio'),'same picture');
      await a.click(liveButton);await a.waitFor('menu says Off',textOf(menu+' [data-control=vol]')+"?.includes('Off')");
      await a.click(sel);
      await a.eval("(()=>{const s=document.querySelector('.share-opts select');s.value='source';s.dispatchEvent(new Event('input'));s.dispatchEvent(new Event('change'))})()");
      await a.click(sheet+' .submit');await a.waitFor('audio back on','!'+q('.share-switch')+' && audioSender.track.enabled');
      await a.click(liveButton);
    });
    // W239: Quality lives in Change (Quality sheet) and Change source goes straight to the picker.
    await a.click(menu+' [data-control=chart]');if(!await a.eval(q('.share-advanced')+'?.checkVisibility()')) await a.click('.share-presets button:last-child'); await a.click('[data-preset=Custom]');
    await a.eval(`const set=(key,v)=>{const e=document.querySelectorAll('.share-custom select')[key];e.value=v;e.dispatchEvent(new Event('change'))};
      set(1,720);set(2,30);set(3,5);`);
    await a.click(sheet+' .submit');await a.waitFor('quality applied',"!document.querySelector('.share-switch')");
    await a.click(liveButton); await a.eval('window.beforeTrack=sender.track.id');
    await a.click(menu+' [data-control=win]');
    await a.waitFor('wider-sound confirmation for fake monitor+audio', q(sheet+' .submit'));
    await a.click(sheet+' .submit');await a.waitFor('replacement',"sender.track.id!==beforeTrack && !document.querySelector('.share-switch')");
    await check('R3 replacement applies sender settings and host request',async()=>{
      const root=await publication(h);
      assert.equal(root.allocation.requested_kbps,5000);
      assert.deepEqual(await a.eval("(()=>{const p=sender.getParameters();return [sender.track.getConstraints().height.max,p.encodings[0].maxFramerate,p.encodings[0].maxBitrate,sender.track.contentHint,p.degradationPreference]})()"),[720,30,5000000,'motion','maintain-framerate']);
    });
    await a.click(liveButton);await a.click(menu+' .danger');
    await check('video-only start can switch to source audio without replacing its publication', async () => {
      await a.eval(`const chooseWithSound = navigator.mediaDevices.getDisplayMedia;
        navigator.mediaDevices.getDisplayMedia = async opts => {
          navigator.mediaDevices.getDisplayMedia = chooseWithSound;
          return chooseWithSound({...opts, audio:false});
        };`);
      // W239: video-only browser capture goes live at once with no sheet.
      await a.click(liveButton);
      await a.waitFor('video-only picture',q('.sender-tile video')+'?.videoWidth>0');
      const before = await publication(h);
      await a.click(liveButton);
      await a.eval(`const send = window.fetch;
        window.fetch = async (url,init) => {
          const response = await send(url,init);
          if (init?.body?.includes('"set_publication"')) {
            window.fetch = send;
            await new Promise(resolve=>window.releasePublication=resolve);
          }
          return response;
        };`);
      await a.click(menu+' [data-control=win]');
      await a.waitFor('wider-sound sheet on replacement', q(sheet+' .submit'));
      await a.click(sheet+' .submit');
      await a.waitFor('publication reply held after connecting audio', "!!window.releasePublication && soundPc.connectionState==='connected'");
      await a.eval(`window.lostSound=audioSender.track;
        Object.defineProperty(soundPc,'connectionState',{configurable:true,value:'failed'});
        soundPc.dispatchEvent(new Event('connectionstatechange'));
        delete soundPc.connectionState; releasePublication();`);
      await a.waitFor('switch settled after peer loss', "!document.querySelector('.share-switch')");
      assert.deepEqual(await a.eval("[soundPc.connectionState,lostSound.readyState]"), ['closed','ended']);
      assert.match(await a.eval(textOf('.voice-announcer')), /without audio/i);
      await a.click(liveButton);
      assert.match(await a.eval(textOf(menu+' [data-control=vol]')), /Off.*Change source/);
      // A brief disconnect inside the Peer grace period must not retire recoverable audio.
      await a.eval(`window.lostPc=soundPc; window.releasePublication=null; { const sendHeld = window.fetch;
        window.fetch = async (url,init) => {
          const response = await sendHeld(url,init);
          if (init?.body?.includes('"set_publication"')) {
            window.fetch = sendHeld;
            await new Promise(resolve=>window.releasePublication=resolve);
          }
          return response;
        }; }`);
      await a.click(menu+' [data-control=win]');
      await a.waitFor('wider-sound sheet on second replacement', q(sheet+' .submit'));
      await a.click(sheet+' .submit');
      await a.waitFor('second publication held after connecting audio', "!!window.releasePublication && soundPc!==lostPc && soundPc.connectionState==='connected'");
      await a.eval(`Object.defineProperty(soundPc,'connectionState',{configurable:true,value:'disconnected'});
        soundPc.dispatchEvent(new Event('connectionstatechange')); releasePublication();`);
      await a.waitFor('switch settled during the grace period', "!document.querySelector('.share-switch')");
      await a.eval(`delete soundPc.connectionState; soundPc.dispatchEvent(new Event('connectionstatechange'));`);
      await a.waitFor('sound bound', "!document.querySelector('.share-switch') && soundPc.connectionState==='connected' && window.audioSender?.track?.readyState==='live' && audioSender.track.enabled");
      assert.doesNotMatch(await a.eval(textOf('.voice-announcer')), /without audio/i);
      const after = await publication(h);
      assert.equal(after.track,before.track); assert.equal(after.generation,before.generation);
      await a.click(liveButton); await a.click(menu+' .danger');
    });
    await a.leave();
  } finally {await b.close();}
}
// rc.8 P8-S: ways into a stream, pop-out outside Focus, streams at one
// best-fit size. NOISE_P8S_SHOTS=<dir> also renders the scenes to PNG.
async function watchingChecks(h) {
  const shots=process.env.NOISE_P8S_SHOTS;
  const b=await launchBrowser({label:'p8s-watching',disableGpu:true,autoSelectDesktop:true,profileRoot:h.profiles}),a=driver(b,h);
  const size=async(width,height)=>{await b.send('Emulation.setDeviceMetricsOverride',{width,height,mobile:false,deviceScaleFactor:1});
    await a.eval("new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(()=>requestAnimationFrame(r))))");};
  const shot=async name=>{ if(!shots) return; const {data}=await b.send('Page.captureScreenshot',{format:'png'});
    (await import('node:fs')).writeFileSync(shots+'/'+name+'.png',Buffer.from(data,'base64')); console.log('shot '+shots+'/'+name+'.png'); };
  const mara=h.members.mara.member_id, row=`#voice-room-${h.channels.lounge} .room-member[data-member-id="${mara}"]`;
  const tile=".media-tile[aria-label='Mara’s stream']";
  try {
    await b.send('Page.addScriptToEvaluateOnNewDocument',{source:`
      Object.defineProperty(Document.prototype,'pictureInPictureEnabled',{configurable:true,get:()=>true});
      window.pipCalls=[];HTMLVideoElement.prototype.requestPictureInPicture=function(){pipCalls.push(this.closest('.media-tile')?.getAttribute('aria-label'));return Promise.resolve({});};`});
    await size(1440,900);
    await b.navigate(h.signInUrl()); await a.joinVoice('lounge');
    await check('P8-S watch from a live person’s row in the voice member list',async()=>{
      await a.waitFor('Watch on the LIVE tag',q(row+' .occupant-live-tag .watch-word'));
      const box=await a.eval(q(row)+'.getBoundingClientRect().toJSON()');
      await b.send('Input.dispatchMouseEvent',{type:'mouseMoved',x:box.x+box.width/2,y:box.y+box.height/2});
      await a.waitFor('Watch shown under the pointer',`getComputedStyle(${q(row+' .watch-word')}).visibility==='visible' && getComputedStyle(${q(row+' .live-word')}).visibility==='hidden'`);
      await shot('p8s-watch-from-sidebar');
      // A real click at the row's centre (it lands on the name): it watches,
      // and opens no profile card.
      const x=box.x+box.width/2,y=box.y+box.height/2;
      assert.ok(await a.eval(`document.elementFromPoint(${x},${y}).closest('.occupant-open')!==null`),'the centre is the name');
      for(const type of ['mousePressed','mouseReleased']) await b.send('Input.dispatchMouseEvent',{type,x,y,button:'left',clickCount:1});
      await a.waitFor('watching Mara',q(tile+' video')+'?.videoWidth>0');
      assert.equal(await a.eval("!!document.querySelector('#member-card')?.matches(':popover-open')"),false,'no profile card');
    });
    await check('P8-S stream audio plays by default when the stream has sound',async()=>{
      await a.waitFor('game audio on',`document.querySelector("${tile} .stream-speaker")?.getAttribute('aria-pressed')==='true' && !!document.querySelector('audio[data-source=game]')`);
      assert.ok(await a.eval(q(tile+' .stream-sound')+'.hidden'),'no Click for sound while it plays');
    });
    await check('P8-S Pop out from a Grid tile (hover control and context menu)',async()=>{
      await a.click('#stage-view-grid'); await a.waitFor('grid tile',q('.voice-stage.is-grid-mode '+tile));
      const pop=tile+' [data-stream-action=pop]';
      assert.notEqual(await a.eval(`getComputedStyle(${q(pop)}).display`),'none');
      const box=await a.eval(q(tile+' .stream-picture')+'.getBoundingClientRect().toJSON()');
      await b.send('Input.dispatchMouseEvent',{type:'mouseMoved',x:box.x+box.width/2,y:box.y+box.height/2});
      await a.waitFor('controls on hover',`getComputedStyle(${q(tile+' .stream-actions')}).opacity==='1'`);
      await a.click(pop); await a.waitFor('popped out',"pipCalls.length===1");
      await a.eval(`(()=>{const v=${q(tile+' video')},r=v.getBoundingClientRect();v.dispatchEvent(new MouseEvent('contextmenu',{bubbles:true,cancelable:true,clientX:r.x+20,clientY:r.y+20}))})()`);
      await a.waitFor('stream menu',"document.querySelector('#context-menu')?.matches(':popover-open') && [...document.querySelectorAll('#context-menu .menu-item')].some(b=>b.textContent==='Pop out')");
      assert.match(await a.eval(textOf('#context-menu')),/Volume.*Mute stream audio.*Fullscreen.*Theater.*Pop out.*Focus.*Stats.*Stop watching/);
      await a.eval("[...document.querySelectorAll('#context-menu .menu-item')].find(b=>b.textContent==='Pop out').click()");
      await a.waitFor('popped out from the menu',"pipCalls.length===2");
    });
    await a.click(liveButton); await a.waitFor('capture sources',"document.querySelectorAll('.capture-source').length===12");
    await a.click('.capture-source[data-id="2"]');
    await a.waitFor('own preview beside the watched stream',q('.voice-stage.stream-duo .sender-tile')+' && '+q('.voice-stage.stream-duo '+tile));
    const layout=()=>a.eval(`(()=>{const box=document.querySelector('.media-tiles').getBoundingClientRect();
      const t=[...document.querySelectorAll('.media-tiles > .media-tile')].map(e=>e.getBoundingClientRect());
      return {fit:document.querySelector('.media-tiles').dataset.fit,aspect:box.width/box.height,t:t.map(r=>[Math.round(r.x),Math.round(r.y),Math.round(r.width),Math.round(r.height)])};})()`);
    await check('P8-S two 16:9 streams stack in a 16:9-ish stage and sit side by side in a very wide one',async()=>{
      // 1440 × 900 leaves a 2.2:1 stage (side by side is larger there);
      // 1280 × 1000 a 16:9-ish one.
      await size(1280,1000); await a.waitFor('stacked',"document.querySelector('.media-tiles').dataset.fit==='1x2'");
      const tall=await layout();
      assert.ok(tall.aspect>1.3 && tall.aspect<2.4,JSON.stringify(tall));
      assert.equal(tall.fit,'1x2',JSON.stringify(tall));
      assert.ok(Math.abs(tall.t[0][0]-tall.t[1][0])<2 && tall.t[1][1]>=tall.t[0][1]+tall.t[0][3],JSON.stringify(tall));
      // Stacked, each picture is wider than half the stage (side by side).
      const half=await a.eval("(document.querySelector('.media-tiles').getBoundingClientRect().width-10)/2");
      assert.ok(tall.t[0][2]>half,JSON.stringify({tall,half}));
      assert.ok(Math.abs(tall.t[0][2]/tall.t[0][3]-16/9)<.03,JSON.stringify(tall));
      await shot('p8s-two-streams-stacked');
      await size(2560,640);
      await a.waitFor('side by side',"document.querySelector('.media-tiles').dataset.fit==='2x1'");
      const wide=await layout();
      assert.ok(Math.abs(wide.t[0][1]-wide.t[1][1])<2,JSON.stringify(wide));
      await shot('p8s-two-streams-wide');
      await size(1440,900);
    });
    await check('P8-S Pop out shows on streams at one size too',async()=>{
      assert.notEqual(await a.eval(`getComputedStyle(${q('.stream-duo '+tile+' [data-stream-action=pop]')}).display`),'none');
    });
    // rc.8 review: streams at one size are the Grid of streams. The switcher
    // says so, Grid keeps them, Focus picks one to lead and Grid goes back;
    // T (Theater) does nothing there, and Grid leaves Theater.
    await check('P8-S streams at one size: switcher, Grid, Focus and T agree, and Grid always gets back',async()=>{
      const sw=()=>a.eval(`[${q('#stage-view-grid')}.getAttribute('aria-pressed'),${q('#stage-view-stream')}.getAttribute('aria-pressed')]`);
      assert.deepEqual(await sw(),['true','false'],'Grid is the layout shown');
      await a.click('#stage-view-grid'); await sleep(200);
      assert.ok(await a.eval(q('.voice-stage.stream-duo')+'!==null'),'Grid keeps them at one size');
      await a.eval(q(tile)+'.focus()'); await a.key('t','KeyT',84); await sleep(300);
      assert.equal(await a.eval(q('.voice-stage.in-theater')),null,'no Theater without its control');
      await a.click('#stage-view-stream'); await a.waitFor('one leads',q('.voice-stage.solo-focus')+' && !'+q('.voice-stage.stream-duo'));
      assert.deepEqual(await sw(),['false','true']);
      await a.eval(q('.media-tile.primary-stream')+'.focus()'); await a.key('t','KeyT',84);
      await a.waitFor('Theater in Focus',q('.voice-stage.in-theater'));
      await a.click('#stage-view-grid'); await a.waitFor('back to one size',q('.voice-stage.stream-duo')+' && !'+q('.voice-stage.in-theater'));
      assert.deepEqual(await sw(),['true','false']);
    });
    await check('P8-S your own preview keeps a strip of other live streams with Watch, and watching does not stop your share',async()=>{
      await a.click(tile+' .stream-stop');
      await a.waitFor('own preview alone',q('.voice-stage.is-stream-focus .sender-tile')+' && !'+q(tile));
      const watch=`.voice-participants .voice-participant[data-member-id="${mara}"] .tile-watch`;
      await a.waitFor('Watch in the strip',q(watch)+'?.checkVisibility()');
      await shot('p8s-own-preview-strip');
      await a.click(watch);
      await a.waitFor('watching beside the share',q(tile+' video')+'?.videoWidth>0 && '+q('.sender-tile'));
      // Watched from Focus: the two at one size are the Grid of streams
      // here too, and T on one does not hide the page around it.
      await a.waitFor('at one size',q('.voice-stage.stream-duo'));
      assert.deepEqual(await a.eval(`[${q('#stage-view-grid')}.getAttribute('aria-pressed'),${q('#stage-view-stream')}.getAttribute('aria-pressed')]`),['true','false']);
      await a.eval(q(tile)+'.focus()'); await a.key('t','KeyT',84); await sleep(300);
      assert.equal(await a.eval(q('.voice-stage.in-theater')),null,'no Theater without its control');
    });
    await a.click(liveButton); await a.click(menu+' .danger'); await a.waitFor('share stopped','!'+q('.sender-tile'));
    assert.deepEqual(b.pageErrors,[]);
    await a.leave();
  } finally { await b.close(); }
}
try {
  await watchingChecks(h);
  await nativeChecks(h);
  await browserChecks(h);
  if (!proofOnly) for(const [width,height] of [[1440,900],[820,560],[390,844]]) {
    const b=await launchBrowser({label:'wp8-'+width,disableGpu:true,autoSelectDesktop:true,profileRoot:h.profiles});
    const a=driver(b,h);
    const fresh=async(scene=null)=>{await a.leave();h.voiceScene=scene;h.fixture.invalidate(h.channels.lounge);await b.navigate('about:blank');await b.navigate(h.signInUrl());await a.ready();};
    try {
      await b.send('Emulation.setDeviceMetricsOverride',{width,height,mobile:false,deviceScaleFactor:1});
      const ref=REFERENCE;
      await fresh('join');
      if (!await a.eval(q('#share-details-on')+'.checked')) await a.eval(q('#share-details-on')+'.click()');
      await goLiveSheet(a);
      assert.equal(await a.eval(q('.source-tabs')+'.querySelectorAll("button").length'),4);
      assert.ok(await a.eval(q('.source-wrap + .picker-link .system-picker')+'.checkVisibility()'));
      await a.waitFor('source picture decoded',q('.capture-source img')+'?.naturalWidth===480');
      assert.ok(await a.eval(q('.share-estimate')+'.checkVisibility()'));
      assert.equal(await a.eval("!!document.querySelector('.stream-sheet input[type=search]')"),false);
      await a.waitFor('projection',textOf('.share-estimate')+"?.includes('per copy')");
      // The fixture only reports AV1 for some viewers. Auto now chooses
      // the compatible H.264 fallback. Check AV1 separately under Custom.
      assert.match(await a.eval(textOf('.share-estimate')), /NVENC Auto · H264.*Mara, Jules and Theo: not reported/);
      assert.match(await a.eval(textOf('.share-estimate')), /Mbps forwarded/);
      // As drawn (mockup:1144): the selected game window's own sound is the default.
      assert.match(await a.eval("(()=>{const s=document.querySelector('.share-opts select');return s.options[s.selectedIndex].text})()"), /^Starfall only$/);
      await a.eval("Promise.all(document.querySelector('.stream-sheet').getAnimations().map(anim=>anim.finished))");
      const geometry=await a.eval(`(()=>{const e=document.querySelector('.stream-sheet'),r=e.getBoundingClientRect();return [e.offsetWidth,r.height,e.scrollWidth,e.clientWidth]})()`);
      assert.ok(Math.abs(geometry[0]-Math.min(ref.width,width-(width<600?12:24)))<=4,JSON.stringify(geometry));
      assert.ok(geometry[1]<=height && geometry[2]<=geometry[3]+1);
      pass(width+' E13–E17, E21 Windows dialog, geometry, thumbnail, pipeline, grants and decoder reports');
      await a.click('.source-tabs button:nth-child(2)');
      assert.equal(await a.eval("document.querySelectorAll('.capture-source').length"),1);
      await a.click('.source-tabs button');
      await a.eval("document.querySelector('.capture-source').focus()");
      await a.key('ArrowRight','ArrowRight',39);
      assert.equal(await a.eval('document.activeElement.dataset.id'),'2');
      if (width===390) {
        for (const selector of ['.stream-sheet .dismiss','.sources-next']) {
          const box=await a.eval(q(selector)+'.getBoundingClientRect().toJSON()');
          assert.ok(box.width>=44 && box.height>=44,JSON.stringify(box));
        }
      }
      await a.eval("document.querySelector('.source-list').scrollLeft = document.querySelector('.source-list').scrollWidth");
      await a.waitFor('end of all sources',q('.sources-next')+'.disabled');
      await a.click('.source-tabs button:nth-child(3)');
      await a.waitFor('filtered carousel can advance', "!document.querySelector('.sources-next').disabled && document.querySelector('.capture-source').getBoundingClientRect().left >= document.querySelector('.source-list').getBoundingClientRect().left - 1");
      await a.click('.source-tabs button');
      await a.click('.sources-next');
      assert.equal(await a.eval(q('.share-quality')+'.hidden'), true, 'W239 hides Quality in the picker');
      assert.equal(await a.eval(q(sheet+' .submit')+'.hidden'), true, 'W239 hides Go live until All PC audio is chosen');
      assert.match(await a.eval(textOf('dialog footer')), /Visible to everyone in Lounge/);
      await a.click('[aria-controls=share-audience]');
      assert.match(await a.eval(q('#share-audience')+'.innerText'), /watch without joining/);
      pass(width+' E18–E20, E22–E23 tabs, grid arrows, one-choice picker and footer');
      await a.key('Escape','Escape',27);
      await a.waitFor('close','!'+q(sheet));
      await a.waitFor('opener focus',"document.activeElement.dataset.action==='share-voice-screen'");
      await a.click(liveButton); await a.waitFor('sources',q('.capture-source'));
      await a.eval("document.querySelector('.capture-source[data-id=\"2\"]').focus()");await a.key('Enter','Enter',13);
      await a.waitFor('publisher',textOf('.sender-tile')+"?.includes('Code editor')");
      assert.match(await a.eval(textOf('.sender-tile')),/You · Code editor/);
      // The chip says "Waiting for viewers" until someone watches, so add the
      // viewers before reading the bitrate.
      await harness.watchFixtureShare(h);
      await a.waitFor('measured upload',q('.sender-chip')+"?.ariaLabel.includes('14.8 Mbps up')");
      await a.waitFor('sender status',textOf('#sl-stream-text')+"?.includes('2 watching')");
      assert.match(await a.eval(textOf('#sl-stream-text')),/2560×1440.*14.8 Mbps up/);
      assert.ok(await a.eval("document.querySelector('.sender-tile video').muted"));
      assert.ok(await a.eval(q('.voice-stage.stream-duo')+' && '+q('.stream-duo .game-label')+'.checkVisibility()'));
      const tiles=await a.eval("[...document.querySelectorAll('.media-tiles .media-tile')].map(e=>{const r=e.getBoundingClientRect();return [r.x,r.y,r.width,r.height]})");
      assert.equal(tiles.length,2);
      // rc.8: side by side or stacked, whichever makes both pictures larger
      // (fitStreams); never overlapping, always 16:9.
      if(width>600) {
        const fit=await a.eval("document.querySelector('.media-tiles').dataset.fit");
        if(fit==='2x1') assert.ok(Math.abs(tiles[0][1]-tiles[1][1])<2,JSON.stringify(tiles));
        else { assert.equal(fit,'1x2'); assert.ok(Math.abs(tiles[0][0]-tiles[1][0])<2 && tiles[1][1]>=tiles[0][1]+tiles[0][3]-1,JSON.stringify(tiles)); }
        assert.ok(Math.abs(tiles[0][2]/tiles[0][3]-16/9)<.04,JSON.stringify(tiles));
      }
      await a.click('.stream-duo .stream-speaker');await a.waitFor('mute',textOf('.game-label')+"==='Listen to game'");
      await a.click('.stream-duo .stream-speaker');
      assert.ok(await a.eval(q('.voice-participants')+'.children.length >= 3'));
      assert.ok(await a.eval(q('.server-rail')+' && '+q('.dockbar')+' && '+q('#voice-chat-toggle')));
      pass(width+' E1–E9, E11–E12, E24 rail, two pictures, sender chip, filmstrip, game audio, dock, statusline and keyboard start');
      await a.click(liveButton);
      await a.waitFor('grant',textOf(menu)+"?.includes('15 of 15 Mbps')");
      const metrics=await a.eval(`(()=>{const m=document.querySelector('.sharing-menu'),s=getComputedStyle(m);return [m.offsetWidth,s.backgroundColor,s.borderRadius,[...m.querySelectorAll('.share-row > span')].map(x=>x.textContent)]})()`);
      assert.deepEqual(metrics,[ref.menuWidth,ref.menuBg,ref.menuRadius,['Stop sharing','Change source…','Quality','Audio','Mute stream audio','Hide preview']]);
      await a.click(menu+' [data-control=vol]');
      await a.eval("const audio=document.querySelector('.share-opts select');audio.value='off';audio.dispatchEvent(new Event('change'))");
      await a.click(sheet+' .submit');await a.waitFor('updated','!'+q('.share-switch'));
      await a.click(liveButton); await a.waitFor('audio off',textOf(menu)+"?.includes('Off')");
      await a.click(menu+' [data-control=chart]'); if(!await a.eval(q('.share-advanced')+'?.checkVisibility()')) await a.click('.share-presets button:last-child'); await a.click('[data-preset=Custom]');
      assert.ok(await a.eval(q('.share-custom select')+'.disabled'));
      assert.ok(await a.eval(q('.share-advanced > label:first-of-type input')+'.disabled'));
      await a.eval("for (const [i,value] of [[2,'120'],[3,'20']]) { const s=document.querySelectorAll('.share-custom select')[i];s.value=value;s.dispatchEvent(new Event('change')) }");
      await a.click(sheet+' .submit');
      await a.waitFor('120 fps',q('.sender-chip')+"?.ariaLabel.includes('120 fps')");
      await a.click(liveButton); await a.click(menu+' [data-control=eye]'); await a.waitFor('hide preview','!'+q('.sender-tile'));
      await a.click(liveButton); await a.click(menu+' [data-control=eye]');await a.waitFor('preview',q('.sender-tile'));
      pass(width+' E10 live quality, audio and preview, menu geometry and colour');
      await a.eval('window.streamScene={delay:500}'); await changeSource(a);
      await a.waitFor('switch announced',textOf('.voice-announcer')+"?.includes('Switching')");
      await a.click('.share-switch button');
      await a.waitFor('cancel announced',textOf('.voice-announcer')+"?.includes('cancelled')");
      await a.waitFor('cancel','!'+q('.share-switch'));
      assert.match(await a.eval(textOf('.sender-name')), /Code editor/);
      await a.eval('window.streamScene={fail:true}'); await changeSource(a); await a.waitFor('failed',q('.share-switch.failed'));
      assert.match(await a.eval(textOf('.share-switch')), /Couldn’t switch to Display 1.*Viewers still see Code editor/);
      await a.eval('streamScene.fail=false');await a.click('.share-switch button');
      await a.waitFor('source swapped',textOf('.sender-name')+"?.includes('Display 1')");
      await a.eval('streamScene.limited=true;streamFixtureLimit()');await a.click('.stream-toast[data-kind=grant] button');
      await a.waitFor('latest limited grant',textOf('[data-grant]')+"?.includes('10 of 20 Mbps · server video budget full')");
      assert.ok(await a.eval("document.activeElement.hasAttribute('data-grant')"));
      await a.key('Escape','Escape',27);await a.key('S','KeyS',83,10);
      await a.waitFor('stop','!'+q('.sender-tile'));
      pass(width+' E28–E30 cancel, failed swap, retry, limit echo, Details and stop shortcut');
      await a.click(liveButton);await a.click(sheet+' .system-picker');
      await a.waitFor('Windows picker fallback',textOf('.sender-name')+"?.includes('Display 1')");
      await a.click(liveButton);await a.click(menu+' .danger');await a.waitFor('share stopped','!'+q('.sender-tile'));
      pass(width+' E15 fallback goes through the Windows picker and stops from Sharing');
      const theo=h.bots[2], toggle=q('#voice-room-'+h.channels.lounge+' [data-action=share-screen]')+".click();document.querySelector('.sharing-menu:popover-open .danger')?.click()";
      await theo.evaluate(toggle);
      await harness.confirmBotShare(theo);
      try {
        await a.click('#stage-view-grid');
        await a.click('.voice-participant[data-member-id="'+h.members.theo.member_id+'"] .tile-watch');
        await a.waitFor('two receivers',"[...document.querySelectorAll('.media-tile video')].filter(v=>v.videoWidth>0).length===2");
        const other=".media-tile[aria-label='Theo’s stream']";
        // rc.8 review: the other stream's sound stays off while the first's
        // plays, and does not come on by itself once that one is muted (on
        // the next presence refresh).
        await a.waitFor('Theo’s sound ready, the first stream’s playing',q(other+'.has-audio')+" && document.querySelectorAll('.stream-speaker[aria-pressed=true]').length===1 && "+q(other+' .stream-speaker')+".getAttribute('aria-pressed')==='false'");
        await a.eval("document.querySelector('.stream-speaker[aria-pressed=true]').click()");
        await a.waitFor('no stream sound',"!document.querySelector('.stream-speaker[aria-pressed=true]') && !document.querySelector('audio[data-source=game]')");
        await a.eval("document.dispatchEvent(new Event('visibilitychange'))"); await sleep(1500);
        assert.equal(await a.eval("document.querySelectorAll('.stream-speaker[aria-pressed=true], audio[data-source=game]').length"),0,'Theo’s sound came on by itself');
        await a.click('#stage-view-grid');
        await a.click(other+' .stream-speaker');
        await a.waitFor('game audio switched',textOf(other+' .game-label')+"==='Game audio on · Mute'");
        assert.equal(await a.eval("document.querySelectorAll('audio[data-source=game]').length"),1);
        assert.equal(await a.eval("document.querySelectorAll('.stream-duo .stream-speaker[aria-pressed=true]').length"),1);
        assert.match(await a.eval(textOf('.media-call')),/Voice connected/);
        await a.eval(q(other)+'.focus()');await a.key('Enter','Enter',13);
        assert.ok(await a.eval(q(other)+".classList.contains('primary-stream')"));
      } finally {await theo.evaluate(toggle);}
      pass(width+' E3–E6 Grid to Focus and one game-audio receiver across two real remote publications');
      for(const scene of ['decode','decode-none','decode-unsupported']) {
        await fresh(scene);await decodeScene(a,scene);
        if(scene==='decode') {
          assert.equal(await a.eval("!!document.querySelector('.decode-state')"),false);
          await a.click('.spec-pill');
          await a.waitFor('quality upgrade',textOf('.stream-stats-overlay button')+"==='Watch in 4K'");
          assert.ok(await a.eval("document.querySelector('.media-tile video').videoWidth>0"));
        } else {
          const copy=await a.eval(textOf('.decode-state'));
          assert.match(copy,/You’re still in Squad up.*Back to #general/);
          if(scene==='decode-none') {
            assert.match(copy,/4K AV1/);
            await a.click('.decode-state .why');
            assert.match(await a.eval(textOf('.decode-state')),/drop frames/);
          }
          assert.doesNotMatch(copy,/Watch at 1080p/);
          if(scene==='decode-none') assert.match(copy,/Watch anyway/); else assert.doesNotMatch(copy,/Watch anyway/);
          if(scene==='decode-unsupported') assert.match(copy,/No AV1 decoder/);
          await a.click('.decode-state .back'); await a.waitFor('origin',textOf('#channel-name')+"==='general'");
        }
      }
      pass(width+' E25–E27 heavy, real lighter receiver, missing rendition, unsupported codec, Back');
      await fresh();await a.eval("navigator.mediaDevices.getUserMedia=async()=>{throw new DOMException('Denied','NotAllowedError')}");
      await a.openChannel('lounge');await a.eval("document.querySelector('[data-action=confirm-voice], .join-actions button:last-child')?.click()");await a.click('.call-state [data-action=mic-help]');
      assert.equal(await a.eval("!!document.querySelector('.stream-toast[data-kind=mic]')"), false);
      assert.match(await a.eval(textOf('.mic-help')),/Allow microphone access/);
      assert.deepEqual(b.pageErrors,[]);
      pass(width+' E31 mic blocked, Help opens inline guidance, no page errors');
      await a.leave();
    } finally {await b.close();}
  }
} finally {await h.close();}
const stock=await startDevUi({binary,port:0,seed:'empty',voice:false,sessionFile:false,log:()=>{},env:{NOISE_VOICE_PREVIEW:'0',NOISE_STREAMING_V1:'0'}});
try {
  for (const [width,height] of [[1440,900],[820,560],[390,844]]) {
    const b=await launchBrowser({label:'wp8-stock-'+width,disableGpu:true,autoSelectDesktop:true,profileRoot:stock.profiles});
    const a=driver(b,stock);
    try {
      await b.send('Emulation.setDeviceMetricsOverride',{width,height,mobile:false,deviceScaleFactor:1});
      await b.send('Page.addScriptToEvaluateOnNewDocument',{source:`if (navigator.mediaDevices) {
        window.captureRequests=0; window.streamingCalls=0;
        const capture=navigator.mediaDevices.getDisplayMedia.bind(navigator.mediaDevices);
        navigator.mediaDevices.getDisplayMedia=(opts)=>{captureRequests++;return capture(opts)};
        const request=window.fetch;window.fetch=function(u,o){if(o?.body?.includes?.('"area":"streaming"')) streamingCalls++;return request.call(this,u,o);};
      }`});
      await b.navigate(stock.signInUrl());
      await a.click('#voice-room-'+stock.channels.voice+' .voice-channel');
      await a.eval("document.querySelector('[data-action=listen-only]')?.click() || (document.querySelector('.join-options button:nth-child(2)')?.click(), document.querySelector('.join-actions button:last-child')?.click())");
      if (width===390) {
        await a.waitFor('Go live ready',q(liveButton)+' && !'+q(liveButton)+'.disabled');
        await check('R2 stock phone Go live touch target',()=>tap(b,liveButton));
        if (failures.includes('R2 stock phone Go live touch target')) continue;
      } else if (proofOnly) continue;
      else await a.click(liveButton);
      // W239: browser capture goes live straight after the picker unless the
      // browser included wider monitor audio, in which case the warning sheet asks first.
      await a.waitFor('capture started', 'captureRequests===1');
      await a.waitFor('live or wider-sound sheet', q('.sender-tile video') + '?.videoWidth>0 || !!' + q(sheet));
      if (await a.eval('!!' + q(sheet))) {
        assert.ok(await a.eval('!!' + q(sheet + ' .share-audio.all-audio')), 'sheet only opens for wider screen sound');
        assert.equal(await a.eval(q(sheet + ' .share-quality') + '.hidden'), true);
        await a.click(sheet + ' .submit');
      }
      await a.waitFor('real browser sender',q('.sender-tile video')+'?.videoWidth>0');
      assert.equal(await a.eval('captureRequests'),1);
      await a.waitFor('live summary',q('.stream-toast[data-kind="share-live"]'));
      const publication=async()=>(await stock.api('jamie','presence',{channel:stock.channels.voice})).tracks.find(t=>t.kind==='video' && t.rendition_of==null);
      const old=await publication(); assert.ok(old);
      await a.click(liveButton);await a.click(menu+' [data-control=chart]');
      if(!await a.eval(q('.share-advanced')+'?.checkVisibility()')) await a.click('.share-presets button:last-child'); await a.click('[data-preset=Custom]'); assert.ok(await a.eval(q('.share-custom label:last-child select')+'.disabled'));
      await a.click(sheet+' .cancel');
      await a.click(liveButton);await a.click(menu+' [data-control=win]');
      await a.waitFor('second capture started', 'captureRequests===2');
      await a.waitFor('replacement or wider-sound sheet', "!document.querySelector('.share-switch') || !!" + q(sheet));
      if (await a.eval('!!' + q(sheet))) await a.click(sheet + ' .submit');
      await a.waitFor('replaced fake display',"captureRequests===2 && !document.querySelector('.share-switch')");
      const next=await publication();assert.equal(next.track,old.track);assert.equal(next.generation,old.generation);
      await a.click(liveButton);await a.click(menu+' .danger');
      await a.waitFor('stock stop','!'+q('.sender-tile'));
      assert.equal(await a.eval('streamingCalls'),0);
      if (width===1440) {
        await check('R3 4K60 mid-share reset and hysteresis', async () => {
          await b.evaluate(`(async () => {
            const { ScreenShare, step4k60Gate: decide, begin4k60Transition, commit4k60Gate } = await import('/client/screen-share.mjs');
            function step4k60Gate(state, sample) {
              const fps = decide(state, sample);
              if (fps !== null) {
                const operation = begin4k60Transition(state, fps, sample.now);
                if (!commit4k60Gate(state, operation, sample.now)) throw Error('failed to commit fps change');
              }
              return fps;
            }
            const applied = [];
            let currentParams = { encodings: [{ maxBitrate: 30_000_000, maxFramerate: 60 }], degradationPreference: 'maintain-resolution' };
            const fakeTrack = {
              kind: 'video',
              readyState: 'live',
              label: 'Display 1',
              contentHint: '',
              applyConstraints: async (c) => { applied.push(c.frameRate?.max ?? c.frameRate?.ideal ?? c.frameRate); },
              getSettings: () => ({ height: 2160, displaySurface: 'monitor' }),
            };
            const fakeSender = {
              track: fakeTrack,
              getParameters: () => structuredClone(currentParams),
              setParameters: async (p) => { currentParams = structuredClone(p); },
            };
            const cancel = new AbortController();
            const share = new ScreenShare({ host: async () => ({ tracks: [] }), cancel });
            share.room = () => ({ streaming: false });
            share.memberId = () => 1;
            share.draw = () => {};
            const active = {
              channel: 1,
              track: 11,
              hw4k60: true,
              want4k60: true,
              promoted4k60: true,
              title: 'Display 1',
              options: { preset: 'Sharp', resolution: 2160, fps: 60, bitrate: 30, codec: 'h264', audioMode: 'off', maintainFps: false },
              peer: { pc: { getSenders: () => [fakeSender] } },
              stream: { getAudioTracks: () => [], getTracks: () => [fakeTrack] },
            };
            share.active = active;

            // 1) Promoted 4K60 -> Smooth 1440p120 must reset 4K60 state and keep 120 fps.
            await share.changeBrowser(active, {
              preset: 'Smooth', resolution: 1440, fps: 120, bitrate: 24, codec: 'h264', audioMode: 'off', maintainFps: true,
            }, 'quality', {}, { disabled: false });
            if (active.want4k60 !== false || active.promoted4k60 !== false) throw Error('4K60 state not reset on 1440p120 switch');
            if (currentParams.encodings[0].maxFramerate !== 120) throw Error('expected 120 fps, got ' + currentParams.encodings[0].maxFramerate);
            if (step4k60Gate(active, { bwe: 30_000_000, rawLimit: null, now: 1000 }) !== null) throw Error('1440p120 should not be touched by 4K60 gate');

            // 2) 1440p120 -> Sharp 4K60 (with HW encode) must start at 4K30 until BWE proves >= 24 Mbps.
            await share.changeBrowser(active, {
              preset: 'Sharp', resolution: 2160, fps: 60, bitrate: 30, codec: 'h264', audioMode: 'off', maintainFps: false,
            }, 'quality', {}, { disabled: false });
            if (active.want4k60 !== true || active.promoted4k60 !== false) throw Error('expected want4k60=true, promoted4k60=false on 1440p->4K60');
            if (currentParams.encodings[0].maxFramerate !== 30) throw Error('expected 4K30 start, got ' + currentParams.encodings[0].maxFramerate);

            // 3) Hysteresis: no promote below 24 Mbps; promote at >= 24 Mbps; >= 10 s before demote;
            //    >= 10 s hold-off before re-promote, doubling to 20 s after a second demotion.
            if (step4k60Gate(active, { bwe: 20_000_000, rawLimit: null, now: 1_000 }) !== null) throw Error('promoted below 24 Mbps');
            if (step4k60Gate(active, { bwe: 26_000_000, rawLimit: null, now: 2_000 }) !== 60) throw Error('did not promote at 26 Mbps');
            if (step4k60Gate(active, { bwe: 12_000_000, rawLimit: null, now: 4_000 }) !== null) throw Error('demoted on 1st low tick');
            if (step4k60Gate(active, { bwe: 12_000_000, rawLimit: null, now: 6_000 }) !== null) throw Error('demoted on 2nd low tick');
            if (step4k60Gate(active, { bwe: 12_000_000, rawLimit: null, now: 8_000 }) !== null) throw Error('demoted before 10 s hysteresis');
            if (step4k60Gate(active, { bwe: 12_000_000, rawLimit: null, now: 12_000 }) !== 30) throw Error('did not demote after 10 s hysteresis');
            if (step4k60Gate(active, { bwe: 28_000_000, rawLimit: null, now: 18_000 }) !== null) throw Error('re-promoted before 10 s hold-off');
            if (step4k60Gate(active, { bwe: 28_000_000, rawLimit: null, now: 22_000 }) !== 60) throw Error('did not re-promote after 10 s hold-off');
            step4k60Gate(active, { bwe: 12_000_000, rawLimit: null, now: 26_000 });
            step4k60Gate(active, { bwe: 12_000_000, rawLimit: null, now: 28_000 });
            if (step4k60Gate(active, { bwe: 12_000_000, rawLimit: null, now: 32_000 }) !== 30) throw Error('did not demote 2nd time');
            if (step4k60Gate(active, { bwe: 28_000_000, rawLimit: null, now: 45_000 }) !== null) throw Error('re-promoted before doubled 20 s hold-off');
            if (step4k60Gate(active, { bwe: 28_000_000, rawLimit: null, now: 52_000 }) !== 60) throw Error('did not re-promote after 20 s hold-off');
          })()`);
        });
      }
      assert.deepEqual(b.pageErrors,[]);
      pass(width+' stock host, immediate fake display capture, real sender, zero unsupported requests');
    } finally {
      // The next viewport uses this same member. Release the voice lease
      // before closing, including when a touch check exits the case early.
      try { await a.leave(); } finally { await b.close(); }
    }
  }
} finally {await stock.close();}
if (failures.length) throw Error(failures.join(', '));
console.log(checks+'/'+checks+' streaming groups passed');
