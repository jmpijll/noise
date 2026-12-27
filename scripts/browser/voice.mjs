// WP7 end-to-end checks (join and voice). Headless Chromium only, fake media
// devices, the real host behind the dev-ui proxy with the Host contract v3
// fixture (scripts/dev-fixture-voice.mjs). Each check is independent and
// named after the review blocker (R1–R13 round 1, B1–B9 and M round 3) or
// spec row it covers. Round 3's checks hit-test and measure the path a
// person takes (elementFromPoint, real mouse and keys); a failed
// check is reported and the run goes on, so the same file can be pointed at
// an older client to show which checks it fails.
//
//   node scripts/browser/voice.mjs [--binary path] [--only id,id] [--sizes 1440,820,390] [--host real]
//
// `--host real` runs the same checks against the host's own room previews
// (NOISE_VOICE_PREVIEW=1 — on unless =0 — no fixture). Checks that need the fixture's dev-only
// harness (drawn speaking scenes, seeded history, the "Starfall" title) are
// reported as fixture-only and skipped there.
import assert from 'node:assert/strict';
import { launchBrowser } from './cdp.mjs';
import { confirmBotShare, installCleanup, startDevUi } from '../dev-ui.mjs';

const args = process.argv.slice(2);
const opt = (name) => { const i = args.indexOf(name); return i >= 0 ? args[i + 1] : null; };
const only = opt('--only')?.split(',') ?? null;
const sizeFilter = opt('--sizes')?.split(',').map(Number) ?? null;
const realHost = opt('--host') === 'real';
if (opt('--binary')) process.env.NOISE_TEST_SERVER_BINARY = opt('--binary');

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const q = (s) => 'document.querySelector(' + JSON.stringify(s) + ')';
async function until(b, expr, ms = 25000) {
  const end = Date.now() + ms;
  while (Date.now() < end) { if (await b.evaluate(expr).catch(() => false)) return; await sleep(100); }
  throw Error('Timed out: ' + expr.slice(0, 160));
}
async function click(b, sel, ms) {
  await until(b, q(sel) + ' && !' + q(sel) + '.disabled', ms);
  await b.evaluate(q(sel) + '.click()');
}
const focus = (b, sel) => b.evaluate(q(sel) + '.focus()');
const active = (b) => b.evaluate('(() => { const a = document.activeElement; return a && { tag: a.tagName, action: a.dataset.action || "", role: a.getAttribute("role") || "", option: a.dataset.option || "", text: a.textContent.trim().slice(0, 60), id: a.id }; })()');
async function key(b, k, mods = 0) {
  const named = { Enter: [13, 'Enter', '\r'], Escape: [27, 'Escape', ''], ' ': [32, 'Space', ' '], ArrowDown: [40, 'ArrowDown', ''], ArrowUp: [38, 'ArrowUp', ''], Tab: [9, 'Tab', ''], PageDown: [34, 'PageDown', ''], End: [35, 'End', ''] };
  const [vk, code, text] = named[k] ?? [k.toUpperCase().charCodeAt(0), /\d/.test(k) ? 'Digit' + k : 'Key' + k.toUpperCase(), k];
  const data = { key: k, code, windowsVirtualKeyCode: vk, modifiers: mods };
  await b.send('Input.dispatchKeyEvent', { type: 'keyDown', ...data, ...(text && !mods ? { text } : {}) });
  await b.send('Input.dispatchKeyEvent', { type: 'keyUp', ...data });
}
// A real click at the control's centre, after checking that the centre
// hit-tests to the control itself (nothing painted over it).
async function tap(b, sel) {
  const r = await rect(b, sel);
  assert.ok(r && r.w > 0 && r.h > 0, sel + ' is laid out');
  const x = r.x + r.w / 2, y = r.y + r.h / 2;
  const hit = await b.evaluate('(() => { const h = document.elementFromPoint(' + x + ',' + y + '); return { own: !!h && ' + q(sel) + '.contains(h), what: h && (h.getAttribute("aria-label") || h.className || h.tagName) }; })()');
  assert.ok(hit.own, sel + ' centre hits ' + JSON.stringify(hit.what));
  await b.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y });
  for (const type of ['mousePressed', 'mouseReleased']) await b.send('Input.dispatchMouseEvent', { type, x, y, button: 'left', clickCount: 1 });
}
// Every visible control under root: [name, w, h, centre hits itself, what it hits].
const hits = (b, root, sel = 'button, input, select') => b.evaluate(`[...document.querySelectorAll(${JSON.stringify(root)})].flatMap(r => [...r.querySelectorAll(${JSON.stringify(sel)})]).filter(e => e.checkVisibility()).map(e => { const r = e.getBoundingClientRect(); const h = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2); return [e.getAttribute('aria-label') || e.textContent.trim().slice(0, 30) || e.className, Math.round(r.width), Math.round(r.height), e.contains(h), h && (h.closest('button,input')?.getAttribute('aria-label') || String(h.className))]; })`);
// Focus is on a visible control (or region), never the page.
const focusAlive = (b) => b.evaluate('(() => { const a = document.activeElement; return { body: !a || a === document.body, visible: !!a && a !== document.body && a.isConnected && a.checkVisibility(), what: a && (a.getAttribute("aria-label") || a.dataset.action || String(a.className) || a.tagName) }; })()');
const rect = (b, sel) => b.evaluate('(() => { const e = ' + q(sel) + '; if (!e) return null; const r = e.getBoundingClientRect(); return { x: r.x, y: r.y, w: r.width, h: r.height, r: r.right, b: r.bottom }; })()');

// What only the fixture's dev harness can produce, so `--host real` skips it:
// speaking drawn per scene (bots cannot be made to speak on cue), seeded
// history (Theo's 1 h 12 min stream) and the seeded title (a WP8 stand-in;
// the browser has no title input yet).
const FIXTURE_ONLY = {
  'C1-stale-presence': 'needs the drawn speaking scenes (h.voiceScene)',
  'R12-activity': 'needs the seeded 1 h 12 min stream_end row',
  'B7-ended-row': 'needs the seeded rows and the "Starfall" title',
  'E21-who': 'needs the seeded "Starfall" title',
};
const results = [];
async function check(id, title, size, fn) {
  // Page errors are checked in every part of a split run.
  if (only && !only.includes(id) && !id.endsWith('no-page-errors')) return;
  const label = id + ' @' + size + ' ' + title;
  if (realHost && FIXTURE_ONLY[id]) {
    results.push({ id, size, ok: true, skipped: true });
    console.log('skip ' + label + ' — fixture-only: ' + FIXTURE_ONLY[id]);
    return;
  }
  try {
    await fn();
    results.push({ id, size, ok: true });
    console.log('ok ' + label);
  } catch (e) {
    results.push({ id, size, ok: false, error: e.message });
    console.log('not ok ' + label + ' — ' + String(e.message).split('\n')[0]);
  }
}

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: true, sessionFile: false, log: () => {},
  ...(realHost ? { preview: 'host' } : { fixture: 'voice' }) });
const room = h.channels.lounge, squad = h.channels.squad, general = h.channels.general;
const roomBtn = (id) => '#voice-room-' + id + ' .voice-channel';
const confirm = '.join-prompt [data-action=confirm-voice]';
const option = (n) => n === 2 ? '.join-prompt [data-action=listen-only]' : '.join-prompt [data-action=confirm-voice]';
const listening = "document.querySelector('#voice-dock')?.textContent.includes('Listening only')";
const connected = "document.querySelector('#voice-dock')?.textContent.includes('Voice connected')";
const stream = '.media-tile video';
const [maraBot, , theoBot] = h.bots;

// Page hooks: counted microphone captures, optional refusal, PiP and
// fullscreen as API dispatch (no OS window), and a switch to hold the
// stills RPC.
const HOOKS = `if (navigator.mediaDevices) {
  window.captures = 0;
  const gum = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
  navigator.mediaDevices.getUserMedia = async (...a) => {
    captures++;
    if (window.deny) throw new DOMException('Denied', 'NotAllowedError');
    return window.lastInput = await gum(...a);
  };
  HTMLVideoElement.prototype.requestPictureInPicture = async function () { window.popCalled = true; };
  Element.prototype.requestFullscreen = async function () { window.fullCalled = true; };
  window.stillCalls = 0; window.stillAborted = 0;
  const fetch0 = window.fetch;
  window.fetch = function (u, o) {
    const body = typeof o?.body === 'string' ? o.body : '';
    if (body.includes('"voice_preview"') && body.includes('"stills"')) {
      stillCalls++;
      if (window.holdStills) return new Promise((_, reject) => o?.signal?.addEventListener('abort', () => { stillAborted++; reject(o.signal.reason); }));
    }
    // Hold the next presence reply for one room until releaseHeld(): a slow
    // earlier answer that lands after a newer one.
    if (window.holdPresence != null && body.includes('"area":"presence"') && body.includes('"command":{"channel":' + window.holdPresence + '}')) {
      window.holdPresence = null;
      return fetch0.call(this, u, o).then(async (r) => {
        const text = await r.text();
        window.held = JSON.parse(text)?.result?.voice_preview?.preview_rev ?? 'none';
        await new Promise((resolve) => { window.releaseHeld = resolve; });
        return new Response(text, { status: r.status, headers: r.headers });
      });
    }
    // A host that refuses every receiver's media setup (not the publisher's).
    if (window.refuseRtc && body.includes('"area":"rtc"') && !body.includes('"direction":"publish"'))
      return Promise.resolve(new Response(JSON.stringify({ ok: false, error: 'server_busy' }), { headers: { 'content-type': 'application/json' } }));
    if (window.refuseStills && body.includes('"voice_preview"') && body.includes('"stills"'))
      return Promise.resolve(new Response(JSON.stringify({ ok: false, error: 'forbidden' }), { headers: { 'content-type': 'application/json' } }));
    if (window.sourceFps && body.includes('"area":"presence"')) return fetch0.call(this, u, o).then(async (r) => {
      const j = await r.clone().json().catch(() => null);
      // Changing publication metadata is a new presence snapshot. A reply
      // carrying the old revision is correctly discarded by newerPresence.
      const preview = j?.result?.voice_preview;
      if (Number.isSafeInteger(preview?.preview_rev)) preview.preview_rev++;
      for (const t of j?.result?.tracks ?? []) if (t.kind === 'video') {
        t.format = { ...t.format, fps: window.sourceFps };
        window.sourceFpsReceived = true;
      }
      return j ? new Response(JSON.stringify(j), { status: r.status, headers: r.headers }) : r;
    });
    return fetch0.call(this, u, o);
  };
  // Every peer connection, so a check can drop the receivers as a lost link does.
  window.pcs = [];
  window.RTCPeerConnection = new Proxy(RTCPeerConnection, { construct(t, a) { const pc = Reflect.construct(t, a); pcs.push(pc); return pc; } });
  window.dropReceivers = () => { let n = 0; for (const pc of pcs) if (pc.connectionState === 'connected' && !pc.getSenders().some(x => x.track)) { pc.close(); pc.dispatchEvent(new Event('connectionstatechange')); n++; } return n; };
  const now0 = performance.now.bind(performance);
  window.clockSkew = 0;
  performance.now = () => now0() + window.clockSkew;
}`;

async function page(width, height) {
  const b = await launchBrowser({ label: 'v' + width, disableGpu: true });
  await b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: HOOKS });
  // rc.11: go-live and was-live rows show only with Stream activity in chat on.
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: "try { localStorage.setItem('noise.chat.stream-activity.v1', 'on'); } catch {}" });
  b.size = [width, height];
  return b;
}
async function fresh(b, scene = null) {
  h.voiceScene = scene;
  await b.navigate('about:blank');
  await b.navigate(h.signInUrl());
  await until(b, q(roomBtn(room)) + ' && !' + q(roomBtn(room)) + '.disabled');
}
// The stage on screen. On a phone with the room's chat under the stage
// (WP13 merge ruling) WP7's column lays the stage out with display:
// contents (no box of its own): then its parts are what is on screen.
const stageShown = "(s => !!s && (s.checkVisibility() || [...s.querySelectorAll('*')].some(e => e.checkVisibility())))(document.querySelector('.voice-stage'))";
async function openRoom(b, id = room) {
  await b.evaluate("localStorage.removeItem('noise.voice.join.v1')");
  await click(b, roomBtn(id));
  await until(b, stageShown);
}
async function joinWith(b, n) {
  await openRoom(b);
  await until(b, q('.join-prompt'));
  await click(b, option(n));
}
async function leave(b) {
  if (await b.evaluate("!!document.querySelector('.dock-leave')")) await b.evaluate(q('.dock-leave') + '.click()');
}
// Show connection stats (Settings) is off by default; the checks of the bar
// itself switch it on, and off again for the checks after them.
const statsBar = (b, on) => b.evaluate(`(() => { const s = document.querySelector('#statusline-on'); if (s.checked !== ${on}) s.click(); })()`);
async function watchMara(b) {
  await openRoom(b);
  await click(b, '.voice-participant[data-member-id="' + h.members.mara.member_id + '"] .tile-watch');
  await until(b, q(stream) + '?.videoWidth > 0');
}
// From a call in another room: a press on Lounge would move the call there
// (W238), so show it from the room's menu without joining, then Watch.
async function watchMaraFromElsewhere(b) {
  await b.evaluate(q(roomBtn(room)) + ".dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 80, clientY: 200 }))");
  await click(b, '#notify-menu [data-key=show]');
  await click(b, '.voice-participant[data-member-id="' + h.members.mara.member_id + '"] .tile-watch');
  await until(b, q(stream) + '?.videoWidth > 0');
  await until(b, "!!document.querySelector('.call-dock.cross-call .dock-call')");
}
const theoLive = "[...document.querySelectorAll('[data-action=share-screen]')].some(c => c.getAttribute('aria-label') === 'Sharing')";
async function stopTheo() {
  if (await theoBot.evaluate(theoLive)) await theoBot.evaluate("document.querySelector('#voice-room-" + room + " [data-action=share-screen]')?.click();document.querySelector('.sharing-menu:popover-open .danger')?.click()");
}
async function startTheo() {
  if (await theoBot.evaluate(theoLive)) return;
  await theoBot.evaluate("document.querySelector('#voice-room-" + room + " [data-action=share-screen]')?.click()");
  await confirmBotShare(theoBot);
}

// Keep the original dark join prompt reference independent of the private
// design mockup so the public checkout can run the same geometry checks.
const ref = { width: 520, bg: 'rgb(18, 18, 20)', radius: '12px' };
async function desktop(b) {
  const [W] = b.size;
  // ----- Join prompt (blocker 1; E7, E9, E10, E11, B5, B7) -----
  await check('W240-settings', 'Voice & video pairs devices and volumes, with one counted Advanced row', W, async () => {
    await fresh(b);
    await click(b, '#open-settings');
    await click(b, '[data-page=media]');
    assert.ok(await b.evaluate("document.querySelector('#prefs-more').hidden && !document.querySelector('#prefs-meter').checkVisibility() && !document.querySelector('#join-mode')"));
    await click(b, '#more-voice');
    await until(b, q('#prefs-meter') + '?.checkVisibility()');
    await b.evaluate("Promise.all(document.querySelector('#settings-editor').getAnimations({subtree:true}).filter(a=>a.effect.getTiming().iterations !== Infinity).map(a=>a.finished.catch(()=>{}))).then(()=>true)");
    const state = await b.evaluate(`(() => {
      const $ = sel => document.querySelector(sel);
      const rect = sel => $(sel).getBoundingClientRect();
      const center = sel => rect(sel).left + rect(sel).width/2;
      return {
        cards: [...document.querySelectorAll('[data-settings=media] .card:not([hidden])')].map(e=>e.id),
        playback: [...document.querySelectorAll('#prefs-playback .row')].map(e=>e.dataset.row),
        collapsed: $('#prefs-more').hidden, count: $('#advanced-count').textContent,
        advanced: document.querySelectorAll('#prefs-more [data-row]:not([hidden]), #prefs-more [data-setting]:not([hidden])').length,
        target: rect('#more-voice').height,
        mic: rect('#prefs-microphone .sel').width, out:rect('#output-field .sel').width,
        tests: [rect('#settings-mic-test-btn button').width,rect('#play-test-sound').width],
        threshold: center('.ml-thr') - center('#prefs-meter .gate'), level: center('.ml-you') - center('#prefs-meter')
      };
    })()`);
    assert.deepEqual(state.cards,['prefs-microphone','prefs-playback','prefs-advanced']);
    assert.deepEqual(state.playback,['voicevol','gamevol']);
    assert.deepEqual(await b.evaluate("[...document.querySelectorAll('#prefs-microphone [data-row]')].map(e=>e.dataset.row)"), ['mic','out','mode','ns']);
    assert.ok(!state.collapsed && state.target >= 44 && state.count === state.advanced + ' settings', JSON.stringify(state));
    assert.ok(Math.abs(state.mic - state.out) <= .5 && Math.abs(state.tests[0]-state.tests[1]) <= .5, JSON.stringify(state));
    assert.ok(Math.abs(state.threshold) <= .5 && Math.abs(state.level) <= .5, JSON.stringify(state));
    assert.ok(await b.evaluate(q('#prefs-gain') + '.checkVisibility()'));
    await b.send('Emulation.setTouchEmulationEnabled', {enabled:true, maxTouchPoints:5});
    try {
      await until(b, "matchMedia('(pointer:coarse)').matches");
      const tracks = await b.evaluate(`[...document.querySelectorAll('[data-settings=media] .range-field')].map(e=>{
        const label=e.closest('.row').querySelector('b').getBoundingClientRect();
        const field=e.getBoundingClientRect(), track=e.querySelector('input').getBoundingClientRect();
        const mic=document.querySelector('[data-row=mic] .ctl').getBoundingClientRect();
        const aligned = field.left > label.right || (field.top >= label.bottom && Math.abs(field.left-label.left) <= .5);
        const expected = e.closest('#prefs-playback') ? mic.width : 240;
        return [field.width,track.height,aligned,field.right,e.querySelector('output').getBoundingClientRect().right,expected];
      })`);
      assert.equal(tracks.length,4);
      assert.ok(tracks.every(([width,height,aligned,right,output,expected])=>
        Math.abs(width-expected)<=.5 && width>=240 && height>=44 && aligned && Math.abs(right-output)<=.5),JSON.stringify(tracks));
    } finally { await b.send('Emulation.setTouchEmulationEnabled', {enabled:false}); }
    await key(b, 'Escape');
  });
  await check('V25-mic-block', 'denial, deafen and a moderator mute leave the mic off without a success sound', W, async () => {
    await fresh(b);
    const state = await b.evaluate(`import('/client/room-media.mjs').then(async ({RoomMedia}) => {
      const rm = Object.create(RoomMedia.prototype);
      const call = rm.call = {connected:true, listening:true, muted:true, mic:{value:''}};
      const calls = [];
      rm.notice = document.createElement('span');
      rm.announce = message => calls.push(message);
      rm.cue = cue => calls.push(cue);
      rm.stateBar = document.createElement('div');
      rm.stopPreview = () => {};
      rm.requestMic = async () => {
        calls.push('capture');
        rm.serverMuted = () => true;
        return {getTracks:() => [{stop:() => calls.push('stop')}]};
      };
      rm.deafened = true;
      await rm.activateMic(call);
      rm.deafened = false;
      await rm.activateMic(call);
      await rm.activateMic(call);
      return {calls, listening:call.listening, muted:call.muted};
    })`);
    assert.deepEqual(state, {calls:['Undeafen first to turn on your mic.', 'capture', 'stop', 'Muted by a moderator. Mic stays off.', 'Muted by a moderator. Mic stays off.'], listening:true, muted:true});
  });
  await check('W238-first-time-and-saved', 'first join per device asks once; later joins use the saved choice and legacy saved choices skip the card', W, async () => {
    await fresh(b);
    const result = await b.evaluate(`import('/client/room-media.mjs').then(({RoomMedia}) => {
      const rm = Object.create(RoomMedia.prototype);
      const roomKey = 'noise.test.voice.preference';
      const calls = [];
      rm.choiceKey = () => roomKey;
      rm.rooms = new Map([[1, {name:'Lounge'}]]);
      rm.stage = rm.joinArea = document.createElement('div');
      rm.viewerBar = { hidden: true };
      rm.beginCall = (_, mode) => { calls.push(mode); return Promise.resolve(true); };
      rm.showJoin = (ch) => { calls.push('card:' + ch); return { promise: Promise.resolve(false) }; };
      const reset = () => {
        rm.sessionJoinChoice = null;
        localStorage.removeItem('noise.voice.join.v1');
        localStorage.removeItem('noise.web.media.v1');
        localStorage.removeItem(roomKey);
      };
      try {
        reset();
        rm.joinExplicit(1); // fresh device -> card
        localStorage.setItem(roomKey, 'listen');
        rm.joinExplicit(1); // legacy per-room choice -> listen, no card
        reset();
        localStorage.setItem('noise.web.media.v1', JSON.stringify({ joinMode: 'mic' }));
        rm.joinExplicit(1); // stored default mic is not a choice -> card
        reset();
        rm.rememberJoinChoice('listen');
        rm.joinExplicit(1); // saved device choice -> listen
        rm.joinExplicit(1, 'mic'); // right-click Join with mic updates last choice
        rm.joinExplicit(1); // later join uses last choice (mic)
        return { calls, saved: localStorage.getItem('noise.voice.join.v1') };
      } finally { reset(); }
    })`);
    assert.deepEqual(result, { calls: ['card:1', 'listen', 'card:1', 'listen', 'mic', 'mic'], saved: 'mic' });
  });
  await check('V21-listener', 'the listener action waits for the mic, rejects repeats and respects a prior self-mute until success', W, async () => {
    await fresh(b);
    await b.evaluate("document.querySelector('#me-mute').click()");
    await joinWith(b, 2);
    await until(b, listening);
    assert.equal(await b.evaluate("document.querySelector('#me-mute').getAttribute('aria-label')"), 'Turn on microphone');
    assert.equal(await b.evaluate("document.querySelector('#me-mute').hasAttribute('aria-pressed')"), false);
    await b.evaluate("document.querySelector('#me-mute').click();document.querySelector('#me-mute').click()");
    await until(b, connected);
    assert.equal(await b.evaluate('captures'), 1);
    assert.equal(await b.evaluate("document.querySelector('#me-mute').getAttribute('aria-pressed')"), 'false');
    await leave(b);
  });
  await check('V28-system-mic', 'a hidden system press is discarded, a denied /mute stays in the draft and a new visible press works', W, async () => {
    await fresh(b);
    await b.evaluate(`navigator.mediaSession.setActionHandler = (name, fn) => {
      if (name === 'togglemicrophone') window.systemMic = fn;
    }; void 0`);
    await joinWith(b, 2);
    await until(b, listening + " && !!window.systemMic");
    await b.evaluate(`Object.defineProperty(document, 'hidden', {configurable:true, value:true});
      systemMic();
      delete document.hidden;
      document.dispatchEvent(new Event('visibilitychange')); void 0`);
    assert.equal(await b.evaluate('captures'), 0);
    await click(b, '#channels button[data-id="' + general + '"]');
    await until(b, q('#channel-name') + '.textContent === "general"');
    await b.evaluate(`window.deny = true;
      const field = document.getElementById('message');
      field.value = '/mute';
      field.dispatchEvent(new Event('input',{bubbles:true}));
      field.form.requestSubmit(); void 0`);
    await until(b, "captures === 1 && !document.getElementById('send').disabled");
    assert.equal(await b.evaluate("document.getElementById('message').value"), '/mute');
    assert.ok(await b.evaluate(listening));
    await b.evaluate("window.deny = false; systemMic(); void 0");
    await until(b, connected);
    assert.equal(await b.evaluate('captures'), 2);
    await leave(b);
  });
  await check('R1-enter-option', 'Enter on focused Listen only joins listen-only with no capture', W, async () => {
    await fresh(b);
    await openRoom(b);
    await until(b, q('.join-prompt.join-first'));
    await focus(b, option(2));
    await key(b, 'Enter');
    await until(b, listening);
    assert.equal(await b.evaluate('captures'), 0, 'listen only never opens the mic');
    await leave(b);
  });
  await check('R1-enter-test', 'Check devices opens the tester directly without joining or starting capture', W, async () => {
    await fresh(b);
    await openRoom(b);
    await until(b, q('.join-prompt.join-first'));
    await focus(b, '[data-action=check-devices]');
    await key(b, 'Enter');
    await sleep(300);
    assert.equal(await b.evaluate('captures'), 0);
    assert.ok(!(await b.evaluate(listening + ' || ' + connected)), 'no call');
    await until(b, q('.join-prompt [data-action=test-mic]') + '?.checkVisibility()');
    await key(b, 'Escape');
    const back = await active(b);
    assert.ok(back.action && back.action === await b.evaluate(q(confirm) + '.dataset.action'), 'focus back on the join button: ' + JSON.stringify(back));
  });
  // ----- Preview (blocker 2, 12; E4, E5, E13, B2, B3) -----
  await check('E4-preview-geometry', 'preview tiles and first-time card match the design (236 × 133, 320 px, colours)', W, async () => {
    await fresh(b, 'join');
    await openRoom(b);
    await until(b, q('.join-prompt.join-first'));
    const shape = await b.evaluate(`(() => {
      const p = document.querySelector('.join-prompt'), t = document.querySelector('.voice-participant'), s = getComputedStyle(p);
      return { width: p.getBoundingClientRect().width, tw: t.getBoundingClientRect().width, th: t.getBoundingClientRect().height, bg: s.backgroundColor, radius: s.borderRadius };
    })()`);
    assert.equal(shape.bg, ref.bg); assert.equal(shape.radius, ref.radius);
    if (W === 1440) { assert.equal(Math.round(shape.width), 320); assert.equal(Math.round(shape.tw), 236); assert.equal(Math.round(shape.th), 133); }
  });
  await check('B1-entry-in-view', 'entering Lounge from the sidebar on a fresh device: heading, every tile, Watch and the first-time card are in view at once; focus on Join with mic without scrolling', W, async () => {
    await fresh(b);
    await b.evaluate("localStorage.removeItem('noise.voice.join.v1')");
    await tap(b, roomBtn(room));
    await until(b, q('.join-prompt.join-first'));
    await until(b, "document.querySelectorAll('.voice-stage .voice-participant').length === 3 && !!document.querySelector('.voice-stage .tile-watch')", 15000);
    await sleep(400);
    const g = await b.evaluate(`(() => {
      const st = document.querySelector('.voice-stage'), box = st.getBoundingClientRect();
      const inside = e => { const r = e.getBoundingClientRect(); return r.width > 0 && r.top >= box.top - 1 && r.bottom <= box.bottom + 1 && r.left >= box.left - 1 && r.right <= box.right + 1; };
      return { scroll: st.scrollTop, heading: inside(document.querySelector('.preview-heading')), tiles: [...st.querySelectorAll('.voice-participant')].map(inside),
        watch: inside(st.querySelector('.tile-watch')), confirm: inside(document.querySelector('.join-prompt [data-action=confirm-voice]')), focus: document.activeElement === document.querySelector('.join-prompt [data-action=confirm-voice]') };
    })()`);
    assert.deepEqual(g, { scroll: 0, heading: true, tiles: [true, true, true], watch: true, confirm: true, focus: true }, JSON.stringify(g));
    // The live card's Watch is usable where it is drawn.
    const watch = await hits(b, '.voice-stage .share-offer', '.tile-watch');
    assert.ok(watch.length === 1 && watch[0][3], JSON.stringify(watch));
  });
  await check('R12-accessible-state', 'speaking and mute are text too: tiles and sidebar say ", speaking" and ", muted" (Join scene: Mara speaks, Jules muted)', W, async () => {
    await fresh(b, 'join');
    await openRoom(b);
    await until(b, `[...document.querySelectorAll('.voice-participant')].some(t => t.textContent.includes('Mara') && t.classList.contains('is-speaking'))`);
    const tiles = await b.evaluate(`[...document.querySelectorAll('.voice-stage .voice-participant')].map(t => t.querySelector('.nm, strong')?.textContent.trim())`);
    assert.ok(tiles.some((t) => /^Mara.*, speaking$/.test(t)), JSON.stringify(tiles));
    assert.ok(tiles.some((t) => /^Jules.*, muted$/.test(t)), JSON.stringify(tiles));
    const side = await b.evaluate(`[...document.querySelectorAll('#voice-room-${room} .occupant-open')].map(o => o.getAttribute('aria-label') || '')`);
    assert.ok(side.some((s) => /^Mara, speaking/.test(s)) && side.some((s) => /^Jules, muted/.test(s)), JSON.stringify(side));
  });
  await check('C1-stale-presence', 'a slow earlier presence reply that lands after a newer one is dropped (preview_rev): the newer speaking state stays', W, async () => {
    const tile = (m) => `document.querySelector('.voice-stage .voice-participant[data-member-id="${h.members[m].member_id}"]')`;
    try {
      await fresh(b, 'join');
      await openRoom(b);
      await until(b, tile('mara') + '?.classList.contains("is-speaking")');
      // R1: Mara speaking, held in the page.
      await b.evaluate('window.held = null; window.holdPresence = ' + room);
      h.fixture?.invalidate?.(room);
      await until(b, 'window.held != null', 8000);
      // R2: Theo speaking, applied.
      h.voiceScene = 'grid';
      h.fixture?.invalidate?.(room);
      await until(b, tile('theo') + '?.classList.contains("is-speaking") && !' + tile('mara') + '.classList.contains("is-speaking")', 8000);
      await b.evaluate(`window.flipped = false; new MutationObserver(() => { if (${tile('mara')}?.classList.contains('is-speaking')) window.flipped = true; }).observe(document.body, { attributes: true, subtree: true, childList: true })`);
      // R1 lands now.
      await b.evaluate('window.releaseHeld()');
      await sleep(1500);
      assert.equal(await b.evaluate('window.flipped'), false, 'the earlier reply (rev ' + (await b.evaluate('window.held')) + ') was applied over the newer one');
      assert.ok(await b.evaluate(tile('theo') + '.classList.contains("is-speaking")'));
    } finally {
      await b.evaluate('window.releaseHeld?.()').catch(() => {});
      h.voiceScene = null;
      h.fixture?.invalidate?.(room);
    }
  });
  await check('R2-still-expiry', 'a shown still retires at its 40 s expiry while the next request hangs, and its age ticks', W, async () => {
    await fresh(b);
    await openRoom(b);
    await until(b, q('.preview-still') + '?.naturalWidth > 0', 30000);
    const a = await b.evaluate(q('.still-age') + '?.textContent');
    await sleep(2100);
    const c = await b.evaluate(q('.still-age') + '?.textContent');
    assert.notEqual(a, c, 'the age label ticks: ' + a + ' / ' + c);
    await b.evaluate('window.holdStills = true; window.clockSkew = 45000; Date.now = ((n) => () => n() + 45000)(Date.now)');
    await until(b, '!' + q('.preview-still'), 3000);
  });
  await check('R2-still-abort', 'leaving the room aborts the hanging stills request at the transport', W, async () => {
    await fresh(b);
    await b.evaluate('window.holdStills = true');
    await openRoom(b);
    await until(b, 'window.stillCalls > 0', 30000);
    await click(b, '#channels button[data-id="' + general + '"]');
    await until(b, 'window.stillAborted > 0', 3000);
  });
  await check('R2-still-refused', 'a refused stills read (access withdrawn) removes the pictures at once', W, async () => {
    await fresh(b);
    await openRoom(b);
    await until(b, q('.preview-still') + '?.naturalWidth > 0', 30000);
    await b.evaluate('window.refuseStills = true; window.clockSkew = 0');
    // The next read is due within 20 s.
    await until(b, '!' + q('.preview-still'), 22000);
  });
  // ----- Watch, keys and layout (blocker 7; E18, E19, E24, B10, B15, B19, B36) -----
  await check('R7-w-grid', 'in Grid during a call, W on a person’s visible Watch watches that stream', W, async () => {
    await fresh(b);
    await joinWith(b, 2);
    await until(b, listening);
    await until(b, q('.voice-stage.is-grid-mode .tile-watch'));
    // Grid: 16:9 tiles that use the stage's width and never overlap.
    const grid = await b.evaluate(`(() => { const g = document.querySelector('.voice-stage .voice-stage-grid').getBoundingClientRect(); const t = [...document.querySelectorAll('.voice-stage .voice-participants > .voice-participant')].map(e => e.getBoundingClientRect()); return { g: g.width, t: t.map(r => [Math.round(r.left), Math.round(r.right), Math.round(r.top), Math.round(r.bottom)]) }; })()`);
    const overlap = grid.t.some((a, i) => grid.t.some((c, j) => i !== j && a[0] < c[1] - 1 && c[0] < a[1] - 1 && a[2] < c[3] - 1 && c[2] < a[3] - 1));
    assert.ok(!overlap && grid.t.every(([l, r, t, bt]) => Math.abs((r - l) / (bt - t) - 16 / 9) < 0.05), 'grid tiles ' + JSON.stringify(grid));
    // Owner feedback round 1: the Grid fills the stage one way (FB2 has the rest).
    if (W === 1440) {
      const gh = await b.evaluate("document.querySelector('.voice-stage .voice-stage-grid').clientHeight");
      const across = Math.max(...grid.t.map((x) => x[1])) - Math.min(...grid.t.map((x) => x[0])), down = Math.max(...grid.t.map((x) => x[3])) - Math.min(...grid.t.map((x) => x[2]));
      assert.ok(across > grid.g * 0.9 || down > gh * 0.9, 'tiles fill the stage ' + JSON.stringify({ ...grid, gh }));
    }
    await focus(b, '.voice-stage .tile-watch');
    await key(b, 'w');
    await until(b, q(stream) + '?.videoWidth > 0');
    await leave(b);
  });
  await check('R7-rebind-labels', 'after rebinding Stats, the open stream’s control names the new key', W, async () => {
    await fresh(b);
    await watchMara(b);
    const shortcuts = "import(new URL('shortcuts.mjs', document.querySelector('script[src*=app]').src).href)";
    const hints = await b.evaluate(q('#shortcut-hints') + '.checked');
    try {
      if (!hints) await click(b, '#shortcut-hints');
      await b.evaluate(shortcuts + ".then(m => m.setBinding('stream-stats', 'X'))");
      const stats = q('[data-stream-action=stats]');
      await until(b, stats + ".title.endsWith('(X)')", 2000);
      assert.equal(await b.evaluate(stats + ".getAttribute('aria-keyshortcuts')?.toLowerCase()"), 'x');
      assert.match(await b.evaluate(q('.spec-pill') + '.title'), /\(X\)$/);
    } finally {
      await b.evaluate(shortcuts + ".then(m => m.resetBinding('stream-stats'))");
      if (!hints) await click(b, '#shortcut-hints');
    }
  });
  await check('R7-sheet-ptf', 'the shortcut sheet lists Pop out, Theater and Fullscreen', W, async () => {
    await fresh(b);
    await click(b, '#sl-shortcuts');
    await until(b, "document.querySelector('#shortcut-sheet dl, dialog[open] dl')");
    const text = await b.evaluate("document.querySelector('dialog[open]').textContent");
    assert.match(text, /Pop out \/ Theater \/ Fullscreen/);
    await key(b, 'Escape');
  });
  await check('R7-layout-controls', 'Layout is absent without a watch; one watch offers Grid and Focus', W, async () => {
    await fresh(b);
    await joinWith(b, 2);
    await until(b, listening);
    assert.ok(await b.evaluate("document.querySelector('#stage-view-switcher').hidden && document.querySelector('#voice-layout').hidden"));
    await watchMara(b);
    if (W === 1440) {
      const grid = await b.evaluate(`(() => { const g = document.querySelector('#stage-view-switcher'); return { role: g.getAttribute('role'), tabs: g.querySelectorAll('[role=tab]').length, pressed: [...g.querySelectorAll('button')].map(x => x.getAttribute('aria-pressed')) }; })()`);
      assert.equal(grid.tabs, 0); assert.deepEqual(grid.pressed.filter(Boolean).length, 2);
      assert.equal(await b.evaluate(q('#stage-view-grid') + '.ariaLabel'), 'Participant grid');
    } else {
      await click(b, '#voice-layout');
      await until(b, "document.querySelectorAll('#head-menu:popover-open [role=menuitemradio]').length === 2");
      const checked = await b.evaluate("[...document.querySelectorAll('#head-menu [role=menuitemradio]')].map(i => i.getAttribute('aria-checked'))");
      assert.deepEqual(checked.sort(), ['false', 'true']);
      assert.equal(await b.evaluate(q('#voice-layout') + ".getAttribute('aria-expanded')"), 'true');
      await key(b, 'Escape');
    }
    await leave(b);
  });
  // ----- Controls (blocker 6; E31, E32, E36, B23, B25) -----
  await check('R6-deafen-mirrors', 'deafen from the dock: every mute control says so and is pressed; one press on any clears both (O4)', W, async () => {
    await fresh(b);
    await joinWith(b, 1);
    await until(b, connected);
    await click(b, '.dockbar .split:nth-child(2) > button:first-child, .dockbar .device-split:nth-of-type(2) > button:first-child');
    await sleep(200);
    const mutes = `[...document.querySelectorAll('[data-action=mute-mic], .dockbar .split:first-child > button:first-child, .dockbar .device-split:first-of-type > button:first-child')].map(m => [m.getAttribute('aria-pressed'), m.disabled, m.getAttribute('aria-label')])`;
    const s = await b.evaluate(mutes);
    assert.ok(s.length >= 2 && s.every(([p, d, name]) => p === 'true' && !d && name === 'Undeafen and unmute'), JSON.stringify(s));
    assert.equal(await b.evaluate('lastInput.getAudioTracks()[0].enabled'), false);
    // The press its name promises: the microphone is live again, and
    // neither mute nor deafen stays pressed.
    await click(b, '[data-action=mute-mic]');
    await until(b, 'lastInput.getAudioTracks()[0].enabled');
    const cleared = await b.evaluate(mutes);
    assert.ok(cleared.every(([p, d]) => p === 'false' && !d), JSON.stringify(cleared));
    assert.equal(await b.evaluate(q('.dockbar .split:nth-child(2) > button:first-child, .dockbar .device-split:nth-of-type(2) > button:first-child') + ".getAttribute('aria-pressed')"), 'false');
    // And deafen from the dock again, then off from the dock.
    await click(b, '.dockbar .split:nth-child(2) > button:first-child, .dockbar .device-split:nth-of-type(2) > button:first-child');
    await until(b, '!lastInput.getAudioTracks()[0].enabled');
    await click(b, '.dockbar .split:nth-child(2) > button:first-child, .dockbar .device-split:nth-of-type(2) > button:first-child');
    await sleep(200);
    assert.equal(await b.evaluate(q('[data-action=mute-mic]') + '.disabled'), false);
    await leave(b);
  });
  // ----- rc.4 owner feedback (package A1) -----
  // What the open voice popover shows: its view, its fields, and whether it
  // and every select in it stay inside the window.
  const popState = `(() => { const p = document.querySelector('.voice-popover:popover-open'); if (!p) return null; const r = p.getBoundingClientRect();
    return { view: p.dataset.view, heading: p.querySelector('h3').textContent,
      fields: [...p.querySelectorAll('label')].filter((l) => l.checkVisibility()).map((l) => ([...l.childNodes].find((n) => n.nodeType === 3 || n.tagName === 'SPAN')?.textContent || '').trim().replace(/ ·.*$/, '')),
      settings: [...p.querySelectorAll(':scope > button')].some((x) => x.textContent === 'Voice & video settings' && x.checkVisibility()),
      inside: r.left >= -0.5 && r.top >= -0.5 && r.right <= innerWidth + 0.5 && r.bottom <= innerHeight + 0.5,
      fits: [...p.querySelectorAll('select')].filter((s) => s.checkVisibility()).every((s) => s.getBoundingClientRect().right <= r.right - 1) }; })()`;
  await check('A1-device-menus', 'the microphone caret shows input only and the speaker caret output and the volumes; each inside the window, selects inside it, a second click closes it', W, async () => {
    await fresh(b);
    // A device name longer than the popover is wide.
    await b.evaluate(`(() => { const list = [{ kind: 'audioinput', label: 'Microfoon (USB MICROPHONE) with a very long vendor name attached to it', deviceId: 'usb-mic', groupId: 'u' }, { kind: 'audiooutput', label: 'Communications - Headset Earphone (Realtek High Definition Audio(SST)) and more', deviceId: 'out-1', groupId: 'o' }]; const real = navigator.mediaDevices.enumerateDevices.bind(navigator.mediaDevices); navigator.mediaDevices.enumerateDevices = async () => [...await real(), ...list]; })()`);
    await joinWith(b, 1);
    await until(b, connected);
    await click(b, '.dockbar [data-action=input-device]');
    await until(b, popState + "?.view === 'input'");
    await sleep(300);
    const input = await b.evaluate(popState);
    assert.deepEqual(input.fields, ['Microphone', 'Input mode', 'Microphone volume'], JSON.stringify(input));
    await click(b, '.voice-popover .vp-input summary');
    assert.deepEqual((await b.evaluate(popState)).fields, [...input.fields, 'Sensitivity', 'Echo cancellation']);
    assert.ok(input.heading === 'Input' && input.settings && input.inside && input.fits, JSON.stringify(input));
    // Clicked again (a real click: the pointer's light dismiss, then the click), it stays closed.
    await tap(b, '.dockbar [data-action=input-device]');
    await sleep(300);
    assert.equal(await b.evaluate(popState), null, 'a second click on the caret closes it');
    await click(b, '.dockbar [data-action=output-device]');
    await until(b, popState + "?.view === 'output'");
    await sleep(300);
    const output = await b.evaluate(popState);
    assert.deepEqual(output.fields, ['Speaker', 'Voice volume', 'Notifications', 'Soundboard volume'], JSON.stringify(output));
    assert.equal(await b.evaluate("document.querySelector('.mix-stream').innerText.includes('No stream audio')"), false);
    assert.ok(output.heading === 'Speaker' && output.settings && output.inside && output.fits, JSON.stringify(output));
    // A volume here is the Settings preference: it moves Settings' slider and is stored.
    await b.evaluate(`(() => { const r = document.querySelector('.voice-popover [data-mirrors=voice-volume]'); r.value = '60'; r.dispatchEvent(new Event('input', { bubbles: true })); })()`);
    assert.equal(await b.evaluate(`document.querySelector('#voice-volume').value + '/' + JSON.parse(localStorage.getItem('noise.web.media.v1')).voiceVolume`), '60/60');
    await b.evaluate(`(() => { const r = document.querySelector('.voice-popover [data-mirrors=voice-volume]'); r.value = '100'; r.dispatchEvent(new Event('input', { bubbles: true })); })()`);
    // W161. A saved zero is deliberate. Turning sounds on must not make
    // them louder, and switching the master must not reset individual cues.
    const restored = await b.evaluate(`(() => {
      const source = document.querySelector('#prefs-sounds'), cue = document.querySelector('#cue-volume');
      const prior = cue.value;
      cue.value = '0'; cue.dispatchEvent(new Event('input', { bubbles:true }));
      source.checked = false; source.dispatchEvent(new Event('input', { bubbles:true }));
      const enable = document.querySelector('.personal-mixer > .mix-header button');
      const hidden = document.querySelector('.personal-mixer [data-mirrors=cue-volume]');
      const off = enable.checkVisibility() && !hidden.checkVisibility() && enable.parentNode.innerText.includes('Off');
      enable.click();
      const prefs = JSON.parse(localStorage.getItem('noise.web.media.v1'));
      const result = [off, prefs.sounds, prefs.cueVolume, hidden.value, document.activeElement === hidden];
      cue.value = prior; cue.dispatchEvent(new Event('input', { bubbles:true }));
      return result;
    })()`);
    assert.deepEqual(restored, [true, true, 0, '0', true]);
    // A smaller window while open: placed again, still inside.
    await b.send('Emulation.setDeviceMetricsOverride', { width: Math.round(W * 0.85), height: 560, deviceScaleFactor: 1, mobile: false });
    await sleep(500);
    const after = await b.evaluate(popState);
    assert.ok(after === null || (after.inside && after.fits), 'after a resize: ' + JSON.stringify(after));
    await b.send('Emulation.setDeviceMetricsOverride', { width: W, height: b.size[1], deviceScaleFactor: 1, mobile: false });
    await key(b, 'Escape');
    await leave(b);
  });
  await check('A1-deafen-mutes', 'deafen mutes: the microphone goes off and every mic control shows muted at full strength; undeafen gives back the mute from before', W, async () => {
    await fresh(b);
    await joinWith(b, 1);
    await until(b, connected);
    const deafen = '.dockbar [data-action=dock-deafen]', mute = '.dockbar [data-action=dock-mute]';
    const mics = `[...document.querySelectorAll('[data-action=mute-mic], [data-action=dock-mute], #me-mute')].map((m) => [m.getAttribute('aria-pressed'), m.getAttribute('aria-label'), getComputedStyle(m).opacity])`;
    await click(b, deafen);
    await sleep(200);
    const s = await b.evaluate(mics);
    assert.ok(s.length === 3 && s.every(([p, l, o]) => p === 'true' && l === 'Undeafen and unmute' && o === '1'), JSON.stringify(s));
    assert.equal(await b.evaluate('lastInput.getAudioTracks()[0].enabled'), false);
    await click(b, deafen);
    await sleep(200);
    assert.equal(await b.evaluate('lastInput.getAudioTracks()[0].enabled'), true, 'unmuted before: on again');
    await click(b, mute);
    await click(b, deafen);
    await sleep(200);
    await click(b, deafen);
    await sleep(200);
    assert.equal(await b.evaluate(q(mute) + ".getAttribute('aria-pressed') + '/' + lastInput.getAudioTracks()[0].enabled"), 'true/false', 'muted before: still muted');
    await click(b, deafen);
    await click(b, mute);
    assert.deepEqual(await b.evaluate(`[document.querySelector('#me-deafen').getAttribute('aria-pressed'),lastInput.getAudioTracks()[0].enabled]`), ['false', true]);
    await leave(b);
  });
  await check('A1-fix-deafen-and-popover', 'review fixes: mute does nothing while deafened outside a call, and the voice popover is placed inside the window from its first frame', W, async () => {
    await fresh(b);
    // Out of a call: deafen, then a mute shortcut changes nothing.
    await click(b, '#me-deafen');
    await sleep(150);
    assert.equal(await b.evaluate(q('#me-mute') + '.getAttribute("aria-label")'), 'Muted while deafened');
    await b.evaluate(`window.dispatchEvent(new CustomEvent('noise-desktop-action', { detail: 'toggle-mute' }))`);
    await click(b, '#me-deafen');
    await sleep(150);
    assert.equal(await b.evaluate(q('#me-mute') + '.getAttribute("aria-pressed")'), 'false', 'unmuted before: still unmuted after undeafen');
    await joinWith(b, 1);
    await until(b, connected);
    // The popover measured in the same task that opens it.
    const frame = await b.evaluate(`(() => { document.querySelector('.dockbar [data-action=input-device]').click(); const p = document.querySelector('.voice-popover:popover-open'); if (!p) return null; const r = p.getBoundingClientRect(); return { top: r.top, bottom: r.bottom, h: innerHeight }; })()`);
    assert.ok(frame && frame.top >= 0 && frame.bottom <= frame.h + 0.5, 'first frame inside the window: ' + JSON.stringify(frame));
    await key(b, 'Escape');
    // The folded rail keeps the profile and a usable mic on separate targets.
    await click(b, '.dockbar [data-action=dock-deafen]');
    await sleep(200);
    const rail = await b.evaluate(`(() => { const m = document.getElementById('rail-mic'); return m.closest('[hidden]') ? null : [m.disabled, m.getAttribute('aria-label'), document.getElementById('rail-me-avatar').getAttribute('aria-label')]; })()`);
    if (rail) assert.deepEqual(rail, [false, 'Undeafen and unmute', 'Profile settings']);
    await click(b, '.dockbar [data-action=dock-deafen]');
    await leave(b);
  });
  if (W !== 390) await check('A1-panel-and-header', 'the voice panel’s Go live and Leave are icons with a name and a tooltip; the room header has no “in voice” count', W, async () => {
    await fresh(b);
    await joinWith(b, 1);
    await until(b, connected);
    assert.ok(!/in voice|\blive\b/.test(await b.evaluate(q('#channel-topic') + '.textContent')), 'no count in the header');
    await click(b, '#channels button[data-id="' + general + '"]');
    await until(b, q('#voice-dock .vc-btns [data-action=leave-voice]') + '?.checkVisibility()');
    const btns = await b.evaluate(`[...document.querySelectorAll('#voice-dock .vc-btns button')].map((x) => ({ action: x.dataset.action, name: x.getAttribute('aria-label'), title: x.title, word: Math.round(x.querySelector('.vc-label')?.getBoundingClientRect().width ?? 0), icon: !!x.querySelector('svg')?.checkVisibility(), clipped: x.scrollWidth > x.clientWidth + 1 }))`);
    assert.ok(await b.evaluate(q('#voice-dock .vc-status') + '?.checkVisibility()'), 'status returns to the call');
    assert.deepEqual(btns.map((x) => x.action), ['share-voice-screen', 'leave-voice']);
    assert.ok(btns.every((x) => x.name && x.title && x.word <= 1 && x.icon && !x.clipped), JSON.stringify(btns));
    await leave(b);
  });
  if (W === 1440) await check('A1-room-rings', 'two speaking rows of a voice room never touch, and the ring is whole pixels on a 4 px-multiple avatar', W, async () => {
    await fresh(b);
    await b.evaluate(FB);
    const rows = `[...document.querySelectorAll('#voice-room-${room} .room-member .avatar')].slice(0, 2)`;
    await until(b, rows + '.length === 2');
    await b.evaluate(`for (const r of document.querySelectorAll('#voice-room-${room} .room-member')) r.classList.add('is-speaking')`);
    const g = await b.evaluate(`(() => { const [a, c] = ${rows}; const ra = __fb.ring(a), rc = __fb.ring(c); const A = a.getBoundingClientRect(), C = c.getBoundingClientRect(); return { size: A.width, ring: ra?.[0], gap: (C.top - rc[0]) - (A.bottom + ra[0]) }; })()`);
    assert.ok(g.ring && g.gap >= 1 && g.size % 4 === 0 && Number.isInteger(g.ring), JSON.stringify(g));
  });
  if (W === 1440) await check('W151-personal-mixer', 'People search starts at eight other people and a stream audio restart keeps the level control', W, async () => {
    await fresh(b);
    const mixer = await b.evaluate(`(async () => {
      const { RoomMedia, syncRangeFill } = await import('/client/room-media.mjs');
      const { createPersonalMixer } = await import('/client/personal-mixer.mjs');
      const media = Object.create(RoomMedia.prototype);
      const call = media.call = { channel:1 };
      const room = { occupants:[0,1,2,3,4,5,6,7], members:new Map(
        ['You','Zoe','Tala','Sasha','Noor','Ari','Mara','Kim','Chen'].map((name,i) => [i,name])) };
      media.rooms = new Map([[1,room]]);
      media.memberId = 0;
      media.voiceVolume = .6;
      media.speakingMembers = new Set([1]);
      media.userVolumes = new Map();
      media.userVolumesKey = 'mixer-test';
      media.applyMemberAudioVolumes = media.drawStage = () => {};
      const panel = document.createElement('div');
      panel.className = 'voice-popover';
      const m = call.mixer = createPersonalMixer(media,call,syncRangeFill,()=>true);
      panel.append(m.root);
      document.body.append(panel);
      try {
        const find = sel => panel.querySelector(sel);
        const people = find('.mix-people'), search = find('.mix-search');
        people.open = true;
        m.refresh();
        const seven = search.hidden;
        room.occupants.push(8);
        m.people();
        const eight = !search.hidden;
        const names = () => [...people.querySelectorAll('.mix-level:not([hidden]) .mix-name')].map(e=>e.textContent);
        const sorted = names();
        search.value = 'zO'; search.dispatchEvent(new Event('input'));
        const filtered = names();
        const individual = find('.mix-list .is-speaking input');
        individual.focus(); individual.value = '150'; individual.dispatchEvent(new Event('input'));
        media.speakingMembers.clear(); m.speaking();
        const stable = document.activeElement === individual && !find('.mix-list .is-speaking');
        room.occupants.pop();
        m.people();
        const reset = search.hidden && names().length === 7;
        const level = Math.round(media.effectiveVoiceGain(1) * 100);

        // W148. Replacing only the game-audio publication should not
        // recreate the slider. Retiring it mid-drag saves to its owner.
        const saved = [];
        media.rememberStreamVolume = (id, value) => saved.push([id,value]);
        const view = { channel:1, name:'Zoe', figure:document.createElement('div'),
          volumeBox:document.createElement('div'), volSlider:document.createElement('input'),
          speaker:document.createElement('button'), soundBtn:document.createElement('button'),
          paintWho() {}, track:{member_id:1,track:10,game_audio_track:11} };
        view.volSlider.oninput = () => { view.volume = Number(view.volSlider.value) / 100; };
        media.blocked = new Set();
        media.discard = () => {};
        media.toggleGame = () => { media.game = {view,peer:{close(){}}}; media.paintSpeaker(view); };
        media.toggleGame();
        media.gameSelection = {view,key:'previous'};
        const stream = find('.mix-stream input');
        stream.focus(); stream.value = '43'; stream.dispatchEvent(new Event('input'));
        media.updateGameAudio(view,view.track,{tracks:[{kind:'audio',audio_kind:'game',codec:'opus',member_id:1,track:11,generation:2}]});
        const same = document.activeElement === stream && stream.value === '43' && !saved.length;
        media.stopGame();
        stream.dispatchEvent(new Event('change'));
        return {seven,eight,sorted,filtered,stable,reset,level,same,saved};
      } finally { panel.remove(); localStorage.removeItem('mixer-test'); }
    })()`);
    assert.deepEqual(mixer, { seven:true, eight:true, sorted:['Ari','Chen','Kim','Mara','Noor','Sasha','Tala','Zoe'],
      filtered:['Zoe'], stable:true, reset:true, level:90, same:true, saved:[[1,43]] });
  });
  if (W === 1440) await check('M-output-caret', 'Output still opens the personal mixer without a device selector (no setSinkId)', W, async () => {
    await fresh(b);
    await b.evaluate('delete HTMLMediaElement.prototype.setSinkId');
    await joinWith(b, 2);
    await until(b, listening);
    const c = await b.evaluate("({ input: !!document.querySelector('.dockbar [data-action=input-device]'), output: !!document.querySelector('.dockbar [data-action=output-device]') })");
    assert.deepEqual(c, { input: true, output: true });
    await click(b, '.dockbar [data-action=output-device]');
    await until(b, popState + "?.view === 'output'");
    const output = await b.evaluate(popState);
    assert.deepEqual(output.fields, ['Voice volume', 'Notifications', 'Soundboard volume']);
    assert.equal(await b.evaluate('document.activeElement.dataset.mirrors'), 'voice-volume');
    await key(b, 'Escape');
    await leave(b);
  });
  await check('R6-connecting-mute', 'muting from the me strip while still connecting silences the microphone at once', W, async () => {
    await fresh(b);
    await b.evaluate("import(new URL('room-media.mjs', document.querySelector('script[src*=app]').src).href).then(({ Peer }) => { window.peerStart = Peer.prototype.start; Peer.prototype.start = function (e, c) { if (e.some(x => x.track)) return new Promise(() => {}); return window.peerStart.call(this, e, c); }; })");
    await joinWith(b, 1);
    await until(b, 'window.lastInput && window.lastInput.getAudioTracks()[0].readyState === "live"');
    await sleep(300);
    await click(b, '#me-mute');
    await sleep(100);
    assert.equal(await b.evaluate('lastInput.getAudioTracks()[0].enabled'), false);
    await b.evaluate("import(new URL('room-media.mjs', document.querySelector('script[src*=app]').src).href).then(({ Peer }) => { Peer.prototype.start = window.peerStart; })");
    await click(b, '#me-mute');
    await leave(b);
  });
  await check('R6-leave-focus', 'leaving from the dock puts focus on the room’s Join control, not the page', W, async () => {
    await fresh(b);
    await joinWith(b, 2);
    await until(b, listening);
    await focus(b, '.dock-leave');
    await key(b, 'Enter');
    await until(b, '!' + q('.dock-leave'));
    const a = await active(b);
    assert.notEqual(a.tag, 'BODY');
    assert.match(a.text + ' ' + a.action, /Join|Lounge|show-join/);
  });
  // ----- Listen only (blocker 8; E44, B24, B31) -----
  await check('R8-listen-route', 'listening only: the sidebar status returns to the call and the stage says Listening only', W, async () => {
    await fresh(b);
    await joinWith(b, 2);
    await until(b, listening);
    await until(b, q('.call-state') + '?.dataset.issue === "listen"', 15000);
    const stage = await b.evaluate(`(() => { const s = document.querySelector('.call-state'); return s && { issue: s.dataset.issue, text: s.textContent, mic: s.querySelector('button')?.getAttribute('aria-label'), visible: s.checkVisibility() }; })()`);
    assert.ok(stage?.visible && stage.issue === 'listen' && /Listening only/.test(stage.text) && stage.mic === 'Turn on microphone', JSON.stringify(stage));
    const dock = await b.evaluate(q('.dockbar .split > button, .dockbar .device-split > button') + ".getAttribute('aria-pressed')");
    assert.notEqual(dock, 'true', 'the listening mic is neutral, not pressed');
    await click(b, '#channels button[data-id="' + general + '"]');
    await until(b, q('#channel-name') + '.textContent === "general"');
    await click(b, '#voice-dock .vc-status');
    await until(b, q('#channel-name') + '.textContent === "Lounge"');
    await leave(b);
  });
  // ----- Health (blockers 3, 13; E46–E49, B33) -----
  if (W === 1440) await check('R3-receiver-failure', 'a listen-only call whose receivers the host refuses goes through Reconnecting to a final failure that names the refusal; Retry by keyboard keeps focus', W, async () => {
    await fresh(b);
    await b.evaluate('window.refuseRtc = true');
    await joinWith(b, 2);
    await until(b, q('.call-state') + '?.dataset.issue === "retry"', 15000);
    assert.match(await b.evaluate(q('.call-state') + '.textContent'), /attempt \d of 5/);
    await until(b, q('.call-state') + '?.dataset.issue === "failed"', 40000);
    const banner = await b.evaluate(q('.call-state') + '.textContent');
    assert.match(banner, /Couldn’t reconnect to Lounge/);
    assert.match(banner, /The server rejected the voice media setup: the server is at its media connection limit/);
    assert.doesNotMatch(banner, /UDP|Text chat/, 'a refusal is not blamed on UDP, and presence is no proof of chat');
    await b.evaluate('window.refuseRtc = false');
    // B5: Retry from the keyboard; the row it sat in is replaced.
    await focus(b, '.call-state [data-action=retry-call]');
    await key(b, 'Enter');
    await until(b, listening);
    await until(b, '!' + q('.call-state') + '.dataset.issue || ' + q('.call-state') + '.dataset.issue === "listen"', 15000);
    const f = await focusAlive(b);
    assert.ok(!f.body && f.visible, 'focus after Retry: ' + JSON.stringify(f));
    await leave(b);
  });
  if (W === 1440) await check('B6-details-reconnecting', 'connection details follow the call: Reconnecting, then Voice disconnected, with the last values marked stale and the failure named', W, async () => {
    await fresh(b);
    await statsBar(b, true);
    try {
      await joinWith(b, 1);
      await until(b, connected);
      // Measured values first (the statusline shows the round trip).
      await until(b, "/\\d+ ms/.test(document.querySelector('#sl-call-text')?.textContent || '')", 15000);
      await b.evaluate('window.refuseRtc = true');
      assert.ok(await b.evaluate('dropReceivers()') > 0, 'receivers dropped');
      await until(b, q('.call-state') + '?.dataset.issue === "retry"', 10000);
      await tap(b, '#sl-call');
      await until(b, "!!document.querySelector('.connection-pop:popover-open')");
      const during = await b.evaluate(`(() => { const p = document.querySelector('.connection-pop'); return { state: p.querySelector('.conn-state').textContent, note: p.querySelector('.stale-note').checkVisibility() ? p.querySelector('.stale-note').textContent : '', values: [...p.querySelectorAll('.kv b')].map(x => [x.textContent, x.className]) }; })()`);
      assert.match(during.state, /^Reconnecting… · attempt \d of 5$/, JSON.stringify(during));
      assert.match(during.note, /Last measured \d+ s ago; these numbers are stale\./, JSON.stringify(during));
      assert.ok(during.values.some(([v]) => /ms$/.test(v)) && during.values.every(([, c]) => c === 'stale'), 'last values kept, all stale: ' + JSON.stringify(during.values));
      await until(b, q('.call-state') + '?.dataset.issue === "failed"', 40000);
      await until(b, "document.querySelector('.connection-pop .conn-state')?.textContent === 'Voice disconnected'", 3000);
      const after = await b.evaluate(q('.connection-pop .stale-note') + '.textContent');
      assert.match(after, /The server rejected the voice media setup/);
      assert.doesNotMatch(after + await b.evaluate(q('.call-state') + '.textContent'), /Text chat/);
      await key(b, 'Escape');
      await b.evaluate('window.refuseRtc = false');
      await leave(b);
    } finally { await statsBar(b, false); }
  });
  await check('B6-failure-words', 'the final failure names its cause: a rejected setup, no media path (UDP likely), or a lost connection', W, async () => {
    await fresh(b);
    const w = await b.evaluate(`import(new URL('room-media.mjs', document.querySelector('script[src*=app]').src).href).then(({ failureKind, failureText }) => ({
      kinds: [failureKind(new DOMException('bad answer', 'OperationError')), failureKind(Error('server_busy')), failureKind(new TypeError('Failed to fetch')), failureKind(Object.assign(Error('x'), { kind: 'path' }))],
      setup: failureText('setup', Error('unsupported_codec'), 30).text, sdp: failureText('setup', new DOMException('x', 'OperationError'), 30).text,
      path: failureText('path', null, 30).text, lost: failureText('lost', null, 30).text }))`);
    assert.deepEqual(w.kinds, ['setup', 'setup', 'lost', 'path']);
    assert.match(w.setup, /rejected the voice media setup: this stream uses a codec/);
    assert.match(w.sdp, /couldn’t agree on a media session/);
    assert.match(w.path, /no media path to the server in 30 s\. A network or firewall blocking UDP is the likely cause/);
    assert.match(w.lost, /connection to the server was lost/);
    assert.ok(![w.setup, w.sdp, w.lost].some((t) => /UDP/.test(t)) && !Object.values(w).flat().some((t) => /Text chat/.test(t)), JSON.stringify(w));
  });
  if (W === 1440) await check('R3-unstable-interval', 'unstable follows recent loss: announced once, cleared when loss stops', W, async () => {
    await fresh(b);
    await joinWith(b, 1);
    await until(b, connected);
    // Synthetic receiver stats: 10 % loss, then none. The real packets are
    // counted alongside and dilute it: 4 % read as 2.86 % with two audio streams
    // over the 4 s health sample, under the client's 3 % threshold.
    await b.evaluate(`(() => {
      window.lossRate = 0.1; let lost = 0, got = 0;
      const real = RTCPeerConnection.prototype.getStats;
      RTCPeerConnection.prototype.getStats = async function () {
        const r = await real.call(this); const m = new Map(r);
        lost += Math.round(1000 * window.lossRate); got += 1000 - Math.round(1000 * window.lossRate);
        m.set('fake-in', { id: 'fake-in', type: 'inbound-rtp', kind: 'audio', packetsLost: lost, packetsReceived: got, jitter: 0.002 });
        return m;
      };
      window.said = [];
      const live = document.querySelector('.voice-announcer');
      new MutationObserver(() => said.push(live.textContent)).observe(live, { childList: true, characterData: true, subtree: true });
    })()`);
    await until(b, q('.call-state') + '?.dataset.issue === "unstable"', 15000);
    await sleep(4500);
    const count = await b.evaluate("said.filter(t => /Unstable/.test(t)).length");
    assert.equal(count, 1, 'announced once');
    assert.equal(await b.evaluate(q('.call-state') + ".getAttribute('role')"), null, 'the ticking row is not a live region');
    await b.evaluate('window.lossRate = 0');
    await until(b, q('.call-state') + '?.dataset.issue !== "unstable"', 8000);
    await leave(b);
  });
  if (W === 1440) await check('R13-connecting-visuals', 'Connecting shimmers with the elapsed time; Reconnecting is red with the attempt', W, async () => {
    await fresh(b);
    await b.evaluate("import(new URL('room-media.mjs', document.querySelector('script[src*=app]').src).href).then(({ Peer }) => { window.peerStart = Peer.prototype.start; Peer.prototype.start = function (e) { if (e.some(x => x.track)) return new Promise(() => {}); return window.peerStart.apply(this, arguments); }; })");
    await joinWith(b, 1);
    await until(b, q('.call-state') + '?.dataset.issue === "connecting"');
    assert.ok(await b.evaluate(q('.call-state .shimmer')), 'shimmer');
    await until(b, '/\\d+ s/.test(' + q('.call-state') + '.textContent)');
    await b.evaluate("import(new URL('room-media.mjs', document.querySelector('script[src*=app]').src).href).then(({ Peer }) => { Peer.prototype.start = window.peerStart; })");
    await leave(b);
  });
  if (W === 1440) await check('W126-output', 'a listener loses a saved headset, chooses speakers, restores headphones and undoes', W, async () => {
    await fresh(b);
    await b.evaluate(`(() => {
      window.routed = [];
      window.attached = true;
      navigator.mediaDevices.enumerateDevices = async () => [
        {kind:'audiooutput',deviceId:'desk',label:'Desk speakers'},
        ...(attached ? [{kind:'audiooutput',deviceId:'studio',label:'Studio headset'}] : [])
      ];
      HTMLMediaElement.prototype.setSinkId = async function(id) {
        Object.defineProperty(this,'sinkId',{value:id,configurable:true});
        routed.push(id);
      };
      navigator.mediaDevices.dispatchEvent(new Event('devicechange'));
    })()`);
    await click(b, '#open-settings');
    await click(b, '[data-page=media]');
    await until(b, "!!document.querySelector('#audio-output option[value=studio]')");
    const select = async id => {
      await b.evaluate(`(() => {
        const field = document.querySelector('#audio-output');
        field.value = '${id}';
        field.dispatchEvent(new Event('change'));
      })()`);
      await until(b, "routed.at(-1) === '" + id + "' && !document.querySelector('#audio-output').disabled");
    };
    await select('desk');
    await select('studio');
    await click(b, '#restore-output');
    await until(b, q('#restore-output') + '.checked');
    await key(b, 'Escape');
    await until(b, '!' + q('#settings-editor') + '.open');
    await joinWith(b, 2);
    await until(b, listening);
    const event = on => b.evaluate("attached = " + on + ";navigator.mediaDevices.dispatchEvent(new Event('devicechange'))");
    const output = '.stream-toast[data-kind=device-output]';
    const setup = '.stream-toast[data-kind=device-setup]';
    await event(false);
    await until(b, q(output) + "?.textContent.includes('Use Desk speakers')");
    assert.equal(await b.evaluate("routed.at(-1)"), 'studio');
    await click(b, output + ' button');
    await until(b, "routed.at(-1) === 'desk' && !" + q(output));
    await event(true);
    await until(b, q(setup) + "?.textContent.includes('Studio headset restored')");
    assert.equal(await b.evaluate("routed.at(-1)"), 'studio');
    await click(b, setup + ' button');
    await until(b, "routed.at(-1) === 'desk' && !" + q(setup));
    assert.equal(await b.evaluate('captures'), 0);
    assert.equal(await b.evaluate(listening), true);
    await leave(b);
    await b.evaluate("localStorage.removeItem('noise.web.headsets.v1');localStorage.removeItem('noise.web.media.v1')");
  });
  if (W === 1440) await check('W159-call-test', 'losing the call mic during a private recording preserves test recovery in Listen only', W, async () => {
    await fresh(b);
    // Chromium shares the first track's browser suppression with new
    // captures of the same mic. Start with no browser suppression so this
    // test can record W155's isolated pair. Keep fake device IDs from
    // other scenarios out of this call and restore prefs on the next load.
    const previous = await b.evaluate("localStorage.getItem('noise.web.media.v1')");
    await b.evaluate("localStorage.setItem('noise.web.media.v1', JSON.stringify({ns:'off'}))");
    await fresh(b);
    await b.evaluate(previous == null ? "localStorage.removeItem('noise.web.media.v1')" :
      "localStorage.setItem('noise.web.media.v1'," + JSON.stringify(previous) + ")");
    await joinWith(b, 1);
    try { await until(b, connected); }
    catch (error) {
      throw Error(error.message + ' ' + await b.evaluate("JSON.stringify(['#voice-dock','.call-state','.join-prompt'].map(s=>document.querySelector(s)?.innerText))"));
    }
    await b.evaluate('window.callMic = lastInput.getAudioTracks()[0]; void 0');
    await click(b, '.dockbar [data-action=input-device]');
    const panel = '.voice-popover:popover-open ';
    await click(b, panel + '.mic-test-toggle');
    const record = panel + '[data-action=record-mic-test]';
    await until(b, q(record) + ' != null');
    assert.ok(await b.evaluate(q(record) + '.checkVisibility()'), await b.evaluate(q(panel + '.mic-test') + '.innerText.replace(/\\s+/g," ")'));
    await click(b, record);
    assert.equal(await b.evaluate(q(record) + '?.getAttribute("aria-disabled")'), 'true', await b.evaluate(q(panel + '.mic-test') + '?.innerText'));
    assert.equal(await b.evaluate('callMic.enabled'), false);
    await b.evaluate("callMic.dispatchEvent(new Event('ended'))");
    await until(b, q('.call-state') + '?.dataset.issue === "unplug"');
    await until(b, q(panel + '[data-action=choose-test-input]') + '?.checkVisibility()');
    assert.match(await b.evaluate(q(panel + '.mic-test-status') + '.textContent'), /Recording discarded/);
    assert.equal(await b.evaluate('lastInput.getAudioTracks()[0].readyState'), 'ended');
    await key(b, 'Escape');
    await leave(b);
  });
  if (W === 1440) await check('E45-choose', 'unplugged: Choose input opens the input picker without capturing', W, async () => {
    await fresh(b);
    await joinWith(b, 1);
    await until(b, connected);
    await b.evaluate("lastInput.getAudioTracks()[0].dispatchEvent(new Event('ended'))");
    await until(b, q('.call-state') + '?.dataset.issue === "unplug"');
    await b.evaluate("[...document.querySelectorAll('.call-state button')].find(x => x.textContent === 'Choose input').click()");
    await until(b, "!!document.querySelector('.voice-popover:popover-open') && document.activeElement?.tagName === 'SELECT' && document.activeElement.checkVisibility()", 3000);
    await b.evaluate("const picker = document.activeElement; picker.selectedIndex = 0; picker.dispatchEvent(new Event('change'))");
    assert.equal(await b.evaluate(q('.call-state') + '?.dataset.issue'), 'unplug');
    await key(b, 'Escape');
    await leave(b);
  });
  // ----- Telemetry (blocker 9; E22, E38, E39, E40, B17, B27, B28) -----
  await check('R9-connection-path', 'the connection popover names the real transport, has signal bars, a sparkline and green values', W, async () => {
    await fresh(b);
    await joinWith(b, 1);
    await until(b, connected);
    await sleep(2500);
    await click(b, '[data-hook=connection]');
    await until(b, "!!document.querySelector('.connection-pop:popover-open')");
    await until(b, "/over (relay )?(UDP|TCP)/.test(document.querySelector('.connection-pop').textContent)", 6000);
    assert.ok(await b.evaluate("!!document.querySelector('.connection-pop h3 .bars') && !!document.querySelector('.connection-pop svg path')"));
    await key(b, 'Escape');
    await leave(b);
  });
  if (W === 1440) await check('R9-second-stream', 'two streams: W on the second Watch watches that one; each chip reads its own receiver', W, async () => {
    await fresh(b);
    await statsBar(b, true);
    try {
      await startTheo();
      await openRoom(b);
      await until(b, "document.querySelectorAll('.tile-watch:not(:disabled)').length >= 2", 30000);
      // B10: the focused Watch decides, not the first live tile.
      await focus(b, '.voice-participant[data-member-id="' + h.members.theo.member_id + '"] .tile-watch');
      await key(b, 'w');
      await until(b, q('.media-tile .stream-who b') + '?.textContent === "Theo"');
      // The second Watch shows in Focus's strip too (rc.8 P8-S) and in Grid.
      // Both by real clicks.
      const maraWatch = '.voice-participant[data-member-id="' + h.members.mara.member_id + '"] .tile-watch';
      assert.equal(await b.evaluate(q(maraWatch) + '?.checkVisibility() ?? false'), true, 'Focus offers the other Watch');
      await tap(b, '#stage-view-grid');
      await until(b, q(maraWatch) + '?.checkVisibility()');
      await tap(b, maraWatch);
      await until(b, "document.querySelectorAll('.media-tile video').length >= 2");
      // Each chip names its own picture's size, not the first stream's.
      await until(b, "(() => { const t = [...document.querySelectorAll('.media-tile:not(.stream-ended)')]; return t.length === 2 && t.every(f => { const v = f.querySelector('video'), c = f.querySelector('.spec-pill'); return v.videoWidth > 0 && (c.getAttribute('aria-label') || '').includes(v.videoWidth + '×' + v.videoHeight); }); })()", 15000);
      const sizes = await b.evaluate("[...document.querySelectorAll('.media-tile video')].map(v => v.videoWidth + 'x' + v.videoHeight)");
      assert.equal(sizes.length, 2);
      // Each chip's bitrate is its own receiver's: Theo's capture goes black
      // (a few kbit/s), so only Theo's chip drops while Mara's holds.
      const rate = (n) => b.evaluate(`(() => { const f = [...document.querySelectorAll('.media-tile:not(.stream-ended)')].find(f => f.querySelector('.stream-who b').textContent === ${JSON.stringify(n)}); const m = f?.querySelector('.spec-pill .qfull').textContent.match(/([\\d.]+) Mbps/); return m ? Number(m[1]) : null; })()`);
      await until(b, "[...document.querySelectorAll('.media-tile:not(.stream-ended) .spec-pill .qfull')].every(c => / Mbps/.test(c.textContent))", 8000);
      const before = [await rate('Theo'), await rate('Mara')];
      const theoTrack = "document.querySelector('.share-offer-preview')?.srcObject?.getVideoTracks()[0]";
      assert.ok(await theoBot.evaluate('(() => { const t = ' + theoTrack + '; if (t) t.enabled = false; return !!t; })()'), 'Theo’s capture');
      try {
        const end = Date.now() + 15000;
        let now = before;
        while (Date.now() < end) {
          now = [await rate('Theo'), await rate('Mara')];
          if (now[0] != null && now[1] != null && now[0] < 0.5 * now[1] && now[1] > 0.5 * before[1]) break;
          await sleep(500);
        }
        assert.ok(now[0] < 0.5 * now[1] && now[1] > 0.5 * before[1], 'separate bitrates, before ' + JSON.stringify(before) + ', Theo black ' + JSON.stringify(now));
      } finally {
        await theoBot.evaluate('(() => { const t = ' + theoTrack + '; if (t) t.enabled = true; })()');
      }
      // The detailed statusline belongs to a stream of the room on screen.
      await until(b, q('#sl-stream') + '.checkVisibility()', 6000);
      // The line and the picture are read together: the received size can step
      // down on a busy PC between two reads.
      const named = `(() => { const line = ${q('#sl-stream-text')}.textContent, owner = line.split(' · ')[0]; const v = [...document.querySelectorAll('.media-tile:not(.stream-ended)')].find(f => f.querySelector('.stream-who b').textContent === owner)?.querySelector('video'); const size = v ? v.videoWidth + '×' + v.videoHeight : null; return { line, owner, size, ok: !!size && line.includes(size) }; })()`;
      await until(b, named + '.ok', 8000).catch(() => {});
      const { line, owner, size, ok } = await b.evaluate(named);
      assert.ok(['Theo', 'Mara'].includes(owner), line);
      assert.ok(ok, 'statusline names its stream’s own size: ' + line + ' / ' + size);
      await stopTheo();
      await until(b, "document.querySelectorAll('.tile-watch:not(:disabled)').length === 1 || document.querySelectorAll('.media-tile:not(.stream-ended)').length === 1", 15000);
    } finally { await statsBar(b, false); }
  });
  await check('B9-statusline-room', 'the detailed statusline shows a stream only for a watch in the room on screen', W, async () => {
    await fresh(b);
    await statsBar(b, true);
    try {
      await joinWith(b, 2);
      await until(b, listening);
      await watchMara(b);
      await until(b, q('#sl-stream') + '.checkVisibility() && ' + q('#sl-stream-text') + '.textContent.startsWith("Mara")', 8000);
      await click(b, roomBtn(squad));
      await until(b, q('#channel-name') + '.textContent === "Squad up"');
      await sleep(2600);
      const seg = await b.evaluate(`({ visible: document.querySelector('#sl-stream').checkVisibility(), text: document.querySelector('#sl-stream-text').textContent })`);
      assert.equal(seg.visible, false, 'no stream segment in an unwatched room: ' + JSON.stringify(seg));
      await click(b, roomBtn(room));
      await until(b, q('#sl-stream') + '.checkVisibility()', 6000);
      await leave(b);
    } finally { await statsBar(b, false); }
  });
  await check('R9-stats-green', 'stream stats: frame rate is green when it matches the source; values sit inside the picture', W, async () => {
    await fresh(b);
    await watchMara(b);
    await focus(b, '.media-tile');
    await key(b, 's');
    await until(b, q('.stream-stats-overlay') + '?.checkVisibility()');
    await until(b, "/fps/.test(document.querySelector('.stream-stats-overlay').textContent)", 6000);
    const box = await rect(b, '.stream-stats-overlay'), pic = await rect(b, '.stream-picture');
    assert.ok(box.b <= pic.b + 1 && box.r <= pic.r + 1, 'inside the picture: ' + JSON.stringify([box, pic]));
    // The fake source runs at its own rate; a receiver that keeps up is green.
    const frameRate = "[...document.querySelectorAll('.stream-stats-overlay span')].find(s => s.textContent === 'frame rate')?.nextElementSibling";
    // The host reports no source rate: the value stays plain.
    await until(b, '/fps/.test(' + frameRate + '?.textContent)', 8000);
    assert.equal(await b.evaluate(frameRate + ".classList.contains('g')"), false);
    // A host that reports the source's rate (format.fps): green when kept up.
    // The headless capture can drop frames under host load. Supply the
    // receiver measurement with the source metadata for this colour check.
    await b.evaluate(`window.sourceFps = 30;
      // The receiver prefers a decoded-frame delta to the rolling FPS field.
      // Drive both from the same clock, including when a sample arrives late.
      const starts = new Map();
      const getStats = RTCPeerConnection.prototype.getStats;
      RTCPeerConnection.prototype.getStats = async function (...args) {
        const stats = new Map(await getStats.apply(this, args));
        for (const [id, row] of stats) if (row.type === 'inbound-rtp' && row.kind === 'video') {
          if (!starts.has(id)) starts.set(id, row.timestamp);
          const framesDecoded = 1 + Math.round((row.timestamp - starts.get(id)) * 30 / 1000);
          stats.set(id, { ...row, framesPerSecond: 30, framesDecoded });
        }
        return stats;
      };`);
    await click(b, '[data-stream-action=stop]');
    await until(b, '!' + q('.media-tile:not(.stream-ended)'));
    // A second watch can reuse the previous catalog until the next event.
    await b.evaluate("window.dispatchEvent(new Event('noise:refresh'))");
    await until(b, 'window.sourceFpsReceived');
    await watchMara(b);
    await focus(b, '.media-tile'); await key(b, 's');
    try {
      await until(b, frameRate + "?.textContent.includes('/ 30 fps') && " + frameRate + ".classList.contains('g')", 10000);
    } catch (error) {
      throw new Error('Expected 30 fps at source and receiver, got ' + await b.evaluate(frameRate + '?.outerHTML'), { cause: error });
    }
  });
  if (W === 1440) await check('R9-stats-cleanup', 'stopping a watched stream with stats open removes its document Escape listener', W, async () => {
    await fresh(b);
    await watchMara(b);
    await b.evaluate(`(() => {
      window.__escAdded = new Set();
      const origAdd = document.addEventListener, origRm = document.removeEventListener;
      window.__restoreDocListeners = () => { document.addEventListener = origAdd; document.removeEventListener = origRm; };
      document.addEventListener = function (type, fn, opts) { if (type === 'keydown') window.__escAdded.add(fn); return origAdd.call(this, type, fn, opts); };
      document.removeEventListener = function (type, fn, opts) { if (type === 'keydown') window.__escAdded.delete(fn); return origRm.call(this, type, fn, opts); };
    })()`);
    try {
      await focus(b, '.media-tile');
      await key(b, 's');
      await until(b, q('.stream-stats-overlay') + '?.checkVisibility()');
      assert.equal(await b.evaluate('window.__escAdded.size'), 1);
      await click(b, '[data-stream-action=stop]');
      await until(b, '!' + q('.media-tile:not(.stream-ended)'));
      assert.equal(await b.evaluate('window.__escAdded.size'), 0, 'document Escape listener leaked after stopWatch');
    } finally {
      await b.evaluate('window.__restoreDocListeners?.()');
    }
  });
  // ----- Filmstrip and viewer bars (blocker 10; E25–E29, E41, E42, B21) -----
  if (W === 1440) await check('R10-filmstrip', 'Focus filmstrip: centred avatars, names at lower left, Invite in the header', W, async () => {
    await fresh(b);
    await joinWith(b, 2);
    await until(b, listening);
    await click(b, '.tile-watch');
    await until(b, q(stream) + '?.videoWidth > 0');
    const g = await b.evaluate(`(() => {
      const strip = document.querySelector('.voice-stage .voice-participants').getBoundingClientRect();
      const tiles = [...document.querySelectorAll('.voice-stage .voice-participants > *')].map(t => {
        const r = t.getBoundingClientRect(), a = t.querySelector(':scope > .avatar')?.getBoundingClientRect(), n = t.querySelector('.nm')?.getBoundingClientRect();
        return { invite: t.classList.contains('voice-invite-tile'), cx: r.x + r.width / 2, cy: r.y + r.height / 2, right: r.right, w: r.width, h: r.height, a: a && { cx: a.x + a.width / 2, cy: a.y + a.height / 2, v: getComputedStyle(t.querySelector(':scope > .avatar')).visibility }, n: n && { x: n.x - r.x, b: r.bottom - n.bottom }, icon: t.classList.contains('voice-invite-tile') && t.querySelector('svg').getBoundingClientRect().bottom <= t.querySelector('span').getBoundingClientRect().top + 1 };
      });
      return { right: strip.right, tiles };
    })()`);
    for (const t of g.tiles.filter((t) => !t.invite)) {
      if (t.a && t.a.v !== 'hidden') assert.ok(Math.abs(t.a.cx - t.cx) < 2 && Math.abs(t.a.cy - t.cy) < 2, 'avatar centred ' + JSON.stringify(t));
      assert.ok(t.n && t.n.x <= 9 && t.n.b <= 8, 'name lower left ' + JSON.stringify(t));
      assert.ok(Math.round(t.h) === 104, 'tile 104 high ' + t.h);
    }
    const invite = g.tiles.find((t) => t.invite);
    assert.equal(invite, undefined, 'the filmstrip stays for participants');
    assert.ok(await b.evaluate(q('#voice-invite') + '?.checkVisibility()'), 'Invite remains in the header');
    await leave(b);
  });
  await check('R10-viewer-bars', 'viewer bar: live dot and bold name over an action row with icons; cross-call dock names the call with bars', W, async () => {
    await fresh(b);
    await watchMara(b);
    const v = await b.evaluate(`(() => { const bar = document.querySelector('.viewer-bar'); return { dot: !!bar.querySelector('.dotlive'), bold: bar.querySelector('b')?.textContent, icons: [...bar.querySelectorAll('button')].map(x => !!x.querySelector('svg')), rows: bar.children.length }; })()`);
    assert.ok(v.dot && /Watching Mara/.test(v.bold) && v.icons.length === 2 && v.icons.every(Boolean) && v.rows === 2, JSON.stringify(v));
    await click(b, '[data-stream-action=stop]');
    await openRoom(b, squad);
    await click(b, option(2));
    await until(b, listening);
    await watchMaraFromElsewhere(b);
    const d = await b.evaluate(`(() => { const l = document.querySelector('.call-dock.cross-call .dock-call'); return l && { text: l.textContent, bars: !!l.querySelector('.bars'), visible: l.checkVisibility() }; })()`);
    assert.ok(d?.visible && d.bars && /Squad up/.test(d.text), JSON.stringify(d));
    await leave(b);
  });
  await check('B2-cross-call-hits', 'watching Lounge from a Squad up call: overlay groups never overlap and every picture control hit-tests to itself, volume opened too', W, async () => {
    await fresh(b);
    await openRoom(b, squad);
    await click(b, option(2));
    await until(b, listening);
    await watchMaraFromElsewhere(b);
    await until(b, q('.media-tile.has-audio') + ' && /\\d/.test(' + q('.spec-pill') + '?.textContent || "")', 10000);
    await sleep(600);
    const groups = () => b.evaluate(`[...document.querySelectorAll('.media-tile:not(.stream-ended) .stream-picture > .ov')].filter(e => e.checkVisibility()).map(e => { const r = e.getBoundingClientRect(); return [e.className, r.left, r.top, r.right, r.bottom]; })`);
    const overlaps = (g) => g.flatMap((a, i) => g.slice(i + 1).filter((c) => a[1] < c[3] - 1 && c[1] < a[3] - 1 && a[2] < c[4] - 1 && c[2] < a[4] - 1).map((c) => a[0] + ' × ' + c[0]));
    assert.deepEqual(overlaps(await groups()), [], JSON.stringify(await groups()));
    let t = await hits(b, '.media-tile:not(.stream-ended) .stream-picture');
    assert.ok(t.length >= 5 && t.every((x) => x[3]), JSON.stringify(t.filter((x) => !x[3])));
    // The volume, wherever it is drawn: on the picture, or behind its button.
    if (await b.evaluate(q('.stream-vol-btn') + '.checkVisibility()')) await tap(b, '.stream-vol-btn');
    await until(b, q('.stream-vol-slider') + '.checkVisibility()', 3000);
    assert.deepEqual(overlaps(await groups()), [], JSON.stringify(await groups()));
    t = await hits(b, '.media-tile:not(.stream-ended) .stream-picture');
    assert.ok(t.some((x) => /stream volume/.test(x[0])) && t.some((x) => /^(Mute|Play) Mara/.test(x[0])) && t.every((x) => x[3]), JSON.stringify(t.filter((x) => !x[3])));
    await leave(b);
  });
  // ----- Invite (blocker 11; E1, E29) -----
  if (W === 1440) await check('R11-room-invite', 'Invite to voice makes a Lounge invite whose link opens Lounge after joining', W, async () => {
    await fresh(b);
    await openRoom(b);
    // rc.4: the room's invite is a menu, members first and the link second.
    await click(b, '#voice-invite');
    await until(b, q('#context-menu [data-key=invite-link]'));
    assert.deepEqual(await b.evaluate(`[...document.querySelectorAll('#context-menu [data-key]')].map((x) => x.dataset.key)`), ['invite-members', 'invite-link']);
    await click(b, '#context-menu [data-key=invite-link]');
    await until(b, q('#invite-editor') + '.open');
    assert.equal(await b.evaluate(q('#invite-heading') + '.textContent'), 'Invite to Lounge');
    await click(b, '#make-invite');
    await until(b, q('#share-link') + '.value');
    const link = await b.evaluate(q('#share-link') + '.value');
    assert.match(link, new RegExp('~' + room + '$'));
    await click(b, '#close-invite');
    const guest = await launchBrowser({ label: 'vguest', disableGpu: true });
    try {
      await guest.send('Page.addScriptToEvaluateOnNewDocument', { source: HOOKS });
      await guest.navigate(link);
      // The link opens the invite page (work package 11), which checks it
      // with the host; joining there opens the room.
      await until(guest, q('#inv-card') + ".dataset.state === 'valid'", 30000);
      await guest.evaluate(q('#inv-name') + ".value = 'Guest'; " + q('#inv-name') + ".dispatchEvent(new Event('input'))");
      await guest.evaluate(q('#inv-form') + '.requestSubmit()');
      await until(guest, q('#channel-name') + '.textContent === "Lounge"', 30000);
      await until(guest, q('.join-prompt'));
    } finally { await guest.close(); }
  });
  // ----- Activity rows (blocker 12; E37, B26) -----
  // rc.8 (owner feedback): the room's chat shows its streams, not who came
  // and went (the fixture still writes join rows, as an older host did).
  await check('R12-activity', 'Lounge chat: 1 h 12 min, and no join row for this join', W, async () => {
    await fresh(b);
    await joinWith(b, 2);
    await until(b, listening);
    await click(b, '#voice-chat-toggle');
    await until(b, "document.querySelector('#feed [data-kind=stream_end]')?.textContent.includes('1 h 12 min')", 15000);
    await new Promise((r) => setTimeout(r, 1500));
    assert.equal(await b.evaluate("document.querySelectorAll('#feed :is([data-kind=voice_join], [data-kind=voice_leave])').length"), 0, 'no join or leave rows');
    await leave(b);
  });
  if (W === 1440) await check('B7-ended-row', 'Lounge drawer while watching: “Theo was live · 1 h 12 min” is shown whole, with its end time; “Mara went live · Starfall” as drawn', W, async () => {
    await fresh(b);
    await joinWith(b, 2);
    await until(b, listening);
    await watchMara(b);
    await click(b, '#voice-chat-toggle');
    await until(b, "document.querySelector('#feed [data-kind=stream_end]')?.checkVisibility()", 15000);
    const r = await b.evaluate(`(() => { const row = document.querySelector('#feed [data-kind=stream_end]'), t = row.querySelector('.ev-text'), d = row.querySelector('.ev-dur'), time = row.querySelector('.ev-time');
      const box = e => e.getBoundingClientRect(), rb = box(row), dr = d && box(d), tr = box(t);
      return { text: t.textContent, cut: t.scrollWidth > t.clientWidth + 1 || t.scrollHeight > t.clientHeight + 1, dur: d?.textContent, durInside: !!dr && dr.left >= tr.left - 1 && dr.right <= tr.right + 1 && dr.right <= rb.right, durOneLine: !!dr && d.getClientRects().length === 1, time: time.textContent, timeVisible: time.checkVisibility() && box(time).right <= rb.right + 1 }; })()`);
    assert.ok(r.text === 'Theo was live · 1 h 12 min' && !r.cut && r.dur === '1 h 12 min' && r.durInside && r.durOneLine && /^ended /.test(r.time) && r.timeVisible, JSON.stringify(r));
    // Mara's went-live row in the room (Host contract v3, C6), as drawn: the
    // whole text, no stream spec, and no Watch while her stream is on screen.
    const sel = '#feed .ev[data-kind=live][data-member="' + h.members.mara.member_id + '"]';
    await until(b, q(sel) + '?.checkVisibility()', 15000);
    const live = await b.evaluate(`(() => { const row = document.querySelector(${JSON.stringify(sel)}), t = row.querySelector('.ev-text');
      return { text: t.textContent, cut: t.scrollWidth > t.clientWidth + 1, spec: row.querySelector('.ev-spec').checkVisibility(), watch: row.querySelector('.ev-watch').checkVisibility() }; })()`);
    assert.deepEqual(live, { text: 'Mara went live · Starfall', cut: false, spec: false, watch: false });
    // Once she is not on screen, the row offers Watch.
    await click(b, '[data-stream-action=stop]');
    await until(b, q(sel + ' .ev-watch') + '?.checkVisibility()', 5000);
    await leave(b);
  });
  // ----- Ended (blocker 13; E50, B34) -----
  await check('R13-ended-frame', 'a stream that ends leaves its darkened last picture under the notice, then returns', W, async () => {
    await fresh(b);
    await click(b, '#channels button[data-id="' + general + '"]');
    await until(b, q('#feed .ev-watch:not([hidden])') + '?.checkVisibility()', 30000);
    await click(b, '#feed .ev-watch:not([hidden])');
    await until(b, q(stream) + '?.videoWidth > 0');
    await sleep(800);
    await maraBot.evaluate("document.querySelector('[data-action=share-screen]').click();document.querySelector('.sharing-menu:popover-open .danger')?.click()");
    await until(b, q('.stream-ended'));
    const e = await b.evaluate(`(() => { const x = document.querySelector('.stream-ended'); return { frame: !!x.querySelector('canvas.ended-frame'), inPicture: !!x.querySelector('.stream-picture .mid'), text: x.textContent, filter: getComputedStyle(x.querySelector('canvas') || x).filter }; })()`);
    assert.ok(e.frame && e.inPicture && /You watched for \d+ s/.test(e.text) && /Back to #general/.test(e.text), JSON.stringify(e));
    await until(b, q('#channel-name') + '.textContent === "general"', 8000);
    await maraBot.evaluate("document.querySelector('[data-action=share-screen]').click();document.querySelector('.sharing-menu:popover-open .danger')?.click()");
    await confirmBotShare(maraBot);
    await until(b, "!!document.querySelector('#feed .ev-watch:not([hidden])')", 30000);
  });
  // ----- Stream overlays (E21–E24) -----
  await check('E21-who', 'the picture names who, what and how many watch', W, async () => {
    await fresh(b);
    await watchMara(b);
    await until(b, "/Starfall/.test(document.querySelector('.media-tile .stream-who')?.textContent) && /\\d+ watching/.test(document.querySelector('.media-tile .viewer-count')?.getAttribute('aria-label') || document.querySelector('.media-tile .viewer-count')?.title || '')", 8000);
  });
  await check('E22-chip', 'the quality chip: full form at 1440, short form at 820, with a decode dot', W, async () => {
    await fresh(b);
    await watchMara(b);
    await until(b, "/\\d+ fps/.test(document.querySelector('.spec-pill')?.textContent || '')", 8000);
    const vis = await b.evaluate("(() => { const f = document.querySelector('.spec-pill .qfull'), s = document.querySelector('.spec-pill .qshort'); return f && s ? [f.checkVisibility(), s.checkVisibility(), s.textContent] : null; })()");
    assert.ok(vis, 'full and short forms');
    if (W === 1440) assert.deepEqual(vis.slice(0, 2), [true, false]);
    else assert.deepEqual(vis.slice(0, 2), [false, true]);
    // The bottom overlay stays one row, Stop at the left, actions at the right.
    const row = await b.evaluate(`[...document.querySelectorAll('.stream-picture .ov.br > *')].filter(e => e.checkVisibility()).map(e => Math.round(e.getBoundingClientRect().top + e.getBoundingClientRect().height / 2))`);
    assert.equal(new Set(row).size, 1, 'one row: ' + JSON.stringify(row));
  });
}

async function phone(b) {
  const [W] = b.size;
  await check('V30-phone-listener', 'phone listener action has a full touch target and works once', W, async () => {
    await fresh(b);
    await joinWith(b, 2);
    await until(b, listening);
    const turn = '[data-action=turn-on-mic]';
    await until(b, q(turn) + '?.checkVisibility()');
    const height = await b.evaluate(q(turn) + '.getBoundingClientRect().height');
    assert.ok(height >= 44, String(height));
    await click(b, turn);
    await until(b, connected);
    assert.equal(await b.evaluate('captures'), 1);
    await leave(b);
  });
  await check('R5-phone-targets', 'phone: preview Watch, first-time card buttons, close and header actions are 44 px or more and unclipped above chat', W, async () => {
    await fresh(b);
    await openRoom(b);
    await until(b, q('.join-prompt.join-first'));
    const sizes = await b.evaluate(`(() => { const s = sel => [...document.querySelectorAll(sel)].filter(e => e.checkVisibility()).map(e => { const r = e.getBoundingClientRect(); return [sel, Math.round(r.width), Math.round(r.height)]; }); return [...s('.tile-watch'), ...s('.join-prompt button'), ...s('#voice-chat-toggle'), ...s('#voice-invite'), ...s('.voice-participant .person-actions button')]; })()`);
    const small = sizes.filter(([, w, hh]) => hh < 44 || w < 44);
    assert.deepEqual(small, []);
    const box = await b.evaluate(`(() => { const r = document.querySelector('.join-prompt').getBoundingClientRect(); return { top: r.top, bottom: r.bottom, h: innerHeight }; })()`);
    assert.ok(box.top >= 0 && box.bottom <= box.h + 1, 'phone first-time card stays inside viewport: ' + JSON.stringify(box));
  });
  await check('B3-phone-tile-hits', 'phone preview: a tile’s person actions show on a tap (W5); then every person action and Watch, on the live tile too, has its own 44 px area that hit-tests to itself', W, async () => {
    await fresh(b);
    await openRoom(b);
    await until(b, q('.join-prompt'));
    await until(b, q('.voice-stage .share-offer .tile-watch'), 15000);
    const shown = `[...document.querySelectorAll('.voice-stage .voice-participant .person-actions')].filter(p => parseFloat(getComputedStyle(p).opacity) > 0 && getComputedStyle(p).pointerEvents !== 'none').length`;
    assert.equal(await b.evaluate(shown), 0, 'no tile shows its actions before a tap');
    const ids = await b.evaluate(`[...document.querySelectorAll('.voice-stage .voice-participant')].filter(c => c.querySelector('.person-actions')).map(c => c.dataset.memberId)`);
    assert.ok(ids.length >= 2, JSON.stringify(ids));
    const t = [];
    for (const id of ids) {
      const card = `.voice-stage .voice-participant[data-member-id="${id}"]`;
      await b.evaluate(q(card) + '.click()');
      await until(b, q(card) + '.classList.contains("show-actions") && getComputedStyle(' + q(card + ' .person-actions') + ').opacity === "1"', 3000);
      assert.equal(await b.evaluate(shown), 1, 'one tile at a time');
      t.push(...await hits(b, card));
    }
    // A tap elsewhere hides them again.
    await b.evaluate(`document.querySelector('#voice-stage-title, .voice-stage h2, .join-prompt')?.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true })); void 0`);
    await until(b, shown + ' === 0', 3000);
    assert.ok(t.length >= 7, JSON.stringify(t));
    assert.deepEqual(t.filter(([, w, hh, own]) => w < 44 || hh < 44 || !own), [], JSON.stringify(t));
  });
  await check('B4-phone-stats-keyboard', 'phone: the visible quality chip opens stats; the panel takes focus, scrolls by keyboard to its last row, and Esc returns to the chip', W, async () => {
    await fresh(b);
    await watchMara(b);
    await until(b, q('.spec-pill') + '?.checkVisibility()');
    await tap(b, '.spec-pill');
    await until(b, q('.stream-stats-overlay') + '?.checkVisibility() && /path/.test(' + q('.stream-stats-overlay') + '.textContent)', 6000);
    const p = await b.evaluate(`(() => { const o = document.querySelector('.stream-stats-overlay'); return { focused: document.activeElement === o, role: o.getAttribute('role'), label: o.getAttribute('aria-label'), tab: o.tabIndex, over: o.scrollHeight - o.clientHeight }; })()`);
    assert.ok(p.focused && p.role === 'region' && /stream stats/.test(p.label) && p.tab === 0, JSON.stringify(p));
    if (p.over > 1) {
      await key(b, 'PageDown');
      await until(b, q('.stream-stats-overlay') + '.scrollTop > 0', 2000);
      await key(b, 'End');
      await until(b, '(() => { const o = ' + q('.stream-stats-overlay') + '; return o.scrollTop + o.clientHeight >= o.scrollHeight - 1; })()', 2000);
    }
    // The last row is on screen inside the panel.
    const last = await b.evaluate(`(() => { const o = document.querySelector('.stream-stats-overlay'), r = o.getBoundingClientRect(), l = [...o.querySelectorAll('.kv b')].at(-1).getBoundingClientRect(); return l.top >= r.top - 1 && l.bottom <= r.bottom + 1; })()`);
    assert.ok(last, 'last row reachable');
    await key(b, 'Escape');
    await until(b, '!' + q('.stream-stats-overlay') + '.checkVisibility()', 2000);
    assert.equal(await b.evaluate('document.activeElement === ' + q('.spec-pill')), true, 'Esc returns to the chip: ' + JSON.stringify(await focusAlive(b)));
    // Final review 3: Page Down, then Tab out of the picture, then Esc still
    // closes the panel (round 2 did; round 3's figure-only handler did not).
    await tap(b, '.spec-pill');
    await until(b, q('.stream-stats-overlay') + '?.checkVisibility()', 4000);
    await key(b, 'PageDown');
    await key(b, 'Tab');
    await key(b, 'Escape');
    await until(b, '!' + q('.stream-stats-overlay') + '.checkVisibility()', 2000);
  });
  await check('R4-phone-picture', 'phone: the 16:9 picture sits flush at the top, people follow, stats stay inside the picture', W, async () => {
    await fresh(b);
    await watchMara(b);
    const pic = await rect(b, '.stream-picture'), head = await rect(b, '#channel-head');
    assert.ok(Math.abs(pic.y - head.b) <= 2, 'flush under the header: ' + JSON.stringify([pic, head]));
    assert.ok(Math.abs(pic.w - b.size[0]) <= 2 && Math.abs(pic.w / pic.h - 16 / 9) < 0.03, JSON.stringify(pic));
    const people = await rect(b, '.voice-stage .voice-participants');
    assert.ok(people.y >= pic.b - 1 && people.y - pic.b < 24, 'people strip under the picture ' + JSON.stringify(people));
    await tap(b, '.spec-pill');
    await until(b, q('.stream-stats-overlay') + '?.checkVisibility()');
    const st = await rect(b, '.stream-stats-overlay');
    assert.ok(st.b <= pic.b + 1 && st.y >= pic.y - 1, 'stats inside ' + JSON.stringify([st, pic]));
    // All of it readable: nothing cut off, scrolling at most.
    const fits = await b.evaluate(`(() => { const o = document.querySelector('.stream-stats-overlay'); const s = getComputedStyle(o); return o.scrollHeight <= o.clientHeight + 1 || /auto|scroll/.test(s.overflowY); })()`);
    assert.ok(fits, 'stats readable');
  });
  await check('R4-phone-controls', 'phone: Stop watching, Stream volume and Fullscreen are 44 px; volume opens a slider', W, async () => {
    await fresh(b);
    await watchMara(b);
    const t = await b.evaluate(`[...document.querySelectorAll('.stream-picture button')].filter(e => e.checkVisibility()).map(e => { const r = e.getBoundingClientRect(); return [e.getAttribute('aria-label') || e.textContent.trim(), Math.round(r.width), Math.round(r.height)]; })`);
    assert.ok(t.some(([n]) => /Stop watching/.test(n)) && t.some(([n]) => /Stream volume/.test(n)) && t.some(([n]) => /Fullscreen/.test(n)), JSON.stringify(t));
    assert.deepEqual(t.filter(([, w, hh]) => w < 44 || hh < 44), [], JSON.stringify(t));
    await click(b, '.stream-vol-btn');
    await until(b, q('.stream-vol-slider') + '?.checkVisibility()');
  });
  await check('B5-phone-leave-focus', 'phone, in Lounge and watching Mara: Leave from the dock keeps focus on the picture or its bar, never the page', W, async () => {
    await fresh(b);
    await joinWith(b, 2);
    await until(b, listening);
    await watchMara(b);
    await focus(b, '.dock-leave');
    await key(b, 'Enter');
    await until(b, '!' + q('.dock-leave'));
    await sleep(200);
    assert.ok(await b.evaluate(q(stream) + '?.videoWidth > 0'), 'the watch continues');
    const f = await focusAlive(b);
    assert.ok(!f.body && f.visible, JSON.stringify(f));
  });
  await check('B5-phone-mic-focus', 'phone, watching while in the call: Try again keeps focus on the new dock control', W, async () => {
    await fresh(b);
    await joinWith(b, 1);
    await until(b, connected);
    await watchMara(b);
    await b.evaluate("lastInput.getAudioTracks()[0].dispatchEvent(new Event('ended'))");
    await until(b, "document.querySelector('.call-state [data-action=retry-mic]')?.checkVisibility()", 5000);
    await b.evaluate("document.querySelector('.call-state [data-action=retry-mic]').focus()");
    await key(b, 'Enter');
    await until(b, "lastInput.getAudioTracks()[0].readyState === 'live' && " + q('.call-state') + '?.dataset.issue !== "unplug"', 8000);
    await sleep(300);
    const f = await focusAlive(b);
    assert.ok(!f.body && f.visible, JSON.stringify(f));
    await leave(b);
  });
  await check('B8-phone-ended', 'phone: the stream-ended notice has a 44 px Back action and announces the end once', W, async () => {
    await fresh(b);
    await openRoom(b);
    await b.evaluate(`window.said = []; new MutationObserver(ms => { for (const m of ms) { const el = m.target.nodeType === 1 ? m.target : m.target.parentElement; const live = el?.closest('[role=status], [aria-live]'); if (live && /stopped streaming/.test(live.textContent)) said.push(live.className); } }).observe(document.body, { childList: true, characterData: true, subtree: true })`);
    await watchMara(b);
    await sleep(600);
    await maraBot.evaluate("document.querySelector('#voice-room-" + room + " [data-action=share-screen]').click();document.querySelector('.sharing-menu:popover-open .danger')?.click()");
    await until(b, q('.stream-ended button'));
    const r = await rect(b, '.stream-ended button');
    assert.ok(r.h >= 44, 'Back is ' + r.h + ' px');
    await sleep(300);
    const live = await b.evaluate(`[...document.querySelectorAll('[role=status], [aria-live]')].filter(e => /stopped streaming/.test(e.textContent)).map(e => e.className)`);
    assert.equal(live.length, 1, 'one live region says it: ' + JSON.stringify(live));
    assert.equal(new Set(await b.evaluate('said')).size, 1, JSON.stringify(await b.evaluate('said')));
    await maraBot.evaluate("document.querySelector('#voice-room-" + room + " [data-action=share-screen]').click();document.querySelector('.sharing-menu:popover-open .danger')?.click()");
    await confirmBotShare(maraBot);
    await until(maraBot, "[...document.querySelectorAll('[data-action=share-screen]')].some(c => c.getAttribute('aria-label') === 'Sharing')", 30000);
  });
  await check('R5-phone-dock', 'phone: in a call the controls are mic, headphones, Go live, soundboard, settings and leave at 52 × 48', W, async () => {
    await fresh(b);
    await joinWith(b, 2);
    await until(b, listening);
    const t = await b.evaluate(`[...document.querySelectorAll('.dockbar button')].filter(e => e.checkVisibility()).map(e => { const r = e.getBoundingClientRect(); return [Math.round(r.width), Math.round(r.height)]; })`);
    assert.equal(t.length, 6, JSON.stringify(t));
    assert.ok(t.every(([w, hh]) => w >= 52 && hh >= 48), JSON.stringify(t));
    await tap(b, '.dockbar [data-action=dock-settings]');
    await until(b, q('.voice-popover:popover-open .vp-output .personal-mixer')+'?.checkVisibility()');
    await b.evaluate("Promise.all(document.querySelector('.voice-popover:popover-open').getAnimations().map(a=>a.finished.catch(()=>{}))).then(()=>true)");
    const sizes = await b.evaluate(`(() => {
      const p = document.querySelector('.voice-popover:popover-open');
      return [p.scrollWidth <= p.clientWidth + 1, ...[...p.querySelectorAll('.personal-mixer :is(summary,input)')]
        .filter(el => el.checkVisibility()).map(el => el.getBoundingClientRect().height)];
    })()`);
    assert.ok(sizes.length >= 6 && sizes[0] && sizes.slice(1).every(h => h >= 43.5), JSON.stringify(sizes));
    await key(b, 'Escape');
    await leave(b);
  });
  await check('R5-phone-viewer-bar', 'phone: the viewer bar is one 48 px row; Stop watching moves into it while the picture’s own is out of view (O11)', W, async () => {
    await fresh(b);
    await watchMara(b);
    const bar = `(() => { const btns = [...document.querySelectorAll('.viewer-bar button')].filter(e => e.checkVisibility()); const r = btns.map(e => e.getBoundingClientRect()); return { actions: btns.map(e => e.dataset.action), tops: new Set(r.map(x => Math.round(x.top))).size, h: r.map(x => Math.round(x.height)) }; })()`;
    const shows = (n) => `[...document.querySelectorAll('.viewer-bar button')].filter(e => e.checkVisibility()).length === ${n}`;
    await until(b, shows(1), 5000);
    const near = await b.evaluate(bar);
    assert.ok(near.actions[0] === 'join-from-watch' && near.h.every((x) => x >= 48), JSON.stringify(near));
    const own = await b.evaluate(`(() => { const s = document.querySelector('.stream-stop'), r = s.getBoundingClientRect(); return { shown: s.checkVisibility(), w: r.width, h: r.height, name: s.getAttribute('aria-label') }; })()`);
    assert.ok(own.shown && own.w >= 44 && own.h >= 44 && /^Stop watching /.test(own.name), JSON.stringify(own));
    // The picture's Stop out of view (as when the picture is clipped).
    await b.evaluate(q('.stream-stop') + ".style.transform = 'translateY(-4000px)'");
    await until(b, shows(2), 5000);
    const far = await b.evaluate(bar);
    assert.ok(far.actions.includes('stop-watching') && far.tops === 1 && far.h.every((x) => x >= 48), JSON.stringify(far));
    // Back in view while the bar's Stop has the focus: focus follows it.
    await focus(b, '.viewer-bar [data-action=stop-watching]');
    await b.evaluate(q('.stream-stop') + ".style.transform = ''");
    await until(b, shows(1), 5000);
    assert.equal(await b.evaluate("document.activeElement.classList.contains('stream-stop')"), true, 'focus moves to the picture’s Stop');
  });
  await check('R5-phone-denied', 'phone: a blocked microphone joins listening, with help and retry as a separate 44 px row', W, async () => {
    await fresh(b);
    await b.evaluate('window.deny = true');
    await joinWith(b, 1);
    await until(b, q('.call-state') + '?.dataset.issue === "denied"');
    const t = await b.evaluate(`(() => { const s = document.querySelector('.call-state'); const btns = [...s.querySelectorAll('button')].filter(e => e.checkVisibility()); const banner = (s.querySelector('.banner') || s).getBoundingClientRect(); return { text: s.textContent, banner: Math.round(banner.bottom), btns: btns.map(e => [e.textContent.trim(), Math.round(e.getBoundingClientRect().top), Math.round(e.getBoundingClientRect().height)]) }; })()`);
    assert.match(t.text, /The browser blocked your microphone/);
    assert.deepEqual(t.btns.map(([n]) => n), ['Show help', 'Try again'], JSON.stringify(t));
    assert.ok(t.btns.every(([, top, hh]) => top >= t.banner && hh >= 44), JSON.stringify(t));
    assert.equal(await b.evaluate('captures'), 1);
    await click(b, '[data-action=retry-mic]');
    await until(b, q('[data-action=mic-help]') + '?.getAttribute("aria-expanded") === "true"');
    assert.equal(await b.evaluate('captures'), 2);
    try {
      await b.send('Emulation.setDeviceMetricsOverride', { width:320, height:568, deviceScaleFactor:1, mobile:false });
      await until(b, "document.body.hasAttribute('data-recovery-row')", 3000);
      assert.equal(await b.evaluate("document.querySelector('.recovery-people').getBoundingClientRect().height"),44);
      await b.send('Emulation.setDeviceMetricsOverride', { width: 568, height:320, deviceScaleFactor:1, mobile:false });
      await until(b, "document.body.hasAttribute('data-recovery-split')", 3000);
      const positions = await b.evaluate(`(() => {
        const [banner,chat,dock] = ['.call-state','#chat-panel','.call-dock'].map(s=>document.querySelector(s).getBoundingClientRect());
        return [banner.right, chat.left, banner.bottom, chat.bottom, dock.top, dock.width];
      })()`);
      assert.ok(positions[0] <= positions[1] && Math.max(positions[2], positions[3]) <= positions[4]+.5 && positions[5] > 500, JSON.stringify(positions));
    } finally { await b.send('Emulation.setDeviceMetricsOverride', { width:W, height:b.size[1], deviceScaleFactor:1, mobile:false }); }
    await leave(b);
  });
  await check('R5-phone-banners', 'phone: unplug requires Try again and banner actions are at least 44 px', W, async () => {
    await fresh(b);
    await joinWith(b, 1);
    await until(b, connected);
    await b.evaluate("lastInput.getAudioTracks()[0].dispatchEvent(new Event('ended'))");
    await until(b, q('.call-state') + '?.dataset.issue === "unplug"');
    await until(b, "document.querySelector('.call-state [data-action=retry-mic]')?.checkVisibility()", 5000);
    const t = await b.evaluate(`[...document.querySelectorAll('.call-state button')].filter(e => e.checkVisibility()).map(e => [e.textContent, Math.round(e.getBoundingClientRect().height)])`);
    assert.equal(t.at(-1)[0], 'Try again', JSON.stringify(t));
    assert.ok(t.every(([, hh]) => hh >= 44), JSON.stringify(t));
    await leave(b);
  });
}

// ----- Owner feedback round 1 (2026-12-07, package feedback-1) -----
// FB1 speaking rings are never cut: the green ring (a tile's inset ring, an
// avatar's outer ring) lies inside every box that clips it. FB2 the Grid
// fills the stage: the tile size from the stage and the count (best rows ×
// columns at 16:9), centred, again on resize, a chat panel and a count
// change; 1–12 people at each size, with and without the room's chat.
// FB3 the ring is held through a pause (SpeakingHold), everywhere it shows.
const FB = `window.__fb = {
  green() { const s = document.createElement('i'); s.style.color = 'var(--green)'; document.body.append(s); const c = getComputedStyle(s).color; s.remove(); return c; },
  // The green ring on el: [outset in px, inset?] or null.
  ring(el) {
    const green = this.green(), out = [];
    for (const [pseudo, source] of [[null, el], ['::after', el]]) {
      const cs = getComputedStyle(source, pseudo);
      if (pseudo && (cs.display === 'none' || cs.content === 'none')) continue;
      // An overlay's inset ring is the element's border only when the
      // overlay covers the element's whole padding box.
      if (pseudo && (Math.abs(parseFloat(cs.width) - source.clientWidth) > 1 || Math.abs(parseFloat(cs.height) - source.clientHeight) > 1)) continue;
      const list = cs.boxShadow === 'none' ? [] : cs.boxShadow.split(/,(?![^(]*\\))/);
      for (const s of list) if (s.includes(green)) { const n = s.replace(green, '').trim().split(/\\s+/).map(parseFloat); out.push([s.includes('inset') ? 0 : (n[3] || 0), s.includes('inset')]); }
    }
    return out.length ? out.sort((a, b) => b[0] - a[0])[0] : null;
  },
  // The boxes that cut a ring of this outset around el (empty: none).
  cuts(el, outset) {
    const r = el.getBoundingClientRect(), box = [r.left - outset, r.top - outset, r.right + outset, r.bottom + outset], lost = [];
    if (box[0] < -0.5 || box[1] < -0.5 || box[2] > innerWidth + 0.5 || box[3] > innerHeight + 0.5) lost.push('viewport');
    for (let a = el.parentElement; a && a !== document.documentElement; a = a.parentElement) {
      const cs = getComputedStyle(a);
      if (cs.display === 'contents' || (cs.overflowX === 'visible' && cs.overflowY === 'visible')) continue;
      const ar = a.getBoundingClientRect(), x = ar.left + a.clientLeft, y = ar.top + a.clientTop;
      if (box[0] < x - 0.5 || box[1] < y - 0.5 || box[2] > x + a.clientWidth + 0.5 || box[3] > y + a.clientHeight + 0.5) lost.push(a.tagName + '.' + String(a.className).trim().split(/\\s+/).join('.'));
    }
    return lost;
  },
  // The 16:9 tile width for n tiles in w × h (gap 12), by brute force.
  best(n, w, h, gap) { let best = 0; for (let c = 1; c <= n; c++) { const r = Math.ceil(n / c); best = Math.max(best, Math.min((w - gap * (c - 1)) / c, (h - gap * (r - 1)) / r * 16 / 9)); } return best; },
  // How the Grid's tiles sit in the stage grid's content box.
  // The phone's chat column (the stage laid out as contents): the people's
  // grid sizes to its content, up to its budget (at most half the column,
  // the chat's feed keeping 200 px); that is its box.
  layout(grid) {
    const cs = getComputedStyle(grid), g = grid.getBoundingClientRect();
    const column = getComputedStyle(grid.closest('.voice-stage')).display === 'contents' ? grid.closest('.stage-split') : null;
    const box = { l: g.left + grid.clientLeft + parseFloat(cs.paddingLeft), t: g.top + grid.clientTop + parseFloat(cs.paddingTop), column: !!column };
    box.w = grid.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight);
    const budget = column ? parseFloat(grid.style.getPropertyValue('--grid-budget')) : NaN;
    box.h = (column ? budget : grid.clientHeight) - parseFloat(cs.paddingTop) - parseFloat(cs.paddingBottom);
    box.gridH = grid.getBoundingClientRect().height;
    if (column) { const feed = column.querySelector('.chat-panel #feed')?.getBoundingClientRect().height ?? 0; box.budget = [budget, column.clientHeight, Math.round(feed)]; box.budgetOk = budget > 0 && budget <= column.clientHeight * 0.5 + 1 && box.gridH <= budget + 1 && feed >= 199; }
    const tiles = [...grid.querySelectorAll(':scope > .media-tiles > .media-tile:not([hidden]), :scope > .voice-participants > :not(.empty)')].map(e => e.getBoundingClientRect());
    const xs = tiles.map(t => t.left), ys = tiles.map(t => t.top);
    const l = Math.min(...xs) - box.l, rgt = box.l + box.w - Math.max(...tiles.map(t => t.right)), top = Math.min(...ys) - box.t;
    // In the column the grid ends where its tiles do; elsewhere they are centred in it.
    const bot = column ? top : box.t + box.h - Math.max(...tiles.map(t => t.bottom));
    const rowTops = [...new Set(ys.map(Math.round))];
    const cols = Math.max(...rowTops.map(y => ys.filter(t => Math.round(t) === y).length)), rows = rowTops.length, gap = parseFloat(cs.columnGap) || 0;
    const w = tiles[0]?.width, hh = tiles[0]?.height;
    // A short last row is centred (W6).
    const lastTop = Math.max(...ys), lastRow = tiles.filter(t => Math.abs(t.top - lastTop) < 1);
    const lastL = Math.min(...lastRow.map(t => t.left)) - box.l, lastR = box.l + box.w - Math.max(...lastRow.map(t => t.right));
    return { n: tiles.length, fit: grid.dataset.fit || '', phone: document.body.dataset.layout === 'phone', box, w, h: hh, cols, rows, gap, l, r: rgt, top, bot, lastL, lastR,
      same: tiles.every(t => Math.abs(t.width - w) < 1 && Math.abs(t.height - hh) < 1), ratio: w / hh,
      blockW: cols * w + gap * (cols - 1), blockH: rows * hh + gap * (rows - 1), best: this.best(tiles.length, box.w, box.h, gap), scrolls: grid.scrollHeight > grid.clientHeight + 1 };
  },
};`;
function assertFilled(L, what) {
  const tag = what + ' ' + JSON.stringify(L);
  assert.ok(L.n > 0 && L.same && Math.abs(L.ratio - 16 / 9) < 0.03, 'equal 16:9 tiles: ' + tag);
  if (L.box.column) assert.ok(L.box.budgetOk, 'the phone column keeps the chat its room: ' + tag);
  assert.equal(L.fit, L.scrolls ? 'scroll' : 'fill', 'fit mode: ' + tag);
  assert.ok(Math.abs(L.l - L.r) <= 2, 'centred across: ' + tag);
  if (!L.scrolls) assert.ok(Math.abs(L.lastL - L.lastR) <= 2, 'the last row centred: ' + tag);
  if (L.fit === 'fill') {
    assert.ok(Math.abs(L.top - L.bot) <= 2 && L.top >= -0.5 && L.l >= -0.5, 'centred, inside: ' + tag);
    assert.ok(L.w >= L.best - 2, 'the largest 16:9 tile for the count: ' + tag);
    assert.ok(L.blockW >= L.box.w - 2 - L.w || L.blockH >= L.box.h - 2 - L.h, 'the block fills the stage one way: ' + tag);
    assert.ok(L.blockW >= L.box.w * 0.97 || L.blockH >= L.box.h * 0.97 || L.rows * L.cols > L.n, 'fills: ' + tag);
  } else assert.ok(L.w >= (L.phone ? 139 : 111), 'scrolling at the smallest tile: ' + tag);
}
async function setChat(b, open) {
  const now = await b.evaluate("document.querySelector('#voice-chat-toggle')?.getAttribute('aria-pressed') === 'true'");
  if (now !== open) await b.evaluate("document.querySelector('#voice-chat-toggle').click()");
  await until(b, `(document.querySelector('#voice-chat-toggle')?.getAttribute('aria-pressed') === 'true') === ${open}`);
  await sleep(250);
}
async function feedbackChecks(b) {
  const [W, H] = b.size;
  const phoneSize = W === 390;
  const theo = h.members.theo.member_id;
  const tile = `document.querySelector('.voice-stage .voice-participants > .voice-participant[data-member-id="${theo}"]')`;
  const inGrid = async () => {
    if (!await b.evaluate(q('#stage-view-switcher') + '.hidden')) {
      await click(b, '#stage-view-grid, #voice-layout');
      if (await b.evaluate("document.querySelector('#head-menu:popover-open')")) await b.evaluate("document.querySelector('#head-menu [role=menuitemradio]').click()");
    }
    await until(b, q('.voice-stage.is-grid-mode:not(.room-preview) .voice-participant'));
  };
  await check('FB1-rings', 'speaking rings are whole: Grid tile (chat closed and open), the room’s row, the Focus strip; phone people row', W, async () => {
    await fresh(b, 'grid');
    await b.evaluate(FB);
    await joinWith(b, 2);
    await until(b, listening);
    await inGrid();
    for (const open of [false, true]) {
      await setChat(b, open);
      await until(b, tile + '?.classList.contains("is-speaking")');
      await b.evaluate(tile + '.scrollIntoView({ block: "nearest" })');
      const r = await b.evaluate(`(() => { const t = ${tile}, ring = __fb.ring(t); return { ring, cuts: ring ? __fb.cuts(t, ring[0]) : null }; })()`);
      assert.ok(r.ring && r.cuts.length === 0, 'grid tile, chat ' + open + ': ' + JSON.stringify(r));
    }
    const row = await b.evaluate(`(() => { const a = document.querySelector('#voice-room-${room} .room-member[data-member-id="${theo}"].is-speaking .avatar'); if (!a || !a.checkVisibility()) return 'hidden'; const ring = __fb.ring(a); return { ring, cuts: ring ? __fb.cuts(a, ring[0]) : null }; })()`);
    if (row !== 'hidden') assert.ok(row.ring && row.cuts.length === 0, 'room row: ' + JSON.stringify(row));
    else assert.ok(phoneSize, 'the room row shows except on a phone');
    // Focus: Mara's stream with the people strip under it.
    await setChat(b, false);
    await watchMara(b);
    await click(b, '#stage-view-stream, #voice-layout');
    if (await b.evaluate("document.querySelector('#head-menu:popover-open')")) await b.evaluate("[...document.querySelectorAll('#head-menu [role=menuitemradio]')].pop().click()");
    await until(b, q('.voice-stage.is-stream-focus') + ' && ' + tile + '?.classList.contains("is-speaking")');
    const strip = await b.evaluate(`(() => { const t = ${tile}; const el = document.body.dataset.layout === 'phone' ? t.querySelector('.avatar') : t; const ring = __fb.ring(el); return { phone: document.body.dataset.layout, ring, cuts: ring ? __fb.cuts(el, ring[0]) : null }; })()`);
    assert.ok(strip.ring && strip.cuts.length === 0, 'strip: ' + JSON.stringify(strip));
    await leave(b);
  });
  await check('FB2-grid-fill', 'Grid fills the stage for 1–16 tiles (best 16:9 rows × columns, centred, a short last row too), chat closed and open; 9 and 16 fill 820 × 560 with the chat closed (W6); live tiles re-fit on resize and a count change', W, async () => {
    await fresh(b, 'grid');
    await b.evaluate(FB);
    await joinWith(b, 2);
    await until(b, listening);
    await inGrid();
    for (const open of [false, true]) {
      await setChat(b, open);
      // The live call: Jamie and the three bots.
      await until(b, "document.querySelectorAll('.voice-stage .voice-participants > .voice-participant').length >= 4");
      const contents = await b.evaluate("getComputedStyle(document.querySelector('.voice-stage')).display === 'contents'");
      assert.ok(!contents || (phoneSize && open), 'only the phone’s chat column lays the stage out as contents');
      // Settled: the fit follows the panel within a frame or two.
      await until(b, `(L => L.n >= 4 && L.same && L.fit && Math.abs(L.l - L.r) <= 2)(__fb.layout(document.querySelector('.voice-stage .voice-stage-grid')))`, 5000).catch(() => {});
      await sleep(200);
      assertFilled(await b.evaluate(`__fb.layout(document.querySelector('.voice-stage .voice-stage-grid'))`), 'live, chat ' + open);
      // 1–12 tiles in a copy of this stage, laid out by the same fitGrid.
      const sizes = await b.evaluate(`(async () => {
        const { RoomMedia } = await import('/client/room-media.mjs');
        const real = document.querySelector('.voice-stage'), copy = real.cloneNode(true);
        copy.id = 'fb-stage'; real.after(copy); real.style.display = 'none';
        try {
          const grid = copy.querySelector('.voice-stage-grid'), people = copy.querySelector('.voice-participants'), proto = people.querySelector('.voice-participant');
          copy.querySelector('.media-tiles').replaceChildren();
          const out = [];
          for (let n = 1; n <= 16; n++) {
            people.replaceChildren(...Array.from({ length: n }, () => { const t = proto.cloneNode(true); t.classList.remove('is-speaking'); return t; }));
            RoomMedia.prototype.fitGrid.call({ stageBody: grid, stage: copy, life: { signal: { aborted: false } } });
            out.push(__fb.layout(grid));
          }
          return out;
        } finally { copy.remove(); real.style.display = ''; }
      })()`);
      for (const L of sizes) assertFilled(L, L.n + ' tiles, chat ' + open);
      // rc.3 (W6): at 820 × 560 nine and sixteen people fill the stage.
      if (W === 820 && H === 560 && !open) for (const n of [9, 16]) assert.equal(sizes[n - 1].fit, 'fill', n + ' tiles at 820: ' + JSON.stringify(sizes[n - 1]));
      // Phone chat column: the dock growing (a row such as push to talk's
      // Hold to talk; mobile.mjs's targets sweep has the real one) shrinks
      // the column; the grid's budget follows and the chat keeps its room
      // (the stage's own box is pinned by the budget, so the column is what
      // has to be watched).
      if (open && phoneSize) {
        const sizesNow = `[parseFloat(document.querySelector('.voice-stage-grid').style.getPropertyValue('--grid-budget')), document.querySelector('.stage-split').clientHeight, Math.round(document.querySelector('.stage-split > .chat-panel #feed').getBoundingClientRect().height)]`;
        const [budget0, column0] = await b.evaluate(sizesNow);
        await b.evaluate(`(() => { const row = document.createElement('div'); row.id = 'fb-dock-row'; row.style.cssText = 'height:120px;flex:none'; document.getElementById('voice-dock').append(row); })()`);
        try {
          await until(b, `document.querySelector('.stage-split').clientHeight < ${column0} - 60`, 3000);
          await until(b, `parseFloat(document.querySelector('.voice-stage-grid').style.getPropertyValue('--grid-budget')) < ${budget0}`, 3000);
          await sleep(150);
          const [budget1, column1, chat1] = await b.evaluate(sizesNow);
          assert.ok(chat1 >= 199, `a taller dock: the chat's feed keeps 200 px (column ${column0} → ${column1}, budget ${budget0} → ${budget1}, chat ${chat1})`);
          assertFilled(await b.evaluate(`__fb.layout(document.querySelector('.voice-stage .voice-stage-grid'))`), 'a taller dock, chat open');
        } finally { await b.evaluate(`document.getElementById('fb-dock-row')?.remove()`); }
      }
    }
    await setChat(b, false);
    // Live resize: the window gets narrower, the tiles re-fit.
    const before = await b.evaluate(`__fb.layout(document.querySelector('.voice-stage .voice-stage-grid'))`);
    await b.send('Emulation.setDeviceMetricsOverride', { width: W - 60, height: H, deviceScaleFactor: 1, mobile: false });
    try {
      await until(b, `Math.abs(__fb.layout(document.querySelector('.voice-stage .voice-stage-grid')).box.w - ${before.box.w}) > 1`);
      await sleep(150);
      assertFilled(await b.evaluate(`__fb.layout(document.querySelector('.voice-stage .voice-stage-grid'))`), 'after a resize');
    } finally { await b.send('Emulation.setDeviceMetricsOverride', { width: W, height: H, deviceScaleFactor: 1, mobile: false }); }
    await sleep(200);
    // A count change: Mara's stream watched in Grid is one more tile.
    if (!phoneSize) {
      const n0 = (await b.evaluate(`__fb.layout(document.querySelector('.voice-stage .voice-stage-grid'))`)).n;
      await b.evaluate(`document.querySelector('.voice-participant[data-member-id="${h.members.mara.member_id}"] .tile-watch')?.click()`);
      await until(b, q(stream) + '?.videoWidth > 0');
      await inGrid();
      await until(b, `__fb.layout(document.querySelector('.voice-stage .voice-stage-grid')).n === ${n0 + 1}`);
      await sleep(150);
      assertFilled(await b.evaluate(`__fb.layout(document.querySelector('.voice-stage .voice-stage-grid'))`), 'with a watched stream');
    }
    await leave(b);
  });
  await check('FB3-speaking-hold', 'the ring comes at once and is held about 360 ms after speech stops, on the tile and the room’s row; quick pauses never blink it', W, async () => {
    // The import needs a loaded page: this check can be the first of a run.
    await fresh(b);
    const unit = await b.evaluate(`(async () => {
      const { SpeakingHold, SPEAKING_HANGOVER_MS } = await import('/client/room-media.mjs');
      let woke = 0; const s = new SpeakingHold(() => woke++);
      const on = s.shown(1, true, 0), held = s.shown(1, false, 100), still = s.shown(1, false, 100 + SPEAKING_HANGOVER_MS - 10), gone = s.shown(1, false, 100 + SPEAKING_HANGOVER_MS + 1);
      // Speech with 150 ms pauses for 2 s: shown the whole time.
      const t = new SpeakingHold(); let blink = 0;
      for (let ms = 0; ms <= 2000; ms += 50) if (!t.shown(2, Math.floor(ms / 150) % 2 === 0, ms)) blink++;
      await new Promise(r => setTimeout(r, SPEAKING_HANGOVER_MS + 60));
      s.clear(); t.clear();
      return { hang: SPEAKING_HANGOVER_MS, on, held, still, gone, blink, woke };
    })()`);
    assert.ok(unit.hang >= 300 && unit.hang <= 400 && unit.on && unit.held && unit.still && !unit.gone && unit.blink === 0 && unit.woke >= 1, JSON.stringify(unit));
    // The room's preview (not joined, so no audio of our own here: the
    // host's word alone drives the ring) and the room's row.
    await fresh(b, 'grid');
    await openRoom(b);
    await until(b, tile + '?.classList.contains("is-speaking")');
    // Sample the host's word (data-preview-speaking) and the ring on Theo's
    // tile and room row every few ms (a redraw may replace the elements).
    await b.evaluate(`(() => { window.__hold = []; const t0 = performance.now(), last = {};
      window.__holdTimer = setInterval(() => {
        for (const [where, sel] of [['tile', '.voice-stage .voice-participants > .voice-participant[data-member-id="${theo}"]'], ['row', '#voice-room-${room} .room-member[data-member-id="${theo}"]']]) {
          const el = document.querySelector(sel); if (!el) continue;
          const now = [el.dataset.previewSpeaking, el.classList.contains('is-speaking')];
          if (String(now) !== String(last[where])) { last[where] = now; window.__hold.push([where, ...now, performance.now() - t0]); }
        }
      }, 5); })()`);
    h.voiceScene = null;
    await until(b, `!${tile}?.classList.contains('is-speaking')`, 15000);
    await sleep(100);
    const log = await b.evaluate('clearInterval(window.__holdTimer), window.__hold');
    for (const where of phoneSize ? ['tile'] : ['tile', 'row']) {
      const word = log.find(([w, v]) => w === where && v === 'false');
      const off = log.find(([w, , ring]) => w === where && ring === false);
      assert.ok(word && off && off[3] - word[3] >= 300 && off[3] - word[3] <= 700, where + ' hangover ' + JSON.stringify(log));
      assert.ok(log.filter(([w, , ring]) => w === where && ring === false).length === 1, where + ' never blinks back: ' + JSON.stringify(log));
    }
    h.voiceScene = 'grid';
    await until(b, `${tile}?.classList.contains('is-speaking')`, 15000);
  });
}

try {
  assert.ok(squad, 'missing Squad up in ' + Object.keys(h.channels));
  for (const [W, H] of [[1440, 900], [820, 560], [390, 844]]) {
    if (sizeFilter && !sizeFilter.includes(W)) continue;
    const b = await page(W, H);
    try {
      if (W === 390) await phone(b);
      else await desktop(b);
      await check('no-page-errors', 'no page errors', W, async () => assert.deepEqual(b.pageErrors, [], JSON.stringify(b.pageErrors).slice(0, 600)));
    } finally { await b.close(); }
  }
  // Owner feedback round 1: rings, Grid fill and the speaking hold at the
  // owner's window sizes (1240 × 800 is the Windows app's default).
  if (!only || only.some((id) => id.startsWith('FB'))) {
    for (const [W, H] of [[1440, 900], [1240, 800], [820, 560], [390, 844]]) {
      if (sizeFilter && !sizeFilter.includes(W)) continue;
      const b = await page(W, H);
      try {
        await feedbackChecks(b);
        await check('FB-no-page-errors', 'no page errors', W, async () => assert.deepEqual(b.pageErrors, [], JSON.stringify(b.pageErrors).slice(0, 600)));
      } finally { await b.close(); }
    }
  }
  if (!only || only.includes('stock')) {
    const stock = await startDevUi({ port: 0, seed: 'empty', voice: false, sessionFile: false, log: () => {}, env: { NOISE_VOICE_PREVIEW: '0', NOISE_STREAMING_V1: '0' } });
    try {
      const b = await launchBrowser({ label: 'vstock', disableGpu: true });
      try {
        await b.send('Page.addScriptToEvaluateOnNewDocument', { source: "window.previewCalls=0;const f0=window.fetch;window.fetch=function(u,o){if(o?.body?.includes?.('voice_preview')) previewCalls++;return f0.call(this,u,o)}" });
        await check('stock', 'unchanged host: join listen-only and leave, zero preview RPCs and zero page errors', 1280, async () => {
          await b.navigate(stock.signInUrl());
          await until(b, q(roomBtn(stock.channels.voice)) + ' && !' + q(roomBtn(stock.channels.voice)) + '.disabled');
          await click(b, roomBtn(stock.channels.voice));
          await click(b, option(2));
          await until(b, listening);
          await b.evaluate(q('.dock-leave') + '.click()');
          assert.equal(await b.evaluate('previewCalls'), 0);
          assert.deepEqual(b.pageErrors, []);
        });
      } finally { await b.close(); }
    } finally { await stock.close(); }
  }
} finally { await h.close(); }
const failed = results.filter((r) => !r.ok);
const skipped = results.filter((r) => r.skipped).length;
const ran = results.length - skipped;
console.log(ran - failed.length + '/' + ran + ' voice checks passed' +
  (skipped ? ' (' + skipped + ' fixture-only checks skipped against the real host)' : ''));
if (failed.length) { console.log('FAILED: ' + failed.map((r) => r.id + '@' + r.size).join(', ')); process.exitCode = 1; }
