// Exercise the shipped browser client against a disposable VM host, or a separately authorized public playtest.
// All visual and audio sources are generated in the browser. No screen picker or real device is used.
import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { startDevUi } from './dev-ui.mjs';
import { ContainerHost } from './browser/container.mjs';
import { launchBrowser } from './browser/cdp.mjs';
import { checkSimultaneousMedia } from './browser/public-playtest.mjs';
import { checkWorkspaceSettings } from './browser/workspace-settings.mjs';
import { pickFreeTcpPort, pickFreeUdpPort, pickLocalRtcIp } from './test-browser-media.mjs';

const isPublic = process.argv[2] === '--public';
let host;
const browsers = [];
const query = (s) => 'document.querySelector(' + JSON.stringify(s) + ')';
// End-to-end observations include the UI and the polling interval. Compare
// like-for-like runners only. Do not log the origin, account or message data.
function milestone(name, start) {
  if (!isPublic) console.log(`[journey] ${name} ${Math.round(performance.now() - start)} ms`);
}
async function until(label, fn, ms = 20000) {
  const end = Date.now() + ms;
  do {
    if (await fn()) return;
    await delay(120);
  } while (Date.now() < end);
  throw Error('Timed out waiting for ' + label);
}
// Who is online, and a sibling's share, follow each page's heartbeat (every
// 20 s, or a refresh), not an event: waits on them ask for a refresh at
// most every 2 s. Chat and access changes follow the host's events, with
// no refresh asked for.
function nudged(b, label, fn) {
  let last = 0;
  return until(label, async () => {
    if (Date.now() - last > 2000) {
      last = Date.now();
      await b.evaluate("window.dispatchEvent(new Event('noise:refresh'))");
    }
    return fn();
  }, 30000);
}
async function waitFor(b, label, js) {
  await until(label, () => b.evaluate(js));
}
// What a person does: the control (a selector, or { expr, label }) scrolled
// into view and settled, then a mouse click at its centre (a tap where the
// page has touch), which must land on it, not on something covering it.
async function click(b, sel) {
  const expr = typeof sel === 'string' ? query(sel) : sel.expr;
  const name = typeof sel === 'string' ? sel : sel.label;
  let last = null;
  let why = 'unavailable';
  try {
    await until('control ' + name + ' settled on screen', async () => {
      const r = await b.evaluate(`(() => {
        const el = ${expr};
        if (!el || !el.checkVisibility() || el.disabled) return { why: 'unavailable' };
        el.scrollIntoView({ block: 'nearest', inline: 'nearest' });
        const r = el.getBoundingClientRect(), x = r.left + r.width / 2, y = r.top + r.height / 2;
        const hit = document.elementFromPoint(x, y);
        if (!hit || !(hit === el || el.contains(hit))) {
          return { why: 'covered by ' + (hit ? hit.localName + (hit.id ? '#' + hit.id : '') + (typeof hit.className === 'string' && hit.className.trim() ? '.' + hit.className.trim().split(/\s+/).join('.') : '') : 'nothing') };
        }
        return { at: Math.round(x) + ',' + Math.round(y) };
      })()`);
      why = r.why || '';
      const settled = !!r.at && r.at === last;
      last = r.at || null;
      return settled;
    }, 10000);
  } catch {
    throw Error('Unavailable control ' + name + (why ? ' (' + why + ')' : ''));
  }
  const [x, y] = last.split(',').map(Number);
  if (await b.evaluate("matchMedia('(pointer: coarse)').matches")) {
    await b.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y }] });
    await b.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  } else {
    await b.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
    await b.send('Input.dispatchMouseEvent', { type: 'mousePressed', x, y, button: 'left', clickCount: 1 });
    await b.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x, y, button: 'left', clickCount: 1 });
  }
}
async function openGuest(name, url, loseReply = false, publicOrigin) {
  const b = await launchBrowser({ label: 'client-room', disableGpu: true });
  browsers.push(b);
  await b.send('Emulation.setDeviceMetricsOverride',{width:1200,height:800,deviceScaleFactor:1,mobile:false});
  // No 20 s fallback refresh: what the checks wait for comes from the host's
  // events (or a refresh a check asks for), never from the timer. The host
  // runs with NOISE_WEB_TEST_HOOKS=1, so its page honours the switch.
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: 'window.__noiseTest = { periodicRefresh: false };' });
  if (publicOrigin) {
    // Navigate without the credential. Check the final document's exact origin and
    // path again in the same JavaScript turn that fills its invite field.
    await b.navigate(publicOrigin + '/client/');
    await waitFor(b, 'entry ready', "document.querySelector('#entry-mode')?.onclick != null");
    await b.evaluate(`if (location.origin !== ${JSON.stringify(publicOrigin)} || location.pathname !== '/client/') throw Error('unexpected document');
      document.querySelector('#entry-mode').click();
      document.querySelector('#invite-link').value=${JSON.stringify(url)};
      document.querySelector('#login').requestSubmit();
      void 0`);
  } else {
    await b.navigate(url);
  }
  // The invite page (work package 11) checks the link with the host first.
  await waitFor(b, 'join form', query('#inv-card') + ".dataset.state==='valid'");
  assert.equal(await b.evaluate('location.hash'), '');
  if (loseReply)
    await b.evaluate(`const originalFetch=window.fetch.bind(window);
    window.fetch=async (url,options)=>{
      const r=await originalFetch(url,options);
      if(options?.body && JSON.parse(options.body).request.command.op==='join'){
        window.fetch=originalFetch;
        throw Error('Synthetic loss of join reply');
      }
      return r;
    }`);
  const submitName = () => b.evaluate(
    query('#inv-name') + '.value=' + JSON.stringify(name) + ';' +
      query('#inv-name') + ".dispatchEvent(new Event('input'));" +
      query('#inv-form') + '.requestSubmit()',
  );
  await submitName();
  if (loseReply) {
    await waitFor(
      b,
      'interrupted redemption',
      query('#inv-status') + ".textContent.includes('Synthetic loss')",
    );
    // The lost join spent the invite's only use; the stored secret finishes it.
    await b.navigate(url);
    await waitFor(b, 'join form again', query('#inv-card') + ".dataset.state==='valid' && " + query('#inv-terms') + ".textContent.includes('finishing your earlier join')");
    await submitName();
  }
  // A burst can outlast the client's own busy retries; it then says "The host
  // is busy. Try again shortly.", and trying again is what a person does (a
  // join is keyed by its stored join secret, so it is the same join).
  for (let attempt = 1; ; attempt++) {
    await until('signed-in room controls', () => b.evaluate('!!' + query('[data-action=join-voice]') + ' || ' + query('#inv-status') + "?.textContent.includes('host is busy')"));
    if (await b.evaluate('!!' + query('[data-action=join-voice]'))) break;
    if (attempt >= 3) throw Error('Host stayed busy for ' + name);
    await new Promise((r) => setTimeout(r, 2000));
    await b.evaluate(query('#inv-form') + '.requestSubmit()');
  }
  return b;
}
async function invite(b) {
  await click(b, '#server-actions');
  await click(b, '#invite-friend');
  await click(b, '#make-invite');
  await waitFor(b, 'fresh invitation', query('#share-link') + '.value.length>0');
  const link = await b.evaluate(query('#share-link') + '.value');
  await click(b, '#close-invite');
  return link;
}
async function stubDevices(b, colour, game) {
  await b.evaluate(
    '(' +
      ((colour, game) => {
        const NativePeer = window.RTCPeerConnection;
        window.noiseSmokePeers = [];
        window.RTCPeerConnection = class extends NativePeer {
          constructor(...args) {
            super(...args);
            window.noiseSmokePeers.push(this);
          }
        };
        window.testMedia = { micRequests: 0, displayRequests: 0, tracks: [] };
        function tone(hz) {
          const ctx = new AudioContext(),
            oscillator = ctx.createOscillator(),
            output = ctx.createMediaStreamDestination();
          oscillator.frequency.value = hz;
          oscillator.connect(output);
          oscillator.start();
          ctx.resume();
          return output.stream.getAudioTracks()[0];
        }
        function remember(stream) {
          window.testMedia.tracks.push(...stream.getTracks());
          return stream;
        }
        Object.defineProperty(navigator.mediaDevices,'enumerateDevices',{
          value: async () => [{kind:'audioinput',label:'Synthetic microphone',deviceId:'synthetic-mic'}],
        });
        Object.defineProperty(navigator.mediaDevices, 'getUserMedia', {
          value: async () => {
            testMedia.micRequests++;
            if (testMedia.denyMic) throw new DOMException('Denied','NotAllowedError');
            return remember(new MediaStream([tone(370)]));
          },
        });
        Object.defineProperty(navigator.mediaDevices, 'getDisplayMedia', {
          value: async () => {
            testMedia.displayRequests++;
            const canvas = document.createElement('canvas');
            canvas.width = 320;
            canvas.height = 180;
            const ctx = canvas.getContext('2d');
            let x = 0;
            const paint = () => {
              ctx.fillStyle = colour;
              ctx.fillRect(0, 0, 320, 180);
              ctx.fillStyle = '#fff';
              ctx.fillRect(x++ % 250, 115, 40, 28);
            };
            paint();
            setInterval(paint, 50);
            const stream = canvas.captureStream(20);
            if (game) stream.addTrack(tone(720));
            return remember(stream);
          },
        });
      }).toString() +
      ')(' +
      JSON.stringify(colour) +
      ',' +
      JSON.stringify(game) +
      ')',
  );
}
const roomRoot =
  '(window.noiseSmokeRoom ? window.noiseSmokeRoom() : document.querySelector(".live-room"))';
// The room's controls in the sidebar as a person reaches them, by click():
// its row joins; its share button shows while the pointer is over the room,
// so the pointer goes there first; its stream rows stay hidden there, and a
// member's LIVE tag watches: the member of the first stream row whose watch
// action matches the selector (a sharer outside voice has a row too).
async function roomClick(b, sel) {
  const inRoom = (s) => roomRoot + '.querySelector(' + JSON.stringify(s) + ')';
  if (sel === '[data-action=share-screen]') {
    const [x, y] = await b.evaluate(`(() => {
      const row = ${inRoom('.voice-channel')};
      row.scrollIntoView({ block: 'nearest' });
      const r = row.getBoundingClientRect();
      return [Math.round(r.left + r.width / 2), Math.round(r.top + r.height / 2)];
    })()`);
    await b.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
  }
  if (sel.startsWith('[data-action=watch-stream]')) {
    const member = await b.evaluate(inRoom('.media-source[data-member-id] ' + sel) + ".closest('.media-source').dataset.memberId");
    // Watching folds the channel list into the rail (rc.3 W14) and the
    // stream focus filmstrip has no Watch: Show channels brings the list,
    // with its LIVE tags, back.
    if (await b.evaluate("document.body.dataset.navFolded === 'true'")) await click(b, '#nav-toggle');
    // The tag toggles that member's watch: wait until it took, so a next
    // click picks its stream by the new state.
    const pressed = inRoom('.media-source[data-member-id="' + member + '"] [data-action=watch-stream]') + "?.getAttribute('aria-pressed')";
    const before = await b.evaluate(pressed);
    await click(b, { expr: inRoom('.occupant-live-tag[data-member-id="' + member + '"]'), label: 'the LIVE tag of member ' + member });
    await waitFor(b, 'member ' + member + '’s watch toggled', pressed + ' !== ' + JSON.stringify(before));
    return;
  }
  await click(b, { expr: inRoom(sel), label: 'the room’s ' + sel });
}
// Simulate an encoder a WebView lists but refuses on the transceiver.
// Only the sender capabilities and the preview's decoder estimates are
// synthetic. Signalling, H.264 fallback, sound and playback use the host.
async function refuseHevcOnce(page) {
  await page.evaluate(`(() => {
    const caps = RTCRtpSender.getCapabilities.bind(RTCRtpSender);
    RTCRtpSender.getCapabilities = kind => {
      const result = caps(kind);
      if (kind === 'video') result.codecs.unshift({mimeType:'video/H265',clockRate:90000});
      return result;
    };
    navigator.mediaCapabilities.encodingInfo = async ({video}) => ({
      supported:true, smooth:true, powerEfficient:/^video\\/(H264|H265)/i.test(video.contentType),
    });
    const request = window.fetch;
    window.fetch = async (url, opts) => {
      const res = await request(url, opts);
      if (url !== '/api/v1/request' || !res.ok || !opts?.body) return res;
      const {area,command} = JSON.parse(opts.body).request;
      if (area !== 'streaming' || command.op !== 'preview') return res;
      const data = await res.json();
      data.result.decoders = [{member_id:42,state:'hardware'}];
      data.result.decoder_states = {h265:['hardware'],h264:['hardware']};
      return Response.json(data);
    };
    window.codecAttempts = [];
    const select = RTCRtpTransceiver.prototype.setCodecPreferences;
    RTCRtpTransceiver.prototype.setCodecPreferences = function(codecs) {
      const type = codecs[0].mimeType.toLowerCase();
      if (type.startsWith('video/')) codecAttempts.push(type);
      if (type === 'video/h265') throw new DOMException('fixture','InvalidModificationError');
      return select.call(this,codecs);
    };
  })()`);
}
async function startShare(b, audio, fallback = false) {
  await roomClick(b, '[data-action=share-screen]');
  // W239: browser shares go live straight after the picker unless a wider-sound
  // confirmation sheet opens (or an older embedded client still shows the sheet).
  const liveExpr =
    '((r, t) => (r.querySelector("[data-action=share-screen]")?.title ?? "").includes(t) || r.textContent.includes(t))(' +
    roomRoot +
    ',' +
    JSON.stringify(audio ? 'Sharing picture and source audio' : 'Sharing picture only') +
    ')';
  await waitFor(b, 'share confirmation or live share', query('.stream-sheet[open] .submit') + ' || (' + liveExpr + ')');
  if (await b.evaluate('!!' + query('.stream-sheet[open] .submit'))) {
    if (fallback) await waitFor(b, 'HEVC auto preview', "document.querySelector('.codec-estimate')?.textContent === 'Auto · H265'");
    await click(b, '.stream-sheet .submit');
  }
  await waitFor(b, 'share connected with expected audio', liveExpr);
}
async function joinVoice(b) {
  if (await b.evaluate("document.querySelector('[data-action=join-from-watch]')?.checkVisibility()"))
    await click(b, '[data-action=join-from-watch]');
  else await roomClick(b, '[data-action=join-voice]');
  // W238: first join on a device opens the compact card; later joins connect at once.
  const connected = query('.media-call') + "?.textContent.includes('Voice connected')";
  await waitFor(b, 'join prompt or voice connected', "document.querySelector('.join-prompt')?.checkVisibility() || (" + connected + ')');
  if (await b.evaluate("document.querySelector('.join-prompt')?.checkVisibility()")) {
    if (await b.evaluate("!!document.querySelector('.join-prompt [data-action=confirm-voice]')"))
      await click(b, '.join-prompt [data-action=confirm-voice]');
    else {
      await click(b, '.join-options > :first-child');
      await click(b, '.join-actions button:last-child');
    }
  }
  await waitFor(b, 'voice connected', connected);
}
async function workspaceScreenshot(browser, name) {
  const directory = process.env.NOISE_WORKSPACE_SCREENSHOTS;
  if (!directory || isPublic) return;
  const {data} = await browser.send('Page.captureScreenshot', {format:'png'});
  await mkdir(directory, {recursive:true});
  await writeFile(join(directory, name + '.png'), Buffer.from(data, 'base64'));
}
async function exerciseMedia(a, b, c) {
  await Promise.all([
    stubDevices(a, '#cb3c24', true),
    stubDevices(b, '#1d4bc7', false),
    stubDevices(c, '#222', false),
  ]);
  const fallback = !isPublic && process.argv.includes('--codec-fallback');
  if (fallback) await refuseHevcOnce(a);
  await startShare(a, true, fallback);
  if (fallback) {
    assert.deepEqual(await a.evaluate('codecAttempts'), ['video/h265','video/h264']);
    assert.equal(await a.evaluate('testMedia.displayRequests'), 1);
    console.log('Passed HEVC rejection and automatic H.264 retry on the same capture.');
  }
  await startShare(b, false);
  const textChannel = '#channels .channel-section > button[data-id]';
  await c.evaluate("document.getElementById('message').value='Keep this draft'");
  await c.evaluate("window.dispatchEvent(new Event('noise:refresh'))");
  await waitFor(
    c,
    'two share offers',
    roomRoot + ".querySelectorAll('[data-action=watch-stream]').length===2",
  );
  const watching = performance.now();
  await roomClick(c,'[data-action=watch-stream]');
  await roomClick(c, '[data-action=watch-stream][aria-pressed=false]');
  await waitFor(
    c,
    'two independently advancing videos',
    "[...document.querySelectorAll('.media-tile video')].filter(v=>v.videoWidth===320 && v.getVideoPlaybackQuality().totalVideoFrames>8).length===2",
  );
  milestone('watch to two advancing pictures', watching);
  const frames = await c.evaluate(`[...document.querySelectorAll('.media-tile video')].map(v=>{
    const canvas=document.createElement('canvas');canvas.width=canvas.height=1;
    const ctx=canvas.getContext('2d');ctx.drawImage(v,100,30,1,1,0,0,1,1);
    return [...ctx.getImageData(0,0,1,1).data].slice(0,3);
  })`);
  assert.ok(frames.some(([r, g, b]) => r > b * 2));
  assert.ok(frames.some(([r, g, b]) => b > r * 2));
  assert.equal(await c.evaluate('testMedia.micRequests+testMedia.displayRequests'), 0);
  // Watch is the gesture: the stream's own audio plays with the picture
  // (v2.0.0), and its tile's speaker says so.
  await waitFor(
    c,
    'game audio on with the picture',
    "[...document.querySelectorAll('.media-tile .stream-speaker')].some(b=>b.getAttribute('aria-pressed')==='true' && b.textContent==='Game audio on · Mute')",
  );
  await waitFor(
    c,
    'game audio playback',
    "[...document.querySelectorAll('#room-media audio')].some(a=>a.currentTime>0.3)",
  );
  await joinVoice(a);
  await joinVoice(c);
  await a.evaluate("window.dispatchEvent(new Event('noise:refresh'))");
  await waitFor(a,'voice grid has participants and two offered streams',
    "document.querySelectorAll('.voice-stage .share-offer').length===2 && document.querySelectorAll('.voice-stage .voice-participant').length>=2");
  await waitFor(a, 'grid previews the local share, offers no Watch on it and names the other Watch action',
    "document.querySelector('.share-offer-preview')?.videoWidth===320 && [...document.querySelectorAll('.voice-stage .share-offer')].every(tile=>{const own=tile.querySelector('.nm').textContent.includes('(you)'), watch=tile.querySelector('[data-action=watch-stream]'); return own ? !watch : watch?.getAttribute('aria-label')?.includes(tile.querySelector('.nm').firstChild.textContent)})");
  await workspaceScreenshot(a,'web-grid');
  await c.evaluate("window.dispatchEvent(new Event('noise:refresh'))");
  await waitFor(
    c,
    'game and voice playback',
    "[...document.querySelectorAll('#room-media audio')].filter(a=>a.currentTime>0.3).length>=2",
  );
  await checkSimultaneousMedia(a, c, { click, until });
  await waitFor(c,'viewer has an avatar tile beside stream tiles',
    "document.querySelector('.voice-stage')?.checkVisibility() && !!document.querySelector('.voice-participant .avatar')");
  await workspaceScreenshot(c,'voice-room');
  await c.evaluate("window.originalPlayers = [...document.querySelectorAll('.media-tile video')]");
  await click(c, '#stage-view-grid');
  await waitFor(c, 'grid selected with both stream subscriptions retained',
    "document.querySelector('#stage-view-grid').getAttribute('aria-pressed')==='true' && originalPlayers.length===2 && originalPlayers.every(v=>v.isConnected && !v.paused)");
  await click(c, '#stage-view-stream');
  await waitFor(c, 'stream view restores the same players',
    "document.querySelector('#stage-view-stream').getAttribute('aria-pressed')==='true' && originalPlayers.every(v=>v.checkVisibility() && !v.paused)");
  await click(c,textChannel);
  // O11: the voice panel's status button returns to the call (older clients used [data-action=return-to-voice]).
  const returnToVoice = '[data-action=return-to-voice], #voice-dock .vc-status';
  await waitFor(c,'text draft and active call after leaving the room view',
    `document.getElementById('message').value==='Keep this draft' && document.getElementById('compose-form').checkVisibility() && !document.querySelector('.voice-stage').checkVisibility() && !!document.querySelector(${JSON.stringify(returnToVoice)})?.checkVisibility()`);
  await workspaceScreenshot(c,'text-channel');
  const returning = performance.now();
  await click(c,returnToVoice);
  assert.ok(await c.evaluate("originalPlayers.every(v => v.isConnected && !v.paused && v.checkVisibility()) && testMedia.micRequests===1"));
  // A frozen media element can be connected, visible and unpaused. Require
  // fresh frames on both original players after returning from chat.
  const displayed = 'originalPlayers.map(v => { const q = v.getVideoPlaybackQuality(); return q.totalVideoFrames - q.droppedVideoFrames; })';
  const counts = await c.evaluate(displayed);
  assert.equal(counts.length, 2);
  await waitFor(c, 'both streams resume after returning from chat',
    `originalPlayers.every(v => v.isConnected && v.checkVisibility() && !v.paused) &&
      ${displayed}.every((n, i) => n >= ${JSON.stringify(counts)}[i] + 3)`);
  milestone('return from chat to three more frames on each stream', returning);
  await click(c, '[data-action=dock-mute]');
  assert.equal(
    await c.evaluate(query('[data-action=dock-mute]') + ".getAttribute('aria-pressed')"),
    'true',
  );
  await click(c, '[data-action=dock-deafen]');
  assert.ok(await c.evaluate("[...document.querySelectorAll('#room-media audio')].every(el => el.muted)"));
  await click(c, '[data-action=dock-deafen]');
  assert.ok(await c.evaluate("[...document.querySelectorAll('#room-media audio')].every(el => !el.muted)"));
  assert.equal(await c.evaluate(query('[data-action=dock-mute]') + ".getAttribute('aria-pressed')"), 'true');
  await click(c, '[data-action=input-device]');
  await waitFor(c,'accessible audio controls',query('.voice-popover') + ".matches(':popover-open')");
  assert.equal(await c.evaluate(query('.voice-popover [role=meter]') + '.hidden'), true);
  await c.evaluate(`const device=document.querySelector('.voice-popover select'); device.value='synthetic-mic'; device.dispatchEvent(new Event('change'))`);
  await waitFor(c,'replaced microphone released without leaving call', "testMedia.micRequests===2 && testMedia.tracks[0].readyState==='ended' && document.querySelector('#voice-dock').textContent.includes('Voice connected')");
  const peersBeforeTest = await c.evaluate('window.noiseSmokePeers.length');
  await click(c, '.voice-popover [data-action=test-mic]');
  await waitFor(c,'local mic test shows live accessible level', "!document.querySelector('.voice-popover [role=meter]').hidden && Number(document.querySelector('.voice-popover [role=meter]').getAttribute('aria-valuenow')) > 20");
  assert.equal(await c.evaluate('window.noiseSmokePeers.length'), peersBeforeTest);
  await c.send('Input.dispatchKeyEvent', {type:'keyDown', key:'Escape', code:'Escape', windowsVirtualKeyCode:27});
  await c.send('Input.dispatchKeyEvent', {type:'keyUp', key:'Escape', code:'Escape', windowsVirtualKeyCode:27});
  await waitFor(c,'closing voice popover stops mic test and releases track', "document.querySelector('.voice-popover [role=meter]').hidden && testMedia.tracks.at(-1).readyState==='ended'");
  await click(c, '[data-action=dock-leave]');
  await waitFor(c, 'microphone released', "testMedia.tracks.every(t=>t.readyState==='ended')");
  assert.equal(await c.evaluate("document.querySelectorAll('.media-tile video').length"), 2);
  // Check devices on a real first-time join card (Blue has not joined voice yet).
  await b.evaluate("testMedia.denyMic = true");
  await roomClick(b, '[data-action=join-voice]');
  await waitFor(b, 'first-time join card for device check', "document.querySelector('.join-prompt')?.checkVisibility()");
  await click(b, '[data-action=check-devices]');
  await click(b, '.join-prompt [data-action=test-mic]');
  await waitFor(b,'mic test reports denied input', "document.querySelector('.join-prompt .mic-test-status')?.dataset.state==='error' && document.querySelector('.join-prompt [role=meter]').hidden");
  await click(b, '.join-prompt [data-action=test-done]');
  await click(b, '.join-prompt [data-action=close-join], .join-actions button:first-child');
  await b.evaluate("testMedia.denyMic = false");
  // W238: Viewer already chose mic on this device, so Join voice tries the mic
  // in one click and falls back to Listen only with recovery when blocked.
  await c.evaluate("testMedia.denyMic = true");
  await click(c, '[data-action=join-from-watch]');
  const deniedListening = "document.querySelector('.call-state')?.dataset.issue === 'denied' && document.querySelector('#voice-dock').textContent.includes('Listening')";
  await waitFor(c, 'join prompt or denied listening', "document.querySelector('.join-prompt')?.checkVisibility() || (" + deniedListening + ')');
  if (await c.evaluate("document.querySelector('.join-prompt')?.checkVisibility()")) {
    if (await c.evaluate("!!document.querySelector('.join-prompt [data-action=confirm-voice]')"))
      await click(c, '.join-prompt [data-action=confirm-voice]');
    else {
      await click(c, '.join-options > :first-child');
      await click(c, '.join-actions button:last-child');
    }
  }
  await waitFor(c,'microphone refusal joins listening with recovery', deniedListening);
  const listenerName = await c.evaluate(query('#user-name') + '.textContent');
  const listenerInRoom = `[...document.querySelectorAll('.voice-participant > strong')].some(n => [...n.childNodes].some(node => node.nodeType === Node.TEXT_NODE && node.textContent === ${JSON.stringify(listenerName)}))`;
  // Rosters follow the host's presence events: no refresh asked for.
  await until('another client sees the listen-only participant', () => a.evaluate(listenerInRoom), 10000);
  await c.send('Emulation.setDeviceMetricsOverride',{width:390,height:844,deviceScaleFactor:1,mobile:true});
  // The phone's call screen has Back to chat (no channel drawer button, and
  // its people are on the stage); over the chat the call stays as the call
  // pill, which leaves it.
  await waitFor(c,'mobile call screen',"document.body.dataset.channelKind==='voice' && " + query('#call-back') + '.checkVisibility() && !' + query('#nav-toggle') + '.checkVisibility()');
  await click(c,'#call-back');
  await waitFor(c,'mobile Back to chat shows a text channel',"document.body.dataset.channelKind==='text' && " + query('#nav-toggle') + '.checkVisibility()');
  // On a phone the chat's Members is under More (the header has Invite).
  await click(c,'#head-more');
  await click(c,{ expr: "[...document.querySelectorAll('#head-menu button')].find(b=>b.textContent==='Members')", label: 'More: Members' });
  await waitFor(c,'online members in mobile drawer',query('#online-members') + '.checkVisibility()');
  await click(c,'#people-close');
  // This listener denied microphone access. Keep the specific recovery state
  // visible over chat as well as a way to enable the mic.
  await waitFor(c, 'mobile call pill shows the denied mic over chat',
    query('#call-pill') + '.checkVisibility() && ' + query('#call-pill-open') + ".textContent.includes('Mic blocked') && " +
    query('#call-pill-mute') + ".getAttribute('aria-label') === 'Turn on microphone'");
  await click(c,'#call-pill-leave');
  await waitFor(c,'call pill gone after leaving',"document.body.dataset.call==='none' && !" + query('#call-pill') + '.checkVisibility()');
  await until('leaving voice removes the listener while keeping them online', async () => {
    await a.evaluate("window.dispatchEvent(new Event('noise:refresh'))");
    return a.evaluate(`!(${listenerInRoom}) && [...document.querySelectorAll('#online-members .member')].some(m => m.lastChild.textContent === ${JSON.stringify(listenerName)})`);
  });
  await c.send('Emulation.setDeviceMetricsOverride',{width:1200,height:800,deviceScaleFactor:1,mobile:false});
  await roomClick(b, '[data-action=share-screen]');
  await click(b, '.sharing-menu:popover-open .danger');
  assert.ok(await b.evaluate("testMedia.tracks.every(t=>t.readyState==='ended')"));
  await nudged(c, 'remaining share after sibling stops', async () => {
    return await c.evaluate("document.querySelectorAll('.media-tile video').length===1");
  });
}
async function startContainer() {
  const image = process.argv.slice(2).find((arg, i, arr) => !arg.startsWith('--') && arr[i - 1] !== '--binary');
  host = new ContainerHost(image || 'noise-relay:client-rc');
  const rtcIp = pickLocalRtcIp(),
    webPort = await pickFreeTcpPort(),
    rtcPort = await pickFreeUdpPort(rtcIp);
  const quicPort =
    process.env.NOISE_NATIVE_TRANSPORT === 'tcp'
      ? await pickFreeTcpPort()
      : await pickFreeUdpPort();
  const base = 'http://127.0.0.1:' + webPort;
  host.command('init');
  const bootstrap = JSON.parse(host.command('bootstrap')),
    pin = host.command('fingerprint').trim();
  const processHost = host.start({ quicPort, webPort, rtcPort, rtcIp, origin: base, gpu: false, testHooks: true });
  processHost.stdout.resume();
  let hostError = '';
  processHost.stderr.on('data', chunk => { hostError = (hostError + chunk).slice(-2000); });
  await until('VM host', async () => {
    try {
      return (await fetch(base + '/health')).ok;
    } catch {
      return false;
    }
  }).catch(error => { throw Error(error.message + (hostError ? '\n' + hostError : '')); });
  return { base, pin, bootstrap };
}

async function exerciseModeratorMove(a, c) {
  await stubDevices(a, '#c84b31', false);
  await stubDevices(c, '#2563eb', false);
  await c.evaluate(`(() => {
    window.__moveHeartbeats = [];
    const origFetch = window.fetch.bind(window);
    window.fetch = async (url, opts) => {
      if (url === '/api/v1/request' && typeof opts?.body === 'string') {
        try {
          const parsed = JSON.parse(opts.body);
          if (parsed?.request?.area === 'account' && parsed?.request?.command?.op === 'online_members') {
            window.__moveHeartbeats.push({
              voice_channel: parsed.request.command.voice_channel ?? null,
              voice: parsed.request.command.voice ? { ...parsed.request.command.voice } : null,
            });
          }
        } catch {}
      }
      return origFetch(url, opts);
    };
  })()`);
  const ownerApi = async (area, command) => a.evaluate(`(async () => {
    const sess = JSON.parse(sessionStorage.getItem('noise.web.session.v1') || '{}');
    const r = await fetch('/api/v1/request', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...(sess.pin ? { 'X-Noise-Server-Pin': sess.pin } : {}) },
      body: JSON.stringify({ session: sess.token, request: { area: ${JSON.stringify(area)}, command: ${JSON.stringify(command)} } }),
    });
    const d = await r.json();
    if (!d.ok) throw Error(d.error || 'request_failed');
    return d.result;
  })()`);
  const readHeartbeats = () => c.evaluate('window.__moveHeartbeats.slice()');
  const clearHeartbeats = () => c.evaluate('window.__moveHeartbeats.length = 0');

  await joinVoice(a);
  await joinVoice(c);
  const { members } = await ownerApi('account', { op: 'list_members' });
  const viewer = members.find((m) => m.display_name === 'Viewer');
  assert.ok(viewer, 'Viewer member found');

  // 1. Immediate move to a brand-new public voice room before destination reaches Viewer.
  await clearHeartbeats();
  const { channel_id: instantId } = await ownerApi('account', { op: 'create_channel', name: 'Instant Move', kind: 'voice', private: false });
  const moved1 = await ownerApi('account', { op: 'move_voice_member', member_id: viewer.member_id, channel_id: instantId });
  assert.equal(moved1.moved, true);
  await waitFor(c, 'Viewer connected in Instant Move', "document.querySelector('#voice-dock')?.textContent.includes('Voice connected') && document.querySelector('#voice-dock')?.textContent.includes('Instant Move')");
  const hbs1 = await readHeartbeats();
  assert.equal(hbs1.some((h) => h.voice_channel === null), false, `immediate move sent empty leave heartbeat: ${JSON.stringify(hbs1)}`);
  assert.ok(hbs1.some((h) => h.voice_channel === instantId && h.voice?.mode === 'mic'), `immediate move did not claim mic: ${JSON.stringify(hbs1)}`);
  await until('server lists Viewer with live mic in Instant Move', async () => {
    const p = await ownerApi('presence', { channel: instantId });
    return (p.voice_members || p.members || []).includes(viewer.member_id) &&
      (p.tracks || []).some((t) => t.member_id === viewer.member_id && t.kind === 'audio' && t.audio_kind === 'microphone');
  }, 15000);

  // 2. Immediate move preserving muted microphone.
  await click(c, '[data-action=dock-mute]');
  await waitFor(c, 'Viewer muted', "document.querySelector('[data-action=dock-mute]')?.getAttribute('aria-pressed') === 'true'");
  await clearHeartbeats();
  const { channel_id: mutedId } = await ownerApi('account', { op: 'create_channel', name: 'Muted Move', kind: 'voice', private: false });
  const moved2 = await ownerApi('account', { op: 'move_voice_member', member_id: viewer.member_id, channel_id: mutedId });
  assert.equal(moved2.moved, true);
  await waitFor(c, 'Viewer connected muted in Muted Move', "document.querySelector('#voice-dock')?.textContent.includes('Voice connected') && document.querySelector('#voice-dock')?.textContent.includes('Muted Move')");
  assert.equal(await c.evaluate("document.querySelector('[data-action=dock-mute]')?.getAttribute('aria-pressed')"), 'true');
  const hbs2 = await readHeartbeats();
  assert.equal(hbs2.some((h) => h.voice_channel === null), false, `muted immediate move sent empty leave heartbeat: ${JSON.stringify(hbs2)}`);
  assert.ok(hbs2.some((h) => h.voice_channel === mutedId && h.voice?.mode === 'muted'), `muted move did not claim muted: ${JSON.stringify(hbs2)}`);

  // 3. Delayed move (destination visible on Viewer + 1.5 s control case).
  const { channel_id: delayedId } = await ownerApi('account', { op: 'create_channel', name: 'Delayed Move', kind: 'voice', private: false });
  await waitFor(c, 'Delayed Move visible on Viewer', `!!document.querySelector('#voice-room-${delayedId}')`);
  await delay(1500);
  await clearHeartbeats();
  const moved3 = await ownerApi('account', { op: 'move_voice_member', member_id: viewer.member_id, channel_id: delayedId });
  assert.equal(moved3.moved, true);
  await waitFor(c, 'Viewer connected in Delayed Move', "document.querySelector('#voice-dock')?.textContent.includes('Voice connected') && document.querySelector('#voice-dock')?.textContent.includes('Delayed Move')");
  assert.equal(await c.evaluate("document.querySelector('[data-action=dock-mute]')?.getAttribute('aria-pressed')"), 'true');
  const hbs3 = await readHeartbeats();
  assert.equal(hbs3.some((h) => h.voice_channel === null), false, `delayed move sent empty leave heartbeat: ${JSON.stringify(hbs3)}`);

  // 4. Immediate move preserving Listen-only without opening microphone.
  await click(c, '[data-action=dock-leave]');
  await waitFor(c, 'Viewer left voice', "!document.querySelector('#voice-dock')?.textContent.includes('Voice connected')");
  // W238: after joining with mic, Join listening only lives in the room menu.
  await c.evaluate(`(() => {
    const row = ${roomRoot}.querySelector('.voice-channel');
    const r = row.getBoundingClientRect();
    row.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: r.left + r.width / 2, clientY: r.top + r.height / 2 }));
  })()`);
  await waitFor(c, 'room menu for listen-only', "document.querySelector('#notify-menu')?.matches(':popover-open')");
  if (await c.evaluate("[...document.querySelectorAll('#notify-menu button')].some(b => b.textContent.trim() === 'Join listening only')")) {
    await click(c, { expr: "[...document.querySelectorAll('#notify-menu button')].find(b => b.textContent.trim() === 'Join listening only')", label: 'Join listening only' });
  } else {
    await c.evaluate("document.querySelector('#notify-menu')?.hidePopover?.()");
    await roomClick(c, '[data-action=join-voice]');
    await waitFor(c, 'listen join prompt', "document.querySelector('.join-prompt')?.checkVisibility()");
    await click(c, '.join-options [data-option="2"]');
    await click(c, '.join-actions button:last-child');
  }
  await waitFor(c, 'Viewer listening', "document.querySelector('#voice-dock')?.textContent.includes('Listening only')");
  const micBefore = await c.evaluate('testMedia.micRequests');
  await clearHeartbeats();
  const { channel_id: listenId } = await ownerApi('account', { op: 'create_channel', name: 'Listen Move', kind: 'voice', private: false });
  const moved4 = await ownerApi('account', { op: 'move_voice_member', member_id: viewer.member_id, channel_id: listenId });
  assert.equal(moved4.moved, true);
  await waitFor(c, 'Viewer listening in Listen Move', "document.querySelector('#voice-dock')?.textContent.includes('Listening only') && document.querySelector('#voice-dock')?.textContent.includes('Listen Move')");
  assert.equal(await c.evaluate('testMedia.micRequests'), micBefore, 'Listen-only move must not open microphone');
  const hbs4 = await readHeartbeats();
  assert.equal(hbs4.some((h) => h.voice_channel === null), false, `Listen-only move sent empty leave heartbeat: ${JSON.stringify(hbs4)}`);
  assert.ok(hbs4.some((h) => h.voice_channel === listenId && h.voice?.mode === 'listen'), `Listen-only move did not claim listen: ${JSON.stringify(hbs4)}`);
  console.log('Passed real-server immediate & delayed moderator move checks (unmuted, muted, delayed, listen-only, zero empty leave heartbeats).');
}

async function runLocal() {
  const settingsOnly = process.argv.includes('--settings-only');
  const moderatorMoveOnly = process.argv.includes('--moderator-move');
  const index = process.argv.indexOf('--binary');
  let endpoint;
  if (index >= 0) {
    host = await startDevUi({ binary: process.argv[index + 1], port: 0, seed: 'unclaimed',
      testHooks: true, sessionFile: false, log: () => {} });
    endpoint = { base: host.hostBase, pin: host.bootstrap.pin, bootstrap: host.bootstrap };
  } else {
    endpoint = await startContainer();
  }
  const { base, pin, bootstrap } = endpoint;
  const a = await openGuest('Amber', base + '/client/#' + pin + '.' + bootstrap.invite, true);
  if (moderatorMoveOnly) {
    const c = await openGuest('Viewer', await invite(a));
    await exerciseModeratorMove(a, c);
    return;
  }
  const b = await openGuest('Blue', await invite(a));
  await checkWorkspaceSettings(a, b, base, { click, waitFor, until });
  if (settingsOnly) return;
  const c = await openGuest('Viewer', await invite(a));
  await click(b, '#open-settings');
  await click(b,'[data-page=profile]');
  await click(b, '#create-account');
  await b.evaluate(`document.querySelector('#account-username').value='blueplayer';
    document.querySelector('#account-password').value='generated-throwaway-password';
    document.querySelector('#account-form').requestSubmit()`);
  await waitFor(b, 'guest upgraded', query('#recovery-code') + '.value.length>=43');
  await click(b, '#account-close');
  await click(b, '#settings-close');
  await waitFor(b, 'closed dialog clears recovery code', query('#recovery-code') + ".value===''");
  await a.evaluate(`const transfer = new DataTransfer(), canvas = document.createElement('canvas');
    canvas.width=7;canvas.height=3;const picture=Uint8Array.from(atob(canvas.toDataURL().split(",")[1]),c=>c.charCodeAt(0));
    transfer.items.add(new File([picture],'synthetic.png',{type:'image/png'}));
    transfer.items.add(new File(['noise test'],'synthetic.txt',{type:'text/plain'}));
    document.querySelector('#attach-files').files=transfer.files;
    document.querySelector('#attach-files').dispatchEvent(new Event('change'));
    void 0`);
  await waitFor(a, 'local image preview', query('#draft-files img') + '?.naturalWidth===7');
  await click(a, '#send');
  await until('verified attachments at another member', async () => {
    return b.evaluate(
      query('#feed .attachment img') +
        '?.naturalWidth===7 && document.querySelector(\'#feed a[download="synthetic.txt"]\')!==null',
    );
  }, 30000);
  const connection ={ latency: 0, downloadThroughput: -1, uploadThroughput: -1 };
  await b.send('Network.enable');
  await b.send('Network.emulateNetworkConditions', { ...connection, offline: true });
  let reconnecting;
  try {
    await b.evaluate(`document.querySelector('#message').value='Queued from the VM test';
      document.querySelector('#compose-form').requestSubmit()`);
    await waitFor(
      b,
      'offline message queued',
      query('#feed') + ".textContent.includes('Queued from the VM test') && !navigator.onLine",
    );
    assert.equal(await b.evaluate(query('#online-members') + '.textContent'), 'Offline');
  } finally {
    reconnecting = performance.now();
    await b.send('Network.emulateNetworkConditions', { ...connection, offline: false });
  }
  await until('queued message delivered once after reconnect', async () => {
    return c.evaluate(query('#feed') + ".textContent.split('Queued from the VM test').length===2");
  }, 30000);
  milestone('reconnect to delivery on a second client', reconnecting);
  await c.evaluate('sessionStorage.clear()');
  const otherPin = (pin[0] === 'a' ? 'b' : 'a') + pin.slice(1);
  const mismatchedInvite = base + '/client/#' + otherPin + '.' + bootstrap.invite;
  await c.navigate(mismatchedInvite);
  await waitFor(
    c,
    'signed-in client checks invite fingerprint',
    query('#channel-description') +
      ".textContent.includes('fingerprint differs') && location.hash===''",
  );
  await c.navigate('about:blank');
  await c.navigate(mismatchedInvite);
  await waitFor(
    c,
    'a different host pin shows the key mismatch',
    query('#inv-card') +
      ".dataset.state==='mismatch' && !document.querySelector('#invite').hidden && document.querySelector('#panes').hidden",
  );
  await c.navigate(base + '/client/');
  await waitFor(c, 'remembered guest', query('#user-name') + ".textContent==='Viewer'");
  await waitFor(c, 'reconnected message restored with chat history',
    query('#feed') + ".textContent.includes('Queued from the VM test')");
  assert.equal(await c.evaluate(query('#feed') + ".textContent.split('Queued from the VM test').length - 1"), 1,
    'one queued message after closing and reopening the conversation');
  await exerciseMedia(a, b, c);
  await click(a, '#open-settings');
  await click(a, '[data-page=profile]');
  await click(a, '#logout');
  await waitFor(
    a,
    'sign-out cleanup',
    query('#entry') + ".hidden===false && !document.querySelector('#online-members').childElementCount && testMedia.tracks.every(t=>t.readyState==='ended')",
  );
  await nudged(b, 'signed out member drops out of the roster', async () => {
    return b.evaluate("[...document.querySelectorAll('#online-members .member:not(.is-offline)')].every(m => m.lastChild.textContent !== 'Amber') && document.querySelector('#online-members').textContent.includes('Viewer')");
  });
  await click(c, '#server-actions');
  await click(c, '#server-disconnect');
  await waitFor(
    c,
    'guest sign-out',
    query('#entry') + ".hidden===false && localStorage.getItem('noise.web.guest.v1')===null",
  );
  console.log(
    'Passed single-use invite retry, guest restore and upgrade, offline chat delivery, attachments, two distinct video streams, game audio, voice join/mute/leave, stop sharing and sign-out against the disposable host.',
  );
}

try {
  if (isPublic) {
    const { runPublic } = await import('./browser/public-playtest.mjs');
    await runPublic({ openGuest, exerciseMedia, waitFor, click, until, browsers });
  } else {
    await runLocal();
  }
} catch (e) {
  if (isPublic) {
    // Page exceptions, DOM, URLs and child process diagnostics can contain credentials.
    console.error('Public smoke failed. The last printed stage identifies the check.');
    process.exitCode = 1;
  } else {
    for (const b of browsers) {
      try {
        console.error(
          await b.evaluate(
            "['login-status','channel-description','room-media','rooms'].map(id=>document.getElementById(id)?.textContent?.trim().slice(0,400)).join(' | ') + ' | share control: ' + [...document.querySelectorAll('[data-action=share-screen]')].map(c=>c.title).join(' / ')",
          ),
        );
      } catch {}
    }
    throw e;
  }
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  await host?.close();
}
