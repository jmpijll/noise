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
  const makeInput = AudioContext.prototype.createMediaStreamSource;
  AudioContext.prototype.createMediaStreamSource = function (stream) {
    if (stream === window.testMic) window.micContext = this;
    return makeInput.call(this, stream);
  };
  window.trace = [];
  const original = window.fetch;
  window.fetch = async (...args) => {
    if (args[0] === '/client/version.json' && window.offerUpdate) {
      window.checkedVersion = true;
      window.versionRequest = [args[1].cache,args[1].credentials];
      return Response.json({build:window.nextBuild || 'fedcba9876543210',windows:window.nextWindows || '2.0.0-rc.11'});
    }
    let command;
    try { command = JSON.parse(args[1]?.body).request.command; } catch {}
    if (window.holdRenewal && command?.voice?.renew) {
      window.holdRenewal = false;
      await new Promise(resolve => { window.releaseRenewal = resolve; });
    }
    const res = await original(...args);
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
  const mics = () => Promise.all(pages.map(p => p.evaluate('mics')));
  for (const listen of [false,true]) {
    const mode = listen ? 'Listening' : 'Voice connected';
    await click(b, joinButton);
    await waitFor(b, 'join options', '!!' + q('.join-options'));
    const hints = "Array.from(document.querySelectorAll('.join-options kbd, .join-actions kbd')).filter(k=>k.offsetWidth).length";
    assert.equal(await b.evaluate(hints), 0);
    await b.evaluate("document.body.dataset.shortcutHints='on'");
    assert.ok(await b.evaluate(hints) >= 5);
    await b.evaluate("document.body.dataset.shortcutHints='off'");
    assert.equal(await b.evaluate(hints), 0);
    if (listen) await click(b, '.join-options [data-option="2"]');
    await click(b, '.join-actions button:last-child');
    await owner(b,a,mode);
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
  }
  assert.deepEqual(await a.evaluate('window.versionRequest'), ['no-store','omit']);
  const showing = id => '!!document.querySelector("#update-' + id + '")?.offsetWidth';
  await click(a, '#update-later');
  await a.evaluate("window.checkedVersion=false; window.dispatchEvent(new Event('online')); void 0");
  await waitFor(a, 'same build checked', 'window.checkedVersion');
  assert.equal(await a.evaluate(showing('reload')), false);
  await a.evaluate(`
    window.nextBuild = document.querySelector('meta[name=noise-build]').content;
    window.nextWindows = '2.0.0-rc.12';
    window.installs = [];
    window.__noiseDesktop.prepareUpdate = async v => {
      if (!window.approve) return false;
      if (window.stall) await new Promise(resolve => { window.complete = resolve; });
      return true;
    };
    window.__noiseDesktop.installUpdate = async v => { window.installs.push(v); return true; };
    window.dispatchEvent(new Event('online')); void 0`);
  await waitFor(a,'new Windows release', showing('windows'));
  assert.equal(await a.evaluate(showing('reload')), false);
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
  assert.deepEqual(await a.evaluate('installs'), ['2.0.0-rc.12']);
  await a.evaluate("window.nextWindows='2.0.0-rc.9'; window.nextBuild='1234567890abcdef'; window.dispatchEvent(new Event('online')); void 0");
  await waitFor(a,'older server only offers reload',showing('reload'));
  assert.equal(await a.evaluate(showing('windows')),false);
  await click(a, '#update-reload');
  await waitFor(a,'signed back in after Windows reload','!window.offerUpdate && !!' + q(joinButton));
  console.log('Windows bridge mock passed idle checks, cancellation, Later, version ordering and reload');
} catch (error) {
  for (const b of pages) console.error(await b.evaluate(`({call:${call}, banner:${banner}, notice:${q('#notice')}?.textContent, mics:window.mics, trace:window.trace.slice(-15), description:${q('#channel-description')}?.textContent})`).catch(() => null));
  throw error;
} finally {
  for (const b of pages) await b.close().catch(() => {});
  await h.close();
}
