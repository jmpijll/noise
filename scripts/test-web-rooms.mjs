// Exercise the shipped browser client against a disposable VM host, or a separately authorized public playtest.
// All visual and audio sources are generated in the browser. No screen picker or real device is used.
import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';
import { mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { ContainerHost } from './browser/container.mjs';
import { launchBrowser } from './browser/cdp.mjs';
import { checkSimultaneousMedia } from './browser/public-playtest.mjs';
import { checkWorkspaceSettings } from './browser/workspace-settings.mjs';
import { pickFreeTcpPort, pickFreeUdpPort, pickLocalRtcIp } from './test-browser-media.mjs';

const isPublic = process.argv[2] === '--public';
let host;
const browsers = [];
const query = (s) => 'document.querySelector(' + JSON.stringify(s) + ')';
async function until(label, fn, ms = 20000) {
  const end = Date.now() + ms;
  do {
    if (await fn()) return;
    await delay(120);
  } while (Date.now() < end);
  throw Error('Timed out waiting for ' + label);
}
async function waitFor(b, label, js) {
  await until(label, () => b.evaluate(js));
}
function click(b, sel) {
  return b.evaluate(`(() => {
    const el = ${query(sel)};
    if (!el || !el.checkVisibility() || el.disabled) throw Error('Unavailable control ' + ${JSON.stringify(sel)});
    el.scrollIntoView({block:'nearest'});
    el.click();
  })()`);
}
async function openGuest(name, url, loseReply = false, publicOrigin) {
  const b = await launchBrowser({ label: 'client-room', disableGpu: true });
  browsers.push(b);
  await b.send('Emulation.setDeviceMetricsOverride',{width:1200,height:800,deviceScaleFactor:1,mobile:false});
  if (publicOrigin) {
    // Navigate without the credential. Check the final document's exact origin and
    // path again in the same JavaScript turn that fills its invite field.
    await b.navigate(publicOrigin + '/client/');
    await waitFor(b, 'entry ready', "document.querySelector('#entry-mode')?.onclick != null");
    await b.evaluate(`if (location.origin !== ${JSON.stringify(publicOrigin)} || location.pathname !== '/client/') throw Error('unexpected document');
      document.querySelector('#entry-mode').click();
      document.querySelector('#invite-link').value=${JSON.stringify(url)};
      void 0`);
  } else {
    await b.navigate(url);
  }
  await waitFor(b, 'join form', query('#entry-title') + ".textContent==='Join this Noise host'");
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
  await b.evaluate(
    query('#display-name') +
      '.value=' +
      JSON.stringify(name) +
      ';' +
      query('#login') +
      '.requestSubmit()',
  );
  if (loseReply) {
    await waitFor(
      b,
      'interrupted redemption',
      query('#login-status') + ".textContent.includes('Synthetic loss')",
    );
    await b.navigate(url);
    await b.evaluate(
      query('#display-name') +
        '.value=' +
        JSON.stringify(name) +
        ';' +
        query('#login') +
        '.requestSubmit()',
    );
  }
  await waitFor(b, 'signed-in room controls', query('[data-action=join-voice]'));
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
async function roomClick(b, sel) {
  await b.evaluate(roomRoot + '.querySelector(' + JSON.stringify(sel) + ').click()');
}
async function startShare(b, audio) {
  await roomClick(b, '[data-action=share-screen]');
  await waitFor(
    b,
    'share connected with expected audio',
    roomRoot +
      '.textContent.includes(' +
      JSON.stringify(audio ? 'Sharing picture and source audio' : 'Sharing picture only') +
      ')',
  );
}
async function joinVoice(b) {
  await roomClick(b, '[data-action=join-voice]');

  await waitFor(b, 'voice connected', query('.media-call') + ".textContent.includes('In voice')");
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
  await startShare(a, true);
  await startShare(b, false);
  const textChannel = '#channels .channel-section > button[data-id]';
  await c.evaluate("document.getElementById('message').value='Keep this draft'");
  await click(c, '#refresh');
  await waitFor(
    c,
    'two share offers',
    roomRoot + ".querySelectorAll('[data-action=watch-stream]').length===2",
  );
  await roomClick(c,'[data-action=watch-stream]');
  await click(c,'.voice-stage .share-offer [data-action=watch-stream]');
  await waitFor(
    c,
    'two independently advancing videos',
    "[...document.querySelectorAll('.media-tile video')].filter(v=>v.videoWidth===320 && v.getVideoPlaybackQuality().totalVideoFrames>8).length===2",
  );
  const frames = await c.evaluate(`[...document.querySelectorAll('.media-tile video')].map(v=>{
    const canvas=document.createElement('canvas');canvas.width=canvas.height=1;
    const ctx=canvas.getContext('2d');ctx.drawImage(v,100,30,1,1,0,0,1,1);
    return [...ctx.getImageData(0,0,1,1).data].slice(0,3);
  })`);
  assert.ok(frames.some(([r, g, b]) => r > b * 2));
  assert.ok(frames.some(([r, g, b]) => b > r * 2));
  assert.equal(await c.evaluate('testMedia.micRequests+testMedia.displayRequests'), 0);
  await c.evaluate(
    "[...document.querySelectorAll('.media-tile button')].find(b=>!b.hidden && b.textContent==='Listen to game').click()",
  );
  await waitFor(
    c,
    'game audio playback',
    "[...document.querySelectorAll('#room-media audio')].some(a=>a.currentTime>0.3)",
  );
  await joinVoice(a);
  await joinVoice(c);
  await click(a, '#refresh');
  await waitFor(a,'voice grid has participants and two offered streams',
    "document.querySelectorAll('.voice-stage .share-offer').length===2 && document.querySelectorAll('.voice-stage .voice-participant').length>=2");
  await waitFor(a, 'grid previews the local share and names both watch actions',
    "document.querySelector('.share-offer-preview')?.videoWidth===320 && [...document.querySelectorAll('.voice-stage .share-offer')].every(tile=>tile.querySelector('[data-action=watch-stream]')?.getAttribute('aria-label')?.includes(tile.querySelector('.share-offer-title').textContent))");
  await workspaceScreenshot(a,'web-grid');
  await click(c, '#refresh');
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
    "document.querySelector('#stage-view-grid').getAttribute('aria-selected')==='true' && originalPlayers.length===2 && originalPlayers.every(v=>v.isConnected && !v.paused)");
  await click(c, '#stage-view-stream');
  await waitFor(c, 'stream view restores the same players',
    "document.querySelector('#stage-view-stream').getAttribute('aria-selected')==='true' && originalPlayers.every(v=>v.checkVisibility() && !v.paused)");
  await click(c,textChannel);
  await waitFor(c,'text draft and active call after leaving the room view',
    "document.getElementById('message').value==='Keep this draft' && document.getElementById('compose-form').checkVisibility() && !document.querySelector('.voice-stage').checkVisibility() && document.querySelector('[data-action=return-to-voice]').checkVisibility()");
  await workspaceScreenshot(c,'text-channel');
  await click(c,'[data-action=return-to-voice]');
  assert.ok(await c.evaluate("originalPlayers.every(v => v.isConnected && !v.paused && v.checkVisibility()) && testMedia.micRequests===1"));
  await click(c, '[data-action=mute-mic]');
  assert.equal(
    await c.evaluate(query('[data-action=mute-mic]') + ".getAttribute('aria-pressed')"),
    'true',
  );
  await click(c, '[data-action=deafen-audio]');
  assert.ok(await c.evaluate("[...document.querySelectorAll('#room-media audio')].every(el => el.muted)"));
  await click(c, '[data-action=deafen-audio]');
  assert.ok(await c.evaluate("[...document.querySelectorAll('#room-media audio')].every(el => !el.muted)"));
  assert.equal(await c.evaluate(query('[data-action=mute-mic]') + ".getAttribute('aria-pressed')"), 'true');
  await click(c, '[data-action=voice-controls]');
  await waitFor(c,'accessible audio controls',query('.voice-popover') + ".matches(':popover-open')");
  assert.equal(await c.evaluate(query('.voice-popover [role=meter]') + '.hidden'), true);
  await c.evaluate(`const device=document.querySelector('.voice-popover select'); device.value='synthetic-mic'; device.dispatchEvent(new Event('change'))`);
  await waitFor(c,'replaced microphone released without leaving call', "testMedia.micRequests===2 && testMedia.tracks[0].readyState==='ended' && document.querySelector('.media-call').innerText.includes('In voice')");
  const peersBeforeTest = await c.evaluate('window.noiseSmokePeers.length');
  await click(c, '.voice-popover [data-action=test-mic]');
  await waitFor(c,'local mic test shows live accessible level', "!document.querySelector('.voice-popover [role=meter]').hidden && Number(document.querySelector('.voice-popover [role=meter]').getAttribute('aria-valuenow')) > 20");
  assert.equal(await c.evaluate('window.noiseSmokePeers.length'), peersBeforeTest);
  await click(c, '[data-action=voice-controls]');
  await waitFor(c,'closing voice popover stops mic test and releases track', "document.querySelector('.voice-popover [role=meter]').hidden && testMedia.tracks.at(-1).readyState==='ended'");
  await click(c, '[data-action=leave-voice]');
  await waitFor(c, 'microphone released', "testMedia.tracks.every(t=>t.readyState==='ended')");
  assert.equal(await c.evaluate("document.querySelectorAll('.media-tile video').length"), 2);
  await c.evaluate("testMedia.denyMic = true");
  await roomClick(c,'[data-action=join-voice]');
  await waitFor(c,'microphone permission fallback', "document.querySelector('.media-setup')?.open");
  await click(c, '.media-setup [data-action=test-mic]');
  await waitFor(c,'mic test reports honest denied error', "document.querySelector('.media-setup .mic-test-status').dataset.state==='error' && document.querySelector('.media-setup [role=meter]').hidden");
  await click(c,'[data-action=listen-only]');
  await waitFor(c,'listen-only connection',query('.media-call') + ".textContent.includes('Listening')");
  const listenerName = await c.evaluate(query('#user-name') + '.textContent');
  const listenerInRoom = `[...document.querySelectorAll('.voice-participant > strong')].some(n => n.textContent === ${JSON.stringify(listenerName)})`;
  await until('another client sees the listen-only participant', async () => {
    await click(a,'#refresh');
    return a.evaluate(listenerInRoom);
  });
  await c.send('Emulation.setDeviceMetricsOverride',{width:390,height:844,deviceScaleFactor:1,mobile:true});
  await click(c,'#people-toggle');
  await waitFor(c,'online members in mobile drawer',query('#online-members') + '.checkVisibility()');
  await click(c,'#people-close');
  await click(c,'#nav-toggle');
  await click(c,textChannel);
  await waitFor(c,'mobile keeps active voice dock over chat',query('[data-action=deafen-audio]') + '.checkVisibility()');
  await click(c,'[data-action=leave-voice]');
  await until('leaving voice removes the listener while keeping them online', async () => {
    await click(a,'#refresh');
    return a.evaluate(`!(${listenerInRoom}) && [...document.querySelectorAll('#online-members .member')].some(m => m.lastChild.textContent === ${JSON.stringify(listenerName)})`);
  });
  await c.send('Emulation.setDeviceMetricsOverride',{width:1200,height:800,deviceScaleFactor:1,mobile:false});
  await roomClick(b, '[data-action=share-screen]');
  assert.ok(await b.evaluate("testMedia.tracks.every(t=>t.readyState==='ended')"));
  await until('remaining share after sibling stops', async () => {
    await click(c, '#refresh');
    return await c.evaluate("document.querySelectorAll('.media-tile video').length===1");
  });
}
async function runLocal() {
  const settingsOnly = process.argv[2] === '--settings-only';
  host = new ContainerHost(process.argv[settingsOnly ? 3 : 2] || 'noise-relay:client-rc');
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
  const processHost = host.start({ quicPort, webPort, rtcPort, rtcIp, origin: base, gpu: false });
  processHost.stdout.resume();
  processHost.stderr.resume();
  await until('VM host', async () => {
    try {
      return (await fetch(base + '/health')).ok;
    } catch {
      return false;
    }
  });
  const a = await openGuest('Amber', base + '/client/#' + pin + '.' + bootstrap.invite, true);
  const b = await openGuest('Blue', await invite(a));
  await checkWorkspaceSettings(a, b, base, { click, waitFor, until });
  if (settingsOnly) return;
  const c = await openGuest('Viewer', await invite(a));
  await click(b, '#open-settings');
  await click(b,'[data-page=connection]');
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
    await click(b, '#refresh');
    return b.evaluate(
      query('#feed .attachment img') +
        '?.naturalWidth===7 && document.querySelector(\'#feed a[download="synthetic.txt"]\')!==null',
    );
  });
  const connection = { latency: 0, downloadThroughput: -1, uploadThroughput: -1 };
  await b.send('Network.enable');
  await b.send('Network.emulateNetworkConditions', { ...connection, offline: true });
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
    await b.send('Network.emulateNetworkConditions', { ...connection, offline: false });
  }
  await until('queued message delivered once after reconnect', async () => {
    await click(c, '#refresh');
    return c.evaluate(query('#feed') + ".textContent.split('Queued from the VM test').length===2");
  });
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
    'different host pin keeps invite entry open',
    query('#entry-title') +
      ".textContent==='Join this Noise host' && !document.querySelector('#entry').hidden && !document.querySelector('#submit-login').disabled",
  );
  await c.navigate(base + '/client/');
  await waitFor(c, 'remembered guest', query('#user-name') + ".textContent==='Viewer'");
  await exerciseMedia(a, b, c);
  await click(a, '#open-settings');
  await click(a, '[data-page=connection]');
  await click(a, '#logout');
  await waitFor(
    a,
    'sign-out cleanup',
    query('#entry') + ".hidden===false && !document.querySelector('#online-members').childElementCount && testMedia.tracks.every(t=>t.readyState==='ended')",
  );
  await until('signed out member drops out of the roster', async () => {
    await click(b,'#refresh');
    return b.evaluate("!document.querySelector('#online-members').textContent.includes('Amber') && document.querySelector('#online-members').textContent.includes('Viewer')");
  });
  await click(c, '#server-actions');
  await click(c, '#server-disconnect');
  await waitFor(
    c,
    'guest sign-out',
    query('#entry') + ".hidden===false && localStorage.getItem('noise.web.guest.v1')===null",
  );
  console.log(
    'Passed single-use invite retry, guest restore and upgrade, offline chat delivery, attachments, dual distinct VP8 playback, game Opus, voice join/mute/leave, stop sharing and sign-out against the VM host.',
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
            "['login-status','channel-description','room-media','rooms'].map(id=>document.getElementById(id)?.textContent?.trim().slice(0,400)).join(' | ')",
          ),
        );
      } catch {}
    }
    throw e;
  }
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  host?.close();
}
