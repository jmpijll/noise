// The States board draws isolated cards. Use the screenshot scenarios to open
// the real client states, then resize each one through all three app layouts.
import assert from 'node:assert/strict';
import { pathToFileURL } from 'node:url';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup, watchFixtureShare } from '../dev-ui.mjs';
import { STATES, inspectAppState } from '../ui-shots.mjs';

const cases = [
  // shot, mockup note, actual surface, required text, matched mockup detail
  ['state-empty', 'empty', '.quiet-room', ['Squad up is quiet', 'Join voice', 'Invite'], ['.ill', '.quiet-icon', 'width', 'height', 'backgroundColor', 'borderRadius']],
  ['state-outbox', 'outbox', '#feed', ['Offline · sends when you’re back', 'Not sent after you signed in again', 'Send text only', 'Discard'], ['.sst', '.post .sst', 'fontSize']],
  ['srvsave', 'ssave', '#server-name-group', ['Copy text', 'Ask an owner', 'Not saved'], ['.sst', '.sst.err', 'fontSize']],
  ['voice-denied', 'denied', '.call-state', ['Noise can’t use your microphone', 'Show help', 'Try again'], ['.banner', '.banner', 'borderRadius', 'fontSize']],
  ['voice-listen', 'listen', '#voice-dock .listening-only', ['Listening only', 'Turn on mic', 'Leave']],
  ['voice-unplug', 'device', '.call-state', ['disconnected', 'mic off', 'Choose input'], ['.banner', '.call-state', 'borderRadius', 'fontSize']],
  ['voice-conn', 'conn', '.call-state', ['Reconnecting', 'attempt'], ['.st1', '.call-state', 'fontSize']],
  ['stream-switch-failed', 'switch', '.share-switch.failed', ['Couldn’t switch', 'Viewers still see', 'Try again'], ['.banner.err', '.share-switch.failed', 'fontSize', 'borderRadius', 'padding', 'backgroundColor']],
  ['stream-decode-none', 'decode', '.decode-state', ['4K AV1', 'Watch anyway', 'Why?', 'Back to #general'], ['.mid', '.decode-state', 'fontSize']],
  ['stream-toasts', 'toasts', '.stream-toast-stack', ['Details'], ['.ts', '.stream-toast', 'padding', 'backgroundColor', 'borderRadius', 'fontSize']],
  ['voice-ended', 'ended', '.stream-ended', ['stopped streaming', 'Back to'], ['.mid', '.mid', 'fontSize', 'padding', 'gap', 'backgroundColor']],
];
const measure = (selector, props) => `(() => {
  const el = document.querySelector(${JSON.stringify(selector)});
  if (!el) return null;
  const css = getComputedStyle(el);
  return Object.fromEntries(${JSON.stringify(props)}.map(p => [p, css[p]]));
})()`;
installCleanup();
const host = await startDevUi({port:0, seed:'demo', fixture:'streaming', voice:true, sessionFile:false, log:()=>{}});
const mock = await launchBrowser({label:'states-reference', disableGpu:true});
const h = {
  seed:'demo', channels:host.channels, signIn:{jamie:host.signInUrl('jamie')},
  watchFixtureShare:()=>watchFixtureShare(host),
  stopDemoStream:()=>host.bots[0].evaluate("document.querySelector('[data-action=share-screen]').click();document.querySelector('.sharing-menu:popover-open .danger')?.click()"),
};
let passed = 0;
try {
  // The mockup is not committed: NOISE_SETTINGS_MOCKUP names a local copy, as in settings.mjs.
  await mock.navigate((process.env.NOISE_SETTINGS_MOCKUP ? pathToFileURL(process.env.NOISE_SETTINGS_MOCKUP).href
    : new URL('../../docs/ux-hillclimb/mockup.html', import.meta.url).href) + '?bare#states');
  await mock.evaluate("show('states'); document.fonts.ready.then(()=>true)");
  for (const [name,note,selector,words,detail] of cases) {
    const state = STATES.find(s=>s.name===name);
    host.voiceScene = state.scene ?? null;
    host.fixture?.invalidate?.(host.channels.lounge);
    const card = '.cbox[data-n="' + note + '"]';
    const reference = detail && await mock.evaluate(measure(card + ' ' + detail[0], detail.slice(2)));
    try {
      await inspectAppState(state, h, true, async (app,b) => {
        for (const [width,height] of [[1440,900],[820,560],[390,844]]) {
          await b.send('Emulation.setDeviceMetricsOverride',{width,height,mobile:width<500,deviceScaleFactor:1});
          await b.send('Emulation.setTouchEmulationEnabled',{enabled:width<500});
          await app.eval('new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(done)))');
          const phoneListen = note === 'listen' && width === 390;
          const surface = phoneListen ? '#call-pill' : selector;
          await app.waitFor(name+' surface visible @'+width, `document.querySelector(${JSON.stringify(surface)})?.checkVisibility()`);
          const rendered = await app.eval(`document.querySelector(${JSON.stringify(surface)}).innerText`);
          for (const word of phoneListen ? ['Lounge','Listening only'] : words) assert.ok(rendered?.includes(word), name+' @'+width+' lacks '+word+': '+rendered);
          if (detail) {
            const target = detail[1] === selector ? selector : selector + ' ' + detail[1];
            assert.deepEqual(await app.eval(measure(target,detail.slice(2))),reference,name+' @'+width);
          }
          if (note === 'listen' && width === 1440) {
            // The sidebar's controls show on another voice room. Since W238 a
            // click there would move the call, so open it from the room's menu.
            await app.eval(`(() => { const el = document.querySelector('#channels button[data-id="${h.channels.squad}"]'), r = el.getBoundingClientRect();
              el.dispatchEvent(new MouseEvent('contextmenu', {bubbles:true, cancelable:true, clientX:r.left+60, clientY:r.top+12})); })()`);
            await app.click('#notify-menu [data-key=show]');
            const opener = '[data-action=voice-controls]';
            await app.waitFor('desktop voice controls visible', `document.querySelector('${opener}')?.checkVisibility()`);
            for (const expanded of ['true','false']) {
              await app.waitFor('Voice controls can receive the click', `(() => { const b=document.querySelector('${opener}'), r=b.getBoundingClientRect(); return b.contains(document.elementFromPoint(r.x+r.width/2,r.y+r.height/2)); })()`);
              const point = await app.eval(`(() => { const r = document.querySelector('${opener}').getBoundingClientRect(); return {x:r.x+r.width/2,y:r.y+r.height/2}; })()`);
              for (const type of ['mousePressed','mouseReleased']) await b.send('Input.dispatchMouseEvent',{type,button:'left',clickCount:1,...point});
              await app.waitFor('Voice controls expanded '+expanded,`document.querySelector('${opener}').getAttribute('aria-expanded') === '${expanded}' && document.querySelector('${opener}').classList.contains('is-active') === ${expanded} && document.querySelector('.voice-popover').matches(':popover-open') === ${expanded}`);
            }
            await app.openChannel('general');
          }
          if (phoneListen) {
            assert.match(await app.eval("document.querySelector('#call-pill-leave').getAttribute('aria-label')"), /Leave/);
            await app.click('#call-pill-open');
            await app.waitFor('listening-only action on phone', "document.querySelector('.call-state [data-action=turn-on-mic]')?.checkVisibility()");
          }
          if (note === 'toasts') {
            assert.ok(await app.eval("document.querySelector('.call-state [data-action=mic-help]')?.checkVisibility() && !document.querySelector('.stream-toast[data-kind=mic]')"), 'Help stays inline');
          }
          if (note === 'empty') {
            assert.ok(await app.eval("document.querySelector('.quiet-room .btn-accent').getBoundingClientRect().width > 0"));
            if (width === 1440) {
              await app.click('.quiet-room .btn-accent');
              // W238: the first join on this device asks; join listening only.
              await app.click('.join-prompt [data-action=listen-only]');
              await app.waitFor('Leave on the call dock', "document.querySelector('.dock-leave')?.checkVisibility()");
              await app.eval("document.querySelector('.dock-leave').focus()");
              for (const type of ['keyDown','keyUp']) await b.send('Input.dispatchKeyEvent', {type,key:'Enter',code:'Enter',windowsVirtualKeyCode:13,...(type==='keyDown' && {text:'\r'})});
              await app.waitFor('empty room after keyboard Leave', "document.querySelector('.quiet-room .btn-accent')?.checkVisibility()");
              assert.ok(await app.eval("document.activeElement.matches('.quiet-room .btn-accent')"), 'Leave returns focus to visible Join voice');
            }
          }
          console.log('ok '+name+' @'+width+'x'+height); passed++;
        }
        if (note === 'outbox') {
          const fileActions = await app.eval("Array.from([...document.querySelectorAll('#feed .sst')].find(row=>row.textContent.includes('file too large')).querySelectorAll('button'),b=>b.textContent)");
          assert.ok(!await app.eval("document.querySelector('#feed').textContent.includes('mods, check this')"));
          // Also exercise a saved failed-access row whose channel became readable again.
          await app.eval(`(async () => {
            const db = await new Promise(resolve=>{ const r=indexedDB.open('noise-offline-v1'); r.onsuccess=()=>resolve(r.result); });
            const tx=db.transaction('outbox','readwrite'), store=tx.objectStore('outbox'), rows=store.getAll();
            let profile;
            rows.onsuccess=()=>{
              const lost=rows.result.find(row=>row.state==='failed_access'); profile=lost.p;
              store.put({...lost,id:crypto.randomUUID(),c:${h.channels.general},body:'recover my draft'});
              // A missing destination may be noticed before the next
              // delivery attempt updates the stored failure reason.
              store.put({...lost,id:crypto.randomUUID(),c:Number.MAX_SAFE_INTEGER,state:'failed',reason:'invalid_input',body:'deleted destination'});
            };
            await new Promise((resolve,reject)=>{tx.oncomplete=resolve;tx.onerror=()=>reject(tx.error)});
            db.close(); const bc=new BroadcastChannel('noise-offline-v1'); bc.postMessage(profile); bc.close();
          })()`);
          await app.waitFor('accessible channel has failed-access status', "document.querySelector('#feed').textContent.includes('recover my draft')");
          const accessCopy=await app.eval("[...document.querySelectorAll('#feed .post-state')].find(el=>el.textContent.includes('lost access'))?.textContent");
          assert.deepEqual({fileActions,accessCopy},{fileActions:['Send text only','Discard'],accessCopy:'You lost access to #general · moved to Unsent in the server menu at the top of your channel list'});
          await app.click('#nav-toggle');
          await app.waitFor('channel drawer', "document.querySelector('#server-actions')?.checkVisibility()");
          await app.click('#server-actions');
          await app.waitFor('Unsent in server menu', "document.querySelector('#server-menu:popover-open #unsent-open')?.checkVisibility()");
          await app.click('#unsent-open');
          await app.waitFor('inaccessible channel recovery', "[...document.querySelectorAll('.unsent-item')].some(e=>e.textContent.includes('mods, check this') && e.textContent.includes('You lost access') && e.textContent.includes('Copy text') && e.textContent.includes('Discard'))");
          const gone = await app.eval(`(() => {
            const row = [...document.querySelectorAll('.unsent-item')].find(e => e.textContent.includes('deleted destination'));
            return Array.from(row.querySelectorAll('.sst-act'), b => b.textContent);
          })()`);
          assert.deepEqual(gone, ['Copy text','Discard']);
        }
        if (state.streaming) await app.eval("document.querySelector('[data-action=share-screen][aria-pressed=true]')?.click();document.querySelector('.sharing-menu:popover-open .danger')?.click()");
        assert.deepEqual(b.pageErrors,[]);
      });
    } catch (error) {
      console.error('FAIL '+name, error.message);
      process.exitCode = 1;
    }
  }
  console.log(passed+'/'+(cases.length*3)+' state/viewport checks passed');
} finally { await mock.close(); await host.close(); }
