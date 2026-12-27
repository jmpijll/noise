// Shared setup for WP8 headless checks and screenshot pairs. Walk the same
// controls as a user; only device capabilities and pending IPC are simulated.
export const liveButton = '.dockbar .dock-live';
export const menu = '.sharing-menu:popover-open';
export const sheet = '.stream-sheet[open]';
export async function goLiveSheet(app, watch = true) {
  await app.joinVoice('lounge');
  if (watch) {
    await app.click('.tile-watch:not(:disabled)');
    await app.waitFor('live remote video',"document.querySelector('.media-tile video')?.videoWidth > 0");
  }
  await app.click(liveButton);
  await app.waitFor('capture sources',"document.querySelectorAll('.capture-source').length === 12");
}
async function publish(app) {
  // W239: one choice in the Windows picker goes live without a second confirmation.
  await app.click('.capture-source[data-id="2"]');
  await app.waitFor('publisher',"document.querySelector('.sender-tile')?.textContent.includes('Code editor')");
  await app.h.watchFixtureShare();
  await app.waitFor('sender metrics',"document.querySelector('.sender-chip')?.ariaLabel.includes('14.8 Mbps up')");
  await app.waitFor('viewer count',"document.querySelector('.sender-count')?.textContent==='2'");
}
export async function changeSource(app) {
  await app.click(liveButton);
  await app.click(menu+' [data-control=win]');
  await app.waitFor('source list',"!!document.querySelector('.capture-source[data-id=\"3\"]')");
  await app.click('.capture-source[data-id="3"]');
}
export async function decodeScene(app,scene) {
  await app.ready();
  await app.joinVoice('squad');
  await app.eval(`navigator.mediaCapabilities.decodingInfo=async()=>({supported:${scene!=='decode-unsupported'},smooth:false,powerEfficient:false});`);
  // rc.11: the go-live row shows only with Stream activity in chat on.
  await app.eval("localStorage.setItem('noise.chat.stream-activity.v1','on');dispatchEvent(new StorageEvent('storage',{key:'noise.chat.stream-activity.v1',newValue:'on'}));");
  await app.openChannel('general');
  await app.waitFor('activity Watch',"!!document.querySelector('#feed .ev-watch:not([hidden])')");
  await app.click('#feed .ev-watch:not([hidden])');
  if (scene === 'decode') return app.waitFor('automatic smooth playback', "document.querySelector('.media-tile video')?.videoWidth>0 && !document.querySelector('.decode-state')");
  await app.waitFor('decoder guidance',"!!document.querySelector('.decode-state')");
}
export async function streamingShot(app,name) {
  if (name.startsWith('decode')) return decodeScene(app,name);
  if (name==='mic-toast' || name==='toasts') {
    await app.ready(); await app.eval('window.denyShotMic=true');
    // W238: the first join on a device asks; a blocked mic then joins listening only.
    await app.eval("localStorage.removeItem('noise.voice.join.v1')");
    await app.openChannel('lounge'); await app.click('.join-prompt [data-action=confirm-voice]');
    await app.waitFor('inline microphone help',"document.querySelector('.call-state [data-action=mic-help]')?.checkVisibility() && !document.querySelector('.stream-toast[data-kind=mic]')");
    if (name==='mic-toast') return;
    await app.click(liveButton); await app.waitFor('capture sources',"document.querySelectorAll('.capture-source').length===12");
    await publish(app); await app.eval('window.streamScene={limited:true};window.streamFixtureLimit()');
    return app.waitFor('one grant toast and inline mic help',"document.querySelector('.call-state [data-action=mic-help]')?.checkVisibility() && document.querySelectorAll('.stream-toast[data-kind=grant]').length===1 && !document.querySelector('.stream-toast[data-kind=mic]')");
  }
  await goLiveSheet(app);
  if (name==='golive') return app.waitFor('allocator estimate',"!!document.querySelector('.grant-warning')");
  await publish(app);
  if (name==='share') {
    const hidden=await app.eval("document.querySelector('#voice-chat-toggle').getAttribute('aria-pressed')!=='true'");
    if (hidden) await app.click('#voice-chat-toggle');
    await app.click(liveButton);
    return app.waitFor('grant',"document.querySelector('[data-grant]')?.textContent.includes('15 of 15')");
  }
  if (name==='grant-toast') {
    await app.eval('window.streamScene={limited:true};window.streamFixtureLimit()');
    return app.waitFor('grant toast',"!!document.querySelector('.stream-toast[data-kind=grant]')");
  }
  await app.eval('window.streamScene='+JSON.stringify({delay:name==='switch-pending'?15000:150,fail:name==='switch-failed'}));
  await changeSource(app);
  await app.waitFor(name,"document.querySelector('.share-switch')?.textContent.includes("+JSON.stringify(name==='switch-pending'?'Switching':'Couldn’t switch')+")");
}
