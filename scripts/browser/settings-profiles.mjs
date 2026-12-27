// W121–122, W124 and W129–132. Real settings dialog and local preferences,
// disposable account, synthetic device IDs and Chromium's fake microphone.
import assert from 'node:assert/strict';
import { launchBrowser } from './cdp.mjs';
import { recoveryHost, until } from './recovery-host.mjs';
import { click, q } from './util.mjs';

const host = await recoveryHost(process.env.NOISE_TEST_SERVER_BINARY || process.argv[2]);
let page;
try {
  page = await launchBrowser({ label: 'settings-profiles', disableGpu: true });
  const read = js => page.evaluate(js);
  const wait = js => until(js, () => read(js));
  const select = async id => {
    await read(`(() => {
      const field = document.getElementById('audio-output');
      field.value = ${JSON.stringify(id)};
      field.dispatchEvent(new Event('change'));
    })()`);
    await wait(`!document.getElementById('audio-output').disabled && document.getElementById('audio-output').value === ${JSON.stringify(id)}`);
  };
  const key = async (selector, key, windowsVirtualKeyCode) => {
    await read(q(selector) + '.focus()');
    for (const type of ['keyDown','keyUp']) await page.send('Input.dispatchKeyEvent', {
      type, key, code: key === ' ' ? 'Space' : key, windowsVirtualKeyCode,
      ...(type === 'keyDown' ? { text: key === 'Enter' ? '\r' : key } : {}),
    });
  };
  const size = async (width, touch) => {
    await page.send('Emulation.setDeviceMetricsOverride', {width, height: 900, deviceScaleFactor: 1.5, mobile: touch});
    await page.send('Emulation.setTouchEmulationEnabled', {enabled: touch, maxTouchPoints: 5});
  };
  await size(1280, false);
  await page.send('Page.addScriptToEvaluateOnNewDocument', { source: `
    window.device = 'first';
    window.captures = 0;
    const gum = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
    navigator.mediaDevices.getUserMedia = async args => { window.captures++; return gum(args); };
    navigator.mediaDevices.enumerateDevices = async () => [
      { kind:'audioinput', deviceId:'desk', label:'Desk mic', groupId:'desk' },
      { kind:'audiooutput', deviceId:window.device, label:'Studio headset', groupId:window.device }
    ];
    HTMLMediaElement.prototype.setSinkId = async () => {};
    const write = Storage.prototype.setItem;
    Storage.prototype.setItem = function(...args) {
      if (window.failSave) throw new DOMException('Storage full', 'QuotaExceededError');
      return write.apply(this, args);
    };
  ` });
  await page.navigate(host.client);
  await wait("document.querySelector('#username').checkVisibility()");
  await read("document.querySelector('#username').value='testguest'; document.querySelector('#password').value='test-password-918'; document.querySelector('#login').requestSubmit()");
  await wait("!!document.querySelector('#menu-refresh')?.dataset.synced");
  await click(page, '#open-settings');
  await click(page, '[data-page=media]');
  await wait("document.querySelector('#audio-output option[value=first]') !== null");
  await read("Promise.all(document.querySelector('#settings-editor').getAnimations({subtree:true}).filter(a => a.effect.getTiming().iterations !== Infinity).map(a => a.finished.catch(()=>{}))).then(()=>document.fonts.ready).then(()=>true)");
  const help = '.setting-info[aria-controls=sd-ns]';
  assert.deepEqual(await read(`[document.querySelector('#sd-ns').hidden, ${q(help)}.ariaLabel, ${q(help)}.ariaExpanded,
    document.querySelector('#sd-mic').checkVisibility(), !!document.querySelector('#auto-fallback'),
    document.querySelector('#sd-reports').hidden, document.querySelector('#sd-external-previews').hidden]`),
    [true, 'About Noise suppression', 'false', false, false, true, false]);
  await key(help, 'Enter', 13);
  assert.equal(await read(q('#sd-ns') + '.checkVisibility()'), true);
  assert.equal(await read(q(help) + ".getAttribute('aria-describedby')"), 'sd-ns');
  await key(help, ' ', 32);
  assert.equal(await read(q(help) + '.ariaExpanded'), 'false');
  await click(page, '#prefs-transmit input[value=ptt]');
  assert.equal(await read(q('#mode-keybinds') + '.checkVisibility()'), true);
  await click(page, '#prefs-transmit input[value=vad]');
  assert.equal(await read(q('#sd-mode') + '.checkVisibility()'), false);
  const mic = '#settings-mic-test-btn button', output = '#play-test-sound';
  const geometry = () => read(`[${q(mic)}, ${q(output)}].map(b => {
    const field = b.closest('.ctl').querySelector('.sel').getBoundingClientRect();
    const r = b.getBoundingClientRect();
    return [b.textContent, b.ariaLabel, ...[field.width, r.width, r.left-field.right, r.y + r.height/2 - field.y - field.height/2].map(n => Math.round(n) || 0)];
  })`);
  assert.deepEqual(await geometry(), [['Test','Test microphone',256,80,8,0],['Test','Test speaker',256,80,8,0]]);
  await key(mic, 'Enter', 13);
  await wait(q(mic) + ".ariaLabel === 'Stop mic test'");
  assert.deepEqual((await geometry())[0].slice(2), [256,80,8,0]);
  await key(mic, ' ', 32);
  await key(output, 'Enter', 13);
  await wait(q('#settings-toast-text') + ".textContent.includes('Test sound played')");
  assert.equal(await read('window.captures'), 1);

  await click(page, '#more-voice');
  await select('first');
  assert.equal(await read(q('#restore-output') + '.checked'), false);
  const profile = () => read("JSON.parse(localStorage.getItem('noise.web.headsets.v1')).rows.find(row=>row.id === 'first')");
  assert.equal((await profile()).enabled, false);
  await read('window.failSave=true');
  await click(page, '#restore-output');
  await wait(q('#settings-toast') + ".dataset.tone === 'err'");
  assert.equal(await read(q('#restore-output') + '.checked'), false);
  await read('window.failSave=false');
  await click(page, '#restore-output');
  await wait(q('#restore-output') + '.checked');
  await click(page, '#prefs-echo');
  await wait(q('#settings-toast-text') + ".textContent === 'Saved to Studio headset'");
  assert.equal((await profile()).echo, true);
  await click(page, '#settings-undo');
  await wait('!' + q('#prefs-echo') + '.checked');
  assert.equal((await profile()).echo, false);
  await select('');
  await read("window.device='other'; navigator.mediaDevices.dispatchEvent(new Event('devicechange'))");
  await wait(q('#manage-setups') + '.checkVisibility()');
  await read("window.device='first'; navigator.mediaDevices.dispatchEvent(new Event('devicechange'))");
  const undoRestore = '#settings-editor .stream-toast[data-kind=device-setup] button';
  await wait(q(undoRestore) + '?.checkVisibility()');
  await key(undoRestore,'Enter',13);
  await wait(q('#audio-output') + ".value === '' && !" + q(undoRestore));
  assert.equal(await read('window.captures'), 1);
  await read("window.device='replacement'; navigator.mediaDevices.dispatchEvent(new Event('devicechange'))");
  await wait(q('#audio-output option[value=replacement]') + ' !== null');
  await wait(q('#manage-setups') + '.checkVisibility()');
  assert.equal(await read(q('#manage-setups') + '.ariaExpanded'), 'false');
  await select('replacement');
  await wait(q('#match-output') + '.checkVisibility()');
  await click(page, '#link-output');
  await wait(q('#restore-output') + '.checked');
  await click(page, '#settings-undo');
  await wait(q('#match-output') + '.checkVisibility()');
  await click(page, '#separate-output');
  await wait(q('#restore-output') + '.checkVisibility()');
  assert.equal(await read(q('#restore-output') + '.checked'), false);
  await key('#manage-setups', 'Enter', 13);
  const forget = '#saved-setups button[aria-label="Forget Studio headset"]';
  await key(forget, 'Enter', 13);
  await wait('!' + q(forget));
  await click(page, '#settings-undo');
  await wait(q(forget) + '?.checkVisibility()');
  assert.equal(await read(q('#audio-output') + '.value'), 'replacement');
  assert.equal(await read('window.captures'), 1);

  await size(320, true);
  await wait("document.body.dataset.layout === 'phone'");
  for (const selector of [help, mic, output, '#restore-output', '#manage-setups', forget]) {
    const rect = await read(`(() => { const r = ${q(selector)}.getBoundingClientRect(); return [r.left, r.right, r.width, r.height]; })()`);
    assert.ok(rect[0] >= 0 && rect[1] <= 320 && rect[2] >= 44 && rect[3] >= 44, selector + ' ' + rect);
  }
  const touch = async selector => {
    const point = await read(`(() => {
      const e = ${q(selector)};
      e.scrollIntoView({block:'center', behavior:'instant'});
      const r = e.getBoundingClientRect();
      return {x:r.x+r.width/2, y:r.y+r.height/2};
    })()`);
    await page.send('Input.dispatchTouchEvent', { type:'touchStart', touchPoints:[point] });
    await page.send('Input.dispatchTouchEvent', { type:'touchEnd', touchPoints:[] });
  };
  await touch(help);
  await wait(q(help) + ".ariaExpanded === 'true'");
  await touch(mic);
  await wait(q(mic) + ".ariaLabel === 'Stop mic test'");
  await touch(mic);
  await wait(q(mic) + ".ariaLabel === 'Test microphone'");
  await touch(output);
  await wait(q('#settings-toast-text') + ".textContent.includes('Test sound played on Studio headset')");
  assert.equal(await read('window.captures'), 2);
  assert.deepEqual(page.pageErrors, []);
  console.log('PASS settings help, Test actions, profile opt-in, failed save, processing Undo, relink, keep separate and Forget');
} finally {
  try { await page?.close(); } finally { await host.dispose(); }
}
