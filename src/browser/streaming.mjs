import { icon } from './icons.mjs';
import { removeSurface } from './extras.mjs';
import { label as keyLabel } from './shortcuts.mjs';
import { textEl as el, placePopup, followViewport } from './dom.mjs';

export const INACTIVE_SHARE_MESSAGE = 'Another server controls screen sharing. Stop sharing or leave voice there first.';

// Keep the same buttons when a picture changes size, moves between Equal
// and Focus, or starts receiving video. In particular, never recreate the
// range input during a drag or the quality button when its reading arrives.
export function bindPlaybackControls(media, view, controls) {
  const { picture, actions, stop, pop, volBtn, volGlass } = controls;
  const { figure, chip, speaker, volSlider, statsBtn, statsBox, theaterBtn } = view;
  const fit = () => media.schedulePlaybackFit();
  const coarse = matchMedia('(pointer: coarse)');
  const more = btn('', () => {
    const entries = [{ key:'stats', symbol:'chart', label:'Stats', run:() => view.toggleStats(true, more) }];
    if (!figure.classList.contains('native-playback')) entries.push({
      key:'pop', symbol:'pip', label:document.pictureInPictureElement === view.video ? 'Back from pop-out' : 'Pop out',
      disabled:pop.disabled ? 'Pop out is unavailable in this browser' : '', run:() => pop.click()
    });
    entries.push({ key:'theater', symbol:'panel', label:media.theater ? 'Exit theater' : 'Theater', run:() => theaterBtn.click() });
    media.onStreamMore?.(more, entries);
  }, 'glass ibtn stream-more');
  more.setAttribute('aria-haspopup','menu');
  more.setAttribute('aria-label','More playback controls');
  more.append(icon('more',0,'xs'));
  statsBtn.after(more);
  statsBox.id = 'stream-stats-' + view.legId;
  for (const control of [chip,statsBtn]) control.setAttribute('aria-controls',statsBox.id);
  volGlass.id = 'stream-level-' + view.legId;
  volBtn.setAttribute('aria-controls',volGlass.id);
  volBtn.append(icon('sliders',0,'xs duo-volume-icon'));
  const reading = el('span','','touch-reading');
  const chart = icon('chart',0,'xs touch-chart');
  chip.append(reading, chart);
  const switchLabel = el('span','');
  const sound = btn('', () => {
    view.autoSound = false;
    media.toggleGame(view);
  }, 'glass stream-switch');
  sound.setAttribute('aria-label', view.name + '’s game audio');
  sound.append(icon('volx',0,'xs'), switchLabel);
  actions.before(sound);
  const digits = el('span','','stream-level');
  digits.setAttribute('aria-hidden','true');
  view.volReadout.setAttribute('aria-hidden','true');
  // paintSpeaker refreshes the icon and the mouse label.
  view.paintSwitch = on => {
    sound.setAttribute('aria-pressed',String(on));
    sound.querySelector('use').setAttribute('href',on ? '#i-vol' : '#i-volx');
    sound.title = on ? 'Mute game audio' : 'Listen to game';
    speaker.append(digits);
    fit();
  };
  view.fitReading = ({tier,shortTier,fps,codec}) => {
    const compact = fps === 0 ? '0 fps' : tier || shortTier;
    const options = shortTier ? [...new Set([[codec,shortTier].filter(Boolean).join(' · '),shortTier,compact])] : [''];
    if (view.readings?.join('|') !== options.join('|')) {
      view.readings = options;
      fit();
    }
  };
  Object.assign(view,controls,{ more, sound, switchLabel, reading, coarse, stopLabel:stop.querySelector('.stop-label') });

  // The number borrows the speaker face only while the normal reading
  // is absent. Lock the range's geometry until the native drag ends.
  let timer;
  const clear = () => { clearTimeout(timer); speaker.classList.remove('show-level'); };
  const show = () => {
    clear();
    if (!picture.hasAttribute('data-small-level')) return;
    speaker.classList.add('show-level');
    digits.textContent = volSlider.value + '%';
    if (!view.drag) timer = setTimeout(clear,800);
  };
  const release = event => {
    if (!view.drag || event.pointerId !== view.drag.pointer) return;
    view.drag = null;
    for (const property of ['left','right','top','bottom']) view.volumeBox.style.removeProperty(property);
    fit();
    if (event.type === 'pointercancel') clear(); else show();
  };
  volSlider.addEventListener('pointerdown', event => {
    if (!picture.dataset.playback || !event.isPrimary || event.button) return;
    view.drag = { pointer:event.pointerId, rect:view.volumeBox.getBoundingClientRect() };
    show();
  });
  volSlider.addEventListener('input',show);
  volSlider.addEventListener('blur',clear);
  speaker.addEventListener('click',clear);
  const observer = new ResizeObserver(fit);
  observer.observe(picture);
  const lifetime = new AbortController();
  const options = {signal:lifetime.signal};
  window.addEventListener('pointerup',release,{...options,capture:true});
  window.addEventListener('pointercancel',release,{...options,capture:true});
  coarse.addEventListener('change',fit,options);
  document.fonts.addEventListener('loadingdone',fit,options);
  view.video.addEventListener('resize',() => media.paintChip(view),options);
  view.releasePlayback = () => { clear(); observer.disconnect(); lifetime.abort(); };
}

function fitQuality(view) {
  const { picture, chip, whoGlass, reading } = view;
  const name = whoGlass.querySelector('b');
  // The name can be ellipsised, but try dropping codec and then fps
  // before leaving fewer than 44 px of name text. Never shorten 0 fps.
  for (const text of view.readings || ['']) {
    reading.textContent = text;
    picture.toggleAttribute('data-waiting',!text);
    picture.style.setProperty('--reading-width',chip.getBoundingClientRect().width + 'px');
    if (!name || name.clientWidth >= Math.min(44,name.scrollWidth)) break;
  }
}

export function fitPlaybackControls(media) {
  const stage = media.stage.classList;
  const equal = [];
  for (const view of media.watching.values()) {
    const { picture, figure, actions, volBtn, stopLabel, sound, volumeBox } = view;
    if (!picture || !picture.isConnected) continue;
    const previous = picture.dataset.playback;
    const enabled = view.coarse.matches && document.body.dataset.layout !== 'phone' && stage.contains('is-stream-focus');
    if (!enabled) {
      if (previous) {
        delete picture.dataset.playback;
        picture.removeAttribute('data-small-level');
        stopLabel.textContent = 'Stop watching';
        volBtn.setAttribute('aria-label','Stream volume');
        media.paintChip(view);
      }
      continue;
    }
    const rect = picture.getBoundingClientRect();
    if (!rect.width || !rect.height) continue;
    const mode = stage.contains('stream-duo') ? 'duo' :
      !stage.contains('solo-focus') ? 'solo' : figure.classList.contains('primary-stream') ? 'lead' : 'secondary';
    const secondary = mode === 'secondary', duo = mode === 'duo';
    const audio = !!view.gameTrack, playing = media.game?.view === view;
    const canAdjust = audio && !secondary && (!duo || playing) && !(mode === 'lead' && !playing && media.game);
    const showSwitch = audio && (duo || secondary || !canAdjust);
    if (previous !== mode) {
      picture.dataset.playback = mode;
      // On the small picture Stop is first visually and in the tab order.
      // Keep the switch in its original node when the lead changes.
      if (secondary || previous === 'secondary') {
        const target = secondary ? actions.nextSibling : actions;
        if (picture.moveBefore) picture.moveBefore(sound,target);
        else picture.insertBefore(sound,target);
      }
      media.paintChip(view);
      volBtn.setAttribute('aria-label',duo ? view.name + '’s game volume' : 'Stream volume');
      if (secondary && !view.statsBox.hidden) view.toggleStats(false);
    }
    picture.toggleAttribute('data-switch',showSwitch);
    picture.toggleAttribute('data-short-stats',rect.height < 184);
    picture.toggleAttribute('data-short-volume',rect.height < (duo ? 156 : 148));
    picture.toggleAttribute('data-small-preview',secondary && rect.height < 96);
    if (!secondary) fitQuality(view);
    if (view.drag) {
      const {left,top} = view.drag.rect;
      Object.assign(volumeBox.style,{left:(left-rect.left)+'px',top:(top-rect.top)+'px',right:'auto',bottom:'auto'});
      continue;
    }
    // Keep an open slider and its focus across the inline/floating boundary.
    const floating = duo || rect.width < 510 || figure.classList.contains('show-volume');
    const sliderWidth = floating ? Math.min(120,rect.width-88) : Math.min(120,rect.width-420);
    picture.style.setProperty('--level-width',Math.max(44,sliderWidth)+'px');
    picture.toggleAttribute('data-small-level',floating && rect.width < 246);
    picture.dataset.bar = !canAdjust ? 'none' : floating ? 'popup' : 'inline';
    if (!canAdjust && figure.classList.contains('show-volume')) {
      figure.classList.remove('show-volume');
      volBtn.setAttribute('aria-expanded','false');
      if (volumeBox.contains(document.activeElement) || document.activeElement === volBtn) (showSwitch ? sound : figure).focus({preventScroll:true});
    }
    const pop = !figure.classList.contains('native-playback');
    const count = 4 + Number(pop) + Number(canAdjust && floating);
    const width = rect.width - 12 - (showSwitch ? 52 : 0);
    const folded = !duo && !secondary && width < count * 44;
    picture.toggleAttribute('data-folded',folded);
    if (duo && showSwitch) equal.push(view);
    if (secondary || duo || folded) {
      picture.toggleAttribute('data-icon-stop',true);
    } else {
      picture.removeAttribute('data-icon-stop');
      const left = picture.dataset.bar === 'inline' ? volumeBox.getBoundingClientRect().right + 8 : rect.left + rect.width - width - 6;
      for (const label of ['Stop watching','Stop','']) {
        if (!label) { picture.setAttribute('data-icon-stop',''); break; }
        stopLabel.textContent = label;
        if (actions.getBoundingClientRect().left >= left - .5) break;
      }
    }
  }
  // Both sides use the shortest step required by either picture, even
  // when stacked. The playing side has one more action to fit.
  for (const step of ['full','short','icon']) {
    for (const {sound,switchLabel} of equal) {
      const on = sound.getAttribute('aria-pressed') === 'true';
      switchLabel.textContent = step === 'icon' ? '' : step === 'short' ? (on ? 'Mute' : 'Listen') :
        (on ? 'Game audio on · Mute' : 'Listen to game');
    }
    if (equal.every(({sound,actions}) => actions.getBoundingClientRect().left - sound.getBoundingClientRect().right >= 8)) break;
  }
}

export function hasStreamingBridge(desktop, state) {
  return (state.streaming == null || state.streaming.version === 1) &&
    ['startNativeShare','openSharePicker','closeSharePicker','listShareSources','selectShareSource',
      'updateNativeShare','cancelShareUpdate'].every(k => typeof desktop?.[k] === 'function');
}

// Auto remains the adaptive default. Higher resolutions and cadences
// remain available through Custom, subject to the encoder checks.
export const presets = {
  '720p30': [720, 30, 8],
  '1080p60': [1080, 60, 12],
  Auto: [1440, 60, 15],
  Custom: [],
};
export function webPresets() {
  return {...presets, Auto: [1440, 60, 18]};
}
const kinds = { all: 'All', game: 'Games', window: 'Windows', screen: 'Screens' };
const symbols = {game:'pad', window:'win', screen:'monitor'};
const rate = kbps => Number((kbps / 1000).toFixed(2));
const tier = height => height === 2160 ? '4K' : height + 'p';
function btn(text, fn, cls) {
  const b = el('button', text, cls);
  b.type = 'button';
  b.onclick = fn;
  return b;
}
export function sendMetrics(active, dimensions = false) {
  if (active.mac && active.paused) return 'Sharing paused';
  const m = active.metrics || {};
  return [m.codec?.toUpperCase(), m.height && (dimensions && m.width ? m.width + '×' + m.height : tier(m.height)),
    Number.isFinite(m.fps) && m.fps + ' fps', Number.isFinite(m.mbps) && m.mbps.toFixed(1) + ' Mbps up',
    dimensions && Number.isInteger(m.effective_kbps) && rate(m.effective_kbps) + ' Mbps target',
    dimensions && Number.isInteger(m.host_grant_kbps) && m.host_grant_kbps < m.requested_kbps && 'Sender grant ' + rate(m.host_grant_kbps) + ' Mbps',
    dimensions && Number.isInteger(m.viewer_ceiling_kbps) && Number.isInteger(m.host_grant_kbps) && m.viewer_ceiling_kbps < m.host_grant_kbps && m.effective_kbps === m.viewer_ceiling_kbps && 'Viewer bandwidth',
    dimensions && Number.isInteger(m.uplink_ceiling_kbps) && Number.isInteger(m.host_grant_kbps) && m.uplink_ceiling_kbps < m.host_grant_kbps && m.effective_kbps === m.uplink_ceiling_kbps && 'Upload bandwidth',
    dimensions && (active.nativeReady ? 'Native capture' : active.stream && 'Browser capture'),
    dimensions && Number.isInteger(active.viewers) && active.viewers + ' watching'].filter(Boolean).join(' · ');
}
export function senderConstraintText(active) {
  if (!active) return '';
  const m = active.metrics || {};
  const grant = active.allocation;
  // With a bound viewer a zero budget can also produce a zero grant.
  // Prefer the allocator's reason over a possibly older encoder sample.
  if (grant?.limiting_reason === 'no_viewers' || (!grant && m.host_grant_kbps === 0)) return 'Waiting for viewers';
  if (active.limit === 'cpu') return "Sender's CPU is limiting the frame rate";
  if (Number.isInteger(m.viewer_ceiling_kbps) && Number.isInteger(m.host_grant_kbps) && m.viewer_ceiling_kbps < m.host_grant_kbps && m.effective_kbps === m.viewer_ceiling_kbps) {
    return 'Viewer bandwidth is limiting quality';
  }
  if (Number.isInteger(m.uplink_ceiling_kbps) && Number.isInteger(m.host_grant_kbps) && m.uplink_ceiling_kbps < m.host_grant_kbps && m.effective_kbps === m.uplink_ceiling_kbps) {
    return 'Upload bandwidth is limiting quality';
  }
  // The host knows its grant. It cannot say whether the sender is hitting
  // that ceiling, especially when WebRTC also sees a slower receiver.
  if (grant?.limiting_reason === 'server_upload' &&
      Number.isInteger(grant.effective_kbps) && grant.effective_kbps < grant.requested_kbps) {
    return 'Server cap ' + rate(grant.effective_kbps) + ' Mbps of ' + rate(grant.requested_kbps) + ' Mbps requested';
  }
  if (Number.isInteger(m.host_grant_kbps) && Number.isInteger(m.requested_kbps) && m.host_grant_kbps < m.requested_kbps) {
    // The encoder can still have the previous grant during a live switch.
    // Only the allocation above identifies a server budget constraint.
    return 'Sender has ' + rate(m.host_grant_kbps) + ' of ' + rate(m.requested_kbps) + ' Mbps requested';
  }
  // WebRTC reports "bandwidth" for a receiver or relay cap too.
  if (active.limit === 'bandwidth') return active.stream ? 'Bandwidth is limiting quality' : 'Upload bandwidth is limiting quality';
  if (active.fpsWarning) return active.fpsWarning;
  // On a streaming-aware host the SDP ceiling may simply be its total
  // budget. Wait for the matching allocation before attributing a limit.
  if (active.negotiatedCapWarning && (active.committedKbps == null || grant?.requested_kbps === active.committedKbps))
    return active.negotiatedCapWarning;
  return '';
}
export function grantText(a) {
  if (!a) return 'Not reported';
  return rate(a.effective_kbps) + ' of ' + rate(a.requested_kbps) + ' Mbps' +
    ({server_upload:' · server video budget full', no_viewers:' · no viewers'}[a.limiting_reason] || '');
}
// The bridge supplies JPEG bytes, never a remote URL. Object URLs are released
// by the surface that owns the thumbnail (including when capture changes).
export function jpegUrl(base64) {
  if (typeof base64 !== 'string' || base64.length > 360000 || !base64.startsWith('/9j/')) return '';
  try { return URL.createObjectURL(new Blob([Uint8Array.from(atob(base64), c => c.charCodeAt(0))], {type:'image/jpeg'})); }
  catch { return ''; }
}
export function toast(kind, title, detail, action, invoke, { persistent = false, dismissible = false } = {}) {
  document.querySelector('.stream-toast[data-kind="' + kind + '"]')?.remove();
  const box = el('aside', '', 'stream-toast');
  box.setAttribute('aria-label', title);
  const previous = document.activeElement;
  const dismissToast = () => {
    const focused = box.contains(document.activeElement);
    box.remove();
    if (focused && previous?.isConnected && previous.checkVisibility()) previous.focus({preventScroll:true});
  };
  box.dataset.kind = kind;
  const copy = el('div');
  copy.append(el('b', title), el('small', detail));
  const b = btn(action, () => {
    if (!box.isConnected) return;
    if (!persistent) box.remove();
    invoke(b);
  });
  box.append(icon(kind === 'mic' ? 'micoff' : kind === 'game-audio' ? 'volx' : 'alert'), copy, b);
  if (dismissible) {
    const dismiss = btn('', dismissToast, 'dismiss');
    dismiss.setAttribute('aria-label', 'Dismiss');
    dismiss.append(icon('x', 16));
    box.append(dismiss);
  }
  let stack = document.querySelector('body > .stream-toast-stack');
  if (!stack) {
    stack = el('div', '', 'stream-toast-stack');
    document.body.append(stack);
  }
  if (kind === 'grant') stack.prepend(box);
  else stack.append(box);
  if (!persistent) setTimeout(() => {
    if (!box.contains(document.activeElement)) box.remove();
    else box.addEventListener('focusout', e => {
      if (!box.contains(e.relatedTarget)) box.remove();
    });
  }, 12000);
  return box;
}

function browserAudio(active) {
  const track = active?.stream?.getAudioTracks().find(t => t.readyState !== 'ended');
  const tab = active?.stream?.getVideoTracks?.()[0]?.getSettings?.().displaySurface === 'browser';
  return { track, label:tab ? 'Tab audio' : 'Source audio', tab };
}

function captureLabel(active) {
  const path = active.mac ? 'Mac' : active.nativePending || active.nativeReady ? 'NVIDIA NVENC' : 'Browser capture';
  const codec = active.metrics?.codec || active.codec;
  return codec ? path + ' · ' + codec.toUpperCase() : path;
}

export function senderHealth(active) {
  const m = active.metrics || {};
  const reason = senderConstraintText(active);
  const waiting = reason === 'Waiting for viewers';
  const full = active.mac && active.paused ? 'Sharing paused' : waiting ? reason : sendMetrics(active) || 'Measuring upload…';
  const idle = waiting || !Number.isFinite(m.mbps);
  const target = m.effective_kbps ?? active.committedKbps ?? active.options?.bitrate * 1000;
  const grant = active.allocation ? grantText(active.allocation)
    : Number.isFinite(m.host_grant_kbps) ? rate(m.host_grant_kbps) + ' Mbps' : 'Not reported';
  const budget = 'Target ' + (Number.isFinite(target) ? rate(target) + ' Mbps' : 'not reported') + ' · Grant ' + grant;
  const details = [full, reason !== full && reason, budget].filter(Boolean).join('\n');
  const size = m.height && tier(m.height);
  const fps = Number.isFinite(m.fps) && m.fps + ' fps';
  const readings = waiting ? [full, 'Waiting…'] : full === 'Measuring upload…' ? [full, 'Measuring…'] : [
    full, [m.codec?.toUpperCase(),size,fps].filter(Boolean).join(' · '),
    [size,fps].filter(Boolean).join(' · '), m.fps === 0 ? fps : size || fps,
  ].filter(Boolean);
  return { details, readings, reason, idle, warn:!waiting && (!!reason || (!idle && m.hw === false)) };
}

const pcAudioWarning = 'Viewers hear all apps and notifications except Noise.';

export function sharingMenu(share, from, grantFocus = false) {
  const active = share.active;
  if (!active) return;
  removeSurface(share.menu);
  const menu = share.menu = el('div', '', 'sharing-menu');
  menu.popover = 'auto';
  menu.setAttribute('role','dialog');
  menu.setAttribute('aria-label','Sharing');
  const close = () => menu.hidePopover();
  menu.addEventListener('keydown', e => {
    if (e.key !== 'Escape' || e.isComposing) return;
    e.preventDefault();
    e.stopPropagation();
    close();
    if (from.isConnected) from.focus({preventScroll:true});
  });
  const row = (symbol, text, value, fn) => {
    const item = fn ? btn('', fn) : el('div');
    item.className = 'share-row';
    item.append(icon(symbol,16), el('span',text), el('small',value));
    menu.append(item);
    return item;
  };
  const heading = el('h3', 'Sharing ' + (active.title || 'screen') + (Number.isInteger(active.viewers) ? ' · ' + active.viewers + ' watching' : ''));
  heading.append(el('span',captureLabel(active),'share-path'));
  if (active.captureNotice) heading.append(el('span',active.captureNotice,'share-path'));
  const health = el('div', senderHealth(active).details, 'sender-health');
  health.dataset.grant = '';
  health.tabIndex = -1;
  menu.append(heading,health);
  if (active.mac) share.mac.menuControls(active, menu, row, close, heading);
  else captureControls(share, active, menu, row, close, from);
  menu.append(el('hr'));
  const stop = row('x','Stop sharing','', () => {
    if (active.mac && (share.active !== active || !menu.matches(':popover-open'))) return;
    close();
    share.stop();
  });
  stop.classList.add('danger');
  const key = keyLabel('golive');
  if (key) stop.querySelector('small').append(el('kbd',key));
  if (document.body.dataset.shareDetails === 'on' && active.diagnostics) {
    const details = el('details', '', 'share-diagnostics');
    details.append(el('summary', 'Sender statistics'), el('div', active.diagnostics));
    menu.append(details);
  }
  document.body.append(menu);
  menu.surfaceSource = from;
  window.NoiseShell.showFrom(menu, from);
  // Above its trigger (below when there is no room), inside the visible
  // view, no taller than it (it scrolls); placed again on every resize.
  const place = (again = false) => {
    if (!menu.matches(':popover-open')) return;
    if (again === true && (!from.isConnected || !from.getClientRects().length)) { menu.hidePopover(); return; }
    placePopup(menu, { anchor: from.getBoundingClientRect(), side: 'above-left', capHeight: true });
  };
  place();
  const resizes = new AbortController();
  followViewport(() => place(true), resizes.signal);
  if (active.mac) {
    const observer = new ResizeObserver(() => place(true));
    observer.observe(menu);
    resizes.signal.addEventListener('abort', () => observer.disconnect());
  }
  (grantFocus ? health : menu.querySelector('button:not(:disabled):not([hidden])')).focus();
  menu.addEventListener('toggle', e => { if (e.newState === 'closed') { resizes.abort(); removeSurface(menu); } });
}

function captureControls(share, active, menu, row, close, from) {
  const edit = mode => { close(); share.configure(active.channel, from, mode); };
  const supported = active.nativePending ? !!share.caps : !!active.peer?.pc;
  const change = row('win','Change source…','', () => edit('source'));
  change.disabled = !supported || !!active.switching || !!share.networkOffline;
  const options = active.options;
  const quality = row('chart','Quality', tier(options?.resolution || share.preferences.resolution) + (options?.fps || share.preferences.fps), () => edit('quality'));
  if (active.fpsWarning || (active.want4k60 && !active.promoted4k60)) {
    quality.querySelector('small').append(el('span', ' · ' + (active.fpsWarning ||
      (active.metrics?.hw === false ? 'At 30 fps while using software encoding'
        : active.slow4kEncode ? 'At 30 fps while the encoder needs more time per frame'
        : 'At 30 fps until the picture and connection are stable'))));
  }
  quality.querySelector('small').append(icon('right',14));
  quality.disabled = !supported || !!active.switching || !!share.networkOffline;
  if (share.networkOffline) change.title = quality.title = 'Reconnect before changing your stream';
  const sound = browserAudio(active);
  const browserSound = !active.nativePending && !!sound.track;
  const audioLabel = active.mutedAudio ? 'Muted' : active.nativePending
    ? (active.appAudioPaused ? 'App audio paused'
      : active.audioSource === 'custom' && options?.audioMode === 'app' ? (active.audioTitle ? active.audioTitle + ' only' : 'Another app only')
      : {app:'Shared app only',system:'All PC audio except Noise'}[options?.audioMode] || 'Off')
    : browserSound && sound.track.enabled && options?.audioMode !== 'off' ? sound.label : 'Off';
  const audio = row('vol','Audio',audioLabel, () => edit('audio'));
  audio.disabled = !supported || !!active.switching || (!active.nativePending && !browserSound);
  if (!active.nativePending && !browserSound) {
    audio.title = 'Choose Change source to select picture and sound together.';
    audio.querySelector('small').append(el('span',' · Change source to choose sound'));
  } else if (active.appAudioPaused) {
    audio.querySelector('small').append(el('span',' · Can resume when Noise follows a game'));
  } else if (active.audioNotice) audio.querySelector('small').append(el('span',' · '+active.audioNotice));
  audio.querySelector('small').append(icon('right',14));
  const { sourceRevision, stream, mutedAudio } = active;
  const soundAction = (label, mode) => {
    const item = row(mode === 'off' ? 'volx' : 'vol', label, '', () => {
      if (!menu.matches(':popover-open') || share.active !== active || active.switching ||
          active.sourceRevision !== sourceRevision || active.stream !== stream ||
          active.mutedAudio !== mutedAudio || active.options !== options) return;
      close();
      share.setStreamAudio(active, mode);
    });
    item.disabled = !supported || !!active.switching;
    return item;
  };
  if (mutedAudio === 'system') {
    if (active.gameAudioAvailable) soundAction('Share ' + active.title + ' audio only', 'app');
    const note = el('p', pcAudioWarning, 'audio-note');
    note.id = 'resume-pc-warning';
    soundAction('Resume all PC audio', 'system').setAttribute('aria-describedby', note.id);
    menu.append(note);
  } else if (mutedAudio === 'app' && (active.appAudioAvailable || active.source)) {
    soundAction('Restore app audio', 'app');
  } else if (mutedAudio === 'source' && browserSound) {
    soundAction('Restore stream audio', 'source');
  } else if (!mutedAudio && (active.appAudioPaused || (active.nativePending
      ? ['app','system'].includes(options?.audioMode) : browserSound && sound.track.enabled))) {
    soundAction('Mute stream audio', 'off');
  }
  if (!supported) change.title = quality.title = audio.title = 'This capture helper requires stopping and starting a new share';
  const preview = row('eye',active.preview === false ? 'Show preview' : 'Hide preview','', () => {
    active.preview = active.preview === false;
    close(); share.draw();
  });
  preview.disabled = !(active.stream || active.previewFrame || active.previewUrl);
  preview.title = preview.disabled ? 'This capture helper does not provide a local preview'
    : 'Only on this device. Pauses when Noise loses focus.';
}

// The page's theme colours for the bundled picker frame (it accepts plain
// colours only, and falls back to its own when text would be unreadable).
function frameTheme() {
  const style = getComputedStyle(document.body), params = new URLSearchParams();
  for (const k of ['bg0','bg1','bg2','bg4','line','line2','line3','fg','fg2','fg3','amber','amber-ink','amber-soft']) {
    const v = style.getPropertyValue('--' + k).trim();
    if (v) params.set(k, v);
  }
  return params.toString();
}

export function picker(share, channel, from, mode, confirm) {
  removeSurface(share.sheet);
  const active = share.active;
  const room = share.room(channel);
  const native = !!share.caps && (!active || active.nativePending);
  const diagnostics = document.body.dataset.shareDetails === 'on';
  // A live Windows share can take its sound from another app: the
  // catalogue (purpose audio) opens under the Audio choice, used only
  // when that choice is Another app.
  const audioPick = native && !!active?.live && mode === 'audio' && share.caps?.audioSourceSwitch === true;
  const sourcesShown = native && (['start','source'].includes(mode) || audioPick);
  // The Windows app shows its catalogue in a frame it serves itself: this
  // page never sees source titles or thumbnails, only the choice the user
  // confirmed inside the frame (its own Go live / Apply button).
  const framed = sourcesShown && /^https:\/\/[^/]+\/picker\.html$/.test(share.caps?.pickerFrame || '');
  const live = !!active?.live;
  const fixedRate = live && !native && !room?.streaming;
  const presetTable = native ? presets : webPresets();
  const opts = {...{preset:'Auto', resolution:1440, fps:60, bitrate:native ? 15 : 18, codec:'auto', audioMode:'app', cursor:false, maintainFps:true, hdr:false}, ...active?.options};
  const suggestion = native && !live ? share.nativeSuggestion?.(channel) : null;
  if (native && !live) opts.codec = suggestion?.codec || share.preferences?.codec || 'auto';
  if (native && !live) {
    // Match the browser share sheet. A saved cap, lower resolution or
    // non-default cadence should not be replaced by 1440p60 / 15 Mbps.
    const {resolution = 2160, fps = 60, bitrate = 0} = share.preferences || {};
    if (bitrate > 0 || resolution < 1440 || fps !== 60) {
      // Settings describe an upper bound. Only an explicit rate choice
      // in this sheet should bypass viewer and uplink adaptation.
      Object.assign(opts, {preset:'Custom', resolution, fps, adaptiveRate:true,
        bitrate:bitrate || (resolution <= 720 ? 8 : resolution <= 1080 ? 12 : resolution <= 1440 ? 15 : 30)});
    }
  }
  if (live) opts.codec = active.metrics?.codec || active.codec || opts.codec;
  if (native && !live && share.preferences?.audio === false) opts.audioMode = 'off';
  // Keep the user's choice across catalogue refreshes. A display has
  // no app of its own. Never widen app capture to system loopback.
  if (!native && mode === 'source' && share.audioToast?.isConnected && !active?.mutedAudio)
    opts.audioMode = 'source';
  let audioChoice = native && active?.appAudioPaused && mode === 'audio' ? 'app' : opts.audioMode;
  if (audioPick && active?.audioSource === 'custom' && opts.audioMode === 'app') audioChoice = 'custom';
  // Only the catalogue's own choice confirms: it is hidden for every other audio choice.
  const catalogue = () => !audioPick || audioChoice === 'custom';
  // Framed, the frame owns Cancel and Apply while Another app is chosen;
  // only its trusted Apply (the app's confirm) commits, never this page.
  let frameBase = '';
  const sheet = share.sheet = el('dialog','','stream-sheet');
  sheet.channel = channel;
  sheet.setAttribute('aria-labelledby','stream-sheet-title');
  sheet.innerHTML = `<header><h3 id="stream-sheet-title"></h3><button type="button" class="dismiss" aria-label="Close" aria-keyshortcuts="Escape"></button></header>
    <div class="share-body">
    <iframe class="source-frame" title="Capture sources" hidden></iframe><p class="frame-status" role="status" hidden></p>
    <div class="source-tabs"></div><div class="source-wrap"><div class="source-list" role="group" aria-label="Capture sources"></div></div>
    <div class="source-status" role="status"></div>
    <section class="share-quality"><h4 id="share-quality-title">Quality</h4><div class="share-presets" role="group" aria-labelledby="share-quality-title"></div><div class="share-custom"></div></section>
    <div class="share-estimate"></div><div class="share-opts"></div></div>
    <footer><small></small><button type="button" class="cancel">Cancel</button><button type="button" class="btn-accent submit"></button></footer>`;
  const q = s => sheet.querySelector(s);
  q('.dismiss').append(icon('x',16));
  const roomName = room?.name || 'this room';
  const remote = room?.tracks.find(t => t.kind === 'video' && t.rendition_of == null && t.member_id !== share.memberId());
  const notices = el('div', '', 'share-notices');
  q('h3').textContent = ({start:'Go live in ' + roomName,source:'Change source',quality:'Stream quality',audio:'Stream audio'})[mode];
  if (mode === 'source') {
    notices.append(el('small',captureLabel(active) + (opts.sourceRate && !fixedRate
      ? ' · Keeps your codec. Bitrate adjusts to the new source.'
      : ' · Keeps your codec and bitrate target.')));
  } else if (mode === 'start' && active?.captureNotice) {
    notices.append(el('small','Browser capture · ' + active.captureNotice,'capture-notice'));
  } else if (suggestion) {
    const notice = el('small',suggestion.notice,'capture-notice');
    notices.append(notice);
    if (navigator.mediaDevices?.getDisplayMedia) {
      notice.append(' ',btn('Use browser capture instead', () => {
        if (closed || accepted || !sheet.open) return;
        accepted = true;
        sheet.close();
        confirm({browserCapture:true, reason:suggestion.reason,
          notice:suggestion.reason === 'native_retry' ? 'Native ' + suggestion.failed + ' could not start.' :
            'Your preferred codec is unavailable on this NVIDIA encoder.'});
      },'grant-warning'));
    }
  }
  if (remote) notices.append(el('small', (room.members.get(remote.member_id) || 'Another member') + ' is also live.'));
  if (notices.childElementCount) q('.share-body').prepend(notices);
  q('footer small').append(icon('shield',16), 'People who can open ' + roomName + ' can watch without joining.');
  if (room?.streaming && ['source','start'].includes(mode)) q('footer small').append(' The room sees the source name.');
  q('.submit').append(icon('radio',16), mode === 'start' ? 'Go live' : 'Apply', el('kbd','Enter'));
  let source = audioPick ? null : active?.source, list = [], kind = 'all', urls = [], revision = 0, closed = false, accepted = false, frameFailed = false, timer;
  const bridge = window.__noiseDesktop;
  const pickerSession = sourcesShown ? (audioPick ? bridge.openSharePicker({purpose:'audio'}) : bridge.openSharePicker()) : null;
  // The system picker belongs to the same desktop owner as the catalogue.
  // On a different server it would fail again even with a fresh gesture.
  pickerSession?.catch(error => {
    if (error?.message !== 'Inactive server' || !sheet.open || share.sheet !== sheet) return;
    sheet.close();
    share.error = {channel, text:INACTIVE_SHARE_MESSAGE};
    share.announce?.(INACTIVE_SHARE_MESSAGE);
    share.draw();
  });
  const clearUrls = () => { urls.forEach(URL.revokeObjectURL); urls = []; };
  const frameStatus = q('.frame-status');
  // Until the frame is there to offer it (a frame that never loads, a
  // blocked or missing bundle), this page offers the Windows picker itself.
  const frameFallback = text => {
    frameStatus.hidden = false;
    // The Windows picker chooses a picture, not an app's sound.
    if (audioPick) frameStatus.replaceChildren(text);
    else frameStatus.replaceChildren(text + ' · ', btn('Use the Windows picker', () => submit(true), 'system-picker'));
  };
  const onPicker = e => pickerSession?.then(id => {
    if (closed || e.detail?.pickerId !== id) return;
    if (e.detail.action === 'ready') frameStatus.hidden = true;
    // Audio comes only from an app chosen in the catalogue: no Windows picker.
    else if (e.detail.action === 'system') { if (!audioPick) submit(true); }
    else if (e.detail.action === 'confirm') {
      if (!audioPick) submit();
      else if (audioChoice === 'custom') submitAudio();
    }
    else if (e.detail.action === 'cancel') sheet.close();
  }).catch(()=>{});
  if (framed) addEventListener('noise-desktop-picker', onPicker);
  sheet.onclose = () => { removeEventListener('noise-desktop-picker', onPicker); pickerSession?.then(id=>bridge.closeSharePicker(id)).catch(()=>{}); closed = true; clearTimeout(timer); clearUrls(); if (!accepted) confirm(null); removeSurface(sheet);
    if (!document.querySelector('dialog[open]') && from?.isConnected && from.checkVisibility()) from.focus({preventScroll:true}); };
  q('.dismiss').onclick = q('.cancel').onclick = () => sheet.close();
  async function submit(system = false) {
    if (!system && q('.submit').disabled) return;
    if (audioPick) return submitAudio();
    let sourceHandle;
    if (framed && !system) {
      // The frame holds the selection; the app returns the handle with the
      // chosen source's kind and title only.
      try {
        const chosen = await bridge.selectShareSource(await pickerSession);
        sourceHandle = chosen.handle; source = {kind:chosen.kind, title:chosen.title};
      } catch (e) {
        frameFallback((typeof e === 'string' ? e : e?.message) || 'Source unavailable · choose again');
        return;
      }
    } else if (sourcesShown && !system) {
      try { sourceHandle = await bridge.selectShareSource(await pickerSession,source.id); }
      catch { q('.source-status').textContent = 'Source unavailable · choose again'; return; }
    }
    if (closed || !sheet.open) return;
    // The private picker only reveals the source kind at confirmation.
    if (framed && !system && source?.kind === 'screen' && opts.audioMode === 'app') opts.audioMode = 'off';
    // App audio stays requested for the Windows picker too: the app answers
    // Off with "App audio unavailable for this source" when it cannot prove
    // the chosen window's process.
    accepted = true; sheet.close();
    confirm({...opts, source:system ? null : source, sourceHandle, systemPicker:system});
  }
  // Another app: the chosen app's handle once, for this change only; its
  // title is what the menu shows. Any other choice returns to the share's
  // own binding (no handle).
  async function submitAudio() {
    let audioSourceHandle = null, audioSource = null;
    if (audioChoice === 'custom') {
      try {
        if (!framed && !source) return;
        const id = await pickerSession;
        const chosen = framed ? await bridge.selectShareSource(id) : await bridge.selectShareSource(id, source?.id);
        audioSourceHandle = typeof chosen === 'string' ? chosen : chosen?.handle;
        if (!audioSourceHandle) throw Error('Source unavailable · choose again');
        audioSource = {title: (typeof chosen === 'object' && chosen.title) || source?.title || ''};
      } catch (e) {
        // An expired or withdrawn choice: the person picks the app again.
        showCatalogue();
        if (framed) frameFallback('Choose the app again in the list');
        else q('.source-status').textContent = 'Source unavailable · choose again';
        return;
      }
    }
    if (closed || !sheet.open) return;
    accepted = true; sheet.close();
    confirm({...opts, audioMode: audioChoice === 'custom' ? 'app' : opts.audioMode, audioSourceHandle, audioSource});
  }
  q('.submit').onclick = () => submit();
  sheet.onkeydown = e => {
    // Framed, only the frame's own Go live confirms a source.
    if (e.key === 'Enter' && !e.isComposing && !(framed && !audioPick) && !e.target.closest('button,select') && !q('.submit').disabled) {
      e.preventDefault(); submit();
    }
  };
  function field(parent, name, key, values) {
    const label = el('label',name + ' '), select = el('select');
    for (const [value,text] of values) select.add(new Option(text, value));
    select.value = String(opts[key]);
    select.onchange = () => {
      opts[key] = typeof opts[key] === 'number' ? Number(select.value) : select.value;
      if (key === 'bitrate') opts.adaptiveRate = opts.sourceRate = false;
      update();
    };
    label.append(select); parent.append(label);
    return select;
  }
  const presetsBox = q('.share-presets');
  for (const [name,[resolution,fps,bitrate]] of Object.entries(presetTable)) {
    const b = btn('', () => {
      if (name === 'Custom') opts.preset = name;
      else Object.assign(opts, {preset:name,resolution,fps,adaptiveRate:false,sourceRate:false,
        bitrate:fixedRate ? active.options.bitrate : bitrate});
      update();
    });
    if (fixedRate && name !== 'Custom' && bitrate !== active.options.bitrate) {
      b.disabled = true; b.title = 'Start a new share to change the host bitrate target';
    }
    b.dataset.preset = name;
    const label = {'720p30':'Data saver', '1080p60':'Balanced', Auto:'High'}[name];
    b.append(el('b', label || name));
    if (label) {
      const target = resolution + 'p' + fps;
      b.append(el('small', target));
      b.setAttribute('aria-label', label + ' ' + target);
    }
    presetsBox.append(b);
  }
  const custom = q('.share-custom');
  const codecs = native ? share.caps.codecs : active?.live ? [active.codec] : [...new Set((globalThis.RTCRtpSender?.getCapabilities('video')?.codecs || []).map(c=>c.mimeType.split('/')[1].toLowerCase()).filter(c=>['h264','h265','vp8','vp9','av1'].includes(c)))];
  if (!live && !codecs.includes(opts.codec)) opts.codec = 'auto';
  const codec = field(custom,'Codec','codec',[...new Set(['auto',...codecs])].map(c => [c,c.toUpperCase()]));
  codec.disabled = live;
  if (live) codec.title = 'Start a new share to change codec';
  field(custom,'Resolution','resolution',[720,1080,1440,2160].map(v=>[v,tier(v)]));
  field(custom,'Frame rate','fps',[30,60,120].map(v=>[v,v+' fps']));
  const rateChoices = native ? [5,8,10,12,15,20,30,50] : [2,5,8,10,12,15,18,20,30];
  const rateField = field(custom,'Bitrate','bitrate',[...new Set([...rateChoices,opts.bitrate])].sort((a,b)=>a-b).map(v=>[v,v+' Mbps']));
  rateField.disabled = fixedRate;
  if (fixedRate) rateField.title = 'This host accepts bitrate at the start of a share';
  const optsBox = q('.share-opts');
  const audioBox = el('div','','share-audio');
  optsBox.append(audioBox);
  const audio = field(audioBox,'Audio','audioMode',native
    ? [['off','Off'],['app','Shared app only'],...(audioPick ? [['custom','Another app']] : []),['system','All PC audio']]
    : [['off','Off'],['source','Source audio']]);
  const explanation = el('div','','share-audio-detail');
  const scope = el('span');
  const mic = el('small','Your mic stays separate in voice chat.');
  explanation.id = 'share-audio-detail';
  explanation.setAttribute('role','status');
  explanation.append(scope, mic);
  audioBox.append(explanation);
  audio.setAttribute('aria-describedby',explanation.id);
  audio.onchange = () => { audioChoice = audio.value; update(); };
  const currentSound = browserAudio(active).track;
  if (currentSound && mode !== 'source') {
    currentSound.addEventListener('ended',updateAudio,{once:true});
    sheet.addEventListener('close',()=>currentSound.removeEventListener('ended',updateAudio),{once:true});
  }
  function updateAudio() {
    // The quality sheet has no audio selector. Keep the current binding
    // even if the source came from game follow rather than this picker.
    if (mode === 'quality') return;
    const sound = browserAudio(active);
    // Choosing another app's sound keeps the shared picture's own source.
    const shared = audioPick ? active?.source : source, sharedFramed = framed && !audioPick;
    const screen = !sharedFramed && shared?.kind === 'screen';
    const changing = mode === 'source';
    const unavailable = !native && !changing && !sound.track;
    const followedApp = !changing && !shared && active?.appAudioAvailable === true;
    audio.options[1].disabled = native ? !sharedFramed && !followedApp && (!shared || screen) : unavailable;
    audio.options[1].text = native ? (!sharedFramed && shared && !screen ? shared.title + ' only' : 'Shared app only')
      : changing ? 'Ask for audio' : sound.label;
    if (audioChoice === 'custom') opts.audioMode = 'app';
    else opts.audioMode = audioChoice !== 'system' && audio.options[1].disabled ? 'off' : audioChoice;
    audio.value = audioChoice === 'custom' ? 'custom' : opts.audioMode;
    audio.disabled = unavailable;
    const detail = unavailable ? 'No audio was included. Choose a tab with audio in the browser picker.'
      : audioChoice === 'custom' ? 'Viewers hear only the app you choose. The picture stays the same.'
      : opts.audioMode === 'system' ? pcAudioWarning
      : opts.audioMode === 'app' && mode === 'audio' && active?.appAudioPaused
        ? 'App audio stopped. It can resume when Noise follows a game. Choose Off to keep it muted.'
      : opts.audioMode === 'app' ? (framed
        ? 'Viewers hear the selected app. Full screens share video only.'
        : 'Viewers hear only this app, including its other windows.')
      : opts.audioMode === 'source' ? (changing
        ? 'Enable audio in the browser picker if offered.'
        : sound.tab ? 'Viewers hear only the shared tab.' : 'Viewers hear the audio you allowed in the browser picker.')
      : screen ? 'Video only. Choose All PC audio to include sound.'
      : 'Video only. Viewers hear no sound from the share.';
    if (scope.textContent !== detail) scope.textContent = detail;
    audioBox.classList.toggle('all-audio', opts.audioMode === 'system');
    if (audioPick) showCatalogue();
  }
  // W91 for the audio sheet: the list keeps its place (so nothing moves)
  // and is unavailable until Another app; Cancel and Apply stay in the
  // footer, Apply only once an app is chosen.
  function showCatalogue() {
    const on = catalogue();
    const parts = framed ? [q('.source-frame')] : [q('.source-tabs'), q('.source-wrap')];
    for (const part of parts) { part.inert = !on; part.style.opacity = on ? '' : '.45'; }
    q('.submit').hidden = false;
    if (framed) {
      // The frame's own Cancel then Apply take over in place of these,
      // which keep their place so nothing moves. If the picker failed to
      // open, keep the host footer's Cancel (and disabled Apply) visible.
      const frameOwned = on && !frameFailed;
      for (const b of [q('.cancel'), q('.submit')]) b.style.visibility = frameOwned ? 'hidden' : '';
      q('.submit').disabled = on;
      if (frameFailed) {
        if (on) frameFallback('Sources unavailable');
        else frameStatus.hidden = true;
      }
      const frame = q('.source-frame'), next = frameBase && frameBase + '&armed=' + (on ? 1 : 0);
      // A fragment change only: the same frame document, its list and choice.
      if (next && frame.getAttribute('src') !== next) frame.src = next;
    } else q('.submit').disabled = on && !source;
  }
  function check(name,key) {
    const label = el('label'), box = el('input'); box.type = 'checkbox'; box.checked = opts[key];
    box.onchange = () => { opts[key] = box.checked; update(); };
    label.append(box,name); optsBox.append(label);
    return box;
  }
  const cursor = check('Show cursor','cursor');
  if (!native && !navigator.mediaDevices?.getSupportedConstraints?.().cursor) { cursor.disabled = true; cursor.title = 'Cursor capture is controlled by this browser'; }
  const motion = check('Prioritize frame rate','maintainFps');
  const hdr = check('HDR','hdr');
  const tabs = q('.source-tabs'), strip = q('.source-list');
  const tabButtons = Object.keys(kinds).map(k => {
    const b = btn('', () => { kind = k; renderSources(true); });
    tabs.append(b); return b;
  });
  const fallback = btn('Use the Windows picker', () => submit(true),'system-picker');
  const pickerLink = el('span','Not listed? ','picker-link'); pickerLink.append(fallback);
  if (!audioPick) tabs.append(pickerLink);
  const more = btn('›', () => strip.scrollBy({left:strip.clientWidth,behavior:'smooth'}),'sources-next');
  more.setAttribute('aria-label','More sources'); q('.source-wrap').append(more);
  strip.onkeydown = e => {
    const names = ['ArrowLeft','ArrowRight','Home','End'];
    if (!names.includes(e.key)) return;
    const buttons = [...strip.querySelectorAll('button')], i = buttons.indexOf(e.target);
    if (i < 0) return;
    e.preventDefault();
    const next = e.key === 'Home' ? 0 : e.key === 'End' ? buttons.length-1 : Math.max(0,Math.min(buttons.length-1,i+(e.key === 'ArrowLeft' ? -1 : 1)));
    buttons[next].focus(); buttons[next].click();
  };
  function renderSources(resetScroll = false) {
    const oldFocus = strip.contains(document.activeElement) && document.activeElement.dataset.id;
    const focusAt = oldFocus ? [...strip.children].findIndex(b => b.dataset.id === oldFocus) : -1;
    const left = resetScroll ? 0 : strip.scrollLeft;
    const matches = list.filter(s => kind === 'all' || s.kind === kind);
    const previousId = source?.id;
    // Another app is only the person's own choice: never the first app, and
    // never a different app in place of one that went away.
    source = matches.find(s => s.id === previousId) || (audioPick ? null : matches[0]);
    tabButtons.forEach((b,i) => {
      const k = Object.keys(kinds)[i];
      b.replaceChildren(...(symbols[k] ? [icon(symbols[k],14)] : []),kinds[k],el('small', String(k === 'all' ? list.length : list.filter(s=>s.kind===k).length)));
      b.setAttribute('aria-pressed', String(kind === k));
    });
    clearUrls(); strip.replaceChildren();
    for (const s of matches) {
      const b = btn('', () => {
        source = s;
        for (const other of strip.children) other.setAttribute('aria-pressed',String(other===b));
        update();
      },'capture-source');
      b.dataset.id = s.id; b.setAttribute('aria-pressed',String(s === source));
      const image = el('img'); image.alt = '';
      const url = jpegUrl(s.jpeg);
      if (url) { urls.push(url); image.src = url; }
      const label = el('span'); label.append(icon(symbols[s.kind],14),el('b',s.title),el('small',s.width+'×'+s.height+(s.fps ? ' · '+s.fps+' fps' : '')));
      b.append(image,label); strip.append(b);
    }
    const shown = Math.min(matches.length,innerWidth <= 600 ? 1 : 3);
    q('.source-status').textContent = matches.length ? '' : 'No sources in this category';
    more.hidden = matches.length <= shown;
    strip.onscroll = () => {more.disabled = strip.scrollLeft + strip.clientWidth >= strip.scrollWidth - 2;};
    strip.scrollLeft = left;
    strip.onscroll();
    if (oldFocus) {
      const card = [...strip.children].find(b=>b.dataset.id === oldFocus);
      if (card) card.focus({preventScroll:true});
      // The focused app went away: focus (not select) its neighbour, else the tab.
      else if (audioPick) (strip.children[Math.min(Math.max(focusAt,0),strip.children.length-1)] || tabButtons[Object.keys(kinds).indexOf(kind)])?.focus({preventScroll:true});
    }
    if (previousId !== source?.id || !q('.share-estimate').childElementCount) update();
    q('.submit').disabled = sourcesShown && catalogue() && !source;
  }
  async function refresh() {
    try {
      const r = await window.__noiseDesktop.listShareSources(await pickerSession);
      if (closed || !sheet.open) return;
      list = r.sources.slice(0,64); renderSources();
    } catch { if (!closed) { list = []; renderSources(); q('.source-status').textContent = 'Sources unavailable · use the Windows picker'; } }
    if (!closed && sheet.open) timer = setTimeout(refresh,3000);
  }
  function update() {
    [...presetsBox.children].forEach(b=>b.setAttribute('aria-pressed',String(b.dataset.preset===opts.preset)));
    custom.hidden = opts.preset !== 'Custom';
    [...custom.querySelectorAll('select')].forEach((s,i)=>s.value = String(opts[['codec','resolution','fps','bitrate'][i]]));
    hdr.disabled = live || !native || !share.caps?.hdr || !['av1','auto'].includes(opts.codec);
    if (hdr.disabled && !live) opts.hdr = hdr.checked = false;
    motion.parentElement.hidden = mode === 'audio' || (!diagnostics && custom.hidden);
    optsBox.hidden = mode === 'quality' && motion.parentElement.hidden;
    hdr.parentElement.hidden = mode === 'quality' || mode === 'audio' || (hdr.disabled && !hdr.checked && !diagnostics);
    cursor.parentElement.hidden = mode === 'quality' || mode === 'audio' || (cursor.disabled && !diagnostics);
    hdr.title = live ? 'Start a new share to change HDR' : hdr.disabled ? 'HDR requires native 10-bit PQ AV1 capture' : '10-bit PQ AV1';
    updateAudio();
    const estimate = q('.share-estimate');
    const pipeline = el('div','','pipeline');
    const path = el('strong',native ? 'Native GPU capture' : 'Browser capture'); if (native) path.prepend(icon('zap',14));
    const codecLabel = el('span', native ? share.caps.encoder + ' ' + (opts.codec === 'auto' ? share.caps.codecs[0] : opts.codec).toUpperCase() : (active?.codec || opts.codec).toUpperCase(), 'codec-estimate');
    pipeline.append(path,el('span',(source?.fps ? source.fps + ' → ' : '') + opts.fps + ' fps'),
      codecLabel,
      el('span',opts.preset + ': ' + tier(opts.resolution) + opts.fps + ' · target ' + opts.bitrate + ' Mbps'));
    const allocation = el('div','Allocator preview unavailable'), decoders = el('div','Decoder reports unavailable');
    const foot = el('div','','decode-estimate'); foot.append(decoders,el('small','estimates until you’re live'));
    estimate.hidden = !diagnostics || mode !== 'start';
    estimate.replaceChildren(pipeline,allocation,foot);
    const rev = ++revision;
    if (mode !== 'start') return;
    share.previewShare(channel, {...opts}, native).then(({preview:p, order}) => {
      if (closed || rev !== revision) return;
      const selected = order[0];
      codecLabel.textContent = selected
        ? (native ? share.caps.encoder + ' ' : '') + (opts.codec === 'auto' ? 'Auto · ' : '') + selected.toUpperCase()
        : 'No supported encoder';
      if (!selected) {
        estimate.hidden = false;
        estimate.replaceChildren(el('div', 'No supported encoder for this selection.', 'grant-warning'));
        return;
      }
      if (!p) return;
      // Long lists name two and count the rest (rc.3, W22): "Mara, Jules and 14 others".
      const names = ids => {
        const all = ids.map(id=>room.members.get(id)||'Member');
        if (all.length <= 3) return all.length > 1 ? all.slice(0,-1).join(', ')+' and '+all.at(-1) : all.join('');
        return all.slice(0,2).join(', ')+' and '+(all.length-2)+' others';
      };
      const budget = p.budget_kbps == null ? 'unlimited' : rate(p.budget_kbps);
      const current = (p.current_streams || []).map(s=>names([s.publisher])+' '+rate(s.grant_kbps)+' × '+s.copies).join(', ');
      allocation.replaceChildren(el('span','Grants now '+rate(p.current_kbps)+'/'+budget+' Mbps'+(current?' ('+current+')':'')));
      if (p.assumed_viewers.length) {
        allocation.append(el('span','with '+names(p.assumed_viewers)+' watching you: '+rate(p.projected_kbps)+'/'+budget));
        allocation.append(el('span','Your grant '+rate(p.grant_kbps)+' Mbps per copy · '+rate(p.forwarded_kbps)+' Mbps forwarded'));
      } else {
        allocation.append(el('span','No viewers in the estimate'));
      }
      if (p.budget_kbps > 0) {
        const meter = el('span','','grant-meter'); meter.title = 'Projected allocator grants';
        const now = el('i'), extra = el('i'); now.style.width = 100*p.current_kbps/p.budget_kbps+'%'; extra.style.width = 100*Math.max(0,p.projected_kbps-p.current_kbps)/p.budget_kbps+'%';
        meter.append(now,extra); allocation.append(meter);
      }
      if (p.consequence) {
        const c = p.consequence;
        allocation.append(el('span','If '+names([c.viewer])+' also watches: '+(p.grant_kbps===c.own_kbps?'you stay at ':'your grant drops '+rate(p.grant_kbps)+' → ')+rate(c.own_kbps)+', '+names([c.publisher])+'’s stream drops '+rate(c.before_kbps)+' → '+rate(c.after_kbps)+' Mbps','grant-warning'));
      }
      const reports = p.decoders.map((d,i) => ({
        member_id: d.member_id,
        state: p.decoder_states?.[selected]?.[i] ?? (p.codec === selected ? d.state : 'unknown'),
      }));
      decoders.replaceChildren();
      for (const state of ['hardware','software','unsupported','unknown']) {
        const ids = reports.filter(d=>d.state === state).map(d=>d.member_id);
        if (!ids.length) continue;
        const report = el('span',names(ids)+': '+({hardware:selected.toUpperCase()+' hw decode',software:'software decode',unsupported:'unsupported',unknown:'not reported'}[state]),state==='hardware'?'hw':'');
        if (state === 'hardware') report.prepend(icon('check',14));
        decoders.append(report);
      }
      // Some rooms have no common native codec. Switching paths needs a real
      // click and a new source choice. Never reuse the native picker handle.
      if (native && reports.some(d => d.state === 'unsupported') && navigator.mediaDevices?.getDisplayMedia) {
        const switchCapture = btn('Choose a compatible source with browser capture', () => {
          if (closed || accepted || !sheet.open) return;
          accepted = true;
          sheet.close();
          confirm({browserCapture:true});
        }, 'grant-warning');
        if (!diagnostics) {
          estimate.hidden = false;
          foot.replaceChildren(el('span', 'Some viewers can’t play this stream.'));
          estimate.replaceChildren(foot);
        }
        foot.append(switchCapture);
      }
    }).catch(()=>{});
  }
  for (const s of ['.source-tabs','.source-wrap','.source-status']) q(s).hidden = !sourcesShown || framed;
  // The Audio choice above the list, where it stays.
  if (audioPick) { if (notices.isConnected) notices.after(optsBox); else q('.share-body').prepend(optsBox); }
  q('.share-quality').hidden = mode === 'audio';
  audioBox.hidden = mode === 'quality';
  sheet.surfaceSource = from; document.body.append(sheet); sheet.showModal();
  q('.submit').disabled = sourcesShown && !framed && catalogue();
  update();
  if (framed) {
    const frame = q('.source-frame');
    frame.hidden = false;
    // The frame carries the sheet's Go live / Apply; the audio sheet's
    // Apply stays in the footer.
    q('.submit').hidden = !audioPick;
    frameFallback('Loading sources');
    pickerSession.then(() => {
      if (closed) return;
      const url = share.caps.pickerFrame + '#' + frameTheme() + '&action=' + (mode === 'start' ? 'golive' : 'apply') + (audioPick ? '&purpose=audio' : '');
      if (audioPick) { frameBase = url; showCatalogue(); } else frame.src = url;
    }, () => {
      if (closed) return;
      frameFailed = true;
      frame.hidden = true;
      if (audioPick) showCatalogue();
      if (catalogue()) frameFallback('Sources unavailable');
    });
    if (audioPick) audio.focus(); else frame.focus();
  } else if (sourcesShown) { refresh(); if (audioPick) audio.focus(); else tabButtons[0].focus(); } else q('.submit').focus();
}

// A peer may report several video records for the same MID. A frame on a
// replacement SSRC wins immediately. Padding alone must not replace a
// previously active stream or reset its stall timers.
export function selectVideoRtp(records, state, outbound = false) {
  const counters = new Map();
  let selected = null, best = -1;
  for (const s of records) {
    if (s.type !== (outbound ? 'outbound-rtp' : 'inbound-rtp') || s.kind !== 'video' || s.isRemote) continue;
    const stored = state.counters?.get(s.id);
    const last = stored?.ssrc === s.ssrc ? stored : undefined;
    // Do not move a retired SSRC's baseline backwards on a late poll.
    // The following fresh poll would otherwise look like new video.
    const stale = last && s.timestamp <= last.timestamp;
    const frames = (outbound ? s.framesEncoded : s.framesDecoded) ?? 0;
    const bytes = (outbound ? s.bytesSent : s.bytesReceived) ?? 0;
    counters.set(s.id, stale ? last : {frames, bytes, timestamp:s.timestamp, ssrc:s.ssrc});
    const retained = s.id === state.id;
    const rank = !stale && frames > (last?.frames ?? 0) ? 4 : retained && frames > 0 ? 3 :
      !stale && bytes > (last?.bytes ?? 0) ? 2 : frames > 0 ? 1 : 0;
    const score = rank * 2 + Number(retained);
    if (score > best) { selected = s; best = score; }
  }
  if (selected) {
    // A stats poll can temporarily omit a retired SSRC. Keep its baseline
    // for one more poll so a stalled current stream isn't displaced by an
    // old frame count. Bound the extra history under SSRC churn.
    if (state.counters) {
      let carried = 0;
      for (const [id,last] of state.counters) {
        if (counters.has(id) || last.missed) continue;
        counters.set(id,{...last,missed:true});
        if (++carried === 16) break;
      }
    }
    state.counters = counters;
    state.id = selected.id;
  }
  return selected;
}

// During ICE restarts a nominated pair from the previous transport may
// coexist with the new one. Only infer the pair when the link is absent
// and the report gives us one unambiguous alternative.
export function videoCandidatePair(report, rtp) {
  let transport = report.get(rtp?.transportId);
  if (!rtp?.transportId) {
    const transports = Array.from(report.values()).filter(s => s.type === 'transport');
    if (transports.length > 1) return null;
    transport = transports[0];
  }
  const transportId = rtp?.transportId ?? transport?.id;
  const usable = p => p?.type === 'candidate-pair' &&
    (p.state == null || p.state === 'succeeded' || p.state === 'in-progress') &&
    (!transportId || !p.transportId || p.transportId === transportId) &&
    !(rtp?.timestamp - p.timestamp >= 4000);
  if (transport?.selectedCandidatePairId) {
    const pair = report.get(transport.selectedCandidatePairId);
    return usable(pair) ? pair : null;
  }
  // An explicitly selected pair can be undergoing another connectivity
  // check. A nomination alone does not provide the same assurance.
  const pairs = Array.from(report.values()).filter(p => usable(p) &&
    (!rtp?.transportId || p.transportId === rtp.transportId) && (p.selected || !p.state || p.state === 'succeeded'));
  const selected = pairs.filter(p => p.selected);
  const candidates = selected.length ? selected : pairs.filter(p => p.nominated);
  return candidates.length === 1 ? candidates[0] : null;
}

// Fixed propagation delay doesn't require extra jitter buffering. On a
// longer path require sustained, low-jitter delivery before shortening it.
export function updateVideoPlayout(view) {
  const { videoReceiver, stats } = view;
  if (!videoReceiver || !stats) return;
  const previous = view.playoutMs ?? 50;
  const tight = previous === 25;
  const short = stats.rtt <= (tight ? 18 : 12) && stats.jitterMs <= (tight ? 12 : 7);
  const recent = view.sampleWindow?.slice(-2);
  const live = s => s.dtMs >= 750 && s.dtMs < 2500 &&
    s.received > 0 && s.decoded > 0 && s.freezes === 0;
  const active = recent?.length === 2 && recent.every(live);
  const clean = active && recent.every(s => s.lost === 0);
  const steady = active && stats.rtt <= (tight ? 70 : 60) && stats.jitterMs <= (tight ? 8 : 5);
  // Serialization of a large video frame on a narrow link raises RTP
  // packet jitter even when complete frames arrive at a steady cadence.
  // Keep at least twice the measured jitter and require no frame drops.
  // Fractional 24 fps and the phase of a ~1 second poll can leave 23
  // complete frames in a healthy sample. Still reject a sustained 22 fps.
  const fullRate = s => s.dropped === 0 && s.decoded * 1000 >= 22.5 * s.dtMs;
  const flowing = active && Number.isFinite(stats.dropped) && recent.every(fullRate);
  // Avoid starting a steady stream with several seconds of excess delay.
  // A single interval is sufficient only with measured, uninterrupted video
  // and a small fraction of the short buffer consumed by packet jitter.
  const early = recent?.length === 1 && live(recent[0]) && fullRate(recent[0]) &&
    stats.dropped === 0 && recent[0].lost === 0 && stats.rtt <= 60 && stats.jitterMs <= 4;
  const smooth = flowing && stats.rtt <= (tight ? 45 : 35) && stats.jitterMs <= (tight ? 12 : 10);
  // An isolated loss can stay in the five-sample diagnostics window
  // for several seconds after repair. Return after one clean interval if
  // cadence held throughout, otherwise require two. Repeated loss always
  // keeps the extra margin.
  // An isolated loss report can arrive after RTX already repaired the picture.
  // Don't add another 25 ms on a stable short buffer if playback never broke.
  const continuous = tight && flowing && view.sampleWindow.length >= 3 &&
    recent[0].lost === 0 && stats.jitterMs <= 5 && stats.recentDropped === 0;
  const recovered = steady && stats.recentLoss > 0 &&
    (clean || (flowing && recent[1].lost === 0) || continuous) &&
    view.sampleWindow.filter(s => s.lost > 0).length === 1;
  const healthy = stats.playbackState === 'active' &&
    Number.isFinite(stats.rtt) && Number.isFinite(stats.jitterMs) &&
    (recovered || (stats.recentLoss === 0 && (short || early || (clean && (steady || smooth)))));
  const target = healthy ? 25 : 50;
  if (target === previous) return;
  for (const [key,value] of [['jitterBufferTarget',target],['playoutDelayHint',target / 1000]]) {
    if (!(key in videoReceiver)) continue;
    try {
      videoReceiver[key] = value;
      view.playoutMs = target;
    } catch { /* The other hint can still be supported. */ }
  }
}

// Compute one watch leg's measured rates and stall state independently of the room UI.
export function recordReceiverSample(view, report, { blocked, wallNow = Date.now() }) {
  const inbound = selectVideoRtp(report.values(), view.receiverSelection ||= {});
  const pair = videoCandidatePair(report, inbound);
  const codec = inbound?.codecId && report.get(inbound.codecId);
  const publication = view.publication || view.track;
  const previous = view.prev;
  const sameId = !!(inbound && previous?.id === inbound.id && previous.ssrc === inbound.ssrc);
  // Ignore duplicate or out-of-order cached stats replies for the same stream
  // so zero-dt samples never wipe bitrate or flip stall state.
  if (sameId && Number.isFinite(inbound.timestamp) && Number.isFinite(previous.at) && inbound.timestamp <= previous.at) {
    return;
  }
  // A replaced track can retain its stats id. Rebase counters without
  // manufacturing a zero-throughput interval or carrying prior losses.
  const sameStream = sameId &&
    !(inbound.bytesReceived < previous.bytes || inbound.framesDecoded < previous.decoded ||
      inbound.packetsReceived < previous.received);
  const dtMs = sameStream && inbound.timestamp > previous.at ? inbound.timestamp - previous.at : 0;
  let mbps = null;
  let bytesDelta = 0, freezesDelta = 0, freezesDurDelta = 0, framesDecodedDelta = 0, decodeTimeDelta = 0, droppedDelta = 0, lostDelta = 0, receivedDelta = 0, keyFramesDelta = 0, pausesDelta = 0;
  const hasBytes = Number.isFinite(inbound?.bytesReceived);
  const bytesReceived = hasBytes ? Math.max(0, inbound.bytesReceived) : 0;
  const hasLost = Number.isFinite(inbound?.packetsLost);
  const hasReceived = Number.isFinite(inbound?.packetsReceived);
  const lost = hasLost ? Math.max(0, inbound.packetsLost) : 0;
  const received = hasReceived ? Math.max(0, inbound.packetsReceived) : 0;
  const totalFreezes = Number.isFinite(inbound?.freezeCount) ? inbound.freezeCount : 0;
  const totalFreezesDur = Number.isFinite(inbound?.totalFreezesDuration) ? inbound.totalFreezesDuration : 0;
  const hasDecodedCounter = Number.isFinite(inbound?.framesDecoded);
  const framesDecoded = hasDecodedCounter ? Math.max(0, inbound.framesDecoded) : 0;
  const totalDecodeTime = Number.isFinite(inbound?.totalDecodeTime) ? inbound.totalDecodeTime : 0;
  const framesDropped = Number.isFinite(inbound?.framesDropped) ? Math.max(0, inbound.framesDropped) : 0;
  const keyFramesDecoded = Number.isFinite(inbound?.keyFramesDecoded) ? Math.max(0, inbound.keyFramesDecoded) : null;
  const totalPauses = Number.isFinite(inbound?.pauseCount) ? Math.max(0, inbound.pauseCount) : 0;
  const firstSampleAt = sameStream && Number.isFinite(previous.firstSampleAt) ? previous.firstSampleAt : (inbound ? inbound.timestamp : wallNow);
  let lastDecodedAt = sameStream ? previous.lastDecodedAt : null;
  let lastBytesAt = sameStream ? previous.lastBytesAt : null;
  if (inbound && dtMs > 0) {
    bytesDelta = Math.max(0, bytesReceived - previous.bytes);
    // A long poll gap invalidates rate averages, but does not mean an
    // unchanged decode counter has just advanced on a static screen.
    if (dtMs < 4000 && hasBytes && previous.hasBytes) mbps = (bytesDelta * 8) / (dtMs * 1000);
    freezesDelta = Math.max(0, totalFreezes - previous.freezes);
    freezesDurDelta = Math.max(0, totalFreezesDur - previous.freezesDur);
    framesDecodedDelta = Math.max(0, framesDecoded - previous.decoded);
    decodeTimeDelta = Math.max(0, totalDecodeTime - previous.decodeTime);
    droppedDelta = Math.max(0, framesDropped - previous.dropped);
    lostDelta = Math.max(0, lost - previous.lost);
    receivedDelta = Math.max(0, received - previous.received);
    keyFramesDelta = keyFramesDecoded != null && previous.keyFrames != null ? Math.max(0, keyFramesDecoded - previous.keyFrames) : 0;
    pausesDelta = Math.max(0, totalPauses - previous.pauses);
  }
  if (inbound) {
    if ((sameStream && framesDecodedDelta > 0) || (!sameStream && framesDecoded > 0)) lastDecodedAt = inbound.timestamp;
    if ((sameStream && bytesDelta > 0) || (!sameStream && bytesReceived > 0)) lastBytesAt = inbound.timestamp;
    view.prev = {
      id: inbound.id, ssrc: inbound.ssrc, bytes: bytesReceived, hasBytes, at: inbound.timestamp, wallAt: wallNow,
      freezes: totalFreezes, freezesDur: totalFreezesDur,
      decoded: framesDecoded, hasDecodedCounter, decodeTime: totalDecodeTime,
      jitterBufferEmittedCount: inbound.jitterBufferEmittedCount,
      jitterBufferDelay: inbound.jitterBufferDelay,
      jitterBufferTargetDelay: inbound.jitterBufferTargetDelay,
      jitterBufferMinimumDelay: inbound.jitterBufferMinimumDelay,
      dropped: framesDropped, lost, received, keyFrames: keyFramesDecoded, pauses: totalPauses,
      firstSampleAt, lastDecodedAt, lastBytesAt,
    };
  }
  view.sampleWindow ||= [];
  if (inbound && sameStream && dtMs > 0 && dtMs < 4000) {
    view.sampleWindow.push({
      dtMs,
      freezes: freezesDelta,
      freezesDur: freezesDurDelta,
      bytes: bytesDelta,
      decoded: framesDecodedDelta,
      decodeTime: decodeTimeDelta,
      dropped: droppedDelta,
      lost: lostDelta,
      received: receivedDelta,
      keyFrames: keyFramesDelta,
    });
    if (view.sampleWindow.length > 5) view.sampleWindow.shift();
  } else if (inbound && (!sameStream || dtMs >= 4000)) {
    view.sampleWindow = [];
  }
  let recentFreezeDur = 0, recentFreezes = 0, windowDtMs = 0, windowBytes = 0, windowDecoded = 0, windowDecodeTime = 0, windowDropped = 0, windowLost = 0, windowReceived = 0, windowKeyFrames = 0;
  for (const entry of view.sampleWindow) {
    recentFreezeDur += entry.freezesDur;
    recentFreezes += entry.freezes;
    windowDtMs += entry.dtMs;
    windowBytes += entry.bytes;
    windowDecoded += entry.decoded;
    windowDecodeTime += entry.decodeTime;
    windowDropped += entry.dropped;
    windowLost += entry.lost;
    windowReceived += entry.received;
    windowKeyFrames += entry.keyFrames;
  }
  const windowDecodeMs = windowDecoded > 0 ? (windowDecodeTime * 1000) / windowDecoded : null;
  const windowLossPct = (windowLost + windowReceived) > 0 ? (100 * windowLost) / (windowLost + windowReceived) : null;
  const windowMbps = windowDtMs > 0 ? (windowBytes * 8) / (windowDtMs * 1000) : mbps;
  const msSinceDecoded = inbound && lastDecodedAt != null ? Math.max(0, Math.round(inbound.timestamp - lastDecodedAt)) : null;
  const msSincePresented = view.vfcSupported && view.lastPresentedAt != null ? Math.max(0, Math.round(wallNow - view.lastPresentedAt)) : null;
  let fps = null;
  // The browser's rolling FPS value may predate a pause or a cadence
  // change. Use two comparable counter samples over the reported interval.
  if (dtMs >= 500 && dtMs < 4000 && hasDecodedCounter && previous?.hasDecodedCounter &&
      framesDecoded >= previous.decoded) {
    fps = Math.round(framesDecodedDelta * 1000 / dtMs);
  } else if (Number.isFinite(inbound?.framesPerSecond)) {
    fps = (hasDecodedCounter && msSinceDecoded != null && msSinceDecoded >= 2000 && framesDecodedDelta === 0)
      ? 0
      : Math.round(inbound.framesPerSecond);
  } else if (hasDecodedCounter && previous?.hasDecodedCounter && framesDecoded >= previous.decoded && dtMs > 0) {
    fps = Math.round((framesDecodedDelta * 1000) / dtMs);
  }
  const sourceFps = Number.isFinite(publication?.format?.fps) ? publication.format.fps : null;
  const hw = typeof inbound?.powerEfficientDecoder === 'boolean' ? inbound.powerEfficientDecoder : null;
  const isHidden = globalThis.document?.hidden === true || view.figure?.hidden === true;
  const isPaused = (view.video?.paused === true && view.connected === true && !blocked) ||
    publication?.paused === true ||
    (pausesDelta > 0 && recentFreezes === 0 && msSinceDecoded != null && msSinceDecoded < 2000);
  // An interval without a callback cannot distinguish a real presentation
  // stall from throttled JS. Report the callback age separately in that case.
  const submitted = !isHidden && !isPaused && !blocked && !(msSincePresented >= 500) && Number.isSafeInteger(view.compositorFrames)
    ? view.compositorFrames : null;
  // The stats poll and the last compositor submission can be hundreds of
  // milliseconds apart. Keep the frame count on its own monotonic clock.
  const submittedAt = view.compositorAt;
  const elapsed = submittedAt == null && previous?.submittedAt == null
    ? dtMs : submittedAt - previous?.submittedAt;
  const compositorFps = dtMs >= 500 && dtMs < 4000 && elapsed >= 500 && elapsed < 4000 && submitted != null &&
    previous?.submitted != null && submitted > previous.submitted
    ? Math.round((submitted - previous.submitted) * 1000 / elapsed) : null;
  if (inbound) {
    view.prev.submitted = submitted;
    view.prev.submittedAt = submittedAt;
  }
  const hasDecodedEver = lastDecodedAt != null || framesDecoded > 0;
  const startupElapsedMs = inbound ? Math.max(0, Math.round(inbound.timestamp - firstSampleAt)) : (view.started ? Math.max(0, wallNow - view.started) : 0);
  // Completed WebRTC freeze counters miss an ongoing stall whose counters stay
  // flat; combine completed freeze duration with elapsed time since the last
  // decoded / presented frame while visible and unpaused.
  const completedFreeze = recentFreezeDur >= 0.5 || (recentFreezes >= 2 && recentFreezeDur >= 0.4);
  const noDecode = hasDecodedEver && msSinceDecoded != null && msSinceDecoded >= 2000;
  const decodeStall = noDecode && (bytesDelta > 0 || receivedDelta > 0 || lostDelta > 0 || droppedDelta > 0);
  const prevMsSinceDecoded = sameStream && previous?.lastDecodedAt != null && Number.isFinite(previous.at)
    ? Math.max(0, Math.round(previous.at - previous.lastDecodedAt))
    : null;
  const streamClock = Number.isFinite(inbound?.timestamp) ? inbound.timestamp : wallNow;
  // Start the first-paint clock at the first decode. A static desktop may
  // produce neither packets nor callbacks until something changes.
  if (!sameStream || isHidden || isPaused || !hasDecodedEver) view.firstVisibleDecodeAt = null;
  if (hasDecodedEver && !isHidden && !isPaused) view.firstVisibleDecodeAt ??= wallNow;
  if (isHidden || isPaused) {
    view.wasInactiveForPresent = true;
    view.presentGraceAt = null;
    view.presentGraceWallAt = null;
  } else if (view.wasInactiveForPresent) {
    view.wasInactiveForPresent = false;
    view.presentGraceAt = streamClock;
    view.presentGraceWallAt = wallNow;
  } else if (!sameStream && view.lastPresentedAt != null) {
    view.presentGraceAt = streamClock;
    view.presentGraceWallAt = wallNow;
  } else if (view.lastPresentedAt != null && framesDecodedDelta > 0 && prevMsSinceDecoded != null && prevMsSinceDecoded >= 2000) {
    view.presentGraceAt = streamClock;
    view.presentGraceWallAt = wallNow;
  }
  if (view.presentGraceWallAt != null && view.lastPresentedAt != null && view.lastPresentedAt > view.presentGraceWallAt) {
    view.presentGraceAt = null;
    view.presentGraceWallAt = null;
  }
  const inPresentGrace = view.presentGraceAt != null && (streamClock - view.presentGraceAt) < 2000;
  const presentationAge = msSincePresented ?? (wallNow - (view.firstVisibleDecodeAt ?? wallNow));
  // Once presentation has stalled, a pause in decoding isn't recovery.
  // A new callback, rebase or visibility transition ends this episode.
  const stillWaiting = sameStream && view.presentationStalled &&
    view.stalledPresentationAt === view.lastPresentedAt;
  const presentStall = view.vfcSupported && !isHidden && !isPaused && presentationAge >= 2000 &&
    (stillWaiting || (framesDecodedDelta > 0 && !inPresentGrace));
  view.presentationStalled = presentStall;
  view.stalledPresentationAt = view.lastPresentedAt;
  const startupStall = !hasDecodedEver && startupElapsedMs >= 3000;
  const sustainedFreeze = !isHidden && !isPaused && (completedFreeze || decodeStall || presentStall || startupStall);
  let playbackState = 'active';
  if (isHidden) playbackState = 'hidden';
  else if (isPaused) playbackState = 'paused';
  else if (sustainedFreeze) playbackState = 'stalled';
  else if (noDecode) playbackState = 'waiting';
  else if (!hasDecodedEver) playbackState = 'startup';
  else if (fps != null && fps > 0 && fps <= 5 && (sourceFps == null || sourceFps >= 15) &&
    (windowLossPct == null || windowLossPct < 1) && windowDropped === 0 && (windowDecodeMs == null || windowDecodeMs <= 16)) {
    playbackState = 'static';
  }
  let limitingReason = null;
  if (sustainedFreeze) {
    const budgetFps = Math.max(fps || 0, sourceFps || 0, 15);
    if (presentStall) {
      limitingReason = 'Waiting for video presentation';
    } else if (hw === false && ((windowDecodeMs != null && windowDecodeMs > 16) || windowDropped >= 3)) {
      limitingReason = 'Software decoder is falling behind';
    } else if ((windowDecodeMs != null && windowDecodeMs > (1000 / budgetFps) * 0.9) || (windowDropped >= 5 && windowDecoded > 0)) {
      limitingReason = 'Receiver decoder is limiting the frame rate';
    } else if (windowLossPct != null && windowLossPct >= 2) {
      limitingReason = 'Packet loss is causing freezes';
    } else if (completedFreeze && !decodeStall && !startupStall) {
      limitingReason = 'Stream is freezing';
    } else {
      limitingReason = 'Waiting for frames';
    }
  }
  const local = pair?.localCandidateId && report.get(pair.localCandidateId);
  const remote = pair?.remoteCandidateId && report.get(pair.remoteCandidateId);
  const width = view.video?.videoWidth || inbound?.frameWidth || 0;
  const height = view.video?.videoHeight || inbound?.frameHeight || 0;
  // These are cumulative totals per SSRC. Prefer the current window so
  // a slow startup cannot mask a change of buffering later in the call.
  function bufferDelay(name) {
    const count = inbound?.jitterBufferEmittedCount;
    const total = inbound?.[name];
    if (!(count > 0) || !Number.isFinite(total) || total < 0) return null;
    if (!sameStream || !Number.isFinite(previous[name]) || !Number.isFinite(previous.jitterBufferEmittedCount))
      return Math.round(total * 1000 / count);
    const emitted = count - previous.jitterBufferEmittedCount;
    const delay = total - previous[name];
    return emitted > 0 && delay >= 0 ? Math.round(delay * 1000 / emitted) : null;
  }
  const buffer = bufferDelay('jitterBufferDelay');
  const cumulativeLoss = (hasLost || hasReceived) && (received + lost) > 0 ? (100 * lost) / (received + lost) : null;
  view.stats = {
    intervalMs: dtMs,
    receivedCodec: codec?.mimeType?.split('/')[1]?.toUpperCase() || '',
    codec: codec?.mimeType?.split('/')[1]?.toUpperCase() || String(publication?.codec || '').toUpperCase(),
    hw,
    width,
    height,
    sourceWidth: Number.isFinite(publication?.format?.width) ? publication.format.width : null,
    sourceHeight: Number.isFinite(publication?.format?.height) ? publication.format.height : null,
    fps,
    sourceFps,
    mbps,
    recentMbps: windowMbps,
    buffer,
    bufferTarget: bufferDelay('jitterBufferTargetDelay'),
    bufferMinimum: bufferDelay('jitterBufferMinimumDelay'),
    dropped: inbound?.framesDropped ?? null,
    recentDropped: view.sampleWindow.length ? windowDropped : null,
    freezes: inbound?.freezeCount ?? null,
    freezesDur: Number.isFinite(inbound?.totalFreezesDuration) ? inbound.totalFreezesDuration : null,
    keyFrames: keyFramesDecoded,
    recentKeyFrames: view.sampleWindow.length ? windowKeyFrames : null,
    msSinceDecoded,
    msSincePresented,
    compositorFps,
    playbackState,
    sustainedFreeze,
    limitingReason,
    loss: cumulativeLoss,
    recentLoss: hasReceived && hasLost ? windowLossPct : null,
    jitterMs: Number.isFinite(inbound?.jitter) ? inbound.jitter * 1000 : null,
    recentDecodeMs: windowDecodeMs,
    path: local ? ([local, remote].some(c => c?.candidateType === 'relay') ? 'relay ' : 'direct ') + String(local.protocol || '').toUpperCase() : null,
    rtt: Number.isFinite(pair?.currentRoundTripTime) ? Math.round(pair.currentRoundTripTime * 1000) : null,
  };
  // Bounded anonymous per-leg trace: counters and timing only, no video,
  // chat, addresses, or account data.
  const trace = view.trace ||= [];
  trace.push({
    t: inbound ? Math.round(inbound.timestamp) : wallNow,
    dtMs,
    state: playbackState,
    fps,
    width,
    height,
    mbps: mbps != null ? Number(mbps.toFixed(2)) : null,
    queueMs: buffer,
    droppedDelta,
    droppedTotal: inbound?.framesDropped ?? null,
    freezesDelta,
    freezesDurDelta: Number(freezesDurDelta.toFixed(3)),
    sustainedFreeze,
    msSinceDecoded,
    msSincePresented,
    keyFramesDelta,
    keyFramesTotal: keyFramesDecoded,
    lossPct: windowLossPct != null ? Number(windowLossPct.toFixed(2)) : null,
    decodeMs: windowDecodeMs != null ? Number(windowDecodeMs.toFixed(2)) : null,
    reason: limitingReason,
  });
  if (trace.length > 120) trace.shift();
}
