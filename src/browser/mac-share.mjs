import { allocateTracks, settleable } from './room-media.mjs';
import { isMacBrowser, macDownloadURL } from './mac-settings.mjs';
import { textEl as el } from './dom.mjs';
import { icon, setIcon } from './icons.mjs';
import { toast, liveSummary } from './streaming.mjs';

const hintKey = 'noise.mac.share-offer.v1';
let offered = false;
function seenOffer() {
  try { return offered || localStorage.getItem(hintKey) === '1'; }
  catch { return offered; }
}

// Resolve optional host downloads before a gesture. A missing or slow
// manifest must never hold up getDisplayMedia or spend its activation.
export function preloadMacOffer(share) {
  if (!isMacBrowser() || seenOffer()) return;
  macDownloadURL().then(url => { share.macDownload = url; });
}

export function offerMacApp(share, channel, from) {
  if (share.sheet?.open && share.sheet.offer)
    return share.sheet.channel === channel ? share.sheet.offer : Promise.resolve(false);
  if (!share.macDownload || seenOffer() || !isMacBrowser()) return;
  const room = share.room?.(channel)?.name || 'this room';
  const sheet = share.sheet = el('dialog', '', 'stream-sheet mac-offer');
  sheet.channel = channel;
  sheet.surfaceSource = from;
  sheet.setAttribute('aria-labelledby', 'mac-offer-title');
  sheet.setAttribute('aria-describedby', 'mac-offer-audience');
  const header = el('header'), title = el('h3', 'Go live in ' + room);
  title.id = 'mac-offer-title';
  header.append(title);
  const body = el('div', '', 'share-body');
  const audience = el('p', 'Anyone who can open ' + room + ' can watch without joining.');
  audience.id = 'mac-offer-audience';
  const callout = el('div', '', 'mac-download');
  const copy = el('div');
  copy.append(el('b', 'Noise for Mac'), el('small', 'Apple Silicon · App audio and menu bar controls'));
  const link = el('a', 'Download');
  link.href = share.macDownload;
  link.download = '';
  link.setAttribute('aria-label', 'Download Noise for Mac (Apple Silicon)');
  const hide = el('button', '', 'dismiss');
  hide.setAttribute('aria-label', 'Dismiss Mac download');
  hide.append(icon('x', 16));
  callout.append(icon('download', 16), copy, link, hide);
  body.append(audience, callout);
  const footer = el('footer');
  const cancel = el('button', 'Cancel', 'cancel');
  const proceed = el('button', 'Share in browser…', 'btn-accent');
  footer.append(cancel, proceed);
  sheet.append(header, body, footer);
  const choice = settleable();
  sheet.offer = choice.promise;
  hide.onclick = () => { callout.remove(); cancel.focus(); };
  cancel.onclick = () => sheet.close();
  proceed.onclick = () => {
    if (!sheet.open || share.sheet !== sheet || share.store.cancel.signal.aborted) return;
    sheet.close();
    // Call directly from the fresh click. Recheck room and call access.
    choice.done(share.begin(channel, from));
  };
  sheet.onclose = () => {
    sheet.remove();
    choice.done(false);
    if (!document.querySelector('dialog[open]') && from?.isConnected && from.checkVisibility()) from.focus({preventScroll:true});
  };
  document.body.append(sheet);
  sheet.showModal();
  cancel.focus();
  offered = true;
  try { localStorage.setItem(hintKey, '1'); } catch { /* Once in this page. */ }
  return sheet.offer;
}

function quality({ resolution = 2160, fps = 60, bitrate = 0 }) {
  if (!bitrate && resolution >= 1440 && fps === 60) return {resolution:1440, fps, kbps:15000};
  const ceiling = resolution <= 720 ? 8 : resolution <= 1080 ? 12 : resolution <= 1440 ? 15 : 30;
  return {resolution, fps, kbps:(bitrate || ceiling) * 1000};
}

// One notice for a paused share, in the Mac and the Windows app: viewers keep
// their place, and only Resume sends the picture again (W170, W193).
export function pauseNotice(share, active, { current, resume, reason = 'Viewers see your avatar. Stream audio is paused.' }) {
  if (!active.pauseToast?.isConnected) {
    const notice = active.pauseToast = toast('mac-pause', 'Sharing paused', reason, 'Stop sharing', () => {
      if (current() && active.paused) share.stop();
    }, {persistent:true});
    const button = el('button', '', 'mac-resume btn-accent');
    button.onclick = () => { if (current() && notice.isConnected) resume(); };
    notice.append(button);
    share.announce?.('Sharing paused. Viewers see your avatar.');
  }
  const button = active.pauseToast.querySelector('.mac-resume');
  const copy = active.pauseToast.querySelector('small');
  if (copy && copy.textContent !== reason) copy.textContent = reason;
  if (!active.canResume && button === document.activeElement) active.pauseToast.querySelector('button').focus();
  button.hidden = !active.canResume;
  if (active.canResume && button.textContent !== 'Resume ' + active.title) {
    button.textContent = 'Resume ' + active.title;
    share.announce?.(button.textContent + ' is available.');
  }
}

// ScreenCaptureKit, source identity checks and all source/audio/quality
// reviews stay in the app. The page sees only the committed share state.
export class MacShare {
  constructor(share, bridge) {
    this.share = share;
    this.bridge = bridge;
    window.addEventListener('noise-mac', event => {
      if (event.detail?.type === 'share') this.status(event.detail);
    }, {signal:share.store.cancel.signal});
  }

  begin(channel, from) {
    const share = this.share;
    share.error = null;
    const shareOnPick = !!this.bridge.features?.includes('shareOnPick');
    const active = share.active = {channel, from, mac:true, shareOnPick, settled:settleable(), startId:crypto.randomUUID(),
      status:'Choose what to share…', paused:false};
    this.start(active);
    share.draw();
    return active.settled.promise;
  }

  async start(active) {
    const share = this.share;
    const {channel, startId} = active;
    try {
      // Use the latest presence snapshot, with no asynchronous work
      // between the initiating gesture and the system picker.
      const room = share.room?.(channel);
      const [track, audioTrack] = allocateTracks(room?.tracks || [], 2);
      const {pin, session} = share.getNativeCredentials();
      const options = quality(share.preferences);
      Object.assign(active, {track, audioTrack, ...options});
      const result = await this.bridge.request('shareStart', {
        startId, channel, room:room?.name || 'this room', track, audioTrack, pin, session,
        includeAudio:share.preferences.audio !== false,
        codec:['h264','h265'].includes(share.preferences.codec) ? share.preferences.codec : 'auto',
        ...(active.shareOnPick ? { shareOnPick: true } : {}),
        ...options,
      });
      if (active !== share.active) { this.stop(active); return; }
      if (!result?.shareId) throw Error('The Mac picker couldn’t open.');
      active.nativeId = result.shareId;
      for (const event of active.earlyEvents || []) this.status(event);
      delete active.earlyEvents;
    } catch (error) {
      if (active === share.active) share.failed(active, Error(error?.message || 'Couldn’t open Mac screen sharing.'));
    }
  }

  stop(active) {
    this.bridge.request('shareStop', {startId:active.startId}).catch(() => {});
    active.pauseToast?.remove();
  }

  async change(active, change) {
    const share = this.share;
    if (share.active !== active || !active.live || active.switching) return;
    if (change === 'preview' && (!this.bridge.features?.includes('sharePreview') || !active.mac || active.paused)) return;
    if (change === 'resume' && (!active.paused || !active.canResume)) return;
    if (change === 'restoreAudio' && (!active.restoreApp || active.mutedAudio || active.paused)) return;
    if (change !== 'dismiss' && change !== 'mute' && share.networkOffline) {
      share.announce?.('Reconnect before changing your stream.');
      return;
    }
    const {startId, sourceRevision} = active;
    active.switching = change;
    try {
      const request = {startId, sourceRevision, change};
      if (change === 'mute') request.muted = active.mutedAudio;
      await this.bridge.request('shareChange', request);
    } catch {
      if (share.active === active) share.announce?.('Couldn’t update sharing. Check your source and try again.');
    } finally {
      active.switching = null;
      if (share.active === active) share.draw();
    }
  }

  status(detail) {
    const share = this.share;
    const active = share.active;
    if (!active?.mac || detail.startId !== active.startId) return;
    if (!active.nativeId) { (active.earlyEvents ||= []).push(detail); return; }
    if (detail.shareId !== active.nativeId) return;
    const {state, message, sourceRevision} = detail;
    if (state === 'ended' || state === 'cancelled') {
      share.stop();
      if (message) share.announce?.(message);
      return;
    }
    if (state === 'error') {
      share.failed(active, Error(message || 'Mac screen sharing ended.'));
      return;
    }
    if (!['live','paused'].includes(state) || sourceRevision < active.sourceRevision) return;
    if (!active.live && (share.networkOffline || share.blocked?.(active.channel))) { share.stop(); return; }
    const paused = state === 'paused';
    const sourceChanged = active.live && sourceRevision !== active.sourceRevision;
    if (sourceRevision !== active.sourceRevision) {
      active.dismissedAudio = false;
      active.pauseToast?.remove();
      share.audioToast?.remove();
      if (active.live && share.menu?.matches(':popover-open')) share.menu.hidePopover();
    }
    active.nativeReady = true;
    active.sourceRevision = sourceRevision;
    active.screen = !!detail.screen;
    active.title = detail.title || (active.screen ? 'Entire screen' : 'Window');
    active.fps = detail.fps || active.fps;
    active.resolution = detail.resolution || active.resolution;
    active.kbps = detail.kbps || active.kbps;
    active.codec = detail.codec || 'h264';
    active.software = detail.software;
    active.paused = paused;
    active.presenterOverlay = paused && detail.presenterOverlay === true;
    active.canResume = paused && detail.canResume === true;
    active.mutedAudio = !!detail.muted;
    active.audioWarning = !active.mutedAudio && detail.audioWarning || '';
    active.restoreApp = active.screen && active.audioWarning && detail.restoreApp || '';
    active.options = {resolution:active.resolution, fps:active.fps, bitrate:active.kbps / 1000, audioMode:detail.audio};
    // The Mac publisher reports the encoder format and grant in kbps.
    // A grant is a ceiling, never a measurement of current upload.
    const m = detail.metrics;
    active.metrics = !paused && m ? {
      codec:active.codec, width:m.width, height:m.height, fps:m.fps, mbps:m.mbps,
      effective_kbps:m.effectiveKbps, host_grant_kbps:m.hostGrantKbps, requested_kbps:active.kbps,
      viewer_ceiling_kbps:m.viewerCeilingKbps, uplink_ceiling_kbps:m.uplinkCeilingKbps,
    } : null;
    active.status = paused ? 'Sharing paused' : 'Sharing via Mac · ' + active.resolution + 'p' + active.fps;
    share.wentLive(active);
    if (paused) share.liveToast?.remove();
    else if (sourceChanged && active.shareOnPick) share.liveToast = liveSummary(share, active);
    if (message) share.announce?.(message);
    this.notices(active);
    share.draw();
  }

  notices(active) {
    const share = this.share;
    const revision = active.sourceRevision;
    const current = () => share.active === active && active.sourceRevision === revision;
    if (!active.audioWarning) active.dismissedAudio = false;
    if (active.paused) {
      share.audioToast?.remove();
      pauseNotice(share, active, {current, resume:() => this.change(active, 'resume'),
        ...active.presenterOverlay && {reason:'Turn off Presenter Overlay in Control Centre before sharing again. Viewers see your avatar.'}});
      return;
    }
    active.pauseToast?.remove();
    if (!active.audioWarning || active.dismissedAudio) {
      share.audioToast?.remove();
      return;
    }
    if (!share.audioToast?.isConnected) {
      const notice = share.audioToast = toast('mac-audio', 'Sharing video only', active.audioWarning, 'Change audio…', () => {
        if (current()) this.change(active, 'audio');
      }, {persistent:true, dismissible:true});
      notice.querySelector('.dismiss').addEventListener('click', () => {
        if (!current()) return;
        active.dismissedAudio = true;
        this.change(active, 'dismiss');
      });
      share.announce?.('Sharing video only. ' + active.audioWarning);
    }
    const notice = share.audioToast;
    const restore = active.restoreApp;
    const previous = notice.querySelector('.mac-restore');
    const copy = notice.querySelector('small');
    const detail = restore ? restore + ' is open again. Its audio includes all windows and tabs.' : active.audioWarning;
    if (copy.textContent !== detail) copy.textContent = detail;
    if (previous?.textContent === 'Share ' + restore + ' audio') return;
    if (previous === document.activeElement) notice.querySelector('button').focus();
    previous?.remove();
    if (restore) {
      const button = el('button', 'Share ' + restore + ' audio', 'mac-restore btn-accent');
      button.onclick = () => {
        if (button.isConnected && current() && active.restoreApp === restore && !active.dismissedAudio)
          this.change(active, 'restoreAudio');
      };
      notice.querySelector('.dismiss').before(button);
      share.announce?.(button.textContent + ' is available. ' + detail);
    }
  }

  menuControls(active, menu, row, close, heading, info) {
    const share = this.share;
    const revision = active.sourceRevision;
    const action = change => () => {
      if (share.active !== active || !menu.matches(':popover-open') || active.sourceRevision !== revision) return;
      close();
      this.change(active, change);
    };
    const resume = row('play', 'Resume', '', action('resume'));
    const source = row('win', 'Change source…', '', action('source'));
    const preview = active.mac && this.bridge.features?.includes('sharePreview')
      ? row('eye', 'Preview my stream', '', action('preview')) : null;
    const quality = row('chart', 'Quality', '', action('quality'));
    const encoder = el('p', '', 'mac-encoder');
    menu.append(encoder);
    const audio = row('vol', 'Audio', '', action('audio'));
    const mute = row('volx', 'Mute stream audio', '', action('mute'));
    const warning = el('p', 'Viewers hear all apps and notifications except Noise.', 'audio-note');
    warning.id = 'mac-all-audio';
    menu.append(warning);
    menu.refreshMac = () => {
      if (share.active !== active || revision !== active.sourceRevision) return;
      const viewers = Number.isInteger(active.viewers) ? ' · ' + active.viewers + ' watching' : '';
      heading.firstChild.textContent = 'Sharing ' + active.title + viewers;
      info.querySelector('.share-path').textContent = active.codec === 'h265' ? 'Mac · HEVC' : 'Mac · H.264';
      if (!active.canResume && resume === document.activeElement) source.focus();
      resume.hidden = !active.canResume;
      resume.querySelector('span').textContent = 'Resume ' + active.title;
      const target = active.resolution + 'p' + active.fps;
      const preset = {'720p30/8000':'Data saver', '1080p60/12000':'Balanced', '1440p60/15000':'High'}[target + '/' + active.kbps] || 'Custom';
      quality.querySelector('small').textContent = preset + ' · ' + target;
      encoder.hidden = typeof active.software !== 'boolean';
      encoder.textContent = active.software ? 'Software encoding · Noise may use more CPU.' : 'Hardware encoding';
      const mode = active.options.audioMode;
      audio.querySelector('small').textContent = active.mutedAudio ? 'Muted' : active.audioWarning ? 'Unavailable'
        : mode === 'system' ? 'All Mac audio' : mode === 'app' ? 'One app' : 'Off';
      const hideMute = mode !== 'system' && mode !== 'app';
      if (hideMute && mute === document.activeElement) audio.focus();
      mute.hidden = hideMute;
      mute.querySelector('span').textContent = active.mutedAudio ? 'Restore stream audio' : 'Mute stream audio';
      setIcon(mute, active.mutedAudio ? 'vol' : 'volx');
      warning.hidden = mode !== 'system';
      if (!warning.hidden) mute.setAttribute('aria-describedby', warning.id);
      else mute.removeAttribute('aria-describedby');
      if (preview) {
        if (active.paused && preview === document.activeElement) source.focus();
        preview.hidden = !!active.paused || !active.live;
        preview.disabled = !!active.switching || !!share.networkOffline;
      }
      for (const control of [resume, source, quality, audio, mute]) {
        const offline = share.networkOffline && (control !== mute || active.mutedAudio);
        const paused = control === mute && active.mutedAudio && active.paused;
        control.disabled = !!active.switching || !!offline || paused;
        control.title = offline ? 'Reconnect before changing your stream' : paused ? 'Resume before restoring sound' : '';
      }
    };
    menu.refreshMac();
  }
}
