import { Peer, allocateTracks, settleable, streamTitle } from './room-media.mjs';
import { picker, sharingMenu, grantText, toast, jpegUrl, selectVideoRtp } from './streaming.mjs';
import { removeSurface } from './extras.mjs';
import { icon, setIcon } from './icons.mjs';

const ALL_VIDEO_CODECS = ['av1', 'h265', 'h264', 'vp9', 'vp8'];
// Universal-decode hardware-first priority order for Automatic mode.
const AUTO_VIDEO_ORDER = ['av1', 'h264', 'vp9', 'vp8'];

function senderCodecs(kind, codec) {
  return globalThis.RTCRtpSender?.getCapabilities?.(kind)?.codecs.filter(
    (c) => c.mimeType.toLowerCase() === kind + '/' + codec,
  ) || [];
}

function capabilityContentTypes(codec) {
  switch (codec) {
    case 'av1': return ['video/AV1'];
    case 'h265': return ['video/H265'];
    case 'h264': return ['video/H264; profile-level-id=640034', 'video/H264; profile-level-id=640032', 'video/H264; profile-level-id=42e01f'];
    case 'vp9': return ['video/VP9; profile-id=0'];
    case 'vp8': return ['video/VP8'];
    default: return [];
  }
}

export async function probeHardware4k60(preferred = 'auto') {
  const codec = await chooseVideoCodec(preferred, { height: 2160, fps: 60, bitrate: 30_000_000 });
  return (await isHardwareEfficient(codec, { width: 3840, height: 2160, framerate: 60, bitrate: 30_000_000 })) === true;
}

const WEB_MAX_BITRATE_MBPS = 30;
const WEB_4K60_PROMOTE_BPS = 24_000_000;
const WEB_4K60_DEMOTE_BPS = 18_000_000;
const WEB_4K60_MIN_SWITCH_MS = 10_000;
const WEB_4K60_MAX_BACKOFF_MS = 120_000;
const WEB_4K60_MAX_RETRIES = 3;
const WEB_4K60_RETRY_BASE_MS = 5_000;

export function resolveWeb4k60(opts, hw4k60) {
  opts.bitrate = Math.min(WEB_MAX_BITRATE_MBPS, opts.bitrate);
  let want4k60 = false;
  if (opts.resolution >= 2160 && opts.fps >= 60) {
    if (hw4k60) {
      want4k60 = true;
    } else {
      opts.fps = 30;
      if (opts.preset !== 'Custom') opts.bitrate = Math.min(opts.bitrate, 18);
    }
  }
  const appliedOpts = want4k60 ? { ...opts, fps: 30 } : opts;
  return { want4k60, appliedOpts };
}

export function reset4k60State(active, want4k60) {
  active.motionHealthy = active.motionStarved = 0;
  active.want4k60 = Boolean(want4k60);
  active.promoted4k60 = false;
  active.low4kStreak = 0;
  active.last4kSwitchAt = 0;
  active.next4kPromoteAt = 0;
  active.promote4kHoldoffMs = WEB_4K60_MIN_SWITCH_MS;
  active.pending4kOp = null;
  active.fps4kGen = (active.fps4kGen || 0) + 1;
  active.fps4kFailures = 0;
  active.next4kRetryAt = 0;
  active.fps4kRetryExhausted = false;
  active.fpsWarning = null;
}

// Plan the next 4K frame-rate transition without committing state until the
// browser track and sender parameters actually succeed.
export function step4k60Gate(active, { bwe, rawLimit, motionScaled = false, now = Date.now() }) {
  if (!active.want4k60 || active.switching || active.pending4kOp || active.fps4kRetryExhausted) return null;
  if (now < (active.next4kRetryAt || 0)) return null;
  if (!active.promoted4k60) {
    const cooledDown = !active.last4kSwitchAt || now - active.last4kSwitchAt >= WEB_4K60_MIN_SWITCH_MS;
    if (
      cooledDown &&
      now >= (active.next4kPromoteAt || 0) &&
      !rawLimit &&
      !motionScaled &&
      Number.isFinite(bwe) &&
      bwe >= WEB_4K60_PROMOTE_BPS
    ) {
      return 60;
    }
    return null;
  }
  if (rawLimit || (Number.isFinite(bwe) && bwe < WEB_4K60_DEMOTE_BPS)) {
    active.low4kStreak = (active.low4kStreak || 0) + 1;
    const heldLongEnough = !active.last4kSwitchAt || now - active.last4kSwitchAt >= WEB_4K60_MIN_SWITCH_MS;
    if (active.low4kStreak >= 3 && heldLongEnough) {
      return 30;
    }
  } else {
    active.low4kStreak = 0;
  }
  return null;
}

export function begin4k60Transition(active, targetFps, now = Date.now()) {
  const op = { gen: active.fps4kGen || 0, targetFps, startedAt: now };
  active.pending4kOp = op;
  return op;
}

export function commit4k60Gate(active, op, now = Date.now()) {
  if (!active || !op || (active.fps4kGen || 0) !== op.gen || active.pending4kOp !== op) return false;
  active.pending4kOp = null;
  active.fps4kFailures = 0;
  active.next4kRetryAt = 0;
  active.fps4kRetryExhausted = false;
  active.fpsWarning = null;
  if (op.targetFps >= 60) {
    active.promoted4k60 = true;
    active.low4kStreak = 0;
    active.last4kSwitchAt = now;
  } else {
    active.promoted4k60 = false;
    active.low4kStreak = 0;
    active.last4kSwitchAt = now;
    const holdoff = active.promote4kHoldoffMs || WEB_4K60_MIN_SWITCH_MS;
    active.next4kPromoteAt = now + holdoff;
    active.promote4kHoldoffMs = Math.min(holdoff * 2, WEB_4K60_MAX_BACKOFF_MS);
  }
  return true;
}

export function fail4k60Gate(active, op, error, now = Date.now()) {
  if (!active || !op || (active.fps4kGen || 0) !== op.gen || active.pending4kOp !== op) return false;
  active.pending4kOp = null;
  active.fps4kFailures = (active.fps4kFailures || 0) + 1;
  active.low4kStreak = 0;
  if (active.fps4kFailures >= WEB_4K60_MAX_RETRIES) {
    active.fps4kRetryExhausted = true;
    active.fpsWarning = op.targetFps >= 60
      ? 'Could not switch to 4K60; staying at 4K30'
      : 'Could not step down to 4K30';
  } else {
    const delay = Math.min(
      WEB_4K60_RETRY_BASE_MS * (2 ** (active.fps4kFailures - 1)),
      WEB_4K60_MAX_BACKOFF_MS,
    );
    active.next4kRetryAt = now + delay;
    active.fpsWarning = op.targetFps >= 60
      ? '4K60 switch failed; retrying'
      : '4K30 step-down failed; retrying';
  }
  return true;
}

async function isHardwareEfficient(codec, { width, height, framerate, bitrate }) {
  if (!navigator.mediaCapabilities?.encodingInfo) return null;
  for (const contentType of capabilityContentTypes(codec)) {
    try {
      const info = await navigator.mediaCapabilities.encodingInfo({
        type: 'webrtc',
        video: { contentType, width, height, bitrate, framerate },
      });
      if (info?.supported && info?.smooth !== false && info?.powerEfficient) return true;
    } catch {}
  }
  return false;
}

// Pick the highest-performance hardware-accelerated codec available.
// Chrome's MediaCapabilities often reports H.264 as !powerEfficient on Windows even
// when D3D12VideoEncodeAccelerator/NVENC runs full 4K60 hardware H.264, while
// reporting VP9 as powerEfficient via a slower Intel iGPU MFT that stalls at 4K.
// Auto priority: verified HW AV1 -> H.264 (universal GPU HW) -> VP9 -> VP8.
export async function chooseVideoCodec(preferred, target = {}) {
  const available = ALL_VIDEO_CODECS.filter((c) => senderCodecs('video', c).length > 0);
  if (preferred && preferred !== 'auto' && available.includes(preferred)) return preferred;
  const candidates = AUTO_VIDEO_ORDER.filter((c) => available.includes(c));
  if (!candidates.length) return 'vp8';
  const targetHeight = Number(target.height) || 2160;
  const height = targetHeight;
  const width = Math.round((height * 16) / 9);
  const framerate = Number(target.fps) || 60;
  const bitrate = Math.min(Number(target.bitrate) || 15_000_000, 30_000_000);
  const probeCfg = { width, height, framerate, bitrate };

  // Use AV1 in Auto only when the browser confirms real hardware AV1 encoding
  // (avoids falling into software libaom at ~20 fps on 4K shares).
  if (candidates.includes('av1')) {
    const hwAv1 = await isHardwareEfficient('av1', probeCfg);
    if (hwAv1 === true) return 'av1';
  }
  // The software H.264 path can discard nearly the whole moving input at
  // 2 Mbps. Keep proven hardware and explicit choices ahead of this fallback.
  if (target.maintainFps && height <= 720 && framerate <= 30 && bitrate <= 2_000_000 &&
      candidates.includes('vp8') && candidates.includes('h264') &&
      !(await isHardwareEfficient('h264', probeCfg))) return 'vp8';
  // H.264 uses dedicated GPU hardware encode (D3D12/NVENC/AMF/QSV/VideoToolbox)
  // and hardware decode across all modern GPUs and browsers.
  if (candidates.includes('h264')) return 'h264';
  if (candidates.includes('vp9')) return 'vp9';
  return candidates[0];
}

function resolutionConstraints(resolution) {
  switch (Number(resolution)) {
    case 720:
      return { width: { ideal: 1280, max: 1280 }, height: { ideal: 720, max: 720 } };
    case 1080:
      return { width: { ideal: 1920, max: 1920 }, height: { ideal: 1080, max: 1080 } };
    case 1440:
      return { width: { ideal: 2560, max: 2560 }, height: { ideal: 1440, max: 1440 } };
    default:
      return { width: { ideal: 3840 }, height: { ideal: 2160 } };
  }
}

function displayAudioConstraints(enabled) {
  if (!enabled) return false;
  // A shared source's sound is game or music, not a voice: no echo
  // cancellation (it ducks the sound whenever the call's voices play), noise
  // suppression or gain control. Ask for 48 kHz stereo and exclude Noise's
  // own playback where supported (rc.8).
  return {
    echoCancellation: false,
    noiseSuppression: false,
    autoGainControl: false,
    channelCount: { ideal: 2 },
    sampleRate: { ideal: 48000 },
    restrictOwnAudio: true,
  };
}

function captureConstraints(opts) {
  return {...resolutionConstraints(opts.resolution), frameRate:{ideal:opts.fps,max:opts.fps},
    ...(navigator.mediaDevices.getSupportedConstraints().cursor && {cursor:opts.cursor ? 'always' : 'never'})};
}
function senderSettings(opts) {
  return {degradationPreference:opts.maintainFps ? 'maintain-framerate' : 'maintain-resolution',
    sendEncodings:[{maxFramerate:opts.fps,maxBitrate:opts.bitrate*1e6,scaleResolutionDownBy:1,priority:'high',networkPriority:'high'}]};
}

// Edge can spend several seconds at 1–3 encoded fps before its first
// resolution step. Only intervene on a full sample of moving input.
export function motionScale({ sourceFps, encodedFps, sourceHeight, keepMotion }, scale, healthy, starved = 0) {
  if (!keepMotion) return 1;
  if (healthy >= 3 && (sourceFps < 10 || encodedFps >= sourceFps * 0.85)) return Math.max(1, scale / 2);
  if (!(sourceFps >= 15 && encodedFps >= 0 && encodedFps < Math.min(10, sourceFps / 3))) return scale;
  const maxScale = sourceHeight >= 720 ? 4 : sourceHeight >= 360 ? 2 : 1;
  return starved >= 2 ? Math.min(maxScale, scale * 2) : scale;
}

// For a moving high-rate source, a persistent 20–30 encoded fps can be
// painful long before the emergency (<10 fps) path applies. Move one HD
// step at a time. Never compound our scale with a browser downscale.
function motionStep(sourceHeight, outputHeight, scale) {
  const current = Math.min(sourceHeight / scale, outputHeight || Infinity);
  const height = [1440, 1080, 720].find(h => current > h * 1.05);
  return height ? sourceHeight / height : scale;
}

async function configurePicture(track, opts, isStale = null) {
  try {
    await track.applyConstraints(captureConstraints(opts));
  } catch (err) {
    if (err?.name !== 'OverconstrainedError' || isStale?.()) throw err;
    // Some displays/windows reject strict max bounds; keep ideal fps so
    // Chrome does not fall back to 30 fps window capture.
    const height = Number(opts.resolution) || 2160;
    const width = Math.round((height * 16) / 9);
    await track.applyConstraints({
      width: { ideal: width },
      height: { ideal: height },
      frameRate: { ideal: opts.fps },
    });
  }
  if (!isStale?.()) track.contentHint = opts.maintainFps ? 'motion' : 'detail';
}

function autoBitrateBps(resolution, fps) {
  const height = Number(resolution) || 2160;
  const base = height <= 720 ? 8_000_000 : height <= 1080 ? 14_000_000 : height <= 1440 ? 20_000_000 : 30_000_000;
  if (fps >= 120) return Math.round(base * 1.35);
  return fps >= 60 ? base : Math.round(base * 0.7);
}

export class ScreenShare {
  constructor(store, preferences = { fps: 60, audio: true, bitrate: 0, resolution: 2160, codec: 'auto' }, getNativeCredentials) {
    this.preferences = preferences;
    this.store = store;
    this.rooms = new Map();
    // Rooms whose Go live sheet used the Windows app's picker: a source
    // chosen there stays the app's until retired, sheet or no sheet.
    this.nativeRooms = new Set();
    this.getNativeCredentials = getNativeCredentials;
    const desktop = window.__noiseDesktop;
    if (desktop?.startNativeShare && getNativeCredentials) {
      desktop.getState().then((state) => {
        if (store.cancel.signal.aborted) return;
        if (state.streaming?.version === 1 && ['openSharePicker','closeSharePicker','listShareSources','selectShareSource','updateNativeShare','cancelShareUpdate'].every(k=>typeof desktop[k]==='function')) this.caps = state.streaming;
        // Native capture runs only through the app's v1 streaming bridge.
        this.nativeAvailable = state.nativeShareAvailable === true && !!this.caps;
        this.draw();
      }).catch(() => {});
      window.addEventListener('noise-desktop-share', (event) => this.nativeStatus(event.detail), { signal: store.cancel.signal });
    }
    window.addEventListener('pagehide', () => this.stop(), { signal: store.cancel.signal });
    this.store.cancel.signal.addEventListener('abort', () => this.close(), { once: true });
  }

  renderRoom(parent, room, presence) {
    const control = document.createElement('button');
    control.type = 'button';
    control.className = 'media-button';
    control.dataset.action = 'share-screen';
    control.append(icon('monitor'));
    const status = document.createElement('small');
    // Transition announcements use the call’s live region. These metrics update in place.
    parent.append(control, status);
    this.rooms.set(room.channel_id, { control, status, tracks: presence.tracks });
    control.onclick = () => this.active ? this.stop() : this.begin(room.channel_id, control);
    this.draw();
  }

  bindDock(channel, control) {
    this.dock = control ? {channel, control} : null;
    if (control) {
      control.onclick = () => this.activate(channel,control);
      this.updateControl(channel,control);
    }
  }

  setNetworkOffline(offline) {
    if (!!this.networkOffline === offline) return;
    this.networkOffline = offline;
    this.draw();
  }

  updateControl(channel, control) {
    const current = this.active?.channel === channel;
    const dock = control.dataset.action === 'share-voice-screen';
    const live = current && this.active.live;
    control.title = current ? (dock ? (live ? 'Sharing' : 'Cancel share') : 'Stop sharing') : this.browserRetry === channel ? 'Use the system picker' : 'Share screen';
    // The voice panel's Go live button names itself with visible text.
    const label = control.querySelector('.vc-label');
    if (label) {
      label.textContent = live ? 'Sharing' : current ? 'Cancel share' : this.browserRetry === channel ? 'Use the system picker' : 'Go live';
      setIcon(control, live ? 'radio' : 'share');
      if (live && !control.querySelector('.share-caret')) control.append(icon('down',12,'share-caret'));
      if (!live) control.querySelector('.share-caret')?.remove();
      control.setAttribute('aria-haspopup',live || (!current && this.caps) ? 'dialog' : 'false');
      // The voice panel's icon-only Go live: its name is its word, its
      // tooltip what a click does.
      if (control.classList.contains('vc-icon')) control.setAttribute('aria-label', label.textContent);
    }
    else {
      // The sidebar's share control names itself; while you share, its
      // tooltip also carries the share's detail (encoder, codec, rate),
      // which no longer runs under your row (rc.4 owner feedback).
      control.setAttribute('aria-label',control.title);
      if (current && this.active.status) control.title += ' · ' + this.active.status;
    }
    control.setAttribute('aria-pressed',String(!!current));
    control.classList.toggle('is-active', !!current);
    control.classList.toggle('needs-picker', !current && this.browserRetry===channel);
    // Stop remains reachable through the offline grace period even if
    // starting another capture is currently impossible.
    control.disabled = !current && (!!this.active || !!this.networkOffline ||
      (!(this.nativeAvailable && this.preferences.nativeGpu !== false) &&
        (!navigator.mediaDevices?.getDisplayMedia || !globalThis.RTCPeerConnection)));
  }

  draw() {
    if (this.dock) this.updateControl(this.dock.channel,this.dock.control);
    for (const [channel, room] of this.rooms) {
      const current = this.active?.channel === channel;
      this.updateControl(channel,room.control);
      // Under the room only what went wrong: a share's own progress and
      // detail show on the LIVE tag, the share control's tooltip, the
      // statusline and Connection details ("the live logo is enough").
      room.status.textContent = !current && this.error?.channel === channel ? this.error.text : '';
    }
    this.onStateChange?.();
  }

  // Resolves true once the share is publishing (native capture ready, or the
  // browser peer connected), false if it stops first (cancelled, refused,
  // failed). Already sharing here: that share's outcome.
  activate(channel, from) {
    if (this.active?.channel === channel && !this.active.live) this.stop();
    else if (this.active?.channel === channel) sharingMenu(this,from);
    else this.begin(channel,from);
  }

  configure(channel, from, mode) {
    if (this.caps) this.nativeRooms.add(channel);
    const chosen = settleable();
    picker(this,channel,from,mode,chosen.done);
    if (mode !== 'start') {
      const active = this.active;
      chosen.promise.then(opts => { if (opts && active === this.active) this.change(active,opts,mode); });
    }
    return chosen.promise;
  }

  begin(channel, from = document.activeElement) {
    if (this.active) return this.active.channel === channel ? this.active.settled.promise : Promise.resolve(false);
    if (this.networkOffline) return Promise.resolve(false);
    if (this.caps && this.preferences.nativeGpu !== false && this.browserRetry !== channel) {
      return this.configure(channel,from,'start').then(opts => {
        if (!opts || this.active || this.networkOffline || this.store.cancel.signal.aborted) return false;
        this.start(channel,opts,from);
        return this.active?.settled.promise ?? false;
      });
    }
    this.start(channel,undefined,from).catch(() => {});
    return this.active?.settled.promise ?? Promise.resolve(false);
  }

  async start(channel, options, from) {
    if (this.active || this.networkOffline) return;
    this.error = null;
    const active = (this.active = { channel, options, from,  source:options?.source, title:options?.source?.title, status: 'Choose what to share…', settled: settleable() });
    this.draw();
    const browserRetry = this.browserRetry === channel;
    this.browserRetry = null;
    if (this.nativeAvailable && options && this.preferences.nativeGpu !== false && !browserRetry) {
      try {
        active.status = 'Choose a screen or window (Native NVENC)…';
        this.draw();
        const presence = await this.store.host('presence', { channel });
        if (this.active !== active) return;
        if (this.networkOffline) { this.stop(); return; }
        const [track, audioTrack] = allocateTracks(presence.tracks, 2);
        active.audioTrack = audioTrack;
        active.track = track;
        active.fps = Number(options.fps || this.preferences.fps) || 60;
        const bitrate = Number(options.bitrate ?? this.preferences.bitrate);
        active.kbps = bitrate ? bitrate * 1000 : Math.round(autoBitrateBps(this.preferences.resolution, active.fps) / 1000);
        active.nativePending = true;
        // The Windows app shows the local preview in a frame it serves;
        // the pictures never reach this page.
        if (this.caps.previewFrame === 'https://picker.noise.invalid/preview.html') active.previewFrame = this.caps.previewFrame;
        active.startId = crypto.randomUUID();
        const result = await window.__noiseDesktop.startNativeShare({
          channel, track, fps: active.fps, kbps: active.kbps, mode: options.preset !== 'Auto' ? 'manual' : 'auto',
          color: options.hdr ? 'hdr' : 'sdr', ...this.nativeOptions(options), startId: active.startId, audioTrack, ...this.getNativeCredentials(),
        });
        if (this.active !== active) {
          window.__noiseDesktop?.stopNativeShare?.({ shareId: result?.shareId, startId: active.startId }).catch(() => {});
          return;
        }
        active.nativeId = result.shareId;
        for (const detail of active.earlyEvents || []) this.nativeStatus(detail);
        delete active.earlyEvents;
        return;
      } catch (error) {
        if (this.active !== active) return;
        active.nativePending = false;
        if (this.networkOffline || ['forbidden', 'not_found', 'browser_media_disabled'].includes(error?.message)) {
          this.failed(active, error);
        } else {
          this.offerBrowserRetry(active,error.message);
        }
        return;
      }
    }
    await this.startBrowser(active);
  }

  nativeOptions(o) {
    return {sourceHandle:o.sourceHandle ?? null, resolution:o.resolution, codec:o.codec, audioMode:o.audioMode,
      cursor:o.cursor, maintainFps:o.maintainFps};
  }

  offerBrowserRetry(active, message) {
    this.browserRetry = active.channel;
    this.failed(active, Error((message || 'Native capture ended.') + ' Use the system picker to continue.'));
  }

  wentLive(active) {
    if (active.live) return;
    active.live = true;
    active.settled.done(true);
    this.announce?.('You are live' + (active.title ? ' · ' + active.title : ''));
  }

  nativeStatus(detail) {
    const active = this.active;
    if (!active?.nativePending || !detail || detail.startId !== active.startId) return;
    if (active.nativeId == null) {
      (active.earlyEvents ||= []).push(detail);
      return;
    }
    if (detail.shareId !== active.nativeId) return;
    if (detail.state === 'metrics' || detail.state === 'ready') {
      if (detail.audioMode && active.options) active.options.audioMode = detail.audioMode;
      if (detail.audioNotice) active.audioNotice = detail.audioNotice;
      if (detail.title) active.title = detail.title;
      if (detail.metrics) active.metrics = detail.metrics;
      if (detail.jpeg && !active.previewFrame && active.preview !== false) {
        const url = jpegUrl(detail.jpeg);
        if (url) { URL.revokeObjectURL(active.previewUrl || ''); active.previewUrl = url; }
      }
      if (detail.state === 'metrics') { this.draw(); return; }
    }
    if (detail.state === 'ready') {
      active.nativeReady = true;
      this.wentLive(active);
      active.status = 'Sharing via ' + (this.caps?.encoder || 'Native NVENC') + ' ' + (active.metrics?.codec || 'AV1').toUpperCase() + ' · ' + active.fps + ' fps · ' + active.kbps / 1000 + ' Mbps';
      this.draw();
    } else if (['cancelled', 'ended', 'error'].includes(detail.state)) {
      active.nativePending = false;
      if (detail.state === 'cancelled' || (detail.state === 'ended' && active.nativeReady)) {
        this.stop();
      } else if (active.nativeReady) {
        this.failed(active, Error(detail.message || 'Native capture ended.'));
      } else {
        this.offerBrowserRetry(active, detail.message);
      }
    }
  }

  async startBrowser(active) {
    const { channel } = active;
    if (navigator.userActivation && !navigator.userActivation.isActive) {
      this.offerBrowserRetry(active,'Capture needs a fresh click.');
      return;
    }
    try {
      const res = resolutionConstraints(this.preferences.resolution);
      let fps = Number(active.options?.fps || this.preferences.fps) || 60;
      // The chooser must open in the original click event. It can return video alone.
      const stream = await navigator.mediaDevices.getDisplayMedia({
        video: { ...res, frameRate: { ideal: fps, max: fps } },
        audio: displayAudioConstraints(active.options ? active.options.audioMode !== 'off' : this.preferences.audio),
        selfBrowserSurface: 'exclude',
        systemAudio: 'exclude',
      });
      if (this.active !== active) {
        for (const t of stream.getTracks()) t.stop();
        return;
      }
      if (this.networkOffline) {
        for (const t of stream.getTracks()) t.stop();
        this.stop();
        return;
      }
      active.stream = stream;
      const [video] = stream.getVideoTracks(),
        [audio] = stream.getAudioTracks();
      if (!video || video.readyState === 'ended')
        throw Error('There is no active picture to share.');
      active.title = streamTitle(video.label, this.ownerName?.(), video.getSettings?.().displaySurface);
      const capturedHeight = video.getSettings?.().height;
      active.hw4k60 = await probeHardware4k60(this.preferences.codec);
      if (this.active !== active) return;
      const customPref = this.preferences.bitrate > 0 || (this.preferences.resolution && this.preferences.resolution < 1440) || fps !== 60;
      const autoHeight = capturedHeight ? Math.min(this.preferences.resolution, capturedHeight) : 1440;
      active.options = customPref
        ? {preset:'Custom',resolution:this.preferences.resolution,fps,
            bitrate:Math.min(WEB_MAX_BITRATE_MBPS, this.preferences.bitrate || Math.round(autoBitrateBps(autoHeight,fps)/1e6)),
            codec:this.preferences.codec,audioMode:audio ? 'source' : 'off',maintainFps:true}
        : {preset:'Auto',resolution:1440,fps:60,bitrate:18,
            codec:this.preferences.codec,audioMode:audio ? 'source' : 'off',maintainFps:true};
      video.onended = () => { if (this.active === active) this.stop(); };
      const chosen = await this.configure(channel,active.from,'start');
      if (this.active !== active) return;
      if (!chosen || this.networkOffline) { this.stop(); return; }
      // Gate 4K60 on browser hardware-encode capability (`powerEfficient`) and
      // proven path bandwidth: without HW encode cap to 4K30; with HW encode
      // start at 4K30 until BWE proves >=24 Mbps, then promote to 4K60.
      if (chosen.resolution >= 2160 && chosen.fps >= 60 && chosen.codec !== this.preferences.codec) {
        const hw4k60 = await probeHardware4k60(chosen.codec);
        if (this.active !== active) return;
        active.hw4k60 = hw4k60;
      }
      const { want4k60, appliedOpts: startOpts } = resolveWeb4k60(chosen, active.hw4k60);
      reset4k60State(active, want4k60);
      active.options = chosen;
      fps = chosen.fps;
      if (audio) audio.enabled = chosen.audioMode !== 'off';
      await configurePicture(video, startOpts, () => this.active !== active);
      if (this.active !== active) return;
      if (this.networkOffline) { this.stop(); return; }
      if (audio)
        audio.onended = () => {
          if (this.active !== active) return;
          const why = this.limitText(active.limit);
          active.status = 'Sharing picture · Source audio ended' + (why ? ' · ' + why : '');
          this.draw();
        };
      active.status = 'Connecting share…';
      this.draw();
      const presence = await this.store.host('presence', { channel });
      if (this.active !== active) return;
      if (this.networkOffline) { this.stop(); return; }
      const [v, a] = allocateTracks(presence.tracks, audio ? 2 : 1);
      active.track = v;
      const maxBitrate = active.options.bitrate * 1_000_000;
      const probeHeight = capturedHeight ? Math.min(active.options.resolution, capturedHeight) : active.options.resolution;
      const videoCodec = await chooseVideoCodec(active.options.codec, {
        height: probeHeight, fps, bitrate: maxBitrate, maintainFps: startOpts.maintainFps,
      });
      if (this.active !== active) return;
      if (this.networkOffline) { this.stop(); return; }
      const buildEntries = (codec) => {
        const list = [
          {
            track: video,
            ...senderSettings(startOpts),
            scalabilityMode: 'L1T1',
            map: { kind: 'video', direction: 'publish', track: v, codec },
          },
        ];
        if (audio)
          list.push({
            track: audio,
            sendEncodings: [{ maxBitrate: 160_000, priority: 'high', networkPriority: 'high' }],
            map: {
              kind: 'audio',
              direction: 'publish',
              track: a,
              codec: 'opus',
              audio_source: { kind: 'game', video_track: v },
            },
          });
        return list;
      };
      const onConnected = async () => {
        if (this.active !== active) return;
        if (this.room(channel)?.streaming) {
          try { await this.writeBrowserSettings(active,active.options,active.title); }
          catch (error) { this.failed(active,error); return; }
          if (this.active !== active) return;
        }
        this.wentLive(active);
        active.status = this.sharingStatus(active);
        this.draw();
        this.watchQuality(active);
      };
      const connect = async (codec) => {
        const peer = (active.peer = new Peer(this.store, channel, (err) => this.failed(active, err)));
        active.codec = codec;
        try {
          await peer.start(buildEntries(codec), onConnected);
        } catch (err) {
          // Dispose only this peer: the capture stream stays live for a retry.
          peer.close();
          throw err;
        }
      };
      const available = AUTO_VIDEO_ORDER.filter((c) => senderCodecs('video', c).length > 0);
      const tryList = active.options.codec === 'auto'
        ? [videoCodec, ...available.filter((c) => c !== videoCodec)]
        : [videoCodec];
      let lastErr = null;
      for (let i = 0; i < tryList.length; i++) {
        const candidate = tryList[i];
        try {
          if (i > 0) {
            active.status = `Connecting share (${candidate.toUpperCase()})…`;
            this.draw();
          }
          await connect(candidate);
          lastErr = null;
          break;
        } catch (err) {
          lastErr = err;
          const canRetry = this.active === active && i + 1 < tryList.length && err?.message === 'unsupported_codec';
          if (!canRetry) throw err;
          console.warn(`Noise: ${candidate.toUpperCase()} screen share was refused; trying next codec`, err);
        }
      }
      if (lastErr) throw lastErr;
    } catch (e) {
      this.failed(active,e);
    }
  }

  limitText(limit) {
    if (limit === 'cpu') return "Sender's CPU is limiting the frame rate";
    if (limit === 'bandwidth') return 'Bandwidth is limiting quality';
    return '';
  }

  sharingStatus(active) {
    const [audio] = active.stream?.getAudioTracks() || [];
    let text = audio?.readyState === 'live' && audio.enabled ? 'Sharing picture and source audio' : 'Sharing picture only';
    if (active.statsSummary) text += ' · ' + active.statsSummary;
    const why = this.limitText(active.limit) || active.fpsWarning || active.negotiatedCapWarning;
    if (why) text += ' · ' + why;
    return text;
  }

  async setBrowserFps(active, targetFps, expectedGen = active.fps4kGen || 0) {
    const sender = active.peer?.pc?.getSenders().find((s) => s.track?.kind === 'video');
    if (!sender?.track) throw Error('No active video sender to update frame rate.');
    const track = sender.track;
    const prevParams = sender.getParameters();
    if (!prevParams?.encodings?.[0]) throw Error('Video sender has no active encoding to update.');
    const previousFps = prevParams.encodings[0].maxFramerate || (active.promoted4k60 ? 60 : 30);
    const prevContentHint = track.contentHint;
    const isStale = () =>
      this.active !== active ||
      (active.fps4kGen || 0) !== expectedGen ||
      sender.track !== track;
    const opts = { ...active.options, fps: targetFps };
    await configurePicture(track, opts, isStale);
    if (isStale()) {
      // Another transition, quality/source change, or stop now owns this track.
      throw Object.assign(Error('Stale frame-rate update'), { stale: true });
    }
    try {
      const params = sender.getParameters();
      if (!params?.encodings?.[0]) throw Error('Video sender encoding disappeared before update.');
      params.encodings[0].maxFramerate = targetFps;
      await sender.setParameters(params);
      const verified = sender.getParameters();
      const observedFps = verified?.encodings?.[0]?.maxFramerate;
      if (observedFps != null && observedFps !== targetFps) {
        throw Error(`Sender did not apply target frame rate (${observedFps} != ${targetFps}).`);
      }
    } catch (error) {
      if (!isStale()) {
        await configurePicture(track, { ...active.options, fps: previousFps }, isStale).catch(() => {});
        if (!isStale()) {
          track.contentHint = prevContentHint;
          const restore = sender.getParameters();
          if (restore?.encodings?.[0]) {
            restore.encodings[0].maxFramerate = previousFps;
            await sender.setParameters(restore).catch(() => {});
          }
        }
      }
      throw error;
    }
    if (isStale()) {
      throw Object.assign(Error('Stale frame-rate update'), { stale: true });
    }
  }

  async apply4k60Transition(active, targetFps, now = Date.now()) {
    const op = begin4k60Transition(active, targetFps, now);
    const isStale = () => this.active !== active || (active.fps4kGen || 0) !== op.gen;
    try {
      await this.setBrowserFps(active, targetFps, op.gen);
      if (isStale()) return false;
      const committed = commit4k60Gate(active, op, now);
      if (committed) {
        active.status = this.sharingStatus(active);
        this.draw?.();
      }
      return committed;
    } catch (error) {
      if (error?.stale || isStale()) {
        if (active.pending4kOp === op) active.pending4kOp = null;
        return false;
      }
      fail4k60Gate(active, op, error, now);
      console.warn(`Noise: failed to change 4K frame rate to ${targetFps} fps`, error);
      active.status = this.sharingStatus(active);
      this.draw?.();
      return false;
    }
  }

  // Sample the sender's stats so the sharer can see live resolution, FPS,
  // bitrate, hardware/software encoder status, and any CPU/bandwidth throttling.
  watchQuality(active) {
    clearInterval(active.qualityTimer);
    let previous, previousSource, lastEncodedAt = null;
    let detailPressure = 0, quiet = 0, adjustedTrack = null;
    const selection = {};
    let limitCandidate = null;
    let limitStreak = 0;
    let lastGate = null, promotionSamples = 0;
    // If a resolution increase immediately starves the encoder again, leave
    // it at the working size longer. Never delay a needed reduction.
    let lastUpscale = null, restoreAfter = 0, retryDelay = 0;
    let motionPressure = 0, sizeChanges = [], stableMotion = 0, quietSource = 0;
    let lastGen = active.fps4kGen;
    let sampling = false;
    active.qualityTimer = setInterval(async () => {
      const pc = active.peer?.pc;
      if (sampling || this.active !== active || !pc) return;
      sampling = true;
      try {
        const generation = active.fps4kGen;
        if (generation !== lastGen) {
          lastGen = generation;
          detailPressure = quiet = 0;
          previous = previousSource = undefined;
          lastEncodedAt = null;
          limitCandidate = null;
          limitStreak = 0;
          lastGate = null;
          promotionSamples = 0;
          lastUpscale = null;
          restoreAfter = retryDelay = 0;
          motionPressure = stableMotion = quietSource = 0;
          sizeChanges = [];
          active.limit = null;
          active.motionStarved = active.motionHealthy = 0;
        }
        const report = await pc.getStats();
        if (this.active !== active || pc !== active.peer?.pc || active.fps4kGen !== generation) return;
        const stats = Array.from(report.values());
        const outbound = selectVideoRtp(stats, selection, true);
        if (!outbound || (previous?.id === outbound.id && previous.timestamp >= outbound.timestamp)) return;
        const source = report.get(outbound.mediaSourceId) || stats.find((s) => s.type === 'media-source' && s.kind === 'video');
        const transport = report.get(outbound.transportId) || stats.find((s) => s.type === 'transport' && s.selectedCandidatePairId);
        const pair = report.get(transport?.selectedCandidatePairId) ||
          stats.find((s) => s.type === 'candidate-pair' && (s.selected || s.nominated) && s.state !== 'failed');
        const remote = report.get(outbound.remoteId) ||
          stats.find((s) => s.type === 'remote-inbound-rtp' && s.kind === 'video' && s.localId === outbound.id);
        const sameStream = previous?.id === outbound.id;
        const prev = sameStream ? previous : {};
        if (!sameStream) {
          active.motionStarved = active.motionHealthy = 0;
          lastEncodedAt = null;
        }
        previous = outbound;
        const dt = outbound.timestamp - prev.timestamp;
        const hasEncoded = Number.isFinite(outbound.framesEncoded);
        const frames = hasEncoded && Number.isFinite(prev.framesEncoded) ? outbound.framesEncoded - prev.framesEncoded : NaN;
        if ((sameStream && frames > 0) || (!sameStream && hasEncoded && outbound.framesEncoded > 0)) {
          lastEncodedAt = outbound.timestamp;
        }
        const sameSource = previousSource?.id === source?.id;
        const sameSize = sameSource && source?.height === previousSource?.height && source?.width === previousSource?.width;
        const sourceDelta = sameSource ? source?.frames - previousSource?.frames : NaN;
        const sourceDt = sameSource && source?.timestamp > previousSource?.timestamp ? source.timestamp - previousSource.timestamp : dt;
        previousSource = source;
        const bytes = outbound.bytesSent - prev.bytesSent;
        const mbps = dt > 0 && bytes >= 0 ? bytes * 8 / (dt * 1000) : NaN;
        const encMs = frames > 0 ? (outbound.totalEncodeTime - prev.totalEncodeTime) * 1000 / frames : NaN;
        const measuredFps = dt >= 500 && frames >= 0 ? frames * 1000 / dt : NaN;
        const stalledZeroFps = hasEncoded && lastEncodedAt != null && outbound.timestamp - lastEncodedAt >= 2000 && frames === 0;
        const fps = stalledZeroFps ? 0
          : Number.isFinite(measuredFps) ? measuredFps
          : Number.isFinite(outbound.framesPerSecond) ? outbound.framesPerSecond
          : (dt > 0 && frames >= 0 ? frames * 1000 / dt : NaN);
        const fmt = (n, digits = 0) => Number.isFinite(n) ? n.toFixed(digits) : '—';
        const impl = outbound.encoderImplementation || '';
        const efficient = outbound.powerEfficientEncoder;
        const tag = efficient === true || /nvenc|videotoolbox|accelerator|quick.?sync/i.test(impl) ? ' HW'
          : efficient === false || /libvpx|libaom|openh264|software/i.test(impl) ? ' SW' : '';
        const summary = [
          outbound.frameHeight && `${outbound.frameHeight}p${fmt(fps)}`,
          active.codec && active.codec.toUpperCase() + tag,
          Number.isFinite(mbps) && `${fmt(mbps, 1)} Mbps`,
        ].filter(Boolean).join(' · ');
        const reason = outbound.qualityLimitationReason;
        const rawLimit = reason === 'cpu' || reason === 'bandwidth' ? reason : null;
        // Require four consecutive samples (~4 s) before surfacing a limit warning
        // so brief startup or scene-change spikes do not flash false warnings.
        if (rawLimit && rawLimit === limitCandidate) {
          limitStreak++;
        } else {
          limitCandidate = rawLimit;
          limitStreak = rawLimit ? 1 : 0;
        }
        active.limit = limitStreak >= 4 ? limitCandidate : null;
        // Promote 4K30 -> 4K60 once HW encode is verified and outgoing BWE proves
        // >= 24 Mbps; step back to 4K30 if bandwidth/CPU cannot sustain it, with
        // >= 10 s hysteresis and doubling hold-off after each demotion.
        const sender = pc.getSenders?.().find((s) => s.track?.kind === 'video');
        const params = sender?.getParameters();
        const encoding = params?.encodings?.[0];
        const scale = encoding?.scaleResolutionDownBy || 1;
        const now = Date.now();
        // Keep the 4K promotion/demotion cadence independent of the
        // faster motion samples. Never combine samples across a long pause.
        const checkGate = !active.motionUpdate && (lastGate == null || now - lastGate >= 1900);
        if (checkGate) lastGate = now;
        const validMotionSample = dt >= 750 && dt < 4000 && frames >= 0;
        const bwe = pair?.availableOutgoingBitrate;
        // A short probe spike or a quiet sample right after restoring size
        // does not establish that the encoder can sustain 4K60.
        promotionSamples = active.want4k60 && !active.promoted4k60 && !active.switching &&
          !active.pending4kOp && !active.motionUpdate && validMotionSample && scale === 1 &&
          !rawLimit && Number.isFinite(bwe) && bwe >= WEB_4K60_PROMOTE_BPS &&
          frames * 1000 >= dt * 24 ? promotionSamples + 1 : 0;
        const nextFps = checkGate && (active.promoted4k60 || promotionSamples >= 3)
          ? step4k60Gate(active, { bwe, rawLimit, motionScaled: scale > 1, now }) : null;
        const captureFps = sourceDelta >= 0 && sourceDt > 0 ? 1000 * sourceDelta / sourceDt : source?.framesPerSecond;
        // On rapid scene changes Chromium H.264 screen mode can send almost
        // exclusively intra frames at 2-6 fps. Keep the requested resolution
        // and bitrate, but let the encoder use temporal prediction again.
        // Don't switch back just because that change restored cadence.
        const track = sender?.track;
        if (active.codec === 'h264' && !active.options.maintainFps && track &&
            validMotionSample && sameSource && Number.isFinite(captureFps) &&
            !active.pending4kOp && !active.switching && nextFps == null) {
          const target = Math.min(captureFps, encoding?.maxFramerate || active.options.fps || 30);
          const keys = outbound.keyFramesEncoded - prev.keyFramesEncoded;
          const starved = track.contentHint === 'detail' && target >= 15 && frames > 0 &&
            measuredFps < Math.min(12, target / 2) && keys >= frames / 2 && keys <= frames;
          detailPressure = starved ? detailPressure + dt : 0;
          quiet = adjustedTrack === track && track.contentHint === 'motion' && captureFps <= 5
            ? quiet + dt : 0;
          if (detailPressure >= 1900 || quiet >= 5000) {
            const recover = quiet >= 5000;
            detailPressure = quiet = 0;
            track.contentHint = recover ? 'detail' : 'motion';
            adjustedTrack = recover ? null : track;
          }
        } else {
          detailPressure = quiet = 0;
        }
        if (!validMotionSample || nextFps != null || !sameSize || active.switching || active.pending4kOp) {
          active.motionHealthy = active.motionStarved = 0;
          motionPressure = stableMotion = quietSource = 0;
          sizeChanges = [];
        }
        if (nextFps != null) {
          this.apply4k60Transition(active, nextFps, now);
        } else if (validMotionSample && active.options.maintainFps &&
                   !active.pending4kOp && !active.switching && !active.motionUpdate && encoding) {
          const encodedFps = 1000 * frames / dt;
          const sourceHeight = source?.height || sender?.track?.getSettings?.()?.height;
          const capFps = encoding.maxFramerate || active.options.fps || 0;
          const sourceFps = Number.isFinite(captureFps)
            ? (capFps > 0 ? Math.min(captureFps, capFps) : captureFps)
            : NaN;
          const starved = sourceFps >= 15 && encodedFps < Math.min(10, sourceFps / 3);
          active.motionStarved = starved ? (active.motionStarved || 0) + 1 : 0;
          const healthy = Number.isFinite(sourceFps)
            ? (encodedFps >= sourceFps * 0.85 || sourceFps < 10)
            : (scale > 1 && capFps > 0 && encodedFps >= capFps * 0.85);
          active.motionHealthy = healthy ? (active.motionHealthy || 0) + 1 : 0;
          const motionInput = Number.isFinite(sourceFps)
            ? { sourceFps, encodedFps, sourceHeight, keepMotion: true }
            : { sourceFps: capFps || 30, encodedFps, sourceHeight, keepMotion: true };
          const highRate = capFps >= 50;
          const moving = highRate && sameSize && sourceFps >= 40 && sourceHeight > 720;
          motionPressure = moving && encodedFps < sourceFps * 0.65 ? motionPressure + dt : 0;
          // A stable source with a repeatedly resizing browser encoder is
          // another sign of pressure. Hold the smaller observed size, even
          // if the average encoded frame rate happens to look healthy.
          sizeChanges = moving && scale === 1
            ? sizeChanges.filter(c => outbound.timestamp - c.at <= 12_000) : [];
          if (moving && scale === 1 && prev.frameHeight && outbound.frameHeight &&
              Math.abs(prev.frameHeight - outbound.frameHeight) > sourceHeight * 0.05) {
            const up = outbound.frameHeight > prev.frameHeight;
            if (sizeChanges.at(-1)?.up === up) sizeChanges.pop();
            sizeChanges.push({at:outbound.timestamp, up, height:Math.min(prev.frameHeight, outbound.frameHeight)});
          }
          // A static menu or one short burst of headroom says little about
          // whether full-size gameplay can resume. Require sustained recovery.
          stableMotion = healthy && (sourceFps >= 40 || encodedFps >= 0.85 * capFps) && !rawLimit
            ? stableMotion + dt : 0;
          quietSource = healthy && sourceFps < 40 && !rawLimit ? quietSource + dt : 0;
          const canRestore = outbound.timestamp >= restoreAfter && (highRate
            ? stableMotion >= 10_000 || quietSource >= 30_000
            : !rawLimit || active.motionHealthy >= 10);
          let next = (starved || (healthy && canRestore))
            ? motionScale(motionInput, scale, active.motionHealthy, active.motionStarved)
            : scale;
          if (next === scale && sizeChanges.length >= 3) {
            const floor = Math.min(...sizeChanges.map(c => c.height));
            if (floor >= 720) next = Math.max(1, sourceHeight / floor);
          } else if (next === scale && motionPressure >= 4_000) {
            next = motionStep(sourceHeight, outbound.frameHeight, scale);
          }
          if (next !== scale) {
            active.motionHealthy = active.motionStarved = 0;
            motionPressure = stableMotion = quietSource = 0;
            sizeChanges = [];
            // Avoid stacking the browser's own scale with our temporary
            // one. Return control once the unscaled stream can run again.
            encoding.scaleResolutionDownBy = next;
            params.degradationPreference = next > 1 ? 'maintain-resolution' : 'maintain-framerate';
            active.motionUpdate = sender.setParameters(params);
            try {
              await active.motionUpdate;
              if (next < scale) {
                lastUpscale = outbound.timestamp;
              } else if (lastUpscale != null) {
                if (outbound.timestamp - lastUpscale <= 10_000) {
                  retryDelay = Math.min(48_000, retryDelay ? retryDelay * 2 : 12_000);
                  restoreAfter = outbound.timestamp + retryDelay;
                } else {
                  retryDelay = 0;
                }
                lastUpscale = null;
              }
            } catch (error) {
              console.warn('Noise: could not adjust motion resolution', error);
            } finally {
              active.motionUpdate = null;
            }
            if (this.active !== active || pc !== active.peer?.pc || active.fps4kGen !== generation) return;
          }
        }
        active.metrics = {codec:active.codec, width:outbound.frameWidth,height:outbound.frameHeight,fps:Number.isFinite(fps) ? Math.round(fps) : null,mbps,hw:tag ? tag === ' HW' : null};
        active.statsSummary = summary;
        active.diagnostics = [
          `Browser capture ${fmt(captureFps)} fps · Encoded ${fmt(fps)} fps · ${fmt(outbound.frameWidth)}×${fmt(outbound.frameHeight)}`,
          `Requested ${active.options.resolution || '—'}p${active.options.fps} · Cap ${fmt(encoding?.maxFramerate)} fps · Scale ${fmt(scale, 2)}×`,
          `Encoder ${impl || '—'}${tag} · ${fmt(encMs, 2)} ms/frame · Limitation ${reason || '—'}`,
          `Payload ${fmt(mbps, 1)} Mbps · Target ${fmt(outbound.targetBitrate / 1e6, 1)} Mbps`,
          `BWE ${fmt(pair?.availableOutgoingBitrate / 1e6, 1)} Mbps · RTT ${fmt(pair?.currentRoundTripTime * 1000)} ms`,
          `Keyframes ${fmt(outbound.keyFramesEncoded)} · PLIs ${fmt(outbound.pliCount)} · NACKs ${fmt(outbound.nackCount)} · RTX ${fmt(outbound.retransmittedPacketsSent)}`,
          `Remote loss ${fmt(remote?.fractionLost * 100, 2)}% · ${fmt(remote?.packetsLost)} packets lost`,
        ].join('\n');
        active.status = this.sharingStatus(active);
        this.draw();
      } catch (error) {
        console.warn('Noise: could not read screen share stats', error);
      } finally {
        sampling = false;
      }
    }, 1000);
  }

  observe(channel, presence) {
    const active = this.active;
    if (active?.channel !== channel) return;
    const track = presence.tracks.find(t=>t.track === active.track && t.kind === 'video' && t.member_id === this.memberId());
    active.viewers = track?.viewers;
    active.allocation = track?.allocation;
    const grant = this.menu?.querySelector('[data-grant] small');
    if (grant) grant.textContent = grantText(active.allocation);
    const limited = active.allocation?.limiting_reason === 'server_upload';
    if (limited && !active.limited) {
      const title = 'Your stream is limited to ' + active.allocation.effective_kbps / 1000 + ' Mbps';
      this.announce?.(title);
      this.limitToast = toast('grant',title,'The server’s video budget is full · Details opens Sharing','Details',() => {
        this.openRoom?.(channel);
        const from = [...document.querySelectorAll('[data-action=share-voice-screen]')].find(e=>e.checkVisibility()) || this.rooms.get(channel)?.control || this.bannerParent();
        if (from && this.active === active) sharingMenu(this,from,true);
      });
    }
    if (!limited) this.limitToast?.remove();
    active.limited = limited;
  }

  async writeBrowserSettings(active, opts, title) {
    const {channel} = active;
    const presence = await this.store.host('presence',{channel});
    const root = presence.tracks.find(t=>t.kind==='video' && t.track===active.track && t.member_id===this.memberId());
    if (!root || this.active !== active || (active.generation != null && active.generation !== root.generation)) throw Error('Publication ended');
    active.generation = root.generation;
    await this.store.host('streaming',{op:'set_publication',channel,track:root.track,generation:root.generation,
      requested_kbps:opts.bitrate*1000,title:[...title].slice(0,128).join('')});
  }

  async changeBrowser(active, opts, mode, op, action) {
    if (active.motionUpdate) await active.motionUpdate.catch(() => {});
    if (this.active !== active || op.cancel) return;
    if (mode !== 'audio') {
      // Invalidate any in-flight 4K60 transition before changing source or quality.
      active.fps4kGen = (active.fps4kGen || 0) + 1;
      active.pending4kOp = null;
    }
    const senders = active.peer?.pc?.getSenders() || [];
    const video = senders.find(s=>s.track?.kind==='video');
    if (!video?.track) throw Error('Share connection ended.');
    const audio = active.audioSender ||= senders.find(s=>s.track?.kind==='audio');
    const previous = video.track, previousAudio = audio?.track;
    const { want4k60, appliedOpts: resolvedOpts } = resolveWeb4k60(opts, active.hw4k60);
    // Audio-only toggles keep the current 4K60 promotion state; any quality or
    // source change starts fresh (4K60 begins at 4K30 until BWE proves >=24 Mbps).
    const appliedOpts = mode === 'audio' && active.want4k60 && active.promoted4k60 && want4k60
      ? opts
      : resolvedOpts;
    const stream = mode === 'source' ? await navigator.mediaDevices.getDisplayMedia({
      video:captureConstraints(appliedOpts), audio:displayAudioConstraints(opts.audioMode!=='off'), systemAudio:'exclude',
    }) : null;
    const next = stream?.getVideoTracks()[0] || previous;
    if (stream && opts.audioMode==='off') for (const t of stream.getAudioTracks()) { t.stop(); stream.removeTrack(t); }
    const sound = stream?.getAudioTracks()[0] || null;
    // Audio alone (no new chooser): mute or unmute the current source's own
    // sound, keeping the same picture and sender.
    const ownSound = !stream && mode === 'audio' ? active.stream?.getAudioTracks() || [] : [];
    const soundWas = ownSound.map(t => t.enabled);
    let newAudioPeer, oldParams;
    try {
      if (op.cancel || this.active !== active) return;
      oldParams = video.getParameters();
      if ((stream && !stream.getVideoTracks().length) || !next || next.readyState !== 'live') throw Error('The selected source has no picture.');
      op.committing = true; action.disabled = true;
      await configurePicture(next, appliedOpts, () => this.active !== active);
      if (this.active !== active) return;
      if (stream && sound && !audio) {
        // A video-only offer has no audio sender. Negotiate the new source's
        // Opus track separately, bound to the existing video publication.
        sound.enabled = false;
        const presence = await this.store.host('presence', { channel: active.channel });
        if (this.active !== active) return;
        const [track] = allocateTracks(presence.tracks, 1);
        const ready = settleable();
        newAudioPeer = new Peer(this.store, active.channel, () => {
          ready.done(false);
          if (this.active === active && active.audioPeer === newAudioPeer && active.audioSender) {
            for (const track of active.stream.getAudioTracks()) { track.stop(); active.stream.removeTrack(track); }
            active.audioPeer = null;
            active.audioSender = null;
            active.options.audioMode = 'off';
            this.draw();
          }
        });
        active.audioPeer = newAudioPeer;
        newAudioPeer.life.signal.addEventListener('abort', () => ready.done(false), {once:true});
        await newAudioPeer.start([{track:sound, sendEncodings:[{maxBitrate:160_000, priority:'high', networkPriority:'high'}], map:{kind:'audio', direction:'publish', track, codec:'opus', audio_source:{kind:'game', video_track:active.track}}}], () => ready.done(true));
        if (!await ready.promise) throw Error('Could not connect the new source audio.');
        if (this.active !== active) return;
      }
      // Silence the previous binding before swapping its picture. Both new tracks
      // come from the same chooser result, even if it supplies video alone.
      if (stream && audio) { await audio.replaceTrack(null); if (this.active !== active) return; }
      if (stream) { await video.replaceTrack(next); if (this.active !== active) return; }
      const params = video.getParameters(), settings = senderSettings(appliedOpts);
      if (mode !== 'audio') {
        if (!params?.encodings?.[0]) throw Error('Video sender encoding disappeared before update.');
        Object.assign(params.encodings[0],settings.sendEncodings[0]);
        params.degradationPreference = settings.degradationPreference;
        await video.setParameters(params);
        if (this.active !== active) return;
      }
      if (stream && audio && sound) { await audio.replaceTrack(sound); if (this.active !== active) return; }
      for (const t of ownSound) t.enabled = opts.audioMode !== 'off';
      const title = stream ? streamTitle(next.label, this.ownerName?.(), next.getSettings?.().displaySurface) : active.title;
      if (this.room(active.channel)?.streaming) await this.writeBrowserSettings(active,opts,title);
      if (this.active !== active) return;
      const capKbps = active.peer?.negotiatedVideoMaxKbps;
      if (Number.isFinite(capKbps) && opts.bitrate * 1000 > capKbps) {
        active.negotiatedCapWarning = 'Negotiated session cap (' + (capKbps / 1000).toFixed(1) + ' Mbps) limits this upgrade';
      } else {
        active.negotiatedCapWarning = null;
      }
      if (mode !== 'audio') reset4k60State(active, want4k60);
      if (stream) {
        if (newAudioPeer) {
          // Peer.fail() aborts `life` only on terminal loss. A peer still in its
          // disconnect grace period stays bound; if it dies later, its failure
          // callback turns source audio off.
          if (!newAudioPeer.life.signal.aborted && sound.readyState === 'live') {
            active.audioSender = newAudioPeer.audioSender();
            sound.enabled = true;
          } else {
            // The picture and its host metadata have committed. Retire a peer
            // lost during the write and finish with the new picture alone.
            newAudioPeer.close();
            active.audioPeer = null;
            sound.stop();
            stream.removeTrack(sound);
            op.audioLost = true;
          }
        }
        for (const track of active.stream.getTracks()) { track.onended = null; track.stop(); }
        active.stream = stream; active.title = title; next.onended = () => { if (this.active === active) this.stop(); };
        opts.audioMode = stream.getAudioTracks().length ? 'source' : 'off';
      }
    } catch (e) {
      if (this.active === active && op.committing) {
        if (stream) {
          if (audio) await audio.replaceTrack(null).catch(() => {});
          if (this.active === active) await video.replaceTrack(previous).catch(() => {});
          if (this.active === active && audio) await audio.replaceTrack(previousAudio).catch(() => {});
        } else {
          const restoreOpts = active.want4k60 && !active.promoted4k60
            ? { ...active.options, fps: 30 }
            : active.options;
          await configurePicture(previous, restoreOpts, () => this.active !== active).catch(() => {});
        }
        if (this.active === active) {
          ownSound.forEach((t, i) => { t.enabled = soundWas[i]; });
          const restore = video.getParameters();
          if (restore?.encodings?.[0] && oldParams?.encodings?.[0]) {
            Object.assign(restore.encodings[0],oldParams.encodings[0]);
            restore.degradationPreference = oldParams.degradationPreference;
            await video.setParameters(restore).catch(() => {});
          }
        }
      }
      throw e;
    } finally {
      if (stream && active.stream !== stream) {
        newAudioPeer?.close();
        if (newAudioPeer && active.audioPeer === newAudioPeer) active.audioPeer = null;
        stream.getTracks().forEach(t=>t.stop());
      }
    }
  }

  async change(active, opts, mode) {
    if (!active || active.switching) return;
    const id = crypto.randomUUID();
    const op = active.switching = {id};
    const name = opts.source?.title || (mode === 'source' ? 'new source' : active.title);
    const banner = this.banner ||= document.createElement('div');
    banner.className = 'share-switch';
    this.bannerParent().prepend(banner);
    const action = document.createElement('button');
    action.textContent = 'Cancel';
    const label = document.createElement('span');
    label.textContent = mode === 'source' ? 'Switching to ' + name + '…' : 'Updating stream…';
    label.className = 'shimmer';
    banner.replaceChildren(label, action);
    this.announce?.(label.textContent);
    const bridge = window.__noiseDesktop;
    action.onclick = () => {
      op.cancel = true;
      if (active.nativePending) bridge.cancelShareUpdate({shareId:active.nativeId,requestId:id}).catch(()=>{});
      else if (!op.committing) { active.switching = null; banner.remove(); this.announce?.('Stream update cancelled'); }
    };
    try {
      if (active.nativePending) {
        const result = await bridge.updateNativeShare({shareId:active.nativeId,requestId:id,change:mode,
          ...this.nativeOptions(opts),fps:opts.fps,kbps:opts.bitrate*1000,color:opts.hdr?'hdr':'sdr',mode:opts.preset==='Auto'?'auto':'manual'});
        if (this.active !== active || active.switching !== op) return;
        if (result.state === 'cancelled') { banner.remove(); this.announce?.('Stream update cancelled'); return; }
        if (result.state !== 'ready') throw Error('Capture update failed');
        if (result.audioMode) opts.audioMode = result.audioMode;
        active.audioNotice = result.audioNotice;
        if (mode === 'source') active.source = opts.source;
        active.title = result.title || name;
      } else {
        await this.changeBrowser(active,opts,mode,op,action);
        if (op.cancel) return;
      }
      if (this.active !== active || active.switching !== op) return;
      active.options = opts;
      if (!active.nativePending) active.status = this.sharingStatus(active);
      banner.remove();
      this.announce?.(mode === 'source' ? 'Now sharing ' + active.title + (op.audioLost ? ' without audio. Source audio disconnected.' : '') : 'Stream settings updated');
      this.draw();
    } catch (e) {
      if (this.active !== active || active.switching !== op) return;
      const title = mode === 'source' ? 'Couldn’t switch to ' + name : 'Couldn’t update stream';
      const copy = document.createElement('div'), head = document.createElement('b'); head.textContent = title;
      copy.append(head,'Viewers still see ' + active.title + '. ' + (active.nativePending ? '' : e.message));
      banner.replaceChildren(icon('x',16),copy,action);
      action.disabled = false; action.textContent = 'Try again'; action.onclick = async () => {
        if (active.nativePending && mode==='source' && this.caps?.pickerFrame) { this.configure(active.channel,action,mode); return; }
        if (active.nativePending && mode==='source' && opts.source) {
          let session;
          try {
            session = await bridge.openSharePicker();
            opts.sourceHandle = await bridge.selectShareSource(session, opts.source.id);
          } catch { if (this.active === active) this.configure(active.channel, action, mode); return; }
          finally { if (session != null) Promise.resolve(bridge.closeSharePicker(session)).catch(() => {}); }
        }
        if (this.active===active) this.change(active,opts,mode);
      };
      banner.classList.add('failed'); this.announce?.(title);
    } finally { if (active.switching === op) active.switching = null; }
  }

  failed(active, error) {
    if (this.active !== active) return;
    const text =
      error.name === 'NotAllowedError'
        ? 'Screen sharing was cancelled or denied.'
        : {
            browser_media_disabled: 'Browser media is disabled on this host.',
            track_busy: 'A track was just taken. Try sharing again.',
            unsupported_codec: 'This browser and host could not agree on a video codec.',
          }[error.message] || error.message;
    this.error = { channel: active.channel, text };
    this.announce?.(text);
    this.stop();
  }

  stop() {
    const active = this.active;
    this.active = null;
    if (active) {
      active.fps4kGen = (active.fps4kGen || 0) + 1;
      active.pending4kOp = null;
    }
    removeSurface(this.sheet,this.menu,this.banner,this.limitToast);
    if (active?.previewUrl) URL.revokeObjectURL(active.previewUrl);
    if (active?.live) this.announce?.('Sharing ended');
    active?.settled?.done(false);
    if (active?.nativePending) window.__noiseDesktop.stopNativeShare({startId:active.startId}).catch(() => {});
    clearInterval(active?.qualityTimer);
    active?.audioPeer?.close();
    active?.peer?.close();
    for (const t of active?.stream?.getTracks() || []) {
      t.onended = null;
      t.stop();
    }
    this.draw();
  }

  retainRooms(ids) {
    const gone = (channel) => channel != null && !ids.includes(channel);
    // Room access ended in place, for a room with an open sheet, a share or
    // a selection made there (also after its sheet closed): the Windows app
    // retires this document's pickers, unused source handles and pending
    // frame work too.
    const lost = [...this.nativeRooms].some(gone) || gone(this.sheet?.open ? this.sheet.channel : null) || gone(this.active?.channel);
    if (this.sheet?.open && gone(this.sheet.channel)) removeSurface(this.sheet);
    if (this.active && gone(this.active.channel)) this.stop();
    if (gone(this.browserRetry)) this.browserRetry = null;
    if (gone(this.error?.channel)) this.error = null;
    for (const id of this.rooms.keys()) if (gone(id)) this.rooms.delete(id);
    for (const id of this.nativeRooms) if (gone(id)) this.nativeRooms.delete(id);
    if (lost) this.retireNative();
  }

  // A share still live in a room the page keeps goes on: the app then
  // retires only the selections.
  retireNative() {
    if (!this.caps) return;
    const keep = this.active?.nativeId;
    Promise.resolve(window.__noiseDesktop?.retireShares?.(keep == null ? undefined : {keepShareId:keep})).catch(() => {});
  }

  close() {
    this.stop();
    this.browserRetry = null;
    this.error = null;
    this.rooms.clear();
    this.nativeRooms.clear();
    // Sign-out without a navigation: the same, for every room.
    this.retireNative();
  }
}
