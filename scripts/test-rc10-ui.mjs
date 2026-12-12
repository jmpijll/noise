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
  const expected = 'https://github.com/jmpijll/noise/releases/download/v2.0.0-rc.10/Noise-Setup.exe';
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
  await click('[data-page=developer]');
  await click('#statusline-on');
  await click('[data-page=accessibility]');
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
      document.querySelector('#preview-cue').click();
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
    assert.match(await read("getComputedStyle(document.querySelector('#navigation')).backgroundImage"), /gradient/);
    if (await read("document.documentElement.dataset.motion === 'on'")) {
      assert.equal(await read("getComputedStyle(document.querySelector('#navigation'),'::before').animationName"), ['afterglow','aurora'].includes(id) ? 'noise-light' : 'none');
    }
  }
  if (await read("document.documentElement.dataset.motion === 'on'")) await click('#motion-on');
  await page.navigate(host.client);
  await synced();
  assert.deepEqual(await read("[document.body.dataset.theme,document.body.dataset.statusline,document.body.dataset.shortcutHints,document.documentElement.dataset.motion,document.querySelector('#interaction-sounds').checked]"),['aurora','on','on','off',false]);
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
} finally {
  try { await page?.close(); } finally { await host.dispose(); }
}
