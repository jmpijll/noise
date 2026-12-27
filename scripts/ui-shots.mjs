// Screenshot named app states next to the matching mockup screens (UX work package 0).
//
//   node scripts/ui-shots.mjs [--out docs/ux-hillclimb/impl-shots] [--only chat,voice] [--list]
//                             [--connect] [--no-voice] [--binary path] [--no-mockup] [--theme id]
//
// By default a dev-ui harness (scripts/dev-ui.mjs) starts in-process with the demo
// seed and voice members. --connect reuses a running `node scripts/dev-ui.mjs`
// through target/dev-ui/session.json instead. Each state gets a fresh headless
// Chromium signed in as Jamie. The mockup screen is rendered from
// docs/ux-hillclimb/mockup.html with the proposal chrome hidden (`bare`), and the
// relevant frame is cut out at the state's size. Output: <state>.png,
// <state>.mockup.png and index.html showing each pair side by side.
//
// Add a state by appending to STATES: name, size [w, h], optional mobile,
// voice (needs the live voice members), inCall (a custom setup that calls
// chatInCall, so the voice members start), mockup { screen, pick } where pick is a
// selector or page expression for the element to cut out, and setup(app).
// mockup.reference marks a pairing that is only the closest mockup screen, not
// a drawing of that state; mockup.absent (instead of screen and pick) says
// why the mockup has nothing to compare with, and no mockup is cut out for
// it. mockupOnly states capture a mockup component at its
// own size (mockup.mode 'element') as a reference, with no app shot. Optional
// theme / density preselect the device-local appearance (themes.js) before the
// client loads; signedOut opens /client/ without a session. --theme <id>
// applies one theme to every state of the run. fixture: 'threads' marks a
// state that needs the mockup's thread and pin (work package 6), which dev-ui
// seeds through the host with --fixture threads; the in-process harness then
// runs with it, and with --connect such a state is skipped unless dev-ui
// runs --fixture threads.
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import http from 'node:http';
import { once } from 'node:events';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { launchBrowser } from './browser/cdp.mjs';
import { startDevUi, installCleanup, SESSION_FILE } from './dev-ui.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
import { streamingShot } from './browser/streaming-scenes.mjs';
const DEFAULT_MOCKUP = path.join(ROOT, 'docs', 'ux-hillclimb', 'mockup.html');
const CLOSEST = 'closest mockup screen';
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const device = '.device';

// Text channel with the voice panel showing, like the mockup's chat screens.
// The page never has focus here (appShot), so nothing is read: the host's
// seeded markers keep NEW where the mockup has it, and the sidebar's unread,
// mention and muted rows as seeded (dev-ui DEMO).
async function chatInCall(app, { draft = '', hover = true } = {}) {
  if (app.voiceAvailable) {
    await app.joinVoice('lounge');
    await app.openChannel('general');
  }
  await app.ready();
  // The mockup's composer holds a draft, so Send shows ready.
  if (draft) await app.eval(`(() => { const m = document.querySelector('#message'); m.value = ${JSON.stringify(draft)}; m.dispatchEvent(new Event('input')); })()`);
  // The mockup draws Jules's message hovered, with its toolbar (not on a phone).
  if (hover && !(await app.eval("document.body.dataset.layout === 'phone'"))) await app.hover("[...document.querySelectorAll('#feed .post')].find((p) => p.textContent.includes('config that fixed'))");
}

// Built-in themes from src/browser/themes.js, minus System (it resolves to one of these).
export const THEMES = ['dark', 'light', 'nord', 'midnight', 'ember', 'lagoon', 'rose', 'contrast', 'paper', 'dusk', 'ocean', 'aurora', 'afterglow'];
const APPEARANCE_KEY = 'noise.mockup.appearance.v1';
// W238: a device's last way of joining. Forgotten, the next join asks again.
const forgetJoinChoice = (app) => app.eval("localStorage.removeItem('noise.voice.join.v1')");

export const STATES = [
  {
    name: 'state-empty', title: 'Quiet voice room', size: [1440, 900], clipTo: '.quiet-room',
    mockup: { screen: 'states', pick: '.cbox[data-n=empty] .emp', mode: 'element' },
    async setup(app) {
      await app.ready(); await forgetJoinChoice(app); await app.openChannel('squad');
      await app.click('.join-prompt [data-action=close-join]');
      await app.waitFor('quiet room', "document.querySelector('.quiet-room h3')?.textContent === 'Squad up is quiet'");
    },
  },
  {
    name: 'state-outbox', title: 'Message delivery and recovery', size: [1440, 900],
    mockup: { screen: 'states', pick: '.cbox[data-n=outbox]', mode: 'element' },
    async setup(app) {
      await app.ready();
      await app.eval(`(async () => {
        Object.defineProperty(navigator, 'onLine', {configurable:true, value:false});
        const fetch0 = window.fetch;
        window.fetch = (url, opts) => opts?.body?.includes('"send_message"') ? Promise.reject(new TypeError('Offline')) : fetch0(url, opts);
        const db = await new Promise(resolve => { const r = indexedDB.open('noise-offline-v1'); r.onsuccess = () => resolve(r.result); });
        const tx = db.transaction(['profiles','outbox'], 'readwrite');
        const profiles = tx.objectStore('profiles').getAll();
        const now = Date.now();
        profiles.onsuccess = () => {
          const p = profiles.result[0].p;
          for (const [i,[state,body]] of [['pending','on my way'],['review','here’s the log'],['failed','clip incoming'],['failed_access','mods, check this']].entries()) {
            tx.objectStore('outbox').put({p, id:crypto.randomUUID(), c:state === 'failed_access' ? 100000 : ${app.h.channels.general}, state, body, created:now+i,
              reason:state==='failed' ? 'file_too_large' : undefined, files:state==='failed' ? [{id:'clip', name:'clip.mp4', type:'video/mp4', blob:new Blob(['clip'])}] : []});
          }
        };
        await new Promise((resolve,reject) => {tx.oncomplete=resolve;tx.onerror=()=>reject(tx.error);});
        db.close(); const bc = new BroadcastChannel('noise-offline-v1'); bc.postMessage(profiles.result[0].p); bc.close();
      })()`);
      await app.waitFor('outbox rows', "document.querySelector('#feed').textContent.includes('Send text only') && !document.querySelector('#unsent-open').hidden");
      await app.eval("document.querySelector('#feed').scrollTop = document.querySelector('#feed').scrollHeight");
    },
  },
  {
    name: 'chat', title: 'Text chat · 1440 × 900', size: [1440, 900],
    mockup: { screen: 'chat', pick: device },
    setup: (app) => chatInCall(app, { draft: 'sounds good, I’ll bring the `1440p120` preset' }),
  },
  {
    name: 'chat-1240', title: 'Text chat at the Windows app default · 1240 × 800', size: [1240, 800],
    mockup: { screen: 'sizes', pick: "document.querySelector('[data-n=s1] .sz-i')" },
    setup: chatInCall,
  },
  {
    name: 'chat-820', title: 'Text chat at the 820 × 560 minimum', size: [820, 560],
    mockup: { screen: 'sizes', pick: "document.querySelector('[data-n=s2] .sz-i')" },
    // The mockup's frame shows the newest messages, nothing hovered: the feed
    // at its end whatever the unread position, so every run is the same.
    async setup(app) {
      await chatInCall(app, { hover: false });
      const atEnd = "(() => { const f = document.querySelector('#feed'); return f.scrollHeight - f.scrollTop - f.clientHeight < 1; })()";
      for (let i = 0; i < 3; i++) {
        await app.eval("(() => { const f = document.querySelector('#feed'); f.scrollTop = f.scrollHeight; })()");
        await wait(300);
      }
      await app.waitFor('the feed at its end', atEnd);
    },
  },
  {
    name: 'chat-phone', title: 'Phone · chat during a call · 390 × 844', size: [390, 844], mobile: true,
    mockup: { screen: 'mobile', pick: "document.querySelectorAll('.mob .phone .scr')[1]" },
    setup: chatInCall,
  },
  {
    // scene: the fixture's drawn speaking/mute states (the bots cannot speak).
    name: 'join', title: 'Lounge preview and microphone choice', size: [1440,900], voice:true, scene:'join',
    mockup: {screen:'join',pick:device},
    async setup(app) { await app.ready(); await app.openChannel('lounge'); await app.waitFor('preview still', "document.querySelector('.preview-still')?.naturalWidth > 0"); },
  },
  {
    name: 'voice-grid', title:'Lounge call in Grid', size:[1440,900], voice:true, scene:'grid',
    mockup:{screen:'voice',pick:device,reference:'Focus drawing, same call dock and people'},
    async setup(app) { await app.joinVoice('lounge'); },
  },
  ...['connection','stats','viewer','switch'].map(part => ({
    name:'voice-' + part, title:'Voice · ' + part, size:[1440,900], voice:true,
    mockup:{screen:'parts',pick:'.cbox[data-n=' + ({connection:'conn',stats:'stats',viewer:'wonly',switch:'wonly'}[part]) + ']',mode:'element'},
    async setup(app) {
      if (part === 'connection') {
        await app.joinVoice('lounge');
        await app.waitFor('ping', "document.querySelector('#sl-call-text')?.textContent.includes('ms')");
        await app.click('#sl-call');
        // Real numbers, as drawn: the listeners' audio stats and a few round trips.
        await app.waitFor('audio stats and sparkline', "/Opus/.test(document.querySelector('.connection-pop')?.textContent) && (document.querySelector('.connection-pop .spark path')?.getAttribute('d') || '').split(/[LM]/).length > 4", 30000);
      } else {
        if (part === 'switch') await app.joinVoice('squad');
        else await app.ready();
        await app.openChannel('lounge');
        await app.click('.tile-watch');
        await app.waitFor('playing', "document.querySelector('.media-tile video')?.videoWidth > 0");
        if (part === 'stats') {
          await app.click('[data-stream-action=stats]');
          await app.waitFor('receiver stats', "/fps/.test(document.querySelector('.stream-stats-overlay .kv')?.textContent) && /Mbps/.test(document.querySelector('.stream-stats-overlay .kv')?.textContent)");
        }
      }
    },
  })),
  ...['denied','listen','unplug','conn','ended'].map(state => ({
    name:'voice-' + state, title:'Voice · ' + state, size:[1440,900], voice:true,
    mockup:{screen:'states',pick:'.cbox[data-n=' + (state === 'unplug' ? 'device' : state) + ']',mode:'element'},
    async setup(app) {
      await app.ready();
      if (state === 'ended') {
        await app.openChannel('lounge');
        await app.click('.tile-watch');
        await app.waitFor('stream playing', "document.querySelector('.media-tile video')?.videoWidth > 0");
        await app.h.stopDemoStream();
        await app.waitFor('ended overlay', "!!document.querySelector('.stream-ended')");
        return;
      }
      if (state === 'conn') await app.eval("import(new URL('room-media.mjs', document.querySelector('script[src*=app]').src)).then(({Peer}) => { Peer.prototype.start = async function() { throw Error('Media path unavailable'); }; })");
      if (state === 'denied') await app.eval("window.denyShotMic = true");
      // W238: the first join on a device asks; a remembered choice would join at once.
      await forgetJoinChoice(app);
      await app.openChannel('lounge');
      await app.click('.join-prompt [data-action=' + (state === 'listen' ? 'listen-only' : 'confirm-voice') + ']');
      if (state === 'listen') {
        await app.waitFor('listening', "!!document.querySelector('.listening-only')");
        await app.openChannel('general');
      } else if (state === 'unplug') {
        await app.waitFor('connected', "document.querySelector('.media-call').textContent.includes('Voice connected')");
        await app.eval("window.shotMic.getAudioTracks()[0].dispatchEvent(new Event('ended'))");
        await app.waitFor('disconnected input', "!!document.querySelector('.call-state[data-issue=unplug]')");
      } else await app.waitFor('call state', "document.querySelector('.call-state')?.dataset.issue === " + JSON.stringify(state === 'conn' ? 'retry' : 'denied'));
    }
  })),
  ...['share','golive','decode','decode-none','decode-unsupported','switch-pending','switch-failed','grant-toast','mic-toast','toasts'].map(name=>({
    name:name==='share'||name==='golive'?name:'stream-'+name,title:'Streaming · '+name,size:[1440,900],voice:true,streaming:true,
    scene:name.startsWith('decode')?name:'join',
    mockup:name==='share'||name==='golive'?{screen:name,pick:device}:{screen:'states',pick:'.cbox[data-n='+ (name.startsWith('decode')?'decode':name.startsWith('switch')?'switch':'toasts')+']',mode:'element'},
    setup:app=>streamingShot(app,name),
  })),
  {
    name: 'voice', title: 'Voice · watching Mara’s stream · 1440 × 900', size: [1440, 900], voice: true,
    mockup: { screen: 'voice', pick: device },
    async setup(app) {
      await app.joinVoice('lounge');
      await app.waitFor('Mara’s stream offer', "!!document.querySelector('.voice-stage .share-offer [data-action=watch-stream]')");
      await app.click('.voice-stage .share-offer [data-action=watch-stream]');
      await app.waitFor('stream playing', "[...document.querySelectorAll('.media-tile video')].some(v => v.videoWidth > 0 && v.getVideoPlaybackQuality().totalVideoFrames > 20)", 40000);
      await app.click('#voice-chat-toggle');
      await wait(1500);
    },
  },
  {
    // Work package 10. The mockup's toast (“Noise suppression: Standard”) is
    // the echo of a real change, so the setup makes one.
    name: 'settings', title: 'Settings · Voice & video, a change just saved · 1440 × 900', size: [1440, 900],
    mockup: { screen: 'settings', pick: device },
    async setup(app) {
      await app.ready();
      await app.click('#open-settings');
      await app.click('[data-page=media]');
      await app.waitFor('settings open', "document.querySelector('#settings-editor')?.open");
      await app.click('#prefs-sens input[value=manual]');
      await app.click('#prefs-ns input[value=off]');
      await app.click('#prefs-ns input[value=standard]');
      await app.waitFor('toast', "!document.querySelector('#settings-toast').hidden && /Standard/.test(document.querySelector('#settings-toast-text').textContent)");
      await app.eval('document.activeElement?.blur()');
      await wait(400);
    },
  },
  {
    // Work package 10, the mockup's “server setting didn’t save”: a refused
    // save stays beside its field with the reason, and offers Copy text and
    // Ask an owner. A fetch stub makes the host refuse set_server_profile.
    name: 'srvsave', title: 'Settings · Name & icon, a server save refused (permission) · card crop', size: [1440, 900],
    mockup: { screen: 'states', pick: '.cbox[data-n=ssave]', mode: 'element' },
    clipTo: '#server-name-group',
    async setup(app) {
      await app.ready();
      await app.eval(`(() => { const real = window.fetch; window.fetch = async (url, init) => {
        if (String(url).includes('/api/v1/request') && /set_server_profile/.test(String(init?.body))) return new Response(JSON.stringify({ ok: false, error: 'forbidden' }), { status: 200, headers: { 'content-type': 'application/json' } });
        return real(url, init); }; })()`);
      await app.click('#open-settings');
      await app.click('[data-page=health]');
      await app.waitFor('server identity', "document.querySelector('#server-identity').checkVisibility()");
      await app.eval(`(() => { const i = document.querySelector('#server-name-input'); i.value = 'After Hours Club'; i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
      await app.click('#server-profile-save');
      await app.waitFor('refused', "document.querySelector('#server-profile-status')?.dataset.state === 'error' && !!document.querySelector('#server-profile-form .sst-actions button')");
      await app.eval('document.activeElement?.blur()');
      await wait(400);
    },
  },
  {
    name: 'entry', title: 'Join with an invite: paste a link (signed out) · 1440 × 900', size: [1440, 900], signedOut: true,
    mockup: { screen: 'invite', pick: device, reference: CLOSEST + ' (a pasted link opens the invite page, state `invite`)' },
    async setup(app) {
      await app.waitFor('entry page', "!document.querySelector('#entry').hidden && document.fonts.status === 'loaded'");
      await app.click('#entry-mode');
      await app.waitFor('invite fields', "!document.querySelector('#guest-fields').hidden");
      await wait(300);
    },
  },
  // The mockup draws the invite card and two annotation columns on one canvas.
  ...[['invite', 'Invite page · Mara’s invite · 1440 × 900', [1440, 900]],
    ['invite-820', 'Invite page at the 820 × 560 minimum', [820, 560], 'invite card without annotation columns'],
    ['invite-phone', 'Phone · invite page · 390 × 844', [390, 844], 'invite card without annotation columns', true]].map(([name, title, size, reference, mobile]) => ({
    name, title, size, mobile, invite: true,
    mockup: { screen: 'invite', pick: device, ...(reference ? { reference } : {}) },
    async setup(app) {
      await app.waitFor('invite page', "document.querySelector('#inv-card')?.dataset.state === 'valid' && document.fonts.status === 'loaded' && [...document.images].every((i) => i.complete)");
      await wait(300);
    },
  })),
  {
    name: 'settings-appearance', title: 'Settings · Themes and message density · 1440 × 900', size: [1440, 900],
    // The mockup draws no Appearance page; its settings screen shows Voice & audio.
    mockup: { screen: 'settings', pick: device, reference: CLOSEST + ' (Voice & audio panel)' },
    async setup(app) {
      await app.ready();
      await app.click('#open-settings');
      await app.click('[data-page=appearance]');
      await app.waitFor('settings open', "document.querySelector('#settings-editor')?.open");
      // A script click leaves focus on the item focused at open (Profile);
      // a pointer click moves it without a ring. Drop it, as the settings state does.
      await app.eval('document.activeElement?.blur()');
      await wait(400);
    },
  },
  ...['compact', 'comfy'].map((density) => ({
    name: 'chat-density-' + density, title: `Text chat · ${density} message density · 1440 × 900`, size: [1440, 900], density,
    mockup: { screen: 'chat', pick: device, reference: CLOSEST + ' (default density)' },
    setup: chatInCall,
  })),
  ...THEMES.map((theme) => ({
    name: 'chat-theme-' + theme, title: `Text chat · theme ${theme} · 1440 × 900`, size: [1440, 900], theme,
    mockup: { screen: 'chat', pick: device, reference: CLOSEST + ' (drawn in the Dark theme)' },
    setup: chatInCall,
  })),
  // Work package 4: unread, mention and muted rows, and the notification menu.
  {
    name: 'notify-menu', title: 'Notification settings for #general (header bell) · 1440 × 900', size: [1440, 900],
    mockup: { screen: 'parts', pick: '[data-n=notif]', mode: 'element', reference: 'mockup component (parts: notif)' },
    async setup(app) {
      await app.ready();
      await app.waitFor('seeded sidebar', "!!document.querySelector('#channels .channel-badge') && !!document.querySelector('#channels .is-muted')");
      await app.click('#head-notifications');
      await app.waitFor('menu open', "document.querySelector('#notify-menu').matches(':popover-open')");
      await wait(300);
    },
  },
  {
    name: 'sidebar-phone', title: 'Phone · channel list with unread, mention and muted rows · 390 × 844', size: [390, 844], mobile: true,
    mockup: { screen: 'chat', pick: device, reference: CLOSEST + ' (the desktop sidebar draws these rows)' },
    async setup(app) {
      await app.ready();
      await app.click('#nav-toggle');
      await app.waitFor('channel drawer', "document.body.dataset.navOpen === 'true' && !!document.querySelector('#channels .channel-badge')");
      await wait(400);
    },
  },
  {
    name: 'notify-menu-phone', title: 'Phone · notification settings for #general · 390 × 844', size: [390, 844], mobile: true,
    mockup: { screen: 'parts', pick: '[data-n=notif]', mode: 'element', reference: 'mockup component (parts: notif)' },
    async setup(app) {
      await app.ready();
      await app.click('#head-more');
      await app.waitFor('more menu', "document.querySelector('#head-menu').matches(':popover-open')");
      await app.eval("[...document.querySelectorAll('#head-menu button')].find((x) => x.textContent.includes('Notification')).click()");
      await app.waitFor('menu open', "document.querySelector('#notify-menu').matches(':popover-open')");
      await wait(300);
    },
  },
  // Work package 13: the phone frames of the mockup's Mobile screen (drawn
  // 390 × 820 with a status bar and home bar; cut out at the state's size).
  {
    name: 'drawer-phone', title: 'Phone · channels drawer with the server rail, during a call · 390 × 844', size: [390, 844], mobile: true,
    mockup: { screen: 'mobile', pick: "document.querySelectorAll('.mob .phone .scr')[0]" },
    async setup(app) {
      await chatInCall(app);
      // Opened by a tap, as on a phone (no keyboard focus ring in the drawer).
      const at = await app.eval("(() => { const r = document.querySelector('#nav-toggle').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()");
      await app.browser.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [at] });
      await app.browser.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await app.waitFor('channel drawer', "document.body.dataset.navOpen === 'true'");
      await wait(400);
    },
  },
  {
    // The on-screen keyboard is simulated: the viewport shrinks to the part
    // above it (844 − 336 px) while the composer has focus.
    name: 'typing-phone', title: 'Phone · typing during a call, keyboard open (visible part) · 390 × 508', size: [390, 508], mobile: true,
    mockup: { screen: 'mobile', pick: "document.querySelectorAll('.mob .phone .scr')[2]", reference: 'mockup phone drawn with its keyboard; the app shot is the part above the keyboard' },
    async setup(app) {
      await viewport(app.browser, [390, 844], true);
      await chatInCall(app);
      // A touch on the composer (what brings an on-screen keyboard), then the focus.
      await app.eval("(() => { const m = document.querySelector('#message'); m.dispatchEvent(new PointerEvent('pointerdown', { pointerType: 'touch', bubbles: true })); m.focus(); m.value = 'on my way, 2 min'; m.dispatchEvent(new Event('input')); })()");
      await viewport(app.browser, [390, 508], true);
      await app.waitFor('header chip', "document.body.dataset.keyboard === 'open' && document.querySelector('#call-chip')?.checkVisibility()");
      await wait(300);
    },
  },
  {
    name: 'voice-phone', title: 'Phone · watching Mara’s stream in the call · 390 × 844', size: [390, 844], mobile: true, voice: true,
    mockup: { screen: 'mobile', pick: "document.querySelectorAll('.mob .phone .scr')[3]" },
    async setup(app) {
      await app.joinVoice('lounge');
      await app.waitFor('Mara’s stream offer', "!!document.querySelector('.voice-stage .share-offer [data-action=watch-stream]')");
      await app.click('.voice-stage .share-offer [data-action=watch-stream]');
      await app.waitFor('stream playing', "[...document.querySelectorAll('.media-tile video')].some(v => v.videoWidth > 0 && v.getVideoPlaybackQuality().totalVideoFrames > 20)", 40000);
      await wait(1500);
    },
  },
  {
    // Work package 12. The mockup draws health as a full-screen settings
    // view; here it is the Settings dialog at its widest. The demo seeds the
    // 24 h history and the deployment (dev-ui DEMO.health).
    name: 'health', title: 'Settings · Server · Overview & health (owner) · 1440 × 900', size: [1440, 900],
    mockup: { screen: 'health', pick: device },
    async setup(app) {
      await app.ready();
      await app.click('#open-settings');
      await app.click('[data-page=health]');
      await app.waitFor('health page', "document.querySelector('.health-view')?.dataset.health === 'ready' && !!document.querySelector('.hl-plot .hl-peak')");
      // The host samples video out every 10 s; the page asks again as often.
      await app.waitFor('first video sample', "!document.querySelector('.hl-kpis').textContent.includes('measuring')", 30000);
      // Settings focuses its first page on open; the mockup draws no focus.
      await app.eval('document.activeElement?.blur()');
      await wait(400);
    },
  },
  {
    // "Update available", as the mockup draws it: the owner checks for an
    // update against a local release feed (ui-shots serves one announcing
    // 99.0.0 on loopback; the host allows plain HTTP only there), and the
    // steps open for the new version.
    name: 'health-steps', title: 'Settings · Overview & health · update available, with its steps · 1440 × 900', size: [1440, 900],
    mockup: { screen: 'health', pick: device },
    updateFeed: true,
    async setup(app) {
      await app.ready();
      await app.click('#open-settings');
      await app.click('[data-page=health]');
      await app.waitFor('health page', "document.querySelector('.health-view')?.dataset.health === 'ready'");
      await app.waitFor('first video sample', "!document.querySelector('.hl-kpis').textContent.includes('measuring')", 30000);
      await app.click('[data-action=check-update]');
      await app.waitFor('update available', "document.querySelector('.hl-upd .hl-pill')?.dataset.tone === 'warn' && document.querySelector('.hl-steps-wrap').open");
      await app.eval('document.activeElement?.blur()');
      await wait(400);
    },
  },
  // Work package 6: threads and pins, seeded through the host (dev-ui
  // --fixture threads): the thread under Jules's config message (Theo, Mara,
  // Theo; Jamie read up to Mara's) and Jamie's pin in #announcements.
  {
    name: 'thread-pane', title: 'Thread pane where Members sits (fixture) · 1440 × 900', size: [1440, 900], fixture: 'threads',
    mockup: { screen: 'parts', pick: '[data-n=thrp]', mode: 'element', reference: 'mockup component (parts: thrp)' },
    setup: (app) => openThread(app),
  },
  {
    name: 'thread-row', title: 'Thread row under its root, unread (fixture) · 1440 × 900', size: [1440, 900], fixture: 'threads',
    mockup: { screen: 'chat', pick: device, reference: CLOSEST + ' (chat: the "3 replies" row under Jules)' },
    async setup(app) {
      await app.ready();
      await app.waitFor('thread row', "!!document.querySelector('#feed .thr:not(.is-unread)') || !!document.querySelector('#feed .thr.is-unread')");
      await app.hover("[...document.querySelectorAll('#feed .post')].find((p) => p.textContent.includes('config that fixed'))");
    },
  },
  {
    name: 'thread-pane-820', title: 'Thread pane as a drawer at 820 × 560 (fixture)', size: [820, 560], fixture: 'threads',
    mockup: { screen: 'parts', pick: '[data-n=thrp]', mode: 'element', reference: 'mockup component (parts: thrp); the drawer is proposed' },
    setup: (app) => openThread(app),
  },
  {
    name: 'thread-pane-phone', title: 'Phone · thread as a full-screen sheet (fixture) · 390 × 844', size: [390, 844], mobile: true, fixture: 'threads',
    mockup: { screen: 'parts', pick: '[data-n=thrp]', mode: 'element', reference: 'mockup component (parts: thrp); the sheet is proposed' },
    setup: (app) => openThread(app),
  },
  {
    name: 'threads-list', title: 'Threads list from the header (fixture) · 1440 × 900', size: [1440, 900], fixture: 'threads',
    mockup: { screen: 'chat', pick: device, reference: CLOSEST + ' (the header\'s Threads button; the list is not drawn)' },
    async setup(app) {
      await app.ready();
      await app.waitFor('thread row', "!!document.querySelector('#feed .thr')");
      await app.click('#head-threads');
      await app.waitFor('list open', "document.querySelector('#threads-menu').matches(':popover-open') && !!document.querySelector('#threads-menu .list-row')");
      await wait(300);
    },
  },
  {
    name: 'pins-list', title: 'Pinned messages in #announcements (fixture) · 1440 × 900', size: [1440, 900], fixture: 'threads',
    mockup: { screen: 'chat', pick: device, reference: CLOSEST + ' (the header\'s Pinned button; the list is not drawn)' },
    async setup(app) {
      await app.ready();
      await app.openChannel('announcements');
      await app.waitFor('pin row', "!!document.querySelector('#feed .ev-pin')");
      await app.click('#head-pins');
      await app.waitFor('list open', "document.querySelector('#pins-menu').matches(':popover-open') && !!document.querySelector('#pins-menu .pin-row')");
      await wait(300);
    },
  },
  {
    name: 'focus-states', title: 'Foundation reference · Focus, disabled, light theme', size: [1440, 900], mockupOnly: true,
    mockup: { screen: 'parts', pick: '[data-n=focus]', mode: 'element', reference: 'mockup component only, no app state' },
  },
  // Work package 9: the command palette, the shortcut sheet and Settings › Keybinds.
  {
    name: 'palette', title: 'Command palette · “lo” while in Lounge · 1440 × 900', size: [1440, 900], inCall: true,
    mockup: { screen: 'palette', pick: device },
    async setup(app) {
      await chatInCall(app);
      await openPalette(app, 'lo');
    },
  },
  {
    name: 'palette-empty', title: 'Command palette · empty query (unread, recent, suggested) · 1440 × 900', size: [1440, 900], inCall: true,
    // Layout only: the mockup draws the query “lo”, not an empty query.
    mockup: { screen: 'palette', pick: device, reference: 'layout only: the mockup draws the query “lo”, not an empty query' },
    async setup(app) {
      await chatInCall(app);
      await openPalette(app, '');
    },
  },
  {
    name: 'palette-820', title: 'Command palette · “lo” while in Lounge · 820 × 560 minimum', size: [820, 560], inCall: true,
    mockup: { screen: 'palette', pick: device, reference: CLOSEST + ' (the mockup draws the palette at 1440 × 900)' },
    async setup(app) {
      await chatInCall(app);
      await openPalette(app, 'lo');
    },
  },
  {
    name: 'palette-phone', title: 'Phone · command palette, the mockup’s card · 390 × 844', size: [390, 844], mobile: true, inCall: true,
    mockup: { screen: 'palette', pick: device, reference: CLOSEST + ' (the mockup draws the same card at 1440 × 900)' },
    async setup(app) {
      await chatInCall(app);
      await openPalette(app, 'lo');
    },
  },
  {
    name: 'shortcut-sheet', title: 'Shortcut sheet (press ?) · 1440 × 900', size: [1440, 900],
    mockup: { screen: 'parts', pick: '[data-n=keys]', mode: 'element', reference: 'mockup component (parts: keys)' },
    async setup(app) {
      await app.ready();
      await app.eval("document.activeElement?.blur(); window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }))");
      await app.waitFor('sheet open', "document.querySelector('#shortcut-sheet')?.open");
      await wait(400);
    },
  },
  {
    name: 'shortcut-sheet-820', title: 'Shortcut sheet (press ?) · 820 × 560 minimum', size: [820, 560],
    mockup: { screen: 'parts', pick: '[data-n=keys]', mode: 'element', reference: 'mockup component (parts: keys)' },
    async setup(app) {
      await app.ready();
      await app.eval("document.activeElement?.blur(); window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }))");
      await app.waitFor('sheet open', "document.querySelector('#shortcut-sheet')?.open");
      await wait(400);
    },
  },
  {
    name: 'shortcut-sheet-phone', title: 'Phone · shortcut sheet, a compact card · 390 × 844', size: [390, 844], mobile: true,
    mockup: { screen: 'parts', pick: '[data-n=keys]', mode: 'element', reference: 'mockup component (parts: keys); the phone sheet is not drawn' },
    async setup(app) {
      await app.ready();
      await app.eval("document.activeElement?.blur(); window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }))");
      await app.waitFor('sheet open', "document.querySelector('#shortcut-sheet')?.open");
      await wait(400);
    },
  },
  // The mockup's Keybinds component: a row recording, with a browser key
  // it refused in a warning right under it (one state, as drawn).
  ...[['', [1440, 900], false, '1440 × 900'], ['-820', [820, 560], false, '820 × 560 minimum'], ['-phone', [390, 844], true, '390 × 844']].map(([suffix, size, mobile, where]) => ({
    name: 'keybinds' + suffix, title: (mobile ? 'Phone · ' : '') + 'Settings · Keybinds, Show connection details recording, Ctrl Shift I refused under it · ' + where, size, mobile,
    mockup: { screen: 'parts', pick: '[data-n=kbind]', mode: 'element', reference: 'mockup component (parts: kbind)' },
    setup: keybindsRefused,
  })),
  // Work package 5: message search. Last, as their setup posts Jules's
  // stutter notes (the mockup's results) into #general and #dev-builds.
  {
    name: 'search', title: 'Search · from:Jules has:code stutter, result 1 in context · 1440 × 900', size: [1440, 900], voice: true,
    mockup: { screen: 'search', pick: device },
    setup: (app) => searchState(app, { show: true }),
  },
  {
    name: 'search-820', title: 'Search at the 820 × 560 minimum · result 1 in context', size: [820, 560], voice: true,
    mockup: { absent: 'The mockup draws search at 1440 px only (its 820 px frame has no search), so there is nothing to compare this with.' },
    setup: (app) => searchState(app, { show: true }),
  },
  {
    name: 'search-phone', title: 'Phone · search results sheet · 390 × 844', size: [390, 844], mobile: true,
    mockup: { absent: 'The mockup has no phone search view (it draws search at desktop width only), so there is nothing to compare this with.' },
    setup: (app) => searchState(app, { show: false }),
  },
  {
    name: 'search-phone-result', title: 'Phone · a search result in context · 390 × 844', size: [390, 844], mobile: true,
    mockup: { absent: 'The mockup has no phone search view (it draws search at desktop width only), so there is nothing to compare this with.' },
    setup: (app) => searchState(app, { show: true }),
  },
  // Owner feedback 1 (chat side): the pickers inside the view, a borderless
  // image under its message, and the context menus.
  {
    name: 'fb-emoji', title: 'Emoji picker: fixed size above the composer, every Unicode emoji, skin tones · 1440 × 900', size: [1440, 900],
    mockup: { absent: 'Owner feedback 1 replaced the mockup’s picker contents (the full Unicode set, groups and skin tones).' },
    async setup(app) {
      await app.ready();
      await app.click('#emoji-btn');
      await app.waitFor('emoji grid', "document.querySelectorAll('#emoji-popover .emoji-cell').length > 1500");
      await wait(300);
    },
  },
  {
    name: 'fb-gif-phone', title: 'Phone · GIF picker inside the view · 390 × 844', size: [390, 844], mobile: true,
    mockup: { absent: 'The mockup draws no phone GIF picker; owner feedback 1 (it opened off the bottom of the screen).' },
    async setup(app) {
      await app.ready();
      await app.click('#gif-btn');
      await app.waitFor('GIF picker', "document.querySelector('#gif-popover').matches(':popover-open')");
      await wait(1200);
    },
  },
  {
    name: 'fb-image-menu', title: 'A borderless image and its context menu (right-click) · 1440 × 900', size: [1440, 900],
    mockup: { absent: 'Owner feedback 1: borderless images and context menus are not drawn in the mockup.' },
    async setup(app) {
      await app.ready();
      await app.waitFor('image', "!!document.querySelector('#feed img.post-image')?.complete", 30000);
      await app.eval(`(() => { const i = document.querySelector('#feed img.post-image'); i.scrollIntoView({ block: 'center' }); const r = i.getBoundingClientRect();
        i.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: r.left + r.width * 0.7, clientY: r.top + r.height / 2 })); })()`);
      await app.waitFor('menu', "document.querySelector('#context-menu').matches(':popover-open')");
      await wait(300);
    },
  },
  {
    name: 'fb-message-menu', title: 'A message’s context menu at the pointer, with Copy link · 1440 × 900', size: [1440, 900],
    mockup: { absent: 'Owner feedback 1: the mockup draws More from the toolbar, not at the pointer.' },
    async setup(app) {
      await app.ready();
      await app.eval(`(() => { const t = [...document.querySelectorAll('#feed .post .post-text')].at(-2); const r = t.getBoundingClientRect();
        t.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: r.left + 60, clientY: r.top + r.height / 2 })); })()`);
      await app.waitFor('menu', "document.querySelector('#message-menu').matches(':popover-open')");
      await wait(300);
    },
  },
];

// Ctrl Shift I on "Show connection details", as the mockup draws it: the
// browser keeps it for its developer tools,
// as the mockup's warning says (a page never receives it, so the key is
// sent as an event). The row keeps recording under the warning.
async function keybindsRefused(app) {
  await openKeybinds(app);
  await app.eval("document.querySelector('.kbrow-wrap[data-id=connection] .kb-key').scrollIntoView({ block: 'center' }); document.querySelector('.kbrow-wrap[data-id=connection] .kb-key').click()");
  await app.waitFor('recording', "!!document.querySelector('.kbrow-wrap[data-id=connection] .rec')");
  await app.eval(`document.querySelector('.kbrow-wrap[data-id=connection] .kb-key').dispatchEvent(new KeyboardEvent('keydown', { key: 'I', code: 'KeyI', ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true }))`);
  await app.waitFor('reserved warning', "document.querySelector('.kbrow-wrap[data-id=connection] .kb-warn b')?.textContent.includes('developer tools') && !!document.querySelector('.kbrow-wrap[data-id=connection] .rec')");
  await app.eval("document.querySelector('.kbrow-wrap[data-id=connection]').scrollIntoView({ block: 'center' })");
  await wait(400);
}

async function openKeybinds(app) {
  await app.ready();
  await app.click('#open-settings');
  await app.click('[data-page=keybinds]');
  await app.waitFor('keybinds page', "!!document.querySelector('.kbrow-wrap[data-id=palette] .kb-key')");
}

// Ctrl K from the composer, then type the query (real key events, so the
// palette's own input handling runs).
async function openPalette(app, query) {
  const b = app.browser;
  await app.eval("document.querySelector('#message').focus()");
  await b.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', modifiers: 2, key: 'k', code: 'KeyK', windowsVirtualKeyCode: 75, nativeVirtualKeyCode: 75 });
  await b.send('Input.dispatchKeyEvent', { type: 'keyUp', modifiers: 2, key: 'k', code: 'KeyK', windowsVirtualKeyCode: 75, nativeVirtualKeyCode: 75 });
  await app.waitFor('palette open', "document.querySelector('#palette')?.open");
  if (query) await b.send('Input.insertText', { text: query });
  await wait(500);
}

// Search as in the mockup: Ctrl F, from:Jules and has:code as tokens, then
// "stutter"; with `show`, Down shows result 1 in the feed. Jules's notes are
// posted once per host (not with --connect, which has no API here).
async function searchState(app, { show }) {
  const h = app.h;
  if (h.api && !h.searchSeeded) {
    h.searchSeeded = true;
    const say = (ch, body, n) => h.api('jules', 'history', { op: 'send_message', channel_id: h.channels[ch], client_message_id: 'ui-shots-search-' + n, body, upload_ids: [] });
    const fence = '```';
    await say('devBuilds', ['frame pacing fix for the stutter landed in 1.4.1:', fence + 'toml', '[capture]', 'pacing = "vsync"', 'queue = 2', fence].join('\n'), 1);
    await say('devBuilds', ['repro for the stutter on dual GPU, run this twice:', fence + 'sh', 'noise --trace capture', 'noise --trace capture --gpu 1', fence].join('\n'), 2);
    await say('general', ['the stutter is the browser capture path, native is clean. logs:', fence + 'text', 'capture: browser (getDisplayMedia)', 'frames: 3 dropped of 600', fence].join('\n'), 3);
  }
  if (await app.eval("document.body.dataset.layout === 'phone'")) await app.ready();
  else await chatInCall(app);
  const input = "document.querySelector('#search-input')";
  const type = (text) => app.eval(`(() => { const i = ${input}; i.focus(); i.value = ${JSON.stringify(text)}; i.setSelectionRange(i.value.length, i.value.length); i.dispatchEvent(new Event('input', { bubbles: true })); })()`);
  const press = (key, opts = {}) => app.eval(`${input}.dispatchEvent(new KeyboardEvent('keydown', { key: ${JSON.stringify(key)}, bubbles: true, cancelable: true, ...${JSON.stringify(opts)} })); void 0`);
  await app.eval("document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', ctrlKey: true, bubbles: true, cancelable: true })); void 0");
  await app.waitFor('search open', "document.body.dataset.search === 'open'");
  await type('from:Jul');
  await app.waitFor('Jules suggested', "document.querySelector('#search-suggest').textContent.includes('Jules')");
  await press('Enter');
  await type('has:code ');
  await app.waitFor('two chips', "document.querySelectorAll('#search-pane .fchip:not(.add)').length === 2");
  await type('stutter');
  await app.waitFor('results', "[...document.querySelectorAll('#search-pane .rcard')].some((c) => c.querySelector('mark'))");
  if (show) {
    await press('ArrowDown');
    await app.waitFor('result shown', "!document.querySelector('#search-ctxbar').hidden && !!document.querySelector('#feed .post.is-jumped')");
    // Hold the hit's blue edge for the picture (it fades over 2.4 s).
    await app.eval("(() => { const r = document.querySelector('#feed .post.is-jumped'); clearTimeout(r.jumpTimer); r.getAnimations().forEach((a) => { a.currentTime = 0; a.pause(); }); })()");
  }
  await app.waitFor('images and fonts', "document.fonts.status === 'loaded' && [...document.images].every(i => i.complete)");
  await wait(300);
}

// The seeded thread, opened from its row (work package 6, fixture).
async function openThread(app) {
  await app.ready();
  await app.waitFor('thread row', "!!document.querySelector('#feed .thr')");
  await app.eval("document.querySelector('#feed .thr').scrollIntoView({ block: 'center' })");
  await app.click('#feed .thr');
  await app.waitFor('thread pane', "!document.querySelector('#thread-pane').hidden && document.querySelectorAll('#thread-list .post').length >= 3");
  await wait(300);
}

// --------------------------------------------------------------- app driver
function driver(b, h, voiceAvailable) {
  const q = (s) => 'document.querySelector(' + JSON.stringify(s) + ')';
  const app = {
    browser: b, h, voiceAvailable,
    eval: (js) => b.evaluate(js),
    async waitFor(label, js, ms = 25000) {
      const end = Date.now() + ms;
      let last;
      while (Date.now() < end) {
        try { if (await b.evaluate(js)) return; } catch (e) { last = e; }
        await wait(150);
      }
      throw Error('Timed out waiting for ' + label + (last ? ' (' + last.message + ')' : ''));
    },
    // Programmatic click: works for controls inside closed drawers too.
    async click(sel) {
      await app.waitFor(sel, `!!${q(sel)} && !${q(sel)}.disabled`);
      await b.evaluate(`${q(sel)}.click()`);
    },
    async ready() {
      await app.waitFor('signed-in client', "!document.querySelector('#panes').hidden && !document.querySelector('#message').disabled");
      if (h.seed === 'demo')
        await app.waitFor('seeded #general', "document.querySelector('#feed').textContent.includes('joining after Mara')");
      await app.waitFor('images and fonts', "document.fonts.status === 'loaded' && [...document.images].every(i => i.complete)");
      await wait(300);
    },
    // The host answers bursts beyond its 4 database slots with server_busy, and
    // the client shows that until its next refresh. Refresh until it clears.
    async settle(ms = 30000) {
      const busy = "/busy/i.test(document.querySelector('#channel-description')?.textContent) || /unavailable/i.test(document.querySelector('#online-members')?.textContent)";
      const end = Date.now() + ms;
      while (await b.evaluate(busy)) {
        if (Date.now() > end) return false;
        await b.evaluate("window.dispatchEvent(new Event('noise:refresh'))");
        await wait(1500);
      }
      return true;
    },
    // Move the (virtual) mouse over an element; headless, no real pointer.
    async hover(js) {
      const r = await b.evaluate(`(() => { const el = ${js}; if (!el) return null; const r = el.getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + Math.min(r.height / 2, 20) }; })()`);
      if (r) await b.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: r.x, y: r.y });
      await wait(150);
    },
    async openChannel(key) {
      await app.click(`#channels button[data-id="${h.channels[key]}"]`);
    },
    async joinVoice(key) {
      await app.ready();
      const room = h.channels[key];
      // W238: a remembered "listen only" would join without the mic; forgotten,
      // the first join asks and the mic is chosen here.
      await forgetJoinChoice(app);
      await app.click(`#voice-room-${room} [data-action=join-voice]`);
      await app.eval("document.querySelector('.join-prompt [data-action=confirm-voice]')?.click()");
      await app.waitFor('in voice', "document.querySelector('.media-call')?.textContent.includes('Voice connected')");
    },
  };
  return app;
}

async function shoot(b, [width, height], file, clip) {
  const { data } = await b.send('Page.captureScreenshot', {
    format: 'png', clip: { x: 0, y: 0, width, height, ...clip, scale: 1 },
  });
  await fsp.writeFile(file, Buffer.from(data, 'base64'));
}
// The screen's orientation is set with the size: left out, Chromium can
// report landscape-primary for a 390 × 844 phone.
async function viewport(b, [width, height], mobile = false) {
  const sideways = width > height;
  await b.send('Emulation.setDeviceMetricsOverride', {
    width, height, deviceScaleFactor: 1, mobile,
    screenOrientation: sideways ? { type: 'landscapePrimary', angle: 90 } : { type: 'portraitPrimary', angle: 0 },
  });
  if (mobile) await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
}

export async function inspectAppState(state, h, voiceAvailable, inspect, themeOverride, track = (p) => p) {
  const b = await track(launchBrowser({ label: 'ui-shots-' + state.name, disableGpu: true }));
  try {
    await viewport(b, state.size, state.mobile);
    const appearance = { theme: themeOverride || state.theme, density: state.density };
    if (appearance.theme || appearance.density) {
      await b.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `try{const k=${JSON.stringify(APPEARANCE_KEY)},v=JSON.parse(localStorage.getItem(k)||'{}');
          Object.assign(v,${JSON.stringify(appearance)});localStorage.setItem(k,JSON.stringify(v));}catch{}`,
      });
    }
    // A capture is never "reading": the host's read markers stay as seeded,
    // whichever states ran before.
    await b.send('Page.addScriptToEvaluateOnNewDocument', { source: 'document.hasFocus = () => false;' });
    // Generated microphone, as for the voice members.
    await b.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `Object.defineProperty(navigator.mediaDevices,'getUserMedia',{value:async()=>{
        if(window.denyShotMic) throw new DOMException('Denied','NotAllowedError');
        const c=new AudioContext(),o=c.createOscillator(),g=c.createGain(),d=c.createMediaStreamDestination();
        g.gain.value=0;o.connect(g);g.connect(d);o.start();window.shotMic=d.stream;return window.shotMic;}});`,
    });
    await b.navigate(state.invite ? h.invite : state.signedOut ? h.origin + '/client/' : h.signIn.jamie);
    const app = driver(b, h, voiceAvailable);
    try {
      await state.setup(app);
      return await inspect(app, b);
    } finally {
      // Separate profiles use the same demo account. Closing a tab alone leaves
      // a live voice lease, making the next scene offer a device transfer.
      if (h.seed === 'demo' && voiceAvailable && await b.evaluate(`(() => {
        const leave = document.querySelector('[data-action=leave-voice]');
        if (!leave) return false;
        const original = window.fetch.bind(window);
        window.fetch = async (...args) => {
          const response = await original(...args);
          let command;
          try { command = JSON.parse(args[1]?.body).request.command; } catch {}
          if (command?.op === 'online_members' && command.voice_channel === null &&
              (await response.clone().json()).ok) window.shotLeaveConfirmed = true;
          return response;
        };
        leave.click();
        return true;
      })()`)) {
        await app.waitFor('demo host acknowledged Leave', 'window.shotLeaveConfirmed', 5000);
      }
    }
  } finally {
    await b.close().catch(() => {});
  }
}

async function appShot(state, h, voiceAvailable, out, themeOverride, track) {
  await fsp.rm(path.join(out, state.name + '.png'), { force: true });
  return inspectAppState(state, h, voiceAvailable, async (app, b) => {
    const settled = state.signedOut || state.invite || await app.settle();
    // clipTo crops the capture to one element (for a state the mockup draws as a card).
    const clip = state.clipTo ? await b.evaluate(`(() => { const r = document.querySelector(${JSON.stringify(state.clipTo)}).getBoundingClientRect(); return { x: Math.floor(r.x), y: Math.floor(r.y), width: Math.ceil(r.width), height: Math.ceil(r.height) }; })()`) : undefined;
    await shoot(b, state.size, path.join(out, state.name + '.png'), clip);
    // A portrait phone shot of a call shows the call: a stream filling the
    // screen there (the sideways fill taken by mistake) covers it.
    const covered = state.mobile && state.size[1] > state.size[0] && await b.evaluate(`(() => {
      return document.body.dataset.streamFill === 'true' || [...document.querySelectorAll('.media-tile')].some((tile) => {
        const r = tile.getBoundingClientRect();
        return tile.checkVisibility() && r.width * r.height >= innerWidth * innerHeight * 0.9;
      });
    })()`);
    if (state.streaming) await b.evaluate("document.querySelector('[data-action=share-screen][aria-pressed=true]')?.click();document.querySelector('.sharing-menu:popover-open .danger')?.click()");
    // The picture is kept for inspection, but these make the capture a failure.
    return [
      ...(settled ? [] : ['host still busy at capture']),
      ...(covered ? ['a filled stream tile covers the call UI in a portrait shot'] : []),
      ...b.pageErrors.slice(0, 5).map((e) => 'page error: ' + e.split('\n')[0]),
    ];
  }, themeOverride, track);
}

// Cut the mockup frame out at native size, above everything else on the page.
// mode 'element' keeps the element's own width and height instead of the state size.
async function mockupShot(b, state, out, mockupFile) {
  await fsp.rm(path.join(out, state.name + '.mockup.png'), { force: true });
  await viewport(b, state.size, state.mobile);
  await b.navigate(pathToFileURL(mockupFile).href + '?bare#' + state.mockup.screen);
  const shown = await b.evaluate(`typeof show === 'function' && (document.body.classList.add('bare'), show(${JSON.stringify(state.mockup.screen)}), true)`);
  if (!shown) throw Error('no show() in ' + path.relative(ROOT, mockupFile));
  await b.evaluate('document.fonts.ready.then(() => true)');
  const pick = state.mockup.pick.startsWith('document') ? state.mockup.pick : `document.querySelector(${JSON.stringify(state.mockup.pick)})`;
  const element = state.mockup.mode === 'element';
  const [w, h] = state.size;
  const rect = await b.evaluate(`(() => {
    document.getElementById('__shot')?.remove();
    document.documentElement.style.overflow = 'hidden';
    const el = ${pick};
    if (!el) return null;
    const width = Math.ceil(el.getBoundingClientRect().width / (${element} ? (el.closest('.dwrap') ? Number(getComputedStyle(el.closest('.dwrap')).getPropertyValue('--s')) || 1 : 1) : 1));
    const host = document.createElement('div');
    host.id = '__shot';
    host.style.cssText = 'position:fixed;left:0;top:0;z-index:2147483647;overflow:hidden;background:var(--bg0,#0b0b0d);' +
      (${element} ? 'width:' + width + 'px;padding:0' : 'width:${w}px;height:${h}px');
    const clone = el.cloneNode(true);
    const isolateInvite = ${!!state.invite && w < 1440};
    clone.querySelectorAll('.pin').forEach(p => p.remove());
    if (isolateInvite) {
      const invite = clone.querySelector('.inv');
      invite.querySelectorAll(':scope > :not(.invc)').forEach(el => el.remove());
      Object.assign(invite.style, { padding: '16px', overflow: 'auto', placeItems: 'safe center', gridTemplateColumns: 'minmax(0, 1fr)' });
      invite.querySelector('.invc').style.maxWidth = '100%';
    }
    if (${element}) {
      // Keep rules that depend on the parent (for example .comps.c4 .cbox) in a one-column wrapper.
      const wrap = document.createElement('div');
      wrap.className = el.parentElement?.className || '';
      wrap.style.cssText = 'display:block;position:static;inset:auto;height:auto;overflow:visible;transform:none;padding:0;margin:0;width:' + width + 'px';
      Object.assign(clone.style, { position: 'static', width: width + 'px', margin: '0' });
      wrap.append(clone);
      host.append(wrap);
    } else {
      Object.assign(clone.style, { position:'absolute', left:'0', top:'0', width:'${w}px', height:'${h}px', transform:'none', zoom:'1', borderRadius:'0', boxShadow:'none', margin:'0' });
      // Rules that depend on the phone board (.mob .ev, .mob .comp, …) need
      // its class around the clone; the board's own box is neutralised.
      const board = el.closest('.mob');
      if (board) {
        const ctx = document.createElement('div');
        ctx.className = board.className;
        ctx.style.cssText = 'display:block;position:absolute;inset:auto;left:0;top:0;width:${w}px;height:${h}px;background:none;gap:0;padding:0;margin:0;transform:none';
        ctx.append(clone);
        host.append(ctx);
      } else host.append(clone);
    }
    document.body.append(host);
    if (isolateInvite) {
      const card = clone.querySelector('.invc').getBoundingClientRect();
      if (card.top < 0 || card.left < 0 || card.right > ${w} || clone.querySelector('.ifirst, .istates'))
        throw Error('Invite card outside the frame or annotation columns still visible');
    }
    const r = host.getBoundingClientRect();
    return [Math.ceil(r.width), Math.ceil(r.height)];
  })()`);
  if (!rect) throw Error('mockup element not found: ' + state.mockup.pick);
  if (rect[0] < 1 || rect[1] < 1) throw Error('mockup element has no size: ' + state.mockup.pick);
  await wait(300);
  const size = element ? rect : state.size;
  await shoot(b, size, path.join(out, state.name + '.mockup.png'));
  return size;
}

function indexHtml(results, meta) {
  const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]);
  const failed = results.filter((r) => r.failed);
  const skipped = results.filter((r) => r.app === 'skipped' && !r.failed);
  const figure = (label, kind, r, file) => {
    if (kind === 'ok' || kind === 'failed' || kind === 'earlier') return `<figure><figcaption>${label}${kind === 'failed' ? ' · <b class="err">capture failed</b>' : kind === 'earlier' ? ' · from an earlier run' : ''}</figcaption>${fs.existsSync(path.join(meta.out, file)) ? `<a href="${esc(file)}"><img src="${esc(file)}" alt="${label}: ${esc(r.title)}"></a>` : '<div class="miss">no image</div>'}</figure>`;
    const why = { skipped: 'skipped: ' + (r.skipReason || ''), none: 'no app state: mockup reference only', off: 'not rendered (--no-mockup)', absent: r.absent }[kind] || 'not captured';
    return `<figure><figcaption>${label}</figcaption><div class="miss">${esc(why)}</div></figure>`;
  };
  const rows = results.map((r) => `
<section id="${esc(r.name)}" class="${r.failed ? 'bad' : ''}">
  <h2>${esc(r.title)} <small>${esc(r.size.join(' × '))} · <code>${esc(r.name)}</code> · ${r.absent ? 'no mockup' : `mockup <code>show('${esc(r.mockup)}')</code>`}${r.earlierRun ? ' · from the run at ' + esc(r.earlierRun.slice(0, 16).replace('T', ' ')) + ' UTC' : ''}</small>${r.reference ? ` <span class="ref">reference: ${esc(r.reference)}</span>` : ''}</h2>
${(r.problems || []).map((p) => `  <p class="err">${esc(p)}</p>\n`).join('')}  <div class="pair">${figure('App', r.app, r, r.name + '.png')}${figure('Mockup', r.mock, r, r.name + '.mockup.png')}</div>
</section>`).join('\n');
  const summary = failed.length
    ? `<p class="err"><b>${failed.length} state${failed.length > 1 ? 's' : ''} failed:</b> ${failed.map((r) => `<a href="#${esc(r.name)}">${esc(r.name)}</a>`).join(', ')}</p>`
    : '<p class="ok">All requested captures succeeded.</p>';
  return `<!doctype html><html lang="en"><meta charset="utf-8"><title>Noise UI shots</title>
<meta name="viewport" content="width=device-width,initial-scale=1">
<style>
body{margin:0;padding:20px 24px;background:#0b0b0d;color:#e8e8ec;font:14px/1.45 system-ui,sans-serif}
h1{font-size:18px;margin:0 0 4px}h2{font-size:15px;margin:28px 0 10px}small{color:#8b8b94;font-weight:400}
nav a{color:#ffb562;margin-right:12px}nav a.bad{color:#ff7a7a}code{font:12px ui-monospace,monospace;color:#c9c9d1}
.pair{display:grid;grid-template-columns:1fr 1fr;gap:16px;align-items:start}
figure{margin:0}figcaption{color:#8b8b94;font-size:12px;margin-bottom:6px}
img{display:block;max-width:100%;height:auto;border:1px solid #2a2a30;border-radius:6px}
.err{color:#ff7a7a}.err a{color:inherit}.ok{color:#7fe3b5}.miss{padding:40px;border:1px dashed #333;color:#777;text-align:center}
.ref{font-size:12px;font-weight:500;color:#e8c07a;border:1px solid #5a4a2a;border-radius:6px;padding:1px 6px;white-space:nowrap}
section.bad h2{color:#ff9a9a}
</style>
<h1>Noise UI: app vs mockup</h1>
<p><small>Generated ${esc(meta.when)} by <code>node scripts/ui-shots.mjs</code> · seed ${esc(meta.seed)} · voice members ${meta.voice ? 'live' : 'off'}${meta.fixture ? ' · ' + esc(meta.fixture) + ' fixture (not the host)' : ''}${skipped.length ? ` · ${skipped.length} skipped` : ''}</small></p>
${summary}
<p><small>Pairs marked <span class="ref">reference: …</span> compare against the closest mockup screen, not a drawing of that exact state.</small></p>
<nav>${results.map((r) => `<a href="#${esc(r.name)}"${r.failed ? ' class="bad"' : ''}>${esc(r.name)}</a>`).join('')}</nav>
${rows}
</html>
`;
}

function parseArgs(argv) {
  const o = { out: path.join(ROOT, 'docs', 'ux-hillclimb', 'impl-shots'), voice: true, mockup: true, mockupFile: DEFAULT_MOCKUP };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--out') o.out = path.resolve(argv[++i]);
    else if (a === '--only') o.only = argv[++i].split(',').map((s) => s.trim()).filter(Boolean);
    else if (a === '--connect') o.connect = true;
    else if (a === '--no-voice') o.voice = false;
    else if (a === '--no-mockup') o.mockup = false;
    else if (a === '--mockup') o.mockupFile = path.resolve(argv[++i]);
    else if (a === '--binary') o.binary = argv[++i];
    else if (a === '--theme') o.theme = argv[++i];
    else if (a === '--list') o.list = true;
    else if (a === '--help' || a === '-h') o.help = true;
    else throw Error('Unknown argument ' + a);
  }
  return o;
}

async function main() {
  const o = parseArgs(process.argv.slice(2));
  if (o.help) {
    console.log('node scripts/ui-shots.mjs [--out dir] [--only a,b] [--list] [--connect] [--no-voice] [--no-mockup] [--mockup file.html] [--binary path] [--theme id]');
    return;
  }
  if (o.list) {
    for (const s of STATES) console.log(`${s.name.padEnd(22)} ${s.size.join('×').padEnd(9)} mockup ${(s.mockup.screen ?? '(none)').padEnd(9)} ${s.title}${s.mockup.reference ? '  [reference: ' + s.mockup.reference + ']' : ''}`);
    return;
  }
  if (o.mockup && !fs.existsSync(o.mockupFile)) throw Error('Mockup not found: ' + o.mockupFile);
  if (o.theme && !THEMES.includes(o.theme)) throw Error('Unknown theme ' + o.theme + '. Themes: ' + THEMES.join(', '));
  const unknown = (o.only || []).filter((n) => !STATES.some((s) => s.name === n));
  if (unknown.length) throw Error('Unknown state(s): ' + unknown.join(', ') + '. Use --list.');
  const states = STATES.filter((s) => !o.only || o.only.includes(s.name));
  await fsp.mkdir(o.out, { recursive: true });

  // Ctrl C during startup or capture still stops the in-process harness and browsers.
  const browsers = new Set();
  installCleanup();
  process.on('exit', () => { for (const b of browsers) try { b.proc?.kill(); } catch {} });
  const needsApp = states.some((s) => !s.mockupOnly);
  let harness, info, feed;
  if (!needsApp) {
    info = { seed: 'none', voice: false };
  } else if (o.connect) {
    if (!fs.existsSync(SESSION_FILE)) throw Error('No running dev-ui (missing ' + SESSION_FILE + '). Start: node scripts/dev-ui.mjs');
    info = JSON.parse(fs.readFileSync(SESSION_FILE, 'utf8'));
    try { process.kill(info.pid, 0); } catch { throw Error('dev-ui process ' + info.pid + ' is not running.'); }
    console.log('Using running dev-ui at ' + info.origin);
  } else {
    console.log('Starting dev-ui in-process' + (o.voice ? ' with voice members (takes a little while)…' : '…'));
    // A release feed on loopback for the "update available" state.
    if (states.some((s) => s.updateFeed)) {
      feed = http.createServer((req, res) => {
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(JSON.stringify({ tag_name: 'v99.0.0', name: 'Noise 99.0.0', draft: false, prerelease: false,
          html_url: 'https://github.com/jmpijll/noise/releases/tag/v99.0.0', published_at: '2026-12-01T12:00:00Z' }));
      });
      feed.listen(0, '127.0.0.1');
      await once(feed, 'listening');
    }
    // The threads fixture (work package 6) only when a selected state needs
    // it (one fixture per harness: voice states run without theirs then).
    const threads = states.some((s) => !s.mockupOnly && s.fixture === 'threads');
    harness = await startDevUi({ port: 0, seed: 'demo', fixture: threads ? 'threads' : states.some(s=>s.streaming) ? 'streaming' : states.some((s) => s.name === 'join' || s.name.startsWith('voice')) ? 'voice' : undefined, voice: o.voice && states.some((s) => !s.mockupOnly && (s.voice || s.inCall || s.setup === chatInCall)), inviteFixture: states.some((s) => s.invite), binary: o.binary, sessionFile: false, log: (m) => console.log('  ' + m),
      env: feed ? { NOISE_UPDATE_FEED_URL: `http://127.0.0.1:${feed.address().port}/releases/latest` } : undefined });
    info = {
      watchFixtureShare: async()=> (await import('./dev-ui.mjs')).watchFixtureShare(harness),
      stopDemoStream: () => harness.bots[0].evaluate("document.querySelector('[data-action=share-screen]').click()"),
      setScene: (scene) => { harness.voiceScene = scene; },
      origin: harness.origin, seed: 'demo', voice: !!harness.bots.length, channels: harness.channels, api: harness.api, members: harness.members,
      fixture: threads ? 'threads' : null,
      invite: harness.fixtureInvite ? harness.origin + '/client/#' + harness.pin + '.' + harness.fixtureInvite : null,
      signIn: Object.fromEntries(Object.keys(harness.members).map((k) => [k, harness.signInUrl(k)])),
    };
  }

  // Joins and leaves are real Lounge history rows (WP7): the Focus shot runs
  // before the other calls so its chat shows one join, as drawn; the ended
  // shot stops Mara's stream, so it runs last.
  const order = (s) => s.name === 'voice' ? -1 : s.name === 'voice-ended' ? 1 : 0;
  states.sort((a,b) => order(a) - order(b));
  const results = [];
  let mock;
  const track = (p) => p.then((b) => (browsers.add(b), b));
  try {
    for (const state of states) {
      const r = {
        name: state.name, title: state.title, size: state.size, mockup: state.mockup.screen,
        reference: state.mockup.reference, absent: state.mockup.absent, problems: [],
      };
      results.push(r);
      const line = [];
      // App picture: ok, failed (captured with problems or not at all), skipped, or none.
      if (state.mockupOnly) {
        r.app = 'none';
      } else if (state.fixture && info.fixture !== state.fixture) {
        r.app = 'skipped';
        r.skipReason = 'needs the dev-ui ' + state.fixture + ' fixture; ' + (o.connect ? 'start dev-ui with --fixture ' + state.fixture : 'not started');
      } else if (state.invite && !info.invite) {
        r.app = 'skipped';
        r.skipReason = 'needs the invite fixture; ' + (o.connect ? 'start dev-ui with --invite-fixture' : 'run without --connect');
        line.push('app skipped (' + r.skipReason + ')');
      } else if (state.voice && !info.voice) {
        r.app = 'skipped';
        r.skipReason = 'needs voice members; ' + (o.connect ? 'start dev-ui with --voice' : 'run without --no-voice');
        line.push('app skipped (' + r.skipReason + ')');
      } else if (state.updateFeed && o.connect) {
        r.app = 'skipped';
        r.skipReason = 'needs the local release feed; run without --connect';
        line.push('app skipped (' + r.skipReason + ')');
      } else {
        try {
          info.setScene?.(state.scene ?? null);
          const problems = await appShot(state, info, info.voice, o.out, o.theme, track);
          r.app = problems.length ? 'failed' : 'ok';
          r.problems.push(...problems.map((p) => 'App: ' + p));
          line.push(problems.length ? 'app FAILED (' + problems.join('; ') + ')' : 'app ok');
        } catch (e) {
          r.app = 'failed';
          r.problems.push('App state failed: ' + e.message);
          line.push('app FAILED (' + e.message + ')');
        }
      }
      if (state.mockup.absent) {
        await fsp.rm(path.join(o.out, state.name + '.mockup.png'), { force: true });
        r.mock = 'absent';
        line.push('no mockup');
      } else if (o.mockup) {
        try {
          mock ??= await track(launchBrowser({ label: 'ui-shots-mockup', disableGpu: true }));
          const size = await mockupShot(mock, state, o.out, o.mockupFile);
          if (state.mockupOnly) r.size = size;
          r.mock = 'ok';
          line.push('mockup ok');
        } catch (e) {
          r.mock = 'failed';
          r.problems.push('Mockup failed: ' + e.message);
          line.push('mockup FAILED (' + e.message + ')');
        }
      } else {
        r.mock = fs.existsSync(path.join(o.out, state.name + '.mockup.png')) ? 'earlier' : 'off';
      }
      r.failed = r.app === 'failed' || r.mock === 'failed';
      console.log(`- ${state.name}: ${line.join(', ')}`);
    }
  } finally {
    await mock?.close().catch(() => {});
    await harness?.close();
    feed?.close();
  }
  // Keep pairs from earlier runs in the index when --only narrows this run.
  // results.json carries each state's last outcome (including failures), so
  // a narrow re-run never hides an earlier failure or misreports why a
  // picture is missing.
  const ledgerFile = path.join(o.out, 'results.json');
  let ledger = {};
  try { ledger = JSON.parse(await fsp.readFile(ledgerFile, 'utf8')); } catch {}
  for (const r of results) ledger[r.name] = { ...r, at: new Date().toISOString() };
  await fsp.writeFile(ledgerFile, JSON.stringify(ledger, null, 2));
  const all = STATES.map((s) => results.find((r) => r.name === s.name) ?? (ledger[s.name] && { ...ledger[s.name], earlierRun: ledger[s.name].at }) ?? (fs.existsSync(path.join(o.out, (s.mockupOnly ? s.name + '.mockup' : s.name) + '.png')) && {
    name: s.name, title: s.title, size: s.size, mockup: s.mockup.screen, reference: s.mockup.reference, absent: s.mockup.absent,
    app: s.mockupOnly ? 'none' : 'earlier',
    mock: s.mockup.absent ? 'absent' : fs.existsSync(path.join(o.out, s.name + '.mockup.png')) ? 'earlier' : 'off',
  })).filter(Boolean);
  await fsp.writeFile(path.join(o.out, 'index.html'), indexHtml(all, {
    out: o.out, when: new Date().toISOString().replace('T', ' ').slice(0, 16) + ' UTC', seed: info.seed, voice: info.voice, fixture: info.fixture ?? null,
  }));
  console.log('Wrote ' + path.relative(ROOT, path.join(o.out, 'index.html')));
  const failed = results.filter((r) => r.failed);
  const skipped = results.filter((r) => r.app === 'skipped' && !r.failed);
  console.log(`${results.length - failed.length - skipped.length} ok, ${failed.length} failed, ${skipped.length} skipped.`);
  if (failed.length) {
    console.error('Failed: ' + failed.map((r) => r.name).join(', '));
    process.exitCode = 1;
  }
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
// A failed setup can leave voice members and browsers running, which would
// keep Node alive: exit, so the 'exit' handlers stop every child.
if (isMain) main().catch((e) => { console.error(e.message); process.exit(1); });
