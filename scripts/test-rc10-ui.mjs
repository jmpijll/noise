// Run against a locally built noise-server. All data and the browser profile are disposable.
import assert from 'node:assert/strict';
import { launchBrowser } from './browser/cdp.mjs';
import { recoveryHost, until } from './browser/recovery-host.mjs';

const host = await recoveryHost(process.env.NOISE_TEST_SERVER_BINARY || process.argv[2]);
let page;
try {
  page = await launchBrowser({ label: 'rc10', disableGpu: true, headless: true });
  const read = code => page.evaluate(code);
  const el = selector => 'document.querySelector(' + JSON.stringify(selector) + ')';
  const visible = selector => until(selector, () => read(el(selector) + '?.checkVisibility()'));
  const click = async selector => {
    await visible(selector);
    const { x, y } = await read('(()=>{ const e=' + el(selector) + ';e.scrollIntoView({block:"center",behavior:"instant"}); const r=e.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2} })()');
    for (const type of ['mousePressed', 'mouseReleased']) await page.send('Input.dispatchMouseEvent', {type, x, y, button:'left', clickCount:1});
  };
  await page.send('Emulation.setDeviceMetricsOverride', { width:1280, height:800, deviceScaleFactor:1.5, mobile:false });
  await page.navigate(host.client);
  await visible('#username');
  await read("document.querySelector('#username').value='testguest'; document.querySelector('#password').value='test-password-918'; document.querySelector('#login').requestSubmit()");
  const synced = () => until('client', () => read("!!document.querySelector('#menu-refresh')?.dataset.synced && !document.querySelector('#message')?.disabled"));
  await synced();
  const version = await read(`fetch('/client/version.json',{cache:'no-store'}).then(async r=>({
    ok:r.ok, cache:r.headers.get('cache-control'), info:await r.json(),
    build:document.querySelector('meta[name=noise-build]').content
  }))`);
  assert.ok(version.ok && version.cache.includes('no-store'));
  assert.equal(version.info.build,version.build);
  assert.match(version.info.windows,/^\d+\.\d+\.\d+(-rc\.\d+)?$/);
  const sendAtEnd = () => read(`(() => {
    const button = document.querySelector('#compose-form .send');
    const bar = button.closest('.tb');
    const gap = bar.getBoundingClientRect().right - button.getBoundingClientRect().right;
    return Math.abs(gap - parseFloat(getComputedStyle(bar).paddingRight)) < 1;
  })()`);
  assert.ok(await sendAtEnd(), 'Send stays on the right without shortcut hints');
  const gutters = await read(`(() => {
    const pad = selector => parseFloat(getComputedStyle(document.querySelector(selector)).paddingLeft);
    const composer = document.querySelector('#compose-form');
    return [pad('.channel-head'), pad('.typing'), parseFloat(getComputedStyle(composer).marginLeft),
      parseFloat(getComputedStyle(document.querySelector('#feed')).getPropertyValue('--feed-x'))];
  })()`);
  assert.deepEqual(gutters, [16,16,16,16], 'desktop header, typing, composer and feed share an inset');
  assert.equal(await read("document.querySelector('#send').title"),'Send');
  assert.equal(await read("document.body.dataset.shareDetails"), 'off');
  const expected = new URL('https://github.com/jmpijll/noise/releases/download/v2.4.0-rc.1/Noise-Setup.exe',host.client).href;
  assert.deepEqual(await read("[document.querySelector('#windows-get-link').href,document.querySelector('#desktop-hint-get').href]"), [expected,expected]);
  assert.deepEqual(await read("[document.body.dataset.statusline,document.body.dataset.shortcutHints,document.querySelector('#statusline').checkVisibility()]"), ['off','off',false]);
  for (const id of ['emoji', 'gif']) {
    await click('#' + id + '-btn');
    const opened = el('#' + id + '-popover') + '.matches(":popover-open")';
    await until(id, () => read(opened));
    await click('#' + id + '-btn');
    assert.equal(await read(opened), false, id + ' toggled closed');
  }
  console.log('PASS defaults and repeat-click pickers');
  const links = await read(`(async () => {
    const {safeHref} = await import('/client/chat.mjs');
    return ['xn--', 'xn--a.com', 'xn--bcher-kva.de'].map(name => safeHref('https://' + name + '/@test'));
  })()`);
  assert.deepEqual(links, [null,null,'https://xn--bcher-kva.de/@test']);
  console.log('PASS malformed IDN link boundaries and valid international host');
  await click('#open-settings');
  await click('[data-page=media]');
  await visible('#settings-editor .mic-test-toggle');
  for (const id of ['prefs-input','audio-output']) {
    const positions = await read(`(() => {
      const field = document.getElementById('${id}').closest('.sel');
      const button = [...field.closest('.ctl').querySelectorAll('button')].find(el => el.offsetWidth);
      const a = field.getBoundingClientRect(), b = button.getBoundingClientRect();
      return {offset: Math.abs(a.top + a.height/2 - b.top - b.height/2), gap:b.left - a.right};
    })()`);
    assert.ok(positions.offset <= 0.5 && Math.abs(positions.gap - 8) <= 0.5, id + ' ' + JSON.stringify(positions));
  }
  console.log('PASS chat gutters and voice settings control alignment');
  await click('[data-page=notif]');
  assert.equal(await read(el('#notification-advanced') + '.open'), false);
  await click('#notification-advanced > summary');
  for (const id of ['voice-cues', 'interaction-cues']) {
    const summary = '.cue-list:has(#' + id + ') > summary';
    await click(summary);
    await visible('#' + id + ' button');
    await click(summary);
    assert.equal(await read(el('#' + id + ' button') + '.checkVisibility()'), false);
  }
  console.log('PASS notification sound lists open and close');
  await click('[data-page=profile]');
  // A two-frame 64px GIF, with a different palette index on each frame.
  await read(`(() => {
    const bytes = [...new TextEncoder().encode('GIF89a'),64,0,64,0,128,0,0,0,0,0,255,255,255];
    for (const pixel of [68,76]) bytes.push(33,249,4,0,10,0,0,0,44,0,0,0,0,1,0,1,0,0,2,2,pixel,1,0);
    const input=document.querySelector('#profile-image'), files=new DataTransfer();
    files.items.add(new File([new Uint8Array([...bytes,59])], 'test.gif',{type:'image/gif'}));
    input.files=files.files;
    input.dispatchEvent(new Event('change'));
  })()`);
  await until('GIF ready', () => read("!!document.querySelector('#profile-preview [data-gif-avatar]')"));
  await read("document.querySelector('#profile-form').requestSubmit()");
  await until('profile saved', () => read("!!document.querySelector('[data-gif-avatar]:not(#profile-preview *)')"));
  await click('[data-page=desktop]');
  assert.equal(await read(el('#desktop-advanced') + '.open'), false);
  await click('#desktop-advanced > summary');
  await click('#statusline-on');
  await click('#share-details-on');
  await click('[data-page=accessibility]');
  await click('#shortcut-hints');
  assert.equal(await read("document.querySelector('#send').title"),'Send (Enter)');
  await click('#shortcut-hints');
  assert.equal(await read("document.querySelector('#send').title"),'Send');
  await click('#shortcut-hints');
  await click('[data-page=notif]');
  // Render the actual cue envelope in memory without touching speakers.
  const peak = await read(`(async () => {
    const Native = window.AudioContext;
    try {
      const ctx = new OfflineAudioContext(1, 12000, 48000);
      // Offline graphs begin suspended and resume only via startRendering.
      window.AudioContext = class {
        state = 'running';
        currentTime = 0;
        destination = ctx.destination;
        createGain = () => ctx.createGain();
        createOscillator = () => ctx.createOscillator();
      };
      // Wait until the async output route has scheduled the notes before rendering.
      await document.querySelector('#cue-share').closest('div').querySelector('button').onclick();
      const data = (await ctx.startRendering()).getChannelData(0);
      return Math.max(...data);
    } finally { window.AudioContext = Native; }
  })()`);
  assert.ok(peak > .03 && peak < .11, 'audible cue with headroom, peak ' + peak);
  await click('#interaction-sounds');
  await click('[data-page=appearance]');
  for (const id of ['dusk','ocean','afterglow','aurora']) {
    await read(el('input[name=noise-palette][value=' + id + ']') + '.click()');
    assert.equal(await read('document.body.dataset.theme'), id);
    // One wash behind the workspace: the panes are translucent tints over it,
    // with no gradient of their own that would restart at each pane.
    const wash = await read(`(() => {
      const css = (sel, pseudo) => getComputedStyle(document.querySelector(sel), pseudo);
      // rgba(r, g, b, a) or color(srgb r g b / a); an opaque colour is 1.
      const alpha = (c) => +((/\\/\\s*([\\d.]+)\\)$/.exec(c) || /^rgba\\((?:[^,]+,){3}\\s*([\\d.]+)\\)$/.exec(c))?.[1] ?? 1);
      return {
        layer: css('#panes', '::before').backgroundImage,
        panes: css('#panes').isolation,
        own: ['#navigation', '.server-rail', '#channel-head', '#me-strip', '.peoplepane', '.comp'].map((s) => css(s).backgroundImage),
        tints: ['#navigation', '.server-rail', '#me-strip', '.conversation-main', '.peoplepane'].map((s) => alpha(css(s).backgroundColor)),
      };
    })()`);
    assert.match(wash.layer, /radial-gradient/, id + ' workspace wash');
    assert.equal(wash.panes, 'isolate');
    assert.deepEqual(wash.own, Array(6).fill('none'), id + ': no pane restarts the gradient');
    assert.ok(wash.tints.every((a) => a > 0 && a < 1), id + ': panes are tints over the wash ' + wash.tints);
    if (await read("document.documentElement.dataset.motion === 'on'")) {
      const drift = ['afterglow','aurora'].includes(id) ? 'noise-drift' : 'none';
      assert.deepEqual(await read("['::before','::after'].map((p) => getComputedStyle(document.querySelector('#panes'), p).animationName)"), [drift, drift], id + ' drift');
    }
  }
  await click('[data-page=accessibility]');
  if (await read("document.documentElement.dataset.motion === 'on'")) await click('#reduce-motion');
  assert.equal(await read("document.querySelector('#motion-on')"), null);
  await page.navigate(host.client);
  await synced();
  assert.deepEqual(await read("[document.body.dataset.theme,document.body.dataset.statusline,document.body.dataset.shortcutHints,document.documentElement.dataset.motion,document.querySelector('#interaction-sounds').checked]"),['aurora','on','on','off',false]);
  assert.ok(await sendAtEnd(), 'Send stays on the right with shortcut hints');
  assert.equal(await read("document.body.dataset.shareDetails"), 'on');
  await read("document.querySelector('#share-details-on').click()");
  await until('GIF poster after reload', () => read("!!document.querySelector('canvas[data-gif-avatar]') && !document.querySelector('img[data-gif-avatar]')"));
  console.log('PASS themes, animated profile upload, static poster, offline sound and persisted preferences');
  const metrics = await read(`(() => {
    const box=document.createElement('div');
    box.style='position:relative;width:275px;height:370px';
    box.innerHTML='<div class="stream-stats-overlay panel"><div class="kv"><span>last frame</span><b>0.0s ago (shown 0.0s ago)</b><span>dropped · freezes</span><b>27 / 1024</b></div></div><button class="server-mark has-icon"><img></button><span class="occupant-live-tag">LIVE</span><button class="occupant-live-tag"><span class="live-word">LIVE</span><span class="watch-word">Watch</span></button>';
    document.body.append(box);
    const [stats,mark,live,watch]=box.children;
    const values=[stats.scrollWidth-stats.clientWidth,mark.clientWidth-mark.firstChild.offsetWidth,live.offsetWidth-watch.offsetWidth, getComputedStyle(watch.lastChild).textTransform];
    box.remove();
    return values;
  })()`);
  assert.deepEqual(metrics,[0,0,0,'uppercase']);
  console.log('PASS stats, server icon and equal badges at 150% scaling');
  // No screen capture. Exercise only the native picker's handoff to a
  // new browser choice when a member cannot decode AV1.
  await read(`(async () => {
    const { ScreenShare } = await import('/client/screen-share.mjs');
    window.__noiseDesktop = {
      openSharePicker: async () => 1,
      listShareSources: async () => ({sources:[]}),
      closeSharePicker: async () => {},
    };
    const share = Object.assign(Object.create(ScreenShare.prototype), {
      preferences:{codec:'auto'}, nativeAvailable:true, nativeRooms:new Set(),
      caps:{codecs:['av1'],encoder:'NVENC'},
      room:()=>({name:'Test',tracks:[],members:new Map(),streaming:true}),
      store:{cancel:new AbortController(),host:async()=>({
        codec:'av1',decoders:[{member_id:2,state:'unsupported'}],
        current_streams:[],assumed_viewers:[],grant_kbps:0,forwarded_kbps:0,
        current_kbps:0,projected_kbps:0,budget_kbps:null,
      })},
      start:(channel,options)=>{window.captureHandoff=[channel,options===undefined];},
    });
    void share.begin(42);
  })()`);
  await until('compatibility warning', () => read("!!document.querySelector('.stream-sheet .decode-estimate button.grant-warning')"));
  assert.equal(await read("document.querySelector('.stream-sheet').innerText.includes('Grants now')"), false);
  await click('.stream-sheet .decode-estimate button.grant-warning');
  assert.deepEqual(await read('window.captureHandoff'),[42,true]);
  console.log('PASS native AV1 incompatibility offers a fresh browser source choice');
  await read(`(async () => {
    const { ScreenShare } = await import('/client/screen-share.mjs');
    const share = Object.assign(Object.create(ScreenShare.prototype), {
      preferences:{codec:'auto'}, nativeAvailable:true, nativeRooms:new Set(),
      caps:{codecs:['h265','h264'],encoder:'NVENC'},
      room:()=>({name:'Test',tracks:[],members:new Map(),streaming:true}),
      store:{cancel:new AbortController(),host:async area=>area==='presence'?{tracks:[]}:({
        codec:'h265',decoders:[{member_id:2,state:'hardware'}],
        decoder_states:{h265:['hardware'],h264:['hardware']},
        current_streams:[],assumed_viewers:[],grant_kbps:0,forwarded_kbps:0,
        current_kbps:0,projected_kbps:0,budget_kbps:null,
      })},
      getNativeCredentials:()=>({}), draw(){}, bannerParent:()=>document.body,
    });
    window.switchFixture = share;
    window.__noiseDesktop.startNativeShare = async opts => {
      window.nativeCodecRequest = [opts.codec,opts.mode,opts.color]; return {shareId:8};
    };
    void share.begin(42);
  })()`);
  await until('HEVC Auto estimate', () => read("document.querySelector('.stream-sheet .codec-estimate')?.textContent.includes('Auto · H265')"));
  assert.equal(await read("document.querySelector('.stream-sheet .share-estimate').checkVisibility()"), false);
  assert.equal(await read("!!document.querySelector('.stream-sheet input[type=search]')"), false);
  assert.deepEqual(await read("[...document.querySelector('.stream-sheet .share-custom select').options].map(o=>o.value)"),['auto','h265','h264']);
  await click('.stream-sheet .system-picker');
  await until('HEVC native bridge request', () => read('!!window.nativeCodecRequest'));
  assert.deepEqual(await read('window.nativeCodecRequest'),['h265','auto','sdr']);
  console.log('PASS HEVC/H.264-only GPU picker and native Auto selection');
  // The fake bridge has no capture implementation. A failed launch
  // cannot consume another source until the user explicitly selects one.
  await read(`(() => {
    const share = switchFixture;
    share.nativeStatus({state:'error',startId:share.active.startId,shareId:8});
    void share.begin(42);
  })()`);
  await visible('.stream-sheet .capture-notice');
  assert.match(await read("document.querySelector('.stream-sheet .capture-notice').textContent"),/try native H.264/);
  assert.equal(await read('nativeCodecRequest[0]'),'h265');
  await click('.stream-sheet .system-picker');
  await until('H264 retry', () => read("nativeCodecRequest[0] === 'h264' && switchFixture.active.nativeId === 8"));
  const updates = await read(`(async () => {
    const s = switchFixture, a = s.active;
    const event = data => s.nativeStatus({startId:a.startId,shareId:8,...data});
    event({state:'ready',audioMode:'app',title:'Synthetic A',metrics:{codec:'h264',fps:60}});
    const log = [];
    window.__noiseDesktop.updateNativeShare = async change => {
      log.push([change.change,change.codec,change.kbps,change.audioMode]);
      return {state:'ready', audioMode:change.audioMode, title:change.change==='source'?'Synthetic B':a.title};
    };
    await s.change(a,{...a.options,preset:'Custom',resolution:1080,fps:30,bitrate:6},'quality');
    const status = a.status, cleared = a.metrics === null;
    await s.change(a,{...a.options,audioMode:'off'},'audio');
    await s.change(a,{...a.options,source:{title:'Synthetic B'},audioMode:'app'},'source');
    event({state:'metrics',title:'Synthetic C',sourceChanged:true,audioMode:'off',audioNotice:'Audio unavailable'});
    const follow = [a.title,a.source,a.options.source,a.options.audioMode,a.audioNotice];
    event({state:'metrics',audioMode:'app',metrics:{codec:'h264',fps:30}});
    return {log,status,cleared,follow,noticeCleared:!a.audioNotice};
  })()`);
  assert.deepEqual(updates.log,[['quality','h264',6000,'app'],['audio','h264',6000,'off'],['source','h264',6000,'app']]);
  assert.match(updates.status,/H264 .*30 fps .*6 Mbps target/);
  assert.ok(updates.cleared && updates.noticeCleared);
  assert.deepEqual(updates.follow,['Synthetic C',null,null,'off','Audio unavailable']);
  console.log('PASS explicit native H.264 retry, bitrate, source, audio and game-follow state');
  await read(`(() => {
    window.__noiseDesktop.stopNativeShare = async()=>{};
    const share=switchFixture;
    share.stop();
    share.preferences={codec:'av1',fps:30,resolution:1080,bitrate:10};
    void share.begin(42);
  })()`);
  await visible('.stream-sheet .capture-notice');
  assert.match(await read("document.querySelector('.stream-sheet .capture-notice').textContent"),/AV1 is unavailable/);
  assert.deepEqual(await read("[...document.querySelectorAll('.stream-sheet .share-custom select')].map(e=>e.value)"),['auto','1080','30','10']);
  await click('.stream-sheet .system-picker');
  await until('native with saved limits', () => read("switchFixture.active?.nativeId === 8"));
  assert.deepEqual(await read('[switchFixture.preferences.codec,switchFixture.active.codec,switchFixture.active.kbps,switchFixture.active.fps]'),['av1','h265',10000,30]);
  console.log('PASS saved AV1 without AV1 hardware, disclosed native alternative and saved limits');
} finally {
  try { await page?.close(); } finally { await host.dispose(); }
}
