// Phone layout (UX work package 13; mockup screen `mobile`). Below 700 px
// (body[data-layout=phone], set by shell.js) the call lives in one place at
// a time:
//   vpill  keyboard closed: a pill above the composer (room, people, ping,
//          44 px mute and leave); tapping it opens the call screen
//   hchip  keyboard open: a chip in the header; tapping it closes the
//          keyboard, then opens the call screen
//   mctl   on the call screen: the call controls in one 52 × 48 row at thumb
//          height (WP7's stage dock); watching without being in voice, its
//          viewer bar (Join voice… and Stop watching)
//   mvid   the stream 16:9 on top (WP7's picture, with its 44 px volume and
//          fullscreen buttons), people and the room's chat below; the
//          fullscreen button (or turning the phone) fills the screen, and
//          two streams upright are a pager
//   kb     the composer stays above the on-screen keyboard (VisualViewport;
//          the viewport also asks for interactive-widget=resizes-content) and
//          its chips fold into + so the text field keeps its width
//   mhdr   a media session, so the lock screen can mute and leave where the
//          browser allows; a call the browser ended in the background is
//          named on return, with Rejoin
// app.mjs calls syncMobile() whenever the call, the channel or the ping
// changes (from drawStatusline). Everything here acts through RoomMedia's own
// methods, so each action has the side effects it has on the desktop.
import { icon, setIcon } from './icons.mjs';
import { elIf as element } from './dom.mjs';

const $ = (id) => document.getElementById(id);
const body = document.body;
const root = document.documentElement;
const desktopApp = !!window.__noiseDesktop;
const isPhone = () => body.dataset.layout === 'phone';
const touch = () => matchMedia('(pointer: coarse)').matches || navigator.maxTouchPoints > 0;

// Home-screen launches can report either signal. Keep normal tab zoom
// available, including when a standalone window moves to a wider layout.
const standalone = matchMedia('(display-mode: standalone)');
function syncHomeScreen() {
  const installed = !desktopApp && isPhone() && (navigator.standalone || standalone.matches);
  root.toggleAttribute('data-phone-app', installed);
}
syncHomeScreen();
standalone.addEventListener('change', syncHomeScreen);
window.addEventListener('noise:layout', syncHomeScreen);
// WebKit also exposes its own page gesture independent of touch-action.
document.addEventListener('gesturestart', (event) => {
  if (root.hasAttribute('data-phone-app')) event.preventDefault();
}, { capture: true, passive: false });

let current = { media: null, channel: null, server: '' };
let lastText = null; // the last text channel opened: { id, name }

function iconButton(id, className, label, symbol) {
  const b = element('button', className);
  b.type = 'button';
  if (id) b.id = id;
  b.setAttribute('aria-label', label);
  b.title = label;
  b.append(icon(symbol));
  return b;
}
function bars() {
  const b = element('span', 'bars');
  b.setAttribute('aria-hidden', 'true');
  b.append(element('i'), element('i'), element('i'), element('i'));
  return b;
}
const setText = (el, text) => { if (el && el.textContent !== text) el.textContent = text; };
const setLabel = (el, text) => { if (el.getAttribute('aria-label') !== text) { el.setAttribute('aria-label', text); el.title = text; } };

// ----------------------------------------------------------- call state
function people(media, channel) {
  const room = media?.rooms?.get(channel);
  const set = new Set(room?.occupants || []);
  if (media?.call?.channel === channel && media.call.connected) set.add(media.memberId);
  return set.size;
}
function callInfo(media) {
  const call = media?.call;
  if (!call) return null;
  const count = people(media, call.channel);
  const status = !call.connected ? 'Connecting…'
    : call.micIssue === 'denied' ? 'Mic blocked' : call.micIssue === 'device' ? 'Mic unavailable'
    : [call.listening ? 'Listening only' : count === 1 ? '1 person' : count + ' people', call.pingText].filter(Boolean).join(' · ');
  return {
    channel: call.channel, name: call.name || 'Voice', connected: !!call.connected, listening: !!call.listening,
    micOff: !!(call.muted || call.listening || media.deafened || media.serverMuted?.()),
    micLocked: !call.connected || !call.listening && !!media.serverMuted?.(),
    quality: call.quality || 'good', ping: call.pingText || '', status,
  };
}

// --------------------------------------------------------------- elements
let ui = null;
function build() {
  if (ui || !$('compose-form') || !$('channel-head')) return ui;
  // vpill: the call above the composer.
  const pill = element('div', 'call-pill');
  pill.id = 'call-pill';
  pill.hidden = true;
  pill.setAttribute('role', 'group');
  pill.setAttribute('aria-label', 'Call');
  const open = element('button', 'call-pill-open');
  open.type = 'button';
  open.id = 'call-pill-open';
  const pillBars = bars();
  const st = element('span', 'st');
  const room = element('b');
  const status = element('small', 'tabular');
  st.append(room, status);
  open.append(pillBars, st);
  const mute = iconButton('call-pill-mute', 'ib', 'Mute', 'mic');
  const leave = iconButton('call-pill-leave', 'ib bad', 'Leave', 'phoneoff');
  pill.append(open, mute, leave);
  open.onclick = () => openCall();
  mute.onclick = () => current.media?.toggleSelfMute();
  leave.onclick = () => leaveCall();

  // hchip: the call in the header while the keyboard is open.
  const chip = element('button', 'hchip');
  chip.type = 'button';
  chip.id = 'call-chip';
  chip.hidden = true;
  const chipBars = bars();
  const chipRoom = element('span', 'hchip-room');
  const chipMic = element('span', 'hchip-mic');
  chipMic.setAttribute('aria-hidden', 'true');
  chipMic.append(icon('mic', 16));
  chip.append(chipBars, chipRoom, chipMic);
  // Focus stays in the text field until the tap ends, so the chip does not
  // move away under the finger; openCall() then closes the keyboard first.
  chip.onpointerdown = (e) => e.preventDefault();
  chip.onclick = () => {
    if (!body.hasAttribute('data-recovery-typing')) return openCall();
    document.activeElement?.blur();
    setKeyboard(false);
    const panel = current.media?.stateBar;
    (panel?.querySelector('select:not([hidden])') || panel?.querySelector('[data-action=retry-mic]'))?.focus();
  };

  // mhdr: back to the chat from the call screen, and the room's head count.
  const back = iconButton('call-back', 'icon-button call-back', 'Back to chat', 'down');
  back.hidden = true;
  back.onclick = () => backToChat();
  const count = element('small', 'room-count tabular');
  const peopleButton = element('button', 'recovery-count tabular');
  peopleButton.type = 'button';
  peopleButton.hidden = true;
  peopleButton.onclick = () => showPeople(peopleButton);
  const peopleRow = element('div', 'recovery-people');
  peopleRow.hidden = true;
  count.id = 'room-count';
  count.hidden = true;

  // The keyboard and pinch-zoom layouts can unfold the toolbar. On short
  // call screens the same buttons float above the draft without moving it.
  const more = iconButton('compose-more', 'ib compose-more', 'More tools: emoji and GIF', 'more');
  more.setAttribute('aria-expanded', 'false');
  more.setAttribute('aria-controls', 'compose-tools');
  more.onpointerdown = (e) => e.preventDefault(); // keep the keyboard open
  const form = $('compose-form'), tools = $('compose-tools');
  function closeTools() {
    if (!form.hasAttribute('data-tools-open')) return;
    form.removeAttribute('data-tools-open');
    more.setAttribute('aria-expanded', 'false');
  }
  more.onclick = e => {
    if (form.dataset.toolRow === 'grouped') {
      if (form.hasAttribute('data-tools-open')) return closeTools();
      form.setAttribute('data-tools-open', '');
      if (!e.detail) tools.querySelector('button:enabled')?.focus({ preventScroll: true });
    } else form.dataset.unfold = 'true';
    more.setAttribute('aria-expanded', 'true');
  };
  tools.addEventListener('click', e => { if (e.target.closest('button')) closeTools(); }, true);
  const outside = e => {
    if (!more.contains(e.target) && !tools.contains(e.target)) closeTools();
  };
  document.addEventListener('pointerdown', outside, true);
  document.addEventListener('focusin', outside);
  document.addEventListener('keydown', e => {
    if (!form.hasAttribute('data-tools-open') || e.key !== 'Escape') return;
    e.preventDefault();
    e.stopPropagation();
    closeTools();
    more.focus({ preventScroll: true });
  }, true);
  const shortPortrait = matchMedia('(orientation: portrait) and (max-height: 700px)');
  function fitTools() {
    const split = body.hasAttribute('data-recovery-split');
    const recovery = body.hasAttribute('data-mic-recovery');
    const watching = shortPortrait.matches && !!document.querySelector('#stage-split.is-voice-chat #room-media .voice-stage.is-stream-focus:not([hidden])');
    let mode = '';
    if (isPhone() && (watching || (recovery && split))) {
      // Four targets, frame and text insets leave 180px at 374.
      mode = watching || body.hasAttribute('data-keyboard-inset') || form.getBoundingClientRect().width < 374 ? 'grouped' : 'inline';
    }
    if ((form.dataset.toolRow || '') === mode) return;
    closeTools();
    delete form.dataset.unfold;
    more.setAttribute('aria-expanded', 'false');
    if (mode) form.dataset.toolRow = mode;
    else delete form.dataset.toolRow;
  }
  new ResizeObserver(fitTools).observe(form);
  new MutationObserver(fitTools).observe(body, { attributeFilter: ['data-layout', 'data-mic-recovery', 'data-recovery-split', 'data-keyboard-inset'] });
  shortPortrait.addEventListener('change', fitTools);

  ui = { pill, open, pillBars, room, status, mute, leave, chip, chipBars, chipRoom, chipMic, back, count, peopleButton, peopleRow, more, fitTools };
  place();
  return ui;
}
// Put the elements in the page (again after a sign-in redrew a container).
function place() {
  if (!ui) return;
  const form = $('compose-form');
  if (form && ui.pill.nextElementSibling !== form) form.before(ui.pill);
  const head = $('channel-head');
  if (head && ui.back.parentElement !== head) head.prepend(ui.back);
  const actions = $('head-actions');
  if (actions && ui.chip.nextElementSibling !== actions) actions.before(ui.chip);
  const left = document.querySelector('.stage-header-left');
  if (left && ui.count.parentElement !== left) left.append(ui.count, ui.peopleButton);
  const tools = $('compose-tools');
  if (tools && ui.more.nextElementSibling !== tools) tools.before(ui.more);
}

// ------------------------------------------------------------ navigation
function openCall() {
  const info = callInfo(current.media);
  if (!info) return;
  // The keyboard closes before the call screen opens.
  if (document.activeElement?.matches?.('textarea, input, [contenteditable]')) document.activeElement.blur();
  current.media.openRoom?.(info.channel);
}
let leftHere = false; // a leave this page asked for (also from the lock screen)
function leaveCall() {
  if (!current.media?.call) return;
  leftHere = true;
  current.media.endCall();
}
function backToChat() {
  const row = lastText && document.querySelector(`#channels button[data-id="${lastText.id}"]`);
  if (row) row.click();
  else $('nav-toggle')?.click();
}

// --------------------------------------------------------- the keyboard
// Keyboard model (v2): whether the on-screen keyboard is open
// (body[data-keyboard]) is a state machine over explicit signals, with no
// height threshold to open it and no time window.
//   Open: the focused text field is the element a touch or pen pointerdown
//     landed in, before its focus or as a tap on it while focused. A focus
//     by a hardware key (Tab, Shift+Tab), a mouse or the app alone never
//     opens it, nor does a touch anywhere else (the touch is recorded as
//     that element, not as a moment).
//   Closed: the field left (blur); the browser's keyboard geometry at 0
//     where it reports one (navigator.virtualKeyboard with overlaysContent;
//     a height above 0 is taken as open wherever it is given); or dismissed
//     with the focus kept (Android's back, iOS's Done): the visible height
//     (visualViewport.height × scale, in layout pixels, so a pinch zoom
//     changes nothing), having been more than DISMISS_NEAR short of the
//     closed baseline since the keyboard opened, is back within DISMISS_NEAR
//     of it and stays there DISMISS_HOLD ms.
//   Baselines: the visible height per orientation, recorded only while no
//     text field is focused; with none yet for this orientation, nothing
//     closes by height.
//   A turn changes nothing by itself; only the rules above change the state.
// Orientation is the viewport's (wider than tall), never screen.orientation
// (see orientation()).
// Limits: a keyboard the app summons by focusing a field from another
// control's tap reads closed until the field is tapped; a tap that brings
// no keyboard (a hardware keyboard on a touch screen) reads open until the
// field is left; after a turn into an orientation with no baseline yet, a
// keyboard dismissed with the focus kept reads open until the field is left.
const DISMISS_NEAR = 60;
const DISMISS_HOLD = 400;
const landscapeView = matchMedia('(orientation: landscape)');
const baselines = new Map(); // 'portrait' | 'landscape' -> the closed visible height
let keyboardOpen = false; // what the layout shows
let keyboardUp = false; // the state machine
let touchedField = null; // the text field the last touch or pen pointerdown landed in
let sawGeometry = false; // a positive VirtualKeyboard report makes its next zero authoritative
let shortDrop = 0;
let risen = false; // keyboard-short against the baseline since it opened
let near = null; // back near the baseline while open: { side, since }
function editing() {
  const el = document.activeElement;
  return editable(el);
}
function editable(el) {
  return !!el && (el.localName === 'textarea' || el.isContentEditable ||
    (el.localName === 'input' && !['button', 'checkbox', 'radio', 'range', 'file', 'submit', 'reset', 'color'].includes(el.type)));
}
// The keyboard shortens the layout viewport too (resizes-content), so an
// upright phone typing can be wider than tall (360 × 353): while a text
// field is focused, the orientation is the one the viewport had at this
// width with none focused for keyboard-height comparisons. Layout follows
// the CSS viewport. Stream fill also checks whether the keyboard shortened it.
const widthSides = new Map(); // layout width -> the viewport's orientation there
function orientation() {
  const side = landscapeView.matches ? 'landscape' : 'portrait';
  if (!editing()) widthSides.set(innerWidth, side);
  return side;
}
function openKeyboard() {
  // Retapping a focused field (e.g. to move the caret after rotation)
  // must not briefly restore the full toolbar under the user's finger.
  if (!keyboardUp) risen = false;
  keyboardUp = true;
  shortDrop = 0;
  near = null;
  remeasure();
}
function keyboardShown(side, shown, typing) {
  if (!typing) {
    keyboardUp = false;
    sawGeometry = false;
    shortDrop = 0;
    risen = false;
    near = null;
    baselines.set(side, shown);
    return false;
  }
  const vk = navigator.virtualKeyboard;
  const reported = vk?.boundingRect?.height || 0;
  if (vk?.overlaysContent || reported > 0 || sawGeometry) {
    sawGeometry = reported > 0;
    keyboardUp = sawGeometry;
    risen = keyboardUp;
    near = null;
    return keyboardUp;
  }
  if (!keyboardUp) return false;
  side = widthSides.get(innerWidth) ?? side;
  const base = baselines.get(side);
  if (base == null) { near = null; return true; }
  if (base - shown > DISMISS_NEAR) { risen = true; near = null; return true; }
  if (!risen) {
    shortDrop = Math.max(shortDrop, base - shown);
    if (shortDrop < 1 || shown < base - 1) return true;
    risen = true;
  }
  const now = performance.now();
  if (!near || near.side !== side) {
    near = { side, since: now };
    setTimeout(remeasure, DISMISS_HOLD + 20);
    return true;
  }
  if (now - near.since < DISMISS_HOLD) return true;
  keyboardUp = false;
  risen = false;
  near = null;
  return false;
}
function measure() {
  const vv = window.visualViewport;
  const scale = vv?.scale || 1;
  const shown = (vv?.height ?? innerHeight) * scale; // on screen, in layout pixels
  const phone = isPhone();
  // iOS reports the smaller visual dimensions in innerWidth/innerHeight
  // during a pinch or keyboard pan. Bound offsets by the layout viewport
  // instead, before writing styles, so the real pan isn't clamped to zero.
  const layoutHeight = phone && vv ? root.clientHeight : innerHeight;
  const layoutWidth = phone && vv ? root.clientWidth : innerWidth;
  const iosApp = phone && navigator.standalone && scale === 1;
  const typing = touch() && editing();
  // On resume iOS temporarily restores the tall viewport, then shrinks
  // it again without a new tap. With a solid status bar the keyboard
  // can reduce the visual height without panning the page at all.
  if (iosApp && typing && layoutHeight - shown > DISMISS_NEAR) {
    keyboardUp = risen = true;
  }
  const open = keyboardShown(orientation(), shown, typing);
  let height = vv?.height ?? innerHeight;
  // When rotating while pinched, Safari can include the browser toolbar
  // in the visual height. Keep the controls within the scaled layout.
  if (scale > 1) height = Math.min(height, layoutHeight / scale);
  body.toggleAttribute('data-keyboard-inset', phone && open && risen);
  body.toggleAttribute('data-short-zoom', phone && scale > 1 && height < 230);
  if (!phone) {
    for (const name of ['--app-h', '--app-w', '--app-top', '--app-left']) root.style.removeProperty(name);
    setKeyboard(false);
    return;
  }
  // The app fills the visual viewport (also zoomed in), so the composer and
  // Send sit on the keyboard, in view.
  root.style.setProperty('--app-h', Math.round(height) + 'px');
  root.style.setProperty('--app-w', Math.round(vv?.width ?? innerWidth) + 'px');
  // Ignore rubber-band offsets beyond the layout viewport. Keep real
  // keyboard panning and zoom, even if Safari reports them before focus.
  const offset = (value, range) => Math.round(Math.max(0, Math.min(value, range))) + 'px';
  root.style.setProperty('--app-top', vv ? offset(vv.offsetTop, layoutHeight - vv.height) : '0px');
  root.style.setProperty('--app-left', vv ? offset(vv.offsetLeft, layoutWidth - vv.width) : '0px');
  setKeyboard(open);
}
function setKeyboard(open) {
  if (open === keyboardOpen && body.dataset.keyboard) {
    if (body.hasAttribute('data-mic-recovery')) draw();
    return;
  }
  keyboardOpen = open;
  body.dataset.keyboard = open ? 'open' : 'closed';
  if (!open && $('compose-form') && !$('compose-form').hasAttribute('data-tools-open')) {
    delete $('compose-form').dataset.unfold;
    ui?.more.setAttribute('aria-expanded', 'false');
  }
  draw();
}
let measuring = 0;
const remeasure = () => { cancelAnimationFrame(measuring); measuring = requestAnimationFrame(measure); };

// In a short recovery view use the same roster, with self first. Keep
// the grid mounted so dismissing recovery restores its scroll position.
function recoveryPeople(media) {
  const room = media.rooms.get(media.call.channel);
  const ids = new Set([media.memberId, ...(room?.occupants || [])]);
  return [...ids].map(id => {
    const self = id === media.memberId;
    const name = self ? 'You' : room?.members.get(id) || 'Member';
    const state = room?.preview?.members?.find(member => member.member_id === id);
    const muted = self || state?.muted || state?.server_muted || room?.serverMuted?.includes(id);
    const speaking = !muted && (state?.speaking || media.speakingMembers.has(id));
    const label = name + (self ? ', listening only' : muted ? ', muted' : speaking ? ', speaking' : '');
    return {id, label, speaking};
  });
}
function showPeople(opener) {
  const media = current.media;
  if (!media?.call) return;
  const dialog = element('dialog', 'recovery-list');
  dialog.setAttribute('aria-label', 'People in ' + media.call.name);
  const close = element('button', 'btn', 'Close');
  close.type = 'button';
  close.onclick = () => dialog.close();
  dialog.append(close);
  for (const person of recoveryPeople(media)) {
    const line = element('p');
    line.append(media.memberBadge(person.id), person.label);
    dialog.append(line);
  }
  dialog.onclose = () => { dialog.remove(); if (opener.isConnected) opener.focus(); };
  body.append(dialog);
  dialog.showModal();
}
function drawRecoveryPeople(active, media) {
  const row = ui.peopleRow;
  const split = $('stage-split');
  // Size against the collapsed recovery panel, so opening Help never
  // toggles between the row and full tiles.
  const budget = active ? split.clientHeight - media.callDock.offsetHeight - 132 - 200 - $('compose-form').offsetHeight : 0;
  row.hidden = !active || budget >= 99;
  body.toggleAttribute('data-recovery-row', !row.hidden);
  if (row.hidden) return;
  if (row.parentElement !== media.stage) media.stageBody.after(row);
  const all = recoveryPeople(media);
  const slots = Math.max(2, Math.floor((split.clientWidth - 20) / 48));
  const shown = all.length > slots ? slots - 1 : all.length;
  const signature = JSON.stringify([shown, all]);
  if (row.dataset.signature === signature) return;
  row.dataset.signature = signature;
  const previous = row.querySelector('button');
  const refocus = previous && document.activeElement === previous;
  row.replaceChildren();
  for (const person of all.slice(0, shown)) {
    const item = element('span','recovery-person');
    item.setAttribute('role','img');
    item.setAttribute('aria-label',person.label);
    item.classList.toggle('is-speaking', !!person.speaking);
    item.append(media.memberBadge(person.id));
    row.append(item);
  }
  if (shown === all.length) return;
  const more = previous || element('button', 'recovery-person');
  more.type = 'button';
  more.onclick = () => showPeople(more);
  more.classList.toggle('is-speaking', all.slice(shown).some(p => p.speaking));
  setText(more, '+' + (all.length - shown));
  setLabel(more, 'Show everyone · ' + all.slice(shown).map(p => p.label).join(', '));
  row.append(more);
  if (refocus) more.focus({preventScroll:true});
}

// ---------------------------------------------------------------- drawing
function draw() {
  if (!build()) return;
  place();
  const { media, channel } = current;
  const info = callInfo(media);
  const phone = isPhone();
  const voiceHere = channel?.kind === 'voice';
  const callHere = !!info && voiceHere && media.selectedRoom === info.channel;
  body.dataset.call = info ? (info.connected ? 'on' : 'connecting') : 'none';
  body.dataset.callHere = String(callHere);

  const recovering = !!(phone && callHere && ['denied','device'].includes(media.call.micIssue)
    && media.stage.classList.contains('is-grid-mode') && !media.stage.querySelector('.media-tile:not([hidden])'));
  const split = recovering && (widthSides.get(innerWidth) || orientation()) === 'landscape' && innerHeight <= 420;
  const typing = split && body.hasAttribute('data-keyboard-inset');
  body.toggleAttribute('data-mic-recovery', recovering);
  body.toggleAttribute('data-recovery-split', split);
  body.toggleAttribute('data-recovery-typing', typing);
  // vpill / hchip
  ui.pill.hidden = !(phone && info && !callHere && !keyboardOpen);
  ui.chip.hidden = !(phone && info && (!callHere && keyboardOpen || typing));
  if (info) {
    setText(ui.room, info.name);
    setText(ui.status, info.status);
    ui.pillBars.dataset.quality = ui.chipBars.dataset.quality = info.connected ? info.quality : 'ok';
    setLabel(ui.open, 'Open the call · ' + info.name + ' · ' + info.status);
    const call = media.call;
    const blocked = call.micIssue === 'denied';
    const state = !info.connected ? 'Connecting' : media.serverMuted?.() ? 'Muted by a moderator'
      : media.deafened ? 'Deafened' : blocked ? 'Microphone blocked' : call.micIssue === 'device' ? 'Microphone unavailable'
      : info.listening ? 'Listening only, microphone off' : info.micOff ? 'Muted'
      : media.isPtt(call) ? 'Push-to-talk' : 'Microphone on';
    setText(ui.chipRoom, typing ? info.status : info.name);
    ui.chipMic.classList.toggle('is-blocked', blocked);
    setIcon(ui.chipMic, !info.connected ? 'more' : media.deafened ? 'headoff' : info.micOff ? 'micoff' : 'mic');
    setLabel(ui.chip, 'Open the call · ' + info.name + ' · ' + state);
    setLabel(ui.mute, info.listening ? 'Turn on microphone' : media.serverMuted?.() ? 'Muted by a moderator' : media.deafened ? 'Undeafen and unmute' : info.micOff ? 'Unmute' : 'Mute');
    if (info.listening) ui.mute.removeAttribute('aria-pressed');
    else ui.mute.setAttribute('aria-pressed', String(info.micOff));
    ui.mute.disabled = info.micLocked;
    ui.mute.classList.toggle('is-off', info.micOff && !info.listening);
    ui.mute.classList.toggle('held-by-deafen', !!media.deafened && !info.listening);
    setIcon(ui.mute, info.micOff ? 'micoff' : 'mic');
    setLabel(ui.leave, info.connected ? 'Leave ' + info.name : 'Cancel joining ' + info.name);
  }

  // mhdr: back to the chat, and who is in the room.
  ui.back.hidden = !(phone && voiceHere);
  if (lastText) setLabel(ui.back, 'Back to #' + lastText.name);
  ui.count.hidden = !(phone && voiceHere && !split);
  ui.peopleButton.hidden = !split;
  if (split) setText(ui.peopleButton, people(media, info.channel) + ' in voice');
  drawRecoveryPeople(recovering && !split, media);
  if (voiceHere) setText(ui.count, people(media, media?.selectedRoom ?? channel.channel_id) + ' in voice');

  // The room's chat sits under the stage on a phone (no drawer).
  voiceChat(phone && voiceHere ? channel.channel_id : null);
  ui.fitTools();
  tiles(info);
  streamFill();
  session(info);
}

// The room chat is part of the phone's call screen, under the stage; it is
// open while a voice room shows on a phone and closes again (if this opened
// it) when the screen or the layout changes.
let chatOpenedFor = null;
function voiceChat(id) {
  const toggle = $('voice-chat-toggle');
  if (!toggle) return;
  const open = toggle.getAttribute('aria-pressed') === 'true';
  if (id != null) {
    if (!open && chatOpenedFor !== id && !toggle.hidden) {
      chatOpenedFor = id;
      toggle.click();
    }
  } else if (chatOpenedFor != null) {
    chatOpenedFor = null;
    if (open) toggle.click();
  }
}

// ---------------------------------------------------------------- streams
// Each watched stream's picture (WP7's) gets, among its bottom-right
// buttons, a 44 px switch to the other watched stream (in any room), shown
// while one stream fills the screen. Its volume and fullscreen buttons are
// WP7's; on a phone fullscreen is the fill below (room-media onFullscreen).
function tiles(info) {
  for (const figure of document.querySelectorAll('#room-media .media-tile:not(.stream-ended)')) {
    const actions = figure.querySelector('.stream-actions');
    if (!actions) continue;
    const volume = actions.querySelector('.stream-vol-btn');
    if (volume) {
      let mic = actions.querySelector('.stream-mic');
      if (!mic) {
        mic = iconButton('', 'glass ibtn stream-mic', 'Mute', 'mic');
        mic.onclick = () => current.media?.toggleSelfMute();
        volume.before(mic);
      }
      mic.hidden = !info?.connected;
      if (!mic.hidden) {
        setLabel(mic, ui.mute.getAttribute('aria-label'));
        mic.disabled = info.micLocked;
        if (info.listening) mic.removeAttribute('aria-pressed');
        else mic.setAttribute('aria-pressed', String(info.micOff));
        setIcon(mic, info.micOff ? 'micoff' : 'mic');
      }
    }
    if (actions.querySelector(':scope > .tile-next')) continue;
    const next = iconButton('', 'glass ibtn tile-next', 'Show the other stream', 'right');
    next.hidden = true;
    next.onclick = () => switchFill(figure);
    actions.insertBefore(next, actions.querySelector(':scope > [data-stream-action="full"]'));
  }
}
// The stream's name, as its picture is named ("Mara’s stream").
const streamName = (figure) => figure.getAttribute('aria-label') || 'the other stream';

// The corner button: element fullscreen where the browser has it, otherwise
// the stream fills the window. Where only the video's own fullscreen exists
// (iPhone Safari's webkitEnterFullscreen) the window fill is used too: the
// native player would drop the stream's own controls (the switch, Stop
// watching) and the safe-area layout.
// With two streams watched, the tiles' shared container goes fullscreen and
// shows the chosen one with the switch to the other (never one tile alone,
// which would lose the switch); without element fullscreen, the stream
// fills the window the same way. Pressed again, or leaving fullscreen,
// shows both tiles again. The fill belongs to the watch session, not to a
// tile: when the stream shown ends or is stopped and another is still
// watched, the screen stays filled (in fullscreen or the window) and shows
// that one, in its own room (returnFromWatch). Once that has settled, the
// fill follows what the stage shows: no watched stream on it (the stream
// stopped in your own call's room, whose stage stays, the other watched in
// another room) or none left at all ends the fill and leaves fullscreen,
// so a fullscreen never shows an empty stage. Every fill, in fullscreen,
// filling the window or turned sideways, goes through streamFill, which
// marks the stream shown (data-fill) and the page (data-stream-fill): the
// rules that keep its controls clear of the safe-area insets key on both.
let fullscreenFill = false;
// Our fullscreen: a stream's tile or the tiles' shared container.
const streamFullscreen = () => !!document.fullscreenElement?.closest?.('#room-media');
function fillScreen(figure) {
  if (streamFullscreen()) { manualFill = false; wanted = null; leaveStreamFullscreen().then(streamFill); return; }
  if (manualFill) { manualFill = false; streamFill(); return; }
  filled = figure;
  const both = watchedViews().length > 1;
  const target = both ? figure.parentElement : figure;
  if (target?.requestFullscreen) {
    manualFill = true;
    streamFill();
    // Refused, the stream fills the window instead.
    target.requestFullscreen().then(() => { fullscreenFill = true; }, () => {});
  } else { manualFill = true; streamFill(); }
}
// Leaves our fullscreen, so whatever comes next is never an empty one. It
// resolves as soon as the stream's fullscreen has ended, however it ends:
// `fullscreenchange` (or no fullscreen element when a try settles) is
// raced against the exit, so an exit whose promise never settles, or one
// ended by Esc or the system's back meanwhile, finishes the leave at once.
// An exit refused (rejected, or settled with the fullscreen still on) is
// tried again on later frames, EXIT_RETRY ms apart, for EXIT_BUDGET ms;
// after that it keeps waiting for the fullscreen to end some other way. A
// stream stopping keeps its tile, and so its picture, until then.
// (Handing the fullscreen to the whole page instead would not do: a request
// while in fullscreen stacks the page above the tile, which stays
// fullscreen in the top layer, over the call screen.)
const EXIT_RETRY = 100;
const EXIT_BUDGET = 1500;
let leaving = null;
function leaveStreamFullscreen() {
  if (!streamFullscreen()) return Promise.resolve();
  leaving ||= new Promise((resolve) => {
    const started = performance.now();
    let timer = 0, done = false;
    const ended = () => {
      if (done) return true;
      if (streamFullscreen()) return false;
      done = true;
      document.removeEventListener('fullscreenchange', ended);
      clearTimeout(timer);
      fullscreenFill = false;
      resolve();
      return true;
    };
    document.addEventListener('fullscreenchange', ended);
    const attempt = () => {
      if (ended()) return;
      let exit;
      try { exit = document.exitFullscreen(); } catch {}
      Promise.resolve(exit).then(ended, ended);
      // The next try on a later frame, whether or not this one settles.
      if (performance.now() - started + EXIT_RETRY <= EXIT_BUDGET) {
        timer = setTimeout(() => requestAnimationFrame(attempt), EXIT_RETRY);
      }
    };
    attempt();
  }).finally(() => { leaving = null; });
  return leaving;
}
document.addEventListener('fullscreenchange', () => {
  if (streamFullscreen() || !fullscreenFill) return;
  fullscreenFill = false;
  manualFill = false;
  streamFill();
});
// A fullscreen request or change the browser failed: the fill follows what
// is on screen, and our fullscreen never stays with no stream on the stage.
document.addEventListener('fullscreenerror', () => {
  if (!streamFullscreen()) fullscreenFill = false;
  else if (!roomTiles().length) { manualFill = false; leaveStreamFullscreen().then(streamFill); }
  streamFill();
});
// Turning a phone sideways while watching fills the screen with one stream
// (the one last chosen, else the first); with two watched, its switch shows
// the other, also when that one is in another room: the switch then opens
// that room's stage (as a stream stopping does, returnFromWatch in app.mjs)
// and keeps the screen filled. Turning it back returns to the portrait call
// screen, where each stream of the room has its own tile and buttons.
let manualFill = false;
let filled = null;
let wanted = null; // the stream the switch chose, until its room is on the stage
// A phone turned sideways, by the phone layout's own rule (shell.js): a
// touch screen whose short side is below --bp-phone-short, its viewport
// turned to landscape (orientation(): the viewport's, never
// screen.orientation, which Chromium can report as landscape at 390 × 844).
// A short tablet window and a portrait phone shortened by its keyboard stay inline.
const landscape = matchMedia('(orientation: landscape)');
const coarse = matchMedia('(pointer: coarse)');
function turnedPhone() {
  const short = parseFloat(getComputedStyle(root).getPropertyValue('--bp-phone-short')) || 0;
  const side = orientation();
  // A soft keyboard can make an upright viewport wider than tall without a turn.
  const keyboardInPortrait = keyboardUp && editing() && widthSides.get(innerWidth) === 'portrait';
  return coarse.matches && side === 'landscape' && !keyboardInPortrait && Math.min(screen.width, screen.height) < short;
}
// Every watched stream, in any room; and those of the room on the stage.
function watchedViews() {
  return [...(current.media?.watching?.values() || [])].filter((v) => v.figure.isConnected);
}
function roomTiles() {
  const room = current.media?.selectedRoom;
  return watchedViews().filter((v) => v.channel === room).map((v) => v.figure);
}
function otherStream(figure) {
  return watchedViews().find((v) => v.figure !== figure) || null;
}
// Before a watched stream's tile goes (room-media's stopWatch): when the
// screen is our fullscreen and, once it goes, the stage would show no
// watched stream (the app's stageAfterStop: your own call's stage, a chat,
// or the session's end), leave fullscreen first; the tile goes after. When
// another stream takes over, it is swapped in within the same task.
// The tile goes once our fullscreen has ended (leaveStreamFullscreen: never
// rejects, and resolves only once no stream's fullscreen is left).
function beforeStopWatch(view) {
  if (!streamFullscreen()) return null;
  const room = current.media?.stageAfterStop?.(view);
  if (room != null && watchedViews().some((v) => v !== view && v.channel === room)) return null;
  manualFill = false;
  wanted = null;
  return leaveStreamFullscreen();
}
function endFill() {
  manualFill = false;
  wanted = null;
  leaveStreamFullscreen().then(streamFill);
}
// Between one stream ending and the other's room opening (returnFromWatch
// runs right after the stream's tile goes), the stage shows none: the fill
// waits a frame, then ends unless a watched stream is on the stage again.
let settling = 0;
function settleFill() {
  if (settling) return;
  settling = requestAnimationFrame(() => {
    settling = 0;
    if (!manualFill || roomTiles().length) return;
    endFill();
    streamFill();
  });
}
function streamFill() {
  const shown = roomTiles();
  // Moved on to a chat, or nothing left to watch: the fill ends.
  if (manualFill && (!current.media?.watching?.size || current.channel?.kind !== 'voice')) endFill();
  else if (manualFill && !shown.length) settleFill();
  const wasFilled = body.dataset.streamFill === 'true';
  const fill = shown.length > 0 && current.channel?.kind === 'voice' && (manualFill || turnedPhone());
  // Turned sideways from the pager: the stream on its page fills the screen.
  if (fill && !manualFill && !wasFilled) {
    const page = pagerCurrent();
    if (page && shown.includes(page)) filled = page;
  }
  if (wanted && shown.includes(wanted)) filled = wanted;
  if (!watchedViews().some((v) => v.figure === wanted) || filled === wanted) wanted = null;
  if (!shown.includes(filled)) filled = shown[0] || null;
  for (const figure of document.querySelectorAll('#room-media .media-tile')) {
    const on = fill && figure === filled;
    if (on) figure.dataset.fill = 'true';
    else delete figure.dataset.fill;
    const next = figure.querySelector('.tile-next');
    if (next) {
      const other = otherStream(figure);
      next.hidden = !(on && other);
      if (other) setLabel(next, 'Show ' + streamName(other.figure));
    }
  }
  if (fill) body.dataset.streamFill = 'true';
  else delete body.dataset.streamFill;
  pager(wasFilled);
}
function switchFill(figure) {
  const other = otherStream(figure);
  if (!other) return;
  filled = wanted = other.figure;
  const media = current.media;
  if (other.channel !== media.selectedRoom) media.openRoom?.(other.channel);
  streamFill();
  other.figure.querySelector('.tile-next:not([hidden])')?.focus();
}
// Two or more streams upright (a decision of round 11, as the mockup's mppl
// row must stay in view): the stage shows one stream at a time, a
// horizontal pager with snap scrolling (swipe between them), in the single
// stream's 16:9 geometry, so the people's row sits where it does with one.
// Over the picture: previous and next (44 px, keyboard-reachable buttons)
// and "1/2" with a dot per stream. Each page is the stream's own tile, with
// its LIVE badge, name pill, spec and buttons. Sideways (the fill) is as
// before.
let pagerUi = null;
function pagerBox() {
  return document.querySelector('#room-media .voice-stage.is-stream-focus:not([hidden]) .media-tiles');
}
function pagerPages(box) {
  return box ? [...box.children].filter((f) => f.classList.contains('media-tile') && !f.classList.contains('stream-ended')) : [];
}
function pagerAt(box, count) {
  return Math.max(0, Math.min(count - 1, Math.round(box.scrollLeft / Math.max(1, box.clientWidth))));
}
function pagerCurrent() {
  if (body.dataset.streamPager !== 'true' || !pagerUi?.box?.isConnected) return null;
  const pages = pagerPages(pagerUi.box);
  return pages[pagerAt(pagerUi.box, pages.length)] || null;
}
function goPage(step) {
  const box = pagerUi?.box;
  if (!box) return;
  const pages = pagerPages(box);
  const to = Math.max(0, Math.min(pages.length - 1, pagerAt(box, pages.length) + step));
  const still = document.documentElement.dataset.motion === 'off' || matchMedia('(prefers-reduced-motion: reduce)').matches;
  box.scrollTo({ left: to * box.clientWidth, behavior: still ? 'auto' : 'smooth' });
}
function pager(wasFilled) {
  const box = pagerBox();
  const pages = pagerPages(box);
  const on = isPhone() && orientation() === 'portrait' && body.dataset.streamFill !== 'true' && pages.length >= 2;
  if (!on) {
    delete body.dataset.streamPager;
    if (pagerUi) {
      pagerUi.observer.disconnect();
      pagerUi.box?.removeEventListener('scroll', syncPager);
      pagerUi.box = null;
      pagerUi.root.hidden = true;
    }
    return;
  }
  if (!pagerUi) {
    const root = element('div', 'stream-pager');
    root.setAttribute('role', 'group');
    root.setAttribute('aria-label', 'Streams');
    const prev = iconButton('', 'tile-tool stream-pager-prev', 'Previous stream', 'left');
    prev.onclick = () => goPage(-1);
    const next = iconButton('', 'tile-tool stream-pager-next', 'Next stream', 'right');
    next.onclick = () => goPage(1);
    const count = element('div', 'stream-pager-count');
    count.setAttribute('aria-live', 'polite');
    const text = element('span', 'stream-pager-text tabular');
    const dots = element('span', 'stream-pager-dots');
    dots.setAttribute('aria-hidden', 'true');
    count.append(text, dots);
    root.append(prev, count, next);
    pagerUi = { root, prev, next, text, dots, box: null, observer: new MutationObserver(syncPager) };
  }
  const was = body.dataset.streamPager === 'true';
  body.dataset.streamPager = 'true';
  if (pagerUi.root.previousElementSibling !== box) box.after(pagerUi.root);
  // Return from landscape to the stream that filled the screen. On a
  // desktop-to-phone resize, follow the focused tile instead of the first
  // watch. Ordinary redraws must leave a manual swipe alone.
  if (!was || pagerUi.box !== box) {
    const focused = current.media?.focusTile;
    const target = wasFilled && pages.includes(filled) ? filled : pages.includes(focused) ? focused : pages[0];
    box.scrollLeft = pages.indexOf(target) * box.clientWidth;
  }
  if (pagerUi.box !== box) {
    pagerUi.box?.removeEventListener('scroll', syncPager);
    box.addEventListener('scroll', syncPager, { passive: true });
    pagerUi.box = box;
    // Panel toggles and changes of game audio don't require a stage redraw.
    pagerUi.observer.disconnect();
    pagerUi.observer.observe(box, { subtree: true, attributes: true, attributeFilter: ['aria-expanded','aria-pressed'] });
  }
  syncPager();
}
function syncPager() {
  const box = pagerUi?.box;
  if (!box) return;
  const pages = pagerPages(box);
  if (pages.length < 2) return;
  const at = pagerAt(box, pages.length);
  pagerUi.root.hidden = !!pages[at].querySelector('.stream-stats-overlay:not([hidden]), .stream-vol-btn[aria-expanded=true]');
  setText(pagerUi.text, (at + 1) + '/' + pages.length);
  pagerUi.root.title = 'Stream ' + (at + 1) + ' of ' + pages.length + ': ' + streamName(pages[at]);
  if (pagerUi.dots.childElementCount !== pages.length) pagerUi.dots.replaceChildren(...pages.map(() => element('span', 'stream-pager-dot')));
  const audible = pages.findIndex(page => page.querySelector('.stream-speaker[aria-pressed=true]'));
  if (audible >= 0) pagerUi.root.title += ' · Audio from ' + streamName(pages[audible]);
  pagerUi.root.setAttribute('aria-label', pagerUi.root.title);
  [...pagerUi.dots.children].forEach((dot, i) => {
    dot.classList.toggle('is-on', i === at);
    if (i === audible && !dot.firstChild) dot.append(icon('vol', 0, 'xs'));
    if (i !== audible && dot.firstChild) dot.replaceChildren();
  });
  pagerUi.prev.disabled = at === 0;
  pagerUi.next.disabled = at === pages.length - 1;
  if (at > 0) setLabel(pagerUi.prev, 'Previous stream: ' + streamName(pages[at - 1]));
  if (at < pages.length - 1) setLabel(pagerUi.next, 'Next stream: ' + streamName(pages[at + 1]));
  box.dataset.page = String(at);
}
landscape.addEventListener('change', streamFill);
coarse.addEventListener?.('change', streamFill);
screen.orientation?.addEventListener?.('change', streamFill);
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && manualFill) { manualFill = false; streamFill(); }
});

// ----------------------------------------------------------- media session
// mhdr: what the lock screen and the notification shade show during a call,
// with mute and leave where the browser supports those actions. Missing
// parts of the API are skipped without a word.
let sessionCall = null;
function session(info) {
  const ms = navigator.mediaSession;
  if (!ms || desktopApp) return;
  const key = info ? info.channel + '\u0000' + info.name + '\u0000' + current.server : null;
  if (key !== sessionCall) {
    sessionCall = key;
    try {
      ms.metadata = info && typeof MediaMetadata === 'function' ? new MediaMetadata({
        title: info.name,
        artist: current.server || location.host,
        album: 'Noise',
        artwork: [
          { src: new URL('icon-192.png', import.meta.url).href, sizes: '192x192', type: 'image/png' },
          { src: new URL('icon-512.png', import.meta.url).href, sizes: '512x512', type: 'image/png' },
        ],
      }) : null;
    } catch {}
    for (const [action, handler] of [
      ['togglemicrophone', () => {
        const media = current.media;
        if ((media?.call?.listening || media?.deafened) && media?.call && document.hidden) {
          media.call.blockedSystemMic = true;
          return;
        }
        media?.toggleSelfMute();
      }],
      ['hangup', () => leaveCall()],
    ]) {
      try { ms.setActionHandler(action, info ? handler : null); } catch {}
    }
  }
  if (!info) {
    try { ms.playbackState = 'none'; } catch {}
    return;
  }
  try { ms.playbackState = 'playing'; } catch {}
  try { ms.setMicrophoneActive?.(!info.micOff); } catch {}
}

// A call can end while the page is in the background (a phone locks, the tab
// is frozen). On return, say so and offer Rejoin, unless the call was left
// here (the lock screen's leave included) or another offer already covers it
// (call-sleep.mjs, a connection that dropped).
let away = null;
function hidden() {
  const info = callInfo(current.media);
  away = info?.connected ? { channel: info.channel, name: info.name, listening: info.listening, muted: !!current.media.call.muted } : null;
  leftHere = false;
}
function back() {
  if (!away) return;
  const was = away;
  away = null;
  const media = current.media;
  media?.callSleep?.check();
  if (leftHere || !media || media.call || media.callSleep?.offering || media.interruptedCall || !media.rooms.has(was.channel)) return;
  // Muted here or from a global shortcut since: it stays muted.
  was.muted ||= !!media.premuted;
  rejoinBanner(was);
}
function rejoinBanner(was) {
  let banner = $('rejoin-banner');
  if (!banner) {
    banner = element('div', 'app-banner');
    banner.id = 'rejoin-banner';
    banner.setAttribute('role', 'alert');
    const text = element('span', 'app-banner-text');
    const rejoin = element('button', 'chrome-btn is-active', 'Rejoin');
    rejoin.type = 'button';
    rejoin.id = 'rejoin-call';
    const dismiss = iconButton('rejoin-dismiss', 'icon-button', 'Dismiss', 'x');
    banner.append(text, rejoin, dismiss);
    dismiss.onclick = () => { banner.hidden = true; };
    $('panes')?.before(banner);
  }
  banner.querySelector('.app-banner-text').textContent = 'Your call in ' + was.name + ' ended in the background.';
  const rejoin = banner.querySelector('#rejoin-call');
  // design: deliberate. The button says it when the microphone comes back on.
  rejoin.textContent = was.listening ? 'Rejoin' : was.muted ? 'Rejoin muted' : 'Rejoin with mic';
  rejoin.onclick = () => {
    banner.hidden = true;
    const media = current.media;
    if (!media) return;
    if (was.muted) media.premuted = true;
    media.join(was.channel, was.listening ? 'listen' : 'mic');
  };
  banner.hidden = false;
}
document.addEventListener('visibilitychange', () => (document.hidden ? hidden() : back()));
document.addEventListener('freeze', hidden);
document.addEventListener('resume', back);

// ------------------------------------------------------------------ hooks
export function syncMobile({ media, channel, server }) {
  current = { media: media || null, channel: channel || null, server: server || '' };
  if (media) {
    media.beforeStopWatch = beforeStopWatch;
    // On a phone the picture's Fullscreen button (and its key) fills the
    // screen, as the corner button did.
    media.onFullscreen = (figure) => {
      if (!isPhone()) return false;
      fillScreen(figure);
      return true;
    };
  }
  if (channel?.kind === 'text') lastText = { id: channel.channel_id, name: channel.name };
  if (!media) {
    lastText = null;
    away = null;
    $('rejoin-banner')?.setAttribute('hidden', '');
  }
  draw();
}

window.visualViewport?.addEventListener('resize', remeasure);
window.visualViewport?.addEventListener('scroll', remeasure);
window.addEventListener('resize', remeasure);
window.addEventListener('pageshow', remeasure);
document.addEventListener('visibilitychange', () => {
  if (!document.hidden) {
    const media = current.media;
    if (media?.call?.blockedSystemMic) {
      delete media.call.blockedSystemMic;
      if (media.call.listening) {
        const message = 'Mic stayed off. Use Turn on mic in Noise to enable it.';
        media.micFeedback(message);
      }
    }
    remeasure();
  }
});
window.addEventListener('noise:layout', () => { remeasure(); draw(); });
navigator.virtualKeyboard?.addEventListener?.('geometrychange', remeasure);
// What brings an on-screen keyboard up (keyboard model v2): a touch or pen
// pointerdown in a text field, recorded as that field. Any other pointerdown
// (a mouse, a touch elsewhere) clears it, and so does leaving the field.
document.addEventListener('pointerdown', (e) => {
  const field = e.target?.closest?.('textarea, input, [contenteditable]');
  touchedField = (e.pointerType === 'touch' || e.pointerType === 'pen') && editable(field) ? field : null;
  if (touchedField && touchedField === document.activeElement) openKeyboard();
}, true);
document.addEventListener('focusin', (e) => {
  if (e.target === touchedField && editable(e.target)) openKeyboard();
  else remeasure();
});
document.addEventListener('focusout', (e) => {
  if (e.target === touchedField) touchedField = null;
  remeasure();
});
landscapeView.addEventListener('change', remeasure);
measure();
