// W146, W154–160, W162. Chromium uses a generated source, never a real
// microphone. The real WASM model and worklet run on loopback.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { launchBrowser } from './cdp.mjs';

const requests = [];
const server = createServer(async (req, res) => {
  requests.push(req.method + ' ' + req.url);
  if (req.url === '/') {
    res.setHeader('content-type', 'text/html');
    res.end('<!doctype html><meta charset="utf-8"><link rel="icon" href="data:,">' +
      ['tokens','client','live','room-media','settings'].map(name => '<link rel="stylesheet" href="/'+name+'.css">').join('') +
      '<body><main class="join-devices" style="width:286px"></main>');
    return;
  }
  const file = /^\/([a-z0-9-]+)\.(mjs|js|css|wasm|bin)$/.exec(req.url);
  if (file) {
    const asset = file[2] === 'wasm' || file[2] === 'bin';
    const dir = asset ? 'assets/voice-ns' : 'src/browser';
    try {
      const bytes = await readFile(new URL('../../'+dir+req.url, import.meta.url));
      res.setHeader('content-type', ({css:'text/css',wasm:'application/wasm',bin:'application/octet-stream'})[file[2]] || 'text/javascript');
      res.end(bytes);
      return;
    } catch {}
  }
  res.writeHead(404).end();
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
let browser;
const js = code => browser.evaluate(code);
async function wait(condition, timeout = 9000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    if (await js(condition)) return;
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  assert.fail('Timed out waiting for '+condition+' in '+await js('host.innerText'));
}
try {
  browser = await launchBrowser({ label:'mic-comparison', disableGpu:true });
  await browser.navigate('http://127.0.0.1:' + server.address().port);
  await js("import('/room-media.mjs').then(m => { window.makeTester = m.createMicTester; })");
  await js(`
    const md = navigator.mediaDevices, host = document.querySelector('main');
    const ctx = new AudioContext({sampleRate:48000}), oscillator = ctx.createOscillator(), gain = ctx.createGain();
    oscillator.connect(gain); oscillator.start();
    const mic = (deviceId,label) => ({kind:'audioinput', deviceId, label});
    let inputs = [mic('desk','Desk mic'), mic('aux','Second mic')], track, saved = 1, paused = false;
    const opened = [], saves = [], starts = [], routes = [];
    let route = '', canSave = false, forceSuppression = false, requested, testerContext;
    const source = AudioContext.prototype.createMediaStreamSource;
    AudioContext.prototype.createMediaStreamSource = function(...args) {
      testerContext = this;
      return source.apply(this, args);
    };
    HTMLMediaElement.prototype.setSinkId = async id => {routes.push(id); throw Error('Output gone');};
    md.enumerateDevices = async () => inputs;
    md.getUserMedia = async options => {
      requested = options.audio;
      opened.push(options.audio.deviceId.exact);
      const output = ctx.createMediaStreamDestination();
      gain.connect(output);
      track = output.stream.getAudioTracks()[0];
      track.getSettings = () => ({ deviceId:options.audio.deviceId.exact, echoCancellation:true, noiseSuppression:forceSuppression });
      return output.stream;
    };
    const original = AudioBufferSourceNode.prototype.start;
    AudioBufferSourceNode.prototype.start = function(...args) {
      starts.push([args[0], this.buffer.length]);
      return original.apply(this,args);
    };
    const life = new AbortController();
    const test = makeTester({signal:life.signal, getDeviceId:()=> 'headset',
      getProcessing:()=>({noiseSuppression:true, autoGainControl:true}),
      getGain:()=>saved, outputPaused:()=>paused, getOutputId:()=>route,
      saveGain:level=>{if (!canSave) return false; saves.push(level); saved = level / 100;}});
    host.append(test.element);
    const find = id => host.querySelector('[data-action="'+id+'"]');
    const click = id => find(id).click();
    const details = () => host.querySelector('.mic-details');
    const start = () => click('test-mic');
    const disconnect = () => {track.stop();track.dispatchEvent(new Event('ended'));};
    ctx.resume(); start();
  `);
  await wait("!!find('record-mic-test') && !host.querySelector('.mic-take').hidden");
  assert.deepEqual(await js('[opened, starts, saves]'), [['headset'],[],[]]);
  assert.match(await js('host.innerText'), /Deleted on close/);
  // A high signal exposes the preview. Only applying it writes a gain.
  await js('gain.gain.value = 1.6');
  await wait("!!find('adjust-test-gain').offsetWidth && !!host.querySelector('.mic-peak').textContent");
  await js('gain.gain.value = 0.0001');
  await wait("!host.innerText.includes('High mic level')");
  await js('gain.gain.value = 1.6');
  await wait("host.innerText.includes('High mic level')");
  assert.deepEqual(await js(`
    click('adjust-test-gain');
    const slide = host.querySelector('input[type=range]');
    const preview = v => {slide.value = v; slide.dispatchEvent(new Event('input'));};
    preview(75); test.setGain(saved);
    [saved,saves,slide.min,slide.max,slide.step,slide.value];
  `), [1,[],'0','200','5','75']);
  assert.deepEqual(await js("click('apply-test-gain'); [saved, saves, slide.value]"), [1,[],'75']);
  assert.match(await js('host.innerText'), /Could not save this level/);
  assert.deepEqual(await js("canSave=true; click('apply-test-gain');preview(65); start(); [saved,saves,track.readyState]"), [.75,[75],'ended']);
  await js('gain.gain.value = 0.0001; start()');
  await wait("!!find('record-mic-test') && !host.querySelector('.mic-take').hidden");
  await js('document.fonts.ready.then(()=>true)');
  const count = requests.length;
  await js(`
    const record = find('record-mic-test'), play = find('play-mic-test');
    const during = host.querySelector('input[type=range]');
    record.click();
  `);
  assert.equal(await js("requested.noiseSuppression"), false);
  await wait("host.querySelector('progress').value > 0.1");
  await js("testerContext.suspend()");
  await wait("host.innerText.includes('Recording interrupted')");
  // A browser left suspended cannot produce a take. Retry only after a
  // fresh press, even if a stale resume() finally resolves.
  await js("let release; testerContext.resume=()=>new Promise(done=>{release=done;});record.click()");
  await wait("host.innerText.includes('Resuming audio')");
  await wait("host.innerText.includes('Recording interrupted')");
  await js("release();delete testerContext.resume");
  assert.deepEqual(await js("[record.getAttribute('aria-disabled'),play.hidden,testerContext.state]"), [null,true,'suspended']);
  await js(`
    record.click(); record.click(); play.click(); test.setGain(saved = 0.9);
  `);
  assert.deepEqual(await js("[record.getAttribute('aria-disabled'), starts.length, play.hidden, during.value]"), ['true',0,true,'75']);
  await wait('!play.hidden');
  assert.match(await js('host.innerText'), /Very quiet recording/);
  assert.match(await js('host.innerText'), /Both versions include echo cancellation/);
  assert.match(await js('host.innerText'), /did not confirm the requested automatic gain/);
  assert.equal(await js("during.value"), '90');
  assert.ok(await js("details().scrollWidth <= details().clientWidth + 1"));
  assert.ok(await js(`
    document.body.id = 'settings-editor'; host.dataset.settings = 'media';
    const colour = id => getComputedStyle(find(id)).backgroundColor;
    const distinct = colour('test-with-strong') !== colour('test-without-strong');
    document.body.id = ''; delete host.dataset.settings; distinct;
  `), 'the selected version must remain visible inside Settings');
  assert.equal(await js('starts.length'), 0);
  assert.deepEqual(requests.slice(count), []);
  await js("route = 'gone'; play.click()");
  await wait("host.innerText.includes('Could not play on that output')");
  assert.deepEqual(await js("route=''; [routes, starts]"), [['gone'],[]]);
  await js("click('test-without-strong');play.click()");
  await wait("starts.length===2 && host.querySelector('progress').value > 0.1");
  const pair = await js("click('test-with-strong');starts");
  assert.equal(pair[0][0],pair[1][0]);
  assert.equal(pair[1][1],240000);
  assert.equal(await js("find('test-with-strong').getAttribute('aria-pressed')"),'true');
  await js('paused = true');
  await wait("play.textContent === 'Play'");
  assert.match(await js('host.innerText'), /system controls playback routing/);
  assert.equal(await js("play.click(); starts.length"),2);
  await js("paused = false; play.click()");
  await wait('starts.length===4');
  assert.deepEqual(requests.slice(count), []);
  await js("md.dispatchEvent(new Event('devicechange'))");
  assert.equal(await js("play.textContent"), 'Play');
  await js("record.click(); disconnect(); record.click();play.click()");
  await wait("!!find('test-default-input')");
  assert.deepEqual(await js("[track.readyState, test.isRunning(), starts.length, !!find('record-mic-test')]"), ['ended',false,4,false]);
  assert.match(await js('host.innerText'), /Recording discarded/);
  // A replaced default cannot be opened by a stale one-tap action.
  await js("inputs.reverse(); click('test-default-input')");
  await wait("find('test-default-input').textContent.includes('Second mic')");
  assert.equal(await js("opened.length"),2);
  await js("click('choose-test-input'); const pick=host.querySelector('select'); pick.value='desk'; pick.dispatchEvent(new Event('change'));");
  assert.equal(await js("opened.length"),2);
  await js("click('test-selected-input')");
  await wait("!!find('record-mic-test')");
  assert.deepEqual(await js("[opened.at(-1), find('play-mic-test').hidden]"), ['desk',true]);
  await js("disconnect()");
  await wait("!!find('test-default-input')");
  await js("click('test-default-input')");
  await wait("!!find('record-mic-test')");
  await js('testerContext.suspend()');
  await js("testerContext.resume=()=>new Promise(done=>{release=done;});click('record-mic-test');life.abort();release()");
  assert.deepEqual(await js("[track.readyState, opened.at(-1), test.isRunning(), details().childElementCount]"), ['ended','aux',false,0]);
  await js("forceSuppression=true;const forced=makeTester({getDeviceId:()=> 'aux'});host.replaceChildren(forced.element);start()");
  await wait("host.innerText.includes('kept noise suppression on')");
  assert.deepEqual(await js("[requested.noiseSuppression, !!find('record-mic-test').offsetWidth]"), [false,false]);
  await js("forced.stop();forceSuppression=false");
  await js("window.AudioWorkletNode=undefined; const fallback=makeTester({getDeviceId:()=> 'aux'}); host.replaceChildren(fallback.element);start()");
  await wait("host.innerText.includes('Live meter only')");
  assert.deepEqual(await js("[!!find('record-mic-test').offsetWidth, host.querySelector('.mic-meter').hidden]"), [false,false]);
  await js('fallback.stop()');
  await js("oscillator.stop();ctx.close()");
  console.log('Private mic test, paired playback, level preview, route loss, device recovery and disposal passed.');
} finally {
  await browser?.close();
  server.close();
}
