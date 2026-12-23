// Real share controller + menu in Chromium, simulated Mac events. No screen,
// account, permission, Apple framework or live publication is involved.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { mkdir, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { launchBrowser } from './browser/cdp.mjs';

const dir = new URL('../src/browser/', import.meta.url);
const sprite = readFileSync(new URL('index.html', dir), 'utf8').match(/<svg [^>]+><defs>[\s\S]*?<\/svg>/)[0];
const fixture = `<!doctype html><meta charset="utf-8">
${['tokens','client','streaming','mac-share','mobile'].map(id => '<link rel="stylesheet" href="/' + id + '.css">').join('')}
<body data-theme="dark">${sprite}
<button id="shareButton" data-action="share-voice-screen"><span class="vc-label">Go live</span></button>
<script>Object.defineProperty(navigator, 'userAgentData', {value:{platform:'macOS'}});</script>
<script type="module">
import { ScreenShare } from '/screen-share.mjs';
window.NoiseShell = {showFrom: menu => menu.showPopover()};
window.log = [];
window.bridge = {request: async (method, body) => {
  log.push({method, ...body});
  return {shareId:'native'};
}};
window.make = () => {
  const store = {cancel:new AbortController(), host:() => { throw Error('Unexpected request'); }};
  const share = new ScreenShare(store, undefined, () => ({session:'test', pin:'test', extra:'never sent'}));
  share.room = () => ({name:'Lounge', tracks:[{track:0},{track:1}]});
  share.bindDock(7, shareButton);
  return share;
};
window.send = data => window.dispatchEvent(new CustomEvent('noise-mac', {detail:{
  type:'share', startId:log[0].startId, shareId:'native', state:'live', title:'Sketchbook',
  audio:'app', sourceRevision:1, resolution:1080, fps:60, kbps:12000, software:false, ...data
}}));
window.q = selector => document.querySelector(selector);
</script>`;

test('Mac native share and web download offer', {timeout:60000}, async t => {
  const server = createServer((req, res) => {
    const path = req.url.slice(1);
    if (!path) return res.writeHead(200, {'Content-Type':'text/html'}).end(fixture);
    if (path === 'download/manifest.json') return res.end(JSON.stringify({files:[
      {name:'Noise-macOS-arm64.zip',sha256:'a'.repeat(64)}
    ]}));
    if (!/^(?:vendor\/)?[a-z0-9.-]+\.(?:mjs|js|css|woff2)$/i.test(path)) return res.writeHead(404).end();
    const font = path.endsWith('.woff2');
    const folder = font ? '../../assets/fonts/' + (path.startsWith('Figtree') ? 'figtree/' : 'jetbrains-mono/') : '';
    const mime = font ? 'font/woff2' : path.endsWith('.css') ? 'text/css' : 'text/javascript';
    res.writeHead(200, {'Content-Type':mime}).end(readFileSync(new URL(folder + path, dir)));
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => server.close());
  const browser = await launchBrowser({label:'mac-share'});
  t.after(() => browser.close());
  const run = script => browser.evaluate(`(async () => { ${script} })()`);
  const checkFrame = async (name, selector) => {
    const out = process.env.NOISE_DESIGN_SHOTS;
    for (const theme of ['dark','paper','contrast']) {
      const fits = await run(`
        document.body.dataset.theme = '${theme}';
        await document.fonts.ready;
        await new Promise(requestAnimationFrame);
        const surface = q('${selector}');
        const box = surface.getBoundingClientRect();
        return surface.scrollWidth <= surface.clientWidth && box.left >= 0 && box.right <= innerWidth &&
          box.top >= 0 && box.bottom <= innerHeight;
      `);
      assert.ok(fits, name + ' fits in ' + theme);
      if (out) {
        await mkdir(out, {recursive:true});
        const {data} = await browser.send('Page.captureScreenshot',{format:'png'});
        await writeFile(out + '/mac-' + name + '-' + theme + '.png',Buffer.from(data,'base64'));
      }
    }
  };
  const size = (width, height) => browser.send('Emulation.setDeviceMetricsOverride', {
    width,height,deviceScaleFactor:1.5,mobile:false
  });
  await size(820,560);
  await browser.navigate('http://127.0.0.1:' + server.address().port + '/');
  await t.test('picker in the click, matched live confirmation only, no browser fallback', async () => {
    const state = await run(`
      window.noiseMac = bridge;
      window.s = make();
      const p = s.begin(7, shareButton);
      const immediate = log.length === 1 && !s.active.live;
      send({shareId:'elsewhere'});
      send({startId:'elsewhere'});
      await Promise.resolve();
      const stillPending = !s.active.live;
      send({});
      return {immediate, stillPending, live:await p, payload:log[0], disabled:shareButton.disabled};
    `);
    const {payload} = state;
    assert.ok(state.immediate && state.stillPending && state.live && !state.disabled);
    assert.equal(payload.method, 'shareStart');
    assert.equal(payload.codec, 'auto');
    assert.deepEqual([payload.session,payload.pin,payload.channel,payload.room],['test','test',7,'Lounge']);
    assert.equal(payload.extra, undefined);
    assert.notEqual(payload.track, payload.audioTrack);
    for (const id of [payload.track,payload.audioTrack]) assert.ok((id >= 2 && id < 240) || id === 255);
  });
  await t.test('W89 and W191 keep health, controls, focus and actual encoder together', async () => {
    const state = await run(`
      shareButton.click();
      const focused = document.activeElement;
      send({software:true,metrics:{fps:60,height:1080,effectiveKbps:10000,hostGrantKbps:11000,viewerCeilingKbps:10000}});
      const text = s.menu.innerText;
      const anchored = focused === document.activeElement;
      const fits = [...s.menu.querySelectorAll('button:not([hidden])')].every(b => b.offsetHeight >= 44);
      send({codec:'h265'});
      const clear = !s.menu.innerText.includes('Software') && s.menu.innerText.includes('Mac · HEVC');
      focused.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape', bubbles:true}));
      return {text, clear, anchored, fits, focus:shareButton===document.activeElement};
    `);
    assert.match(state.text,/Software encoding/);
    assert.match(state.text,/Mac · H\.264/);
    assert.match(state.text,/Balanced · 1080p60/);
    assert.match(state.text,/Target 10 Mbps · Grant 11 Mbps/);
    assert.match(state.text,/Viewer bandwidth is limiting quality/);
    assert.doesNotMatch(state.text,/Mbps up/);
    assert.doesNotMatch(state.text,/NVENC|Browser capture/);
    assert.ok(state.clear && state.anchored && state.fits && state.focus);
    await run('shareButton.click(); send({software:true,metrics:{fps:60,height:1080,effectiveKbps:11000,hostGrantKbps:11000}});');
    await checkFrame('software','.sharing-menu:popover-open');
    await run('s.menu.hidePopover()');
  });
  await t.test('W170, W187 and W193 require a verified source and explicit resume', async () => {
    const result = await run(`
      shareButton.click();
      s.menu.querySelector('button:not([hidden])').click();
      send({state:'paused', muted:true});
      const unavailable = q('.mac-resume').hidden;
      send({state:'paused', muted:true, presenterOverlay:true});
      const overlay = q('.mac-resume').hidden && s.active.pauseToast.innerText.includes('Presenter Overlay');
      await Promise.resolve();
      send({state:'paused', muted:true, canResume:true});
      const before = log.length;
      q('.mac-resume').click();
      const after = log.at(-1);
      const pending = s.active.paused;
      send({muted:true});
      send({state:'paused',sourceRevision:0});
      return [log[1].change, unavailable, overlay, before, after.change, after.sourceRevision,
        pending, s.active.paused, s.active.mutedAudio, !!q('.mac-resume')];
    `);
    assert.deepEqual(result, ['source', true, true, 2, 'resume', 1, true, false, true, false]);
  });
  await t.test('W188 and W190 retain a warning on cancellation and retire the one-app action', async () => {
    const result = await run(`
      const failure = {screen:true, title:'Entire screen', sourceRevision:2, audioWarning:'App closed.'};
      send(failure);
      const toast = s.audioToast;
      toast.querySelector('button').click();
      await Promise.resolve();
      const same = s.audioToast === toast && toast.isConnected;
      send({...failure,restoreApp:'A'.repeat(80)});
      const restore = q('.mac-restore');
      const explains = toast.innerText.includes('all windows and tabs');
      const fits = toast.scrollWidth <= toast.clientWidth;
      restore.click();
      await Promise.resolve();
      toast.querySelector('.dismiss').click();
      send({...failure,restoreApp:'A'.repeat(80)});
      restore.click();
      return [same, explains, fits, !!q('.mac-restore'), ...log.slice(3).map(c=>c.change)];
    `);
    assert.deepEqual(result,[true,true,true,false,'audio','restoreAudio','dismiss']);
    await run('send({sourceRevision:3,screen:true,audioWarning:"The app closed.",restoreApp:"Starbound Ridge"});');
    await checkFrame('app-audio','.stream-toast[data-kind=mac-audio]');
  });
  await t.test('retire a share on source closure, revoked room or session, ignoring late replies', async () => {
    const result = await run(`
      send({state:'ended'});
      const ended = !s.active;
      send({});
      const stale = !s.active;
      const p = s.begin(7, shareButton);
      s.retainRooms([]);
      const gone = await p;
      const next = s.begin(7, shareButton);
      s.store.cancel.abort();
      return [ended, stale, gone, await next, await s.begin(7, shareButton), !!s.active];
    `);
    assert.deepEqual(result,[true,true,false,false,false,false]);
  });
  await t.test('recheck source revisions, audio scope and room before live changes', async () => {
    const result = await run(`
      log.length = 0;
      const share = make();
      share.blocked = () => true;
      const refused = await share.begin(7, shareButton);
      share.blocked = () => false;
      const cancelled = share.begin(7, shareButton);
      send({state:'cancelled'});
      const cancelledResult = await cancelled;
      log.length = 0;
      const start = share.begin(7, shareButton);
      send({audio:'system',screen:true});
      await start;
      const row = label => [...share.menu.querySelectorAll('button')].find(b => b.innerText.includes(label));
      shareButton.click();
      const disclosed = share.menu.innerText.includes('notifications except Noise');
      const mute = row('Mute stream audio');
      mute.click();
      await Promise.resolve();
      send({audio:'system',screen:true,muted:true});
      shareButton.click();
      const stale = row('Restore stream audio');
      send({sourceRevision:2,audio:'off'});
      stale.click();
      shareButton.click();
      row('Quality').click();
      await Promise.resolve();
      shareButton.click();
      row('Stop sharing').click();
      share.store.cancel.abort();
      return [refused, cancelledResult, disclosed, log[1].muted,
        ...log.map(c=>c.change || c.method)];
    `);
    assert.deepEqual(result,[false,false,true,false,'shareStart','mute','quality','shareStop']);
  });
  await t.test('W177 offers a published app once and still invokes the browser picker in the click', async () => {
    await size(390,844);
    await run(`
      delete window.noiseMac;
      document.body.dataset.layout = 'phone';
      const share = make();
      for (let i=0; i<100 && !share.macDownload; i++) await new Promise(r=>setTimeout(r,10));
      window.calls = 0;
      navigator.mediaDevices.getDisplayMedia = () => {calls++; throw Error('cancel');};
      window.webShare = share;
      window.webStart = share.begin(7, shareButton);
    `);
    await checkFrame('offer','.mac-offer');
    const browserResult = await run(`
      const share = webShare;
      const sheet = share.sheet;
      const link = sheet.querySelector('a').getAttribute('href');
      const fits = sheet.scrollWidth <= sheet.clientWidth && sheet.offsetWidth <= innerWidth;
      const before = calls;
      sheet.querySelector('.btn-accent').click();
      const immediate = calls;
      await webStart;
      await share.begin(7, shareButton);
      return [link, fits, before, immediate, calls, !!q('.mac-offer[open]')];
    `);
    assert.deepEqual(browserResult,['/download/Noise-macOS-arm64.zip',true,0,1,2,false]);
  });
  assert.deepEqual(browser.pageErrors, []);
});
