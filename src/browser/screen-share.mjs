import { Peer, allocateTracks, settleable, streamTitle } from './room-media.mjs';
import { picker, sharingMenu, senderHealth, senderConstraintText, toast, liveSummary, jpegUrl, selectVideoRtp, videoCandidatePair, hasStreamingBridge, INACTIVE_SHARE_MESSAGE } from './streaming.mjs';
import { removeSurface } from './extras.mjs';
import { icon, setIcon } from './icons.mjs';
import { canShareScreen } from './mac-settings.mjs';
import { MacShare, offerMacApp, pauseNotice, preloadMacOffer } from './mac-share.mjs';

const VOICE_SHARE_CONFLICT = 'conflict:voice_share_channel';
const shareConflict = message => typeof message === 'string' && message.includes(VOICE_SHARE_CONFLICT);
// W239 / design: share-audio. Ask first only when sound reaches wider than
// the chosen window, tab or app (a whole monitor with audio in a browser).
function browserWiderSound(video, audio) {
  return !!(audio && audio.readyState !== 'ended' && video?.getSettings?.().displaySurface === 'monitor');
}

const ALL_VIDEO_CODECS = ['av1', 'h265', 'h264', 'vp9', 'vp8'];


function senderCodecs(kind, codec) {
  return globalThis.RTCRtpSender?.getCapabilities?.(kind)?.codecs.filter(
    (c) => c.mimeType.toLowerCase() === kind + '/' + codec,
  ) || [];
}

function capabilityContentTypes(codec) {
  switch (codec) {
    case 'av1': return ['video/AV1'];
    case 'h265': return ['video/H265', 'video/H265;profile-id=1'];
    case 'h264': return ['video/H264; profile-level-id=640034', 'video/H264; profile-level-id=640032', 'video/H264; profile-level-id=42e01f'];
    case 'vp9': return ['video/VP9; profile-id=0'];
    case 'vp8': return ['video/VP8'];
    default: return [];
  }
}

export async function probeHardware4k60(preferred = 'auto') {
  const available = ALL_VIDEO_CODECS.filter(c => senderCodecs('video', c).length);
  if (!available.length) return false;
  const choices = preferred && preferred !== 'auto' ? [preferred] : available;
  const cfg = { width: 3840, height: 2160, framerate: 60, bitrate: 30_000_000 };
  return (await Promise.all(choices.map(c => isHardwareEfficient(c, cfg)))).some(Boolean);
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
      opts.fps = 60; // The browser gate supports 30 and 60 at 4K.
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
  active.slow4kEncode = false;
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

function below4k60Rate(options) {
  return options?.bitrate > 0 && options.bitrate * 1e6 < WEB_4K60_PROMOTE_BPS;
}

function webFpsWarning(options, requestedFps, want4k60, codec) {
  if (want4k60 && below4k60Rate(options))
    return 'Using 4K30 because 4K60 needs a bitrate limit of at least 24 Mbps';
  if (options.fps >= requestedFps) return null;
  return want4k60 ? 'Browser capture supports up to 60 fps at 4K'
    : 'Using 4K30 because hardware 4K60 was not confirmed for ' + codec.toUpperCase();
}

// Plan the next 4K frame-rate transition without committing state until the
// browser track and sender parameters actually succeed.
export function step4k60Gate(active, { bwe, rawLimit, motionScaled = false, now = Date.now() }) {
  if (!active.want4k60 || active.switching || active.pending4kOp || active.fps4kRetryExhausted) return null;
  if (now < (active.next4kRetryAt || 0)) return null;
  if (!active.promoted4k60) {
    const cooledDown = !active.last4kSwitchAt || now - active.last4kSwitchAt >= WEB_4K60_MIN_SWITCH_MS;
    if (
      cooledDown && !below4k60Rate(active.options) &&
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
      ? 'Couldn’t switch to 4K60; staying at 4K30'
      : 'Couldn’t step down to 4K30';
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

// Capability APIs are advisory and can hang on a driver query. Never
// hold a live capture open indefinitely waiting for an estimate.
async function boundedEstimate(promise, ms = 1000) {
  let timer;
  try {
    return await Promise.race([promise, new Promise(resolve => {
      timer = setTimeout(() => resolve(null), ms);
    })]);
  } catch { return null; }
  finally { clearTimeout(timer); }
}

// A constrained Windows H.264 sender can hit 60 encoded fps while large
// delta frames sit in the pacer for hundreds of milliseconds. Prefer the
// simpler profile only at startup and only for a smooth HD motion encode.
// The browser still chooses the implementation. A refusal retries all profiles.
export async function preferMotionBaseline(opts, capture) {
  const { width, height } = capture ?? {};
  const nav = globalThis.navigator;
  if (!opts.maintainFps || ![30,60].includes(opts.fps) || opts.resolution !== 1080 ||
      !(opts.bitrate >= 4 && opts.bitrate <= 6) ||
      !(height > 720 && height <= 1080 && width > 0 && width <= 1920) ||
      nav?.userAgentData?.platform !== 'Windows' || !nav.mediaCapabilities?.encodingInfo) return false;
  const profile = senderCodecs('video', 'h264').find(c =>
    /packetization-mode=1/i.test(c.sdpFmtpLine) && /profile-level-id=42e0/i.test(c.sdpFmtpLine));
  const id = /profile-level-id=(42e0[0-9a-f]{2})/i.exec(profile?.sdpFmtpLine)?.[1];
  if (!id) return false;
  const info = await boundedEstimate(Promise.resolve().then(() => nav.mediaCapabilities.encodingInfo({
    type: 'webrtc', video: { contentType: 'video/H264; profile-level-id=' + id,
      width, height, framerate: opts.fps, bitrate: opts.bitrate * 1e6 },
  })), 300);
  return info?.supported === true && info.smooth === true;
}

async function isHardwareEfficient(codec, cfg) {
  if (!globalThis.navigator?.mediaCapabilities?.encodingInfo) return null;
  return boundedEstimate((async () => {
    for (const contentType of capabilityContentTypes(codec)) {
      try {
        const info = await navigator.mediaCapabilities.encodingInfo({
          type: 'webrtc', video: { contentType, ...cfg },
        });
        if (info?.supported && info.smooth !== false && info.powerEfficient) return true;
      } catch {}
    }
    return false;
  })());
}

// Ordered once, at the beginning of a share. A new viewer or a fluctuating
// bitrate must not switch codecs under a running encoder.
export async function videoCodecOrder(preferred, target = {}, preview = null, nativeCodecs = null) {
  // The helper opens real NVENC sessions. WebView's send capabilities can
  // be much narrower, especially for HEVC, and do not apply to this path.
  const available = nativeCodecs ?? ALL_VIDEO_CODECS.filter(c => senderCodecs('video', c).length);
  if (preferred && preferred !== 'auto' && available.includes(preferred)) return [preferred];
  const height = Number(target.height) || 2160;
  const framerate = Number(target.fps) || 60;
  const bitrate = Math.min(Number(target.bitrate) || 15_000_000, 30_000_000);
  const cfg = { width: Number(target.width) || Math.round(height * 16 / 9), height, framerate, bitrate };
  const lowMotionBudget = target.maintainFps && height <= 720 && framerate <= 30 && bitrate <= 2_000_000;
  const viewers = preview?.decoders || [];
  // An unavailable snapshot is not evidence that the room is empty.
  const emptyRoom = Array.isArray(preview?.decoders) && !viewers.length && !preview.decoder_truncated;
  const options = new Map();
  await Promise.all(available.map(async codec => {
    const reports = preview?.decoder_states?.[codec];
    const states = viewers.map((v, i) => reports?.[i] ?? (preview.codec === codec ? v.state : 'unknown'));
    const unsupported = states.filter(s => s === 'unsupported').length;
    const known = states.length > 0 && !preview.decoder_truncated &&
      states.every(s => s === 'hardware' || s === 'software');
    const weak = states.includes('software') && (height > 1080 || framerate > 60);
    const hw = nativeCodecs !== null || await isHardwareEfficient(codec, cfg);
    // HEVC is optional even among Windows clients. Require an efficient
    // encoder and positive decoder reports, including the other publishers.
    if (codec === 'h265' && (!hw || !known)) return;
    options.set(codec, { hw, unsupported, ready: !weak && (emptyRoom || known) });
  }));
  // Avoid known incompatibilities before optimizing image quality. If
  // there is no common codec, favor the largest compatible group.
  const fewest = Math.min(...Array.from(options.values(), c => c.unsupported));
  const order = [];
  const prefer = codec => {
    if (options.get(codec)?.unsupported === fewest && !order.includes(codec)) order.push(codec);
  };
  const hardware = codec => options.get(codec)?.hw === true;
  // An empty room has no decoder reports for people who join later.
  if (emptyRoom) prefer('h264');
  for (const codec of ['av1', 'h265']) {
    if (hardware(codec) && options.get(codec).ready) prefer(codec);
  }
  if (hardware('h264')) prefer('h264');
  // Some hybrid laptops expose a low-power VP9 path that stalls at 4K.
  if (hardware('vp9') && height <= 1080 && framerate <= 60) prefer('vp9');
  // Software H.264 can drop almost every moving frame at 720p / 2 Mbps.
  if (lowMotionBudget) prefer('vp8');
  prefer('h264');
  if (hardware('av1')) prefer('av1');
  prefer('h265');
  if (hardware('vp8')) prefer('vp8');
  prefer('vp9');
  prefer('vp8');
  prefer('av1');
  return order;
}

export async function chooseVideoCodec(preferred, target = {}, preview = null) {
  return (await videoCodecOrder(preferred, target, preview))[0] ?? null;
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

// Use intermediate HD tiers for high-rate or constrained shares. Preserve
// the faster 30 fps recovery when the whole source fits the path.
function restoreScaleStep(scale, sourceHeight, useTiers) {
  if (!(scale > 1)) return 1;
  if (!useTiers || !(sourceHeight > 720)) return Math.max(1, scale / 2);
  const currentHeight = sourceHeight / scale;
  const nextHeight = [720, 1080, 1440, 2160].find(
    h => h > currentHeight * 1.05 && h < sourceHeight * 0.95,
  );
  return nextHeight ? sourceHeight / nextHeight : 1;
}

function neededBpsForHeight(height, fps, maxBitrate) {
  const base = height <= 720 ? 6_000_000 : height <= 1080 ? 10_000_000 : height <= 1440 ? 14_000_000 : 22_000_000;
  const scaled = fps >= 50 ? base : Math.round(base * 0.7);
  // Reaching a small Custom cap doesn't establish room to force 1080p
  // or larger. Keep the existing sub-HD escape on constrained paths.
  return height <= 720 && maxBitrate > 0 ? Math.min(scaled, Math.round(maxBitrate * 0.85)) : scaled;
}

async function configurePicture(track, opts, isStale = null, keepHint = false) {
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
  if (!keepHint && !isStale?.()) track.contentHint = opts.maintainFps ? 'motion' : 'detail';
}

function autoBitrateBps(resolution, fps) {
  const height = Number(resolution) || 2160;
  const base = height <= 720 ? 8_000_000 : height <= 1080 ? 14_000_000 : height <= 1440 ? 20_000_000 : 30_000_000;
  if (fps >= 120) return Math.round(base * 1.35);
  return fps >= 60 ? base : Math.round(base * 0.7);
}

function sourceRateMbps(height, resolution, fps) {
  const tier = height ? Math.min(resolution || 2160, height) : 1440;
  return Math.min(WEB_MAX_BITRATE_MBPS, Math.round(autoBitrateBps(tier, fps) / 1e6));
}

function nativeRateMode(options) {
  return options.preset === 'Auto' || options.adaptiveRate ? 'auto' : 'manual';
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
    if (window.noiseMac?.request && getNativeCredentials) {
      this.mac = new MacShare(this, window.noiseMac);
    } else if (desktop?.startNativeShare && getNativeCredentials) {
      this.nativeCheck = 'pending';
      this.nativeNotice = 'The NVIDIA encoder check is still running.';
      desktop.getState().then((state) => {
        if (store.cancel.signal.aborted) return;
        const outdated = !hasStreamingBridge(desktop, state);
        if (!outdated && state.streaming?.codecs?.length) this.caps = state.streaming;
        // Native capture runs only through the app's v1 streaming bridge.
        this.nativeAvailable = state.nativeShareAvailable === true && !!this.caps;
        this.nativeCheck = this.nativeAvailable ? null : !state.nativeShareAvailable
          ? 'helper_missing' : outdated ? 'bridge_outdated' : 'probe_failed';
        this.nativeNotice = this.nativeAvailable ? '' : !state.nativeShareAvailable
          ? 'The Windows capture helper is unavailable.'
          : outdated ? 'This Windows client needs an update for native capture.'
          : 'Noise found no usable NVIDIA encoder at startup.';
        this.nativeCheckFinished();
      }).catch(() => {
        if (store.cancel.signal.aborted) return;
        this.nativeCheck = 'check_failed';
        this.nativeNotice = 'Noise couldn’t check the Windows capture helper.';
        this.nativeCheckFinished();
      });
      window.addEventListener('noise-desktop-share', (event) => this.nativeStatus(event.detail), { signal: store.cancel.signal });
    } else {
      preloadMacOffer(this);
    }
    window.addEventListener('noise-desktop-lifecycle', (event) => this.lifecycle(event.detail?.type), { signal: store.cancel.signal });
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
    control.onclick = () => this.activate(room.channel_id, control);
    this.draw();
  }

  bindDock(channel, control) {
    this.dock = control ? {channel, control} : null;
    if (control) {
      control.onclick = () => this.activate(channel,control);
      this.updateControl(channel,control);
    }
  }

  nativeCheckFinished() {
    // Never replace a live browser capture when the startup probe finishes.
    // Keep the original reason if the user started before a successful probe.
    if (this.active?.browserReason === 'pending') {
      this.active.browserReason = this.nativeCheck || 'pending';
      this.active.captureNotice = this.nativeNotice ||
        'This share started before the encoder check finished. Native capture is available on your next share.';
    }
    this.draw();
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
    control.title = current ? (live ? 'Sharing' : 'Cancel share') : this.browserRetry === channel ? 'Use the system picker' : 'Share screen';
    // The voice panel's Go live button names itself with visible text.
    const label = control.querySelector('.vc-label');
    if (label) {
      label.textContent = live ? 'Sharing' : current ? 'Cancel share' : this.browserRetry === channel ? 'Use the system picker' : 'Go live';
      setIcon(control, live ? 'radio' : 'share');
      if (live && !control.querySelector('.share-caret')) control.append(icon('down',12,'share-caret'));
      if (!live) control.querySelector('.share-caret')?.remove();
      control.setAttribute('aria-haspopup',live || (!current && (this.caps || this.mac)) ? 'dialog' : 'false');
      // The voice panel's icon-only Go live: its name is its word, its
      // tooltip what a click does.
      if (control.classList.contains('vc-icon')) control.setAttribute('aria-label', label.textContent);
    }
    else {
      // The sidebar's share control names itself; while you share, its
      // tooltip also carries the share's detail (encoder, codec, rate),
      // which no longer runs under your row (rc.4 owner feedback).
      control.setAttribute('aria-label',control.title);
      control.setAttribute('aria-haspopup', live || (!current && (this.caps || this.mac)) ? 'dialog' : 'false');
      if (current && this.active.status) control.title += ' · ' + this.active.status;
    }
    control.setAttribute('aria-pressed',String(!!current));
    control.classList.toggle('is-active', !!current);
    control.classList.toggle('needs-picker', !current && this.browserRetry===channel);
    // design: permission. A device that can never share has no button for it.
    control.hidden = !current && !canShareScreen();
    // Stop remains reachable through the offline grace period even if
    // starting another capture is currently impossible.
    control.disabled = !current && (!!this.active || !!this.networkOffline ||
      (!this.mac && !(this.nativeAvailable && this.preferences.nativeGpu !== false) &&
        (!navigator.mediaDevices?.getDisplayMedia || !globalThis.RTCPeerConnection)));
  }

  draw() {
    this.menu?.refreshMac?.();
    const health = this.menu?.querySelector?.('.sender-health');
    if (health && this.active) health.textContent = senderHealth(this.active).details;
    const summary = this.menu?.querySelector?.('.share-diagnostics:not(.share-health) div');
    if (summary && this.active?.diagnostics) summary.textContent = this.active.diagnostics;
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

  async previewShare(channel, opts, native = false) {
    const codec = !opts.codec || opts.codec === 'auto' ? (native ? this.caps.codecs[0] : 'h264') : opts.codec;
    const height = opts.resolution, width = Math.round(height * 16 / 9);
    const preview = this.room?.(channel)?.streaming ? await boundedEstimate(this.store.host('streaming', {
      op:'preview', channel, requested_kbps:opts.bitrate * 1000, codec, width, height, fps:opts.fps,
    }), 1500) : null;
    if (native) {
      const available = opts.hdr ? this.caps.codecs.filter(c => c === 'av1') : this.caps.codecs;
      const order = await videoCodecOrder(opts.codec, {height, fps:opts.fps}, preview, available);
      return {preview, order};
    }
    const settings = this.active?.stream?.getVideoTracks()[0]?.getSettings?.();
    const scale = settings?.width && settings.height
      ? Math.min(1, width / settings.width, height / settings.height) : 1;
    const order = await videoCodecOrder(opts.codec, {
      width: Math.round(settings?.width * scale) || width,
      height: Math.round(settings?.height * scale) || height,
      fps: opts.fps, bitrate: opts.bitrate * 1_000_000, maintainFps: opts.maintainFps,
    }, preview);
    return { preview, order };
  }

  configure(channel, from, mode, review = null) {
    if (this.caps) this.nativeRooms.add(channel);
    const chosen = settleable();
    picker(this,channel,from,mode,chosen.done,review);
    if (mode !== 'start' && !review) {
      const active = this.active;
      const revision = active?.sourceRevision;
      chosen.promise.then(opts => {
        if (!opts || active !== this.active) return;
        if (mode === 'audio' && revision !== active.sourceRevision) {
          this.announce?.('The shared source changed. Choose Audio again.');
          return;
        }
        this.change(active,opts,mode);
      });
    }
    return chosen.promise;
  }

  // W239: changing source opens the picker directly in a browser, and opens
  // the one-choice Windows picker on Windows.
  // `sound`: chosen from the Audio row, which asks for sound again.
  changeSource(active, from = active?.from, sound = false) {
    if (!active || active !== this.active || active.switching) return;
    if (active.nativePending) { this.configure(active.channel, from, 'source'); return; }
    const askAudio = sound || (!active.mutedAudio && !active.soundOff && this.preferences.audio !== false);
    const nextOpts = { ...active.options, audioMode: askAudio ? 'source' : 'off' };
    return this.change(active, nextOpts, 'source', sound ? null : active.mutedAudio || null);
  }

  // Show the alternative before a picker confirmation. Never reuse a
  // source handle, change a saved preference or switch a live encoder.
  nativeSuggestion(channel) {
    const preferred = this.preferences.codec || 'auto';
    const codecs = this.caps?.codecs || [];
    if (this.retryH264?.channel === channel && preferred === this.retryH264.preference && codecs.includes('h264')) {
      const failed = this.retryH264.failed;
      return {codec:'h264', reason:'native_retry', failed,
        notice:failed + ' couldn’t start. Choose a new source to try native H.264.'};
    }
    if (['av1','h265','h264'].includes(preferred) && !codecs.includes(preferred) && codecs.length) {
      return {codec:'auto', reason:'unsupported_codec',
        notice:preferred.toUpperCase() + ' is unavailable on this NVIDIA encoder. Automatic is selected for this share.'};
    }
    return null;
  }

  begin(channel, from = document.activeElement) {
    if (this.blocked?.(channel)) return Promise.resolve(false);
    if (this.active) return this.active.channel === channel ? this.active.settled.promise : Promise.resolve(false);
    if (this.networkOffline || this.store?.cancel?.signal.aborted) return Promise.resolve(false);
    if (this.mac) return this.mac.begin(channel, from);
    const offer = offerMacApp(this, channel, from);
    if (offer) return offer;
    const preferred = this.preferences.codec;
    const suggestion = this.nativeSuggestion(channel);
    const nativeCodec = !!suggestion || !preferred || preferred === 'auto' || this.caps?.codecs?.includes(preferred);
    if (this.caps && this.nativeAvailable && nativeCodec && this.preferences.nativeGpu !== false && this.browserRetry !== channel) {
      return this.configure(channel,from,'start').then(opts => {
        if (!opts || this.active || this.networkOffline || this.store.cancel.signal.aborted) return false;
        this.start(channel,opts.browserCapture ? undefined : opts,from,
          opts.browserCapture ? opts.notice || 'You chose browser capture for viewer compatibility.' : '',
          opts.browserCapture ? opts.reason || 'compatibility' : null);
        return this.active?.settled.promise ?? false;
      });
    }
    const retry = this.browserRetry === channel && this.retryCapture;
    const notice = this.preferences.nativeGpu === false ? ''
      : retry ? retry.notice
      : this.browserRetry === channel ? 'Native capture failed on the previous attempt.'
      : this.nativeAvailable && !nativeCodec ? 'NVENC can’t use ' + preferred.toUpperCase() + ' here. Choose Automatic in streaming settings to use native capture.'
      : this.nativeNotice;
    const reason = this.preferences.nativeGpu === false ? (window.__noiseDesktop?.startNativeShare ? 'disabled' : null)
      : retry ? retry.reason
      : this.browserRetry === channel ? 'native_retry'
      : this.nativeAvailable && !nativeCodec ? 'unsupported_codec' : this.nativeCheck;
    this.start(channel,undefined,from,notice,reason).catch(() => {});
    return this.active?.settled.promise ?? Promise.resolve(false);
  }

  // A local or remote call can change while the chooser, codec probe or
  // signaling is pending. Recheck before the next external action.
  checkChannel(channel) {
    if (this.blocked?.(channel, {quiet:true})) throw Error(VOICE_SHARE_CONFLICT);
  }

  async start(channel, options, from, captureNotice, browserReason) {
    // The viewer may have joined a call while the picker was open.
    if (this.active || this.networkOffline || this.blocked?.(channel)) return;
    this.error = null;
    const active = (this.active = { channel, options, from, captureNotice, browserReason, source:options?.source, title:options?.source?.title, status: 'Choose what to share…', settled: settleable() });
    this.draw();
    const browserRetry = this.browserRetry === channel;
    this.browserRetry = null;
    this.retryCapture = null;
    this.retryH264 = null;
    if (this.nativeAvailable && options && this.preferences.nativeGpu !== false && !browserRetry) {
      try {
        active.status = 'Choose a screen or window (Native NVENC)…';
        this.draw();
        const presence = await this.store.host('presence', { channel });
        if (this.active !== active) return;
        if (this.networkOffline) { this.stop(); return; }
        this.checkChannel(channel);
        const [track, audioTrack] = allocateTracks(presence.tracks, 2);
        active.audioTrack = audioTrack;
        active.track = track;
        active.fps = Number(options.fps || this.preferences.fps) || 60;
        const bitrate = Number(options.bitrate ?? this.preferences.bitrate);
        active.kbps = bitrate ? bitrate * 1000 : Math.round(autoBitrateBps(this.preferences.resolution, active.fps) / 1000);
        // Resolve Auto again at confirmation in case room membership
        // changed while the source picker was open. Pin it across updates.
        if (!options.codec || options.codec === 'auto') {
          const codecs = this.caps.codecs;
          const order = codecs?.length === 1 && codecs[0] !== 'h265' ? codecs
            : (await this.previewShare(channel, options, true)).order;
          const codec = order[0];
          if (this.active !== active) return;
          if (this.networkOffline) { this.stop(); return; }
          this.checkChannel(channel);
          if (!codec) throw Error('No compatible automatic native codec was confirmed.');
          // Auto can be a one-share choice, including when the saved
          // encoder is unavailable. A later settings edit takes precedence.
          if ((codec === 'h265' || codec === 'av1') && order.includes('h264')) {
            active.retryPreference = this.preferences.codec || 'auto';
          }
          active.options = options = {...options, codec};
        }
        active.codec = options.codec;
        // HDR needs AV1. Without it the share starts in standard colour.
        active.options = options = {...options, hdr: this.preferences.hdr === true && this.caps.hdr === true && options.codec === 'av1'};
        active.nativePending = true;
        // The Windows app shows the local preview in a frame it serves;
        // the pictures never reach this page.
        if (this.caps.previewFrame === 'https://picker.noise.invalid/preview.html') active.previewFrame = this.caps.previewFrame;
        active.startId = crypto.randomUUID();
        const result = await window.__noiseDesktop.startNativeShare({
          channel, track, fps: active.fps, kbps: active.kbps, mode: nativeRateMode(options),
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
        if (error?.message === 'Document retired') {
          this.stop();
        } else if (error?.message === 'Inactive server') {
          this.failed(active, Error(INACTIVE_SHARE_MESSAGE));
        } else if (this.networkOffline || ['forbidden', 'not_found', 'browser_media_disabled'].includes(error?.message)) {
          this.failed(active, error);
        } else {
          this.offerBrowserRetry(active,error.message);
        }
        return;
      }
    }
    await this.startBrowser(active);
  }

  // Sound from another app than the shared window (Windows app,
  // streaming.audioSourceSwitch): only its title is kept, for the menu.
  noteAudioSource(active, detail) {
    const custom = detail.audioSource === 'custom' && detail.audioMode === 'app';
    active.audioSource = custom ? 'custom' : null;
    active.audioTitle = custom && typeof detail.audioTitle === 'string' ? [...detail.audioTitle].slice(0, 128).join('') : '';
  }

  noteAudioTarget(active, detail) {
    // Source titles are not identities. Only a helper which can check a
    // committed revision can safely offer a one-tap game binding.
    active.sourceRevision = detail.sourceRevision;
    active.gameAudioAvailable = Number.isSafeInteger(detail.sourceRevision) &&
      detail.gameAudioAvailable === true && !!detail.title;
  }

  setStreamAudio(active, audioMode) {
    const mute = audioMode === 'off';
    const scope = active.audioSource === 'custom' ? 'custom'
      : active.appAudioPaused ? 'app' : active.options.audioMode;
    return this.change(active, {...active.options, audioMode}, 'audio', mute ? scope : null);
  }

  offerGameAudio(active) {
    const revision = active.sourceRevision;
    const title = active.title + ' started';
    const detail = 'Stream audio is still muted.';
    this.audioToast = toast('game-audio', title, detail, 'Share game audio', () => {
      if (this.active !== active || active.switching || revision !== active.sourceRevision ||
          !active.gameAudioAvailable || active.mutedAudio !== 'app' || active.options.audioMode !== 'off') return;
      this.setStreamAudio(active, 'app');
    }, {dismissible:true});
    this.announce?.(title + '. ' + detail);
  }

  nativeOptions(o) {
    return {sourceHandle:o.sourceHandle ?? null, resolution:o.resolution, codec:o.codec, audioMode:o.audioMode,
      cursor:o.cursor, maintainFps:o.maintainFps};
  }

  offerBrowserRetry(active, message) {
    // Switching encoder or picker cannot resolve a channel conflict.
    if (shareConflict(message)) {
      this.failed(active, Error(VOICE_SHARE_CONFLICT));
      return;
    }
    if (active.retryPreference && !active.nativeReady &&
        active.retryPreference === (this.preferences.codec || 'auto')) {
      const failed = active.codec === 'av1' ? 'AV1' : 'HEVC';
      this.retryH264 = {channel:active.channel, failed, preference:active.retryPreference};
      this.failed(active, Error('Native ' + failed + ' couldn’t start. Choose Go live to try H.264.'));
      return;
    }
    this.browserRetry = active.channel;
    this.retryCapture = null;
    this.failed(active, Error((message || 'Native capture ended.') + ' Use the system picker to continue.'));
  }

  nativeStatusText(active) {
    const codec = (active.codec || active.metrics?.codec || '').toUpperCase();
    return 'Sharing via ' + (this.caps?.encoder || 'Native NVENC') + ' ' + codec + ' · ' +
      active.fps + ' fps · ' + active.kbps / 1000 + ' Mbps target';
  }

  wentLive(active) {
    if (active.live) return;
    active.live = true;
    active.settled.done(true);
    this.announce?.('You are live' + (active.title ? ' · ' + active.title : ''));
    if (!active.paused && (!active.mac || active.shareOnPick)) this.liveToast = liveSummary(this, active);
  }

  nativeStatus(detail) {
    const active = this.active;
    if (!active?.nativePending || !detail || detail.startId !== active.startId) return;
    if (active.nativeId == null) {
      (active.earlyEvents ||= []).push(detail);
      return;
    }
    if (detail.shareId !== active.nativeId) return;
    if (detail.state === 'paused' || detail.state === 'live') { this.nativePaused(active, detail); return; }
    if (detail.state === 'metrics' || detail.state === 'ready') {
      if (detail.sourceRevision < active.sourceRevision) return;
      if (detail.sourceRevision != null || detail.sourceChanged) this.noteAudioTarget(active, detail);
      if (detail.audioMode) {
        if (active.options) active.options.audioMode = detail.audioMode;
        active.appAudioPaused = detail.audioMode === 'off' && detail.appAudioPaused === true;
        this.noteAudioSource(active, detail);
      }
      if (detail.audioMode || detail.audioNotice) active.audioNotice = detail.audioNotice;
      if (detail.sourceChanged) {
        // A game-follow switch did not come from this page's old picker.
        // Its process and dimensions cannot be inferred from that source.
        active.source = null;
        if (active.options) active.options.source = null;
        active.appAudioAvailable = detail.appAudioAvailable ?? (detail.audioMode === 'app');
        active.metrics = null;
        removeSurface(this.audioToast, this.menu);
      }
      if (detail.title) active.title = detail.title;
      if (detail.sourceChanged && active.mutedAudio === 'app' && active.gameAudioAvailable &&
          detail.audioMode === 'off' && !active.appAudioPaused) this.offerGameAudio(active);
      if (detail.sourceChanged && active.live && !active.paused && this.liveToast?.isConnected) {
        this.liveToast = liveSummary(this, active);
      }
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
      active.status = this.nativeStatusText(active);
      this.draw();
    } else if (['cancelled', 'ended', 'error'].includes(detail.state)) {
      active.nativePending = false;
      if (detail.state === 'cancelled' || (detail.state === 'ended' && active.nativeReady)) {
        this.stop();
      } else if (active.nativeReady && (detail.retryWithBrowser !== true || this.networkOffline)) {
        this.failed(active, Error(detail.message || 'Native capture ended.'));
      } else {
        this.offerBrowserRetry(active, detail.message);
      }
    }
  }

  // The Windows app pauses a share when the PC locks or sleeps and when the
  // shared window is minimised. It never starts again by itself.
  nativePaused(active, detail) {
    this.setPaused(active, detail.state === 'paused', detail.canResume === true);
  }

  setPaused(active, paused, canResume = false) {
    active.paused = paused;
    active.canResume = paused && canResume;
    active.metrics = null;
    active.status = paused ? 'Sharing paused' : active.nativePending ? this.nativeStatusText(active) : this.sharingStatus(active);
    removeSurface(this.menu);
    if (paused) {
      removeSurface(this.liveToast);
      pauseNotice(this, active, {current:() => this.active === active, resume:() => this.resume(active)});
    } else active.pauseToast?.remove();
    if (active.stream) this.reportBrowserShare(active);
    this.draw();
  }

  // The page holds back its own browser capture (W193): nothing leaves this
  // PC from the lock until the person presses Resume.
  lifecycle(type) {
    const away = this.away ||= new Set();
    if (type === 'lock' || type === 'sleep') away.add(type);
    else if (type === 'unlock') away.delete('lock');
    else if (type === 'wake') away.delete('sleep');
    else return;
    const active = this.active;
    if (!active?.stream) return;
    if (!away.size) { if (active.paused) this.setPaused(active, true, true); return; }
    const resuming = active.switching === 'resume';
    if (!active.live || (active.switching && !resuming) || !this.canPause(active)) { this.stop(); return; }
    for (const track of active.stream.getTracks()) track.enabled = false;
    const paused = active.paused;
    active.pauses = (active.pauses || 0) + 1;
    this.setPaused(active, true);
    if (!paused || resuming) this.writePaused(active, true).catch(() => {});
  }

  canPause(active) { return !!this.room?.(active.channel)?.streaming; }

  // In order, so a slow pause never lands after the resume.
  writePaused(active, paused) {
    const write = () => this.store.host('streaming', {op:'set_paused', channel:active.channel, track:active.track,
      generation:active.generation ?? null, paused});
    return active.pauseWrite = (active.pauseWrite || Promise.resolve()).then(write, write);
  }

  async resume(active) {
    if (this.active !== active || !active.canResume || active.switching) return;
    if (this.networkOffline) { this.announce?.('Reconnect before changing your stream.'); return; }
    active.switching = 'resume';
    try {
      if (active.nativePending) await window.__noiseDesktop.resumeNativeShare({shareId:active.nativeId});
      else {
        const { pauses } = active;
        await this.writePaused(active, false);
        // Locked again meanwhile: that pause was written after this resume.
        if (this.active !== active || active.pauses !== pauses) return;
        for (const track of active.stream.getTracks()) track.enabled = track.kind === 'video' || active.options.audioMode === 'source';
        this.setPaused(active, false);
      }
    } catch (error) {
      if (this.active === active) this.announce?.(error?.message || 'Couldn’t resume sharing. Try again.');
    } finally {
      active.switching = null;
      if (this.active === active) this.draw();
    }
  }

  // The Windows app keeps private notifications off a shared whole screen.
  // Older apps read only a truthy or false value, so the end stays `false`.
  // After a lock the app waits for `paused`, or ends the share itself.
  reportBrowserShare(active = null) {
    globalThis.window?.__noiseDesktop?.reportBrowserShare?.(!!active && {active:true, canPause:this.canPause(active), paused:!!active.paused,
      screen:active.stream.getVideoTracks()[0]?.getSettings?.().displaySurface === 'monitor'});
  }

  async startBrowser(active) {
    const { channel } = active;
    if (navigator.userActivation && !navigator.userActivation.isActive) {
      // Activation can expire on a browser-only client as well. A fresh
      // picker gesture is needed, but no native encoder failed here.
      this.browserRetry = channel;
      this.retryCapture = {reason:active.browserReason, notice:active.captureNotice};
      this.failed(active, Error('Capture needs a fresh click. Use the system picker to continue.'));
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
        windowAudio: 'window',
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
      // Take ownership before validating so failed() releases every track.
      active.stream = stream;
      this.checkChannel(channel);
      this.reportBrowserShare(active);
      const [video] = stream.getVideoTracks();
      const [pickedAudio] = stream.getAudioTracks();
      if (!video || video.readyState === 'ended')
        throw Error('There is no active picture to share.');
      active.title = streamTitle(video.label, this.ownerName?.(), video.getSettings?.().displaySurface);
      const capturedHeight = video.getSettings?.().height;
      const customPref = this.preferences.bitrate > 0 || (this.preferences.resolution && this.preferences.resolution < 1440) || fps !== 60;
      active.options = customPref
        ? {preset:'Custom',resolution:this.preferences.resolution,fps,
            sourceRate:!this.preferences.bitrate,
            bitrate:Math.min(WEB_MAX_BITRATE_MBPS, this.preferences.bitrate || sourceRateMbps(capturedHeight,this.preferences.resolution,fps)),
            codec:this.preferences.codec,audioMode:pickedAudio ? 'source' : 'off',maintainFps:true}
        : {preset:'Auto',resolution:1440,fps:60,bitrate:18,
            codec:this.preferences.codec,audioMode:pickedAudio ? 'source' : 'off',maintainFps:true};
      video.onended = () => { if (this.active === active) this.stop(); };
      // W239: go live straight after the picker unless sound reaches wider than chosen.
      const chosen = browserWiderSound(video, pickedAudio)
        ? await this.configure(channel, active.from, 'start')
        : { ...active.options };
      if (this.active !== active) return;
      if (!chosen || this.networkOffline) { this.stop(); return; }
      this.checkChannel(channel);
      // The chooser runs before the sheet. Discard sound declined there
      // instead of negotiating a silent Opus sender for the whole share.
      const audio = chosen.audioMode === 'source' ? pickedAudio : null;
      active.soundOff = !!pickedAudio && !audio;
      for (const track of stream.getAudioTracks()) {
        if (track !== audio) { track.stop(); stream.removeTrack(track); }
      }
      // Recheck the room on confirmation, in case someone joined or left
      // while the sheet was open. A manual selection needs no room query.
      const automatic = !chosen.codec || chosen.codec === 'auto';
      const tryList = automatic ? (await this.previewShare(channel, chosen)).order : [chosen.codec];
      if (this.active !== active) return;
      if (this.networkOffline) { this.stop(); return; }
      this.checkChannel(channel);
      if (!tryList.length) throw Error('unsupported_codec');
      active.options = { ...chosen };
      let startOpts, preferBaseline;
      const configureCodec = async codec => {
        // A 4K60 result for AV1 says nothing about a fallback encoder.
        active.hw4k60 = await probeHardware4k60(codec);
        if (this.active !== active || this.networkOffline) return;
        // Codec retries reset video limits. Source audio may already have
        // ended while the chooser or capability probe was open.
        active.options = { ...chosen, audioMode: audio && audio.readyState !== 'ended' ? chosen.audioMode : 'off' };
        const { want4k60, appliedOpts } = resolveWeb4k60(active.options, active.hw4k60);
        reset4k60State(active, want4k60);
        active.fpsWarning = webFpsWarning(active.options, chosen.fps, want4k60, codec);
        startOpts = appliedOpts;
        await configurePicture(video, startOpts, () => this.active !== active);
        preferBaseline = codec === 'h264' && this.active === active &&
          await preferMotionBaseline(startOpts, video.getSettings?.());
      };
      if (audio) {
        audio.enabled = true;
        this.observeBrowserAudio(active, audio);
      }
      await configureCodec(tryList[0]);
      if (this.active !== active) return;
      if (this.networkOffline) { this.stop(); return; }
      this.checkChannel(channel);
      active.status = 'Connecting share…';
      this.draw();
      const presence = await this.store.host('presence', { channel });
      if (this.active !== active) return;
      if (this.networkOffline) { this.stop(); return; }
      const [v, a] = allocateTracks(presence.tracks, audio && audio.readyState !== 'ended' ? 2 : 1);
      active.track = v;
      const buildEntries = (codec) => {
        const list = [
          {
            track: video,
            ...senderSettings(startOpts),
            preferBaseline,
            scalabilityMode: 'L1T1',
            map: { kind: 'video', direction: 'publish', track: v, codec },
          },
        ];
        if (audio && audio.readyState !== 'ended')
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
        this.checkChannel(channel);
        const peer = (active.peer = new Peer(this.store, channel, (err) => this.failed(active, err)));
        active.codec = codec;
        try {
          await peer.start(buildEntries(codec), onConnected, () => this.checkChannel(channel));
        } catch (err) {
          // Dispose only this peer: the capture stream stays live for a retry.
          peer.close();
          throw err;
        }
      };
      let lastErr = null;
      for (let i = 0; i < tryList.length; i++) {
        const candidate = tryList[i];
        try {
          if (i > 0) {
            active.status = `Connecting share (${candidate.toUpperCase()})…`;
            this.draw();
            await configureCodec(candidate);
            if (this.active !== active) return;
            if (this.networkOffline) { this.stop(); return; }
          }
          // A generic H.264 hardware estimate may describe High profile.
          // A live quality change keeps this peer's constrained profile.
          const fullProfile4k60 = active.hw4k60;
          if (preferBaseline) active.hw4k60 = false;
          try {
            await connect(candidate);
          } catch (error) {
            if (!preferBaseline || this.active !== active || this.networkOffline ||
                error?.message !== 'unsupported_codec') throw error;
            // Same live capture, one fresh peer with all H.264 profiles.
            preferBaseline = false;
            active.hw4k60 = fullProfile4k60;
            await connect(candidate);
          }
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

  observeBrowserAudio(active, track) {
    const ended = () => {
      if (this.active !== active || !active.stream?.getAudioTracks().includes(track)) return;
      // Only a separate Opus connection can be retired independently.
      // During a switch the same sender may already carry the next tab.
      if (active.audioPeer && active.audioSender?.track === track) {
        const peer = active.audioPeer;
        active.audioPeer = active.audioSender = null;
        peer.close();
      }
      active.options.audioMode = 'off';
      active.mutedAudio = null;
      active.status = 'Sharing picture · Source audio ended';
      this.draw();
    };
    track.addEventListener('ended', ended, {once:true});
    if (track.readyState === 'ended') ended();
  }

  sharingStatus(active) {
    const [audio] = active.stream?.getAudioTracks() || [];
    let text = audio?.readyState === 'live' && audio.enabled ? 'Sharing picture and source audio' : 'Sharing picture only';
    if (active.statsSummary) text += ' · ' + active.statsSummary;
    const why = senderConstraintText(active);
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
    // A cadence-only switch must not undo the H.264 starvation workaround.
    await configurePicture(track, opts, isStale, true);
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
        throw Error(`Sender didn’t apply target frame rate (${observedFps} != ${targetFps}).`);
      }
    } catch (error) {
      if (!isStale()) {
        await configurePicture(track, { ...active.options, fps: previousFps }, isStale, true).catch(() => {});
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
    let motionPressure = 0, motionPressureFps = 0, motionPressureCount = 0;
    let sizeChanges = [], stableMotion = 0, quietSource = 0, hdPayloadMs = 0;
    let motionStepBaseline = null, motionStepCooldownUntil = 0;
    let browserFloorMs = 0, browserStickyMs = 0, browserUnstickAfter = 0;
    let browserTrial = null, lowHeadroom = 0;
    // Keep the last handled geometry independent of the RTP counters. A
    // resize can coincide with a missing source report or an SSRC restart.
    let handledSize;
    let lastGen = active.fps4kGen;
    let sampling = false;
    function resetSamples() {
      previousSource = undefined;
      lastEncodedAt = null;
      limitCandidate = null;
      limitStreak = promotionSamples = 0;
      motionPressure = motionPressureFps = motionPressureCount = 0;
      stableMotion = quietSource = hdPayloadMs = 0;
      browserFloorMs = browserStickyMs = lowHeadroom = 0;
      motionStepBaseline = null;
      // The peer still has the trial's parameters after an SSRC restart.
      // Discard the measurements but remember to undo the unverified lock.
      if (browserTrial) browserTrial.interrupted = true;
      sizeChanges = [];
      active.limit = null;
      active.motionStarved = active.motionHealthy = 0;
    }
    active.qualityTimer = setInterval(async () => {
      const pc = active.peer?.pc;
      if (sampling || this.active !== active || !pc || active.paused) return;
      sampling = true;
      try {
        const generation = active.fps4kGen;
        if (generation !== lastGen) {
          lastGen = generation;
          handledSize = undefined;
          detailPressure = quiet = 0;
          previous = undefined;
          browserTrial = null;
          resetSamples();
          lastGate = null;
          lastUpscale = null;
          restoreAfter = retryDelay = 0;
          motionStepCooldownUntil = 0;
          browserUnstickAfter = 0;
        }
        const report = await pc.getStats();
        if (this.active !== active || pc !== active.peer?.pc || active.fps4kGen !== generation) return;
        const stats = Array.from(report.values());
        const outbound = selectVideoRtp(stats, selection, true);
        if (!outbound || (previous?.id === outbound.id && previous.timestamp >= outbound.timestamp)) return;
        const sources = outbound.mediaSourceId ? [report.get(outbound.mediaSourceId)] :
          stats.filter(s => s.type === 'media-source' && s.kind === 'video');
        const source = sources.length === 1 && !(outbound.timestamp - sources[0]?.timestamp >= 4000)
          ? sources[0] : null;
        const pair = videoCandidatePair(report, outbound);
        const feedback = report.get(outbound.remoteId) ||
          stats.find((s) => s.type === 'remote-inbound-rtp' && s.kind === 'video' && s.localId === outbound.id);
        // A remote-inbound entry is timestamped at the last RTCP report.
        // Do not let a cached loss value block recovery indefinitely.
        const remote = outbound.timestamp - feedback?.timestamp >= 4000 ||
          (feedback?.localId && feedback.localId !== outbound.id) ? null : feedback;
        const sameStream = previous?.id === outbound.id && previous.ssrc === outbound.ssrc &&
          outbound.timestamp - previous.timestamp < 4000 &&
          !(outbound.framesEncoded < previous.framesEncoded || outbound.bytesSent < previous.bytesSent);
        const prev = sameStream ? previous : {};
        const rebased = previous != null && !sameStream;
        if (rebased) resetSamples();
        previous = outbound;
        const dt = outbound.timestamp - prev.timestamp;
        const hasEncoded = Number.isFinite(outbound.framesEncoded);
        const frames = hasEncoded && Number.isFinite(prev.framesEncoded) ? outbound.framesEncoded - prev.framesEncoded : NaN;
        if ((sameStream && frames > 0) || (!sameStream && hasEncoded && outbound.framesEncoded > 0)) {
          lastEncodedAt = outbound.timestamp;
        }
        const prevSourceWidth = previousSource?.width;
        const prevSourceHeight = previousSource?.height;
        const sameSource = previousSource?.id === source?.id;
        const sameSize = sameSource && source?.height === prevSourceHeight && source?.width === prevSourceWidth;
        if (!handledSize && source?.height > 0) handledSize = {height:source.height,width:source.width};
        const sourceResized = source?.height > 0 && (source.height !== handledSize.height ||
          (handledSize.width > 0 && source.width > 0 && source.width !== handledSize.width));
        const sourceDelta = sameSource ? source?.frames - previousSource?.frames : NaN;
        const sourceDt = sameSource && Number.isFinite(source?.timestamp) && Number.isFinite(previousSource?.timestamp)
          ? source.timestamp - previousSource.timestamp : dt;
        previousSource = source;
        const bytes = outbound.bytesSent - prev.bytesSent;
        const delayDelta = outbound.totalPacketSendDelay - prev.totalPacketSendDelay;
        const packetDelta = outbound.packetsSent - prev.packetsSent;
        const packetDelayMs = Number.isFinite(delayDelta) && delayDelta >= 0 &&
          Number.isFinite(packetDelta) && packetDelta > 0
          ? 1000 * delayDelta / packetDelta : null;
        const mbps = dt > 0 && bytes >= 0 ? bytes * 8 / (dt * 1000) : NaN;
        const encMs = frames > 0 ? (outbound.totalEncodeTime - prev.totalEncodeTime) * 1000 / frames : NaN;
        const encodeMs = Number.isFinite(encMs) && encMs >= 0 ? encMs : null;
        const measuredFps = dt >= 500 && frames >= 0 ? frames * 1000 / dt : NaN;
        const stalledZeroFps = hasEncoded && lastEncodedAt != null && outbound.timestamp - lastEncodedAt >= 2000 && frames === 0;
        const fps = rebased ? NaN : stalledZeroFps ? 0
          : Number.isFinite(measuredFps) ? measuredFps
          : Number.isFinite(outbound.framesPerSecond) ? outbound.framesPerSecond
          : (dt > 0 && frames >= 0 ? frames * 1000 / dt : NaN);
        const fmt = (n, digits = 0) => Number.isFinite(n) ? n.toFixed(digits) : '—';
        const impl = outbound.encoderImplementation || '';
        const efficient = outbound.powerEfficientEncoder;
        // A platform encoder can switch to software without changing its
        // implementation name. Prefer the current browser signal when known.
        const tag = typeof efficient === 'boolean' ? (efficient ? ' HW' : ' SW')
          : /nvenc|videotoolbox|accelerator|quick.?sync/i.test(impl) ? ' HW'
          : /libvpx|libaom|openh264|software/i.test(impl) ? ' SW' : '';
        const summary = [
          outbound.frameHeight && `${outbound.frameHeight}p${fmt(fps)}`,
          active.codec && active.codec.toUpperCase() + tag,
          Number.isFinite(mbps) && `${fmt(mbps, 1)} Mbps`,
        ].filter(Boolean).join(' · ');
        const reason = outbound.qualityLimitationReason;
        const metricReason = reason === 'cpu' || reason === 'bandwidth' || reason === 'none' || reason === 'other'
          ? reason : null;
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
        const rttSec = Number.isFinite(pair?.currentRoundTripTime) ? pair.currentRoundTripTime : remote?.roundTripTime;
        const rttMs = Number.isFinite(rttSec) && rttSec >= 0 ? rttSec * 1000 : null;
        const lossFrac = Number.isFinite(remote?.fractionLost) && remote.fractionLost >= 0 ? remote.fractionLost : NaN;
        const lossPct = Number.isFinite(lossFrac) ? lossFrac * 100 : null;
        const lowLoss = !Number.isFinite(lossFrac) || lossFrac < 0.02;
        const trackSettings = sender?.track?.getSettings?.();
        const captureWidth = source?.width > 0 ? source.width : (trackSettings?.width > 0 ? trackSettings.width : null);
        const captureHeight = source?.height > 0 ? source.height : (trackSettings?.height > 0 ? trackSettings.height : null);
        // A short probe spike or a quiet sample right after restoring size
        // does not establish that the encoder can sustain 4K60.
        // A hardware capability report can be optimistic under load.
        // A 21 ms 4K encode at 30 fps turned into a >200 ms queue when
        // doubled. Require headroom for a 60 Hz frame when timing exists.
        active.slow4kEncode = active.want4k60 && !active.promoted4k60 &&
          encodeMs != null && encodeMs * 60 > 1000;
        promotionSamples = active.want4k60 && !active.promoted4k60 && !active.slow4kEncode && tag !== ' SW' && !active.switching &&
          !active.pending4kOp && !active.motionUpdate && validMotionSample && scale === 1 &&
          (!captureHeight || outbound.frameHeight >= captureHeight * 0.95) &&
          !rawLimit && Number.isFinite(bwe) && bwe >= WEB_4K60_PROMOTE_BPS &&
          frames * 1000 >= dt * 24 ? promotionSamples + 1 : 0;
        const nextFps = checkGate && (active.promoted4k60 || promotionSamples >= 3)
          ? step4k60Gate(active, { bwe, rawLimit, motionScaled: scale > 1, now }) : null;
        const captureFps = rebased || sourceDt <= 0 || sourceDt >= 4000 ? null
          : sourceDelta >= 0 && sourceDt >= 500 ? 1000 * sourceDelta / sourceDt : source?.framesPerSecond;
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
          lowHeadroom = 0;
          if (browserTrial) browserTrial.queued = 0;
          active.motionHealthy = active.motionStarved = 0;
          motionPressure = motionPressureFps = motionPressureCount = 0;
          stableMotion = quietSource = hdPayloadMs = 0;
          browserFloorMs = browserStickyMs = 0;
          sizeChanges = [];
        }
        if (nextFps != null) {
          this.apply4k60Transition(active, nextFps, now);
        } else if (validMotionSample && active.options.maintainFps &&
                   !active.pending4kOp && !active.switching && !active.motionUpdate && encoding) {
          let next = scale, nextDegradation = null;
          let releasingLock = false;
          let startTrial = false, latencyStep = false;
          let resetByResize = false, undoingStep = false, startedMotionStep = false, testEncoderStep = false, stepBaselineFps = 0;
          if (sourceResized) {
            handledSize = {height:source.height,width:source.width};
            // A window-to-fullscreen switch or resize must not carry over a
            // stale downscale factor, maintain-resolution lock, or backoff.
            lastUpscale = null;
            restoreAfter = retryDelay = 0;
            motionStepBaseline = null;
            motionStepCooldownUntil = 0;
            browserUnstickAfter = 0;
            browserTrial = null;
            if (scale > 1 || params.degradationPreference === 'maintain-resolution') {
              next = 1;
              nextDegradation = 'maintain-framerate';
              resetByResize = true;
            }
          } else {
            const encodedFps = 1000 * frames / dt;
            const sourceHeight = captureHeight;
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
            const maxBitrate = encoding.maxBitrate || (active.options.bitrate ? active.options.bitrate * 1e6 : 0);
            // WebRTC's estimate can lag either a live downgrade or a
            // smaller host grant. Keep the 720p escape at low rates but
            // require both ceilings to fund higher tiers.
            const grant = active.allocation?.effective_kbps;
            const canFund = (height, measuring = false) => {
              const needed = neededBpsForHeight(height, capFps, maxBitrate);
              // At a grant exactly on a tier boundary, the estimate can
              // settle a few percent below it for several polls. Count
              // healthy motion here but require the full rate to switch.
              const threshold = measuring && grant * 1000 === needed ? 0.95 * needed : needed;
              return (!(maxBitrate > 0) || maxBitrate >= needed) &&
                (height <= 720 || !Number.isFinite(grant) || grant * 1000 >= needed) &&
                (!Number.isFinite(bwe) || bwe >= threshold);
            };
            const cpuHealthy = rawLimit === 'cpu'
              ? (encodeMs != null && encodeMs <= 16)
              : (encodeMs == null || encodeMs <= 22);
            const restoreCandidate = restoreScaleStep(scale, sourceHeight, highRate || !canFund(sourceHeight));
            const restoreTargetHeight = sourceHeight > 0 ? sourceHeight / restoreCandidate : 0;
            const bweClearForRestore = Number.isFinite(bwe) && lowLoss && restoreTargetHeight > 0 &&
              canFund(restoreTargetHeight);
            // A smaller tier can run smoothly at 3 Mbps. Chromium clearing
            // its limitation flag does not mean the path can carry HD again.
            const effectiveLimit = rawLimit === 'bandwidth' && bweClearForRestore ? null : rawLimit;
            const queueClear = packetDelayMs == null || packetDelayMs < 50;
            // A stale RTCP value is not a clean report. Preserve the
            // existing fallback for browsers that never supply feedback.
            const pathClear = lowLoss && queueClear && (!feedback || !!remote || Number.isFinite(bwe));
            const pathReady = pathClear && canFund(restoreTargetHeight);
            // Treat a forced browser size increase as a trial. A fast encode
            // at 540p does not guarantee that 1080p is sustainable. Compare
            // against the available source so a quieter scene isn't a failure.
            // A full-size trial can leave maintain-resolution at 1× even
            // after it succeeds. Release that lock if the path later
            // collapses, before the emergency scaler starts halving size.
            // A hardware encoder may keep sending 60 fps with extreme
            // quantization and a growing packet queue while reporting no
            // limitation. Once even 720p headroom is gone, give the browser
            // its normal adaptation policy back after two measured samples.
            // A previous recovery can pin 1080p on a 5 Mbps cap even while
            // WebRTC reports no limitation. Check the actual locked tier
            // against explicit limits. Ignore small estimate fluctuations.
            const lockedHeight = Math.round(sourceHeight / scale);
            const lockedNeed = neededBpsForHeight(lockedHeight, capFps, maxBitrate);
            const capBelowLock = lockedHeight > 720 &&
              ((maxBitrate > 0 && maxBitrate < lockedNeed) || (grant > 0 && grant * 1000 < lockedNeed));
            const tightLock = params.degradationPreference === 'maintain-resolution' &&
              sourceFps >= 15 && (capBelowLock || (scale === 1 && Number.isFinite(bwe) &&
                bwe < neededBpsForHeight(720, capFps, maxBitrate)));
            lowHeadroom = tightLock ? lowHeadroom + 1 : 0;
            // After a sharp bandwidth cut H.264 can keep draining the old
            // 1440p queue at several times the estimate while encoding just
            // one or two new frames. Waiting another full sample to release
            // the lock and then two more to resize compounds that stall.
            const backedUp = active.codec === 'h264' && sameSize && scale === 1 &&
              sourceHeight >= 1080 && outbound.frameHeight >= sourceHeight * 0.95 &&
              sourceFps >= 30 && starved && packetDelayMs >= 250 &&
              Number.isFinite(bwe) && bwe > 0 && mbps * 1e6 > bwe &&
              bwe < neededBpsForHeight(720, capFps, maxBitrate);
            if (backedUp) {
              next = Math.min(2, sourceHeight / 720);
              browserTrial = null;
              browserUnstickAfter = outbound.timestamp + 30_000;
            } else if (tightLock && (lowHeadroom >= 2 ||
                (rawLimit === 'bandwidth' && encodedFps < sourceFps * 0.65))) {
              // Removing an intermediate scale outright would briefly send
              // the entire capture into a link that cannot carry it.
              if (scale > 1) next = motionStep(sourceHeight, lockedHeight, scale);
              else nextDegradation = 'maintain-framerate';
              browserUnstickAfter = outbound.timestamp + (capBelowLock ? 0 : 30_000);
              browserTrial = null;
              releasingLock = true;
            } else if (browserTrial) {
              const trial = browserTrial;
              if (!sameSize || !Number.isFinite(sourceFps) || sourceFps < 15) {
                // A quiet menu does not prove that the larger picture works.
                // Resume validation when the input starts moving again.
                trial.queued = 0;
              } else {
                trial.elapsed += dt;
                trial.queued = packetDelayMs >= 75 ? trial.queued + 1 : 0;
                trial.deficit += (Math.min(trial.fps, sourceFps) - encodedFps) * dt;
                const failed = trial.interrupted || active.motionStarved >= 2 || trial.queued >= 2;
                if (failed || trial.elapsed >= 6_000) {
                  if (failed || trial.deficit > 4 * trial.elapsed ||
                      outbound.frameHeight <= trial.height) {
                    next = scale > 1 && trial.height >= 680
                      ? Math.max(scale, sourceHeight / Math.max(720, trial.height)) : 1;
                    nextDegradation = next > 1 ? 'maintain-resolution' : 'maintain-framerate';
                    browserUnstickAfter = outbound.timestamp + 30_000;
                    restoreAfter = Math.max(restoreAfter, browserUnstickAfter);
                    releasingLock = true;
                  }
                  browserTrial = null;
                }
              }
            }
            // Verify that a motion-pressure downscale actually improved FPS
            // before allowing further reduction; if it produced no gain on a
            // ~24-32 fps source, restore the higher size and cool down.
            if (motionStepBaseline && Math.abs(scale - motionStepBaseline.toScale) > 0.01) {
              motionStepBaseline = null;
            }
            if (motionStepBaseline) {
              if ((healthy && !motionStepBaseline.testEncoderStep) || starved || encodedFps >= motionStepBaseline.fps + 5) {
                motionStepBaseline = null;
              } else if (moving || (motionStepBaseline.testEncoderStep && sourceFps >= 34)) {
                motionStepBaseline.evalMs += dt;
                motionStepBaseline.sumFps += encodedFps;
                motionStepBaseline.samples++;
                motionStepBaseline.maxFps = Math.max(motionStepBaseline.maxFps, encodedFps);
                if (motionStepBaseline.evalMs >= 6_000) {
                  const avgFps = motionStepBaseline.sumFps / motionStepBaseline.samples;
                  const fromHeight = sourceHeight > 0 ? sourceHeight / motionStepBaseline.fromScale : 0;
                  const bweClearForUndo = lowLoss && (Number.isFinite(bwe)
                    ? fromHeight > 0 && canFund(fromHeight)
                    : rawLimit !== 'bandwidth');
                  const noGain = avgFps >= 22 && avgFps >= motionStepBaseline.fps - 4 &&
                    avgFps < motionStepBaseline.fps + 4 && motionStepBaseline.maxFps < motionStepBaseline.fps + 5;
                  if (noGain && cpuHealthy && bweClearForUndo) {
                    next = motionStepBaseline.fromScale;
                    undoingStep = true;
                  }
                  motionStepBaseline = null;
                }
              }
            }
            const canMotionStep = outbound.timestamp >= motionStepCooldownUntil && !motionStepBaseline && !browserTrial;
            // A busy software encoder can also throttle media-source frames.
            // Test one smaller tier only if the encoder itself consumes most
            // of a frame, and the source is faster than 24/30 fps content.
            // Around 50–53 fps the 85% threshold alone can repeatedly
            // reset the trial. Only extend it if encoding exceeds the
            // frame budget and capture is already at least 5 fps faster.
            const missingBudget = encodeMs != null && encodeMs * capFps >= 1000 &&
              sourceFps >= capFps * 0.9 && sourceFps >= encodedFps + 5;
            const encodePressure = highRate && sameSize && scale === 1 && sourceHeight >= 1440 &&
              outbound.frameHeight >= sourceHeight * 0.95 && sourceFps >= 34 &&
              encodedFps >= 30 && encodedFps < capFps * (missingBudget ? 0.9 : 0.85) && tag === ' SW' &&
              encodeMs != null && encodeMs * capFps >= 850 && lowLoss && rawLimit !== 'bandwidth';
            // Pipelined hardware can produce almost 60 frames each second
            // while every frame spends hundreds of ms in the encoder.
            // Require sustained delay at full size on fast moving input.
            // H.264 can keep reporting "bandwidth" even at the full
            // requested rate. In that case require measured headroom.
            const queuedHardware = tag === ' HW' && moving && scale === 1 &&
              sourceHeight >= 1440 && outbound.frameHeight >= sourceHeight * 0.95 &&
              encodeMs >= 100 && lowLoss && effectiveLimit !== 'bandwidth';
            if (canMotionStep && (encodePressure || queuedHardware || (moving && encodedFps < sourceFps * 0.65))) {
              motionPressure += dt;
              motionPressureFps += encodedFps;
              motionPressureCount++;
            } else {
              motionPressure = motionPressureFps = motionPressureCount = 0;
            }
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
            // Even linear growth in encode time with frame height should
            // fit the frame budget before trying a larger HD tier again.
            // Hardware can complete a frame per tick while the queue grows.
            // Before leaving HD on a fast source, allow up to one frame
            // period including the estimated cost of the next larger tier.
            const checkHardware = tag === ' HW' && sourceHeight / scale >= 1080;
            const encoderRoom = (!checkHardware && tag !== ' SW') || !highRate || encodeMs == null ||
              scale <= 1 || encodeMs * capFps * scale / restoreCandidate < (checkHardware ? 1000 : 900);
            stableMotion = pathClear && canFund(restoreTargetHeight, true) && encoderRoom && healthy &&
              (sourceFps >= 40 || encodedFps >= 0.85 * capFps) && !effectiveLimit
              ? stableMotion + dt : 0;
            const quietPath = pathReady && sourceFps < 40 && !effectiveLimit;
            quietSource = quietPath && healthy ? quietSource + dt :
              quietPath && sourceFps >= 20 && encodedFps >= sourceFps * 0.75 ? Math.max(0, quietSource - dt / 2) : 0;
            // A recovered path can deliver 14 Mbps while still at 360p.
            // Only accelerate the first step back to HD, and require real
            // payload as well as an estimate and sustained healthy cadence.
            hdPayloadMs = highRate && scale > 1 && sourceHeight / scale < 680 &&
              sourceHeight >= 720 && sourceFps >= 20 && healthy && encoderRoom && !effectiveLimit &&
              bweClearForRestore && mbps * 1e6 >= neededBpsForHeight(720, capFps, 0)
              ? hdPayloadMs + dt : 0;
            const canRestore = pathReady && !browserTrial && outbound.timestamp >= restoreAfter && (highRate
              ? stableMotion >= 10_000 || quietSource >= 30_000 || hdPayloadMs >= 3_000
              : !effectiveLimit);
            // Detect Chromium's own maintain-framerate adapter collapsing
            // below 720p (e.g. 540p) or staying stuck downscaled despite
            // proven bandwidth and encoder headroom.
            const bweSupports720 = lowLoss && (Number.isFinite(bwe)
              ? bwe >= neededBpsForHeight(720, capFps, maxBitrate)
              : rawLimit !== 'bandwidth');
            // Estimate work at the new pixel count, preserving at least the
            // current cadence. CPU-limited encoders need room for the cap.
            const fitsEncoder = height => encodeMs == null || encodeMs *
              (height / outbound.frameHeight) ** 2 * (rawLimit === 'cpu' ? capFps : Math.max(30, encodedFps)) < 900;
            const canProbeSize = pathClear && scale === 1 && capFps >= 24 && sameSize && sourceHeight > 720 &&
              !browserTrial && params.degradationPreference !== 'maintain-resolution' &&
              outbound.timestamp >= browserUnstickAfter;
            const browserUnderFloor = canProbeSize &&
              outbound.frameHeight > 0 && outbound.frameHeight < 680 &&
              !starved && encodedFps >= 15 && cpuHealthy && bweSupports720 && fitsEncoder(720);
            browserFloorMs = browserUnderFloor ? browserFloorMs + dt : 0;
            // Budget the next actual tier. A 4K capture stuck at 1080p
            // can test 1440p before there is headroom for a 4K encode.
            const probeHeight = [1080,1440].find(h => h < sourceHeight * 0.95 &&
              outbound.frameHeight < h * 0.95) ?? sourceHeight;
            const browserSticky = canProbeSize &&
              outbound.frameHeight >= 680 && outbound.frameHeight < sourceHeight * 0.85 &&
              healthy && (sourceFps >= 20 || encodedFps >= 0.85 * capFps) &&
              rawLimit !== 'cpu' && (encodeMs == null || encodeMs <= 14) &&
              Number.isFinite(bwe) && lowLoss && canFund(probeHeight) &&
              fitsEncoder(probeHeight);
            browserStickyMs = browserSticky ? browserStickyMs + dt : 0;
            // A bandwidth-limited browser may already be switching from
            // 1080p to 540p when the second slow sample arrives. A 2× lock
            // on a 1440p source would then force 720p on the same bad link.
            // Give the browser time to finish and never upscale a starved
            // sub-HD stream. Still intervene if HD stays starved.
            const adapting = scale === 1 && params.degradationPreference === 'maintain-framerate' &&
              rawLimit === 'bandwidth' && !bweSupports720 && outbound.frameHeight > 0 &&
              outbound.frameHeight < sourceHeight * 0.95;
            const emergency = starved && (!adapting || (active.motionStarved >= 4 && outbound.frameHeight > 720));
            if (!releasingLock && !undoingStep && next === scale && (emergency || (healthy && canRestore))) {
              const rawNext = motionScale(motionInput, scale, active.motionHealthy, active.motionStarved);
              if (rawNext > scale && sourceHeight > 720 && sourceHeight / scale > 720 * 1.05) {
                next = Math.min(rawNext, sourceHeight / 720);
              } else if (rawNext < scale) {
                next = restoreCandidate;
              } else {
                next = rawNext;
              }
            }
            if (releasingLock) {
              // No concurrent size change and no cooldown on downscaling.
              lastUpscale = null;
            } else if (next === scale && sizeChanges.length >= 3 && !undoingStep && !browserTrial) {
              const observed = Math.min(...sizeChanges.map(c => c.height));
              // Holding 720p is an upscale when the browser needed a lower
              // tier. Give it control until the path and encoder recover.
              const floor = Math.max(720, observed);
              if (floor < sourceHeight * 0.95 &&
                  (observed >= 720 || (canProbeSize && cpuHealthy && bweSupports720 && !starved && fitsEncoder(floor)))) {
                next = Math.max(1, sourceHeight / floor);
                startTrial = floor > outbound.frameHeight;
              }
            } else if (next === scale && browserFloorMs >= 4_000) {
              const canUse1080 = sourceHeight >= 1440 && Number.isFinite(bwe) && lowLoss &&
                canFund(1080) && encodedFps >= 22 && rawLimit !== 'cpu' && fitsEncoder(1080);
              next = Math.max(1, sourceHeight / (canUse1080 ? 1080 : 720));
              startTrial = true;
              browserUnstickAfter = outbound.timestamp + 15_000;
            } else if (next === scale && browserStickyMs >= 10_000) {
              startTrial = true;
              if (probeHeight < sourceHeight) {
                next = sourceHeight / probeHeight;
              } else {
                nextDegradation = 'maintain-resolution';
              }
              browserUnstickAfter = outbound.timestamp + 30_000;
            } else if (next === scale && !adapting && motionPressure >= 4_000) {
              const stepped = motionStep(sourceHeight, outbound.frameHeight, scale);
              if (stepped !== scale) {
                next = stepped;
                latencyStep = queuedHardware;
                startedMotionStep = !latencyStep;
                testEncoderStep = encodePressure;
                stepBaselineFps = motionPressureCount > 0 ? motionPressureFps / motionPressureCount : encodedFps;
              }
            }
          }
          if (next !== scale || (nextDegradation != null && nextDegradation !== params.degradationPreference)) {
            const targetDegradation = nextDegradation ?? (next > 1 ? 'maintain-resolution' : 'maintain-framerate');
            active.motionHealthy = active.motionStarved = 0;
            motionPressure = motionPressureFps = motionPressureCount = 0;
            stableMotion = quietSource = hdPayloadMs = 0;
            browserFloorMs = browserStickyMs = 0;
            sizeChanges = [];
            // Avoid stacking the browser's own scale with our temporary
            // one. Return control once the unscaled stream can run again.
            encoding.scaleResolutionDownBy = next;
            params.degradationPreference = targetDegradation;
            active.motionUpdate = sender.setParameters(params);
            try {
              await active.motionUpdate;
              browserTrial = startTrial ? {fps: frames * 1000 / dt, height: outbound.frameHeight,
                elapsed: 0, deficit: 0, queued: 0} : null;
              if (startedMotionStep) {
                motionStepBaseline = { testEncoderStep, fps: stepBaselineFps, fromScale: scale, toScale: next, evalMs: 0, sumFps: 0, samples: 0, maxFps: 0 };
              } else {
                motionStepBaseline = null;
              }
              if (latencyStep) {
                // A fast smaller encode doesn't prove the original size
                // can run without queuing. Back off after repeated stalls.
                retryDelay = Math.min(120_000, Math.max(30_000, retryDelay * 2));
                restoreAfter = outbound.timestamp + retryDelay;
                lastUpscale = null;
              } else if (undoingStep) {
                motionStepCooldownUntil = outbound.timestamp + 30_000;
                lastUpscale = null;
              } else if (resetByResize) {
                lastUpscale = null;
              } else if (next < scale) {
                lastUpscale = outbound.timestamp;
              } else if (next > scale && lastUpscale != null) {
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
        active.metrics = {
          intervalMs: sameStream ? dt : 0,
          codec: active.codec,
          width: outbound.frameWidth,
          height: outbound.frameHeight,
          fps: Number.isFinite(fps) ? Math.round(fps) : null,
          mbps,
          hw: tag ? tag === ' HW' : null,
          captureFps: Number.isFinite(captureFps) && captureFps >= 0 ? captureFps : null,
          captureWidth,
          captureHeight,
          targetKbps: Number.isFinite(outbound.targetBitrate) && outbound.targetBitrate >= 0 ? outbound.targetBitrate / 1000 : null,
          availableKbps: Number.isFinite(bwe) && bwe >= 0 ? bwe / 1000 : null,
          encodeMs,
          reason: metricReason,
          keyFrames: outbound.keyFramesEncoded,
          plis: outbound.pliCount,
          nacks: outbound.nackCount,
          rtxPackets: outbound.retransmittedPacketsSent,
          packetDelayMs,
          qp: active.codec === 'h264' && frames > 0 && outbound.qpSum >= prev.qpSum
            ? (outbound.qpSum - prev.qpSum) / frames : null,
          // These counters precede any setParameters decision on this tick.
          scale: Number.isFinite(scale) && scale > 0 ? scale : 1,
          rttMs,
          lossPct,
        };
        active.statsSummary = summary;
        active.diagnostics = [
          `Browser capture ${fmt(captureFps)} fps · Encoded ${fmt(fps)} fps · ${fmt(outbound.frameWidth)}×${fmt(outbound.frameHeight)}`,
          `Requested ${active.options.resolution || '—'}p${active.options.fps} · Cap ${fmt(encoding?.maxFramerate)} fps · Scale ${fmt(scale, 2)}×`,
          `Encoder ${impl || '—'}${tag} · ${fmt(encMs, 2)} ms/frame · Limitation ${reason || '—'}`,
          `Payload ${fmt(mbps, 1)} Mbps · Target ${fmt(outbound.targetBitrate / 1e6, 1)} Mbps`,
          `BWE ${fmt(pair?.availableOutgoingBitrate / 1e6, 1)} Mbps · RTT ${fmt(rttMs)} ms`,
          `Keyframes ${fmt(outbound.keyFramesEncoded)} · PLIs ${fmt(outbound.pliCount)} · NACKs ${fmt(outbound.nackCount)} · RTX ${fmt(outbound.retransmittedPacketsSent)}`,
          `Remote loss ${fmt(lossPct, 2)}% · ${fmt(remote?.packetsLost)} packets lost`,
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
    if (track && active.generation != null && track.generation != null && track.generation !== active.generation) return;
    active.viewers = track?.viewers;
    const allocation = track?.allocation;
    // An older presence poll can finish after set_publication. Only a
    // pending change can legitimately announce the next requested rate.
    if (allocation && active.committedKbps != null && !active.switching &&
        allocation.requested_kbps !== active.committedKbps) return;
    this.setAllocation(active, allocation);
  }

  setAllocation(active, allocation) {
    const {channel} = active;
    active.allocation = allocation;
    const health = this.menu?.querySelector('.sender-health');
    if (health) health.textContent = senderHealth(active).details;
    const limited = allocation?.limiting_reason === 'server_upload' &&
      Number.isInteger(allocation.effective_kbps) && allocation.effective_kbps < allocation.requested_kbps;
    const title = limited && 'Server cap ' + allocation.effective_kbps / 1000 + ' Mbps';
    if (limited && !active.limited) {
      this.announce?.(title);
      this.limitToast = toast('grant',title,'The server’s video budget is full · Details opens Sharing','Details',() => {
        this.openRoom?.(channel);
        const from = [...document.querySelectorAll('[data-action=share-voice-screen]')].find(e=>e.checkVisibility()) || this.rooms.get(channel)?.control || this.bannerParent();
        if (from && this.active === active) sharingMenu(this,from,true);
      });
    }
    if (!limited) this.limitToast?.remove();
    else if (active.limited && this.limitToast?.isConnected) {
      const current = this.limitToast.querySelector('b');
      if (current && current.textContent !== title) current.textContent = title;
    }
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
    if (this.active !== active) return;
    active.committedKbps = opts.bitrate * 1000;
    if (active.allocation && active.allocation.requested_kbps !== active.committedKbps)
      this.setAllocation(active, undefined);
  }

  async changeBrowser(active, opts, mode, op, action) {
    if (mode === 'audio') {
      // The host publication contains only video metadata. A rejected
      // title/rate update must never turn a locally muted source back on.
      if (this.active !== active || op.cancel) return;
      const tracks = active.stream?.getAudioTracks() || [];
      const sound = tracks.find(t => t.readyState === 'live');
      if (!sound) opts.audioMode = 'off';
      for (const track of tracks) track.enabled = track === sound && opts.audioMode === 'source';
      return;
    }
    if (active.motionUpdate) await active.motionUpdate.catch(() => {});
    if (this.active !== active || op.cancel) return;
    if (this.networkOffline) throw Error('Reconnect before changing your stream.');
    const senders = active.peer?.pc?.getSenders() || [];
    const video = senders.find(s=>s.track?.kind==='video');
    if (!video?.track) throw Error('Share connection ended.');
    const audio = active.audioSender ||= senders.find(s=>s.track?.kind==='audio');
    const previousAudioPeer = active.audioPeer;
    const previous = video.track, previousAudio = audio?.track;
    const retiredAudio = peer => peer && (active.audioPeer !== peer || peer.life?.signal.aborted);
    const replaceAudio = async track => {
      if (retiredAudio(previousAudioPeer)) return;
      try { await audio.replaceTrack(track); }
      catch (error) {
        // A separate game peer can close during replaceTrack itself.
        // Keep real sender errors on the rollback path.
        if (!retiredAudio(previousAudioPeer)) throw error;
      }
    };
    const requestedFps = opts.fps;
    const { want4k60, appliedOpts: resolvedOpts } = resolveWeb4k60(opts, active.hw4k60);
    // Keep a proven 4K60 capture through compatible same-track edits.
    // A replacement must establish its own capacity.
    const keepPromotion = mode !== 'source' && active.want4k60 && active.promoted4k60 &&
      want4k60 && !below4k60Rate(opts);
    const appliedOpts = keepPromotion ? opts : resolvedOpts;
    // Applying capture constraints again can restart a working source. A
    // rate-only edit normally keeps the current scale and recovery cooldown.
    // Leave 4K transitions on their own path, including any pending demotion.
    const rateOnly = mode === 'quality' && !active.want4k60 && !want4k60 &&
      !active.pending4kOp && active.options &&
      ['resolution','fps','maintainFps','cursor'].every(key => opts[key] === active.options[key]);
    const stream = mode === 'source' ? await navigator.mediaDevices.getDisplayMedia({
      video:captureConstraints(appliedOpts), audio:displayAudioConstraints(opts.audioMode!=='off'),
      selfBrowserSurface:'exclude', systemAudio:'exclude', windowAudio:'window',
    }) : null;
    const next = stream?.getVideoTracks()[0] || previous;
    if (stream && opts.audioMode==='off') for (const t of stream.getAudioTracks()) { t.stop(); stream.removeTrack(t); }
    let sound = stream?.getAudioTracks()[0] || null;
    // Both an existing sender and a newly negotiated one must stay silent
    // until the host accepts the replacement. A refused switch rolls back.
    if (sound) sound.enabled = false;
    let newAudioPeer, oldParams, wroteSource = false, replacedPicture = false, rateRescaled = false;
    try {
      if (op.cancel || this.active !== active) return;
      if (this.networkOffline) throw Error('Reconnect before changing your stream.');
      oldParams = video.getParameters();
      if ((stream && !stream.getVideoTracks().length) || !next || next.readyState !== 'live') throw Error('The selected source has no picture.');
      // W239: ask first only when the new browser source carries wider sound.
      if (stream && browserWiderSound(next, sound)) {
        const chosen = await this.configure(active.channel, active.from, 'source', { pendingStream: stream });
        if (op.cancel || this.active !== active) return;
        if (!chosen) {
          op.cancel = true;
          this.banner?.remove();
          this.announce?.('Source selection cancelled or denied. Sharing is unchanged.');
          return;
        }
        if (this.networkOffline) throw Error('Reconnect before changing your stream.');
        opts.audioMode = chosen.audioMode;
        if (opts.audioMode === 'off') {
          op.soundOff = true;
          for (const t of stream.getAudioTracks()) { t.stop(); stream.removeTrack(t); }
          sound = null;
        }
      }
      op.committing = true; action.disabled = true;
      if (!rateOnly) {
        // A dismissed source chooser leaves the existing transition and
        // motion controller untouched. Only take ownership on commit.
        active.fps4kGen = (active.fps4kGen || 0) + 1;
        active.pending4kOp = null;
        await configurePicture(next, appliedOpts, () => this.active !== active);
      }
      if (this.active !== active) return;
      // Only a rate derived from the first source can follow a replacement.
      // Keep explicit limits and legacy hosts' start-only request unchanged.
      if (stream && opts.sourceRate && this.room(active.channel)?.streaming) {
        const height = next.getSettings?.().height;
        if (height > 0) opts.bitrate = appliedOpts.bitrate = sourceRateMbps(height, opts.resolution, opts.fps);
      }
      if (stream && sound && !audio) {
        // A video-only offer has no audio sender. Negotiate the new source's
        // Opus track separately, bound to the existing video publication.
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
            active.mutedAudio = null;
            active.status = 'Sharing picture · Source audio disconnected';
            this.draw();
          }
        });
        active.audioPeer = newAudioPeer;
        newAudioPeer.life.signal.addEventListener('abort', () => ready.done(false), {once:true});
        await newAudioPeer.start([{track:sound, sendEncodings:[{maxBitrate:160_000, priority:'high', networkPriority:'high'}], map:{kind:'audio', direction:'publish', track, codec:'opus', audio_source:{kind:'game', video_track:active.track}}}], () => ready.done(true));
        if (!await ready.promise) throw Error('Couldn’t connect the new source audio.');
        if (this.active !== active) return;
      }
      // Silence the previous binding before swapping its picture. Both new tracks
      // come from the same chooser result, even if it supplies video alone.
      if (stream && audio) { await replaceAudio(null); if (this.active !== active) return; }
      const title = stream ? streamTitle(next.label, this.ownerName?.(), next.getSettings?.().displaySurface) : active.title;
      if (stream) {
        // replaceTrack can emit immediately. Keep the existing picture
        // running while the host accepts the new title and rate.
        if (this.room(active.channel)?.streaming) {
          await this.writeBrowserSettings(active,opts,title);
          if (this.active !== active) return;
          wroteSource = true;
        }
        if (next.readyState !== 'live') throw Error('The selected source ended.');
        await video.replaceTrack(next);
        replacedPicture = true;
        if (this.active !== active) return;
      }
      const params = video.getParameters(), settings = senderSettings(appliedOpts);
      if (!params?.encodings?.[0]) throw Error('Video sender encoding disappeared before update.');
      if (rateOnly) {
        const encoding = params.encodings[0];
        encoding.maxBitrate = settings.sendEncodings[0].maxBitrate;
        // A hardware H.264 encoder can take several seconds to react to
        // a large user cut, queuing 300 KB frames at 5 Mbps. Apply the
        // smaller picture in the same transaction. Do not disturb a
        // browser already below 1080p or a fixed-resolution share.
        const m = active.metrics;
        if (opts.maintainFps && active.codec === 'h264' && m?.hw === true &&
            opts.fps >= 50 && opts.bitrate < active.options.bitrate &&
            encoding.maxBitrate <= neededBpsForHeight(720, opts.fps, 0) &&
            m.height >= 1080 && m.captureHeight / (encoding.scaleResolutionDownBy || 1) >= 1080) {
          encoding.scaleResolutionDownBy = m.captureHeight / 720;
          params.degradationPreference = 'maintain-resolution';
          rateRescaled = true;
        }
      } else {
        Object.assign(params.encodings[0],settings.sendEncodings[0]);
        params.degradationPreference = settings.degradationPreference;
      }
      if (stream && opts.maintainFps) {
        // A much larger replacement can send two oversized keyframes
        // into the old source's path. Start close to the previous height
        // and let the existing motion controller restore on healthy stats.
        const before = previous.getSettings?.().height;
        const height = next.getSettings?.().height;
        const heldScale = oldParams.encodings[0].scaleResolutionDownBy || 1;
        const initial = heldScale > 1 ? Math.max(720, before / heldScale) : Math.max(1080, before);
        if (before > 0 && height >= 1080 && height > initial * 1.1) {
          params.encodings[0].scaleResolutionDownBy = height / initial;
          params.degradationPreference = 'maintain-resolution';
        }
      }
      await video.setParameters(params);
      if (this.active !== active) return;
      if (stream && audio && sound) { await replaceAudio(sound); if (this.active !== active) return; }
      if (!stream && this.room(active.channel)?.streaming) await this.writeBrowserSettings(active,opts,title);
      if (this.active !== active) return;
      if (stream && next.readyState !== 'live') throw Error('The selected source ended.');
      const capKbps = active.peer?.negotiatedVideoMaxKbps;
      if (Number.isFinite(capKbps) && opts.bitrate * 1000 > capKbps) {
        active.negotiatedCapWarning = 'Negotiated session cap (' + (capKbps / 1000).toFixed(1) + ' Mbps) limits this upgrade';
      } else {
        active.negotiatedCapWarning = null;
      }
      if (!keepPromotion && !rateOnly) reset4k60State(active, want4k60);
      // Only a committed change of scale invalidates the previous trial.
      // Its rollback could otherwise undo the newly selected 720p picture.
      if (rateRescaled) active.fps4kGen = (active.fps4kGen || 0) + 1;
      active.fpsWarning = webFpsWarning(opts, requestedFps, want4k60, active.codec);
      if (stream) {
        if (!sound && active.audioPeer) {
          // A separately negotiated game-audio publication is no longer
          // needed. Retire only after the video and host update succeeded.
          const retired = active.audioPeer;
          active.audioPeer = active.audioSender = null;
          retired.close();
        }
        const peer = newAudioPeer || previousAudioPeer;
        if (sound && (sound.readyState === 'ended' || retiredAudio(peer))) {
          // A separate audio connection can fail even while reusing its
          // sender. Do not report sound on a picture-only publication.
          if (peer && active.audioPeer === peer) {
            active.audioPeer = active.audioSender = null;
            peer.close();
          }
          sound.stop();
          stream.removeTrack(sound);
          op.audioLost = true;
        } else if (sound) {
          if (newAudioPeer) active.audioSender = newAudioPeer.audioSender();
          sound.enabled = true;
        }
        for (const track of active.stream.getTracks()) { track.onended = null; track.stop(); }
        active.stream = stream; active.title = title; next.onended = () => { if (this.active === active) this.stop(); };
        this.reportBrowserShare(active);
        opts.audioMode = sound && sound.readyState !== 'ended' && stream.getAudioTracks().includes(sound) ? 'source' : 'off';
        if (opts.audioMode === 'source') this.observeBrowserAudio(active, sound);
      } else {
        // A quality edit may outlive the source's audio track.
        opts.audioMode = active.options.audioMode;
      }
    } catch (e) {
      if (this.active === active && op.committing) {
        if (stream) {
          if (audio && replacedPicture) await audio.replaceTrack(null).catch(() => {});
          if (this.active === active && replacedPicture) await video.replaceTrack(previous).catch(() => {});
          if (this.active === active && audio && !retiredAudio(previousAudioPeer)) {
            if (previousAudio?.readyState !== 'ended') await replaceAudio(previousAudio).catch(() => {});
            // An ended event while detached cannot retire the sender then.
            // A successful switch would reuse it, but a rollback no longer can.
            if (this.active === active && previousAudioPeer && active.audioPeer === previousAudioPeer &&
                previousAudio?.readyState === 'ended') {
              active.audioPeer = active.audioSender = null;
              previousAudioPeer.close();
              active.options.audioMode = 'off';
              active.mutedAudio = null;
            }
          }
        } else if (!rateOnly) {
          const restoreOpts = active.want4k60 && !active.promoted4k60
            ? { ...active.options, fps: 30 }
            : active.options;
          await configurePicture(previous, restoreOpts, () => this.active !== active).catch(() => {});
        }
        if (this.active === active && (!stream || replacedPicture)) {
          const restore = video.getParameters();
          if (restore?.encodings?.[0] && oldParams?.encodings?.[0]) {
            Object.assign(restore.encodings[0],oldParams.encodings[0]);
            restore.degradationPreference = oldParams.degradationPreference;
            await video.setParameters(restore).catch(() => {});
          }
        }
        if (wroteSource && this.active === active) {
          // Revalidate this same publication generation before compensating.
          try { await this.writeBrowserSettings(active,active.options,active.title); }
          catch { throw Error('The server couldn’t restore the previous stream title and rate.'); }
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

  async change(active, opts, mode, muteScope = null) {
    if (!active || active !== this.active || active.switching) return;
    const revision = active.sourceRevision;
    const requestedMode = opts.audioMode;
    const askedForSound = mode === 'source' && !active.nativePending && opts.audioMode === 'source' &&
      (active.options?.audioMode === 'source' || !!this.audioToast?.isConnected);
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
        if (this.networkOffline && mode !== 'audio') throw Error('Reconnect before changing your stream.');
        // The chosen app's handle goes with this audio change only; no handle
        // returns the sound to the shared window. Older apps never see it.
        const audioSource = mode === 'audio' && this.caps?.audioSourceSwitch === true
          ? {audioSourceHandle: typeof opts.audioSourceHandle === 'string' ? opts.audioSourceHandle : null} : {};
        if (mode === 'audio' && revision != null) audioSource.sourceRevision = revision;
        const result = await bridge.updateNativeShare({shareId:active.nativeId,requestId:id,change:mode,
          ...this.nativeOptions(opts),...audioSource,fps:opts.fps,kbps:opts.bitrate*1000,color:opts.hdr?'hdr':'sdr',mode:nativeRateMode(opts)});
        if (this.active !== active || active.switching !== op) return;
        if (result.state === 'cancelled') { banner.remove(); this.announce?.('Stream update cancelled'); return; }
        if (result.state !== 'ready') throw Error('Capture update failed');
        if (result.sourceRevision < active.sourceRevision) {
          // Game follow can commit before the mute acknowledgement arrives.
          // Retain the mute intent only. Never copy the old source or scope
          // into the new picture or turn sound back on from a stale reply.
          banner.remove();
          if (mode === 'audio' && muteScope && requestedMode === 'off' && result.audioMode === 'off' &&
              active.options.audioMode === 'off' && !active.appAudioPaused) {
            active.mutedAudio = muteScope;
            if (muteScope === 'app' && active.gameAudioAvailable) this.offerGameAudio(active);
            this.draw();
          }
          return;
        }
        if (result.sourceRevision != null || mode === 'source') this.noteAudioTarget(active, result);
        if (result.audioMode) opts.audioMode = result.audioMode;
        active.audioNotice = result.audioNotice;
        if (result.audioMode) active.appAudioPaused = result.audioMode === 'off' && result.appAudioPaused === true;
        if (result.audioMode) this.noteAudioSource(active, result);
        if (mode === 'source') {
          active.source = opts.source;
          active.appAudioAvailable = false;
        }
        active.title = result.title || name;
        active.fps = opts.fps;
        active.kbps = opts.bitrate * 1000;
        active.status = this.nativeStatusText(active);
        if (mode !== 'audio') active.metrics = null;
      } else {
        await this.changeBrowser(active,opts,mode,op,action);
        if (op.cancel) return;
      }
      if (this.active !== active || active.switching !== op) return;
      // A picker handle is good for one change: never kept for the next.
      delete opts.audioSourceHandle;
      delete opts.audioSource;
      active.options = opts;
      if (mode === 'audio' || mode === 'source') {
        this.audioToast?.remove();
        // Sound turned off by hand stays off through a source change.
        if (mode === 'audio') active.soundOff = requestedMode === 'off';
        else if (opts.audioMode !== 'off') active.soundOff = false;
        else if (op.soundOff) active.soundOff = true;
        active.mutedAudio = opts.audioMode === 'off' && requestedMode === 'off' ? muteScope : null;
      }
      if (!active.nativePending) active.status = this.sharingStatus(active);
      banner.remove();
      if (mode === 'source') {
        const missing = !op.soundOff && (askedForSound || op.audioLost) && opts.audioMode === 'off';
        const reason = op.audioLost ? 'Source audio disconnected.' : 'The browser didn’t include audio.';
        if (missing) {
          const stream = active.stream;
          this.audioToast = toast('source-audio','Sharing video only',reason,'Change source',button => {
            if (this.active === active && active.stream === stream && !active.switching && !this.networkOffline)
              this.changeSource(active, button);
          }, {persistent:true, dismissible:true});
        }
        this.announce?.('Now sharing ' + active.title + (missing ? ' without audio. ' + reason : ''));
        if (active.live && !active.paused) this.liveToast = liveSummary(this, active);
      } else if (mode === 'audio') {
        this.announce?.(active.mutedAudio ? 'Stream audio muted' : active.audioNotice || 'Stream audio updated');
      } else this.announce?.('Stream settings updated');
      this.draw();
    } catch (e) {
      if (this.active !== active || active.switching !== op) return;
      if (!active.nativePending && mode === 'source' && !op.committing &&
          ['NotAllowedError','AbortError'].includes(e.name)) {
        banner.remove();
        this.announce?.('Source selection cancelled or denied. Sharing is unchanged.');
        return;
      }
      const title = mode === 'source' ? 'Couldn’t switch to ' + name : 'Couldn’t update stream';
      const copy = document.createElement('div'), head = document.createElement('b'); head.textContent = title;
      copy.append(head,'Viewers still see ' + active.title + '. ' + (active.nativePending ? '' : e.message));
      banner.replaceChildren(icon('x',16),copy,action);
      action.disabled = false; action.textContent = 'Try again'; action.onclick = async () => {
        if (this.active !== active || !action.isConnected || active.switching) return;
        if (mode === 'audio' && revision !== active.sourceRevision) {
          banner.remove();
          this.announce?.('The shared source changed. Choose Audio again.');
          return;
        }
        if (active.nativePending && mode==='source' && this.caps?.pickerFrame) { this.configure(active.channel,action,mode); return; }
        // Another app's handle was spent: choose the app again.
        if (active.nativePending && mode==='audio' && typeof opts.audioSourceHandle === 'string') { this.configure(active.channel,action,mode); return; }
        if (active.nativePending && mode==='source' && opts.source) {
          let session;
          try {
            session = await bridge.openSharePicker();
            opts.sourceHandle = await bridge.selectShareSource(session, opts.source.id);
          } catch { if (this.active === active) this.configure(active.channel, action, mode); return; }
          finally { if (session != null) Promise.resolve(bridge.closeSharePicker(session)).catch(() => {}); }
        }
        if (this.active===active) this.change(active,opts,mode,muteScope);
      };
      banner.classList.add('failed'); this.announce?.(title);
    } finally { if (active.switching === op) active.switching = null; }
  }

  failed(active, error) {
    if (this.active !== active) return;
    const text = shareConflict(error.message)
      ? 'Share in your call’s channel or leave the call first.'
      : error.name === 'NotAllowedError'
        ? 'Screen sharing was cancelled or denied.'
        : {
            browser_media_disabled: 'Browser media is disabled on this server.',
            track_busy: 'A track was just taken. Try sharing again.',
            unsupported_codec: 'This browser and server couldn’t agree on a video codec.',
          }[error.message] || error.message;
    this.error = { channel: active.channel, text };
    this.announce?.(text);
    this.stop();
  }

  stop() {
    const active = this.active;
    this.active = null;
    if (active?.mac) this.mac.stop(active);
    active?.pauseToast?.remove();
    if (active?.stream) this.reportBrowserShare();
    if (active) {
      this.onStopReporting?.(active);
      active.fps4kGen = (active.fps4kGen || 0) + 1;
      active.pending4kOp = null;
    }
    removeSurface(this.sheet,this.menu,this.banner,this.limitToast,this.audioToast,this.liveToast);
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
    if (gone(this.browserRetry)) { this.browserRetry = null; this.retryCapture = null; }
    if (gone(this.retryH264?.channel)) this.retryH264 = null;
    if (gone(this.error?.channel)) this.error = null;
    for (const id of this.rooms.keys()) if (gone(id)) this.rooms.delete(id);
    for (const id of this.nativeRooms) if (gone(id)) this.nativeRooms.delete(id);
    if (lost) this.retireNative();
  }

  // A share still live in a room the page keeps goes on: the app then
  // retires only the selections.
  retireNative() {
    if (!this.caps) return;
    const active = this.active;
    const keep = active?.nativeId != null ? {keepShareId:active.nativeId}
      : active?.nativePending && active.startId ? {keepStartId:active.startId} : undefined;
    Promise.resolve(window.__noiseDesktop?.retireShares?.(keep)).catch(() => {});
  }

  close() {
    this.stop();
    this.browserRetry = null;
    this.retryCapture = null;
    this.retryH264 = null;
    this.error = null;
    this.rooms.clear();
    this.nativeRooms.clear();
    // Sign-out without a navigation: the same, for every room.
    this.retireNative();
  }
}
