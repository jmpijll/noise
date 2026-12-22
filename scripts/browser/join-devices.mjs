// W133–W138. Two isolated Chromium clients, synthetic routes and local WebRTC.
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { launchBrowser } from './cdp.mjs';

const server = createServer(async (req, res) => {
  if (req.url === '/') {
    res.setHeader('content-type','text/html');
    res.end('<!doctype html><meta charset="utf-8">' +
      ['tokens','client','live','room-media','mobile'].map(name => '<link rel="stylesheet" href="/'+name+'.css">').join('') +
      '<body><main class="voice-stage"><div class="join-area"></div></main>');
    return;
  }
  const file = /^\/[a-z0-9-]+\.(mjs|js|css|wasm|bin)$/.exec(req.url);
  if (file) {
    const dir = ['wasm','bin'].includes(file[1]) ? 'assets/voice-ns' : 'src/browser';
    res.setHeader('content-type', ({css:'text/css',wasm:'application/wasm',bin:'application/octet-stream'})[file[1]] || 'text/javascript');
    try { res.end(await readFile(new URL('../../'+dir+req.url, import.meta.url))); return; } catch {}
  }
  res.writeHead(404).end();
});
await new Promise(resolve => server.listen(0,'127.0.0.1',resolve));
const url = 'http://127.0.0.1:' + server.address().port;
const clients = [];
const start = async label => {
  const b = await launchBrowser({label,disableGpu:true});
  clients.push(b);
  await b.navigate(url);
  return code => b.evaluate(code);
};
const waitFor = async (js, condition, attempts = 100) => {
  for (let i=0; i<attempts; ++i) {
    if (await js(condition)) return;
    await new Promise(resolve => setTimeout(resolve,50));
  }
  assert.fail('Timed out waiting for '+condition);
};
try {
  const js = await start('join-devices');
  await js("import('/room-media.mjs').then(({RoomMedia, createPrivateMicTester}) => { Object.assign(window, {RoomMedia, createPrivateMicTester}); })");
  await js(`
    const noop = () => {}, get = s => document.querySelector(s);
    const action = id => get('[data-action="'+id+'"]');
    const click = id => action(id).click();
    const select = (name,id) => {
      const field = get('select[aria-label="'+name+'"]');
      field.value = id; field.dispatchEvent(new Event('change'));
    };
    const mic = (deviceId,label,groupId) => ({kind:'audioinput',deviceId,label,groupId});
    const out = (deviceId,label,groupId) => ({kind:'audiooutput',deviceId,label,groupId});
    let list = [mic('default','Default - Desk mic','desk'),mic('desk','Desk mic','desk'),
      mic('studio','Studio mic','studio'),out('speakers','Desk speakers','desk'),out('headset','Studio headphones','studio')];
    const md = navigator.mediaDevices;
    md.enumerateDevices = async () => list;
    const records = [];
    md.getUserMedia = async c => { records.push(c.audio.deviceId?.exact); throw new DOMException('Denied','NotAllowedError'); };
    const rm = Object.assign(Object.create(RoomMedia.prototype), {
      rooms:new Map([[1,{name:'Lounge'}]]), preferences:{joinMode:'mic',inputId:'desk',outputId:'speakers'},
      stage:get('main'), joinArea:get('.join-area'), viewerBar:{hidden:true}, notice:{}, outputId:'speakers',
      choiceKey:() => 'test.mode', drawStage:noop, redraw:noop, drawRejoinBar:noop, cue:noop,
      publishMuteState:noop, reportDesktopVoice:noop, listen:c => { c.listening = true; },
      setOutput:async (id,opts) => { if (opts.remember !== false) throw Error('persistent'); rm.outputId = id; },
    });
    localStorage.setItem('test.mode','mic');
    rm.showJoin(1); void 0;`);
  assert.equal(await js("get('.join-output b').textContent"), 'Desk speakers');
  await js(`get('[data-option="2"]').click(); get('.join-memory input').click(); click('forget-voice');
    click('check-devices'); select('Output','headset');`);
  assert.deepEqual(await js(`[get('.join-devices .remember input').checked,get('.join-devices > button').textContent,
    get('select[aria-label=Microphone]').value,records.length,rm.outputId]`), [false,'Use Studio mic','desk',0,'speakers']);
  await js(`get('.join-devices > button').click(); select('Output','speakers');`);
  assert.equal(await js("get('.join-devices > button').hidden"), true);
  await js(`select('Output','headset'); get('.join-devices .remember input').click();
    document.activeElement.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape', bubbles:true}));`);
  assert.deepEqual(await js(`[document.activeElement.dataset.action, get('.join-output b').textContent,
    get('.join-options small').textContent, get('.join-memory .remember').textContent, localStorage.getItem('test.mode')]`),
    ['listen-only','Studio headphones','Your mic opens: Studio mic · voice activity','Forget when I join','mic']);
  await js(`rm.dismissJoin();`);
  assert.deepEqual(await js('[rm.preferences.inputId,rm.preferences.outputId,rm.outputId,records.length]'), ['desk','speakers','speakers',0]);
  // Neither changing an output nor testing it should affect the active route.
  await js(`const originalSink = HTMLMediaElement.prototype.setSinkId;
    let sink = null;
    HTMLMediaElement.prototype.setSinkId = async id => { sink = id; };
    rm.showJoin(1); click('check-devices');`);
  assert.deepEqual(await js(`select('Output','headset'); click('test-output'); click('test-done');
    [sink,rm.outputId,records.length]`), ['headset','speakers',0]);
  await js(`rm.dismissJoin(); delete HTMLMediaElement.prototype.setSinkId;
    rm.outputId = ''; rm.showJoin(1); click('check-devices');`);
  assert.deepEqual(await js(`[get('select[aria-label=Output]').hidden,get('.join-devices').textContent.includes('system settings')]`), [true,true]);
  await js(`rm.dismissJoin(); HTMLMediaElement.prototype.setSinkId = originalSink;`);
  for (const [save,ok,writable] of [[false,true,true],[true,false,true],[true,true,false],[true,true,true]]) {
    await js(`rm.onVoiceChange = () => ${writable}; rm.onMicFeedback = message => rm.error = message;
      rm.call = null; rm.outputId = 'speakers'; rm.showJoin(1); get('[data-option="2"]').click();
      click('check-devices');`);
    await js(`select('Output','headset'); select('Microphone','studio');
      if (${save}) get('.join-devices .remember input').click();
      click('test-done'); click('listen-only');`);
    assert.deepEqual(await js('[rm.call.inputId,rm.outputId,rm.preferences.inputId,rm.preferences.outputId,records.length]'),
      ['studio','headset','desk','speakers',0]);
    await js(`rm.call.settled.done(${ok});`);
    assert.deepEqual(await js('[rm.preferences.inputId,rm.preferences.outputId]'), save && ok && writable ? ['studio','headset'] : ['desk','speakers']);
    if (!writable) assert.match(await js('rm.error'),/Could not save/);
  }
  const remote = await start('join-receiver');
  const gather = `const gathered = async pc => {
    if (pc.iceGatheringState !== 'complete') await new Promise(resolve => {
      pc.onicegatheringstatechange = () => { if (pc.iceGatheringState === 'complete') resolve(); };
    });
    return pc.localDescription.toJSON();
  }; const pc = new RTCPeerConnection(); const ctx = new AudioContext();`;
  const offer = await js(gather+`
    const dest = ctx.createMediaStreamDestination(), osc = ctx.createOscillator();
    osc.connect(dest); osc.start();
    const sendTrack = dest.stream.getAudioTracks()[0];
    rm.call = {channel:2, name:'Studio', sendTrack, connected:true, muted:false};
    pc.addTrack(sendTrack, dest.stream);
    pc.createOffer().then(offer => pc.setLocalDescription(offer)).then(() => gathered(pc));`);
  const answer = await remote(gather+`
    const audio = new Audio();
    pc.ontrack = e => { audio.srcObject = e.streams[0]; audio.play(); };
    const level = async () => [...(await pc.getStats()).values()].find(x => x.type === 'inbound-rtp')?.audioLevel;
    pc.setRemoteDescription(${JSON.stringify(offer)}).then(() => pc.createAnswer())
      .then(answer => pc.setLocalDescription(answer)).then(() => gathered(pc));`);
  await js(`pc.setRemoteDescription(${JSON.stringify(answer)})`);
  await js("rm.showJoin(1); click('check-devices');");
  await waitFor(remote,'level().then(n => n > 0.1)');
  assert.match(await js("get('.join-live').textContent"),/Studio can hear you/);
  await js("rm.setMuted = () => false; click('test-mic');");
  assert.deepEqual(await js("[records.length, sendTrack.enabled, get('.mic-test-status').textContent]"),
    [0,true,'Could not mute the call. Microphone test stopped.']);
  await js(`delete rm.setMuted; click('test-mic');`);
  assert.deepEqual(await js("[records.length,sendTrack.enabled,rm.call.muted,get('.mic-test-status').dataset.state]"), [1,false,true,'error']);
  await waitFor(remote,'level().then(n => n < 0.001)');
  await js(`const local = ctx.createMediaStreamDestination(); osc.connect(local);
    // Stand in for a connected headset. The replay still uses a real
    // MediaStreamDestination and the browser's audio element.
    HTMLMediaElement.prototype.setSinkId = async () => {};
    md.getUserMedia = async c => { if (sendTrack.enabled) throw Error('Live!');
    records.push(c.audio.deviceId.exact); return local.stream; };
    click('test-mic');`);
  await waitFor(js,"Number(get('[role=meter]').getAttribute('aria-valuenow')) > 10");
  assert.equal(await js("rm.setMuted(false)"), false);
  await new Promise(resolve => setTimeout(resolve,300));
  assert.equal(await remote('level().then(n => n < 0.001)'),true);
  async function checkPrivateReplay() {
    await js("click('record-mic-test')");
    await waitFor(js,"action('play-mic-test')?.checkVisibility()",190);
    assert.equal(await remote('level().then(n => n < 0.001)'),true);
    await js("click('play-mic-test')");
    await waitFor(js,"get('.mic-details progress')?.value > 0.15 && get('.mic-details progress').value < 5");
    assert.deepEqual(await js('[rm.setMuted(false),sendTrack.enabled,rm.call.muted]'), [false,false,true]);
    assert.equal(await remote('level().then(n => n < 0.001)'),true);
  }
  await checkPrivateReplay();
  assert.deepEqual(await js("click('test-done'); rm.dismissJoin(); [rm.call.muted,sendTrack.enabled,local.stream.getTracks()[0].readyState]"), [true,false,'ended']);
  await js(`const late = ctx.createMediaStreamDestination();
    let grant;
    md.getUserMedia = () => new Promise(resolve => { grant = resolve; });
    rm.showJoin(1); click('check-devices'); click('test-mic');
    document.activeElement.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape', bubbles:true}));
    grant(late.stream);`);
  assert.deepEqual(await js("[document.activeElement.dataset.action,rm.call.muted,sendTrack.enabled,late.stream.getTracks()[0].readyState]"),
    ['confirm-voice',true,false,'ended']);
  await js("rm.dismissJoin()");
  // The compact Settings control and the call popover use the same guard
  // as Check devices. Exercise each on a live peer connection.
  for (const compact of [true, false]) {
    await js(`{
      rm.setMuted(false);
      const owner = ${compact} ? rm : rm.call;
      window.testLife = new AbortController();
      window.check = owner[${compact} ? 'settingsTester' : 'popoverTester'] =
        createPrivateMicTester(rm,{ compact:${compact}, getDeviceId:() => 'desk', signal:testLife.signal });
      document.body.append(check.element);
      window.privateInput = ctx.createMediaStreamDestination();
      osc.connect(privateInput);
      window.opened = 0;
      md.getUserMedia = async () => { opened++; if (sendTrack.enabled) throw Error('Live!'); return privateInput.stream; };
    }`);
    await waitFor(remote,'level().then(n => n > 0.1)');
    assert.equal(await js("check.toggle.textContent.trim()"), 'Mute & test');
    assert.deepEqual(await js(`rm.setMuted = () => false; check.toggle.click(); delete rm.setMuted;
      [opened,sendTrack.enabled,check.status.dataset.state,!!rm.privateTester]`), [0,true,'error',false]);
    await js("check.toggle.click()");
    await waitFor(js,"Number(check.meter.getAttribute('aria-valuenow')) > 10");
    assert.deepEqual(await js("[opened,rm.privateTester===check,rm.setMuted(false),sendTrack.enabled]"), [1,true,false,false]);
    await waitFor(remote,'level().then(n => n < 0.001)');
    await checkPrivateReplay();
    if (!compact) {
      // Changing the output, unlike changing the test input, keeps the take.
      await js(`const outputControl = rm.deviceControl(rm.call,true);
        rm.setOutput = async id => { rm.privateTester.pausePlayback(); rm.outputId = id; };`);
      await waitFor(js,"rm.call.outputField.options.length > 1");
      await js("rm.call.outputField.value = 'speakers'; rm.call.outputField.dispatchEvent(new Event('change'))");
      assert.equal(await js("action('play-mic-test')?.textContent"), 'Play');
      await js("click('play-mic-test')");
      await waitFor(js,"get('.mic-details progress')?.value > 0.1 && action('play-mic-test').textContent.includes('Stop')");
    }
    assert.deepEqual(await js(`testLife.abort(); check.element.remove();
      [rm.call.muted,sendTrack.enabled,privateInput.stream.getTracks()[0].readyState,!!rm.privateTester]`), [true,false,'ended',false]);
    await js("delete rm.settingsTester; delete rm.call.popoverTester");
  }
  assert.deepEqual(await js(`rm.preferences.micGain=100; rm.call.gain=1;
    rm.onVoiceChange=()=>false;
    [rm.setGain(135,{requireSave:true}),rm.preferences.micGain,rm.call.gain,rm.call.muted]`), [false,100,1,true]);
  assert.deepEqual(await js(`[rm.setGain(115),rm.call.gain,rm.call.muted]`), [false,1.15,true]);
  assert.deepEqual(await js(`rm.onVoiceChange=()=>true;
    [rm.setGain(135),rm.preferences.micGain,rm.call.gain,rm.call.muted]`), [true,135,1.35,true]);
  // A moderator move can resume automatically between two roster updates.
  // Start testing during the gap and reuse the live peer for the new call.
  await js(`rm.call = null; rm.drawIssue = noop; rm.pendingMoveTimeoutMs = 30000;
    const movingTest = rm.settingsTester = createPrivateMicTester(rm,{ compact:true, getDeviceId:() => 'desk' });
    document.body.append(movingTest.element);
    rm.armMove({from:2,to:1,mode:'mic',muted:false});
    const moveInput=ctx.createMediaStreamDestination(); osc.connect(moveInput);
    md.getUserMedia = async () => moveInput.stream;`);
  assert.equal(await js("movingTest.toggle.textContent.trim()"), 'Mute & test');
  await js("movingTest.toggle.click()");
  await waitFor(js,"Number(movingTest.meter.getAttribute('aria-valuenow')) > 10");
  assert.deepEqual(await js(`rm.capture = call => { call.sendTrack = sendTrack; rm.applyTransmit(call); };
    [rm.pendingMove.muted,rm.completePendingMove(),rm.call.muted,sendTrack.enabled,movingTest.isRunning()]`),
    [true,true,true,false,false]);
  await new Promise(resolve => setTimeout(resolve,300));
  assert.equal(await remote('level().then(n => n < 0.001)'),true);
  await js("movingTest.element.remove(); delete rm.settingsTester; delete rm.capture;");
  await js(`pc.close(); rm.call = null; rm.preferences.inputId = 'missing'; rm.joinExplicit(1); void 0;`);
  await waitFor(js,"!!get('.join-missing')");
  assert.equal(await js("action('confirm-voice').textContent"),'Join with Desk mic');
  await js(`list[0] = mic('default','Default - Studio mic','studio'); click('confirm-voice');`);
  assert.deepEqual(await js("[!!rm.call,action('confirm-voice').textContent]"),[false,'Join with Studio mic']);
  await js("rm.deafened = true; click('confirm-voice')");
  assert.match(await js("get('.join-route-note').textContent"),/Undeafen/);
  await js("rm.deafened = false;");
  await js(`rm.capture = c => records.push(c.inputId); click('confirm-voice');`);
  assert.deepEqual(await js("[records.at(-1),rm.preferences.inputId,localStorage.getItem('test.mode')]"),['studio','missing','mic']);
  await js(`rm.call = null; list[0].groupId = ''; rm.joinExplicit(1); void 0;`);
  await waitFor(js,"!!get('.join-missing')");
  assert.deepEqual(await js(`select('Choose input','desk'); [!!rm.call,action('confirm-voice').disabled]`), [false,false]);
  assert.deepEqual(await js(`click('listen-only'); [rm.call.listening,rm.preferences.inputId,localStorage.getItem('test.mode')]`),
    [true,'missing','mic']);
  await js("rm.call = null; list = [mic('','','')]; rm.joinExplicit(1); void 0;");
  await waitFor(js,"!!get('.join-missing')");
  await js("[...get('.join-missing').querySelectorAll('button')].find(x => x.textContent === 'Check devices').click()");
  await waitFor(js,"!!get('.join-devices')");
  assert.equal(await js("!!rm.call"),false);
  console.log('W133–W138, W146, W160 join devices, WebRTC privacy during meter, recording and replay from all three entry points, and gain rollback passed.');
} finally {
  for (const client of clients) await client.close();
  server.close();
}
