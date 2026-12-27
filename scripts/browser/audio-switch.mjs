// Real browser peer connections and local Rust host. Only generated canvas
// and oscillator tracks enter the call. Measure decoded PCM on the receiver.
import assert from 'node:assert/strict';
import {setTimeout as sleep} from 'node:timers/promises';
import {installCleanup, startDevUi} from '../dev-ui.mjs';
import {launchBrowser} from './cdp.mjs';
import {liveButton, menu, sheet} from './streaming-scenes.mjs';

function installSources(hz) {
  localStorage.setItem('noise.web.media.v1', JSON.stringify({codec:'h264', fps:60, audio:true}));
  const ctx = new AudioContext({sampleRate:48000});
  const tone = frequency => {
    const oscillator = ctx.createOscillator(), gain = ctx.createGain(), sink = ctx.createMediaStreamDestination();
    oscillator.frequency.value = frequency;
    gain.gain.value = 0.3;
    oscillator.connect(gain).connect(sink);
    oscillator.start();
    return sink.stream.getAudioTracks()[0];
  };
  navigator.mediaDevices.getUserMedia = async () => new MediaStream([tone(hz)]);
  window.sources = [];
  const add = RTCPeerConnection.prototype.addTransceiver;
  RTCPeerConnection.prototype.addTransceiver = function(track, options) {
    const tx = add.call(this, track, options);
    if (track?.kind === 'audio' && sources.some(tracks => tracks.includes(track))) window.sourcePeer = this;
    return tx;
  };
  window.failGamePeer = () => {
    const pc = window.sourcePeer;
    if (!pc || pc.getSenders().some(s=>s.track?.kind==='video')) throw Error('Expected separate game audio');
    Object.defineProperty(pc,'connectionState',{configurable:true,value:'failed'});
    pc.dispatchEvent(new Event('connectionstatechange'));
    delete pc.connectionState;
    if (pc.connectionState !== 'closed') throw Error('Failed game connection not retired');
  };
  window.nextTone = 1200;
  navigator.mediaDevices.getDisplayMedia = async options => {
    if (window.cancelSource) {
      window.cancelSource = false;
      throw new DOMException('Cancelled', 'NotAllowedError');
    }
    if (options.systemAudio !== 'exclude' || options.selfBrowserSurface !== 'exclude') throw Error('Bad capture scope');
    const canvas = document.createElement('canvas');
    canvas.width = 640; canvas.height = 360;
    const g = canvas.getContext('2d');
    const stream = canvas.captureStream(60);
    const video = stream.getVideoTracks()[0];
    const settings = video.getSettings.bind(video);
    const displaySurface = window.nextSurface || (nextTone ? 'browser' : 'monitor');
    video.getSettings = () => ({...settings(), displaySurface});
    const shade = sources.length % 2 ? '#284152' : '#39502a';
    const paint = now => {
      if (video.readyState === 'ended') return;
      g.fillStyle = shade; g.fillRect(0,0,640,360);
      g.fillStyle = '#fff'; g.fillRect(Math.floor(now / 5) % 600,100,40,40);
      requestAnimationFrame(paint);
    };
    requestAnimationFrame(paint);
    if (options.audio && nextTone) stream.addTrack(tone(nextTone));
    sources.push(stream.getTracks());
    return stream;
  };
  const send = window.fetch;
  window.writes = 0;
  window.fetch = async (url, init) => {
    if (window.omitGame && typeof init?.body === 'string' && init.body.includes('"request"') &&
        JSON.parse(init.body).request?.area === 'presence') {
      const response = await send(url,init);
      if (!response.ok) return response;
      const data = await response.clone().json();
      if (!data.result?.tracks) return response;
      data.result.tracks = data.result.tracks.filter(t=>t.audio_kind!=='game');
      for (const t of data.result.tracks) if (t.kind==='video') t.game_audio_track=null;
      return Response.json(data);
    }
    if (init?.body?.includes?.('"set_publication"')) {
      writes++;
      if (window.hold) {
        await new Promise(resolve => window.resumeWrite = resolve);
        window.resumeWrite = null;
      }
      if (window.refuse) return new Response('{"ok":false,"error":"forbidden"}', {status:403});
    }
    return send(url, init);
  };
  const meters = new Map();
  // Dominant frequency alone could pass a mix with a second, quieter
  // input. Look for each other known source in a narrow FFT band.
  const foreign = (bins, game) => (game ? [440,660] : [660,1200,1800]).find(hz => {
    const center = Math.round(hz * (2 * bins.length) / ctx.sampleRate);
    return Math.max(...bins.subarray(center-1, center+2)) > -50;
  });
  window.checkIsolationMeter = async () => {
    // Deliberately mix a quieter 440 Hz tone into 1200 Hz, only in a
    // local muted analyser. This signal is never attached to a peer.
    const analyser = ctx.createAnalyser();
    analyser.fftSize = 4096;
    analyser.smoothingTimeConstant = 0;
    const sources = [1200,440].map((frequency,i) => {
      const tone = ctx.createOscillator(), gain = ctx.createGain();
      tone.frequency.value=frequency;
      gain.gain.value=i ? 0.06 : 0.3;
      tone.connect(gain).connect(analyser);
      tone.start();
      return tone;
    });
    await new Promise(resolve=>setTimeout(resolve,200));
    const bins = new Float32Array(analyser.frequencyBinCount);
    analyser.getFloatFrequencyData(bins);
    for (const source of sources) { source.stop(); source.disconnect(); }
    return foreign(bins,true);
  };
  window.videoMark = () => {
    const video = document.querySelector('.media-tile video');
    if (!video?.videoWidth) return null;
    const g = document.createElement('canvas').getContext('2d');
    g.drawImage(video,0,0,1,1,0,0,1,1);
    const [,green,blue] = g.getImageData(0,0,1,1).data;
    return blue > green + 6 ? 'blue' : green > blue + 6 ? 'green' : 'blank';
  };
  window.readTone = game => {
    const audio = document.querySelector(game ? 'audio[data-source=game]' : 'audio[data-member-id]:not([data-source])');
    const stream = audio?.srcObject;
    if (!stream?.active) return null;
    if (meters.get(game)?.stream !== stream) {
      meters.get(game)?.input.disconnect();
      const input = ctx.createMediaStreamSource(stream), analyser = ctx.createAnalyser();
      analyser.fftSize = 4096;
      analyser.smoothingTimeConstant = 0;
      input.connect(analyser);
      meters.set(game, {input, analyser, stream});
    }
    const {analyser} = meters.get(game);
    const bins = new Float32Array(analyser.frequencyBinCount);
    analyser.getFloatFrequencyData(bins);
    const db = Math.max(...bins);
    const unwanted = foreign(bins,game);
    if (unwanted) throw Error('Unexpected '+unwanted+' Hz in '+(game?'game':'voice')+' audio');
    return db < -65 ? 0 : Math.round(bins.indexOf(db) * ctx.sampleRate / analyser.fftSize);
  };
}

const browser = process.argv.find(s => s.startsWith('--browser='))?.slice(10) ?? 'chrome';
assert.ok(['auto','chrome','edge'].includes(browser));
const clients = [];
installCleanup();
const host = await startDevUi({binary:process.env.NOISE_TEST_SERVER_BINARY, port:0, seed:'demo',
  streaming:'host', voice:false, sessionFile:false, log:()=>{}});
const q = s => 'document.querySelector('+JSON.stringify(s)+')';
async function checkPublication(previous, hasSound) {
  const {tracks} = await host.api('jamie','presence',{channel:host.channels.lounge});
  const videos = tracks.filter(t => t.kind === 'video' && t.rendition_of == null);
  assert.equal(videos.length,1);
  const [{member_id, track, generation, game_audio_track}] = videos;
  const identity = {member_id,track,generation};
  assert.ok(Number.isSafeInteger(generation) && generation > 0);
  if (previous) assert.deepEqual(identity,previous);
  const sounds = tracks.filter(t => t.kind === 'audio' && t.audio_kind === 'game');
  assert.equal(sounds.length,hasSound ? 1 : 0);
  if (hasSound) {
    assert.equal(sounds[0].track,game_audio_track);
    assert.equal(sounds[0].member_id,member_id);
  } else assert.equal(game_audio_track,null);
  assert.equal(tracks.filter(t=>t.kind==='audio' && t.audio_kind==='microphone').length,2);
  return identity;
}
async function until(page, what, expression) {
  const deadline = Date.now()+15000;
  while (Date.now() < deadline) {
    if (await page.evaluate(expression)) return;
    await sleep(100);
  }
  throw Error('Timed out waiting for '+what);
}
async function click(page, s) {
  await until(page,s,q(s)+' && !'+q(s)+'.disabled');
  await page.evaluate(q(s)+'.click()');
}
async function join(key,hz) {
  const page = await launchBrowser({browser,label:'audio-'+key,headless:true,
    disableGpu:process.env.NOISE_TEST_BROWSER_SOFTWARE !== '0',profileRoot:host.profiles});
  clients.push(page);
  // Keep the desktop Output opener on screen even on small CI desktops.
  await page.send('Emulation.setDeviceMetricsOverride', {width:1280,height:800,deviceScaleFactor:1,mobile:false});
  await page.send('Page.addScriptToEvaluateOnNewDocument',{source:'if(window===top) ('+installSources.toString()+')('+hz+')'});
  await page.navigate(host.signInUrl(key));
  await click(page,'#channels button[data-id="'+host.channels.lounge+'"]');
  await click(page,'.join-prompt [data-action=confirm-voice]');
  await until(page,'voice connection',q('.media-call')+"?.textContent.includes('Voice connected')");
  return page;
}
async function listen(page,label,game) {
  const deadline = Date.now()+8000;
  let reading, matched = 0;
  while (Date.now() < deadline) {
    reading = await page.evaluate('[readTone(false),readTone(true)]');
    const [voice, sound] = reading;
    const ok = Math.abs(voice-440) < 15 && (game === null ? sound === null :
      sound != null && Math.abs(sound-game)<15);
    matched = ok ? matched + 1 : 0;
    if (matched === 5) { console.log(label, 'voice/game Hz', reading); return; }
    await sleep(100);
  }
  throw Error(label+' expected 440 and '+game+' Hz, got '+JSON.stringify(reading));
}
async function change(pub,mode,choice,fromNotice=false) {
  if (fromNotice) await click(pub,'.stream-toast[data-kind=source-audio] button');
  else {
    await click(pub,liveButton);
    await click(pub,menu+(mode==='source' ? ' [data-control=win]' : ' [data-control=vol]'));
  }
  if (mode === 'source') return;
  await until(pub,mode+' dialog',q(sheet+' .share-audio select')+' !== null');
  await pub.evaluate(`(() => {
    const audio = document.querySelector('.stream-sheet[open] .share-audio select');
    if (audio.disabled || [...audio.options].find(o=>o.value===${JSON.stringify(choice)})?.disabled !== false)
      throw Error('Audio choice unavailable');
    audio.value = ${JSON.stringify(choice)};
    audio.dispatchEvent(new Event('change'));
  })()`);
  await click(pub,sheet+' .submit');
}
async function setVolume(page, selector, percent) {
  await page.evaluate(`(() => {
    const slider = ${q(selector)};
    slider.value = ${percent};
    slider.dispatchEvent(new Event('input',{bubbles:true}));
    slider.dispatchEvent(new Event('change',{bubbles:true}));
  })()`);
}
async function volumes(page) {
  return page.evaluate(`[document.querySelector('.stream-vol-slider').value,
    document.querySelector('.stream-vol-readout').textContent,
    document.querySelector('audio[data-source=game]').volume,
    document.querySelector('audio[data-member-id]:not([data-source])').volume]`);
}
try {
  const pub = await join('jamie',440);
  const viewer = await join('mara',660);
  assert.equal(await viewer.evaluate('checkIsolationMeter()'),440);
  await listen(viewer,'Before sharing',null);
  await click(pub,liveButton);
  await until(pub,'live picture','!!'+q('.sender-tile'));
  await click(viewer,'.tile-watch:not(:disabled)');
  await until(viewer,'video playback',q('.media-tile video')+'?.videoWidth>0');
  await listen(viewer,'Tab A',1200);
  const first = await checkPublication(null,true);
  assert.equal(await viewer.evaluate('videoMark()'),'green');
  const legacy = process.argv.includes('--legacy-game-stats');
  if (legacy || process.argv.includes('--check-game-stats')) {
    const deadline = Date.now()+18000;
    let rows, current, received;
    do {
      await sleep(500);
      rows=(await host.api('jamie','health',{op:'overview'})).video.client_samples;
      received=rows.filter(s=>s.generation===first.generation && s.path==='viewer');
      current=received.find(s=>Number.isFinite(s.metrics.game_buffer_ms));
    } while (!(legacy ? received.length>=2 : current) && Date.now()<deadline);
    if (legacy) {
      assert.ok(received.length>=2,'legacy reports stopped');
      assert.ok(!rows.some(s=>Object.keys(s.metrics).some(k=>k.startsWith('game_'))));
      console.log('Legacy host still received video reports without game fields');
    } else {
      assert.ok(current,'no interval game counters on the active viewer');
      const game = Object.fromEntries(Object.entries(current.metrics).filter(([k])=>k.startsWith('game_')));
      assert.deepEqual(Object.keys(game).sort(),['game_buffer_ms','game_concealed_ms','game_jitter_ms','game_lost']);
      assert.ok(Object.values(game).every(v=>Number.isSafeInteger(v) && v>=0 && v<=10000));
      assert.ok(rows.some(s=>s.path==='browser'));
      assert.ok(!rows.some(s=>s.path!=='viewer' && Object.keys(s.metrics).some(k=>k.startsWith('game_'))));
      assert.doesNotMatch(JSON.stringify(rows),/trackIdentifier|audioLevel|ssrc|deviceId/);
      console.log('Owner received viewer game counters',JSON.stringify(game),'additional JSON bytes',JSON.stringify(game).length-1);
    }
  }
  // Temporarily hide a valid audio publication from one listener only.
  // Its identity stays unchanged on the host throughout.
  // Change the listener's own mic state to trigger a fresh room update.
  const refresh = hide => viewer.evaluate(`window.omitGame=${hide};
    window.dispatchEvent(new CustomEvent('noise-desktop-action',{detail:'toggle-mute'}))`);
  await refresh(true);
  await until(viewer,'incomplete presence',q('.stream-volume')+'.hidden');
  await listen(viewer,'Game absent from viewer catalog',null);
  await checkPublication(first,true);
  await refresh(false);
  await until(viewer,'restored presence','!'+q('.stream-volume')+'.hidden');
  await listen(viewer,'Same game publication returned',1200);
  await pub.evaluate('window.before=writes; window.refuse=true');
  for (const [label,hz] of [['Mute stream audio',0],['Restore stream audio',1200]]) {
    await click(pub,liveButton);
    const button = menu+' [data-control=volx], '+menu+' [data-control=vol]:not([disabled]) ~ [data-control=vol]';
    assert.equal(await pub.evaluate(q(button)+'.textContent'),label);
    await click(pub,button);
    await listen(viewer,label,hz);
    await checkPublication(first,true);
    assert.equal(await viewer.evaluate('videoMark()'),'green');
    assert.equal(await pub.evaluate('!!'+q('.stream-toast[data-kind=source-audio]')),false);
  }
  await change(pub,'audio','off');
  await listen(viewer,'Mute with host edits refused',0);
  await change(pub,'audio','source');
  await listen(viewer,'Unmute',1200);
  assert.equal(await pub.evaluate('writes-before'),0);
  await pub.evaluate('window.refuse=false; window.nextTone=1800; window.hold=true');
  await change(pub,'source','source');
  await until(pub,'deferred host edit','!!window.resumeWrite');
  await listen(viewer,'Tab B awaiting confirmation',0);
  assert.equal(await viewer.evaluate('videoMark()'),'green','keep the prior picture while awaiting the host');
  await pub.evaluate('window.hold=false; resumeWrite()');
  await listen(viewer,'Tab B',1800);
  assert.equal(await viewer.evaluate('videoMark()'),'blue');
  assert.ok(await pub.evaluate("sources[0].every(t=>t.readyState==='ended')"));
  await pub.evaluate('window.nextTone=1200; window.hold=true; window.refuse=true');
  await change(pub,'source','source');
  await until(pub,'deferred rejected edit','!!window.resumeWrite');
  assert.equal(await pub.evaluate("sources.at(-1).find(t=>t.kind==='audio').enabled"),false);
  await listen(viewer,'Rejected tab awaiting confirmation',0);
  assert.equal(await viewer.evaluate('videoMark()'),'blue','keep the prior picture on refusal');
  await pub.evaluate('window.hold=false; resumeWrite()');
  await listen(viewer,'Restored Tab B',1800);
  assert.equal(await viewer.evaluate('videoMark()'),'blue');
  assert.ok(await pub.evaluate("sources.at(-1).every(t=>t.readyState==='ended')"));
  await pub.evaluate('window.refuse=false; window.before=writes; window.hold=true');
  await change(pub,'source','source');
  await until(pub,'source about to end','!!window.resumeWrite');
  await pub.evaluate("sources.at(-1).find(t=>t.kind==='video').stop(); window.hold=false; resumeWrite()");
  await until(pub,'compensating publication edit','writes-before===2 && sources.at(-1).every(t=>t.readyState==="ended")');
  await listen(viewer,'Restored Tab B after candidate ended',1800);
  assert.equal(await viewer.evaluate('videoMark()'),'blue');
  await pub.evaluate('window.nextTone=0');
  await change(pub,'source','source');
  await until(pub,'silent picker result','!document.querySelector(".share-switch")');
  await listen(viewer,'Picker supplied video without requested sound',0);
  assert.match(await pub.evaluate(q('.stream-toast[data-kind=source-audio]')+'?.textContent || ""'),/video only/i);
  assert.match(await pub.evaluate(q('.voice-announcer')+'.textContent'),/without audio/i);
  const notice = '.stream-toast[data-kind=source-audio]';
  await pub.evaluate('window.warning='+q(notice)+'; window.cancelSource=true');
  await change(pub,'source','source',true);
  await until(pub,'cancelled system picker','!window.cancelSource && !document.querySelector(".share-switch")');
  assert.ok(await pub.evaluate('warning.isConnected'));
  await change(pub,'source','source',true);
  await until(pub,'replacement without sound','!warning.isConnected && !!'+q(notice));
  await click(pub,notice+' .dismiss');
  assert.equal(await pub.evaluate('!!'+q(notice)),false);
  await listen(viewer,'Dismissed notice',0);
  // W239 (2127042): after dismissing the video-only notice, a plain Change source
  // to another silent source does not repeat the dismissed warning, yet still asks
  // the browser for sound if the next source has it.
  await pub.evaluate('window.before=sources.length');
  await change(pub,'source','source');
  await until(pub,'silent change after dismiss','sources.length>before && !document.querySelector(".share-switch")');
  assert.equal(await pub.evaluate('!!'+q(notice)),false);
  await pub.evaluate('window.nextTone=1200');
  await change(pub,'source','source');
  await listen(viewer,'Tab C',1200);
  await pub.evaluate('window.nextTone=0');
  await change(pub,'source','source');
  await until(pub,'new warning after active sound','!!'+q(notice));
  await pub.evaluate('window.nextTone=1200');
  await change(pub,'source','source',true);
  await listen(viewer,'Tab C from warning',1200);
  assert.equal(await pub.evaluate('!!'+q('.stream-toast[data-kind=source-audio]')),false);
  await checkPublication(first,true);
  const initial = await volumes(viewer);
  await setVolume(viewer,'#game-volume',35);
  assert.deepEqual(await volumes(viewer), ['35','35%',0.35,initial[3]]);
  await setVolume(viewer,'.stream-vol-slider',80);
  await setVolume(viewer,'#game-volume',20);
  assert.deepEqual(await volumes(viewer), ['80','80%',0.8,initial[3]]);
  console.log('Game volume follows settings until a viewer override. Voice volume unchanged.');
  // W148–153. The personal mixer shares the active picture's stream audio.
  const output = '.dockbar [data-action=output-device]';
  await until(viewer,'desktop Output arrow',q(output)+'?.checkVisibility()');
  await click(viewer,output);
  const mix = '.voice-popover:popover-open .mix-stream';
  const level = mix+' input';
  const reset = mix+' .mix-header button';
  await until(viewer,'stream slider mirrors saved override',q(level)+'?.checkVisibility() && '+q(level)+'.value==="80"');
  await click(viewer,mix+' .mix-duck summary');
  await click(viewer,mix+' button[data-amount="40"]');
  await until(viewer,'speaker lowers playback but not the saved level',q(mix+' .mix-effective')+'?.innerText.includes("48%")');
  assert.deepEqual(await volumes(viewer), ['80','80%',0.48,initial[3]]);
  assert.equal(await viewer.evaluate(q(level)+'.value'), '80');
  assert.equal(await viewer.evaluate(q(mix+' .mix-duck')+'.open'), false);
  await click(viewer,mix+' .mix-duck summary');
  await click(viewer,mix+' button[data-amount="0"]');
  await setVolume(viewer,level,65);
  assert.deepEqual(await volumes(viewer), ['65','65%',0.65,initial[3]]);
  await setVolume(viewer,'#game-volume',65);
  assert.equal(await viewer.evaluate(q(reset)+'.innerText'), 'Use default · 65%');
  await setVolume(viewer,'#game-volume',20);
  const resetState = await viewer.evaluate(`(() => {
    const reset = ${q(reset)};
    reset.focus();
    reset.click();
    return [document.activeElement?.getAttribute('aria-label'), document.activeElement===${q(level)}, reset.hidden];
  })()`);
  assert.deepEqual(resetState.slice(1), [true,true], JSON.stringify(resetState));
  assert.deepEqual(await volumes(viewer), ['20','20%',0.2,initial[3]]);
  await setVolume(viewer,'#game-volume',35);
  assert.equal(await viewer.evaluate(q(level)+'.value'), '35');
  assert.deepEqual(await volumes(viewer), ['35','35%',0.35,initial[3]]);
  await setVolume(viewer,'.stream-vol-slider',80);
  await setVolume(viewer,'#game-volume',20);
  await viewer.evaluate(q('.voice-popover:popover-open')+'.hidePopover()');
  console.log('Output mixer follows speech, changes stream volume and clears an override.');
  await click(pub,liveButton);
  await click(pub,menu+' .danger');
  await listen(viewer,'Share stopped',null);
  assert.ok(await pub.evaluate("sources.flat().every(t=>t.readyState==='ended')"));

  // W239 + soundOff: Off in the wider-sound confirmation sheet must stop the
  // picker's sound and keep sound off across subsequent source changes.
  await until(viewer,'old watch retired','!'+q('.media-tile video'));
  await pub.evaluate('window.nextSurface="monitor"; window.nextTone=1200');
  await click(pub,liveButton);
  await until(pub,'start audio choice','!!'+q(sheet+' .share-audio select'));
  await pub.evaluate(`(() => {
    const audio = ${q(sheet+' .share-audio select')};
    audio.value = 'off';
    audio.dispatchEvent(new Event('change'));
  })()`);
  await click(pub,sheet+' .submit');
  await until(pub,'second live picture','!!'+q('.sender-tile'));
  assert.equal(await pub.evaluate("sources.at(-1).find(t=>t.kind==='audio')?.readyState"),'ended');
  await click(viewer,'.tile-watch:not(:disabled)');
  await until(viewer,'video-only playback',q('.media-tile video')+'?.videoWidth>0');
  await listen(viewer,'Video only after declining wider sound',null);
  await pub.evaluate('window.nextSurface=null; window.nextTone=1800');
  await change(pub,'source','source');
  await until(pub,'first declined-sound switch settled','!document.querySelector(".share-switch")');
  await listen(viewer,'Declined sound stays off after source change',null);
  await click(pub,liveButton);
  await click(pub,menu+' .danger');
  await until(viewer,'declined-sound watch retired','!'+q('.media-tile video'));

  // A video-only start (browser supplied no sound) can add separate audio on Change source.
  await pub.evaluate('window.nextSurface=null; window.nextTone=0');
  await click(pub,liveButton);
  await until(pub,'video-only live picture','!!'+q('.sender-tile'));
  await click(viewer,'.tile-watch:not(:disabled)');
  await until(viewer,'video-only playback',q('.media-tile video')+'?.videoWidth>0');
  await listen(viewer,'Video only at start',null);
  const second = await checkPublication(null,false);
  assert.notEqual(first.generation,second.generation);
  await pub.evaluate('window.nextTone=1800');
  await change(pub,'source','source');
  await listen(viewer,'Added separate audio',1800);
  await checkPublication(second,true);
  assert.deepEqual(await volumes(viewer), ['80','80%',0.8,initial[3]]);
  await pub.evaluate('window.nextTone=0');
  await change(pub,'source','off');
  await listen(viewer,'Retired separate audio',null);
  await checkPublication(second,false);
  await pub.evaluate('window.nextTone=1200');
  await change(pub,'source','source');
  await listen(viewer,'Followed returning sound',1200);
  await click(viewer,'.stream-speaker');
  await listen(viewer,'Muted by viewer',null);
  await pub.evaluate('window.nextTone=0');
  await change(pub,'source','off');
  await until(viewer,'sound controls retired',q('.stream-volume')+'.hidden');
  await pub.evaluate('window.nextTone=1800');
  await change(pub,'source','source');
  await until(viewer,'sound controls available','!'+q('.stream-volume')+'.hidden');
  await listen(viewer,'Viewer mute preserved',null);
  await click(viewer,'.stream-speaker');
  await listen(viewer,'Viewer unmuted',1800);
  await pub.evaluate(`(() => {
    const sound = sources.at(-1).find(t=>t.kind==='audio');
    sound.stop();
    sound.dispatchEvent(new Event('ended'));
  })()`);
  await listen(viewer,'Separate source audio ended',null);
  await checkPublication(second,false);
  await change(pub,'source','source');
  await listen(viewer,'Reopened after track ended',1800);
  await pub.evaluate('window.nextTone=1200; window.hold=true');
  await change(pub,'source','source');
  await until(pub,'switch with reused sender','!!window.resumeWrite');
  await pub.evaluate('failGamePeer(); window.hold=false; resumeWrite()');
  await until(pub,'picture switch settled',"!document.querySelector('.share-switch:not(.failed)')");
  assert.ok(await pub.evaluate("!document.querySelector('.share-switch.failed')"),'losing sound must not reject the new picture');
  assert.match(await pub.evaluate(q('.voice-announcer')+'.textContent'),/without audio/i);
  assert.ok(await pub.evaluate("sources.at(-1).find(t=>t.kind==='video').readyState==='live' && sources.at(-1).find(t=>t.kind==='audio').readyState==='ended'"));
  await listen(viewer,'Reused audio connection lost during handover',null);
  await pub.evaluate('window.hold=true');
  await change(pub,'source','source');
  await until(pub,'switch with new sender','!!window.resumeWrite');
  await pub.evaluate('failGamePeer(); window.hold=false; resumeWrite()');
  await until(pub,'new picture after audio failure',"!document.querySelector('.share-switch')");
  assert.match(await pub.evaluate(q('.voice-announcer')+'.textContent'),/without audio/i);
  await listen(viewer,'New audio connection lost during handover',null);
  await pub.evaluate('window.hold=true');
  await change(pub,'source','source');
  await until(pub,'recoverable network blip','!!window.resumeWrite');
  await pub.evaluate(`(() => {
    const pc=window.sourcePeer;
    Object.defineProperty(pc,'connectionState',{configurable:true,value:'disconnected'});
    pc.dispatchEvent(new Event('connectionstatechange'));
    window.hold=false; resumeWrite();
    setTimeout(()=>{delete pc.connectionState;pc.dispatchEvent(new Event('connectionstatechange'));},300);
  })()`);
  await listen(viewer,'New audio connection after failure',1200);
  await checkPublication(second,true);
  // The old tab can lose audio while its sender is temporarily detached.
  // Refusing the replacement must not leave a silent game peer behind.
  await pub.evaluate('window.nextTone=1800; window.hold=true; window.refuse=true');
  await change(pub,'source','source');
  await until(pub,'refused switch with detached audio','!!window.resumeWrite');
  await pub.evaluate(`(() => {
    const sound = sources.at(-2).find(t=>t.kind==='audio');
    sound.stop();
    sound.dispatchEvent(new Event('ended'));
    window.hold=false; resumeWrite();
  })()`);
  await until(pub,'rejected source stopped','sources.at(-1).every(t=>t.readyState==="ended")');
  assert.equal(await pub.evaluate('sourcePeer.connectionState'),'closed');
  await listen(viewer,'Previous audio ended during rejection',null);
  await checkPublication(second,false);
  await pub.evaluate('window.refuse=false');
  await change(pub,'source','source');
  await listen(viewer,'Restored sound after rejection',1800);
  await checkPublication(second,true);
  console.log('Host preserved each video generation, game binding and both voice tracks');
  await click(pub,liveButton);
  await click(pub,menu+' .danger');
  await until(pub,'capture stopped',"sources.flat().every(t=>t.readyState==='ended')");
} finally {
  for (const page of clients) await page.close();
  await host.close();
}
