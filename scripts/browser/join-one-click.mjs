// W238: one-click voice join, compact first-time card (desktop + phone),
// room right-click menu order, all entry points and edge cases.
import assert from 'node:assert/strict';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { launchBrowser } from './cdp.mjs';
import { click, poller, q, wait } from './util.mjs';

const { waitFor } = poller(50, 20000);
const arg = process.argv.indexOf('--binary');
installCleanup();
const h = await startDevUi({
  port: 0, seed: 'demo', preview: 'host', voice: true, sessionFile: false,
  binary: arg > 0 ? process.argv[arg + 1] : undefined, log: () => {},
});

const HOOKS = `
  window.__captures = 0;
  window.__captureIds = [];
  window.__tracks = [];
  window.__denyMic = false;
  window.__holdMic = null;
  window.__refuseClaim = false;
  window.__devices = [
    { kind: 'audioinput', deviceId: 'default', label: 'Default - Yeti microphone', groupId: 'g-yeti' },
    { kind: 'audioinput', deviceId: 'yeti-mic', label: 'Yeti microphone', groupId: 'g-yeti' },
    { kind: 'audiooutput', deviceId: 'default', label: 'Default - Headphones', groupId: 'g-out' },
    { kind: 'audiooutput', deviceId: 'headphones', label: 'Headphones', groupId: 'g-out' },
  ];
  const makeStream = (id) => {
    const ctx = new AudioContext(), osc = ctx.createOscillator(), dest = ctx.createMediaStreamDestination();
    osc.connect(dest); osc.start(); ctx.resume();
    const track = dest.stream.getAudioTracks()[0];
    // A real track names the device it was opened on.
    if (id) { const settings = track.getSettings.bind(track); track.getSettings = () => ({ ...settings(), deviceId: id }); }
    window.__tracks.push(track);
    return dest.stream;
  };
  Object.defineProperty(navigator.mediaDevices, 'enumerateDevices', {
    configurable: true, value: async () => window.__devices,
  });
  Object.defineProperty(navigator.mediaDevices, 'getUserMedia', {
    configurable: true,
    value: async (constraints) => {
      window.__captures++;
      window.__captureIds.push(constraints?.audio?.deviceId?.exact ?? '');
      if (window.__holdMic) {
        await new Promise((resolve) => { window.__releaseMic = resolve; });
      }
      if (window.__denyMic) throw new DOMException('Denied', 'NotAllowedError');
      return makeStream(constraints?.audio?.deviceId?.exact);
    },
  });
  const fetch0 = window.fetch.bind(window);
  window.fetch = async (u, o) => {
    if (window.__refuseClaim && typeof o?.body === 'string' && o.body.includes('"online_members"') && o.body.includes('"voice_channel":')) {
      const parsed = JSON.parse(o.body);
      if (parsed.request?.command?.voice_channel != null) {
        return new Response(JSON.stringify({ ok: true, result: { members: [], voice_id: null, superseded: true } }), { status: 200, headers: { 'content-type': 'application/json' } });
      }
    }
    return fetch0(u, o);
  };
`;

const browsers = [];
async function openPage(label, width = 1280, height = 800, mobile = false) {
  const b = await launchBrowser({ label, disableGpu: true, profileRoot: h.profiles });
  browsers.push(b);
  await b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
  if (mobile) await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: HOOKS });
  await b.navigate(h.signInUrl('jamie'));
  const loungeBtn = `#voice-room-${h.channels.lounge} [data-action=join-voice]`;
  await waitFor(b, 'signed in', `!!document.querySelector(${JSON.stringify(loungeBtn)}) && !document.querySelector(${JSON.stringify(loungeBtn)}).disabled`);
  return b;
}

const loungeBtn = `#voice-room-${h.channels.lounge} [data-action=join-voice]`;
const squadBtn = `#voice-room-${h.channels.squad} [data-action=join-voice]`;
const connected = "document.querySelector('.media-call')?.textContent.includes('Voice connected')";
const listening = "document.querySelector('.media-call')?.textContent.includes('Listening only')";
const noCall = "!document.querySelector('.media-call')?.textContent.includes('Voice connected') && !document.querySelector('.media-call')?.textContent.includes('Listening only') && !document.querySelector('.media-call')?.textContent.includes('Connecting')";

async function leaveCall(b) {
  await b.evaluate("document.querySelector('.dock-leave, [data-action=dock-leave], [data-action=leave-voice]')?.click()");
  await waitFor(b, 'left call', noCall);
}

try {
  const b = await openPage('w238-desktop');

  // 1. Right-click room menu order (matches 1-join.png)
  await b.evaluate(`(() => {
    const el = document.querySelector(${JSON.stringify(loungeBtn)});
    const r = el.getBoundingClientRect();
    el.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: r.left + 60, clientY: r.top + 12 }));
  })()`);
  await waitFor(b, 'room menu open', "document.querySelector('#notify-menu')?.matches(':popover-open')");
  const menuInfo = await b.evaluate(`(() => {
    const m = document.querySelector('#notify-menu');
    return {
      heading: m.querySelector('strong')?.textContent,
      items: [...m.querySelectorAll('button.menu-item')].map(x => x.textContent.trim()),
    };
  })()`);
  assert.equal(menuInfo.heading, 'Lounge', 'voice room menu heading has no #');
  assert.deepEqual(menuInfo.items.slice(0, 6), ['Join with mic', 'Join listening only', 'Show without joining', 'Invite', 'Mute', 'Copy link'], JSON.stringify(menuInfo));
  assert.ok(menuInfo.items.slice(6).join('|').includes('Edit channel…') && menuInfo.items.at(-1) === 'Delete channel', JSON.stringify(menuInfo));

  // Show without joining shows room, does NOT join or pop first-time card
  await click(b, '#notify-menu [data-key=show]');
  await waitFor(b, 'showing Lounge without joining', "document.querySelector('#channel-name').textContent === 'Lounge' && !!document.querySelector('[data-action=show-join]')");
  assert.equal(await b.evaluate('!!document.querySelector(".join-prompt")'), false, 'Show without joining does not open card');
  assert.equal(await b.evaluate('window.__captures'), 0, 'Show without joining does not capture mic');

  // Alt+Up / Alt+Down only show a room, never join
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  await waitFor(b, 'on general', "document.querySelector('#channel-name').textContent === 'general'");
  for (let i = 0; i < 6; i++) {
    await b.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'ArrowDown', code: 'ArrowDown', windowsVirtualKeyCode: 40, modifiers: 1 });
    await b.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'ArrowDown', code: 'ArrowDown', windowsVirtualKeyCode: 40, modifiers: 1 });
    await wait(60);
    if (await b.evaluate("document.querySelector('#channel-name').textContent === 'Lounge'")) break;
  }
  assert.equal(await b.evaluate('window.__captures'), 0, 'Alt+Down only shows room, zero capture');
  assert.equal(await b.evaluate(noCall), true, 'Alt+Down never starts a call');
  console.log('ok  room menu order, Show without joining, Alt+Down show-only');

  // 2. First join per device: small card with Join with mic, Listen only, Check devices, ×
  await click(b, loungeBtn);
  await waitFor(b, 'first-time card', "!!document.querySelector('.join-prompt.join-first')");
  const card = await b.evaluate(`(() => {
    const p = document.querySelector('.join-prompt.join-first');
    return {
      title: p.querySelector('h3')?.textContent.trim(),
      close: p.querySelector('[data-action=close-join]')?.getAttribute('aria-label'),
      mic: p.querySelector('[data-action=confirm-voice]')?.textContent.trim(),
      listen: p.querySelector('[data-action=listen-only]')?.textContent.trim(),
      check: p.querySelector('[data-action=check-devices]')?.textContent.trim(),
      radios: p.querySelectorAll('[role=radio]').length,
      remember: p.querySelectorAll('input[type=checkbox]').length,
      focused: document.activeElement?.dataset.action,
      width: Math.round(p.getBoundingClientRect().width),
    };
  })()`);
  assert.deepEqual(card, { title: 'Join Lounge', close: 'Close', mic: 'Join with mic', listen: 'Listen only', check: 'Check devices', radios: 0, remember: 0, focused: 'confirm-voice', width: 320 });
  // Close with × -> no call, no capture
  await click(b, '.join-prompt [data-action=close-join]');
  await waitFor(b, 'card closed', "!document.querySelector('.join-prompt')");
  assert.equal(await b.evaluate('window.__captures'), 0);

  // Double-click on first join still opens only one card, no capture
  await b.evaluate(`document.querySelector(${JSON.stringify(loungeBtn)}).click(); document.querySelector(${JSON.stringify(loungeBtn)}).click();`);
  await waitFor(b, 'card opened once', "document.querySelectorAll('.join-prompt.join-first').length === 1");
  assert.equal(await b.evaluate('window.__captures'), 0);

  // Choose Join with mic -> joins and saves choice
  await click(b, '.join-prompt [data-action=confirm-voice]');
  await waitFor(b, 'connected with mic', connected);
  assert.equal(await b.evaluate("localStorage.getItem('noise.voice.join.v1')"), 'mic');
  assert.equal(await b.evaluate('window.__captures'), 1);

  // 3. Already in this room -> clicking again does not re-join or re-capture
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  await waitFor(b, 'on general', "document.querySelector('#channel-name').textContent === 'general'");
  await click(b, loungeBtn);
  await waitFor(b, 'back on Lounge', "document.querySelector('#channel-name').textContent === 'Lounge'");
  assert.equal(await b.evaluate('window.__captures'), 1, 'already in this room: no extra capture');

  // 4. Moving between rooms keeps mic, mute and deafen state
  await click(b, '[data-action=dock-mute]');
  await waitFor(b, 'muted in Lounge', "document.querySelector('[data-action=dock-mute]')?.getAttribute('aria-pressed') === 'true'");
  await click(b, squadBtn);
  await waitFor(b, 'moved to Squad up', "document.querySelector('#channel-name').textContent === 'Squad up' && " + connected);
  assert.equal(await b.evaluate("document.querySelector('[data-action=dock-mute]')?.getAttribute('aria-pressed')"), 'true', 'moving rooms preserves mute');
  await click(b, '[data-action=dock-deafen]');
  await waitFor(b, 'deafened in Squad up', "document.querySelector('[data-action=dock-deafen]')?.getAttribute('aria-pressed') === 'true'");
  await click(b, loungeBtn);
  await waitFor(b, 'moved back to Lounge', "document.querySelector('#channel-name').textContent === 'Lounge' && " + connected);
  assert.equal(await b.evaluate("document.querySelector('[data-action=dock-deafen]')?.getAttribute('aria-pressed')"), 'true', 'moving rooms preserves deafen');
  await click(b, '[data-action=dock-deafen]');
  await click(b, '[data-action=dock-mute]');
  await leaveCall(b);

  // 5. Later join uses saved choice in ONE CLICK (and double-click deduplicates)
  const beforeCaps = await b.evaluate('window.__captures');
  await b.evaluate(`document.querySelector(${JSON.stringify(squadBtn)}).click(); document.querySelector(${JSON.stringify(squadBtn)}).click();`);
  await waitFor(b, 'one-click joined Squad up', connected);
  assert.equal(await b.evaluate('!!document.querySelector(".join-prompt")'), false, 'no first-time card on second join');
  assert.equal(await b.evaluate('window.__captures'), beforeCaps + 1, 'double click starts only one capture');
  await leaveCall(b);

  // 6. Right-click -> Join listening only updates last choice; moving keeps Listen only
  await b.evaluate(`(() => {
    const el = document.querySelector(${JSON.stringify(loungeBtn)});
    const r = el.getBoundingClientRect();
    el.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: r.left + 60, clientY: r.top + 12 }));
  })()`);
  await waitFor(b, 'menu open', "document.querySelector('#notify-menu')?.matches(':popover-open')");
  await click(b, '#notify-menu [data-key=join-listen]');
  await waitFor(b, 'joined listening only', listening);
  assert.equal(await b.evaluate("localStorage.getItem('noise.voice.join.v1')"), 'listen');
  // Moving rooms while listening keeps Listen only
  await click(b, squadBtn);
  await waitFor(b, 'moved to Squad up listening', "document.querySelector('#channel-name').textContent === 'Squad up' && " + listening);
  await leaveCall(b);

  // 7. /join slash command joins at once with last choice
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  await waitFor(b, 'general', "document.querySelector('#channel-name').textContent === 'general'");
  await b.evaluate("localStorage.setItem('noise.voice.join.v1', 'mic')");
  await b.evaluate(`(() => { const m = document.querySelector('#message'); m.value = '/join Squad up'; m.dispatchEvent(new Event('input', { bubbles: true })); m.form.requestSubmit(); })()`);
  await waitFor(b, '/join connected', "document.querySelector('#channel-name').textContent === 'Squad up' && " + connected);
  await leaveCall(b);
  console.log('ok  first-time card, one-click join, room move state, double-click, /join');

  // 8. Blocked mic -> joins as Listen only and says so
  await b.evaluate('window.__denyMic = true');
  await click(b, squadBtn);
  await waitFor(b, 'blocked mic fell back to listen only', listening + " && document.body.textContent.includes('Microphone')");
  await b.evaluate('window.__denyMic = false');
  await leaveCall(b);

  // 9. Mic lost -> transitions to Listen only
  await click(b, squadBtn);
  await waitFor(b, 'connected before mic loss', connected);
  await b.evaluate('window.__tracks.at(-1).stop(); window.__tracks.at(-1).dispatchEvent(new Event("ended"));');
  await waitFor(b, 'mic lost -> listen only', listening);
  await leaveCall(b);

  // 10. Slow connection + cancel while connecting stops late mic track
  const capsBeforeSlow = await b.evaluate('window.__captures');
  await b.evaluate('window.__holdMic = true');
  await click(b, squadBtn);
  await waitFor(b, 'connecting bar and Leave visible immediately', "document.querySelector('.media-call')?.textContent.includes('Connecting') && !!document.querySelector('.dock-leave, [data-action=leave-voice]')");
  await click(b, '.dock-leave');
  await waitFor(b, 'cancelled while connecting', noCall);
  await b.evaluate('window.__holdMic = false; window.__releaseMic?.();');
  await wait(250);
  assert.equal(await b.evaluate('window.__captures'), capsBeforeSlow + 1);
  assert.equal(await b.evaluate('window.__tracks.at(-1)?.readyState'), 'ended', 'late mic track stopped on cancel');
  assert.equal(await b.evaluate(noCall), true, 'stays out of call after cancel');

  // 11. Hidden page never captures mic
  const capsBeforeHidden = await b.evaluate('window.__captures');
  await b.evaluate("Object.defineProperty(document, 'hidden', { configurable: true, value: true });");
  await click(b, squadBtn);
  await waitFor(b, 'hidden page did not open mic', listening);
  // The bar reads "Listening only" while the claim is still out; this line is
  // only said once the call is connected, when the shortcut can act.
  await waitFor(b, 'listening call connected', "document.querySelector('.voice-announcer').textContent === 'Open Noise to turn on your microphone.'");
  assert.equal(await b.evaluate('window.__captures'), capsBeforeHidden, 'hidden browser page never calls getUserMedia');
  // The app's own mute shortcut works behind a game (V22): it turns the mic on.
  await b.evaluate("window.dispatchEvent(new CustomEvent('noise-desktop-action', { detail: 'toggle-mute' }))");
  await waitFor(b, 'native shortcut turned on the mic while hidden', connected);
  assert.equal(await b.evaluate('window.__captures'), capsBeforeHidden + 1);
  await b.evaluate("delete document.hidden;");
  await leaveCall(b);

  // 11b. An address with a room invite shows the room. It never joins by itself.
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  const capsBeforeAddress = await b.evaluate('window.__captures');
  const roomInvite = (await h.invite('jamie', { maxUses: 3 })).invite;
  await b.evaluate(`location.hash = ${JSON.stringify('#' + h.pin + '.' + roomInvite + '~' + h.channels.squad)}`);
  await waitFor(b, 'the invited room is shown', "document.querySelector('#channel-name').textContent !== 'general' && !!document.querySelector('[data-action=show-join]')");
  await wait(600);
  assert.equal(await b.evaluate(noCall), true, 'an address never joins a call');
  assert.equal(await b.evaluate('window.__captures'), capsBeforeAddress, 'an address never turns on a mic');

  // 12. Full room / refused claim ends cleanly
  await b.evaluate('window.__refuseClaim = true');
  await click(b, squadBtn);
  await wait(600);
  await waitFor(b, 'refused claim leaves no stuck call', noCall);
  await b.evaluate('window.__refuseClaim = false');

  // 13. Missing saved mic (W135) stops and asks
  await b.evaluate(`localStorage.setItem('noise.web.media.v1', JSON.stringify({ inputId: 'gone-mic' }));`);
  await b.navigate(h.signInUrl('jamie'));
  await waitFor(b, 'reloaded with missing mic', `!!document.querySelector(${JSON.stringify(squadBtn)}) && !document.querySelector(${JSON.stringify(squadBtn)}).disabled`);
  await click(b, squadBtn);
  await waitFor(b, 'W135 missing mic prompt', "!!document.querySelector('.join-missing') && document.querySelector('.join-prompt').textContent.includes('Saved microphone unavailable')");
  assert.equal(await b.evaluate('window.__captures'), 0, 'missing saved mic never silently captures');

  // 13b. A mic chosen for this call only stays on when moving to another room.
  const lastMic = 'window.__captureIds.at(-1)';
  const movedTo = (name) => `document.querySelector('#channel-name').textContent === '${name}' && ` + connected;
  await click(b, '.join-prompt [data-action=confirm-voice]');
  await waitFor(b, 'joined with the replacement mic', connected);
  assert.equal(await b.evaluate(lastMic), 'yeti-mic');
  await click(b, loungeBtn);
  await waitFor(b, 'moved with the mic chosen for this call', movedTo('Lounge'));
  await waitFor(b, 'mic requested again after the move', 'window.__captures === 2');
  assert.equal(await b.evaluate(lastMic), 'yeti-mic', 'the move keeps the call mic');
  assert.equal(await b.evaluate('!!document.querySelector(".join-prompt")'), false, 'the move does not ask again');
  assert.equal(await b.evaluate("JSON.parse(localStorage.getItem('noise.web.media.v1')).inputId"), 'gone-mic', 'the choice is not saved');

  // W135 still holds on a move: the call's mic is gone too, so stop and ask.
  await b.evaluate("window.__allDevices = window.__devices; window.__devices = window.__devices.filter(d => d.kind === 'audiooutput');");
  await click(b, squadBtn);
  await waitFor(b, 'a move with the mic gone asks', "!!document.querySelector('.join-missing')");
  await wait(400);
  assert.equal(await b.evaluate('window.__captures'), 2, 'a move never opens another mic instead');
  await click(b, '.join-missing button:first-child');
  await waitFor(b, 'question cancelled', "!document.querySelector('.join-prompt')");
  await b.evaluate('window.__devices = window.__allDevices');
  await leaveCall(b);

  // The choice was for that call only: the next join asks again.
  await click(b, squadBtn);
  await waitFor(b, 'next join asks again', "!!document.querySelector('.join-missing')");
  assert.equal(await b.evaluate('window.__captures'), 2);
  await b.evaluate("localStorage.removeItem('noise.web.media.v1'); localStorage.removeItem('noise.voice.join.v1');");
  console.log('ok  a mic chosen for the call moves with it; a missing mic still stops and asks');
  console.log('ok  blocked mic, mic lost, slow cancel, hidden page, refused claim, W135 missing mic');

  // 14. Legacy saved choice skips first-time card
  const legacy = await openPage('w238-legacy');
  await legacy.evaluate("localStorage.setItem('noise.web.media.v1', JSON.stringify({ joinMode: 'listen' }))");
  await click(legacy, squadBtn);
  await waitFor(legacy, 'legacy saved listen joined at once', listening);
  assert.equal(await legacy.evaluate('!!document.querySelector(".join-prompt")'), false, 'legacy saved choice never sees card');
  await leaveCall(legacy);
  console.log('ok  legacy saved choice skips first-time card');

  // 15. Unit checks for moderator mute, no permission, room deleted, reconnect, sleep
  const unit = await b.evaluate(`import('/client/room-media.mjs').then(async ({ RoomMedia }) => {
    const noop = () => {};
    let captures = 0;
    const makeRm = () => Object.assign(Object.create(RoomMedia.prototype), {
      rooms: new Map([[1, { channel: 1, name: 'Lounge', tracks: [], occupants: [], members: new Map(), serverMuted: [], controls: document.createElement('div') }]]),
      stage: document.createElement('div'),
      joinArea: document.createElement('div'),
      viewerBar: { hidden: true },
      notice: document.createElement('span'),
      voiceBar: null, callDock: null,
      preferences: {},
      life: new AbortController(),
      watching: new Map(),
      speakingMembers: new Set(),
      memberPipes: new Map(),
      outputs: document.createElement('div'),
      choiceKey: () => 'test.k',
      drawStage: noop, redraw: noop, drawRejoinBar: noop, drawIssue: noop,
      drawCall: noop, cue: noop, announce: noop, publishMuteState: noop,
      reportDesktopVoice: noop, syncAudioSession: noop, stopSpeakingMonitor: noop,
      restoreCallOutput: noop, replaceVoiceBar: noop, syncMics: noop, connectedSound: noop,
      requestMic: async () => { captures++; return { getAudioTracks: () => [{ readyState: 'live', enabled: true, getSettings: () => ({}), stop: noop }], getTracks: () => [{ stop: noop }] }; },
    });
    // Moderator mute: zero capture, joins listen only
    const rmMod = makeRm();
    rmMod.serverMuted = () => true;
    rmMod.onMicFeedback = msg => { rmMod.fb = msg; };
    await rmMod.beginCall(1, 'mic');
    const modRes = { captures, listening: !!rmMod.call?.listening, fb: rmMod.fb };

    // Behind a game: a new join stays off, a moderator's move keeps the mic,
    // and minimising while a clicked join is still connecting does too.
    const hide = on => { if (on) Object.defineProperty(document, 'hidden', { configurable: true, value: true }); else delete document.hidden; };
    const hiddenRes = {};
    for (const [name, options, late] of [['join', {}, false], ['move', { followingMove: true }, false], ['late', {}, true]]) {
      const rm = makeRm();
      const before = captures;
      let accepted = false; // The page's guards passed; no real audio here.
      rm.monitorMic = () => { accepted = true; throw Error('stop here'); };
      if (late) { const open = rm.requestMic; rm.requestMic = async () => { hide(true); return open(); }; }
      else hide(true);
      rm.beginCall(1, 'mic', null, options);
      await new Promise(done => setTimeout(done, 50));
      hide(false);
      hiddenRes[name] = [captures - before, accepted];
    }

    // No permission: blocked card, no call
    const rmPerm = makeRm();
    rmPerm.joinBlocked = () => 'You don’t have permission to connect to this voice channel.';
    const permOk = await rmPerm.joinExplicit(1);
    const permRes = { permOk, call: !!rmPerm.call, blocked: !!rmPerm.joinArea.querySelector('.is-blocked') };

    // Room deleted: ends call and clears prompt
    const rmDel = makeRm();
    rmDel.showJoin(1);
    const hadPrompt = !!rmDel.prompt;
    rmDel.removeRoom(1);
    const delRes = { hadPrompt, promptAfter: !!rmDel.prompt };

    // Reconnect while muted / listening never turns on more than was on
    const rmRec = makeRm();
    rmRec.call = { channel: 1, name: 'Lounge', listening: true, muted: true, connected: true, net: 'retry', listeners: new Map(), life: new AbortController(), settled: { done: noop } };
    let published = false;
    rmRec.publish = () => { published = true; };
    rmRec.store = { host: async () => ({ tracks: [], members: [] }) };
    rmRec.reconnect(rmRec.call);
    const recRes = { published, listening: rmRec.call.listening, muted: rmRec.call.muted };

    return { modRes, hiddenRes, permRes, delRes, recRes };
  })`);
  assert.deepEqual(unit.hiddenRes, { join: [0, false], move: [1, true], late: [1, true] });
  assert.deepEqual(unit.modRes, { captures: 0, listening: true, fb: 'Muted by a moderator. Mic stays off.' });
  assert.deepEqual(unit.permRes, { permOk: false, call: false, blocked: true });
  assert.deepEqual(unit.delRes, { hadPrompt: true, promptAfter: false });
  assert.deepEqual(unit.recRes, { published: false, listening: true, muted: true });
  console.log('ok  moderator mute, no permission, room deleted, reconnect');

  // 16. Phone 340×600 and 390×844: first-time card docks above chat, unclipped, 44px targets
  for (const [w, hgt] of [[340, 600], [390, 844]]) {
    const p = await openPage(`w238-phone-${w}`, w, hgt, true);
    await click(p, '#nav-toggle');
    await waitFor(p, 'drawer open', "document.querySelector('#channels')?.checkVisibility()");
    await click(p, loungeBtn);
    await waitFor(p, `phone ${w}x${hgt} first-time card`, "!!document.querySelector('.join-prompt.join-first')");
    const geom = await p.evaluate(`(() => {
      const card = document.querySelector('.join-prompt.join-first');
      const r = card.getBoundingClientRect();
      const btns = [...card.querySelectorAll('button')].map(b => {
        const br = b.getBoundingClientRect();
        const mid = document.elementFromPoint(br.left + br.width / 2, br.top + br.height / 2);
        return { action: b.dataset.action, w: Math.round(br.width), h: Math.round(br.height), top: Math.round(br.top), bottom: Math.round(br.bottom), hit: b.contains(mid) };
      });
      return { top: Math.round(r.top), bottom: Math.round(r.bottom), left: Math.round(r.left), right: Math.round(r.right), vw: innerWidth, vh: innerHeight, btns };
    })()`);
    assert.ok(geom.top >= 52 && geom.bottom <= geom.vh + 1 && geom.left >= -1 && geom.right <= geom.vw + 1, `phone ${w}x${hgt} card inside viewport: ${JSON.stringify(geom)}`);
    for (const btn of geom.btns) {
      assert.ok(btn.h >= 44 && btn.w >= 44 && btn.hit, `phone ${w}x${hgt} target ${btn.action} reachable and >=44px: ${JSON.stringify(btn)}`);
    }
    await click(p, '.join-prompt [data-action=listen-only]');
    await waitFor(p, `phone ${w}x${hgt} joined listen`, listening);
    await leaveCall(p);
    console.log(`ok  phone ${w}x${hgt} first-time bottom sheet unclipped & 44px targets`);
  }

  console.log('\nPASS join-one-click (W238): all entry points, phone sheet and edge cases verified');
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  await h.close();
}
