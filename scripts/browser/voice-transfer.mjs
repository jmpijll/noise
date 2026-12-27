// Two isolated profiles, synthetic audio, Windows bridge, real host and WebRTC.
// --shared-session uses the same bearer token with separate page client IDs.
import assert from 'node:assert/strict';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { launchBrowser } from './cdp.mjs';
import { click, poller, q, wait } from './util.mjs';

const { waitFor, until } = poller(50, 12000);
const arg = process.argv.indexOf('--binary');
installCleanup();
const h = await startDevUi({ port:0, seed:'demo', preview:'host', voice:false,
  sessionFile:false, binary:arg > 0 ? process.argv[arg + 1] : undefined, log:() => {} });
const pages = [];
const banner = q('#voice-transfer') + '.checkVisibility()';
const call = q('.media-call') + '?.textContent';
const size = (b,width,height) => b.send('Emulation.setDeviceMetricsOverride',
  { width, height, deviceScaleFactor:1, mobile:false });
const setup = `
  window.mics = 0;
  window.tones = [];
  window.entrances = [];
  const oscillator = AudioContext.prototype.createOscillator;
  AudioContext.prototype.createOscillator = function() {
    const osc = oscillator.call(this);
    const set = osc.frequency.setValueAtTime.bind(osc.frequency);
    osc.frequency.setValueAtTime = (f,t) => { tones.push(f); return set(f,t); };
    return osc;
  };
  const makeInput = AudioContext.prototype.createMediaStreamSource;
  AudioContext.prototype.createMediaStreamSource = function (stream) {
    if (stream === window.testMic) window.micContext = this;
    return makeInput.call(this, stream);
  };
  window.trace = [];
  const original = window.fetch;
  window.fetch = async (...args) => {
    if (args[0] === '/client/version.json' && window.offerUpdate) {
      window.versionRequest = [args[1].cache,args[1].credentials];
      const data = {build:window.nextBuild || 'fedcba9876543210',windows:window.nextWindows || '2.0.0-rc.11'};
      const response = Response.json(data);
      // Wait until the body is consumed before triggering another version check.
      const read = response.json.bind(response);
      response.json = async () => {
        const version = await read();
        window.checkedVersion = true;
        return version;
      };
      return response;
    }
    let command;
    try { command = JSON.parse(args[1]?.body).request.command; } catch {}
    if (command?.voice?.transfer_from && sessionStorage.getItem('holdTransfer')) {
      sessionStorage.removeItem('holdTransfer');
      await new Promise(resolve => { window.releaseTransfer = resolve; });
    }
    if (window.holdRenewal && command?.voice?.renew) {
      window.holdRenewal = false;
      await new Promise(resolve => { window.releaseRenewal = resolve; });
    }
    const res = await original(...args);
    if (command?.op === 'play' && command.clip_id) window.entrances.push((await res.clone().json()).ok);
    if (command?.op === 'online_members') {
      const r = (await res.clone().json()).result;
      window.trace.push([command.voice?.mode, r?.voice_elsewhere?.mode, r?.superseded]);
    }
    return res;
  };
  Object.defineProperty(navigator.mediaDevices, 'getUserMedia', { value: async () => {
    ++window.mics;
    if (window.denyMic) throw new DOMException('Denied','NotAllowedError');
    const c = new AudioContext(), o = c.createOscillator(), d = c.createMediaStreamDestination();
    o.connect(d); o.start(); window.testMic = d.stream; return d.stream;
  }});
`;
const windows = `
  window.__noiseDesktop = { platform:'windows',
    getState:async () => ({version:'2.0.0-rc.11', servers:[], openServers:[]}), reportUnread:() => {}, voiceKey:() => {},
    invoke:async cmd => cmd === 'captionStyle' ? {custom:true} : true };
`;
const joinButton = '#voice-room-' + h.channels.lounge + ' [data-action=join-voice]';
async function open(label, token, desktop) {
  const b = await launchBrowser({ label, disableGpu:true, headless:true });
  pages.push(b);
  await size(b,1240,800);
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: setup + (desktop ? windows : '') });
  await b.navigate(h.signInUrl().replace(h.members.jamie.token, token));
  await waitFor(b, 'signed in', '!!' + q(joinButton));
  if (desktop) await waitFor(b, 'custom caption', "document.body.dataset.chrome === 'custom'");
  return b;
}
async function owner(a,b,mode) {
  await waitFor(a, mode, `${call}?.includes("${mode}") && !${banner}`);
  await waitFor(b, 'other device has the call prompt', `!${call} && ${banner} && ${q('#voice-transfer-room')}.textContent === 'Lounge'`);
}
async function layout(b,width,height) {
  await size(b,width,height);
  await b.evaluate('new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done(true))))');
  const metrics = await b.evaluate(`(() => {
    const rect = id => document.getElementById(id).getBoundingClientRect();
    const bar = rect('voice-transfer'), btn = rect('takeover-btn'), head = rect('channel-head');
    const stage = rect('stage-split'), people = rect('people');
    return { top:bar.top, header:head.bottom, right:btn.right, width:btn.width,
      column: Math.abs(bar.left-stage.left) < 1 && Math.abs(bar.right-stage.right) < 1,
      roster: people.width > 0 && people.left < innerWidth ? people.left - bar.right : null,
      overflow:document.getElementById('voice-transfer').scrollWidth - bar.width };
  })()`);
  assert.ok(metrics.top >= metrics.header && metrics.width > 0 && metrics.right <= width && metrics.overflow <= 1, JSON.stringify(metrics));
  assert.ok(metrics.column && (metrics.roster === null || metrics.roster >= -1), JSON.stringify(metrics));
  console.log('caption clear', width, metrics);
}
try {
  const login = process.argv.includes('--shared-session') ? h.members.jamie
    : await h.api(null, 'account', { op:'sign_in', username:'jamie', password:h.password });
  if (process.argv.includes('--cues')) {
    const {clip_id} = await h.api('jamie','account',{op:'begin_soundboard_upload',name:'Test entrance',emoji:'🔈',duration_ms:1000,volume:100});
    const packet = Buffer.from([3,0,0xf8,0xff,0xfe]);
    await h.api('jamie','account',{op:'upload_soundboard_chunk',clip_id,chunk_index:0,data_b64:Buffer.concat(Array(50).fill(packet)).toString('base64')});
    await h.api('jamie','account',{op:'commit_soundboard_upload',clip_id,frame_count:50,duration_ms:1000});
  }
  const a = await open('transfer-win', h.members.jamie.token, true);
  const b = await open('transfer-web', login.token, false);
  for (const page of pages) assert.equal(await page.evaluate(banner), false);
  console.log('idle sessions have no banner');
  async function checkRoster(listen) {
    await until('one voice owner, expected microphone count', async () => {
      const room = await h.api('jamie','presence',{channel:h.channels.lounge});
      const mine = id => id === h.members.jamie.member_id;
      return room.voice_members.filter(mine).length === 1 &&
        room.tracks.filter(t => mine(t.member_id) && t.audio_kind === 'microphone').length === (listen ? 0 : 1);
    });
  }
  if (process.argv.includes('--cues')) {
    const reload = "document.querySelector('#update-reload')";
    await click(a, '#open-settings');
    await waitFor(a, 'settings', "document.querySelector('#settings-editor').open");
    await click(a, '.settings-pages [data-page=notif]');
    await click(a, '.cue-list summary');
    await waitFor(a, 'sound controls', "document.querySelector('#cue-memberJoin').offsetWidth");
    assert.equal(await a.evaluate("document.querySelector('#cue-press').checked"),false);
    await a.evaluate("const menu=document.querySelector('#entrance-sound');menu.selectedIndex=1;menu.dispatchEvent(new Event('change'));void 0");
    assert.ok(await a.evaluate("[...document.querySelectorAll('#voice-cues input, #interaction-cues input, #prefs-sounds, #cue-volume, #entrance-sound')].every(e=>e.getAttribute('aria-describedby')?.includes('scope-notif'))"));
    await click(a,'#cue-memberJoin');
    await click(a,'#voice-cues button');
    await waitFor(a, 'preview even when disabled', 'tones.includes(659.25)');
    await a.evaluate("document.querySelector('#settings-editor').close(); tones.length=0; void 0");
    const presence = async(on) => {
      await h.api('theo','account',{op:'online_members',client_id:'cue-listener',voice_channel:on?h.channels.lounge:null, takeover:false,voice:on?{mode:'listen'}:null});
      await a.evaluate("window.dispatchEvent(new Event('noise:refresh')); void 0");
    };
    for (const kind of ['mic','listen','muted','race','deafened']) {
      await a.evaluate(`localStorage.setItem('noise.voice.join.v1', ${JSON.stringify(kind === 'listen' ? 'listen' : 'mic')})`);
      await click(a, joinButton);
      const mode = kind === 'listen' ? 'Listening' : 'Voice connected';
      await owner(a,b,mode);
      if (kind === 'muted') await click(a,'[data-action=mute-mic]');
      if (kind === 'deafened') await click(a, '#me-deafen');
      await checkRoster(kind === 'listen');
      await waitFor(a,'one authorised entrance','entrances.length === 1');
      assert.deepEqual(await a.evaluate('entrances'), [true]);
      if (kind === 'mic') {
        await wait(650);
        await a.evaluate("tones.length=0;void 0");
        await presence(true);
        await waitFor(a,'listener in room', "document.querySelector('#voice-room-"+h.channels.lounge+"').textContent.toLowerCase().includes('theo')");
        assert.deepEqual(await a.evaluate('tones'),[]);
        await presence(false);
        await waitFor(a,'listener departure', "tones.includes(440)");
        assert.deepEqual(await a.evaluate('tones'),[659.25,440]);
        await a.evaluate("document.querySelector('#cue-memberJoin').click();tones.length=0;void 0");
        await presence(true);
        await waitFor(a, 'listener joined', 'tones.includes(440)');
        await presence(true);
        await wait(600);
        assert.deepEqual(await a.evaluate('tones'),[440,659.25]);
        await presence(false);
        console.log('PASS individual toggle, preview, listener join/leave and duplicate refresh');
      }
      await a.evaluate("window.offerUpdate=true; window.nextWindows='2.0.0-rc.12'; window.dispatchEvent(new Event('online')); void 0");
      await waitFor(a,'rejoin update',reload+"?.offsetWidth && "+reload+".textContent.includes('rejoin')");
      assert.equal(await a.evaluate("!!document.querySelector('#update-windows')?.offsetWidth"),false);
      if (kind === 'race') await a.evaluate("sessionStorage.setItem('holdTransfer','1')");
      await click(a, '#update-reload');
      await waitFor(a,'new document', "!window.offerUpdate && !!"+q(joinButton));
      if (kind === 'race') {
        await waitFor(a,'reload claim pending','!!window.releaseTransfer');
        await click(b,'#takeover-btn');
        await waitFor(b,'other device took voice',call+'?.includes("Voice connected")');
        await a.evaluate('window.releaseTransfer(); void 0');
        await owner(b,a,mode);
        await checkRoster(false);
        assert.ok(await a.evaluate('testMic.getAudioTracks().every(t=>t.readyState==="ended")'));
        await click(b,'[data-action=leave-voice]');
        for (const page of pages) await waitFor(page,'left after transfer',`!${call} && !${banner}`);
        console.log('PASS another device taking voice beats a delayed reload');
        continue;
      }
      await owner(a,b,mode);
      await checkRoster(kind==='listen');
      assert.equal(await a.evaluate('mics'),kind==='listen'?0:1);
      assert.deepEqual(await a.evaluate('entrances'), []);
      if (kind === 'muted' || kind === 'deafened') assert.ok(await a.evaluate('!testMic.getAudioTracks()[0].enabled'));
      if (kind === 'deafened') assert.equal(await a.evaluate("document.querySelector('#me-deafen').getAttribute('aria-pressed')"),'true');
      assert.equal(await a.evaluate("sessionStorage.getItem('noise.voice.update.v1')"),null);
      assert.equal(await a.evaluate("document.querySelector('#cue-memberJoin').checked"),true);
      console.log('PASS rejoined after update',kind);
      await click(a, '[data-action=leave-voice]');
      for (const page of pages) await waitFor(page,'left after reload',`!${call} && !${banner}`);
    }
  } else {
  const mics = () => Promise.all(pages.map(p => p.evaluate('mics')));
  for (const listen of [false,true]) {
    const mode = listen ? 'Listening' : 'Voice connected';
    if (!listen) {
      await click(b, joinButton);
      await waitFor(b, 'first-time join card', '!!' + q('.join-prompt.join-first'));
      await click(b, '.join-prompt [data-action=confirm-voice]');
    } else {
      await b.evaluate("localStorage.setItem('noise.voice.join.v1', 'listen')");
      await click(b, joinButton);
    }
    await owner(b,a,mode);
    if (listen) {
      await a.evaluate("window.dispatchEvent(new Event('online')); void 0");
      // A Join while the call is still held elsewhere was never in the room.
      // Clear what the earlier hand-over, a real leave, still shows.
      await a.evaluate(`document.querySelectorAll('#channel-description, #room-media > :is(.media-notice,.voice-announcer)').forEach(x => { x.textContent = ''; });
        window.said = []; new MutationObserver(() => said.push(...[...document.querySelectorAll('.media-notice,.voice-announcer')].map(x => x.textContent)))
        .observe(document.body, { subtree:true, childList:true, characterData:true });
        localStorage.setItem('noise.voice.join.v1', 'listen'); void 0`);
      await click(a, joinButton);
      await waitFor(a, 'refused join', `${q('#channel-description')}.textContent === 'Voice is on another device.'`);
      await owner(b,a,mode);
      assert.equal(await a.evaluate('said.some(x => x.startsWith("Left"))'), false, 'a refused join says Left Lounge');
      console.log('PASS a join refused by another device does not say Left');
    }
    if (!listen) {
      const count = await mics();
      await b.evaluate("micContext.suspend().then(() => { document.dispatchEvent(new Event('visibilitychange')); })");
      await waitFor(b, 'mic graph resumed after an interruption', "micContext.state === 'running'");
      assert.deepEqual(await mics(), count);
      await a.send('Page.reload', {});
      await owner(b,a,mode);
      await a.evaluate("window.offerUpdate=true; window.dispatchEvent(new Event('online')); void 0");
      await waitFor(a, 'version checked during remote voice', 'window.checkedVersion === true');
      await wait(100);
      assert.equal(await a.evaluate("!!document.querySelector('#update-reload')?.offsetWidth"),false);
      for (const [w,h] of [[1240,800],[820,560],[390,844],[1240,800]]) await layout(a,w,h);
      for (const page of pages) await click(page, `#channels button[data-id="${h.channels.general}"]`);
      await layout(a,1440,900);
      assert.ok(await a.evaluate("document.getElementById('people').offsetWidth > 0"));
      for (const theme of ['dark','light','nord','midnight','ember','lagoon','rose','contrast','paper']) {
        await a.evaluate("document.body.dataset.theme=" + JSON.stringify(theme));
        await wait(250);
        const colors = await a.evaluate(`(() => {
          const bar = getComputedStyle(document.getElementById('voice-transfer'));
          const button = getComputedStyle(document.getElementById('takeover-btn'));
          const ctx = document.createElement('canvas').getContext('2d');
          const rgb = color => { ctx.fillStyle = color; ctx.fillRect(0,0,1,1); return [...ctx.getImageData(0,0,1,1).data].slice(0,3); };
          return [bar.color,bar.backgroundColor,button.color,button.backgroundColor,bar.borderInlineStartColor].map(rgb);
        })()`);
        const light = rgb => rgb.map(x => x/255).map(v => v<=.04045 ? v/12.92 : ((v+.055)/1.055)**2.4)
          .reduce((n,x,i) => n + x*[.2126,.7152,.0722][i], .05);
        const ratio = (x,y) => Math.max(light(x)/light(y),light(y)/light(x));
        const [text,bg,label,fill,[r,g,blue]] = colors;
        assert.ok(r > g && r > blue && ratio(text,bg) >= 4.5 && ratio(label,fill) >= 4.5, theme + JSON.stringify(colors));
      }
      console.log('Transfer colors and contrast passed on nine themes');
      await h.api('theo','history',{ op:'send_message', channel_id:h.channels.general,
        client_message_id:'transfer-chat-1', body:'Live on both devices', upload_ids:[] });
      for (const page of pages) await waitFor(page,'chat during voice', `${q('#feed')}.textContent.includes('Live on both devices')`);
      await a.evaluate('window.denyMic = true');
      await click(a, '#takeover-btn');
      await waitFor(a, 'failed mic does not move call', 'mics > 0 && ' + banner);
      await owner(b,a,mode);
      await a.evaluate('window.denyMic = false');
      await b.evaluate("window.holdRenewal = true; window.dispatchEvent(new Event('noise:refresh')); void 0");
      await waitFor(b, 'captured an old heartbeat', '!!window.releaseRenewal');
    }
    const before = await mics();
    for (const [to,from] of [[a,b],[b,a]]) {
      await click(to, '#takeover-btn');
      if (!listen && to === a) {
        await waitFor(a, 'connected before stale heartbeat arrives', `${call}?.includes("Voice connected")`);
        await b.evaluate('window.releaseRenewal(); void 0');
      }
      await owner(to,from,mode);
      await checkRoster(listen);
      if (!listen && to === a) {
        await click(a, '[data-action=mute-mic]');
        await waitFor(b, 'muted transfer offered', `${q('#takeover-btn')}.title.includes('muted')`);
        await a.evaluate("micContext.suspend().then(() => { document.dispatchEvent(new Event('visibilitychange')); })");
        await wait(150);
        assert.ok(await a.evaluate("micContext.state === 'suspended' && !testMic.getAudioTracks()[0].enabled"));
      }
      if (!listen && to === b) {
        await waitFor(b, 'still muted after transfer', `${q('[data-action=mute-mic]')}.getAttribute('aria-pressed') === 'true'`);
      }
      for (const page of pages) await page.evaluate("document.dispatchEvent(new Event('visibilitychange')); window.dispatchEvent(new Event('noise:refresh')); void 0");
      // Keep one return transfer up through the 20-second periodic renewal.
      await wait(!listen && to === b ? 21000 : 1200);
      await owner(to,from,mode);
      console.log(mode, 'handoff stable', to === a ? 'web to Windows' : 'Windows to web');
    }
    if (listen) assert.deepEqual(await mics(), before);
    await checkRoster(listen);
    await click(b, '[data-action=leave-voice]');
    for (const page of pages) await waitFor(page, 'leave clears transfer', `!${call} && !${banner}`);
    await waitFor(a, 'idle server update visible', "!!document.querySelector('#update-reload')?.offsetWidth");
    assert.equal(await a.evaluate("!!document.querySelector('#update-windows')?.offsetWidth"), false);
    console.log('left, both idle, reload offered');
    if (!listen) {
      await click(a, '#update-later');
      await waitFor(a, 'closed before next call', "!document.querySelector('#update-banner').open");
      await a.evaluate("window.nextBuild='abcdef1234567890'; void 0");
    }
  }
  assert.deepEqual(await a.evaluate('window.versionRequest'), ['no-store','omit']);
  const showing = id => '!!document.querySelector("#update-' + id + '")?.offsetWidth';
  await click(a, '#update-later');
  await a.evaluate("window.checkedVersion=false; window.dispatchEvent(new Event('online')); void 0");
  await waitFor(a, 'same build checked', 'window.checkedVersion');
  assert.equal(await a.evaluate(showing('reload')), false);
  await click(a, '#open-settings');
  await waitFor(a,'settings before Windows offer', "document.querySelector('#settings-editor').open");
  await a.evaluate(`
    window.checkedVersion = false;
    window.nextBuild = document.querySelector('meta[name=noise-build]').content;
    window.nextWindows = '2.0.0-rc.12';
    window.installs = [];
    window.__noiseDesktop.checkUpdates = async () => ({ source:'github', latest:window.nextWindows, canInstall:true });
    window.__noiseDesktop.prepareUpdate = async v => {
      if (!window.approve) return false;
      if (window.stall) await new Promise(resolve => { window.complete = resolve; });
      return true;
    };
    window.__noiseDesktop.installUpdate = async v => { window.installs.push(v); return true; };
    window.dispatchEvent(new Event('online')); void 0`);
  await waitFor(a,'Windows release checked', 'window.checkedVersion');
  assert.equal(await a.evaluate(showing('windows')), false, 'do not cover an existing dialog');
  await a.evaluate("document.querySelector('#settings-editor').close()");
  await waitFor(a,'new Windows release', showing('windows'));
  assert.equal(await a.evaluate(showing('reload')), false);
  for (const [w,h] of [[320,568],[844,390],[1240,800]]) {
    await size(a,w,h);
    await a.evaluate('new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done(true))))');
    const card = await a.evaluate(`(() => {
      const dialog = document.querySelector('#update-banner');
      const r = dialog.getBoundingClientRect();
      return { modal: dialog.matches(':modal'), blur: getComputedStyle(dialog,'::backdrop').backdropFilter,
        centered: Math.abs(r.left+r.right-innerWidth)<2 && Math.abs(r.top+r.bottom-innerHeight)<2,
        fits: r.left>=0 && r.top>=0 && dialog.scrollWidth<=dialog.clientWidth && dialog.scrollHeight<=dialog.clientHeight,
        later: document.querySelector('#update-later').textContent, skip: document.querySelector('#update-skip').textContent };
    })()`);
    assert.ok(card.modal && card.centered && card.fits && card.blur.includes('blur(') && card.later === 'Later' && card.skip === 'Skip this version', JSON.stringify(card));
  }
  for (const type of ['keyDown','keyUp']) await a.send('Input.dispatchKeyEvent', {type,key:'Escape',code:'Escape',windowsVirtualKeyCode:27});
  await waitFor(a,'Escape defers update', "!document.querySelector('#update-banner').open");
  assert.equal(await a.evaluate("localStorage.getItem('noise.update.skippedWindows.v1')"), null);
  assert.equal(await a.evaluate("document.querySelector('[data-page=desktop] .update-dot').hidden"), false);
  await click(a, '#open-settings');
  await click(a, '[data-page=desktop]');
  await click(a, '[data-settings=desktop] .review-update');
  await click(a, '#update-skip');
  assert.equal(await a.evaluate("localStorage.getItem('noise.update.skippedWindows.v1')"), '2.0.0-rc.12');
  await click(a, '#settings-close');
  await a.evaluate("window.checkedVersion=false; window.dispatchEvent(new Event('online')); void 0");
  await waitFor(a,'skipped version checked', 'window.checkedVersion');
  assert.equal(await a.evaluate(showing('windows')),false);
  assert.deepEqual(await a.evaluate('installs'), []);
  await a.evaluate("window.nextWindows='2.0.0-rc.13'; window.dispatchEvent(new Event('online')); void 0");
  await waitFor(a,'newer Windows version offered after Skip',showing('windows'));
  await click(a,'#update-windows');
  await waitFor(a,'native cancellation', "document.querySelector('#update-banner').textContent.includes('cancelled')");
  assert.deepEqual(await a.evaluate('installs'), []);
  await a.evaluate('window.approve = window.stall = true');
  await click(a,'#update-windows');
  await waitFor(a,'awaiting package', '!!window.complete');
  const activity = voice => a.evaluate("window.dispatchEvent(new CustomEvent('noise-desktop-servers',{detail:{openServers:[{voice:" + voice + "}]}})); void 0");
  await activity(true);
  await a.evaluate('window.complete(); window.stall = false');
  await wait(100);
  assert.equal(await a.evaluate(showing('windows')), false);
  assert.deepEqual(await a.evaluate('installs'), []);
  await activity(false);
  await click(a,'#update-windows');
  await waitFor(a,'one upgrade requested','installs.length===1');
  assert.deepEqual(await a.evaluate('installs'), ['2.0.0-rc.13']);
  await a.evaluate("window.nextWindows='2.0.0-rc.9'; window.nextBuild='1234567890abcdef'; window.dispatchEvent(new Event('online')); void 0");
  await waitFor(a,'older server only offers reload',showing('reload'));
  assert.equal(await a.evaluate(showing('windows')),false);
  await click(a, '#update-reload');
  await waitFor(a,'signed back in after Windows reload','!window.offerUpdate && !!' + q(joinButton));
  console.log('Windows bridge mock passed modal layout, blur, idle checks, cancellation, Skip, version ordering and reload');
  }
} catch (error) {
  for (const b of pages) console.error(await b.evaluate(`({call:${call}, banner:${banner}, notice:${q('#notice')}?.textContent, mics:window.mics, trace:window.trace.slice(-15), description:${q('#channel-description')}?.textContent})`).catch(() => null));
  throw error;
} finally {
  for (const b of pages) await b.close().catch(() => {});
  await h.close();
}
