import { nativeCodecs, startNativeView } from './native-watch.mjs';
import { isMacApp, micRefused, micRemedy, sendVoiceKey } from './mac-settings.mjs';
import { DeviceProfiles, bluetoothHint, knownDefaultInput } from './device-profiles.mjs';
import { createPersonalMixer } from './personal-mixer.mjs';
export { knownDefaultInput };
import { chooseReplacement, finishReplacement, smoothRendition, watchOriginal } from './stream-replacement.mjs';
import { playChime, removeSurface, roomCues, cueEnabled, cueGroups, cueStyleOf } from './extras.mjs';
import { icon, setIcon } from './icons.mjs';
import { textElIf as node, placePopup, followViewport } from './dom.mjs';
import { composing, desktopDedupe, inAppKey, isDesktopPttKey, label as shortcutLabel, macOwnsKey, matches as shortcutMatches, paintHints } from './shortcuts.mjs';
import { bindPlaybackControls, fitPlaybackControls, recordReceiverSample, updateVideoPlayout, sendMetrics, senderHealth, toast, appendToast } from './streaming.mjs';
import { STILL, formatDuration, publishStills, validStill } from './voice-preview.mjs';
import { createGateClock, createVoiceNsNode, voiceNsSupported } from './voice-ns.mjs';
import { connectMicOutput, createMicAudio } from './mic-audio.mjs';
import { micComparison, micRecovery, resumeMicTest } from './mic-comparison.mjs';

// Push to talk's in-app key, from this device's keybinds (shortcuts.mjs).
const pttKey = () => shortcutLabel('ptt');
// `desktop`: the Windows app's push to talk key, when the app owns push to talk.
const holdLabel = (desktop = '') => {
  const key = document.body.dataset.shortcutHints === 'on' && (desktop || pttKey());
  return 'Hold to talk' + (key ? ' (' + key + ')' : '');
};

// A promise settled once, with done(value); later calls do nothing.
// A stream's name as shown (W4). Chrome labels a captured screen or window
// by its source id ("screen:-3:0", "window:1234:0",
// "web-contents-media-stream://…"), which tells a viewer nothing: such a
// title reads "<name>'s screen" (window, tab) instead.
const RAW_SOURCE = /^(screen|window|tab|desktop|web-contents-media-stream):/i;
export function streamTitle(title, owner = '', surface = '') {
  const t = String(title || '').trim();
  if (t && !RAW_SOURCE.test(t)) return t;
  const kind = surface === 'window' || /^window:/i.test(t) ? 'window' : surface === 'browser' || /^(tab|web-contents)/i.test(t) ? 'tab' : 'screen';
  return owner ? owner + '’s ' + kind : kind[0].toUpperCase() + kind.slice(1);
}

// iPhone and iPad browsers ignore HTMLMediaElement.volume: it reads back 1.
// There every voice level other than 100 % goes through Web Audio.
export function elementVolumeFixed(doc = globalThis.document) {
  try {
    const probe = doc.createElement('audio');
    probe.volume = 0.5;
    return Math.abs(Number(probe.volume) - 0.5) > 0.01;
  } catch { return false; }
}

// The page's audio session (WebKit's navigator.audioSession): play and
// record only while this page holds a microphone, else the default.
export function audioSessionType(call) {
  return call?.stream && !call.listening ? 'play-and-record' : 'auto';
}

export function settleable() {
  let done;
  const promise = new Promise((resolve) => { done = resolve; });
  return { promise, done };
}

function button(label, click) {
  const el = node('button', label, 'media-button');
  el.type = 'button';
  el.onclick = click;
  return el;
}

const svgIcon = (symbol, className = '') => icon(symbol, 0, className);

function iconButton(label, symbol, click) {
  const control = button('', click);
  control.classList.add('dock-button');
  control.append(svgIcon(symbol));
  control.setAttribute('aria-label', label);
  control.title = label;
  return control;
}

// Icon plus visible text (voice panel). The visible text is the name.
function labelButton(label, symbol, click) {
  const control = button('', click);
  control.append(svgIcon(symbol, 's'), node('span', label, 'vc-label'));
  return control;
}

function codecs(kind, codec, sending = false) {
  const rtp = sending ? globalThis.RTCRtpSender : globalThis.RTCRtpReceiver;
  return rtp?.getCapabilities?.(kind)?.codecs.filter(c => {
    if (c.mimeType.toLowerCase() !== kind + '/' + codec) return false;
    // The relay sends Main (including 10-bit 4:2:0). An omitted profile
    // means Main. High/Professional alone can't receive this stream.
    if (!sending && codec === 'av1' && isMacApp()) {
      const profile = /(?:^|;)\s*profile\s*=\s*([^;]*)/i.exec(c.sdpFmtpLine)?.[1];
      return profile == null || profile.trim() === '0';
    }
    return true;
  }) || [];
}

function mediaError(err) {
  const messages = {
    NotAllowedError: micRefused() + '. ' + micRemedy(),
    NotFoundError: 'No microphone was found.',
    NotReadableError: 'The browser couldn’t open this microphone.',
    OverconstrainedError: 'This microphone is no longer available.',
    browser_media_disabled: 'The server has browser media turned off.',
    'conflict:voice_share_channel': 'Stop sharing before joining a different call.',
    unsupported_codec: 'This stream uses a codec the browser and server can’t negotiate.',
    server_busy: 'The server is at its media connection limit.',
    track_busy: 'The microphone track is in use. Try joining again.',
    forbidden: 'You no longer have access to this room.',
    not_found: 'This room is no longer available.',
    source_unavailable: 'That publication has ended.',
    upstream_unavailable: 'The server’s media gateway is unavailable.',
  };
  // A host that is down or restarting (a proxy's 5xx, no answer at all).
  if (err.message === 'HTTP 503') return messages.server_busy;
  if (/^HTTP 5\d\d$/.test(err.message) || err.name === 'TypeError' || err.name === 'TimeoutError') return 'The server isn’t answering right now.';
  return messages[err.name] || messages[err.message] || err.message;
}

// Why a media path failed, for the words the call uses (failureText):
// `setup` the host refused the offer or the browser rejected the session
// description; `path` ICE found no route to the host's media port; `lost`
// a connection that worked (or the host itself) stopped answering.
const kinded = (error, kind) => Object.assign(error, { kind });
export function failureKind(error) {
  if (!error || error.name === 'AbortError') return '';
  if (error.kind) return error.kind;
  if (error instanceof DOMException) return 'setup';
  if (error instanceof Error && /^[a-z_]+$/.test(error.message)) return 'setup';
  return 'lost';
}

// The final failure's explanation, and the short form the connection
// details use while reconnecting. Nothing here claims text chat works.
export function failureText(kind, error, seconds) {
  if (kind === 'setup') {
    const why = error instanceof DOMException ? 'the browser and the server couldn’t agree on a media session.'
      : error?.message && mediaError(error) === error.message && /^[a-z_]+$/.test(error.message) ? 'the server answered “' + error.message + '”.'
      : (mediaError(error) || 'the server gave no reason.').replace(/^./, c => c.toLowerCase());
    return { short: 'media setup rejected', text: 'The server rejected the voice media setup: ' + why };
  }
  if (kind === 'lost') return { short: 'connection lost', text: 'The connection to the server was lost, and voice got no reply for ' + seconds + ' s. Check your network connection.' };
  return { short: 'no media path', text: 'Voice found no media path to the server in ' + seconds + ' s. A network or firewall blocking UDP is the likely cause.' };
}

// The gateway accepts complete, non-trickled offers. A peer can be disposed
// while gathering, waiting for the host, or applying the answer.
function gather(pc, signal) {
  signal.throwIfAborted();
  if (pc.iceGatheringState === 'complete') return Promise.resolve();
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => finish(kinded(Error('Media network discovery timed out.'), 'path')), 8000);
    const aborted = () => finish(signal.reason);
    const changed = () => {
      if (pc.iceGatheringState === 'complete') finish();
    };
    function finish(error) {
      clearTimeout(timer);
      signal.removeEventListener('abort', aborted);
      pc.removeEventListener('icegatheringstatechange', changed);
      if (error) reject(error);
      else resolve();
    }
    signal.addEventListener('abort', aborted, { once: true });
    pc.addEventListener('icegatheringstatechange', changed);
  });
}

const SUPPORTED_VIDEO_CODECS = ['av1', 'h265', 'h264', 'vp9', 'vp8'];

function h264Rank(sdpFmtpLine = '') {
  const f = sdpFmtpLine.toLowerCase();
  let score = f.includes('packetization-mode=1') ? 0 : 100;
  if (f.includes('profile-level-id=6400')) score += 1;      // High (CABAC)
  else if (f.includes('profile-level-id=4d00')) score += 2; // Main
  else if (f.includes('profile-level-id=42e0')) score += 3; // Constrained Baseline
  else if (f.includes('profile-level-id=4200')) score += 4; // Baseline
  else score += 5;
  return score;
}

// Sender/receiver codec preferences for one transceiver. Video keeps the
// matching `video/rtx` entries so NACK retransmission stays negotiated.
export function preferredCodecs(kind, codec, sending = false, preferBaseline = false) {
  let chosen = codecs(kind, codec, sending);
  if (!chosen.length || kind !== 'video') return chosen;
  // The host can answer High first regardless of offer order. The share
  // retries with the normal list if this narrower offer is unsupported.
  if (sending && preferBaseline && codec === 'h264') {
    const baseline = chosen.filter(c => /profile-level-id=42e0/i.test(c.sdpFmtpLine));
    if (baseline.length) chosen = baseline;
  }
  if (codec === 'h264' && chosen.length > 1) {
    chosen = [...chosen].sort((a, b) => h264Rank(a.sdpFmtpLine) - h264Rank(b.sdpFmtpLine));
  }
  const rtp = sending ? globalThis.RTCRtpSender : globalThis.RTCRtpReceiver;
  const rtx = rtp?.getCapabilities?.(kind)?.codecs.filter((c) => c.mimeType.toLowerCase() === 'video/rtx') || [];
  return [...chosen, ...rtx];
}

// VideoToolbox knows about the chip, not WebKit's RTP codec factory.
// Check the same recvonly preferences that Peer.start uses. No local
// description is installed, so this never gathers ICE or contacts a host.
async function macReceiveOffer(codec, pc) {
  const allowed = preferredCodecs('video', codec);
  if (!allowed.length) return false;
  const tx = pc.addTransceiver('video', {direction:'recvonly'});
  if (!tx.setCodecPreferences) return false;
  try { tx.setCodecPreferences(allowed); }
  catch (error) {
    if (['InvalidModificationError','NotSupportedError'].includes(error.name)) return false;
    throw error;
  }
  const {sdp} = await pc.createOffer();
  return /^a=recvonly\s*$/m.test(sdp) && sdp.split(/\r?\n/).some(line =>
    /^a=rtpmap:\d+\s+(\w+)\/90000\s*$/i.exec(line)?.[1].toLowerCase() === codec);
}

// RFC 7587 §6.1: `stereo=1` is a receive-side Opus parameter. Chromium's
// `createOffer()` omits it on `recvonly` audio m-lines, which can cause
// stereo game/soundboard streams to decode as mono unless advertised locally.
function tuneStereoOpusOffer(offer, entries) {
  if (!offer?.sdp) return offer;
  const sections = offer.sdp.split(/(?=^m=)/m);
  if (sections.length - 1 !== entries.length) return offer;
  let changed = false;
  for (let i = 0; i < entries.length; i++) {
    const map = entries[i]?.map;
    if (map?.kind !== 'audio') continue;
    const wantStereo = map.direction === 'watch'
      || map.audio_source?.kind === 'game'
      || map.audio_source?.kind === 'soundboard';
    if (!wantStereo) continue;
    const sec = sections[i + 1];
    const rtpmap = sec.match(/^a=rtpmap:(\d+)\s+opus\/48000\/2/im);
    if (!rtpmap) continue;
    const pt = rtpmap[1];
    const fmtpRe = new RegExp(`^(a=fmtp:${pt} )(.*)$`, 'm');
    const add = (existing) => {
      const parts = existing ? existing.split(';').map((s) => s.trim()).filter(Boolean) : [];
      const has = (k) => parts.some((p) => p.toLowerCase().startsWith(k + '='));
      if (!has('stereo')) parts.push('stereo=1');
      if (!has('sprop-stereo')) parts.push('sprop-stereo=1');
      if (!has('maxaveragebitrate')) parts.push('maxaveragebitrate=160000');
      return parts.join(';');
    };
    if (fmtpRe.test(sec)) {
      sections[i + 1] = sec.replace(fmtpRe, (_, prefix, params) => prefix + add(params.trim()));
      changed = true;
    } else {
      sections[i + 1] = sec.replace(
        new RegExp(`^(a=rtpmap:${pt}\\s+[^\\r\\n]+\\r?\\n)`, 'm'),
        `$1a=fmtp:${pt} ${add('')}\r\n`,
      );
      changed = true;
    }
  }
  return changed ? { type: offer.type, sdp: sections.join('') } : offer;
}

const DISCONNECT_GRACE_MS = 5000;

// Parse the effective video bitrate ceiling (in kbps) negotiated in an SDP
// answer from its video section's `b=AS:` and `x-google-max-bitrate=` lines.
export function parseNegotiatedVideoMaxKbps(sdp) {
  if (typeof sdp !== 'string' || !sdp) return null;
  let inVideo = false;
  let minCap = null;
  const note = (val) => {
    const n = Number(val);
    if (Number.isFinite(n) && n > 0) minCap = minCap == null ? n : Math.min(minCap, n);
  };
  for (const raw of sdp.split(/\r?\n/)) {
    const line = raw.trim();
    if (line.startsWith('m=')) {
      inVideo = line.startsWith('m=video ');
      continue;
    }
    if (!inVideo) continue;
    if (line.startsWith('b=AS:')) {
      note(line.slice(5).trim());
    } else if (line.startsWith('a=fmtp:')) {
      const m = /(?:^|[;\s])x-google-max-bitrate=(\d+)/i.exec(line);
      if (m) note(m[1]);
    }
  }
  return minCap;
}


export class Peer {
  constructor(store, channel, failed) {
    this.store = store;
    this.channel = channel;
    this.failed = failed;
    this.life = new AbortController();
  }

  // Startup errors reject; the caller decides whether to retry or fail.
  // Failures after startup (lost connection, unreachable media port) go
  // through the `failed` callback.
  async start(entries, connected = () => {}, beforeOffer = null) {
    const { signal } = this.life;
    signal.throwIfAborted();
    const pc = this.pc = new RTCPeerConnection({ iceServers: [], bundlePolicy: 'max-bundle' });
    let wasConnected = false;
    // Before it ever connected, a failed ICE check means no route at all.
    const lost = () => this.fail(wasConnected ? kinded(Error('The media connection was lost.'), 'lost')
      : kinded(Error('No media path to the server.'), 'path'));
    const onState = () => {
      if (this.pc !== pc) return;
      const conn = pc.connectionState, ice = pc.iceConnectionState;
      if (conn === 'failed' || conn === 'closed' || ice === 'failed' || ice === 'closed') {
        lost();
        return;
      }
      if (conn === 'disconnected' || ice === 'disconnected') {
        // A brief network blip often recovers on its own; give ICE time.
        if (!this.graceTimer) this.graceTimer = setTimeout(() => {
          this.graceTimer = null;
          if (this.pc === pc) lost();
        }, DISCONNECT_GRACE_MS);
        return;
      }
      if (conn === 'connected' || ice === 'connected' || ice === 'completed') {
        clearTimeout(this.graceTimer);
        this.graceTimer = null;
      }
      if (conn === 'connected' && !wasConnected) {
        wasConnected = true;
        clearTimeout(this.timer);
        connected();
      }
    };
    pc.onconnectionstatechange = pc.oniceconnectionstatechange = onState;
    const transceivers = entries.map(({ map, track, sendEncodings, preferBaseline }) => {
      const tx = pc.addTransceiver(track || map.kind, { direction: track ? 'sendonly' : 'recvonly', ...(track && sendEncodings && { sendEncodings }) });
      const allowed = preferredCodecs(map.kind, map.codec, !!track, preferBaseline);
      if (!allowed.length || !tx.setCodecPreferences) throw Error('unsupported_codec');
      try { tx.setCodecPreferences(allowed); }
      catch (error) {
        // Some WebViews enumerate a profile they reject on the transceiver.
        if (map.kind === 'video' && ['InvalidModificationError', 'NotSupportedError'].includes(error.name))
          throw Error('unsupported_codec', { cause: error });
        throw error;
      }
      return tx;
    });
    this.audioTx = transceivers.find((tx, i) => entries[i].track && entries[i].map.kind === 'audio') || null;
    pc.ontrack = (event) => {
      const receiver = event.receiver;
      if (receiver && (event.track?.kind === 'audio' || event.track?.kind === 'video')) {
        // Audio stays tight (15 ms); video trades ~50 ms for NACK/RTX recovery
        // on real links so single-packet loss does not trigger a freeze/PLI.
        const targetMs = event.track.kind === 'audio' ? 15 : 50;
        try { if ('jitterBufferTarget' in receiver) receiver.jitterBufferTarget = targetMs; } catch {}
        try { if ('playoutDelayHint' in receiver) receiver.playoutDelayHint = targetMs / 1000; } catch {}
      }
      const entry = entries[transceivers.indexOf(event.transceiver)];
      if (entry?.receive) entry.receive(event.track, receiver);
    };
    const rawOffer = await pc.createOffer();
    signal.throwIfAborted();
    await pc.setLocalDescription(tuneStereoOpusOffer(rawOffer, entries));
    signal.throwIfAborted();
    await gather(pc, signal);
    const tracks = entries.map(({ map }, i) => ({ ...map, mid: transceivers[i].mid }));
    const offer = { channel: this.channel, sdp: pc.localDescription.sdp, tracks };
    if (this.voiceId) offer.voice_id = this.voiceId;
    const videoBitrate = entries.find((e) => e.track && e.map.kind === 'video')?.sendEncodings?.[0]?.maxBitrate;
    if (videoBitrate > 0) offer.video_target_kbps = Math.round(videoBitrate / 1000);
    // Gathering candidates can outlast a room change. A publisher may
    // need to revalidate the destination before any offer leaves the page.
    beforeOffer?.();
    const answer = await this.store.host('rtc', offer);
    signal.throwIfAborted();
    this.watchId = answer?.watch_id;
    this.negotiatedVideoMaxKbps = parseNegotiatedVideoMaxKbps(answer?.sdp);
    this.timer = setTimeout(() => this.fail(kinded(Error('Couldn’t reach the server’s media port.'), 'path')), 15000);
    await pc.setRemoteDescription({ type: 'answer', sdp: answer.sdp });
    signal.throwIfAborted();
    for (let i = 0; i < entries.length; i++) {
      const { track, degradationPreference, sendEncodings, scalabilityMode } = entries[i];
      if (!track || (!degradationPreference && !sendEncodings && !scalabilityMode)) continue;
      const applyParams = async (useScalability) => {
        const sender = transceivers[i].sender;
        const params = sender.getParameters();
        if (degradationPreference) params.degradationPreference = degradationPreference;
        const wanted = sendEncodings?.[0];
        const encoding = params.encodings?.[0];
        if (encoding) {
          if (wanted) {
            for (const key of ['maxBitrate', 'maxFramerate', 'scaleResolutionDownBy', 'priority', 'networkPriority'])
              if (wanted[key]) encoding[key] = wanted[key];
          }
          if (useScalability && scalabilityMode) encoding.scalabilityMode = scalabilityMode;
        }
        await sender.setParameters(params);
      };
      try {
        await applyParams(!!scalabilityMode);
      } catch (error) {
        if (signal.aborted) return;
        if (scalabilityMode) {
          try {
            await applyParams(false);
            continue;
          } catch (fallbackError) {
            if (signal.aborted) return;
            console.warn('Noise: could not apply sender parameters', fallbackError);
            continue;
          }
        }
        console.warn('Noise: could not apply sender parameters', error);
      }
      if (signal.aborted) return;
    }
  }

  audioSender() { return this.audioTx?.sender ?? null; }

  fail(error) {
    if (this.life.signal.aborted) return;
    this.close();
    this.failed(error);
  }

  close() {
    this.life.abort();
    clearTimeout(this.timer);
    clearTimeout(this.graceTimer);
    this.graceTimer = null;
    if (!this.pc) return;
    this.pc.onconnectionstatechange = this.pc.oniceconnectionstatechange = this.pc.ontrack = null;
    this.pc.close();
    this.pc = null;
  }
}

// Voice quality (Settings › Voice & video): the microphone's Opus ceiling in
// bits per second. High is the 64 kbps the page names; Studio is the host's own
// maxaveragebitrate for a microphone track.
// Auto sensitivity, as the voice gate and the Settings test both follow it:
// the threshold sits between the room's noise floor and your speaking level.
// - The floor drops to any quieter level at once and creeps up (1.5 dB a
//   second) through sub-threshold frames. A noise that stays above the gate
//   (a fan switched on) is still learnt: once 3 s have been heard, the floor
//   rises (6 dB a second) to the quietest level of the last 3 s, which speech,
//   with its pauses, never holds up.
// - The speaking level follows the frames above the gate (quickly up, slowly
//   down).
// - Threshold: 12 dB over the floor, or half-way from the floor to the
//   speaking level (at most 12 dB under it) when that is higher; a floor
//   below -72 dB (noise suppression's silence) counts as -72. Within -60..-25.
const FLOOR_BLOCK_MS = 500, FLOOR_BLOCKS = 6;
export class NoiseFloor {
  constructor() {
    this.floor = -60;
    this.speech = null;
    this.blocks = [];
    this.blockMin = Infinity;
    this.blockAge = 0;
  }
  push(db, dt = 20) {
    // A signal above the gate may be the first syllable: only sub-threshold
    // frames creep the floor, and a delayed timer counts for at most 100 ms.
    const step = Math.min(dt, 100);
    const threshold = this.threshold();
    this.blockMin = Math.min(this.blockMin, db);
    this.blockAge += step;
    if (this.blockAge >= FLOOR_BLOCK_MS) {
      this.blocks.push(this.blockMin);
      if (this.blocks.length > FLOOR_BLOCKS) this.blocks.shift();
      this.blockMin = Infinity;
      this.blockAge = 0;
    }
    if (db <= this.floor) this.floor = Math.max(-80, db);
    else {
      if (db < threshold) this.floor = Math.min(db, this.floor + 0.0015 * step);
      if (this.blocks.length >= FLOOR_BLOCKS) {
        const quietest = Math.min(this.blockMin, ...this.blocks);
        if (quietest > this.floor) this.floor = Math.min(quietest, this.floor + 0.006 * step);
      }
    }
    if (db >= threshold) this.speech = this.speech == null ? db : this.speech + (db - this.speech) * (db > this.speech ? 0.3 : 0.02);
    return this.floor;
  }
  threshold() {
    const floor = Math.max(-72, this.floor);
    let t = floor + 12;
    if (this.speech != null && this.speech > floor) t = Math.max(t, Math.min(this.speech - 12, (floor + this.speech) / 2));
    return Math.max(-60, Math.min(-25, t));
  }
}

// Speaking rings: on as soon as speech starts, held for a hangover after it
// stops, so a pause between words never blinks the ring. One record per
// member, whichever views show them (tiles, room rows, previews, phone).
export const SPEAKING_HANGOVER_MS = 360;
export class SpeakingHold {
  constructor(onExpire = () => {}, hangover = SPEAKING_HANGOVER_MS) {
    this.hangover = hangover;
    this.onExpire = onExpire;
    this.state = new Map(); // member id -> { raw, until }
    this.timer = 0;
  }
  // The shown state for a raw reading taken now.
  shown(id, raw, now = performance.now()) {
    let s = this.state.get(id);
    if (raw) {
      if (!s) this.state.set(id, s = { raw: true, until: 0 });
      s.raw = true;
      return true;
    }
    if (!s) return false;
    if (s.raw) { s.raw = false; s.until = now + this.hangover; }
    if (now < s.until) { this.wake(s.until - now); return true; }
    this.state.delete(id);
    return false;
  }
  wake(ms) {
    if (this.timer) return;
    this.timer = setTimeout(() => { this.timer = 0; this.onExpire(); }, Math.max(0, ms) + 5);
  }
  clear() { clearTimeout(this.timer); this.timer = 0; this.state.clear(); }
}

// Grid: the tile size that fills the stage. Every rows × columns choice is
// tried for n 16:9 tiles in width × height with gap between them; the one
// with the largest tile wins. Below minWidth the tiles stay minWidth wide in
// as many columns as fit, and the stage scrolls.
export function fitTiles(n, width, height, gap = 12, ratio = 16 / 9, minWidth = 150) {
  if (!(n > 0) || !(width > 0) || !(height > 0)) return null;
  let best = null;
  for (let cols = 1; cols <= n; cols++) {
    const rows = Math.ceil(n / cols);
    const w = Math.min((width - gap * (cols - 1)) / cols, ((height - gap * (rows - 1)) / rows) * ratio);
    if (w > 0 && (!best || w > best.width + 0.01)) best = { cols, rows, width: w };
  }
  if (!best || best.width < minWidth) {
    const cols = Math.max(1, Math.min(n, Math.floor((width + gap) / (minWidth + gap))));
    best = { cols, rows: Math.ceil(n / cols), width: Math.max(Math.min(minWidth, width), (width - gap * (cols - 1)) / cols), scroll: true };
  }
  const w = Math.floor(best.width);
  return { cols: best.cols, rows: best.rows, width: w, height: Math.floor(w / ratio), scroll: !!best.scroll };
}
// Focus with two streams: the one that leads takes three parts of four of the
// stage, beside the other or above it. The arrangement that makes the lead
// picture (16:9) largest wins; beside it when they tie.
export function fitLead(width, height, gap = 10, ratio = 16 / 9) {
  if (!(width > 0) || !(height > 0)) return 'side';
  const picture = (w, h) => Math.min(w, h * ratio);
  const side = picture((width - gap) * 3 / 4, height);
  const stack = picture(width, (height - gap) * 3 / 4);
  return stack > side + 0.5 ? 'stack' : 'side';
}
export const voiceBitrate = (quality) => ({ saver: 24000, high: 64000, studio: 128000 })[quality] ?? 64000;
async function applyAudioBitrate(sender, bps) {
  const params = sender.getParameters();
  if (!params.encodings?.length) params.encodings = [{}];
  params.encodings[0].maxBitrate = bps;
  await sender.setParameters(params);
}

function publicationKey(channel, track) {
  return [channel, track.track, track.generation, track.member_id].join('/');
}

const SOUNDBOARD_TRACK_START = 240;
const SOUNDBOARD_TRACK_COUNT = 15;
const SOUNDBOARD_TRACKS = Array.from({ length: SOUNDBOARD_TRACK_COUNT }, (_, i) => SOUNDBOARD_TRACK_START + i);
const soundboardList = (presence) =>
  Array.isArray(presence?.soundboards) ? presence.soundboards : [];

export function allocateTracks(tracks, count) {
  const used = new Set(tracks.map((t) => t.track));
  for (const t of SOUNDBOARD_TRACKS) used.add(t);
  const free = Array.from({ length: 256 }, (_, i) => i).filter((id) => !used.has(id));
  if (free.length < count) throw Error('This room has no free publication tracks.');
  return Array.from({ length: count }, () => free.splice(Math.floor(Math.random() * free.length), 1)[0]);
}

function watchMap(track) {
  return { kind: track.kind, track: track.track, generation: track.generation, codec: track.codec, direction: 'watch' };
}

function stopStream(stream) {
  stream?.getTracks().forEach((track) => {
    track.onended = null;
    track.stop();
  });
}

const setButtonSymbol = (control, symbol) => setIcon(control, symbol);

// The candidate pair a peer actually uses: round trip and path
// ("UDP", "relay TCP"…), from the transport's selected pair when the
// browser reports it.
function selectedPair(report) {
  let pair = null;
  report.forEach((s) => {
    if (s.type === 'transport' && s.selectedCandidatePairId) pair = report.get(s.selectedCandidatePairId) || pair;
  });
  if (!pair) report.forEach((s) => { if (!pair && s.type === 'candidate-pair' && s.nominated && s.state === 'succeeded') pair = s; });
  if (!pair) return null;
  const local = pair.localCandidateId && report.get(pair.localCandidateId);
  const remote = pair.remoteCandidateId && report.get(pair.remoteCandidateId);
  const relay = [local, remote].some(c => c?.candidateType === 'relay');
  const protocol = String(local?.protocol || '').toUpperCase();
  return {
    rtt: Number.isFinite(pair.currentRoundTripTime) ? Math.round(pair.currentRoundTripTime * 1000) : null,
    path: protocol ? (relay ? 'relay ' : '') + protocol : null,
  };
}

// The mark of a moderator's server mute (rc.4): the crossed microphone
// with a shield, distinct from muting yourself.
export function serverMutedMark() {
  const mark = node('span', '', 'server-muted-mark');
  mark.title = 'Muted by a moderator';
  mark.append(svgIcon('micoff', 'xs'), svgIcon('shield', 'xs sm-shield'));
  return mark;
}
// What a tile says beyond the name, for people who cannot see the ring or
// the crossed microphone.
function voiceStateText(muted, speaking) {
  return muted ? ', muted' : speaking ? ', speaking' : '';
}

// Four signal bars (mockup .bars): good, ok, bad and the connection states.
function signalBars(quality = 'good') {
  const bars = node('span', '', 'bars');
  bars.setAttribute('aria-hidden', 'true');
  bars.dataset.quality = quality;
  bars.append(node('i'), node('i'), node('i'), node('i'));
  return bars;
}

export function syncRangeFill(input) {
  const min = Number(input.min || 0);
  const max = Number(input.max || 100);
  const pct = max > min ? ((Number(input.value) - min) / (max - min)) * 100 : 0;
  input.style.setProperty('--range-pct', Math.max(0, Math.min(100, pct)).toFixed(1) + '%');
}

// Test a single route without changing a call, notification cues or preferences.
export async function playOutputTest(route, signal) {
  signal?.throwIfAborted();
  const Ctx = globalThis.AudioContext || globalThis.webkitAudioContext;
  const ctx = new Ctx();
  const audio = new Audio();
  let destination;
  const stop = () => {
    audio.pause();
    audio.srcObject = null;
    stopStream(destination?.stream);
    if (ctx.state !== 'closed') ctx.close().catch(() => {});
  };
  signal?.addEventListener('abort', stop, { once: true });
  try {
    if (route) await audio.setSinkId(route);
    signal?.throwIfAborted();
    await ctx.resume();
    signal?.throwIfAborted();
    destination = ctx.createMediaStreamDestination();
    const gain = ctx.createGain();
    gain.connect(destination);
    const t = ctx.currentTime + 0.02;
    gain.gain.setValueAtTime(0, t);
    for (const [i, hz] of [660, 880].entries()) {
      const osc = ctx.createOscillator();
      osc.frequency.value = hz;
      osc.connect(gain);
      const at = t + i * 0.22;
      gain.gain.setTargetAtTime(0.22, at, 0.01);
      gain.gain.setTargetAtTime(0, at + 0.16, 0.03);
      osc.start(at);
      osc.stop(at + 0.2);
    }
    audio.srcObject = destination.stream;
    await audio.play();
    await new Promise(resolve => setTimeout(resolve, 560));
    signal?.throwIfAborted();
  } finally {
    signal?.removeEventListener('abort', stop);
    stop();
  }
}

// The live input ends at the analyser. Only a separate, explicitly requested
// replay of a completed take may reach the chosen listening device.
export function createMicTester({
  getDeviceId = () => '',
  getOutputId = () => '',
  outputPaused = () => false,
  saveGain,
  getEchoCancellation = () => false,
  getGain = () => 1,
  getProcessing = () => ({}),
  onLevel = () => {},
  idleLabel = 'Test microphone',
  retryLabel = 'Retry mic test',
  compact = false,
  beforeStart = () => {},
  onTestingChange = () => {},
  onStreamReady = () => {},
  signal,
} = {}) {
  const root = node('div', '', 'mic-test');
  const row = node('div', '', 'mic-test-row');
  const toggle = button(idleLabel, () => {
    if (running) stop();
    else start();
  });
  toggle.classList.add('mic-test-toggle');
  toggle.dataset.action = 'test-mic';
  toggle.setAttribute('aria-pressed', 'false');
  function caption(label, short) {
    if (!compact) { toggle.textContent = label; return; }
    toggle.setAttribute('aria-label', label);
    toggle.replaceChildren(svgIcon('pulse', 's'), short);
  }
  caption(idleLabel, 'Test');

  const meter = node('div', '', 'mic-meter');
  meter.setAttribute('role', 'meter');
  meter.setAttribute('aria-label', 'Local microphone level');
  meter.setAttribute('aria-valuemin', '0');
  meter.setAttribute('aria-valuemax', '100');
  meter.setAttribute('aria-valuenow', '0');
  meter.setAttribute('aria-valuetext', 'Quiet');
  meter.dataset.zone = 'quiet';
  meter.hidden = true;
  const fill = node('span', '', 'mic-meter-fill');
  const peakMarker = node('span', '', 'mic-meter-peak');
  peakMarker.setAttribute('aria-hidden', 'true');
  meter.append(fill, peakMarker);

  const status = node('p', '', 'mic-test-status');
  status.setAttribute('role', 'status');
  status.setAttribute('aria-live', 'polite');

  row.append(toggle, meter);
  const details = node('div', '', 'mic-details');
  root.append(row, status, details);

  const supported = !!navigator.mediaDevices?.getUserMedia && !!(globalThis.AudioContext || globalThis.webkitAudioContext);
  if (!supported) {
    toggle.disabled = true;
    status.textContent = 'Microphone testing is unavailable in this browser.';
    status.dataset.state = 'error';
  }

  let runId = 0;
  let running = false;
  let stream = null;
  let context = null;
  let source = null;
  let gainNode = null;
  let audio = null;
  let comparison = null;
  let lostInput = null;
  let analyser = null;
  let frame = 0;

  function setStatus(text, state = '') {
    if (status.textContent !== text) status.textContent = text;
    if (state) status.dataset.state = state;
    else delete status.dataset.state;
  }

  function resetMeter() {
    meter.hidden = true;
    meter.dataset.zone = 'quiet';
    meter.style.setProperty('--level', '0');
    meter.style.setProperty('--peak', '0');
    meter.setAttribute('aria-valuenow', '0');
    meter.setAttribute('aria-valuetext', 'Quiet');
  }

  function cleanupAudio() {
    if (frame) { cancelAnimationFrame(frame); frame = 0; }
    try { comparison?.destroy(); } catch {}
    comparison = null;
    details.replaceChildren();
    try { audio?.destroy(); } catch {}
    try { source?.disconnect(); } catch {}
    try { gainNode?.disconnect(); } catch {}
    try { analyser?.disconnect(); } catch {}
    source = gainNode = audio = analyser = null;
    if (stream) for (const track of stream.getTracks()) track.onended = null;
    stopStream(stream);
    stream = null;
    if (context) {
      context.close().catch(() => {});
      context = null;
    }
  }

  function stop(message = '', isError = false) {
    const wasRunning = running;
    lostInput = null;
    runId++;
    running = false;
    cleanupAudio();
    resetMeter();
    toggle.disabled = !supported;
    toggle.setAttribute('aria-pressed', 'false');
    caption(isError ? retryLabel : idleLabel, isError ? 'Retry' : 'Test');
    if (message) setStatus(message, isError ? 'error' : '');
    else if (supported) setStatus('');
    if (wasRunning) { onLevel(null); onTestingChange(false); }
  }

  function disconnected(partial = comparison?.recording) {
    if (details.contains(document.activeElement)) toggle.focus({preventScroll:true});
    stop('The microphone disconnected.' + (partial ? ' Recording discarded.' : ''), true);
    lostInput = { partial: !!partial };
    if (!supportsInputSelection()) return;
    const stopped = runId;
    micRecovery(details, {
      start,
      valid: () => runId === stopped && !signal?.aborted,
    });
  }

  async function start(testInput) {
    if (!supported || running || signal?.aborted) return;
    lostInput = null;
    const current = ++runId;
    if (details.contains(document.activeElement)) toggle.focus({preventScroll:true});
    details.replaceChildren();
    running = true;
    // Keep keyboard focus in the join panel while permission is pending.
    // A second activation can also cancel a pending compact test.
    toggle.disabled = !compact;
    toggle.setAttribute('aria-pressed', 'true');
    caption(compact ? 'Starting microphone test' : 'Starting…', 'Wait');
    setStatus('Opening microphone…', 'quiet');
    try {
      beforeStart();
      onTestingChange(true);
      const id = testInput?.deviceId ?? getDeviceId();
      const proc = getProcessing();
      // Isolate Strong on one take. Stacking it on top of browser noise
      // suppression would sound different from a real Strong call.
      const requestedSettings = {
        echoCancellation: !!getEchoCancellation(),
        noiseSuppression: false,
        autoGainControl: !!proc.autoGainControl,
      };
      const acquired = await navigator.mediaDevices.getUserMedia({
        audio: {
          ...(id ? { deviceId: { exact: id } } : {}),
          ...requestedSettings,
        },
        video: false,
      });
      if (runId !== current || signal?.aborted) {
        stopStream(acquired);
        return;
      }
      stream = acquired;
      const track = stream.getAudioTracks()[0];
      if (!track || track.readyState === 'ended') return disconnected();
      const settings = track.getSettings?.() ?? {};
      const suppressionForced = settings.noiseSuppression === true;
      if (testInput && settings.deviceId && settings.deviceId !== id) return disconnected();
      track.onended = () => {
        if (runId === current) disconnected();
      };
      onStreamReady();
      if (runId !== current) return;
      const Ctx = globalThis.AudioContext || globalThis.webkitAudioContext;
      try { context = new Ctx({ sampleRate: 48000 }); } catch { context = new Ctx(); }
      source = context.createMediaStreamSource(stream);
      gainNode = context.createGain();
      gainNode.gain.value = Math.max(0, Math.min(2, Number(getGain()) || 0));
      analyser = context.createAnalyser();
      analyser.fftSize = 1024;
      analyser.smoothingTimeConstant = 0.2;
      source.connect(gainNode);
      const graph = await createMicAudio(context, gainNode, {
        strong: !!proc.neural, suppressionForced,
        onPeak: () => { if (runId === current) comparison?.peak(); },
        onUnavailable: () => { if (runId === current) comparison?.unavailable(); },
      });
      if (runId !== current || signal?.aborted) { graph.destroy(); return; }
      audio = graph;
      audio.output.connect(analyser);
      await resumeMicTest(context, signal);
      if (runId !== current || signal?.aborted) return;
      comparison = micComparison(details, {
        context, audio, settings, requestedSettings, suppressionForced, testInput, getOutputId, outputPaused,
        getGain, previewGain, saveGain, syncRangeFill,
      });
      const samples = new Float32Array(analyser.fftSize);
      let peak = 0;
      let lastSignalAt = 0;
      let lastAnnounceAt = 0;
      let lastZone = '';
      const startedAt = performance.now();
      meter.hidden = false;
      toggle.disabled = false;
      caption('Stop mic test', 'Stop');
      setStatus('Quiet · speak to test (local only)', 'quiet');

      const tick = (now) => {
        if (runId !== current || !analyser) return;
        analyser.getFloatTimeDomainData(samples);
        let sum = 0;
        for (let i = 0; i < samples.length; i++) sum += samples[i] * samples[i];
        const rms = Math.sqrt(sum / samples.length);
        onLevel(rms > 1e-5 ? 20 * Math.log10(rms) : -100);
        if (runId !== current) return;
        const pct = rms < 0.002
          ? 0
          : Math.max(0, Math.min(100, Math.round(((20 * Math.log10(rms) + 54) / 54) * 100)));
        peak = Math.max(pct, peak - 1.5);
        const zone = pct >= 92 ? 'clip' : pct >= 78 ? 'hot' : pct >= 4 ? 'active' : 'quiet';
        comparison.tick(now, zone === 'clip' || zone === 'hot');
        if (pct >= 4) lastSignalAt = now;

        meter.dataset.zone = zone;
        meter.style.setProperty('--level', (pct / 100).toFixed(3));
        meter.style.setProperty('--peak', (peak / 100).toFixed(3));

        const isQuiet = pct < 4 && (lastSignalAt === 0 || now - lastSignalAt >= 900);
        if (zone !== lastZone || now - lastAnnounceAt >= 220) {
          lastZone = zone;
          lastAnnounceAt = now;
          meter.setAttribute('aria-valuenow', String(pct));
          if (zone === 'clip') {
            meter.setAttribute('aria-valuetext', pct + '% loud');
            setStatus('Loud · lower microphone volume (local only)', 'warn');
          } else if (!isQuiet && pct >= 4) {
            meter.setAttribute('aria-valuetext', pct + '% signal');
            setStatus('Signal detected (local only)', 'ok');
          } else if (lastSignalAt === 0 && now - startedAt >= 900) {
            meter.setAttribute('aria-valuetext', 'Quiet, no signal detected');
            setStatus('Quiet · no signal detected (local only)', 'quiet');
          } else {
            meter.setAttribute('aria-valuetext', 'Quiet');
            setStatus('Quiet · speak to test (local only)', 'quiet');
          }
        }
        frame = requestAnimationFrame(tick);
      };
      frame = requestAnimationFrame(tick);
    } catch (error) {
      if (runId !== current) return;
      if (testInput && ['NotFoundError', 'OverconstrainedError'].includes(error?.name)) return disconnected();
      stop(mediaError(error), true);
    }
  }

  function previewGain(value) {
    if (gainNode && context && context.state !== 'closed') {
      gainNode.gain.setTargetAtTime(Math.max(0, Math.min(2, Number(value) || 0)), context.currentTime, 0.01);
    }
  }

  if (signal) {
    signal.addEventListener('abort', () => stop(), { once: true });
    window.addEventListener('pagehide', () => stop(), { signal });
    window.addEventListener('offline', () => stop(), { signal });
  }

  return {
    element: root,
    toggle,
    meter,
    status,
    stop,
    setGain(value) {
      if (comparison) comparison.savedGainChanged(value);
      else previewGain(value);
    },
    pausePlayback: () => comparison?.pausePlayback(),
    interruptedTest: () => running ? { partial: !!comparison?.recording } : lostInput,
    disconnected,
    isRunning: () => running,
  };
}

// W138/W146 apply to every entry point. The caller must see which call
// will be muted before testing. Only one tester may own the capture guard.
export function createPrivateMicTester(media, options, warning = null) {
  const hint = warning || node('div', '', 'join-live');
  hint.setAttribute('role', 'status');
  // A move can reconnect automatically while the destination is loading.
  // It owns the outgoing mute preference even before the next call exists.
  const outgoing = () => media.call ?? (media.pendingMove?.mode === 'mic' ? media.pendingMove : null);
  let offeredMute = null;
  const tester = createMicTester({
    getOutputId: () => media.outputId || '',
    outputPaused: () => !!media.outputPaused,
    saveGain: percent => media.setGain(percent, { requireSave:true }),
    getGain: () => media.currentGain(),
    getEchoCancellation: () => media.currentEcho(),
    getProcessing: () => media.processing(),
    ...options,
    beforeStart() {
      if (!options.compact) tester.toggle.removeAttribute('aria-label');
      options.beforeStart?.();
      if (media.privateTester) throw Error('Stop the other microphone test first.');
      const call = outgoing();
      if (call) {
        const error = Error('Couldn’t mute the call. Microphone test stopped.');
        if (call.activation) throw error;
        if (!call.listening && !call.muted) {
          if (call !== offeredMute) throw error;
          try { media.setMuted(true); } catch { throw error; }
        }
        if (outgoing() !== call || (!call.listening && !call.muted) || call.sendTrack?.enabled) throw error;
        hint.textContent = (call.name || 'Your call') + (call.listening ? ' · Listen only' : ' will stay muted.');
      }
      media.privateTester = tester;
    },
    onTestingChange(running) {
      if (running) return;
      if (media.privateTester === tester) media.privateTester = null;
      showLive();
    },
  });
  function showLive() {
    if (tester.isRunning()) return;
    const call = outgoing();
    offeredMute = call && !call.listening && !call.muted ? call : null;
    const message = offeredMute
      ? (call === media.pendingMove ? 'You’re moving to another room.' : call.name + ' can hear you.') + ' You’ll stay muted after testing.'
      : call?.muted ? (call.name || 'Your call') + ' is muted.' : '';
    // The compact call popover already names Mute & test. Keep its private
    // test notice during capture, and the full warning in the join prompt.
    if (!warning && options.callPopover) hint.textContent = '';
    else if (hint.textContent !== message) hint.textContent = message;
    const toggle = tester.toggle;
    const hadMute = toggle.getAttribute('aria-label') === 'Mute & test microphone';
    toggle.classList.toggle('mute-test', !!offeredMute);
    if (!!offeredMute === hadMute) return;
    if (offeredMute) {
      toggle.setAttribute('aria-label', 'Mute & test microphone');
      toggle.replaceChildren(svgIcon('pulse','s'), 'Mute & test');
    } else if (options.compact) {
      toggle.setAttribute('aria-label', 'Test microphone');
      toggle.replaceChildren(svgIcon('pulse','s'), 'Test');
    } else {
      toggle.removeAttribute('aria-label');
      toggle.textContent = 'Test microphone';
    }
  }
  if (!warning) tester.element.prepend(hint);
  tester.showLive = showLive;
  showLive();
  return tester;
}

// The join prompt owns these choices. Neither selectors nor test tones should
// change the current call's route, even when switching rooms.
function joinDeviceCheck(media, pending, signal, refresh) {
  const panel = node('div', '', 'join-devices');
  const input = node('select'), output = node('select');
  const inputNote = node('span'), outputNote = node('span');
  const bluetooth = node('div', '', 'join-route-note');
  bluetooth.setAttribute('role','status');
  const warning = node('div', '', 'join-live');
  warning.setAttribute('role', 'status');
  const outputStatus = node('div', '', 'mic-test-status');
  outputStatus.setAttribute('role', 'status');
  const defaults = node('input');
  defaults.type = 'checkbox';
  defaults.checked = pending.save;
  defaults.onchange = () => { pending.save = defaults.checked; };
  const save = node('label', '', 'remember');
  save.append(defaults, 'Use as my defaults');
  const canSelectOutput = !!HTMLMediaElement.prototype.setSinkId;
  const canSelectInput = supportsInputSelection();
  let tone, devices = [];
  const canPlay = !!(globalThis.AudioContext || globalThis.webkitAudioContext);
  const paused = () => media.outputPaused && !pending.outputChosen;
  const tester = createPrivateMicTester(media, {
    compact: true, signal,
    getDeviceId: () => pending.inputId,
    getOutputId: () => pending.outputId || '',
    outputPaused: paused,
    onStreamReady: refresh,
    beforeStart() {
      if (pending.inputId && !canSelectInput) throw Error('This browser can’t select the saved microphone.');
    },
  }, warning);
  const showLive = tester.showLive;
  const stopTone = () => {
    tone?.abort();
    tone = null;
    testOutput.removeAttribute('aria-disabled');
    testOutput.disabled = paused() || !canPlay;
    outputStatus.textContent = '';
  };
  const testOutput = labelButton('Test', 'play', async () => {
    if (tone) return;
    const controller = tone = new AbortController();
    testOutput.setAttribute('aria-disabled', 'true');
    outputStatus.textContent = 'Playing test sound…';
    try {
      await playOutputTest(pending.outputId, controller.signal);
      if (!controller.signal.aborted) outputStatus.textContent = 'Test sound played.';
    } catch {
      if (!controller.signal.aborted) outputStatus.textContent = 'Couldn’t play the test sound. Check your speaker.';
    } finally {
      if (controller === tone) {
        tone = null;
        testOutput.removeAttribute('aria-disabled');
      }
    }
  });
  signal.addEventListener('abort', stopTone, {once:true});
  testOutput.dataset.action = 'test-output';
  testOutput.setAttribute('aria-label', 'Test speaker');
  const pick = button('Choose another speaker', async () => {
    stopTone();
    try {
      const device = await navigator.mediaDevices.selectAudioOutput();
      if (!signal.aborted && device?.deviceId) {
        selectOutput(device.deviceId);
        refresh();
      }
    } catch (error) {
      if (error.name !== 'AbortError') outputStatus.textContent = 'Couldn’t choose a speaker.';
    }
  });
  pick.hidden = !canSelectOutput || !navigator.mediaDevices?.selectAudioOutput;
  const suggest = button('', () => {
    if (!suggest.hidden) selectInput(suggest.dataset.id);
    input.focus();
  });
  function selectInput(id) {
    tester.stop();
    pending.inputId = id;
    pending.inputChosen = true;
    render(devices);
  }
  function selectOutput(id) {
    stopTone();
    tester.pausePlayback();
    pending.outputId = id;
    pending.outputChosen = true;
    render(devices);
  }
  input.onchange = () => selectInput(input.value);
  output.onchange = () => selectOutput(output.value);
  function render(list) {
    devices = list;
    const available = kind => devices.filter(d => d.kind === kind && d.deviceId && d.deviceId !== 'default');
    const inputs = available('audioinput'), outputs = available('audiooutput');
    function populate(select, candidates, id, supported, note, name) {
      select.hidden = !supported || !(id || candidates.length);
      note.hidden = !select.hidden;
      note.textContent = 'System default · Change ' + name.toLowerCase() + ' in system settings.';
      select.replaceChildren(new Option('System default', ''));
      for (const [i, device] of candidates.entries()) {
        select.add(new Option(device.label || name + ' ' + (i + 1), device.deviceId));
      }
      if (id && !candidates.some(d => d.deviceId === id)) select.add(new Option('Unavailable ' + name.toLowerCase(), id));
      select.value = id;
    }
    populate(input, inputs, pending.inputId, canSelectInput, inputNote, 'Microphone');
    populate(output, outputs, pending.outputId, canSelectOutput, outputNote, 'Speaker');
    const hint = bluetoothHint(devices, pending.inputId, pending.outputId, media.macCall?.systemOutput());
    if (bluetooth.textContent !== hint) bluetooth.textContent = hint;
    bluetooth.hidden = !hint;
    if (paused()) {
      stopTone();
      outputStatus.textContent = 'Playback paused. Choose a speaker to test.';
      outputStatus.dataset.paused = 'true';
    } else if (outputStatus.dataset.paused) {
      delete outputStatus.dataset.paused;
      outputStatus.textContent = '';
    }
    testOutput.disabled = paused() || !canPlay;
    const group = outputs.find(d => d.deviceId === pending.outputId)?.groupId;
    const matches = inputs.filter(d => d.deviceId !== 'communications' && d.groupId === group);
    const match = group && pending.outputChosen && !pending.inputChosen && !input.hidden && matches.length === 1 && matches[0];
    suggest.hidden = !match?.label || match.deviceId === pending.inputId;
    const suggestion = suggest.hidden ? '' : 'Use ' + match.label;
    if (suggest.textContent !== suggestion) suggest.textContent = suggestion;
    suggest.dataset.id = match?.deviceId || '';
    save.hidden = input.hidden && output.hidden && pick.hidden;
    showLive();
  }
  function route(name, select, note, action) {
    const row = node('div', '', 'join-route');
    const label = node('label', name);
    select.setAttribute('aria-label', name);
    label.append(select, note);
    row.append(label, action);
    return row;
  }
  const outputRow = route('Speaker', output, outputNote, testOutput);
  suggest.setAttribute('aria-live','polite');
  outputRow.append(pick);
  panel.append(warning, route('Microphone', input, inputNote, tester.toggle),
    tester.element, outputRow, outputStatus, suggest, save);
  if (bluetooth) tester.element.before(bluetooth);
  return { panel, render, showLive, focus: back =>
    (!tester.toggle.disabled ? tester.toggle : !testOutput.disabled ? testOutput : back).focus() };
}

function supportsInputSelection() {
  const md = navigator.mediaDevices;
  return !!md?.getUserMedia && (!md.getSupportedConstraints || !!md.getSupportedConstraints().deviceId);
}

// Replace `parent`'s children with `nodes` without detaching nodes that are
// already in place, so a playing <video> or a hovered control is never
// removed from the document merely to be re-inserted.
function reconcileChildren(parent, nodes) {
  const keep = new Set(nodes);
  for (const child of [...parent.childNodes]) if (!keep.has(child)) child.remove();
  let cursor = parent.firstChild;
  for (const el of nodes) {
    if (el === cursor) cursor = cursor.nextSibling;
    else parent.insertBefore(el, cursor);
  }
}

function detach(el) {
  el.pause();
  el.srcObject = null;
  el.remove();
}

export class RoomMedia {
  constructor(store, memberId, mount, onError = () => {}) {
    this.store = store;
    this.memberId = memberId;
    this.mount = mount;
    this.onError = onError;
    this.rooms = new Map();
    this.watching = new Map();
    this.nextLegSeq = 0;
    this.legTraces = new Map();
    this.voiceBar = node('div', '', 'media-call');
    this.stage = node('section', '', 'voice-stage');
    this.stage.setAttribute('aria-label', 'Voice room');
    this.stage.hidden = true;
    this.stageBody = node('div', '', 'voice-stage-grid');
    this.participants = node('div', '', 'voice-participants');
    // Touch (W5): a tile's actions show on a tap or a long press on it,
    // never over everyone's avatar at once; a tap elsewhere hides them.
    this.revealed = null;
    const touch = () => document.body.dataset.layout === 'phone' || matchMedia('(hover: none)').matches;
    const reveal = (card) => {
      this.revealed = card ? Number(card.dataset.memberId) : null;
      for (const c of this.participants.querySelectorAll('.voice-participant')) c.classList.toggle('show-actions', c === card);
    };
    this.participants.addEventListener('click', (e) => {
      if (!touch() || e.target.closest('button, a, input')) return;
      const card = e.target.closest('.voice-participant');
      if (!card?.querySelector('.person-actions')) return;
      reveal(card.classList.contains('show-actions') ? null : card);
    });
    this.participants.addEventListener('contextmenu', (e) => {
      const card = e.target.closest?.('.voice-participant');
      if (!card) return;
      // A pointer's right-click: the member's menu (profile, volume,
      // invite, moderation). Long press opens the same menu.
      if (card.dataset.memberId && this.onMemberMenu) {
        e.preventDefault();
        this.onMemberMenu(Number(card.dataset.memberId), card.querySelector('.person-actions button') || card, e);
        return;
      }
      if (!touch() || !card.querySelector('.person-actions')) return;
      e.preventDefault();
      reveal(card);
    });
    this.hideRevealed = (e) => {
      if (this.revealed != null && !e.target.closest?.('.voice-participant.show-actions')) reveal(null);
    };
    this.tiles = node('div', '', 'media-tiles');
    this.stageBody.append(this.tiles, this.participants);
    this.previewHeading = node('header', '', 'preview-heading');
    this.joinArea = node('div', '', 'join-area');
    this.callDock = node('div', '', 'call-dock');
    this.viewerBar = node('div', '', 'viewer-bar');
    this.stateBar = node('div', '', 'call-state');
    this.stage.append(this.previewHeading, this.stageBody, this.joinArea, this.stateBar, this.viewerBar, this.callDock);
    this.stage.tabIndex = -1;
    try { this.stageView = localStorage.getItem('noise.voice.layout') || 'grid'; } catch { this.stageView = 'grid'; }
    this.theater = false;
    this.outputId = '';
    this.outputs = node('div');
    this.userVolumesKey = 'noise.web.userVolumes.v1';
    this.userVolumes = new Map();
    this.previousVolumes = new Map();
    try {
      const saved = JSON.parse(localStorage.getItem(this.userVolumesKey) || '{}');
      for (const [id, pct] of Object.entries(saved)) {
        const numId = Number(id);
        if (Number.isInteger(numId) && Number.isInteger(pct) && pct >= 0 && pct <= 200)
          this.userVolumes.set(numId, pct);
      }
    } catch {}
    this.memberPipes = new Map();
    this.boostCtx = null;
    this.soundboardVolume = 1;
    this.chimesEnabled = true;
    this.speakingMembers = new Set();
    this.speakingHold = new SpeakingHold(() => this.applySpeakingClasses());
    this.speakingProbes = new Map(); // key -> { memberId, analyser, source, buf, audioEl? }
    this.speakingTimer = null;
    this.notice = node('p', '', 'media-notice');
    this.notice.setAttribute('role', 'status');
    // Connection and call state changes are announced here once each; the
    // visible state rows are not live regions (their numbers tick).
    this.announcer = node('p', '', 'sr-only voice-announcer');
    this.announcer.setAttribute('role', 'status');
    this.announcer.setAttribute('aria-live', 'polite');
    this.playButton = button('Enable playback', () => this.enablePlayback());
    this.playButton.hidden = true;
    this.blocked = new Set();
    this.privateTester = null;
    mount.replaceChildren(this.voiceBar, this.notice, this.announcer, this.playButton, this.stage, this.outputs);
    document.getElementById('voice-dock')?.replaceChildren(this.voiceBar);
    this.life = new AbortController();
    this.life.signal.addEventListener('abort', () => this.setGameOverlay(false), { once: true });
    // A visible WebView can stay behind a game. Track actual focus changes,
    // since some embedded browsers never report initial document focus.
    const refreshPreview = () => this.syncSenderPreview();
    const previewEvents = { signal: this.life.signal };
    window.addEventListener('blur', () => { this.previewBlurred = true; refreshPreview(); }, previewEvents);
    window.addEventListener('focus', () => { this.previewBlurred = false; refreshPreview(); }, previewEvents);
    // WebKit can interrupt the Web Audio graph while the RTC peer stays connected.
    const resumeMic = () => { if (!document.hidden) { this.resumeMic(); this.resumePlayback(); } };
    document.addEventListener('resume', resumeMic, previewEvents);
    window.addEventListener('pageshow', resumeMic, previewEvents);
    window.addEventListener('focus', resumeMic, previewEvents);
    document.addEventListener('visibilitychange', () => {
      resumeMic();
      for (const view of this.watching.values()) this.reportQuality?.frame?.(view, null);
      refreshPreview();
    }, previewEvents);
    document.addEventListener('fullscreenchange', refreshPreview, previewEvents);
    this.life.signal.addEventListener('abort', () => this.viewerStopObserver?.disconnect(), { once: true });
    this.life.signal.addEventListener('abort', () => this.drawSender(null), { once: true });
    document.addEventListener('pointerdown', this.hideRevealed, { capture: true, signal: this.life.signal });
    // The grid follows the stage's size: the window, the room's chat panel,
    // a layout change (fitGrid).
    if (globalThis.ResizeObserver) {
      let queued = 0;
      const observer = this.gridObserver = new ResizeObserver(() => { if (!queued) queued = requestAnimationFrame(() => { queued = 0; this.fitStage(); }); });
      observer.observe(this.stageBody);
      this.gridColumn = null;
      // The phone's chat column sizes the grid by its content: the window is its measure there.
      window.addEventListener('resize', () => { if (!queued) queued = requestAnimationFrame(() => { queued = 0; this.fitStage(); }); }, { signal: this.life.signal });
      this.life.signal.addEventListener('abort', () => { observer.disconnect(); cancelAnimationFrame(queued); });
    }
    window.addEventListener('pagehide', () => this.reset(), { signal: this.life.signal });
    window.addEventListener('noise:server-name', () => {
      if (this.call) this.refreshDockServer();
    }, { signal: this.life.signal });
    // Windows desktop shell (WebView2): global push-to-talk and hotkeys.
    // These events are only ever dispatched by the desktop bridge.
    this.desktopPttEnabled = false;
    this.desktopPttLabel = '';
    this.lastVoiceReport = '';
    // The page's event stream lost or found the host (app.mjs): a call
    // shows Reconnecting at once and rejoins when the host is back.
    // Browser offline events are consolidated through `handleOffline()` /
    // `handleOnlineValidated()` with the same 5 s grace period as ICE.
    this.hostDown = false;
    this.networkOffline = false;
    this.offlineGraceTimer = null;
    this.offlineGraceMs = DISCONNECT_GRACE_MS;
    this.interruptedCall = null;
    this.pendingMove = null;
    this.failedMove = null;
    this.pendingMoveTimer = null;
    this.pendingMoveTimeoutMs = 15000;
    window.addEventListener('noise:host-reachability', (e) => this.hostReachability(e.detail?.reachable !== false), { signal: this.life.signal });
    window.addEventListener('noise-desktop-ptt', (e) => this.desktopPtt(!!e.detail?.pressed), { signal: this.life.signal });
    window.addEventListener('noise-desktop-action', (e) => {
      const action = typeof e.detail === 'string' ? e.detail : e.detail?.action;
      // The page may have acted on this press already (app.mjs skip). A
      // key another open server's page handed on (`from: 'page'`) may also
      // reach this page through the app's hook: once per press.
      if (desktopDedupe.take(action, e.detail?.from === 'page' ? 'page' : 'desktop')) this.desktopAction(action);
    }, { signal: this.life.signal });
    // The app's push to talk key while Noise is in front, where its hook
    // does not see keys: the page reports the held key itself.
    this.desktopPttVk = 0;
    this.desktopPttByPage = false;
    const pageRelease = () => {
      if (!this.desktopPttByPage) return;
      this.desktopPttByPage = false;
      this.desktopPtt(false);
    };
    window.addEventListener('keydown', (e) => {
      if (!this.desktopPttEnabled || e.repeat || !isDesktopPttKey(this.desktopPttVk, e)) return;
      this.desktopPttByPage = true;
      this.desktopPtt(true);
    }, { capture: true, signal: this.life.signal });
    // The key's release always ends the hold, whichever side saw it go
    // down: a press the app's hook saw before Noise came to the front ends
    // here too. The app then reads the key again (`pttKeyDown`), so its
    // hook is not left thinking the key is held.
    window.addEventListener('keyup', (e) => {
      if (!this.desktopPttEnabled || !isDesktopPttKey(this.desktopPttVk, e)) return;
      // An Alt released alone would open the window menu.
      e.preventDefault();
      this.desktopPttByPage = false;
      if (this.call?.desktopPressed || !this.call) this.desktopPtt(false);
      window.__noiseDesktop?.pttKeyDown?.().catch(() => {});
    }, { capture: true, signal: this.life.signal });
    // Focus left Noise with the key still held: the app's hook sees its
    // release from now on, so the hold goes on. Only a key the app reads as
    // up (or an app without `pttKeyDown`) ends it here.
    window.addEventListener('blur', () => {
      if (!this.desktopPttByPage) return;
      const ask = window.__noiseDesktop?.pttKeyDown;
      if (!ask) { pageRelease(); return; }
      ask().then((down) => {
        if (down !== true) pageRelease();
        else this.desktopPttByPage = false;
      }, pageRelease);
    }, { signal: this.life.signal });
    // Noise for Mac: the call is on another open server, so the key held
    // here talks there.
    if (isMacApp()) {
      let held = '';
      const release = this.releaseVoiceKey = () => {
        if (!held) return;
        held = '';
        // A server list update can clear voiceElsewhere during the hold.
        window.noiseMac.request('voiceKey', { ptt: false }).catch(() => {});
      };
      this.life.signal.addEventListener('abort', release, { once: true });
      window.addEventListener('pagehide', release, { signal: this.life.signal });
      window.addEventListener('keydown', (e) => {
        if (this.call || e.repeat || composing(e) || macOwnsKey(e) || !shortcutMatches('ptt', e) || !inAppKey(e)) return;
        const code = e.code || e.key;
        if (held && held !== code) return;
        // A menu or the host deadline can end a hold and swallow key-up.
        // Only a new physical press can replace it.
        if (held) release();
        if (!sendVoiceKey({ ptt: true })) return;
        e.preventDefault();
        held = code;
      }, { signal: this.life.signal });
      window.addEventListener('keyup', (e) => { if ((e.code || e.key) === held) release(); }, { signal: this.life.signal });
      window.addEventListener('blur', release, { signal: this.life.signal });
      // An app menu that opens takes the key up with it; the app says so.
      window.addEventListener('noise-mac', ({ detail }) => { if (detail?.type === 'ptt' && !detail.pttId && !detail.pressed) release(); }, { signal: this.life.signal });
      document.addEventListener('visibilitychange', () => { if (document.hidden) release(); }, { signal: this.life.signal });
    }
    store.cancel.signal.addEventListener('abort', () => this.close(), { signal: this.life.signal });
    this.watchFocus();
  }

  // When a rebuild removes the focused control (a banner action, the dock,
  // a replaced row), focus moves to the nearest surviving control instead
  // of falling to the page (rescueFocus).
  watchFocus() {
    const { signal } = this.life;
    const inside = el => this.stage.contains(el) || this.voiceBar.contains(el);
    this.lastFocus = null;
    document.addEventListener('focusin', e => { this.lastFocus = inside(e.target) ? e.target : null; }, { signal });
    document.addEventListener('focusout', e => {
      const el = e.target;
      if (el !== this.lastFocus) return;
      // Focus moved to nothing while the control stays: the person's choice.
      queueMicrotask(() => { if (this.lastFocus === el && el.isConnected && document.activeElement !== el) this.lastFocus = null; });
    }, { signal });
    const observer = new MutationObserver(() => {
      const lost = this.lastFocus;
      if (!lost || lost.isConnected) return;
      this.lastFocus = null;
      const now = document.activeElement;
      if (now && now !== document.body && now.isConnected) return;
      this.rescueFocus(lost);
    });
    for (const root of [this.stage, this.voiceBar]) observer.observe(root, { childList: true, subtree: true });
    signal.addEventListener('abort', () => observer.disconnect());
  }

  // Focuses the first candidate that is attached, visible and enabled.
  focusFirst(candidates) {
    for (const el of candidates) {
      if (!el?.isConnected || el.disabled || !el.checkVisibility()) continue;
      el.focus({preventScroll:true});
      if (document.activeElement === el) return el;
    }
    return null;
  }

  // The surviving control closest to the one that went away: its own
  // replacement, the call's state actions or main control, the picture,
  // the viewer bar, the join prompt, a Watch, then the stage itself.
  rescueFocus(lost = null) {
    const all = sel => [this.stage, this.voiceBar].flatMap(root => [...root.querySelectorAll(sel)]);
    const action = lost?.dataset?.action, streamAction = lost?.dataset?.streamAction;
    const onCall = this.call && this.call.channel === this.selectedRoom;
    return this.focusFirst([
      ...(action ? all('[data-action="' + action + '"]') : []),
      ...(streamAction ? all('[data-stream-action="' + streamAction + '"]') : []),
      ...(onCall ? all('.call-state button') : []),
      ...(onCall ? all('.dockbar [data-action=dock-mute]') : []),
      ...all('.stream-ended button'),
      ...all('.media-tiles > .media-tile:not(.stream-ended)'),
      ...all('.viewer-bar button'),
      ...all('.join-prompt [aria-checked=true], [data-action=show-join]'),
      ...all('.tile-watch'),
      ...(this.call ? all('.dockbar [data-action=dock-mute], [data-action=mute-mic]') : []),
      this.stage,
    ]);
  }

  announce(text) {
    if (!text || text === this.lastAnnounced) return;
    this.lastAnnounced = text;
    this.announcer.textContent = text;
  }

  report(error, channel) {
    this.notice.classList.remove('is-announcement');
    if (this.life.signal.aborted) return;
    if (['forbidden', 'not_found'].includes(error.message)) this.removeRoom(channel);
    if (['unauthenticated', 'member_removed', 'server_identity_changed'].includes(error.message)) {
      this.reset();
      this.onError(error);
      return;
    }
    this.notice.textContent = mediaError(error);
  }

  // Enable playback: inside the tap, since WebKit resumes a held context
  // only from a gesture.
  // `only`: one output (a stream's Click for sound), else every blocked one.
  enablePlayback(only = null) {
    const ctx = this.boostCtx;
    if (ctx && ctx.state !== 'running' && ctx.state !== 'closed')
      ctx.resume().then(() => this.paintBoostState(ctx), () => this.paintBoostState(ctx));
    for (const media of only ? [only] : [...this.blocked]) this.play(media);
  }

  play(media) {
    if (this.outputPaused && media.tagName === 'AUDIO' && media.dataset.sinkOnly !== 'true') return;
    const stream = media.srcObject;
    if (!stream) return;
    media.play().then(() => {
      if (media.srcObject !== stream) return;
      // Playing a held receive context's output is still silence: the
      // element stays blocked (Enable playback) until the context runs.
      const ctx = this.memberPipes?.get(media)?.ctx;
      if (ctx && ctx.state !== 'running' && ctx.state !== 'closed') this.blocked.add(media);
      else this.blocked.delete(media);
      this.paintBlocked();
    }).catch((err) => {
      if (media.srcObject !== stream || err.name === 'AbortError') return;
      this.blocked.add(media);
      this.paintBlocked();
    });
  }

  // Playback the browser held back (autoplay): a stream's own sound offers
  // Click for sound on its picture (paintSpeaker); the rest, Enable playback.
  paintBlocked() {
    this.playButton.hidden = ![...this.blocked].some((m) => m.dataset.source !== 'game');
    if (this.game) this.paintSpeaker(this.game.view);
  }

  initDeviceProfiles() {
    if (this.profiles) return;
    if (!this.canRouteOutput()) this.outputId = '';
    this.profiles = new DeviceProfiles(this);
    this.profiles.start();
    this.life.signal.addEventListener('abort', () => {
      for (const kind of ['setup','saved','output']) this.clearDeviceNotice(kind);
    }, {once:true});
  }

  canRouteOutput() { return !!HTMLMediaElement.prototype.setSinkId; }
  chooseDevice(output) {
    if (this.call && this.openDevicePicker && !document.getElementById('settings-editor')?.open)
      this.openDevicePicker(this.call, output);
    else this.openVoiceSettings?.(output);
  }
  placeDeviceNotices() {
    if (!this.deviceNotices?.size) return;
    // Settings is modal. Keep recovery and Undo in the active focus scope.
    const host = document.querySelector('#settings-editor[open]') || document.body;
    if (host === document.body) {
      for (const box of this.deviceNotices.values()) appendToast(box);
      return;
    }
    const stack = host.querySelector(':scope > .stream-toast-stack') || node('div', '', 'stream-toast-stack');
    if (!stack.isConnected) host.append(stack);
    for (const box of this.deviceNotices.values()) if (box.parentElement !== stack) stack.append(box);
  }
  clearDeviceNotice(kind) {
    const box = this.deviceNotices?.get(kind);
    if (box?.contains(document.activeElement)) {
      const target = document.querySelector('#settings-editor[open] #audio-output') || document.getElementById('me-mute');
      if (target?.checkVisibility()) target.focus({preventScroll:true});
    }
    box?.remove();
    this.deviceNotices?.delete(kind);
  }
  deviceNotice(kind, title, detail, actions, persistent = false) {
    if (this.life.signal.aborted) return;
    this.deviceNotices ??= new Map();
    const invoke = async fn => {
      if (!box.isConnected || box.hasAttribute('aria-busy')) return;
      box.setAttribute('aria-busy','true');
      try {
        await fn();
        if (!persistent && this.deviceNotices.get(kind) === box) this.clearDeviceNotice(kind);
      } catch {
        box.querySelector('small').textContent = 'Couldn’t apply this change. Check Voice & video.';
      } finally { box.removeAttribute('aria-busy'); }
    };
    const [[label, first], ...more] = actions;
    const box = toast('device-' + kind, title, detail, label, () => invoke(first), {persistent:true});
    this.deviceNotices.set(kind, box);
    this.placeDeviceNotices();
    box.querySelector('div').setAttribute('role','status');
    for (const [text, fn] of more) box.append(button(text, () => invoke(fn)));
    if (!persistent) {
      const expire = () => {
        if (box.contains(document.activeElement)) {
          box.addEventListener('focusout', () => queueMicrotask(expire), {once:true});
        } else if (this.deviceNotices.get(kind) === box) this.clearDeviceNotice(kind);
      };
      setTimeout(expire, 12000);
    }
  }
  pauseOutput() {
    this.privateTester?.pausePlayback();
    this.outputPaused = true;
    this.macCall?.report();
    if (this.tray) this.reportDesktopVoice();
    for (const el of this.outputs.querySelectorAll('audio:not([data-sink-only="true"])')) {
      el.muted = true;
      el.pause();
    }
  }

  async setOutput(id, {remember = true, verify} = {}) {
    this.privateTester?.pausePlayback();
    const gen = this.outputGen = (this.outputGen || 0) + 1;
    await document.createElement('audio').setSinkId(id);
    if (verify && !await verify()) return false;
    if (this.outputGen !== gen || this.life?.signal?.aborted) return false;
    const previous = this.outputId;
    if (!verify) this.outputId = id;
    const audio = Array.from(this.outputs.querySelectorAll('audio:not([data-sink-only="true"])'));
    const changes = await Promise.allSettled(audio.map((el) => el.setSinkId(id)));
    if (this.outputGen !== gen || this.life?.signal?.aborted) return false;
    const failure = changes.find((change) => change.status === 'rejected');
    const stale = verify && !await verify().catch(() => false);
    if (this.outputGen !== gen || this.life?.signal?.aborted) return false;
    if (failure || stale) {
      this.outputId = previous;
      await Promise.allSettled(Array.from(this.outputs.querySelectorAll('audio:not([data-sink-only="true"])'), (el) => el.setSinkId(previous)));
      if (failure) throw failure.reason;
      return false;
    }
    this.outputId = id;
    this.outputPaused = false;
    for (const el of this.outputs.querySelectorAll('audio:not([data-sink-only="true"])')) {
      el.muted = !!this.deafened;
      if (el.isConnected !== false && el.srcObject && el.paused && el.sinkId === id) this.play(el);
    }
    if(this.call?.outputField)this.call.outputField.value=id;
    if (remember) {
      if (this.call) this.call.joinOutputId = null;
      this.rememberVoice('outputId',id);
    }
    this.profiles?.routed(previous, remember);
    this.macCall?.report();
    if (this.tray) this.reportDesktopVoice();
    return true;
  }

  getUserVolume(memberId) {
    const value = this.userVolumes.get(Number(memberId));
    return Number.isInteger(value) ? value : 100;
  }

  toggleUserMute(id) {
    const next = this.getUserVolume(id) ? 0 : this.previousVolumes.get(id) || 100;
    this.setUserVolume(id, next);
    return next;
  }

  setUserVolume(memberId, percent) {
    const id = Number(memberId);
    if (!Number.isInteger(id)) return;
    const pct = Math.max(0, Math.min(200, Math.round(Number(percent) || 0)));
    const previous = this.getUserVolume(id);
    if (!pct && previous) this.previousVolumes?.set(id, previous);
    if (pct === 100) this.userVolumes.delete(id);
    else this.userVolumes.set(id, pct);
    try {
      localStorage.setItem(this.userVolumesKey, JSON.stringify(Object.fromEntries(this.userVolumes)));
    } catch {}
    this.applyMemberAudioVolumes();
    this.call?.mixer?.people();
    this.drawStage();
    this.onStateChange?.();
  }

  effectiveVoiceGain(memberId) {
    const master = this.voiceVolume ?? 1;
    const user = this.getUserVolume(memberId) / 100;
    return Math.max(0, Math.min(2, master * user));
  }

  applyMemberAudioVolumes() {
    for (const audio of this.outputs.querySelectorAll('audio')) {
      if (audio.dataset.sinkOnly === 'true') {
        audio.muted = true;
        continue;
      }
      if (audio.dataset.source === 'game') {
        this.applyGain(audio, this.memberPipes.get(audio), this.duckedGameVolume());
        continue;
      }
      if (audio.dataset.source === 'soundboard') {
        this.applyGain(audio, this.memberPipes.get(audio), Math.max(0, Math.min(2, this.soundboardVolume ?? 1)));
        continue;
      }
      const memberId = Number(audio.dataset.memberId);
      this.applyGain(audio, this.memberPipes.get(audio), Number.isInteger(memberId) ? this.effectiveVoiceGain(memberId) : (this.voiceVolume ?? 1));
    }
  }

  // One output's gain: through its boost pipe when it has one, a new boost
  // above 100 %, else the element's volume. True when it starts a boost.
  applyGain(audio, pipe, gain) {
    if (pipe?.gainNode && pipe.ctx?.state !== 'closed') {
      audio.volume = 1;
      pipe.gainNode.gain.setTargetAtTime(gain, pipe.ctx.currentTime, 0.01);
    } else if ((gain > 1 || (gain !== 1 && this.volumeFixed())) && pipe?.rawTrack && (globalThis.AudioContext || globalThis.webkitAudioContext)) {
      this.enableAudioBoost(audio, pipe, gain);
      return true;
    } else {
      audio.volume = Math.max(0, Math.min(1, gain));
    }
    return false;
  }

  volumeFixed() {
    return this.elementVolumeFixed ??= elementVolumeFixed();
  }

  // The shared receive context. A held context (autoplay, or WebKit's
  // interruption by a phone call, Siri or the lock screen) is silent:
  // its outputs count as blocked until it runs again.
  receiveContext() {
    const Ctx = globalThis.AudioContext || globalThis.webkitAudioContext;
    if (!this.boostCtx || this.boostCtx.state === 'closed') this.boostCtx = new Ctx();
    const ctx = this.boostCtx;
    if (!ctx.noiseWatched && ctx.addEventListener) {
      ctx.noiseWatched = true;
      ctx.addEventListener('statechange', () => this.paintBoostState(ctx));
    }
    return ctx;
  }

  paintBoostState(ctx = this.boostCtx) {
    if (!ctx || ctx !== this.boostCtx || !this.memberPipes) return;
    const held = ctx.state !== 'running' && ctx.state !== 'closed';
    let changed = false;
    for (const [audio, pipe] of this.memberPipes) {
      if (pipe.ctx !== ctx) continue;
      if (held && !this.blocked.has(audio)) { this.blocked.add(audio); changed = true; }
      else if (!held && this.blocked.has(audio) && !audio.paused) { this.blocked.delete(audio); changed = true; }
    }
    if (changed) this.paintBlocked();
  }

  // Back from the background or an interruption: the receive context runs
  // again and outputs WebKit paused play again. Capture is never touched.
  resumePlayback() {
    if (document.hidden || this.life?.signal?.aborted) return;
    const ctx = this.boostCtx;
    if (ctx && (ctx.state === 'suspended' || ctx.state === 'interrupted'))
      ctx.resume().then(() => this.paintBoostState(ctx), () => this.paintBoostState(ctx));
    // A lifecycle listener: never let this stop the others that follow.
    try {
      for (const el of this.outputs.querySelectorAll('audio'))
        if (el.srcObject && el.paused && !this.blocked.has(el)) this.play(el);
    } catch {}
  }

  syncAudioSession(type = audioSessionType(this.call)) {
    const session = globalThis.navigator?.audioSession;
    if (!session || !('type' in session)) return;
    try { if (session.type !== type) session.type = type; } catch {}
  }

  enableAudioBoost(audio, pipe, gain) {
    try {
      const ctx = this.receiveContext();
      const rawStream = new MediaStream([pipe.rawTrack]);
      // Chrome requires remote WebRTC tracks to stay attached to a muted <audio> sink for Web Audio to pull samples.
      const sink = node('audio');
      sink.muted = true;
      sink.dataset.sinkOnly = 'true';
      sink.srcObject = rawStream;
      this.outputs.append(sink);
      sink.play().catch(() => {});
      const source = ctx.createMediaStreamSource(rawStream);
      const gainNode = ctx.createGain();
      gainNode.gain.value = gain;
      // A limiter just under full scale: up to 200 % without hard clipping.
      const limiter = ctx.createDynamicsCompressor();
      limiter.threshold.value = -1;
      limiter.knee.value = 0;
      limiter.ratio.value = 20;
      limiter.attack.value = 0.002;
      limiter.release.value = 0.1;
      const dest = ctx.createMediaStreamDestination();
      source.connect(gainNode).connect(limiter).connect(dest);
      ctx.resume().then(() => this.paintBoostState(ctx), () => this.paintBoostState(ctx));
      pipe.ctx = ctx;
      pipe.sink = sink;
      pipe.source = source;
      pipe.gainNode = gainNode;
      pipe.limiter = limiter;
      audio.volume = 1;
      audio.srcObject = dest.stream;
      this.playRouted(audio);
    } catch {
      audio.volume = 1;
    }
  }

  cleanupAudioPipe(audio) {
    const pipe = this.memberPipes.get(audio);
    if (!pipe) return;
    this.memberPipes.delete(audio);
    try { pipe.source?.disconnect(); } catch {}
    try { pipe.gainNode?.disconnect(); } catch {}
    try { pipe.limiter?.disconnect(); } catch {}
    if (pipe.sink) detach(pipe.sink);
  }

  setVolumes({ voiceVolume, gameVolume, soundboardVolume, chimes }) {
    this.voiceVolume = voiceVolume / 100;
    this.gameVolume = gameVolume / 100;
    if (Number.isFinite(soundboardVolume)) this.soundboardVolume = Math.max(0, Math.min(2, soundboardVolume / 100));
    if (typeof chimes === 'boolean') this.chimesEnabled = chimes;
    this.applyMemberAudioVolumes();
    const pct = Math.round((this.gameVolume ?? 1) * 100);
    for (const view of this.watching.values()) {
      if (view.volume != null) continue;
      if (view.volSlider) {
        view.volSlider.value = String(pct);
        view.volSlider.setAttribute('aria-valuetext', pct + '%');
        syncRangeFill(view.volSlider);
      }
      if (view.volReadout) view.volReadout.textContent = pct + '%';
    }
    this.call?.mixer?.levels();
  }

  ensureSpeakingMonitor() {
    if (this.speakingTimer || this.life.signal.aborted) return;
    this.speakingTimer = setInterval(() => {
      if (!this.call) { this.stopSpeakingMonitor(); return; }
      const next = new Set();
      let remoteSpeech = false;
      for (const probe of this.speakingProbes.values()) {
        if (probe.memberId === this.memberId) {
          if (this.deafened || this.call.muted || this.call.listening || !this.call.sendTrack?.enabled) {
            continue;
          }
        }
        try {
          probe.analyser.getFloatTimeDomainData(probe.buf);
          let sum = 0;
          for (let i = 0; i < probe.buf.length; i++) sum += probe.buf[i] * probe.buf[i];
          const rms = Math.sqrt(sum / probe.buf.length);
          // Level hysteresis: speech starts above 0.015 RMS and goes on down to 0.009.
          if (rms > (this.speakingMembers.has(probe.memberId) ? 0.009 : 0.015)) {
            next.add(probe.memberId);
            if (probe.memberId !== this.memberId && this.call.connected && !this.deafened &&
                probe.track.enabled && !probe.track.muted && probe.track.readyState === 'live' &&
                this.effectiveVoiceGain(probe.memberId) > 0) remoteSpeech = true;
          }
        } catch {}
      }
      this.setRemoteSpeech(remoteSpeech);
      this.duckStream(remoteSpeech);
      let changed = next.size !== this.speakingMembers.size;
      if (!changed) {
        for (const id of next) if (!this.speakingMembers.has(id)) { changed = true; break; }
      }
      if (changed) {
        this.speakingMembers = next;
        this.applySpeakingClasses();
      }
    }, 100);
  }

  setRemoteSpeech(active) {
    if (!this.duckingAvailable || !window.__noiseDesktop?.setRemoteSpeech || this.remoteSpeech === active) return;
    this.remoteSpeech = active;
    window.__noiseDesktop.setRemoteSpeech(active);
  }

  // Lower stream audio while people talk (Settings › Voice & video, rc.8;
  // Off by default): the stream's sound at its own volume, less the chosen
  // share while someone else in the call speaks and for 600 ms after.
  duckStream(speech) {
    const now = performance.now();
    if (speech) this.speechAt = now;
    const ducked = !!this.call && now - (this.speechAt ?? -Infinity) < 600;
    if (this.streamDucked === ducked) return;
    this.streamDucked = ducked;
    this.setGameVolume(this.duckedGameVolume());
  }
  // Stream audio's volume: the element's own, or where that is fixed
  // (iPhone, iPad) the same gain path as voice.
  setGameVolume(value) {
    const audio = this.game?.audio;
    if (audio) this.applyGain(audio, this.memberPipes.get(audio), value);
    this.call?.mixer?.stream();
  }
  duckedGameVolume(view = this.game?.view) {
    const base = view?.volume ?? this.gameVolume ?? 1;
    const duck = Number(this.preferences?.streamDuck) || 0;
    return this.streamDucked && duck > 0 ? base * (1 - duck / 100) : base;
  }
  setStreamDuck(level) {
    this.rememberVoice('streamDuck', level);
    this.setGameVolume(this.duckedGameVolume());
  }

  stopSpeakingMonitor() {
    this.setRemoteSpeech(false);
    this.speechAt = null;
    this.duckStream(false);
    if (this.speakingTimer) {
      clearInterval(this.speakingTimer);
      this.speakingTimer = null;
    }
    for (const probe of this.speakingProbes.values()) {
      try { probe.source?.disconnect(); } catch {}
      try { probe.analyser?.disconnect(); } catch {}
    }
    this.speakingProbes.clear();
    this.speakingHold.clear();
    if (this.speakingMembers.size) {
      this.speakingMembers.clear();
      this.applySpeakingClasses();
    }
  }

  attachSpeakingProbe(key, memberId, track) {
    this.detachSpeakingProbe(key);
    const Ctx = globalThis.AudioContext || globalThis.webkitAudioContext;
    if (!Ctx || !track) return;
    try {
      const ctx = this.receiveContext();
      if (ctx.state === 'suspended') ctx.resume().catch(() => {});
      const source = ctx.createMediaStreamSource(new MediaStream([track]));
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 256;
      source.connect(analyser);
      this.speakingProbes.set(key, { memberId, track, source, analyser, buf: new Float32Array(analyser.fftSize) });
      this.ensureSpeakingMonitor();
    } catch {}
  }

  detachSpeakingProbe(key) {
    const probe = this.speakingProbes.get(key);
    if (!probe) return;
    this.speakingProbes.delete(key);
    try { probe.source?.disconnect(); } catch {}
    try { probe.analyser?.disconnect(); } catch {}
  }

  // Mute is reported for this occupancy only (Host contract v2): the
  // occupancy id from presence and this page's presence client id, so a late
  // write from before a leave and rejoin is refused.
  async publishMuteState() {
    const call = this.call;
    const preview = call && this.rooms.get(call.channel)?.preview;
    if (this.networkOffline || !call?.connected || call.sendingMute || !preview) return;
    const occupancy = preview.members?.find(m => m.member_id === this.memberId)?.occupancy;
    const client = this.clientId?.();
    if (!Number.isSafeInteger(occupancy) || !client) return;
    const muted = !!(call.muted || call.listening || this.deafened);
    if (call.publishedMute === muted && call.publishedOccupancy === occupancy) return;
    call.sendingMute = true;
    try {
      await this.store.host('voice_preview', {op:'set_muted', channel:call.channel, muted, occupancy, client_id:client});
      if (this.call !== call) return;
      call.publishedMute = muted;
      call.publishedOccupancy = occupancy;
    } catch {
      // Not yet this occupancy (the lease races the first write): the next
      // presence refresh tries again.
      return;
    } finally { call.sendingMute = false; }
    if (this.call === call && !this.networkOffline) this.publishMuteState();
  }

  // Every view of a member's speaking (stage and preview tiles, the room's
  // rows in the sidebar, the members list, the phone's people row) shows one
  // held state: the member's raw state is this page's own probe or the host's
  // preview in any of those views, through the hangover (SpeakingHold).
  speakingShown(id, raw) { return this.speakingHold.shown(id, !!raw); }
  // The elements that show a member's speaking are listed again only after
  // the lists holding them changed (rc.3 PERF-05: no document-wide query on
  // every speaking change), and a class is written only when it changes.
  speakingElements() {
    if (!this.speakingWatch && typeof MutationObserver === 'function') {
      this.speakingWatch = new MutationObserver(() => { this.speakingEls = null; });
      this.life?.signal?.addEventListener('abort', () => this.speakingWatch.disconnect());
    }
    // The stage (it moves into the chat column and back: watched where it
    // is, its own subtree), the sidebar's rooms and the members list.
    const roots = [this.stage, document.getElementById('channels'), document.getElementById('online-members')].filter(Boolean);
    if (this.speakingWatch && roots.some((r) => !this.speakingRoots?.includes(r))) {
      this.speakingWatch.disconnect();
      this.speakingRoots = roots;
      for (const r of roots) this.speakingWatch.observe(r, { childList: true, subtree: true, attributes: true, attributeFilter: ['data-member-id'] });
      this.speakingEls = null;
    }
    if (!this.speakingEls || !this.speakingWatch || this.speakingEls.some((el) => !el.isConnected))
      this.speakingEls = [...document.querySelectorAll('.voice-participant[data-member-id], #channels .room-member[data-member-id], #online-members .member[data-member-id]')];
    return this.speakingEls;
  }
  applySpeakingClasses() {
    this.call?.mixer?.speaking();
    this.macCall?.report();
    const active = this.speakingMembers;
    const els = this.speakingElements();
    const raw = new Map();
    for (const el of els) {
      const id = Number(el.dataset.memberId);
      raw.set(id, raw.get(id) || active.has(id) || el.dataset.previewSpeaking === 'true');
    }
    for (const id of active) if (!raw.has(id)) raw.set(id, true);
    const shown = new Map([...raw].map(([id, on]) => [id, this.speakingShown(id, on)]));
    for (const el of els) {
      const on = !!shown.get(Number(el.dataset.memberId));
      if (el.classList.contains('is-speaking') !== on) {
        el.classList.toggle('is-speaking', on);
        const open = el.querySelector('.occupant-open[data-name]');
        if (open && !el.dataset.micState) open.setAttribute('aria-label', open.dataset.name + (on ? ', speaking' : '') + ', open profile');
      }
    }
    this.updateGameOverlay?.();
  }

  // What the browser should do to the microphone before Noise sees it
  // (Settings › Voice & video: Noise suppression, Automatic gain control).
  // Strong runs our local neural AudioWorklet (FastEnhancer Tiny) instead of
  // WebRTC noiseSuppression to avoid double-suppression artifacts, falling back
  // to WebRTC noiseSuppression + expander if AudioWorklet/WASM is unavailable.
  processing(p = this.preferences || {}) {
    const ns = p.ns ?? 'standard';
    const neural = ns === 'strong' && voiceNsSupported();
    return {
      noiseSuppression: ns === 'standard' || (ns === 'strong' && !neural),
      autoGainControl: p.agc !== false,
      neural,
    };
  }
  micConstraints(p = this.preferences || {}) {
    const proc = this.processing(p);
    return { noiseSuppression: !!proc.noiseSuppression, autoGainControl: !!proc.autoGainControl };
  }
  currentInputId() { return this.call?.inputId ?? this.call?.mic?.value ?? this.preferences?.inputId ?? ''; }
  currentEcho() { return this.call?.echo?.checked ?? this.preferences?.echo ?? false; }
  currentGain() { return this.call?.gain ?? (this.preferences?.micGain ?? 100) / 100; }
  rememberVoice(key,value) {
    if (this.preferences) this.preferences[key] = value;
    return this.onVoiceChange?.() !== false;
  }
  setTransmit(mode) {
    const call=this.call;
    if (call) {
      call.mode=mode;
      this.setSpeaking(call,false);
      if (call.hold) call.hold.hidden=!this.isPtt(call);
      if (call.modeField) call.modeField.value=mode;
    }
    this.rememberVoice('transmit', mode);
    call?.refreshSensitivity?.();
  }
  // Noise suppression Off / Standard / Strong. Standard is the browser's own
  // WebRTC suppressor; Strong runs the local FastEnhancer Tiny WASM AudioWorklet
  // (with high-pass + expander fallback if AudioWorklet/WASM is unavailable).
  // All three apply to a live call at once.
  setNoise(level) { return this.applyMicPreference('ns', level); }
  setAgc(enabled) { return this.applyMicPreference('agc', !!enabled); }
  async applySetup(setup) {
    const call = this.call;
    const gen = this.outputGen;
    for (const key of ['echo','ns','agc']) {
      if (this.life.signal.aborted || gen !== this.outputGen) return;
      if (this.preferences[key] !== setup[key]) await this.applyMicPreference(key, setup[key], false);
    }
    if (this.life.signal.aborted || gen !== this.outputGen) return;
    if (call && call === this.call && call.listening && !call.activation && !call.busy) {
      call.inputId = call.mic.value = setup.inputId;
      if (call.inputField) call.inputField.value = setup.inputId;
    }
    this.rememberVoice('inputId',setup.inputId);
  }
  applyMicPreference(key, value, deliberate = true) {
    const call = this.call;
    const id = this.outputId;
    const apply = async () => {
      if (this.call !== call) return;
      call?.popoverTester?.stop();
      const previous = this.preferences?.[key];
      const updateTrack = async setting => {
        const next = { ...this.preferences, [key]:setting };
        await call?.stream?.getAudioTracks()[0]?.applyConstraints({
          echoCancellation: !!next.echo, ...this.micConstraints(next),
        });
        if (call?.echo) call.echo.checked = !!next.echo;
        if (call?.echoField) call.echoField.checked = !!next.echo;
      };
      await updateTrack(value);
      if (this.call !== call) return;
      try {
        const saved = this.rememberVoice(key, value);
        if (!saved && deliberate) throw new Error('Couldn’t save microphone settings.');
        await this.shapeVoice(call);
        if (deliberate && previous !== value) this.profiles?.edited(id, key, value, previous);
      } catch (error) {
        this.rememberVoice(key, previous);
        if (this.call === call) {
          await updateTrack(previous);
          await this.shapeVoice(call);
        }
        throw error;
      }
    };
    const pending = (this.micPreferenceWrite || Promise.resolve()).then(apply);
    this.micPreferenceWrite = pending.catch(() => {});
    return pending;
  }
  // Sensitivity: Auto follows the room's noise floor; Manual keeps the
  // threshold the person set. The loop reads both from the preferences.
  setSensitivity(mode, threshold) {
    if (mode) this.rememberVoice('sens', mode === 'manual' ? 'manual' : 'auto');
    if (Number.isFinite(threshold)) this.rememberVoice('threshold', Math.max(-60, Math.min(0, Math.round(threshold))));
  }
  // Voice quality caps the microphone's Opus bitrate. It applies to a call
  // in progress and to the next one.
  setQuality(quality) {
    this.rememberVoice('quality', quality);
    const sender = this.call?.publisher?.audioSender?.();
    if (sender) applyAudioBitrate(sender, voiceBitrate(quality)).catch(() => {});
  }
  // The microphone's level in dB (full scale = 0) and the gate's threshold,
  // while a call has the microphone open; null otherwise.
  micLevel() {
    const call = this.call;
    if (!call?.levelNode || call.listening || !Number.isFinite(call.levelDb)) return null;
    return { db: call.levelDb, threshold: call.thresholdDb, open: !!call.gateOpen };
  }
  async shapeVoice(call) {
    if (!call?.hpNode || !call?.transmit || call.transmit.state === 'closed') return;
    const wantStrong = (this.preferences?.ns ?? 'standard') === 'strong';
    if (wantStrong && voiceNsSupported() && call.transmit.sampleRate === 48000) {
      if (call.nsNode) {
        call.nsNode.setBypass(false);
        call.nsActive = true;
        call.hpNode.frequency.setTargetAtTime(10, call.transmit.currentTime, 0.02);
        return;
      }
      if (!call.nsPending) {
        const ctx = call.transmit;
        const pending = createVoiceNsNode(ctx, { enabled: true }).then((handle) => {
          if (call.nsPending === pending) call.nsPending = null;
          if (this.call !== call || call.transmit !== ctx || !call.hpNode || ctx.state === 'closed') {
            handle.destroy();
            return;
          }
          call.nsNode = handle;
          call.hpNode.disconnect();
          call.hpNode.connect(handle.node);
          handle.node.connect(call.levelNode);
          handle.node.connect(call.expandNode);
          const stillStrong = (this.preferences?.ns ?? 'standard') === 'strong';
          handle.setBypass(!stillStrong);
          call.nsActive = stillStrong;
          call.hpNode.frequency.setTargetAtTime(10, ctx.currentTime, 0.02);
        }).catch(() => {
          if (call.nsPending === pending) call.nsPending = null;
          if (this.call !== call || call.transmit !== ctx || !call.hpNode || ctx.state === 'closed') return;
          call.nsActive = false;
          if ((this.preferences?.ns ?? 'standard') === 'strong') {
            call.stream?.getAudioTracks()[0]?.applyConstraints({
              echoCancellation: !!this.preferences?.echo,
              noiseSuppression: true,
              autoGainControl: this.preferences?.agc !== false,
            }).catch(() => {});
            call.hpNode.frequency.setTargetAtTime(110, ctx.currentTime, 0.02);
          }
        });
        call.nsPending = pending;
      }
      await call.nsPending;
      return;
    }
    call.nsActive = false;
    call.nsNode?.setBypass(true);
    call.hpNode.frequency.setTargetAtTime(wantStrong ? 110 : 10, call.transmit.currentTime, 0.02);
  }
  vadActive(call) { return call.mode === 'vad' && !this.desktopPttEnabled; }
  // One tick reads the level after gain, filter and suppression. It drives
  // the voice-activity gate (open at once, closed after a 300 ms hangover)
  // and Strong's expander, and it gives Settings its meter. The tick comes
  // from the audio thread (createGateClock), which a hidden tab leaves alone;
  // a timer stands in until that is up, or where AudioWorklet is missing.
  startGate(call) {
    if (call.gateTimer) clearInterval(call.gateTimer);
    call.gateClock?.stop();
    call.gateClock = null;
    const samples = new Float32Array(call.levelNode.fftSize);
    const noise = new NoiseFloor();
    let holdUntil = 0, quietSince = 0, last = performance.now(), gateGain = NaN, expandGain = NaN;
    call.gateOpen = true;
    const stop = () => {
      clearInterval(call.gateTimer);
      call.gateTimer = 0;
      call.gateClock?.stop();
      call.gateClock = null;
    };
    const tick = () => {
      const ctx = call.transmit;
      if (this.call !== call || !call.levelNode || !ctx || ctx.state === 'closed') { stop(); return; }
      call.levelNode.getFloatTimeDomainData(samples);
      let sum = 0;
      for (let i = 0; i < samples.length; i++) sum += samples[i] * samples[i];
      const rms = Math.sqrt(sum / samples.length);
      const db = rms > 1e-5 ? 20 * Math.log10(rms) : -100;
      call.levelDb = db;
      const now = performance.now();
      const dt = now - last;
      last = now;
      const floor = noise.push(db, dt);
      const p = this.preferences || {};
      const threshold = (p.sens ?? 'auto') === 'manual'
        ? Math.max(-60, Math.min(0, Number.isFinite(p.threshold) ? p.threshold : -40))
        : noise.threshold();
      call.thresholdDb = threshold;
      // A timer held back by a hidden tab leaves the gate open rather than chopping speech.
      const stalled = dt > 400;
      const wantsOpen = !this.vadActive(call) || threshold <= -60 || db >= threshold || stalled;
      if (wantsOpen) holdUntil = now + 300;
      call.gateOpen = wantsOpen || now < holdUntil;
      const t = ctx.currentTime;
      // A gain is scheduled when it changes, not on every tick.
      const gate = call.gateOpen ? 1 : 0;
      if (gate !== gateGain) {
        gateGain = gate;
        call.gateNode.gain.setTargetAtTime(gate, t, gate ? 0.008 : 0.04);
      }
      // Strong fallback: when the neural suppressor isn't active, expand below
      // the room's floor plus a margin after 200 ms.
      const strong = (p.ns ?? 'standard') === 'strong' && !call.nsActive;
      if (strong && db < floor + 6 && !stalled) quietSince ||= now; else quietSince = 0;
      const expand = strong && quietSince && now - quietSince > 200 ? 0.12 : 1;
      if (expand !== expandGain) {
        expandGain = expand;
        call.expandNode.gain.setTargetAtTime(expand, t, 0.05);
      }
    };
    const gateCtx = call.transmit;
    const gateTimer = call.gateTimer = setInterval(tick, 20);
    if (gateCtx?.audioWorklet && call.gainNode) {
      createGateClock(gateCtx, call.gainNode, tick).then((clock) => {
        if (this.call !== call || call.transmit !== gateCtx || call.gateTimer !== gateTimer || gateCtx.state === 'closed') { clock.stop(); return; }
        // The audio thread keeps time now: the timer is only a fallback.
        clearInterval(call.gateTimer);
        call.gateTimer = 0;
        call.gateClock = clock;
      }, () => {});
    }
  }
  setGain(percent, { requireSave = false } = {}) {
    const call=this.call;
    // Keep an unsaved private preview retryable. Only notify testers once
    // the shared preference has actually been committed.
    const previous = this.preferences?.micGain;
    const saved = this.rememberVoice('micGain',percent);
    if (!saved && requireSave) {
      if (this.preferences) this.preferences.micGain = previous;
      this.onVoiceChange?.();
      call?.showGain?.(Math.round(this.currentGain() * 100));
      return false;
    }
    this.settingsTester?.setGain(percent/100);
    if (call) {
      call.gain=percent/100;
      call.popoverTester?.setGain(call.gain);
      if (call.gainNode && call.transmit?.state !== 'closed')
        call.gainNode.gain.setTargetAtTime(call.gain,call.transmit.currentTime,.01);
      call.showGain?.(percent);
    }
    return saved;
  }
  setEcho(enabled) { return this.applyMicPreference('echo', !!enabled); }
  async setInput(id, verifyLive = null) {
    const call=this.call;
    if (this.macCall && call && (call.activation || call.busy)) throw Error('Wait for your microphone to connect.');
    if (this.macCall && call?.stream && !verifyLive) {
      if (id === call.inputId) return;
      if (call.sendTrack?.enabled && !this.micBlock()) return this.macCall.switchLive(id);
      // Selecting a device while muted must not acquire it, nor leave an
      // old input behind that could transmit on the next unmute.
      this.cancelActivation(call, 'Microphone changed. Turn on your mic when ready.');
    }
    call?.popoverTester?.stop();
    const gen = call ? (call.inputGen = (call.inputGen || 0) + 1) : 0;
    if (call?.gainNode && !call.listening) {
      const incoming=await this.requestMic(call,id);
      let installed=false;
      try {
        if (verifyLive && !await verifyLive(incoming.getAudioTracks()[0])) return;
        if (this.call!==call || call.inputGen!==gen || !call.transmit || call.transmit.state==='closed' || !call.gainNode || call.listening) return;
        const next=call.transmit.createMediaStreamSource(incoming);
        this.monitorMic(call,incoming);
        next.connect(call.gainNode);
        call.inputNode.disconnect();
        const previous=call.stream;
        call.inputNode=next;call.stream=incoming;installed=true;
        if (verifyLive && this.tray) {
          // A tray selection may change the source of a muted or PTT call.
          // Copy the existing gate without touching the outgoing track.
          incoming.getAudioTracks()[0].enabled = !!previous.getAudioTracks()[0]?.enabled &&
            !!call.sendTrack?.enabled && !this.micBlock() && !call.muted;
        } else if (verifyLive) this.applyTransmit(call);
        else this.setSpeaking(call,false);
        stopStream(previous);
      } finally { if (!installed) stopStream(incoming); }
    }
    if(call){
      if (this.call !== call || call.inputGen !== gen) return;
      call.mic.value=id;call.inputId=id;if(call.inputField)call.inputField.value=id;
    }
    const saved = this.rememberVoice('inputId',id);
    this.macCall?.report();
    if (this.tray) this.reportDesktopVoice();
    if (call?.micIssue === 'unplug') call.recoveryInput?.(id);
    else if (saved) {
      try { this.profiles?.edited(this.outputId, 'inputId', id); }
      catch { this.micFeedback('Input changed. Couldn’t update the saved headset setup.'); }
    }
    if (!saved) this.micFeedback('Input changed for now. Couldn’t save the default microphone.');
  }
  refreshMicTests() {
    this.prompt?.showLive?.();
    this.settingsTester?.showLive();
    this.call?.popoverTester?.showLive();
  }

  playRouted(media) {
    const stream = media.srcObject;
    const id = this.outputId;
    if (this.outputPaused) {
      if (!this.deviceNotices?.has('output')) this.profiles?.lost();
      return;
    }
    if (!id || !media.setSinkId) return this.play(media);
    media.setSinkId(id).then(() => {
      if (media.srcObject === stream && id === this.outputId) this.play(media);
    }, () => {
      if (media.srcObject !== stream || id !== this.outputId || this.life?.signal.aborted) return;
      if (this.profiles) this.profiles.lost();
      else this.notice.textContent = 'Choose a speaker in Settings › Voice & video to resume playback.';
    });
  }

  attach(media, track) {
    if (media.tagName === 'AUDIO') {
      media.muted = !!(this.deafened || this.outputPaused);
      const memberId = Number(media.dataset.memberId);
      const soundboard = media.dataset.source === 'soundboard';
      if (soundboard || (media.dataset.source !== 'game' && Number.isInteger(memberId))) {
        if (!soundboard) this.attachSpeakingProbe(media, memberId, track);
        const pipe = { rawTrack: track };
        this.memberPipes.set(media, pipe);
        if (this.applyGain(media, pipe, soundboard ? Math.max(0, Math.min(2, this.soundboardVolume ?? 1)) : this.effectiveVoiceGain(memberId))) return;
      } else if (media.dataset.source === 'game' && this.volumeFixed()) {
        // Only where element volume is fixed: elsewhere unchanged.
        const pipe = { rawTrack: track };
        this.memberPipes.set(media, pipe);
        if (this.applyGain(media, pipe, this.duckedGameVolume())) return;
      } else {
        media.volume = media.dataset.source === 'game' ? this.duckedGameVolume() : this.voiceVolume ?? 1;
      }
    }
    const stream = new MediaStream([track]);
    media.srcObject = stream;
    if (media.tagName === 'AUDIO') this.playRouted(media);
    else this.play(media);
  }

  discard(media) {
    this.detachSpeakingProbe(media);
    this.cleanupAudioPipe(media);
    this.blocked.delete(media);
    this.paintBlocked();
    detach(media);
  }

  activeViews(channel = this.selectedRoom) {
    const list = [];
    for (const view of this.watching.values()) if (view.channel === channel) list.push(view);
    return list;
  }

  playableVideos(channel = this.selectedRoom) {
    const room = this.rooms.get(channel);
    if (!room) return [];
    return room.tracks.filter(
      (t) => t.kind === 'video' && t.rendition_of == null && t.member_id !== this.memberId &&
        SUPPORTED_VIDEO_CODECS.includes(t.codec) && codecs('video', t.codec).length,
    );
  }

  setStageView(mode) {
    const room = this.rooms.get(this.selectedRoom);
    if (!room) return;
    try { localStorage.setItem('noise.voice.layout', mode); } catch {}
    // Focus only lays out what you watch: it never starts a stream (each
    // stream starts from its own Watch control).
    if (mode === 'stream') {
      const tiles = [...this.activeViews(room.channel).map(v => v.figure), ...(this.senderTile?.parentElement === this.tiles ? [this.senderTile] : [])];
      if (!tiles.length) return;
      this.stageView = 'stream';
      // Focus with several streams: one leads (the one last picked, or the first).
      if (!tiles.includes(this.focusTile)) this.focusTile = tiles[0];
    } else {
      // Equal and participant Grid have different one-stream fallbacks.
      this.stageView = this.stage.dataset.streamCount === '2' ? 'equal' : 'grid';
      if (this.theater) this.setTheater(false);
    }
    this.drawStage();
    this.onStateChange?.();
  }

  // Theater is Focus's: one stream leads (not Grid, not streams at one size,
  // where its control is hidden).
  setTheater(enabled) {
    const next = !!enabled && this.activeViews(this.selectedRoom).length > 0 && this.stageView !== 'grid' && !this.stage.classList.contains('stream-duo');
    if (this.theater === next) return;
    this.theater = next;
    for (const view of this.watching.values()) {
      if (view.theaterBtn) {
        view.theaterBtn.dataset.title = next ? 'Exit theater' : 'Theater';
        view.theaterBtn.setAttribute('aria-label', view.theaterBtn.dataset.title);
        paintHints(view.figure);
        view.theaterBtn.classList.toggle('is-active', next);
        view.theaterBtn.setAttribute('aria-pressed', String(next));
      }
    }
    this.stage.classList.toggle('in-theater', next);
    this.onTheaterChange?.(next);
  }

  stageSummary(channel = this.selectedRoom) {
    const room = this.rooms.get(channel);
    if (!room || room.unavailable) return null;
    const people = new Set(room.occupants);
    if (this.call?.channel === room.channel && this.call.connected) people.add(this.memberId);
    const videos = room.tracks.filter((t) => t.kind === 'video' && t.rendition_of == null);
    const watched = this.activeViews(channel);
    const playable = this.playableVideos(channel);
    const own = this.screenShare?.active;
    const selfPreview = own?.channel === channel && own.live && own.preview !== false && !!(own.stream || own.previewUrl || own.previewFrame);
    return {
      roomName: room.name,
      occupantsCount: people.size,
      liveStreamCount: videos.length,
      hasPlayableStream: playable.length > 0,
      watchedNames: watched.map((v) => room.members.get(v.track.member_id) || 'Member'),
      multiple: watched.length + Number(!!selfPreview) >= 2,
      // Streams at one size are the Grid of streams: Focus is one leading.
      isStreamFocus: (watched.length > 0 || selfPreview) && this.stageView !== 'grid' &&
        !(channel === this.selectedRoom && this.stage.classList.contains('stream-duo')),
      hasWatched: watched.length > 0,
      isJoined: this.call?.channel === channel,
    };
  }

  memberVoiceInfo(memberId) {
    const isSelf = memberId === this.memberId;
    let streamOnly = null;
    for (const room of this.rooms.values()) {
      const local = isSelf && this.call?.channel === room.channel;
      const joined = room.occupants.indexOf(memberId);
      const published = room.tracks.some((t) => t.kind === 'video' && t.rendition_of == null && t.member_id === memberId);
      if (joined < 0 && !(local && this.call.connected)) {
        // Combined rosters on older hosts cannot distinguish a publisher
        // from a caller. Prefer a confirmed call across partial room updates.
        if (room.separateVoice && published) {
          streamOnly = { channelId: room.channel, roomName: room.name, isStreaming: true, isStreamOnly: true };
        }
        continue;
      }
      const isStreaming = published ||
        (isSelf && this.screenShare?.active?.channel === room.channel && !!(this.screenShare.active.stream || this.screenShare.active.nativeReady));
      const hasMic = room.tracks.some((t) => t.kind === 'audio' && t.audio_kind === 'microphone' && t.member_id === memberId);
      const state = room.preview?.members?.find(m => m.member_id === memberId);
      const serverMuted = state?.server_muted === true || room.serverMuted?.includes(memberId) === true;
      const isMuted = serverMuted || (local ? !!this.call.muted : state?.muted === true);
      return {
        channelId: room.channel,
        roomName: room.name,
        // The host lists occupants in join order; you sort last until listed.
        order: joined < 0 ? room.occupants.length : joined,
        isStreaming,
        serverMuted, isMuted,
        isDeafened: local && !!this.deafened,
        isListening: local && !!this.call.listening,
        micUnknown: !local && !hasMic && !serverMuted && typeof state?.muted !== 'boolean',
      };
    }
    if (isSelf && this.call) {
      return {
        channelId: this.call.channel,
        roomName: this.call.name,
        isStreaming: this.screenShare?.active?.channel === this.call.channel && !!(this.screenShare.active.stream || this.screenShare.active.nativeReady),
        isDeafened: !!this.deafened,
        isMuted: !!this.call.muted,
        isListening: !!this.call.listening,
      };
    }
    return streamOnly;
  }

  cue(kind) {
    if (this.deafened && kind !== 'deafen') return false;
    if (this.life?.signal.aborted || this.silenceCues?.() || !cueEnabled(this.preferences, kind)) return false;
    if (Object.hasOwn(cueGroups.chimes, kind) && this.chimesEnabled === false) return false;
    playChime(kind, true, this.outputId, this.preferences?.cueVolume, cueStyleOf(this.preferences));
    return true;
  }

  // While the call first connects the roster is still followed, silently:
  // the presence that lists this member often comes before the media path
  // is up, and with nothing after it the first person to join would only
  // set the baseline (rc.11: no sound when someone joined your channel).
  observeSounds(channel, presence) {
    const call = this.call;
    if (call?.channel !== channel) return;
    if (this.networkOffline || this.hostDown || call.net === 'retry' || call.net === 'failed') {
      call.cueRoster = null;
      return;
    }
    if (!call.connected && call.joinedOnce) return;
    const events = roomCues(call, presence, this.memberId, this.screenShare?.active);
    if (call.connected) for (const kind of events) this.cue(kind);
  }

  connectedSound(call) {
    if (call.joinedOnce) return;
    call.joinedOnce = true;
    // The room as last drawn is the baseline when no presence came while
    // connecting (it may not list this member yet: then the next one does).
    const room = this.rooms?.get(call.channel);
    if (!call.cueRoster && room && Array.isArray(room.occupants))
      roomCues(call, { voice_members: room.occupants, tracks: room.tracks || [] }, this.memberId, this.screenShare?.active);
    if (call.transfer || call.followingMove) return;
    if (call.fromInterruption) { this.cue('restored'); return; }
    this.cue('join');
    if (!this.deafened) this.onEntrance?.(call);
  }

  renderRoom(group, room, presence, members) {
    if (this.life.signal.aborted) return;
    const controls = node('div', '', 'room-media-actions');
    group.append(controls);
    const channel = room.channel_id;
    controls.hidden = this.selectedRoom === channel;
    this.screenShare?.observe(channel,presence);
    this.observeSounds(channel, presence);
    const catalog = { streaming:presence.streaming_version === 1, qualityReports:presence.stream_quality_version === 1,
      playbackReports:presence.stream_quality_playback === true,
      pressureReports:presence.stream_quality_pressure === true,
      gapReports:presence.stream_quality_gaps === true,
      lossPeakReports:presence.stream_quality_loss_peak === true,
      pipelineReports:presence.stream_quality_pipeline === true,
      gameReports:presence.stream_quality_game === true,
      preview: presence.voice_preview?.version === 1 ? presence.voice_preview : null, channel, name: room.name, tracks: presence.tracks || [], occupants: presence.voice_members ?? presence.members,
      separateVoice: Array.isArray(presence.voice_members),
      soundboard: soundboardList(presence), members, controls, channelButton: group.querySelector('.voice-channel'),
      serverMuted: Array.isArray(presence.server_muted_members) ? presence.server_muted_members : [] };
    this.rooms.set(channel, catalog);
    this.replacementChooser?.refresh();
    if (this.call?.channel === channel) {
      this.call.mixer?.people();
      this.publishMuteState();
      this.reportDecoders(this.call);
      if (this.call.connected) this.syncSoundboardBar();
    }
    for (const [key, view] of this.watching) {
      if (view.channel !== channel) continue;
      const live = catalog.tracks.find((t) => publicationKey(channel, t) === key);
      if (!live || live.codec !== view.track.codec) this.streamEnded(view);
      else this.updateGameAudio(view, live, catalog);
    }
    if (this.call?.channel === channel && this.call.connected) {
      this.syncMics(catalog);
      this.syncSoundboardBar();
    }
    this.drawRoom(catalog);
    if (this.selectedRoom === channel) this.drawStage();
    this.onStateChange?.();
  }

  // Refresh a room's catalog from new presence without touching its sidebar
  // DOM (the caller has verified nothing visible changed).
  refreshRoomData(channel, presence, members) {
    const catalog = this.rooms.get(channel);
    if (!catalog || this.life.signal.aborted) return;
    this.screenShare?.observe(channel,presence);
    this.observeSounds(channel, presence);
    catalog.streaming = presence.streaming_version === 1;
    catalog.qualityReports = presence.stream_quality_version === 1;
    catalog.playbackReports = presence.stream_quality_playback === true;
    catalog.pressureReports = presence.stream_quality_pressure === true;
    catalog.gapReports = presence.stream_quality_gaps === true;
    catalog.lossPeakReports = presence.stream_quality_loss_peak === true;
    catalog.pipelineReports = presence.stream_quality_pipeline === true;
    catalog.gameReports = presence.stream_quality_game === true;
    catalog.tracks = presence.tracks || [];
    catalog.occupants = presence.voice_members ?? presence.members;
    catalog.separateVoice = Array.isArray(presence.voice_members);
    catalog.serverMuted = Array.isArray(presence.server_muted_members) ? presence.server_muted_members : [];
    catalog.soundboard = soundboardList(presence);
    catalog.preview = presence.voice_preview?.version === 1 ? presence.voice_preview : null;
    const sidebar = catalog.channelButton?.closest('.live-room');
    for (const root of [sidebar, this.selectedRoom === channel && this.participants]) {
      if (!root) continue;
      for (const el of root.querySelectorAll('[data-preview-speaking]')) {
        const id = Number(el.dataset.memberId);
        const speaking = catalog.preview?.members?.some(m => m.member_id === id && m.speaking) === true;
        el.dataset.previewSpeaking = String(speaking);
      }
    }
    catalog.members = members;
    this.applySpeakingClasses();
    if (this.call?.channel === channel) {
      this.call.mixer?.people();
      this.publishMuteState();
      this.reportDecoders(this.call);
      if (this.call.connected) this.syncSoundboardBar();
    }
    catalog.unavailable = false;
    this.replacementChooser?.refresh();
    for (const [key, view] of this.watching) {
      if (view.channel !== channel) continue;
      const live = catalog.tracks.find((t) => publicationKey(channel, t) === key);
      if (live && live.codec === view.track.codec) {
        if (live.paused || view.paused) this.updateGameAudio(view,live,catalog);
        else { view.track = live; view.paintWho?.(live); }
      }
    }
  }

  watchAction(room, track) {
    const name = room.members.get(track.member_id) || 'Member';
    const row = node('div', '', 'media-source');
    row.dataset.memberId = String(track.member_id);
    const key = publicationKey(room.channel, track);
    const selected = this.watching.has(key);
    const watch = button('', () => {
      if (selected) this.stopWatch(key, true);
      else {
        this.stageView = 'stream';
        this.startWatching(room.channel, track, null, watch);
      }
    });
    watch.dataset.action = 'watch-stream';
    watch.setAttribute('aria-label', (selected ? 'Stop watching ' : 'Watch ') + name + '’s stream');
    watch.setAttribute('aria-pressed', String(selected));
    const supported = SUPPORTED_VIDEO_CODECS.includes(track.codec) && codecs('video', track.codec).length;
    watch.disabled = !selected && track.member_id === this.memberId;
    watch.textContent = selected ? 'Stop watching' : 'Watch stream';
    row.append(node('span', name + '’s stream'), watch);
    if (!supported) row.append(node('small', 'Unsupported browser codec · ' + (track.codec || 'unknown')));
    if (watch.disabled) watch.title = 'Use Sharing to preview your stream locally.';
    return row;
  }

  drawRoom(room) {
    const join = room.channelButton || button('Join voice', () => this.joinExplicit(room.channel));
    join.dataset.action = 'join-voice';
    const active = this.call?.channel === room.channel;
    join.disabled = !globalThis.RTCPeerConnection;
    join.setAttribute('aria-pressed', String(active));
    // The sidebar row says where you are: "Lounge, connected".
    if (room.channelButton) {
      const count = room.occupants?.length || 0;
      const state = active ? (this.call.connected ? ', connected' : ', connecting') : '';
      join.setAttribute('aria-label', room.name + state + (count ? ', ' + count + (count === 1 ? ' person' : ' people') + ' in voice' : ''));
      join.title = active ? 'Return to ' + room.name : 'Join ' + room.name;
    }
    const rows = room.channelButton ? [] : [join];
    for (const track of room.tracks.filter(t => t.kind === 'video' && t.rendition_of == null)) {
      const row = this.watchAction(room, track);
      const action = row.querySelector('button');
      const name = room.members.get(track.member_id) || 'Member';
      const selected = this.watching.has(publicationKey(room.channel, track));
      action.replaceChildren(
        node('span', selected ? 'Stop' : 'Live', 'occupant-live-tag' + (selected ? ' is-watching' : '')),
        node('span', name + '’s stream', 'sidebar-stream-name'),
      );
      rows.push(row);
    }
    room.controls.replaceChildren(...rows);
  }

  selectRoom(channel) {
    if (this.selectedRoom !== channel) {
      this.dismissJoin();
      this.clearEnded();
      this.joinArea.replaceChildren();
      this.joinDismissed = null;
      this.stopStills();
    }
    this.selectedRoom = channel;
    this.stage.hidden = channel == null;
    for (const room of this.rooms.values()) room.controls.hidden = room.channel === channel;
    if (channel == null && this.theater) this.setTheater(false);
    this.drawStage();
    this.onStateChange?.();
  }

  markRoomUnavailable(channel) {
    const room = this.rooms.get(channel);
    if (room) room.unavailable = true;
    if (this.selectedRoom === channel) {
      this.drawStage();
      this.onStateChange?.();
    }
  }

  drawStage() {
    if (this.life.signal.aborted) return;
    const room = this.rooms.get(this.selectedRoom);
    const prefRoom = room || this.rooms.get(this.call?.channel);
    const pref = document.getElementById('preview-pref');
    if (pref) {
      pref.hidden = !prefRoom?.preview;
      const field = pref.querySelector('input');
      if (!field.disabled) field.checked = prefRoom?.preview?.allow_stills === true;
    }
    this.syncStillPublisher();
    if (!room || room.unavailable) this.drawSender(null);
    for (const view of this.watching.values()) {
      view.figure.hidden = view.channel !== this.selectedRoom;
      if (view.figure.hidden) this.reportQuality?.frame?.(view, null);
    }
    if (!room || room.unavailable) {
      this.voiceBar.classList.remove('on-stage');
      this.previewHeading.hidden = this.viewerBar.hidden = this.callDock.hidden = true;
      this.stateBar.replaceChildren();
      this.stateBar.call = null;
      delete this.stateBar.dataset.issue;
      clearInterval(this.stateClock);
      this.stopStills();
      this.dismissJoin();
      this.joinArea.replaceChildren();
      this.stage.classList.remove('is-stream-focus', 'is-grid-mode', 'room-preview');
      this.stage.dataset.streamCount = '0';
      this.participants.replaceChildren(...(this.selectedRoom == null ? [] : [node('p', 'Room presence unavailable.', 'empty')]));
      this.fitStage();
      return;
    }
    const videos = room.tracks.filter(t => t.kind === 'video' && t.rendition_of == null);
    const watched = this.activeViews(room.channel);
    const ended = this.ended?.channel === room.channel ? this.ended : null;
    if (!watched.length && this.theater) this.setTheater(false);
    const own = this.screenShare?.active;
    const local = own?.channel === room.channel && own.live && own.preview !== false && (own.stream || own.previewUrl || own.previewFrame) ? own : null;
    this.drawSender(local);
    this.reportDecoders(this.call);
    const stripPreview = !!local && watched.length === 2;
    if (local && !local.arranged) {
      local.arranged = true;
      if (watched.length === 1) this.stageView = 'equal';
    }
    // Two or more streams share the stage at one size (fitStreams) until
    // one is picked to lead (a click on it, or Focus): rc.8 owner feedback.
    // A phone keeps its pager, one stream a page.
    const tiles = watched.map(v => v.figure);
    if (local) {
      const tile = this.senderTile;
      tile.classList.toggle('media-tile', !stripPreview);
      tile.classList.toggle('voice-participant', stripPreview);
      if (stripPreview) {
        tile.classList.remove('primary-stream');
        tile.setAttribute('role','button');
        tile.setAttribute('aria-haspopup','dialog');
        tile.setAttribute('aria-label','You · Live · Sharing');
        tile.dataset.memberId = String(this.memberId);
      } else {
        tile.removeAttribute('role');
        tile.removeAttribute('aria-haspopup');
        tile.querySelector('.nm')?.remove();
        tile.querySelector('.tile-live-pill')?.remove();
        tile.setAttribute('aria-label','Your stream');
        delete tile.dataset.memberId;
        if (tile.parentElement !== this.tiles) this.tiles.append(tile);
        tiles.push(tile);
      }
    }
    const count = tiles.length;
    if (count < 2 && this.stageView === 'equal') this.stageView = 'stream';
    const chosen = this.stageView === 'stream' && (document.body.dataset.layout === 'phone' || tiles.includes(this.focusTile));
    const duo = count >= 2 && !chosen;
    this.stage.classList.toggle('stream-duo',duo);
    if (duo && this.theater) this.setTheater(false);
    this.stage.classList.toggle('sender-stage',!!local);
    const focusStream = (count > 0 || !!ended) && (this.stageView !== 'grid' || duo || !!local);
    this.stage.classList.toggle('solo-focus',count >= 2 && chosen);
    const primary = tiles.includes(this.focusTile) ? this.focusTile : tiles[0];
    // Keep reading and keyboard order in sync with the pictures. An atomic
    // move preserves playback and iframe state where supported.
    const first = chosen ? primary : tiles[0];
    if (count === 2 && this.tiles.firstElementChild !== first) {
      if (this.tiles.moveBefore) this.tiles.moveBefore(first, this.tiles.firstElementChild);
      else this.tiles.insertBefore(first, this.tiles.firstElementChild);
    }
    tiles.forEach(t=>t.classList.toggle('primary-stream',t===primary));
    this.stage.classList.toggle('is-stream-focus', focusStream);
    this.stage.classList.toggle('is-grid-mode', !focusStream);
    this.stage.classList.toggle('has-ended', !!ended);
    this.stage.dataset.streamCount = String(count || (ended ? 1 : 0));

    const joined = this.call?.channel === room.channel;
    const preview = !joined && !watched.length && !ended;
    this.stage.classList.toggle('room-preview', preview);
    this.stage.classList.toggle('in-theater', this.theater);
    this.callDock.hidden = !joined && !(this.call && (watched.length || ended));
    this.callDock.classList.toggle('cross-call', !joined);
    this.voiceBar.classList.toggle('on-stage', !this.callDock.hidden);
    this.paintCrossCall();
    this.drawViewerBar(room, joined ? [] : watched);
    // Focus on a Join that is drawn over (the quiet card, or Join … again,
    // as people come and go) goes to the one drawn now, not the page.
    const joinFocus = this.joinArea.contains(document.activeElement) ? document.activeElement : null;
    if (!preview && !this.prompt) this.joinArea.replaceChildren();
    const quiet = preview && room.occupants.length === 0 && !videos.length;
    if (!quiet) this.joinArea.querySelector('.quiet-room')?.remove();
    if (quiet && !this.prompt && !this.joinArea.querySelector('.quiet-room')) {
      // The empty room (owner feedback rc.8): what the room is for, who was
      // here lately, then Join voice (full width, its key beside it) over
      // the invites, all one height.
      const card = node('section', '', 'quiet-room');
      const illustration = node('span', '', 'quiet-icon');
      illustration.append(svgIcon('vol', 'l'));
      const join = labelButton('Join voice', 'vol', () => this.joinExplicit(room.channel));
      join.dataset.action = 'show-join';
      const joinWhy = this.joinBlocked?.(room.channel);
      if (joinWhy) { join.disabled = true; join.title = joinWhy; }
      // The empty room's primary action: focus that fell back (its card
      // drawn again after a Leave) comes here, not to the main region.
      join.dataset.primaryAction = '';
      join.classList.add('btn-accent');
      join.append(node('kbd', 'Enter'));
      const actions = node('div', '', 'quiet-actions');
      actions.append(join);
      const inviteMembers = this.canInviteVoice?.(room.channel) && !this.inviteVoiceBlock?.(room.channel);
      if (inviteMembers || this.canInvite?.()) {
        const invite = labelButton('Invite', 'adduser', e => inviteMembers
          ? this.inviteVoice?.(room.channel, e.currentTarget) : this.invite?.(room.channel));
        invite.dataset.action = inviteMembers ? 'invite-members' : 'invite-link';
        invite.setAttribute('aria-haspopup', 'dialog');
        actions.append(invite);
      }
      const recent = node('p', this.recentInRoom?.(room.channel) || '', 'quiet-recent');
      recent.hidden = !recent.textContent;
      card.append(illustration, node('h3', room.name + ' is quiet'), recent, actions);
      this.joinArea.replaceChildren(card);
    }
    if (preview && !quiet && !this.prompt && !this.pendingMove && !this.joinArea.childElementCount) {
      const blocked = this.joinBlocked?.(room.channel);
      if (blocked) {
        this.showJoin(room.channel);
      } else {
        const again = labelButton(this.call ? 'Switch to ' + room.name : 'Join ' + room.name, 'vol', () => this.joinExplicit(room.channel));
        again.dataset.action = 'show-join';
        again.classList.add('btn-accent');
        this.joinArea.append(again);
      }
    }
    if (joinFocus && !joinFocus.isConnected) this.joinArea.querySelector('[data-action=show-join]:not(:disabled)')?.focus({ preventScroll: true });
    const people = new Set(room.occupants);
    if (stripPreview) people.add(this.memberId);
    if (joined && this.call.connected) people.add(this.memberId);
    for (const track of videos) people.add(track.member_id);
    const names = [...people].map(id => room.members.get(id) || 'Member');
    const liveName = videos.length && room.members.get(videos[0].member_id);
    this.previewHeading.hidden = !preview || quiet;
    if (preview && !quiet) this.previewHeading.replaceChildren(node('h2', room.name), node('p',
      (names.length ? new Intl.ListFormat('en', {style:'long', type:'conjunction'}).format(names).replace(', and ', ' and ') + (names.length === 1 ? ' is here' : ' are here') : 'No one in voice.') +
      (liveName && videos[0].paused ? ' · ' + liveName + ' paused sharing' :
        liveName ? ' · ' + liveName + ' is streaming' + (videos[0].title && !RAW_SOURCE.test(videos[0].title) ? ' ' + videos[0].title : '') : '')));
    const focused = document.activeElement?.closest('.voice-participant');
    const focusAction = document.activeElement?.dataset.action;
    const cards = [];
    for (const id of people) {
      const name = room.members.get(id) || 'Member';
      const track = videos.find(t => t.member_id === id);
      const state = room.preview?.members?.find(m => m.member_id === id);
      const self = id === this.memberId;
      const serverMuted = state?.server_muted === true || (room.serverMuted || []).includes(id);
      const muted = serverMuted || (self ? !!(joined && (this.call?.muted || this.call?.listening || this.deafened)) : state?.muted === true);
      const speaking = this.speakingMembers.has(id) || (state?.speaking === true && !muted);
      const card = node('article', '', 'voice-participant' + (track ? ' share-offer' : '') + (this.revealed === id ? ' show-actions' : ''));
      card.dataset.memberId = String(id);
      card.dataset.previewSpeaking = String(state?.speaking === true && !muted);
      card.classList.toggle('is-speaking', this.speakingShown(id, speaking));
      card.append(this.memberBadge(id));
      const tag = node('strong', '', 'nm');
      if (serverMuted) tag.append(serverMutedMark());
      else if (muted) tag.append(svgIcon('micoff', 'xs'));
      // A phone's people row says "You" (mockup mppl); every other view names you.
      if (self) tag.append(node('span', name + ' (you)', 'nm-text'), node('span', 'You', 'nm-short'));
      else tag.append(name);
      const said = node('span', '', 'sr-only p-voice-state');
      said.dataset.muted = String(muted);
      said.textContent = serverMuted ? ', muted by a moderator' : voiceStateText(muted, speaking);
      tag.append(said);
      if (self && stripPreview) {
        const tile = this.senderTile;
        tile.classList.toggle('is-speaking', this.speakingShown(id, speaking));
        tile.querySelector('.nm')?.remove();
        tile.append(tag);
        if (!tile.querySelector('.tile-live-pill')) tile.append(node('span', 'LIVE', 'tile-live-pill'));
        cards.unshift(tile);
        continue;
      }
      card.append(tag);
      if (!self) {
        const tools = node('div', '', 'person-actions');
        const silent = this.getUserVolume(id) === 0;
        const speaker = iconButton((silent ? 'Unmute ' : 'Mute ') + name + ' for me', silent ? 'volx' : 'vol', () => this.toggleUserMute(id));
        speaker.dataset.action = 'person-volume';
        speaker.setAttribute('aria-pressed', String(silent));
        const message = iconButton('Message ' + name, 'chat', () => this.onMessage?.(id));
        message.dataset.action = 'person-message';
        tools.append(speaker, message);
        card.append(tools);
      }
      if (track) {
        card.append(node('span', track.paused ? 'PAUSED' : 'LIVE', 'tile-live-pill'));
        if (!self && !this.watching.has(publicationKey(room.channel, track))) {
          const watch = labelButton('Watch', 'eye', () => this.startWatching(room.channel, track, null, watch));
          watch.dataset.action = 'watch-stream';
          watch.dataset.key = publicationKey(room.channel, track);
          watch.classList.add('tile-watch');
          watch.dataset.shortcutFor = 'stream-stop';
          watch.dataset.title = 'Watch ' + name + '’s stream';
          watch.setAttribute('aria-label', watch.dataset.title);
          if (this.watching.size >= 2) watch.setAttribute('aria-haspopup', 'dialog');
          const key = node('kbd');
          key.dataset.shortcut = 'stream-stop';
          watch.append(key);
          card.append(watch);
        }
      }
      cards.push(card);
    }
    if (!people.size && !preview) cards.push(node('p', 'No one in voice.', 'empty'));
    reconcileChildren(this.participants, cards);
    paintHints(this.participants);
    if (focused && focusAction) this.participants.querySelector('[data-member-id="' + focused.dataset.memberId + '"] [data-action="' + focusAction + '"]')?.focus({preventScroll:true});
    if (this.call?.dockShare) this.screenShare?.updateControl(this.call.channel, this.call.dockShare);
    this.syncStills(room, videos);
    this.drawIssue();
    this.fitStage();
  }

  // Grid: size the tiles to fill the stage (fitTiles) for the tiles shown
  // (people, the invite tile, a watched picture), centred. Not in Focus or a
  // room preview. The phone's chat column lays the stage out as contents:
  // there the people get up to half the column, less what the call's bars
  // take and what the room's chat needs (its header, composer and bars as
  // drawn, plus a 200 px feed: a smaller feed opens at the first unread
  // instead of the present); that is the height they fill (--grid-budget,
  // mobile.css). A column without room for one row of the smallest tiles
  // (a phone turned sideways) keeps the plain layout, unfitted.
  // Both layouts of the stage: the streams at one size, then the people.
  fitStage() { this.fitStreams(); this.fitLead(); this.fitGrid(); this.schedulePlaybackFit(); }

  schedulePlaybackFit() {
    if (!this.playbackFrame && this.watching.size) this.playbackFrame = requestAnimationFrame(() => {
      this.playbackFrame = 0;
      fitPlaybackControls(this);
    });
  }
  // The lead of two streams (Focus) beside the other or above it, whichever
  // makes it larger (fitLead); the phone and narrow layouts keep their own.
  fitLead() {
    const box = this.tiles, layout = document.body.dataset.layout;
    const led = !this.life.signal.aborted && !this.stage.hidden && this.stage.isConnected && this.stage.classList.contains('solo-focus') &&
      this.stage.dataset.streamCount === '2' && layout !== 'phone' && layout !== 'narrow';
    if (!led) { delete box.dataset.lead; return; }
    const style = getComputedStyle(box), rect = box.getBoundingClientRect();
    box.dataset.lead = fitLead(rect.width, rect.height, parseFloat(style.columnGap) || 0);
  }

  fitGrid() {
    const grid = this.stageBody;
    const tiles = () => [...grid.querySelectorAll(':scope > .media-tiles > .media-tile:not([hidden]), :scope > .voice-participants > :not(.empty)')];
    const unplace = () => { for (const t of grid.querySelectorAll(':scope > * > [style*="grid-column"]')) t.style.removeProperty('grid-column-start'); };
    const clear = () => {
      delete grid.dataset.fit;
      unplace();
      for (const name of ['--grid-cols', '--tile-w', '--tile-h', '--grid-gap', '--grid-budget']) grid.style.removeProperty(name);
    };
    if (this.life.signal.aborted || this.stage.hidden || !this.stage.isConnected || !this.stage.classList.contains('is-grid-mode') || this.stage.classList.contains('room-preview')) return clear();
    const column = getComputedStyle(this.stage).display === 'contents' ? this.stage.closest('.stage-split') : null;
    if (getComputedStyle(this.stage).display === 'contents' && !column) return clear();
    // The phone's chat column: the grid's budget pins the stage's own size,
    // so the column is watched too (the dock growing a Hold to talk row, the
    // keyboard, the chat panel's bars).
    if (column !== this.gridColumn && this.gridObserver) {
      if (this.gridColumn) this.gridObserver.unobserve(this.gridColumn);
      if (column) this.gridObserver.observe(column);
      this.gridColumn = column;
    }
    const shown = tiles();
    const n = shown.length;
    // The grid's own box, scrollbars or not: tiles sized for the last count
    // may overflow it for a moment, and their scrollbars are not the stage.
    const style = getComputedStyle(grid), px = (v) => parseFloat(v) || 0, box = grid.getBoundingClientRect();
    const width = box.width - px(style.borderLeftWidth) - px(style.borderRightWidth) - px(style.paddingLeft) - px(style.paddingRight);
    const gap = px(style.columnGap);
    // The smallest usable tile: a name and an avatar still read at 112 px
    // (W6: 9 and 16 people fill an 820 × 560 window instead of scrolling).
    const least = document.body.dataset.layout === 'phone' ? 140 : 112;
    const frame = px(style.borderTopWidth) + px(style.borderBottomWidth) + px(style.paddingTop) + px(style.paddingBottom);
    let outer = box.height;
    if (column) {
      const bars = [...this.stage.children].reduce((sum, el) => {
        if (el === grid) return sum;
        const cs = getComputedStyle(el);
        return cs.display === 'none' ? sum : sum + el.getBoundingClientRect().height + px(cs.marginTop) + px(cs.marginBottom);
      }, 0);
      const panel = column.querySelector(':scope > .chat-panel'), feed = panel?.querySelector('#feed');
      const chrome = panel ? Math.max(0, panel.getBoundingClientRect().height - (feed?.getBoundingClientRect().height ?? 0)) : 0;
      outer = Math.floor(Math.min(column.clientHeight * 0.5, column.clientHeight - bars - chrome - 200));
      if (outer < Math.ceil(least / (16 / 9)) + frame) return clear();
      grid.style.setProperty('--grid-budget', outer + 'px');
    } else grid.style.removeProperty('--grid-budget');
    const height = outer - frame;
    let fit = fitTiles(n, width, height, gap, 16 / 9, least);
    // Too many to fit: the stage scrolls, so its scrollbar takes its width.
    if (fit?.scroll) {
      const bar = grid.offsetWidth - grid.clientWidth - px(style.borderLeftWidth) - px(style.borderRightWidth);
      fit = { ...fitTiles(n, width - (bar > 0 ? bar : 16), height, gap, 16 / 9, least), scroll: true };
    }
    if (!fit) return clear();
    grid.style.setProperty('--grid-cols', String(fit.cols));
    grid.style.setProperty('--tile-w', fit.width + 'px');
    grid.style.setProperty('--tile-h', fit.height + 'px');
    grid.style.setProperty('--grid-gap', gap + 'px');
    grid.dataset.fit = fit.scroll ? 'scroll' : 'fill';
    // A short last row is centred (W6): the grid has two half columns per
    // tile (room-media.css), and the row's first tile starts that many half
    // columns in. Tiles are in display order (watched pictures after people).
    unplace();
    const last = n - (Math.ceil(n / fit.cols) - 1) * fit.cols;
    if (last < fit.cols) {
      const ordered = shown.map((t, i) => [Number(getComputedStyle(t).order) || 0, i, t]).sort((a, b) => a[0] - b[0] || a[1] - b[1]).map((x) => x[2]);
      ordered[n - last].style.setProperty('grid-column-start', String(fit.cols - last + 1));
    }
  }

  // Streams at one size (stream-duo, rc.8): the rows × columns that make
  // every picture largest at its shape (16:9 until the pictures say
  // otherwise) in the space the stage leaves them, so two streams stack when
  // that makes them bigger. The people keep their strip below. The phone
  // keeps its own layout (a column, or the pager).
  fitStreams() {
    const box = this.tiles;
    const clear = () => {
      delete box.dataset.fit;
      for (const name of ['--stream-cols', '--stream-w', '--stream-h']) box.style.removeProperty(name);
    };
    if (this.life.signal.aborted || this.stage.hidden || !this.stage.isConnected || !this.stage.classList.contains('stream-duo') ||
        document.body.dataset.layout === 'phone' || getComputedStyle(box).display !== 'grid') return clear();
    const shown = [...box.children].filter(t => t.classList.contains('media-tile') && !t.hidden && !t.classList.contains('stream-ended'));
    const shapes = shown.map(t => t.querySelector('video')).map(v =>
      Number(v?.dataset.nativeRatio) || (v?.videoHeight ? v.videoWidth / v.videoHeight : 0)).filter(r => r > 0);
    const ratio = shapes.length ? shapes.reduce((a, b) => a + b) / shapes.length : 16 / 9;
    const style = getComputedStyle(box), rect = box.getBoundingClientRect();
    const fit = fitTiles(shown.length, rect.width, rect.height, parseFloat(style.columnGap) || 0, ratio, 1);
    if (!fit) return clear();
    box.style.setProperty('--stream-cols', String(fit.cols));
    box.style.setProperty('--stream-w', fit.width + 'px');
    box.style.setProperty('--stream-h', fit.height + 'px');
    box.dataset.fit = fit.cols + 'x' + fit.rows;
  }

  drawSender(active) {
    if (!active) {
      this.senderResize?.disconnect();
      this.senderResize = null;
      this.previewObserver?.disconnect();
      this.previewObserver = null;
      this.syncSenderPreview(null);
      if (this.focusTile === this.senderTile) this.focusTile = null;
      this.senderTile?.remove();
      this.senderTile = null;
      return;
    }
    if (!this.senderTile) {
      const tile = this.senderTile = node('figure','','media-tile sender-tile');
      tile.setAttribute('aria-label','Your stream'); tile.tabIndex = 0;
      const pic = node('div','','stream-picture');
      const video = node('video','','share-offer-preview'); video.muted = video.autoplay = video.playsInline = true;
      video.disableRemotePlayback = video.disablePictureInPicture = true;
      video.onresize = () => this.fitStreams();
      const paused = node('span', 'Preview paused', 'glass sender-preview-paused');
      paused.hidden = true;
      const who = node('div','','ov tl');
      const label = node('span','','glass stream-who');
      label.append(this.memberBadge(this.memberId),node('b','You'),node('span','','sender-name stream-title'));
      const count = node('span','','glass sender-count');
      who.append(node('span','LIVE','live'),label,count);
      const constraintWrap = node('div','','ov bl');
      const constraintEl = node('span','','glass sender-constraint');
      constraintEl.hidden = true;
      constraintWrap.append(constraintEl);
      const top = node('div','','sender-top');
      const chip = button('', e => this.screenShare.activate(this.selectedRoom, e.currentTarget));
      chip.className = 'sender-chip';
      chip.setAttribute('aria-haspopup','dialog');
      chip.setAttribute('aria-expanded','false');
      const face = node('span','','glass mono');
      face.append(node('i','','gd'),node('span','','sender-quality'),svgIcon('chart','xs'));
      chip.append(face);
      top.append(who,chip);
      pic.append(video,paused,top,constraintWrap); tile.append(pic); this.tiles.append(tile);
      if (globalThis.ResizeObserver) {
        this.senderResize = new ResizeObserver(() => this.fitSender());
        this.senderResize.observe(pic);
      }
      this.bindFocusTile(tile);
      this.previewInView = !globalThis.IntersectionObserver;
      if (globalThis.IntersectionObserver) {
        this.previewObserver = new IntersectionObserver(entries => {
          if (tile !== this.senderTile) return;
          this.previewInView = entries.at(-1)?.intersectionRatio > 0;
          this.syncSenderPreview();
        }, { threshold: 0.001 });
        this.previewObserver.observe(tile);
      }
    }
    const tile = this.senderTile;
    this.syncSenderPreview(active);
    tile.querySelector('.sender-name').textContent = ' · ' + streamTitle(active.title);
    const count = tile.querySelector('.sender-count');
    count.hidden = !Number.isInteger(active.viewers);
    if (!count.hidden) count.replaceChildren(svgIcon('eye','xs'),String(active.viewers));
    const { details, readings, reason:constraint, idle, warn } = senderHealth(active);
    this.senderReadings = readings;
    this.fitSender();
    const constraintEl = tile.querySelector('.sender-constraint');
    if (constraintEl) {
      constraintEl.hidden = !constraint;
      if (constraintEl.textContent !== constraint) constraintEl.textContent = constraint;
    }
    const dot = tile.querySelector('.gd');
    dot.classList.toggle('neutral', idle);
    dot.classList.toggle('amber', warn);
    const chip = tile.querySelector('.sender-chip');
    chip.setAttribute('aria-label','Sharing and stream health · ' + details.replaceAll('\n', ' · '));
    if (chip) {
      const details = document.body?.dataset.shareDetails === 'on' ? active.diagnostics : null;
      const tip = [constraint, details].filter(Boolean).join('\n');
      if (tip && chip.title !== tip) chip.title = tip;
      else if (!tip && chip.title) chip.removeAttribute('title');
    }
  }

  fitSender() {
    const tile = this.senderTile;
    if (!tile) return;
    const reading = tile.querySelector('.sender-quality');
    const name = tile.querySelector('.sender-name');
    if (tile.isConnected) tile.toggleAttribute('data-short', tile.querySelector('.stream-picture').clientHeight < 96);
    for (const text of this.senderReadings) {
      reading.textContent = text;
      if (!name.isConnected || name.clientWidth >= Math.min(44, name.scrollWidth)) break;
    }
  }

  // Only the visible sender tile consumes the local picture. Detach the
  // video sink or the bundled desktop frame (which gates helper readback).
  // The outgoing track, its constraints and the peer stay untouched.
  syncSenderPreview(active = this.screenShare?.active) {
    const tile = this.senderTile;
    if (!tile) return;
    const video = tile.querySelector('video');
    let frame = tile.querySelector('iframe');
    const visible = active?.live && active.preview !== false && active.channel === this.selectedRoom &&
      this.previewInView && !this.previewBlurred && !document.hidden &&
      (!document.fullscreenElement || document.fullscreenElement.contains(tile));
    tile.querySelector('.sender-preview-paused').hidden = !!visible;
    const src = visible && active.previewFrame;
    if (src && frame?.dataset.src !== src) {
      frame?.remove();
      frame = node('iframe','','share-offer-preview');
      frame.title = 'Your stream preview'; frame.tabIndex = -1; frame.setAttribute('aria-hidden','true');
      frame.dataset.src = frame.src = src;
      video.after(frame);
    } else if (!src) frame?.remove();
    video.hidden = !!src || !visible;
    const track = visible && !src && active.stream?.getVideoTracks()[0];
    if (!track && video.srcObject) {
      video.pause();
      video.srcObject = null;
    } else if (track && video.srcObject?.getVideoTracks()[0] !== track) {
      video.srcObject = new MediaStream([track]);
    }
    const poster = visible && !src && active.previewUrl;
    if (poster && video.poster !== poster) video.poster = poster;
    else if (!poster && video.poster) video.removeAttribute('poster');
  }

  bindFocusTile(tile) {
    tile.addEventListener('click',e=>{
      if (tile === this.senderTile && tile.parentElement === this.participants) {
        this.screenShare.activate(this.selectedRoom, tile);
        return;
      }
      if (!e.target.closest('button,input,.stream-stats-overlay,.stream-volume') && (this.stage.classList.contains('stream-duo') || (this.stage.classList.contains('solo-focus') && !tile.classList.contains('primary-stream')))) {
        this.focusTile = tile;
        this.setStageView('stream');
      }
    });
    tile.addEventListener('keydown',e=>{
      if ((e.key === 'Enter' || e.key === ' ') && e.target === tile) { e.preventDefault(); tile.click(); }
    });
  }

  // Watching while you are not in this room's call: the viewer bar replaces
  // the call dock (not in a call) or sits above your other call's dock.
  drawViewerBar(room, watched) {
    if (!watched.length) {
      this.viewerStopObserver?.disconnect();
      this.viewerBar.hidden = true;
      this.viewerBar.replaceChildren();
      delete this.viewerBar.dataset.view;
      return;
    }
    this.viewerBar.hidden = false;
    const view = watched[0];
    const name = room.members.get(view.track.member_id) || 'Member';
    const signature = [view.key, view.legId, this.call?.channel ?? '', this.call?.name ?? '', room.name].join('|');
    if (this.viewerBar.dataset.view === signature) return;
    this.viewerBar.dataset.view = signature;
    const summary = node('p', '', 'banner viewer-summary');
    summary.append(node('span', '', 'dotlive'), node('b', this.call ? name + ' · ' + room.name : 'Watching ' + name),
      node('span', this.call ? '· you’re in ' + this.call.name : '· not in a call', 'viewer-where'));
    const join = labelButton(this.call ? 'Switch to ' + room.name : 'Join voice', 'vol', () => this.joinExplicit(room.channel));
    join.classList.add('btn-accent');
    join.dataset.action = this.call ? 'switch-call' : 'join-from-watch';
    const stop = labelButton('Stop watching', 'x', () => this.stopWatch(view.key, true));
    stop.dataset.action = 'stop-watching';
    const actions = node('div', '', 'viewer-actions');
    actions.append(join, stop);
    this.viewerBar.replaceChildren(summary, actions);
    this.viewerStopObserver?.disconnect();
    // A clipped picture still needs a reachable exit. Don't interrupt focus.
    if (view.stop && globalThis.IntersectionObserver) {
      stop.hidden = true;
      this.viewerStopObserver = new IntersectionObserver(([entry]) => {
        if (entry.intersectionRatio >= 0.99 && document.activeElement === stop) view.stop.focus({ preventScroll: true });
        stop.hidden = entry.intersectionRatio >= 0.99;
      }, { threshold: [0, 0.99] });
      this.viewerStopObserver.observe(view.stop);
    }
  }

  // In another call, the dock stays that call's and names it.
  paintCrossCall() {
    const dock = this.callDock.querySelector('.dockbar');
    if (!dock) return;
    let label = dock.querySelector('.dock-call');
    const cross = this.callDock.classList.contains('cross-call') && !!this.call;
    if (!cross) { label?.remove(); return; }
    if (!label) {
      label = node('span', '', 'dock-call');
      dock.prepend(label);
    }
    const text = this.call.name;
    if (label.dataset.room !== text) {
      label.dataset.room = text;
      label.replaceChildren(signalBars(this.call.quality), node('span', text));
      label.title = 'You are in ' + text;
    }
  }

  chooseReplacement(channel, track, anchorButton) {
    chooseReplacement(this, channel, track, anchorButton);
  }

  startWatching(channel, track, replacement = null, from = null) {
    if (track.member_id === this.memberId) return Promise.resolve(false);
    // W200: a third stream asks which of the two to replace.
    if (!replacement && this.watching.size >= 2 && !this.watching.has(publicationKey(channel, track))) {
      this.chooseReplacement(channel, track, from);
      return Promise.resolve(false);
    }
    const origin = this.watchOrigin?.();
    if (this.selectedRoom !== channel) this.openRoom?.(channel);
    this.dismissJoin();
    const pending = this.watch(channel, track, replacement);
    const view = this.watching.get(publicationKey(channel, track));
    if (view) {
      view.origin ??= origin;
      this.stageView = 'stream';
      this.drawStage();
      view.figure.focus({preventScroll:true});
    }
    return pending;
  }

  // Stills: one request at a time on a fixed 20 s cadence from each
  // request's start, aborted at the transport when the room changes. Each
  // image is retired at its own 40 s expiry, measured on this device's
  // monotonic clock from its age when it arrived, even while the next
  // request is still waiting; the age label ticks every second.
  stopStills(keep = () => false) {
    clearTimeout(this.stillTimer);
    clearInterval(this.stillClock);
    this.stillClock = 0;
    this.stillRequest?.abort();
    this.stillRequest = null;
    this.stillKey = '';
    this.retireStills((still) => !keep(still));
  }

  retireStills(test) {
    const keep = [];
    for (const still of this.stills || []) {
      if (test(still)) URL.revokeObjectURL(still.url);
      else keep.push(still);
    }
    const changed = keep.length !== (this.stills || []).length;
    this.stills = keep;
    return changed;
  }

  syncStills(room, videos) {
    const allowed = videos.filter(t => !t.paused && t.member_id !== this.memberId &&
      room.preview?.stills?.some(p => p.track === t.track && p.generation === t.generation));
    const key = allowed.map(t => publicationKey(room.channel, t)).join(',');
    if (key !== this.stillKey) {
      // A newer presence without a still's ref purges that still at once
      // (Host contract v3, C1); the others stay until their own expiry.
      this.stopStills((still) => still.channel === room.channel && allowed.some(t => t.track === still.track && t.generation === still.generation));
      this.stillKey = key;
      if (key) {
        const ctrl = this.stillRequest = new AbortController();
        const sample = async () => {
          if (ctrl.signal.aborted) return;
          this.stillTimer = setTimeout(sample, STILL.everyMs);
          const attempt = new AbortController();
          this.stillAttempt?.abort();
          this.stillAttempt = attempt;
          const signal = AbortSignal.any([ctrl.signal, attempt.signal]);
          try {
            const data = await this.store.host('voice_preview', {op:'stills', channel:room.channel, exclude_self:true}, {signal});
            if (signal.aborted) return;
            // An answer older than the presence already applied is dropped.
            const applied = this.rooms.get(room.channel)?.preview?.preview_rev;
            if (Number.isSafeInteger(applied) && Number.isSafeInteger(data.preview_rev) && data.preview_rev < applied) return;
            const arrived = performance.now(), wall = Date.now();
            const fresh = [];
            for (const still of Array.isArray(data.stills) ? data.stills.slice(0,4) : []) {
              const age = wall - still.captured_at;
              if (!allowed.some(t => t.track === still.track && t.generation === still.generation) ||
                  !Number.isSafeInteger(still.captured_at) || age < -5000 || age >= STILL.lifeMs) continue;
              const bytes = validStill(still.jpeg);
              if (!bytes) continue;
              const ageAt = Math.max(0, age);
              fresh.push({channel:room.channel, track:still.track, generation:still.generation, arrived, ageAt, expires:arrived + STILL.lifeMs - ageAt,
                url:URL.createObjectURL(new Blob([bytes], {type:'image/jpeg'}))});
            }
            this.retireStills(() => true);
            this.stills = fresh;
          } catch (error) {
            if (signal.aborted) return;
            // Access withdrawn: drop at once. Other failures keep the
            // current pictures until their own expiry.
            if (['forbidden', 'not_found', 'unauthenticated'].includes(error?.message)) this.retireStills(() => true);
          } finally {
            if (this.stillAttempt === attempt) this.stillAttempt = null;
          }
          if (!ctrl.signal.aborted) this.paintStills();
        };
        sample();
        this.stillClock = setInterval(() => {
          const now = performance.now();
          if (this.retireStills(s => s.expires <= now)) this.paintStills();
          else this.paintStillAges();
        }, 1000);
      }
    }
    this.paintStills();
  }

  stillFor(card) {
    const room = this.rooms.get(this.selectedRoom);
    const now = performance.now();
    return this.stills?.find(p => p.expires > now &&
      room?.tracks.some(t => !t.paused && t.member_id === Number(card.dataset.memberId) && t.track === p.track && t.generation === p.generation));
  }

  paintStills() {
    for (const view of this.watching.values()) {
      if (!view.decodeOverlay) continue;
      const still = !view.paused && this.stills?.find(s => s.channel === view.channel && s.track === view.track.track &&
        s.generation === view.track.generation && s.expires > performance.now());
      if (still && view.video.poster !== still.url) view.video.poster = still.url;
      if (!still) view.video.removeAttribute('poster');
    }
    for (const card of this.participants.querySelectorAll('.share-offer')) {
      const still = this.stillFor(card);
      const image = card.querySelector('.preview-still');
      if (!still) {
        image?.remove();
        card.querySelector('.still-age')?.remove();
        continue;
      }
      if (image?.src === still.url) continue;
      image?.remove();
      card.querySelector('.still-age')?.remove();
      const next = node('img', '', 'preview-still');
      next.alt = '';
      next.src = still.url;
      const age = node('small', '', 'still-age');
      age.dataset.url = still.url;
      card.prepend(next, age);
    }
    this.paintStillAges();
  }

  paintStillAges() {
    const now = performance.now();
    for (const label of this.participants.querySelectorAll('.still-age')) {
      const still = this.stills?.find(s => s.url === label.dataset.url);
      if (!still) continue;
      const age = Math.floor((still.ageAt + now - still.arrived) / 1000) + ' s ago';
      // "still · " is dropped on a phone tile, where the label is short.
      if (label.textContent !== 'still · ' + age) label.replaceChildren(node('span', 'still · ', 'still-word'), age);
    }
  }

  // The publisher's own stills, only with its consent for this room and
  // only for a browser capture it is sending now.
  syncStillPublisher() {
    const share = this.screenShare?.active;
    const room = share && this.rooms.get(share.channel);
    const own = room?.tracks.find(t => t.kind === 'video' && t.rendition_of == null && t.member_id === this.memberId && t.track === share.track);
    const track = share?.stream?.getVideoTracks()[0];
    const wanted = !this.networkOffline && room?.preview?.allow_stills === true && own && track?.readyState === 'live'
      ? [share.channel, own.track, own.generation].join('/') : '';
    if (this.stillPublisher?.key === wanted && this.stillPublisher.track === track) return;
    this.stillPublisher?.stop();
    this.stillPublisher = null;
    if (!wanted) return;
    const channel = share.channel, generation = own.generation, id = own.track;
    this.stillPublisher = {key: wanted, track, stop: publishStills(track, jpeg =>
      this.store.host('voice_preview', {op:'put_still', channel, track:id, generation, jpeg}).catch(() => {}))};
  }

  // What the stage says about the call: one row, most important first.
  issueOf(call) {
    if (!call) return '';
    if (call.net === 'failed' || call.net === 'retry') return call.net;
    if (call.micIssue) return call.micIssue;
    if (call.net) return call.net;
    return call.listening ? 'listen' : '';
  }

  // Shared copy and actions for pending and failed moderator-move banners
  // (stage stateBar and sidebar voiceBar).
  moveBannerSpec(kind, move) {
    if (kind === 'pending') {
      const targetName = this.rooms.get(move.to)?.name || 'another room';
      const slow = !!move.slow;
      return {
        title: (slow ? 'Still moving to ' : 'Moving to ') + targetName + '…',
        detail: slow
          ? 'Taking longer than expected. Try again or cancel.'
          : move.mode === 'listen'
            ? 'Waiting for the room to load. Listening only will stay active.'
            : move.muted
              ? 'Waiting for the room to load. Your microphone will stay muted.'
              : 'Waiting for the room to load.',
        shortDetail: slow
          ? 'Taking longer than expected'
          : move.mode === 'listen'
            ? 'Listening only'
            : move.muted
              ? 'Mic stays muted'
              : 'Preserving mic state',
        actions: [
          ...(slow ? [{ label: 'Try again', action: 'retry-move', accent: true, run: () => this.onRequestRefresh?.() }] : []),
          { label: 'Cancel', action: 'cancel-move', ghost: true, run: () => this.cancelPendingMove() },
        ],
      };
    }
    return {
      title: 'Couldn’t move to ' + move.name,
      detail: move.reason,
      shortDetail: move.reason,
      actions: [
        ...(move.canRetry ? [{ label: 'Try again', action: 'retry-move', accent: true, run: () => this.retryFailedMove() }] : []),
        { label: 'Dismiss', action: 'dismiss-move', ghost: true, run: () => this.dismissFailedMove() },
      ],
    };
  }

  drawIssue() {
    const call = this.call;
    const pendingMove = !call && this.pendingMove && (this.selectedRoom === this.pendingMove.from || this.selectedRoom === this.pendingMove.to)
      ? this.pendingMove : null;
    const failedMove = !call && !pendingMove && this.failedMove && (this.selectedRoom === this.failedMove.from || this.selectedRoom === this.failedMove.to)
      ? this.failedMove : null;
    const interrupted = !call && !pendingMove && !failedMove && this.interruptedCall?.channel === this.selectedRoom ? this.interruptedCall : null;
    const issue = call?.channel === this.selectedRoom
      ? this.issueOf(call)
      : pendingMove
        ? 'move-pending'
        : failedMove
          ? 'move-failed'
          : interrupted
            ? (interrupted.validated ? 'rejoin-ready' : 'offline-paused')
            : '';
    if (call) this.paintStatus(call);
    if (issue === 'denied' && this.micToast?.isConnected && this.stage.checkVisibility()) this.micToast.remove();
    if (
      this.stateBar.dataset.issue === issue &&
      (!['listen','unplug'].includes(issue) || this.stateBar.layout === document.body.dataset.layout) &&
      this.stateBar.call === call &&
      this.stateBar.attempt === call?.attempt &&
      this.stateBar.pendingMove === pendingMove &&
      this.stateBar.pendingMoveMuted === !!pendingMove?.muted &&
      this.stateBar.pendingMoveSlow === !!pendingMove?.slow &&
      this.stateBar.failedMove === failedMove &&
      this.stateBar.interrupted === interrupted &&
      this.stateBar.interruptedValidated === !!interrupted?.validated
    ) {
      if (issue === 'unstable') {
        const small = this.stateBar.querySelector('small');
        if (small.textContent !== call.lossText) small.textContent = call.lossText;
      }
      return;
    }
    clearInterval(this.stateClock);
    this.stateBar.layout = document.body.dataset.layout;
    this.stateBar.call = call;
    this.stateBar.attempt = call?.attempt;
    this.stateBar.pendingMove = pendingMove;
    this.stateBar.pendingMoveMuted = !!pendingMove?.muted;
    this.stateBar.pendingMoveSlow = !!pendingMove?.slow;
    this.stateBar.failedMove = failedMove;
    this.stateBar.interrupted = interrupted;
    this.stateBar.interruptedValidated = !!interrupted?.validated;
    if (!call || call.micIssue !== 'denied') this.micToast?.remove();
    if (issue) this.stateBar.dataset.issue = issue;
    else delete this.stateBar.dataset.issue;
    this.stateBar.replaceChildren();
    this.stateBar.className = 'call-state';
    if (!issue) return;
    const retry = () => this.activateMic(call);
    const banner = (symbol, kind, title, text, ...buttons) => {
      this.stateBar.classList.add('banner', kind);
      const body = node('div', '', 't');
      body.append(node('b', title), document.createTextNode(text));
      this.stateBar.append(svgIcon(symbol, 's'), body);
      return body;
    };
    if (issue === 'move-pending' || issue === 'move-failed') {
      const pending = issue === 'move-pending';
      const spec = this.moveBannerSpec(pending ? 'pending' : 'failed', pending ? pendingMove : failedMove);
      const body = banner(pending ? 'vol' : 'x', pending ? 'warn' : 'err', spec.title, spec.detail);
      const row = node('div', '', 'banner-actions');
      for (const item of spec.actions) {
        const btn = button(item.label, item.run);
        if (item.accent) btn.classList.add('btn-accent');
        if (item.ghost) btn.classList.add('ghost');
        btn.dataset.action = item.action;
        row.append(btn);
      }
      body.append(row);
      return;
    }
    if (issue === 'offline-paused') {
      banner(
        'micoff',
        'warn',
        'Offline · Voice paused in ' + interrupted.name,
        'Rejoin will be offered once your connection is validated.' +
          (interrupted.hadShare ? ' Screen sharing stopped and will not restart automatically.' : ''),
      );
      return;
    }
    if (issue === 'rejoin-ready') {
      const detail = (interrupted.wasListening
        ? 'You were listening only.'
        : interrupted.wasMuted
          ? 'Your microphone was muted and will stay muted until you unmute.'
          : 'Choose whether to rejoin muted or resume your microphone.') +
        (interrupted.hadShare ? ' Screen sharing stopped and requires a fresh share to resume.' : '');
      const body = banner('vol', 'warn', 'Back online · Rejoin ' + interrupted.name + '?', detail);
      const row = node('div', '', 'banner-actions');
      if (interrupted.wasListening) {
        const listenBtn = button('Rejoin listening only', () => this.rejoinInterrupted('listen'));
        listenBtn.classList.add('btn-accent');
        listenBtn.dataset.action = 'rejoin-listen';
        row.append(listenBtn);
      } else if (interrupted.wasMuted) {
        const mutedBtn = button('Rejoin muted', () => this.rejoinInterrupted('muted'));
        mutedBtn.classList.add('btn-accent');
        mutedBtn.dataset.action = 'rejoin-muted';
        const listenBtn = button('Listen only', () => this.rejoinInterrupted('listen'));
        listenBtn.classList.add('ghost');
        listenBtn.dataset.action = 'rejoin-listen';
        row.append(mutedBtn, listenBtn);
      } else {
        const mutedBtn = button('Rejoin muted', () => this.rejoinInterrupted('muted'));
        mutedBtn.classList.add('btn-accent');
        mutedBtn.dataset.action = 'rejoin-muted';
        const micBtn = button('Resume with mic', () => this.rejoinInterrupted('mic'));
        micBtn.dataset.action = 'rejoin-mic';
        row.append(mutedBtn, micBtn);
      }
      const dismissBtn = button('Dismiss', () => this.dismissInterruptedCall());
      dismissBtn.classList.add('ghost');
      dismissBtn.dataset.action = 'rejoin-dismiss';
      row.append(dismissBtn);
      body.append(row);
      return;
    }
    if (issue === 'listen') {
      this.stateBar.classList.add('st1', 'is-listening');
      const turnOn = iconButton('Turn on microphone', 'micoff', retry);
      turnOn.title = 'Turn on microphone';
      turnOn.setAttribute('aria-label', turnOn.title);
      turnOn.classList.add('is-neutral');
      turnOn.dataset.action = 'turn-on-mic';
      const text = node('span', '', 'listener-text');
      text.append(node('b', 'Listening only'));
      this.stateBar.append(text, turnOn);
    } else if (issue === 'denied' || issue === 'device' || issue === 'unplug' && document.body.dataset.layout === 'phone') {
      const denied = issue === 'denied';
      const box = node('div', '', 'banner err');
      const body = node('div', '', 't');
      body.append(node('b', denied ? micRefused() : call.problem),
        document.createTextNode(denied ? 'Listening only.' : 'Connect a mic or close other apps using it.'));
      box.append(svgIcon('micoff', 's'), body);
      this.stateBar.classList.add('has-banner');
      this.stateBar.append(box);
      const row = node('div', '', 'banner-actions');
      const again = button('Try again', retry);
      again.dataset.action = 'retry-mic';
      row.append(again);
      this.stateBar.append(row);
      // Noise for Windows can forget a saved Block, which has no other way
      // back (A01). The mic is asked for again at once.
      const desktop = window.__noiseDesktop;
      if (denied && desktop?.resetSitePermissions) {
        const reset = button('Reset microphone permission', async () => {
          reset.disabled = true;
          try {
            await desktop.resetSitePermissions();
            if (this.call === call) await retry();
          } catch (e) {
            if (this.call === call) this.announce('Couldn’t reset the permission. ' + micRemedy());
            reset.disabled = false;
          }
        });
        reset.dataset.action = 'reset-mic-permission';
        row.append(reset);
      }
      if (denied) {
        const advice = node('p', micRemedy(), 'mic-help');
        advice.id = 'call-mic-help';
        const showHelp = (open) => {
          call.showMicHelp = open;
          advice.hidden = !open;
          help.textContent = open ? 'Hide help' : 'Show help';
          help.setAttribute('aria-expanded', String(open));
        };
        const help = button('', () => showHelp(advice.hidden));
        help.dataset.action = 'mic-help';
        help.setAttribute('aria-controls', advice.id);
        showHelp(!!call.showMicHelp);
        row.prepend(help);
        this.stateBar.append(advice);
      } else {
        const select = node('select', '', 'retry-input');
        select.setAttribute('aria-label', 'Microphone');
        select.hidden = true;
        const choose = button('Choose input', () => {
          select.hidden = !select.hidden;
          choose.setAttribute('aria-expanded', String(!select.hidden));
          if (!select.hidden) select.focus();
        });
        choose.hidden = true;
        choose.setAttribute('aria-expanded','false');
        row.prepend(choose);
        this.stateBar.append(select);
        select.onchange = () => { call.inputId = call.mic.value = select.value; };
        navigator.mediaDevices?.enumerateDevices?.().then(devices => {
          if (!select.isConnected) return;
          const inputs = devices.filter(d => d.kind === 'audioinput' && d.deviceId && !['default','communications'].includes(d.deviceId));
          const choices = inputs.filter(d => d.deviceId !== call.mic.value);
          if (!choices.length || !call.mic.value && inputs.length < 2) return;
          select.append(new Option('System default', ''), ...inputs.map((d,i) => new Option(d.label || 'Microphone ' + (i+1), d.deviceId)));
          select.value = call.mic.value;
          choose.hidden = false;
        }).catch(() => {});
      }
    } else if (issue === 'unplug') {
      banner('micoff', 'warn', call.lostDevice + ' disconnected · mic off', 'Listening only. Turn on a mic to speak.');
      const row = node('div', '', 'banner-actions');
      let chosen = null, displayed = null;
      const current = () => row.isConnected && this.call === call && call.micIssue === issue && call.listening;
      const lookup = devices => chosen == null ? knownDefaultInput(devices)
        : devices.find(d => d.kind === 'audioinput' && d.deviceId === chosen && d.label);
      const paint = devices => {
        if (!current()) return;
        displayed = lookup(devices);
        use.hidden = !displayed;
        if (displayed) use.textContent = 'Turn on ' + displayed.label;
      };
      const use = button('', async () => {
        if (!current() || !displayed || call.activation || call.busy) return;
        const target = displayed;
        use.disabled = true;
        try {
          const devices = await navigator.mediaDevices.enumerateDevices();
          const found = lookup(devices);
          if (!current() || target !== displayed) return;
          if (found?.deviceId !== target.deviceId || found.label !== target.label) {
            paint(devices);
            this.micFeedback('Microphone changed. Check the input and try again.');
            return;
          }
          if (this.micBlock()) return this.micFeedback(this.micBlock());
          call.mic.value = call.inputId = target.deviceId;
          call.replacement = chosen == null ? target : null;
          await retry();
        } catch { this.micFeedback('Couldn’t check your microphone. Choose an input.'); }
        finally { use.disabled = false; }
      });
      use.dataset.action = 'turn-on-mic';
      use.hidden = true;
      const choose = button('Choose input', () => this.openDevicePicker?.(call, false));
      choose.classList.add('ghost');
      row.append(use, choose);
      this.stateBar.append(row);
      call.recoveryInput = id => {
        if (id !== undefined) chosen = id || null;
        if (current()) navigator.mediaDevices.enumerateDevices().then(paint).catch(() => { use.hidden = true; });
      };
      call.recoveryInput();
    } else if (issue === 'failed') {
      const body = banner('x', 'err', 'Couldn’t reconnect to ' + call.name, this.failure(call).text);
      const row = node('div', '', 'banner-actions');
      const again = button('Retry', () => this.retryNow(call));
      again.dataset.action = 'retry-call';
      const leave = button('Leave', () => this.endCall());
      leave.classList.add('ghost');
      row.append(again, leave);
      body.append(row);
    } else {
      this.stateBar.classList.add('st1');
      const label = node('span', issue === 'retry' ? 'Reconnecting…' : issue === 'unstable' ? 'Unstable connection' : 'Connecting to ' + call.name + '…',
        issue === 'connecting' ? 'shimmer' : 'state-word');
      const small = node('small', issue === 'retry' ? (this.waitingForHost(call) ? 'waiting for the server' : call.attempt ? 'attempt ' + call.attempt + ' of 5' : '')
        : issue === 'unstable' ? call.lossText : '', 'mono');
      this.stateBar.append(signalBars(issue === 'retry' ? 'retry' : issue === 'unstable' ? 'unstable' : 'connecting'), label, small);
      if (issue === 'connecting') {
        const started = call.since || Date.now();
        const tick = () => {
          const text = Math.floor((Date.now() - started) / 1000) + ' s';
          if (small.textContent !== text) small.textContent = text;
        };
        tick();
        this.stateClock = setInterval(tick, 1000);
      }
    }
  }

  // What went wrong with the call's media path, in words (failureText).
  failure(call) {
    const seconds = Math.max(1, Math.round(((call.failedAt || Date.now()) - (call.since || call.failedAt || Date.now())) / 1000));
    return failureText(call.failKind || 'path', call.failError, seconds);
  }

  redraw() {
    if (this.life.signal.aborted) return;
    this.refreshMicTests();
    this.rooms.forEach((room) => this.drawRoom(room));
    this.drawStage();
    this.onStateChange?.();
    this.reportDesktopVoice();
    this.publishMuteState();
  }

  // Resolves true once the call is connected (or listening), false if it
  // ends first: cancelled setup, refused mic, failed connection.
  join(channel, mode = 'mic') {
    if (this.call?.channel === channel) return this.call.settled.promise;
    if (mode === 'setup') {
      this.openRoom?.(channel);
      return this.showJoin(channel, true)?.promise ?? Promise.resolve(false);
    }
    return this.startVoiceJoin(channel, mode);
  }

  // Starts the call immediately: an open prompt closes first, and a prompt
  // for this room settles with the call's outcome.
  confirmJoin(channel, mode, transfer = null, options = undefined) {
    this.joinCheck = null;
    const prompt = this.prompt;
    if (prompt) {
      this.prompt = null;
      prompt.life.abort();
      this.joinArea.replaceChildren();
    }
    this.joinDismissed = channel;
    const started = this.beginCall(channel, mode, transfer, options);
    if (prompt?.channel === channel) started.then(prompt.result.done);
    else prompt?.result.done(false);
    return started;
  }

  choiceKey(channel) {
    return ['noise.join', this.store.pin || location.host, this.memberId, channel].join('.');
  }

  rememberJoinChoice(mode) {
    if (mode !== 'mic' && mode !== 'listen') return;
    this.sessionJoinChoice = mode;
    try { localStorage.setItem('noise.voice.join.v1', mode); } catch {}
  }

  // W238: device-level saved join choice. Keeps any existing per-room or
  // legacy Voice & audio choice so returning people never see the first-time card.
  savedDeviceJoinChoice(channel = null) {
    try {
      const device = localStorage.getItem('noise.voice.join.v1');
      if (device === 'mic' || device === 'listen') return device;
    } catch {}
    if (this.sessionJoinChoice === 'mic' || this.sessionJoinChoice === 'listen') return this.sessionJoinChoice;
    if (channel != null) {
      const roomChoice = this.savedJoinChoice(channel);
      if (roomChoice) return roomChoice;
    }
    // Saving any audio setting also stored the old default, mic. Only listen
    // was certainly chosen, so mic there is no consent to open one.
    try {
      if (JSON.parse(localStorage.getItem('noise.web.media.v1') || 'null')?.joinMode === 'listen') return 'listen';
    } catch {}
    return null;
  }

  // W238: one-click join from every entry point. First join per device asks
  // once; later joins use the last choice; moving rooms keeps mic/mute/deafen.
  // An explicitMode ('mic' | 'listen') comes from the room's right-click menu.
  joinExplicit(channel, explicitMode = null) {
    if (this.call?.channel === channel) return this.call.settled.promise;
    if (this.joinCheck?.channel === channel && this.joinCheck.mode === explicitMode) return this.joinCheck.promise;
    this.joinCheck = null;
    if (this.joinBlocked?.(channel)) { this.showJoin(channel); return Promise.resolve(false); }
    const room = this.rooms.get(channel);
    if (!room || room.unavailable) return Promise.resolve(false);
    if (explicitMode === 'mic' || explicitMode === 'listen') {
      this.rememberJoinChoice(explicitMode);
      return this.startVoiceJoin(channel, explicitMode);
    }
    if (this.call) {
      const mode = this.call.listening ? 'listen' : 'mic';
      const devices = mode === 'mic' ? this.keptInput(this.call.mic.value) : undefined;
      return this.startVoiceJoin(channel, mode, { keepCallState: true, devices });
    }
    const saved = this.savedDeviceJoinChoice(channel);
    if (!saved) {
      return this.showJoin(channel, true)?.promise ?? Promise.resolve(false);
    }
    return this.startVoiceJoin(channel, saved);
  }

  // Moving keeps the microphone in use, also one chosen for this call only.
  keptInput(inputId) {
    return inputId != null && inputId !== (this.preferences?.inputId ?? '') ? { inputId, inputChosen: true } : undefined;
  }

  startVoiceJoin(channel, mode, { keepCallState = false, devices } = {}) {
    const id = devices?.inputChosen ? devices.inputId : this.preferences?.inputId;
    if (mode === 'mic' && id && id !== 'default' && !devices?.replacement) {
      return this.checkSavedMic(channel, id, { keepCallState, devices });
    }
    return this.confirmJoin(channel, mode, null, { keepCallState, devices });
  }

  checkSavedMic(channel, id, { keepCallState = false, devices: chosenDevices } = {}) {
    const prevCall = this.call;
    const check = { channel, mode: keepCallState ? null : 'mic', promise: null };
    this.joinCheck = check;
    const run = (async () => {
      let devices = [];
      try { devices = await navigator.mediaDevices.enumerateDevices(); } catch {}
      if (this.joinCheck !== check || this.life?.signal.aborted || this.call?.channel === channel ||
          this.call !== prevCall || (!chosenDevices?.inputChosen && this.preferences?.inputId !== id)) return false;
      this.joinCheck = null;
      if (!supportsInputSelection()) devices = [];
      if (devices.some(d => d.kind === 'audioinput' && d.deviceId === id)) {
        return this.confirmJoin(channel, 'mic', null, { keepCallState, devices: chosenDevices });
      }
      // W135: missing or withheld device identity is never consent to a different mic.
      const room = this.rooms.get(channel);
      if (!room || room.unavailable || this.joinBlocked?.(channel)) return false;
      this.dismissJoin();
      const life = new AbortController();
      const result = settleable();
      const card = node('section', '', 'join-prompt');
      const status = node('div', '', 'join-route-note');
      status.setAttribute('role', 'status');
      const cancel = button('Cancel', () => this.dismissJoin(true));
      const listen = button('Listen only', () => {
        this.confirmJoin(channel, 'listen', null, { keepCallState });
      });
      listen.dataset.action = 'listen-only';
      const checkDevices = button('Check devices', () => {
        if (life.signal.aborted) return;
        this.prompt = null;
        life.abort();
        const next = this.showJoin(channel, true, { openDevices: true });
        if (!next) return result.done(false);
        next.promise.then(result.done);
      });
      const choose = node('select');
      choose.setAttribute('aria-label', 'Choose input');
      const confirm = button('', async () => {
        const selected = replacement?.deviceId || choose.value;
        if (!selected || confirm.disabled) return;
        confirm.disabled = true;
        let list = [];
        try { list = await navigator.mediaDevices.enumerateDevices(); } catch {}
        if (life.signal.aborted) return;
        const current = replacement ? knownDefaultInput(list)
          : list.find(d => d.kind === 'audioinput' && d.deviceId === selected);
        if (current?.deviceId !== selected || (!replacement && choose.value !== selected) ||
            (replacement && current.label !== replacement.label)) {
          render(list, 'That microphone changed. Check your input again.');
          (choose.hidden ? cancel : choose).focus();
          return;
        }
        const blocked = this.micBlock();
        if (blocked) {
          confirm.disabled = false;
          status.textContent = blocked;
          cancel.focus();
          return;
        }
        this.rememberJoinChoice('mic');
        this.confirmJoin(channel, 'mic', null, { keepCallState, devices: { ...(chosenDevices || {}), inputId: selected, replacement } });
        this.stage.focus();
      });
      confirm.dataset.action = 'confirm-voice';
      let replacement;
      function render(list, explanation = 'Saved microphone unavailable. Your mic is off.') {
        status.textContent = explanation;
        replacement = knownDefaultInput(list);
        const inputs = list.filter(d => d.kind === 'audioinput' && d.deviceId &&
          d.deviceId !== 'default' && d.deviceId !== 'communications');
        choose.replaceChildren(new Option('Choose input', ''));
        for (const [i, device] of inputs.entries()) choose.add(new Option(device.label || 'Microphone ' + (i + 1), device.deviceId));
        choose.hidden = !!replacement || !inputs.length;
        confirm.hidden = !replacement && !inputs.length;
        checkDevices.hidden = !confirm.hidden || !supportsInputSelection();
        confirm.disabled = !replacement;
        confirm.textContent = replacement ? 'Join with ' + replacement.label : 'Join with mic';
        if (confirm.hidden) status.textContent += ' Connect a microphone or check site permissions.';
      }
      choose.onchange = () => { confirm.disabled = !choose.value; };
      const actions = node('div', '', 'join-actions join-missing');
      actions.append(cancel, listen, checkDevices, confirm);
      render(devices);
      card.append(node('h3', 'Join ' + room.name), status, choose, actions);
      card.onkeydown = event => {
        if (event.key !== 'Escape' || composing(event)) return;
        event.preventDefault();
        event.stopPropagation();
        cancel.click();
      };
      this.joinArea.replaceChildren(card);
      this.prompt = { channel, result, confirm: cancel, life };
      this.focusJoin(cancel);
      return result.promise;
    })();
    check.promise = run;
    return run;
  }

  savedJoinChoice(channel) {
    try {
      const choice = localStorage.getItem(this.choiceKey(channel));
      if (choice === 'listen' || choice === 'mic') return choice;
    } catch {}
    return null;
  }

  joinChoice(channel) {
    return this.savedDeviceJoinChoice(channel) || 'mic';
  }

  dismissJoin(restore = false) {
    this.joinCheck = null;
    const prompt = this.prompt;
    if (!prompt) return;
    this.prompt = null;
    this.joinDismissed = prompt.channel;
    prompt.life.abort();
    prompt.result.done(false);
    this.joinArea.replaceChildren();
    if (restore) {
      this.drawStage();
      ((!this.viewerBar.hidden && this.viewerBar.querySelector('button')) || this.joinArea.querySelector('button') || this.stage).focus();
    }
  }

  // W238: compact first-join card per device (Join with mic, Listen only, Check devices).
  showJoin(channel, focus = false, { openDevices = false } = {}) {
    const room = this.rooms.get(channel);
    if (!room || room.unavailable || this.call?.channel === channel) return;
    if (this.prompt?.channel === channel) {
      if (openDevices) this.joinArea.querySelector('[data-action=check-devices]')?.click();
      else if (focus) this.focusJoin(this.prompt.confirm);
      return this.prompt.result;
    }
    // No permission to connect here (rc.4): why, instead of the choices.
    const blocked = this.joinBlocked?.(channel);
    if (blocked) {
      this.dismissJoin();
      const card = node('section', '', 'join-prompt is-blocked');
      card.setAttribute('role', 'status');
      card.dataset.action = 'join-blocked';
      const title = node('h3', 'Join ' + room.name);
      title.prepend(svgIcon('lock', 's'));
      card.append(title, node('p', blocked));
      this.joinArea.replaceChildren(card);
      return null;
    }
    this.dismissJoin();
    const life = new AbortController();
    const result = settleable();
    const form = node('section', '', 'join-prompt join-first');
    form.setAttribute('aria-labelledby', 'join-heading');
    const heading = node('h3', 'Join ' + room.name);
    heading.prepend(svgIcon('vol', 's'));
    heading.id = 'join-heading';
    const closeBtn = iconButton('Close', 'x', () => this.dismissJoin(true));
    closeBtn.classList.add('icon-button', 'join-close');
    closeBtn.dataset.action = 'close-join';
    const header = node('div', '', 'join-heading');
    header.append(heading, closeBtn);
    const pending = { inputId: this.preferences?.inputId || '', outputId: this.outputId || '', save: false };
    let panel, devices = [], version = 0;
    const test = node('div', '', 'join-test');
    const storageError = node('span', '', 'join-storage-error');
    storageError.setAttribute('role', 'alert');
    const paint = () => {
      if (!pending.outputChosen) pending.outputId = this.call?.joinOutputId != null
        ? this.preferences?.outputId || '' : this.outputId || '';
      check.textContent = pending.save && (pending.inputChosen || pending.outputChosen)
        ? 'Check devices · Save defaults' : 'Check devices';
      panel?.render(devices);
    };
    const refresh = async () => {
      const request = ++version;
      let list = [];
      try { list = await navigator.mediaDevices.enumerateDevices(); } catch {}
      if (request !== version || life.signal.aborted) return;
      devices = list;
      pending.availableInputs = devices.filter(d => d.kind === 'audioinput').map(d => d.deviceId);
      paint();
    };
    const startWith = (mode) => {
      const reason = this.joinBlocked?.(channel);
      if (reason) { this.announce?.(reason); return; }
      if (mode === 'mic' && pending.inputId && !supportsInputSelection()) {
        storageError.textContent = 'This browser can’t select the saved microphone. Join in Listen only.';
        return;
      }
      this.rememberJoinChoice(mode);
      if (mode === 'mic' && !pending.inputChosen && pending.inputId && pending.inputId !== 'default') {
        const next = this.checkSavedMic(channel, pending.inputId, { devices: pending });
        next.then(result.done);
        return;
      }
      this.confirmJoin(channel, mode, null, { devices: pending });
      this.stage.focus();
    };
    const joinMic = labelButton('Join with mic', 'mic', () => startWith('mic'));
    joinMic.classList.add('btn-accent', 'join-choice-btn');
    joinMic.dataset.action = 'confirm-voice';
    const joinListen = labelButton('Listen only', 'head', () => startWith('listen'));
    joinListen.classList.add('btn', 'join-choice-btn');
    joinListen.dataset.action = 'listen-only';
    const check = button('Check devices', () => {
      this.joinCheck = null;
      const session = new AbortController();
      life.signal.addEventListener('abort', () => session.abort(), { signal: session.signal });
      panel = joinDeviceCheck(this, pending, session.signal, refresh);
      const back = button('Done', () => {
        session.abort();
        panel = null;
        test.replaceChildren();
        back.remove();
        form.classList.remove('is-checking');
        closeBtn.hidden = choicesWrap.hidden = false;
        paint();
        joinMic.focus();
      });
      back.dataset.action = 'test-done';
      header.append(back);
      form.classList.add('is-checking');
      test.append(panel.panel);
      closeBtn.hidden = choicesWrap.hidden = true;
      panel.render(devices);
      panel.focus(back);
      refresh();
    });
    check.classList.add('join-check-link');
    check.dataset.action = 'check-devices';
    const choicesWrap = node('div', '', 'join-first-actions');
    choicesWrap.append(joinMic, joinListen, check, storageError);
    form.append(header, choicesWrap, test);
    form.onkeydown = e => {
      if (composing(e) || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
      if (e.repeat && (e.key === 'Enter' || e.key === ' ')) {
        e.preventDefault();
        e.stopPropagation();
        return;
      }
      if (e.key === 'Escape') {
        if (choicesWrap.hidden) header.querySelector('[data-action=test-done]')?.click();
        else closeBtn.click();
      } else if (!choicesWrap.hidden && e.key === 'Enter' && (e.target === form || e.target === heading)) {
        joinMic.click();
      } else return;
      e.stopPropagation();
      e.preventDefault();
    };
    this.joinArea.replaceChildren(form);
    this.prompt = { channel, result, confirm: joinMic, life, showLive: () => panel?.showLive() };
    paint();
    refresh();
    navigator.mediaDevices?.addEventListener?.('devicechange', refresh, { signal: life.signal });
    const unsubscribe = this.profiles?.subscribe?.(refresh);
    if (unsubscribe) life.signal.addEventListener('abort', unsubscribe, { once: true });
    if (openDevices) check.click();
    else if (focus) this.focusJoin(joinMic);
    return result;
  }

  // Entering a room focuses its join control without scrolling: the room's
  // heading, people and live preview stay in view above the prompt.
  focusJoin(control) {
    const top = this.stage.scrollTop;
    control.focus({preventScroll:true});
    if (this.stage.classList.contains('room-preview')) this.stage.scrollTop = 0;
    else this.stage.scrollTop = top;
  }

  beginCall(channel, mode, transfer = null, { followingMove = false, moveFrom = null, keepCallState = false, devices } = {}) {
    if (this.networkOffline) return Promise.resolve(false);
    const room = this.rooms.get(channel);
    if (!room || room.unavailable) return Promise.resolve(false);
    const blocked = this.joinBlocked?.(channel, followingMove && moveFrom != null ? { ignoreChannel: moveFrom } : undefined);
    if (blocked) { this.announce?.(blocked); return Promise.resolve(false); }
    clearTimeout(this.offlineGraceTimer);
    this.offlineGraceTimer = null;
    clearTimeout(this.pendingMoveTimer);
    this.pendingMoveTimer = null;
    this.pendingMove = null;
    this.failedMove = null;
    this.interruptedCall = null;
    this.privateTester?.stop();
    const prevMuted = this.call ? !!this.call.muted : !!this.premuted;
    if (this.call) this.endCall();
    else this.drawRejoinBar();
    if (keepCallState) this.premuted = prevMuted;
    this.notice.textContent = '';
    const call = this.call = {
      channel, name: room.name, listeners: new Map(), connected: false, mode: this.preferences?.transmit ?? 'vad', gain: (this.preferences?.micGain ?? 100)/100,
      transfer, muted: !!this.premuted || transfer?.mode === 'muted', pressed: false, life: new AbortController(), settled: settleable(),
      mic: { value: devices?.inputId ?? this.preferences?.inputId ?? '' }, echo: { checked: !!this.preferences?.echo },
      replacement: devices?.replacement,
      net: '', micIssue: '', attempt: 0, since: null, followingMove: !!followingMove, moveFrom,
    };
    // Block Setup before any output request, microphone prompt or negotiation.
    // The pending call does not own tray controls until it connects.
    this.reportDesktopVoice();
    call.inputId = call.mic.value;
    // Show Connecting… and Leave immediately so slow connections or pending
    // permission prompts can be cancelled right away.
    if (this.voiceBar && this.callDock) this.drawCall(call);
    const start = () => {
      if (this.call !== call) return;
      if (mode === 'listen') this.listen(call);
      else this.capture(call);
      this.redraw();
    };
    if (devices?.outputChosen) {
      call.joinOutputId = devices.outputId;
      const fail = () => {
        if (this.call !== call) return;
        this.endCall();
        this.announce('Couldn’t use that speaker. Check your devices and join again.');
      };
      this.setOutput(devices.outputId, {remember:false}).then(ok => {
        if (ok === false || this.outputPaused || this.outputId !== devices.outputId) fail();
        else start();
      }, fail);
    } else start();
    if (devices?.save) call.settled.promise.then(joined => {
      if (!joined || this.call !== call || call.micIssue || (mode === 'mic' && call.listening)) return;
      const input = devices.inputChosen && call.mic.value === devices.inputId &&
        (mode === 'mic' || !devices.inputId || devices.availableInputs?.includes(devices.inputId));
      const output = devices.outputChosen && !this.outputPaused && this.outputId === devices.outputId;
      if ((!input && !output) || !this.preferences) return;
      // The settings writer persists one local record. Save the pair together
      // and leave both previous defaults intact when storage is full.
      const previous = {inputId:this.preferences.inputId, outputId:this.preferences.outputId};
      if (input) this.preferences.inputId = devices.inputId;
      if (output) this.preferences.outputId = devices.outputId;
      if (this.onVoiceChange?.() === false) {
        Object.assign(this.preferences, previous);
        this.micFeedback('Couldn’t save your device defaults. These choices apply to this call only.');
      } else if (output) {
        call.joinOutputId = null;
      }
    });
    return call.settled.promise;
  }

  // Connection state of the media path. `connecting` and `retry` start the
  // 30 s no-reply deadline; recovery clears it.
  setNet(call, net) {
    if (this.call !== call || call.net === net) return;
    const was = call.net;
    call.net = net;
    this.reportDesktopVoice();
    if (call.joinedOnce && (net === 'retry' || net === 'failed') && !call.lostCue) {
      call.lostCue = true;
      call.cueRoster = null;
      this.cue('lost');
    } else if (call.lostCue && net === '' && call.connected) {
      call.lostCue = false;
      call.cueRoster = null;
      this.cue('restored');
    }
    if (net === 'connecting' || net === 'retry') {
      call.since ??= Date.now();
      if (!call.deadline) call.deadline = setTimeout(() => this.deadlineReached(call), 30000);
    } else if (net !== 'failed') {
      clearTimeout(call.deadline);
      call.deadline = null;
      // Recovered: the next final failure starts the backoff over.
      if (net === '') { call.since = null; call.attempt = 0; call.failures = 0; }
    }
    if (net === 'connecting') this.announce('Connecting to ' + call.name);
    else if (net === 'retry') this.announce('Reconnecting to ' + call.name);
    else if (net === 'failed') this.announce('Couldn’t reconnect to ' + call.name);
    else if (net === 'unstable') this.announce('Unstable connection');
    else if (net === '' && was !== 'unstable') this.announce((call.listening ? 'Listening only in ' : 'Voice connected to ') + call.name);
    else if (net === '') this.announce('Connection stable');
    this.drawIssue();
    call.updateConnection?.();
    this.onStateChange?.();
  }

  // The 30 s with no reply ran out. While the host itself is unreachable
  // the call keeps waiting for it (it rejoins once the host answers);
  // otherwise this is the final failure.
  deadlineReached(call) {
    if (this.call !== call) return;
    call.deadline = null;
    if (this.waitingForHost(call)) {
      call.deadline = setTimeout(() => this.deadlineReached(call), 30000);
      return;
    }
    this.failCall(call);
  }

  // The host is down or restarting (the event stream or the last probe
  // could not reach it), not the media path alone.
  waitingForHost(call) {
    return this.hostDown || call.hostOk === false;
  }

  // The event stream reached the host again, or lost it.
  hostReachability(reachable) {
    // A heartbeat can beat the room list. Only a validated refresh may
    // disarm the offline timer and start the next connection.
    if (reachable && this.networkOffline) return;
    const was = this.hostDown;
    this.hostDown = !reachable;
    if (this.hostDown) this.reportQuality?.pause?.();
    const call = this.call;
    if (!call || was === this.hostDown) return;
    if (this.hostDown) {
      call.hostOk = false;
      // No stale round trip or green bars while the host is gone.
      if (call.connected && (!call.net || call.net === 'unstable')) this.setNet(call, 'retry');
      this.paintStatus(call);
      return;
    }
    call.hostOk = true;
    if (call.net === 'failed') { this.retryNow(call); return true; }
    if (call.net === 'retry' || call.net === 'connecting') {
      // Rejoin now rather than at the next backoff step.
      clearTimeout(call.retry);
      this.reconnect(call);
      return true;
    }
    return false;
  }

  // Consolidated browser offline handler: hold a 5 s grace window matching ICE
  // disconnect so brief network blips do not tear down voice or shares at once.
  // If offline persists past the grace window, stop active capture/transports
  // while preserving room intent and mute state for explicit rejoin after
  // online host validation.
  handleOffline() {
    if (this.networkOffline) return;
    this.networkOffline = true;
    this.screenShare?.setNetworkOffline?.(true);
    this.hostReachability(false);
    if (this.interruptedCall?.validated) {
      this.interruptedCall.validated = false;
      this.drawIssue();
      this.drawRejoinBar();
    }
    if (!this.call && !this.pendingMove && !this.watching.size && !this.screenShare?.active) return;
    clearTimeout(this.offlineGraceTimer);
    const timer = setTimeout(() => {
      if (this.offlineGraceTimer === timer) this.expireOfflineGrace();
    }, this.offlineGraceMs);
    this.offlineGraceTimer = timer;
  }

  expireOfflineGrace() {
    this.offlineGraceTimer = null;
    if (!this.networkOffline) return;
    const call = this.call;
    const share = this.screenShare?.active;
    if (this.pendingMove) {
      this.setMoveFailure(this.pendingMove, 'You went offline before the move finished.', {
        canRetry: true,
        release: false,
      });
    }
    if (call && !this.callSleep?.sleeping(call)) {
      this.interruptedCall = {
        channel: call.channel,
        name: call.name,
        wasListening: !!call.listening,
        wasMuted: !!call.muted,
        wasDeafened: !!this.deafened,
        hadMic: !call.listening,
        hadShare: share?.channel === call.channel ? { channel: call.channel, title: share.title || null } : null,
        interruptedAt: Date.now(),
        validated: false,
      };
      this.premuted = !!call.muted;
    }
    if (share) this.screenShare.stop();
    if (call) this.endCall({ preserveInterrupted: true });
    for (const key of [...this.watching.keys()]) this.stopWatch(key);
    this.drawIssue();
    this.drawRejoinBar();
  }

  // Called only after the host has validated the session and accessible rooms
  // after coming back online. Cancels any pending offline grace teardown, or
  // promotes a preserved room intent to an explicit consent rejoin prompt.
  handleOnlineValidated(accessibleVoiceIds, { authoritative = false, pass = null } = {}) {
    clearTimeout(this.offlineGraceTimer);
    this.offlineGraceTimer = null;
    const wasOffline = this.networkOffline;
    this.networkOffline = false;
    this.screenShare?.setNetworkOffline?.(false);
    const isAllowed = (channel) => Array.isArray(accessibleVoiceIds) && accessibleVoiceIds.includes(channel);
    if (this.screenShare?.active && !isAllowed(this.screenShare.active.channel)) {
      this.screenShare.stop();
    }
    if (this.call && (!isAllowed(this.call.channel) || this.rooms.get(this.call.channel)?.unavailable)) {
      this.endCall();
    }
    if (this.pendingMove) {
      const dest = this.rooms.get(this.pendingMove.to);
      if (dest && !dest.unavailable && isAllowed(this.pendingMove.to)) {
        this.completePendingMove();
      } else if (authoritative && (pass == null || pass > (this.pendingMove.refreshBaseline ?? -1))) {
        if (!isAllowed(this.pendingMove.to)) {
          this.setMoveFailure(this.pendingMove, 'That voice channel is no longer available.', {
            canRetry: false,
            release: true,
          });
        } else if (dest?.unavailable) {
          this.setMoveFailure(this.pendingMove, 'Room presence is unavailable. Try again.', {
            canRetry: true,
            release: true,
          });
        }
      }
    }
    const reconnected = this.hostReachability(true);
    if (wasOffline && this.call?.connected && this.call.net !== 'failed') {
      if (!reconnected) {
        const room = this.rooms.get(this.call.channel);
        if (room) this.syncMics(room);
      }
      this.publishMuteState();
      this.reportDecoders(this.call);
    }
    this.callSleep?.update();
    const ic = this.interruptedCall;
    if (!ic) return;
    const allowed = isAllowed(ic.channel);
    const room = this.rooms.get(ic.channel);
    // A temporary share in a different room must not erase the rejoin
    // choice. Only invalidate the room here if access was actually lost.
    if (!allowed || !room || room.unavailable || this.joinBlocked?.(ic.channel, {accessOnly:true})) {
      this.interruptedCall = null;
      this.drawIssue();
      this.drawRejoinBar();
      return;
    }
    const wasValidated = !!ic.validated;
    const renamed = room.name && room.name !== ic.name;
    if (renamed) ic.name = room.name;
    ic.validated = true;
    if (!wasValidated) this.announce?.('Back online. Rejoin ' + ic.name + ' when ready.');
    if (!wasValidated || renamed) this.drawIssue();
    if (!wasValidated || renamed || !this.voiceBar.querySelector?.('.rejoin-card')) this.drawRejoinBar();
  }

  dismissInterruptedCall() {
    this.interruptedCall = null;
    this.drawIssue();
    this.drawRejoinBar();
  }

  // Explicit user consent to rejoin an interrupted call after online
  // validation. Preserves mute state and never auto-restarts screen sharing.
  rejoinInterrupted(consent) {
    const ic = this.interruptedCall;
    if (!ic || !ic.validated || this.networkOffline) return Promise.resolve(false);
    if (!['listen', 'muted', 'mic'].includes(consent)) return Promise.resolve(false);
    const room = this.rooms.get(ic.channel);
    if (!room || room.unavailable) {
      this.dismissInterruptedCall();
      return Promise.resolve(false);
    }
    const blocked = this.joinBlocked?.(ic.channel);
    if (blocked) {
      this.announce?.(blocked);
      return Promise.resolve(false);
    }
    this.interruptedCall = null;
    this.drawIssue();
    this.drawRejoinBar();
    const reconnect = mode => {
      const joined = this.confirmJoin(ic.channel, mode);
      if (this.call) this.call.fromInterruption = true;
      return joined;
    };
    if (consent === 'listen') {
      this.premuted = !!ic.wasMuted;
      return reconnect('listen');
    }
    if (consent === 'muted') {
      this.premuted = true;
      return reconnect('mic');
    }
    this.premuted = false;
    return reconnect('mic');
  }

  drawRejoinBar() {
    if (this.call) return;
    const moveKind = this.pendingMove ? 'pending' : this.failedMove ? 'failed' : null;
    if (moveKind) {
      const spec = this.moveBannerSpec(moveKind, moveKind === 'pending' ? this.pendingMove : this.failedMove);
      const card = node('div', '', 'vc rejoin-card');
      card.dataset.moveState = moveKind;
      const top = node('div', '', 'vc-top');
      const st = node('div', '', 'st');
      st.append(node('b', spec.title), node('small', spec.shortDetail));
      top.append(st);
      const btns = node('div', '', 'vc-btns');
      for (const item of spec.actions) {
        const btn = button(item.label, item.run);
        btn.dataset.action = item.action;
        btns.append(btn);
      }
      card.append(top, btns);
      this.replaceVoiceBar(card);
      return;
    }
    const ic = this.interruptedCall;
    if (!ic?.validated) {
      if (this.voiceBar.querySelector?.('.rejoin-card')) this.replaceVoiceBar();
      return;
    }
    const card = node('div', '', 'vc rejoin-card');
    const top = node('div', '', 'vc-top');
    const st = node('div', '', 'st');
    st.append(
      node('b', 'Rejoin ' + ic.name + '?'),
      node('small', ic.wasListening ? 'Listening only' : ic.wasMuted ? 'Mic stays muted' : 'Choose mic state'),
    );
    top.append(st);
    const btns = node('div', '', 'vc-btns');
    if (ic.wasListening) {
      const listenBtn = button('Listen', () => this.rejoinInterrupted('listen'));
      listenBtn.dataset.action = 'rejoin-listen';
      btns.append(listenBtn);
    } else if (ic.wasMuted) {
      const mutedBtn = button('Rejoin muted', () => this.rejoinInterrupted('muted'));
      mutedBtn.dataset.action = 'rejoin-muted';
      btns.append(mutedBtn);
    } else {
      const mutedBtn = button('Rejoin muted', () => this.rejoinInterrupted('muted'));
      mutedBtn.dataset.action = 'rejoin-muted';
      const micBtn = button('Resume mic', () => this.rejoinInterrupted('mic'));
      micBtn.dataset.action = 'rejoin-mic';
      btns.append(mutedBtn, micBtn);
    }
    const dismissBtn = button('Dismiss', () => this.dismissInterruptedCall());
    dismissBtn.dataset.action = 'rejoin-dismiss';
    btns.append(dismissBtn);
    card.append(top, btns);
    this.replaceVoiceBar(card);
  }

  // Receivers and the publisher are both the call's media path. Once every
  // part that should run is up, a connecting or reconnecting call is fine.
  checkHealth(call) {
    if (this.call !== call || !['connecting', 'retry'].includes(call.net)) return;
    // A connected ICE peer can outlive a restarted host. Wait until the
    // pending presence check confirms the old microphone before resetting
    // retry counters or announcing recovery.
    if (call.verifyingPublisher && call.verifyingPublisher === call.publisher && !call.listening) return;
    const sending = call.listening || call.publisherUp;
    const receiving = [...call.listeners.values()].every(l => l.connected);
    if (sending && receiving) this.setNet(call, '');
  }

  // Prepare local audio first. Only the user's join/switch may claim the
  // room. Every later publisher (including reconnects) uses that same ID.
  async claimVoice(call, listening) {
    if (!call.claiming) call.claiming = this.onClaimVoice(call, listening);
    const accepted = await call.claiming;
    if (this.call !== call) return false;
    if (!accepted) {
      const moveCall = call.followingMove ? call : null;
      this.endCall({ moved: true, suppressRoomChange: !!moveCall });
      if (moveCall) {
        this.recordMoveFailure(moveCall, 'Your voice connection couldn’t be claimed. Try again.', { canRetry: true });
      } else {
        this.announce('Couldn’t join voice. Check the current call and try again.');
      }
    }
    return accepted;
  }

  micDeniedNotice(call) {
    // When the stage is in view its banner already has Help and Try again.
    this.micToast?.remove();
    if (this.stateBar.checkVisibility() && this.stateBar.querySelector('[data-action=mic-help]')) return;
    this.micToast = toast('mic', 'Microphone blocked', 'Listening only in ' + call.name, 'Help', () => {
      if (this.call !== call || call.micIssue !== 'denied') return;
      call.showMicHelp = true;
      if (document.body.dataset.layout === 'phone') document.activeElement?.blur();
      this.openRoom?.(call.channel);
      requestAnimationFrame(() => {
        const help = this.stateBar.querySelector('[data-action=mic-help]');
        if (help?.getAttribute('aria-expanded') === 'false') help.click();
        help?.focus();
      });
    });
  }

  listen(call, micIssue = '') {
    if (this.onClaimVoice && !call.voiceId) {
      if (call.transfer && !call.transfer.reload && micIssue) {
        this.endCall({ moved: true });
        this.announce('Microphone unavailable. The call stayed on your other device.');
        return;
      }
      // A host event can queue a renewal before the claim's continuation.
      // It must see the listener state even in that interval.
      call.listening = true;
      this.claimVoice(call, true).then(ok => { if (ok && this.call === call) this.listen(call, micIssue); });
      return;
    }
    call.connected = call.listening = true;
    this.connectedSound(call);
    if (micIssue === 'denied' && call.micIssue === 'denied') call.showMicHelp = true;
    call.micIssue = micIssue;
    call.publisherUp = false;
    call.settled.done(true);
    if (!micIssue) this.announce('Joined ' + call.name + ', listening only');
    else this.announce(micIssue === 'denied' ? micRefused() + '. Listening only.' : micIssue === 'unplug' ? call.lostDevice + ' disconnected. Microphone off.' : call.problem);
    this.onRoomChange?.();
    this.drawCall(call);
    this.redraw();
    if (micIssue === 'denied') {
      const help = this.stateBar.querySelector('[data-action=mic-help]');
      if (call.showMicHelp && help?.getAttribute('aria-expanded') === 'false') help.click();
      this.micDeniedNotice(call);
    } else if (micIssue === 'device') {
      const title = this.stateBar.querySelector('.banner b');
      if (title) title.textContent = call.problem;
    }
    const room = this.rooms.get(call.channel);
    if (room) this.syncMics(room);
    // Listening still needs the receivers: connecting until they are up.
    if (!call.net && [...call.listeners.values()].some(l => !l.connected)) this.setNet(call, 'connecting');
    else if (call.net === 'connecting') this.checkHealth(call);
  }

  requestMic(call, id) {
    return navigator.mediaDevices.getUserMedia({audio: {
      ...(id ? {deviceId: {exact: id}} : {}),
      echoCancellation: call.echo.checked, ...this.micConstraints(),
    }, video: false});
  }

  resumeMic() {
    const call = this.call;
    const ctx = call?.transmit;
    if (!call?.connected || call.listening || !call.sendTrack?.enabled ||
        (ctx?.state !== 'interrupted' && ctx?.state !== 'suspended')) return;
    const mic = call.stream?.getAudioTracks()[0];
    // Never re-request capture or override a user or system mute.
    if (mic?.enabled && !mic.muted && mic.readyState === 'live') ctx.resume().catch(() => {});
  }

  monitorMic(call, stream) {
    const track = stream.getAudioTracks()[0];
    const original = track.getSettings();
    call.stopDeviceMonitor?.();
    const lost = () => {
      if (this.call !== call || call.stream !== stream) return;
      call.stopDeviceMonitor();
      call.publishGen = (call.publishGen || 0) + 1;
      call.publisher?.close();
      call.publisher = null;
      call.sendTrack?.stop();
      stopStream(stream);
      call.nsNode?.destroy();
      call.nsNode = null;
      call.nsActive = false;
      clearInterval(call.gateTimer);
      call.gateTimer = 0;
      call.gateClock?.stop();
      call.gateClock = null;
      call.transmit?.close().catch(() => {});
      call.transmit = call.stream = call.sendTrack = call.gainNode = null;
      this.detachSpeakingProbe('self');
      this.finishActivation(call, false);
      call.lostDevice = track.label || 'Microphone';
      // The publisher is gone on purpose: nothing to reconnect.
      if (call.net === 'connecting' || call.net === 'retry') { clearTimeout(call.retry); this.setNet(call, ''); }
      this.syncAudioSession();
      call.problem = call.lostDevice + ' disconnected · mic off';
      this.listen(call, 'unplug');
    };
    const devicesChanged = async () => {
      if (!original.deviceId) return;
      try {
        const devices = await navigator.mediaDevices.enumerateDevices();
        const present = devices.some(d => d.kind === 'audioinput' && d.deviceId === original.deviceId &&
          (!original.groupId || original.groupId === d.groupId));
        if (!present) lost();
      } catch { /* The track's ended event remains available. */ }
    };
    track.onended = lost;
    if (this.macCall) track.onmute = this.macCall.report;
    track.onunmute = () => {
      if (this.call === call && call.stream === stream) this.resumeMic();
      this.macCall?.report();
    };
    navigator.mediaDevices.addEventListener('devicechange', devicesChanged);
    call.stopDeviceMonitor = () => {
      track.onended = track.onunmute = null;
      if (this.macCall) track.onmute = null;
      navigator.mediaDevices.removeEventListener('devicechange', devicesChanged);
    };
  }

  deviceControl(call, output) {
    const label = node('label',output ? 'Speaker' : 'Microphone');
    const select = node('select');
    if(output)call.outputField=select;else call.inputField=select;
    select.append(new Option('System default',''));
    const selected = () => output ? this.outputId : call.inputId ?? call.mic.value;
    navigator.mediaDevices.enumerateDevices().then(devices => {
      if (this.call !== call) return;
      const candidates = devices.filter(d => d.kind === (output ? 'audiooutput' : 'audioinput') && d.deviceId && d.deviceId !== 'default');
      select.append(...candidates.map((d,i) => new Option(d.label || (output ? 'Speaker ' : 'Microphone ') + (i+1),d.deviceId)));
      select.value = selected();
    }).catch(() => {});
    select.onchange = async () => {
      if (!output) call.popoverTester?.stop();
      select.disabled = true;
      try {
        if (output) await this.setOutput(select.value);
        else await this.setInput(select.value);
      } catch (error) {
        if (this.call === call) { select.value = selected(); this.notice.textContent = mediaError(error); }
      } finally { select.disabled = false; }
    };
    label.append(select);
    if (!output || !navigator.mediaDevices.selectAudioOutput) return label;
    // Firefox lists an output only after its own chooser granted it (V13).
    const box = node('div');
    const pick = button('Choose another speaker', async () => {
      pick.disabled = true;
      try {
        const device = await navigator.mediaDevices.selectAudioOutput();
        if (this.call !== call || !device?.deviceId) return;
        await this.setOutput(device.deviceId);
        if (![...select.options].some(o => o.value === device.deviceId)) select.add(new Option(device.label || 'Speaker', device.deviceId));
        select.value = selected();
      } catch (error) {
        if (this.call === call && !['AbortError','NotAllowedError'].includes(error.name)) this.notice.textContent = mediaError(error);
      } finally { pick.disabled = false; }
    });
    pick.classList.add('btn');
    pick.dataset.action = 'choose-output';
    box.append(label, pick);
    return box;
  }

  micBlock() {
    return this.serverMuted?.() ? 'Muted by a moderator. Mic stays off.'
      : this.deafened ? 'Undeafen first to turn on your mic.' : '';
  }

  micFeedback(message) {
    // The stage can be hidden behind chat, so use the workspace notice.
    if (this.onMicFeedback) this.onMicFeedback(message);
    else this.announce(message);
  }

  // A listener can have a prior self-mute. Only an explicit activation
  // clears it, once, after the publisher connects. Automatic device changes
  // and ordinary mic joins never enter this path.
  // `native`: the app's own shortcut, tray or menu, which work while its
  // window is hidden (V22). A browser page has to be visible (V28).
  activateMic(call, { native = false } = {}) {
    if (!call || call !== this.call || !call.connected || !call.listening || call.busy || call.activation || this.privateTester) return false;
    const blocked = this.micBlock();
    if (blocked) {
      this.micFeedback(blocked);
      return false;
    }
    const activation = call.activation = Object.assign(settleable(), { native });
    this.stateBar.querySelector('[data-action=turn-on-mic], [data-action=retry-mic]')?.setAttribute('aria-busy','true');
    void this.capture(call, activation);
    return activation.promise;
  }

  finishActivation(call, success) {
    const activation = call?.activation;
    if (!activation) return;
    call.activation = null;
    if (this.call === call) this.stateBar.querySelector('[aria-busy=true]')?.removeAttribute('aria-busy');
    if (success) {
      call.muted = this.premuted = false;
      call.micIssue = '';
      this.micToast?.remove();
      this.setSpeaking(call, false);
      this.cue('unmute');
    }
    activation.done(success);
  }

  async capture(call, activation = null) {
    if (this.call !== call || call.busy) return;
    // design: mic — a hidden browser page never turns on a mic. A move by a
    // moderator only keeps the mic as it was, so it works behind a game.
    if (document.hidden && !call.followingMove && !activation?.native) {
      if (activation) { this.finishActivation(call, false); return; }
      call.problem = 'Open Noise to turn on your microphone.';
      this.listen(call, 'device');
      return;
    }
    // design: mic — a moderator mute keeps the mic off and queues nothing.
    if (!activation && (this.serverMuted?.() || this.rooms.get(call.channel)?.serverMuted?.includes(this.memberId))) {
      this.micFeedback('Muted by a moderator. Mic stays off.');
      this.listen(call);
      return;
    }
    call.busy = true;
    this.stopPreview(call);
    try {
      if (!call.stream) {
        this.syncAudioSession('play-and-record');
        const replacement = call.replacement;
        call.replacement = null;
        const stream = await this.requestMic(call,call.mic.value);
        if (this.call !== call) { stopStream(stream); return; }
        if (activation && !activation.native && document.hidden) { stopStream(stream); throw Error('Open Noise to turn on your microphone.'); }
        if (this.serverMuted?.() || this.rooms.get(call.channel)?.serverMuted?.includes(this.memberId)) {
          stopStream(stream);
          if (activation) throw Error(this.micBlock());
          this.micFeedback('Muted by a moderator. Mic stays off.');
          this.listen(call);
          return;
        }
        call.stream = stream;
        if (activation && this.micBlock()) throw Error(this.micBlock());
        const mic = stream.getAudioTracks()[0];
        if (!mic) throw Error('The microphone produced no audio track.');
        if (replacement) {
          const current = knownDefaultInput(await navigator.mediaDevices.enumerateDevices());
          if (this.call !== call) { stopStream(stream); return; }
          if (this.micBlock()) throw Error(this.micBlock());
          const actual = mic.getSettings().deviceId;
          if (current?.deviceId !== replacement.deviceId || current.label !== replacement.label ||
              (actual && actual !== replacement.deviceId)) throw Error('Microphone changed. Choose an input and try again.');
        }
        this.monitorMic(call, stream);
      }
      const context = call.transmit = new AudioContext({ sampleRate: 48000 });
      if (this.macCall) context.onstatechange = this.macCall.report;
      const source = call.inputNode = context.createMediaStreamSource(call.stream);
      const gain = call.gainNode = context.createGain();
      gain.gain.value = call.gain;
      // gain -> high-pass -> [neural NS] -> (level tap) -> expander -> gate -> peak protection -> send
      const highpass = call.hpNode = context.createBiquadFilter();
      highpass.type = 'highpass';
      highpass.frequency.value = 10;
      const analyser = call.levelNode = context.createAnalyser();
      analyser.fftSize = 1024;
      analyser.smoothingTimeConstant = 0;
      const expander = call.expandNode = context.createGain();
      const gate = call.gateNode = context.createGain();
      const destination = context.createMediaStreamDestination();
      source.connect(gain);
      gain.connect(highpass);
      highpass.connect(analyser);
      highpass.connect(expander);
      expander.connect(gate);
      call.sendTrack = destination.stream.getAudioTracks()[0];
      call.nsNode = null;
      call.nsPending = null;
      call.nsActive = false;
      this.startGate(call);
      // Muted, deafened or push to talk apply before anything is sent.
      this.setSpeaking(call, false);
      await context.resume();
      if (this.call !== call || call.transmit !== context || !call.sendTrack) return;
      await Promise.all([this.shapeVoice(call), connectMicOutput(context, gate, destination)]);
      if (this.call !== call || call.transmit !== context || !call.sendTrack) return;
      if (activation && this.micBlock()) throw Error(this.micBlock());
      if (!activation) call.micIssue = '';
      call.listening = false;
      this.drawCall(call);
      this.connectCall(call);
    } catch (error) {
      if (this.call !== call) return;
      this.stopPreview(call);
      call.stopDeviceMonitor?.();
      stopStream(call.stream);
      call.nsNode?.destroy();
      call.nsNode = null;
      call.nsActive = false;
      clearInterval(call.gateTimer);
      call.gateTimer = 0;
      call.gateClock?.stop();
      call.gateClock = null;
      call.transmit?.close().catch(() => {});
      call.transmit = null;
      call.sendTrack?.stop();
      call.sendTrack = null;
      call.gainNode = null;
      call.stream = null;
      this.syncAudioSession();
      this.finishActivation(call, false);
      if (activation && this.micBlock()) {
        this.micFeedback(this.micBlock());
        return;
      }
      call.problem = mediaError(error);
      const retrying = document.activeElement?.dataset.action === 'retry-mic';
      this.listen(call, error.name === 'NotAllowedError' ? 'denied' : 'device');
      if (retrying) this.stateBar.querySelector('[data-action=retry-mic]')?.focus();
    } finally {
      call.busy = false;
      this.macCall?.report();
    }
  }

  stopPreview(call) {
    call.popoverTester?.stop();
  }

  connectCall(call) {
    clearTimeout(call.retry);
    clearTimeout(call.deadline);
    call.deadline = null;
    call.attempt = 0;
    call.since = null;
    call.failKind = call.failError = null;
    call.net = '';
    this.setNet(call, 'connecting');
    this.applyTransmit(call);
    this.publish(call);
  }

  cancelActivation(call, reason) {
    this.finishActivation(call, false);
    call.publishGen++;
    call.publisher?.close();
    call.publisher = null;
    call.stopDeviceMonitor?.();
    stopStream(call.stream);
    call.nsNode?.destroy();
    call.nsNode = null;
    call.nsActive = false;
    clearInterval(call.gateTimer);
    call.gateClock?.stop();
    call.gateClock = null;
    call.transmit?.close().catch(() => {});
    call.sendTrack?.stop();
    call.transmit = call.stream = call.sendTrack = call.gainNode = null;
    this.syncAudioSession();
    clearTimeout(call.retry);
    clearTimeout(call.deadline);
    call.net = '';
    this.listen(call, call.micIssue);
    this.micFeedback(reason);
  }

  failCall(call) {
    if (this.call !== call) return;
    if (call.activation && !call.listening) {
      this.cancelActivation(call, 'Microphone couldn’t connect. Try again.');
      return;
    }
    clearTimeout(call.deadline);
    clearTimeout(call.retry);
    call.deadline = null;
    call.failedAt = Date.now();
    call.publishGen = (call.publishGen || 0) + 1;
    call.mediaGen = (call.mediaGen || 0) + 1;
    if (call.listenerTimers) { for (const t of call.listenerTimers) clearTimeout(t); call.listenerTimers.clear(); }
    call.publisher?.close();
    call.publisher = null;
    call.publisherUp = false;
    for (const listener of call.listeners.values()) listener.close();
    call.listeners.clear();
    clearTimeout(call.soundboardRetry);
    call.soundboardRetry = null;
    call.soundboardListener?.close();
    call.soundboardListener = null;
    this.setSpeaking(call,false);
    call.connected = false;
    call.settled.done(false);
    this.setNet(call, 'failed');
    this.onRoomChange?.();
    this.redraw();
    // Still in the call: try again on its own, less and less often.
    call.failures = (call.failures || 0) + 1;
    clearTimeout(call.autoRetry);
    call.autoRetry = setTimeout(() => {
      if (this.call === call && call.net === 'failed') this.retryNow(call);
    }, Math.min(5000 * 2 ** (call.failures - 1), 60000));
  }

  // Retry from the final failure: a fresh 30 s window and attempt count.
  retryNow(call) {
    if (this.networkOffline || this.call !== call || this.callSleep?.sleeping(call)) return;
    clearTimeout(call.autoRetry);
    call.mediaGen = (call.mediaGen || 0) + 1;
    if (call.listenerTimers) { for (const t of call.listenerTimers) clearTimeout(t); call.listenerTimers.clear(); }
    call.settled = settleable();
    call.attempt = 0;
    call.since = null;
    call.failedAt = null;
    call.failKind = call.failError = null;
    call.net = '';
    if (call.listening) {
      call.connected = true;
      call.settled.done(true);
      this.setNet(call, 'connecting');
      this.onRoomChange?.();
      const room = this.rooms.get(call.channel);
      if (room) this.syncMics(room);
      this.checkHealth(call);
      this.redraw();
    } else this.connectCall(call);
  }

  // A part of the media path failed: the publisher or a receiver. Up to
  // five attempts within 30 s, then the final failure.
  mediaFailed(call, error) {
    if (this.call !== call || call.net === 'failed') return;
    if (['forbidden','not_found','member_removed','unauthenticated','conflict:voice_share_channel'].includes(error.message)) {
      this.endCall();
      this.report(error, call.channel);
      return;
    }
    const kind = failureKind(error);
    if (kind) { call.failKind = kind; call.failError = error; }
    if (this.networkOffline) {
      clearTimeout(call.retry);
      this.setNet(call, 'retry');
      this.drawIssue();
      call.updateConnection?.();
      return;
    }
    call.attempt = (call.attempt || 0) + 1;
    // Five attempts, then the final failure; while the host is down, as
    // long as the person stays in the call, every 15 s at most.
    if (call.attempt > 5 && !this.waitingForHost(call)) { this.failCall(call); return; }
    this.setNet(call, 'retry');
    this.drawIssue();
    call.updateConnection?.();
    clearTimeout(call.retry);
    call.retry = setTimeout(() => this.reconnect(call), Math.min(1000 * call.attempt, 15000));
  }

  reconnect(call) {
    if (this.networkOffline || this.call !== call || call.net === 'failed' || this.callSleep?.sleeping(call)) return;
    // A restarted host can answer chat several seconds before ICE notices
    // the old publisher has vanished. Check only a previously connected mic,
    // using the fresh presence response already requested on reconnect.
    const hostCheckGen = call.hostCheckGen = (call.hostCheckGen || 0) + 1;
    const publisher = call.publisherUp && call.connected && !call.listening ? call.publisher : null;
    call.verifyingPublisher = publisher;
    const soundboard = call.soundboardListener;
    this.store.host('presence', { channel: call.channel }).then(presence => {
      if (this.call !== call || this.networkOffline || call.hostCheckGen !== hostCheckGen) return;
      call.verifyingPublisher = null;
      if (this.hostDown || call.net === 'failed') return;
      call.hostOk = true;
      if (!publisher || call.publisher !== publisher || !call.publisherUp || call.listening ||
          this.memberId == null || !Array.isArray(presence?.tracks) ||
          presence.tracks.some(t => t.member_id === this.memberId && t.kind === 'audio' &&
            (t.audio_kind == null || t.audio_kind === 'microphone'))) {
        this.checkHealth(call);
        return;
      }
      // The soundboard has no publication generation of its own. Rebuild
      // only a receiver predating the confirmed loss of this publisher.
      if (soundboard && soundboard === call.soundboardListener) {
        call.soundboardListener = null;
        soundboard.close();
        this.ensureSoundboardListener(call, call.channel);
      }
      // Preserve capture and mute. Only replace the transport, with publish()
      // checking fresh room access and allocating the track as on ICE loss.
      call.publisher = null;
      call.publisherUp = false;
      publisher.close();
      this.setNet(call, 'retry');
      this.publish(call);
    }, error => {
      if (this.call !== call || this.networkOffline || call.hostCheckGen !== hostCheckGen) return;
      call.verifyingPublisher = null;
      call.hostOk = false;
      if (publisher && publisher === call.publisher && call.net === 'retry') {
        this.mediaFailed(call, error || Error('Host unavailable'));
      }
    });
    if (!call.listening && !call.publisher) this.publish(call);
    const room = this.rooms.get(call.channel);
    if (room) this.syncMics(room);
    this.checkHealth(call);
  }

  // One publisher per call. A reconnect and a retry can both start a
  // publish while the presence request is out: only the latest one goes on
  // (`publishGen`, checked again after the await), and a publisher already
  // there is closed before the new one replaces it. Leaving, failing or
  // losing the microphone moves `publishGen` too.
  async publish(call) {
    if (this.networkOffline || this.call !== call || this.callSleep?.sleeping(call)) return;
    if (this.callSleep?.reopensMic(call)) return;
    const gen = call.publishGen = (call.publishGen || 0) + 1;
    try {
      if (this.onClaimVoice && !call.voiceId && !await this.claimVoice(call, false)) return;
      if (this.networkOffline || this.call !== call || call.publishGen !== gen) return;
      const presence = await this.store.host('presence', { channel: call.channel });
      if (this.networkOffline || this.call !== call || call.publishGen !== gen) return;
      call.hostOk = true;
      if (call.net === 'failed' || call.listening) return;
      const [track] = allocateTracks(presence.tracks, 1);
      call.publisher?.close();
      const peer = call.publisher = new Peer(this.store, call.channel, (error) => {
        if (this.call !== call || call.publisher !== peer) return;
        call.publisher = null;
        call.publisherUp = false;
        if (error.message === 'track_busy' && !call.retried) {
          call.retried = true;
          this.publish(call);
        } else this.mediaFailed(call, error);
      });
      peer.voiceId = call.voiceId;
      peer.start([{
        map: { kind: 'audio', codec: 'opus', direction: 'publish', track, audio_source: { kind: 'microphone' } },
        track: call.sendTrack,
        sendEncodings: [{ maxBitrate: voiceBitrate(this.preferences?.quality) }],
      }], () => {
        if (this.call !== call || call.publisher !== peer) return;
        call.publisherUp = true;
        if (call.activation) {
          if (this.micBlock()) {
            this.cancelActivation(call, this.micBlock());
            return;
          }
          this.finishActivation(call, true);
        }
        if (!call.connected) {
          call.connected = true;
          call.settled.done(true);
          this.connectedSound(call);
          this.onRoomChange?.();
        }
        this.attachSpeakingProbe('self', this.memberId, call.sendTrack);
        this.drawCall(call);
        this.redraw();
        const room = this.rooms.get(call.channel);
        if (room) this.syncMics(room);
        this.checkHealth(call);
      }).catch((error) => peer.fail(error));
    } catch (error) {
      if (this.call !== call || call.publishGen !== gen) return;
      if (error?.message === 'forbidden' || error?.message === 'not_found') call.hostOk = true;
      else if (!(error instanceof Error && /^[a-z_]+$/.test(error.message))) call.hostOk = false;
      this.mediaFailed(call, error);
    }
  }

  refreshDockServer() {
    if (this.call) this.paintStatus(this.call);
  }

  // The sidebar's voice panel (mockup .vc): status, room · server, ping, and
  // Call / Go live / Leave. The status itself returns to the call too.
  voicePanel(call) {
    const card = node('div', '', 'vc');
    const top = node('div', '', 'vc-top');
    const bars = signalBars(call.quality || 'good');
    const st = button('', () => this.openRoom?.(call.channel));
    st.classList.add('st', 'vc-status');
    st.dataset.shortcutFor = 'return-call';
    st.dataset.title = 'Return to the call';
    st.append(node('b', ''), node('small', '', 'vc-where'));
    const ping = node('button', call.pingText || '', 'ping tabular');
    ping.type = 'button';
    ping.dataset.hook = 'connection';
    ping.title = 'Connection details';
    ping.hidden = !call.pingText;
    ping.onclick = () => this.openConnection(ping);
    call.pingEl = ping;
    call.barsEl = bars;
    call.statusEl = st;
    top.append(bars, st, ping);
    card.append(top);
    return card;
  }

  // Status word and sub line, in the panel and anything mirroring it.
  paintStatus(call) {
    const st = call.statusEl;
    if (!st) return;
    const word = call.net === 'retry' ? 'Reconnecting…' : call.net === 'failed' ? 'Voice disconnected' : !call.connected ? 'Connecting…'
      : call.listening ? 'Listening only' : call.net === 'connecting' ? 'Connecting…' : 'Voice connected';
    const server = this.serverName?.() || document.getElementById('server-heading')?.textContent || location.host;
    const nav = document.getElementById('navigation');
    const docked = nav?.hasAttribute('data-docked');
    const full = call.name + (call.listening ? ' · your mic is off' : ' · ' + server);
    const sub = call.listening && docked && matchMedia('(pointer: coarse)').matches ? call.name + ' · mic off' : full;
    st.setAttribute('aria-label', 'Return to the call, ' + word + ', ' + full);
    // Keep the focusable node in place when the signal and reading trade roles.
    const ping = call.pingEl, bars = call.barsEl;
    if (ping && bars) {
      const details = call.net === 'failed' || (call.connected && call.net !== 'connecting' && call.net !== 'retry');
      const value = call.net === 'failed' ? '' : call.pingText || '';
      const onBars = docked && details && (!value || nav.hasAttribute('data-tight'));
      if (onBars) {
        if (bars.parentNode !== ping) ping.replaceChildren(bars);
      } else {
        if (bars.parentNode === ping) st.parentNode.prepend(bars);
        if (ping.textContent !== value) ping.textContent = value;
      }
      ping.classList.toggle('signal-detail', !!onBars);
      ping.hidden = !details || (!docked && !value);
      ping.title = 'Connection details · ' + (call.net === 'unstable' ? 'Unstable connection' : word) +
        (value ? ' · ' + value : '');
      ping.setAttribute('aria-label', ping.title);
    }
    const b = st.querySelector('b'), small = st.querySelector('small');
    if (b.textContent !== word) b.textContent = word;
    if (small.textContent !== sub) small.textContent = sub;
    st.closest('.vc')?.classList.toggle('listening-only', !!call.listening);
    st.closest('.vc')?.setAttribute('data-net', call.net || '');
    if (call.barsEl) call.barsEl.dataset.quality = call.net === 'retry' || call.net === 'failed' ? 'bad' : call.net === 'unstable' ? 'ok' : call.quality || 'good';
    paintHints(st.parentNode || st);
  }

  setMuted(next) {
    const call = this.call;
    if (this.privateTester && !next) return false;
    if (call?.activation) return false;
    if (call?.listening) return !next && this.activateMic(call);
    if (call) call.muted = next;
    this.premuted = next;
    if (this.pendingMove && this.pendingMove.mode === 'mic') {
      this.pendingMove.muted = !!next;
      this.drawRejoinBar();
      this.drawIssue();
    }
    this.cue(next ? 'mute' : 'unmute');
    this.afterVoiceToggle();
  }

  setDeafened(next) {
    this.deafened = !!next;
    if (this.deafened) this.setRemoteSpeech(false);
    this.cue(this.deafened ? 'deafen' : 'undeafen');
    for (const audio of this.outputs.querySelectorAll('audio')) {
      audio.muted = audio.dataset.sinkOnly === 'true' || !!(this.deafened || this.outputPaused);
    }
    this.afterVoiceToggle();
  }

  // A mute or deafen change: the call's controls, stage and published state
  // (applies to the outgoing track at once, connected or not), then the app
  // and the Windows app.
  afterVoiceToggle() {
    const call = this.call;
    this.refreshMicTests();
    if (call) {
      this.setSpeaking(call, false);
      this.paintControls();
      this.drawStage();
      this.publishMuteState();
    }
    this.onStateChange?.();
    this.reportDesktopVoice();
  }

  // Every mute and deafen control of the call (panel row, dock) from one
  // state, so a change by any of them, the me strip or a shortcut shows
  // everywhere. Deafened: the microphone is off and shows as muted, at full
  // strength (rc.4 owner feedback: a faded control read as still on); its
  // headphone control alone restores the mute from before.
  paintControls() {
    const call = this.call;
    const c = call?.controls;
    if (!c) return;
    const deaf = !!this.deafened, listening = !!call.listening, muted = !!call.muted;
    const keyed = (text, id) => document.body.dataset.shortcutHints === 'on' && shortcutLabel(id) ? text + ' (' + shortcutLabel(id) + ')' : text;
    let label, pressed = muted, disabled = false;
    // A moderator's server mute (rc.4): the host drops this mic's audio;
    // the button says so and waits until they unmute.
    const held = !listening && !!this.serverMuted?.();
    if (listening) { label = 'Turn on microphone'; pressed = null; }
    else if (held) { label = 'Muted by a moderator'; pressed = true; disabled = true; }
    else if (deaf) { label = 'Undeafen and unmute'; pressed = true; }
    else label = muted ? 'Unmute' : 'Mute';
    for (const control of [c.mute, c.dockMute]) {
      control.title = held ? 'Muted by a moderator. You can’t unmute until they unmute you.' : listening || deaf ? label : keyed(label, 'mute');
      control.classList.toggle('is-server-muted', held);
      control.setAttribute('aria-label', label);
      if (pressed == null) control.removeAttribute('aria-pressed');
      else control.setAttribute('aria-pressed', String(pressed));
      control.disabled = disabled;
      control.classList.toggle('is-danger', pressed === true);
      control.classList.toggle('held-by-deafen', deaf && !listening);
      control.classList.toggle('is-neutral', listening);
      setButtonSymbol(control, listening || muted || deaf || held ? 'micoff' : 'mic');
    }
    c.muteSplit.classList.toggle('is-off', pressed === true);
    for (const control of [c.deafen, c.dockDeafen]) {
      const text = deaf ? 'Undeafen' : 'Deafen';
      control.title = keyed(text, 'deafen');
      control.setAttribute('aria-label', text);
      control.setAttribute('aria-pressed', String(deaf));
      control.classList.toggle('is-danger', deaf);
      setButtonSymbol(control, deaf ? 'headoff' : 'head');
    }
    c.deafSplit.classList.toggle('is-off', deaf);
  }

  drawCall(call) {
    // Losing the call's mic rebuilds Input in Listen only. Either track's
    // ended event can arrive first. Preserve recovery, never a partial take.
    const recover = call.listening && call.micIssue === 'unplug' &&
      call.popoverTester?.element.checkVisibility() && call.popoverTester.interruptedTest();
    call.popoverTester?.stop();
    call.popoverTester = null;
    const panel = this.voicePanel(call);
    const toggleMute = () => { if (call === this.call) this.toggleSelfMute(); };
    const toggleDeaf = () => this.setDeafened(!this.deafened);
    const mute = iconButton('Mute', 'mic', toggleMute);
    const deafen = iconButton('Deafen', 'head', toggleDeaf);
    mute.dataset.action = 'mute-mic';
    deafen.dataset.action = 'deafen-audio';
    const leave = labelButton('Leave', 'phoneoff', () => this.endCall());
    leave.dataset.action = 'leave-voice';
    leave.dataset.shortcutFor = 'leave-call';
    leave.dataset.title = 'Leave ' + call.name;
    leave.setAttribute('aria-label', 'Leave ' + call.name);
    leave.classList.add('vc-leave', 'vc-icon');
    const hold = call.hold = button(holdLabel(this.desktopHoldKey()), () => {});
    hold.dataset.action = 'hold-to-talk';
    hold.hidden = !this.isPtt(call);
    this.setSpeaking(call, false);
    hold.onpointerdown = (e) => {
      if (e.button !== 0 || !e.isPrimary || call.muted) return;
      hold.setPointerCapture(e.pointerId);
      this.setSpeaking(call, true);
    };
    // A pointer hold ends with the pointer. Focus leaving the button (Tab,
    // a click elsewhere) does not end a hold by a key: only that key's
    // keyup, the window losing focus or a hidden page does (below).
    const pointerRelease = () => { if (!call.pttCode) this.setSpeaking(call, false); };
    hold.onpointerup = hold.onpointercancel = hold.onlostpointercapture = hold.onblur = pointerRelease;
    const settings = node('div', '', 'voice-popover');
    settings.setAttribute('popover', 'auto');
    // Shown from its trigger through the page's surface manager (focus
    // goes back to it, one trigger expanded): Voice controls, a dock
    // caret, the unplug banner's Choose…. While open it is placed again
    // whenever the visual viewport resizes or scrolls (a pinch zoom, the
    // keyboard), the window resizes, the phone turns or its own size
    // changes (devices listed, Sensitivity shown): above its trigger (or
    // below it, short of room), inside the part of the page on screen (the
    // visual viewport), no wider or taller than it (taller content scrolls
    // inside). When its trigger's centre is no longer on screen, it closes,
    // once that has held OFF_HOLD ms (a turn passes through frames where the
    // visual viewport still has the old size and the trigger seems off it).
    // Its listeners live as long as it is open (and the call): closed by any
    // route, the panel removed with the call or a redraw, they go.
    // One popover, three views (rc.4 owner feedback): the microphone's
    // caret shows Input (device, transmit, sensitivity, gain, echo, test),
    // the speaker's caret Output (device and the volumes), and the panel's
    // Voice controls or a phone's gear both.
    const views = { input: 'Input', output: 'Speaker', all: 'Voice settings' };
    let shown = 'all';
    const setView = (next) => {
      shown = views[next] ? next : 'all';
      settings.dataset.view = shown;
      heading.textContent = views[shown];
    };
    const view = () => {
      const vv = window.visualViewport;
      return { left: vv?.offsetLeft ?? 0, top: vv?.offsetTop ?? 0, width: vv?.width ?? innerWidth, height: vv?.height ?? innerHeight };
    };
    let listening = null;
    const stopListening = () => { listening?.abort(); listening = null; };
    const OFF_HOLD = 250;
    let offSince = 0;
    // The trigger it is placed by: the one it was shown from (as drawn now,
    // app.mjs reanchor), else the one asked for, else Voice controls.
    let placedBy = null;
    const trigger = () => [settings.shownFrom, placedBy, toggleSettings].find((el) => el?.isConnected) ?? toggleSettings;
    const placeSettings = () => {
      const open = settings.matches(':popover-open');
      if (!settings.isConnected) { stopListening(); return; }
      const v = view(), edge = 6, gap = 6;
      const anchor = trigger();
      const r = anchor.getBoundingClientRect();
      const x = r.left + r.width / 2, y = r.top + r.height / 2;
      // The soft keyboard can cover the gear while searching People.
      // Keep the search in the visible area until the keyboard is dismissed.
      const searching = settings.querySelector('.mix-search:focus');
      if (open && (!anchor.checkVisibility() || (!searching && (x < v.left || x > v.left + v.width || y < v.top || y > v.top + v.height)))) {
        const now = performance.now();
        if (!offSince) { offSince = now; setTimeout(replaceSettings, OFF_HOLD + 20); return; }
        if (now - offSince < OFF_HOLD) return;
        offSince = 0;
        settings.hidePopover();
        return;
      }
      offSince = 0;
      // The room above and below its trigger, inside the visual viewport: on
      // the side with more room (above when it fits there) and no taller
      // than that side, so it never covers its trigger; only when neither
      // side has a usable height (zoomed far in) is it clamped over it.
      const above = r.top - gap - (v.top + edge), below = v.top + v.height - edge - (r.bottom + gap);
      const side = Math.max(above, below), beside = side >= 64;
      settings.style.maxWidth = Math.max(0, v.width - 2 * edge) + 'px';
      settings.style.maxHeight = 'min(74dvh, 470px, ' + Math.max(0, Math.floor(beside ? Math.min(side, v.height - 2 * edge) : v.height - 2 * edge)) + 'px)';
      settings.style.bottom = 'auto';
      const width = open ? settings.offsetWidth : Math.min(278, v.width - 2 * edge);
      const height = open ? settings.offsetHeight : 0;
      let top = height <= above || above >= below ? r.top - gap - height : r.bottom + gap;
      top = Math.max(v.top + edge, Math.min(v.top + v.height - edge - height, top));
      settings.style.left = Math.max(v.left + edge, Math.min(v.left + v.width - edge - width, r.left)) + 'px';
      settings.style.top = top + 'px';
      if (searching) searching.scrollIntoView({ block:'nearest' });
    };
    let placing = 0;
    const replaceSettings = () => {
      cancelAnimationFrame(placing);
      placing = requestAnimationFrame(placeSettings);
    };
    // Its own size changing while open (the device lists filled in,
    // Sensitivity's threshold shown): placed again, so it never grows past
    // the window's edge (owner feedback: it opened downward off the window).
    const resized = typeof ResizeObserver === 'function' ? new ResizeObserver(() => {
      if (settings.matches(':popover-open')) replaceSettings();
    }) : null;
    call.life.signal.addEventListener('abort', () => resized?.disconnect(), { once: true });
    // A view asked for from another trigger while open: shown again from
    // that trigger (one trigger expanded, focus goes back to it).
    const showSettings = (anchor, nextView = 'all') => {
      const open = settings.matches(':popover-open');
      if (open && nextView === shown && (!anchor || anchor === settings.shownFrom)) { placeSettings(); return; }
      if (open) settings.hidePopover();
      if (anchor) placedBy = anchor;
      // Theater and a folded sidebar can hide the entire navigation tree.
      // Even a top-layer popover has no box under display:none.
      const owner = this.callDock.contains(anchor) && !this.voiceBar.checkVisibility() ? this.stage : this.voiceBar;
      if (settings.parentElement !== owner) owner.append(settings);
      setView(nextView);
      refreshViews();
      settings.surfaceSource = anchor;
      window.NoiseShell.showFrom(settings, anchor);
      // Placed once it is shown (a closed popover has no size), before
      // the first paint and before focus moves into it.
      placeSettings();
      paintOpeners();
    };
    let controlsHadPanel = false;
    const toggleSettings = iconButton('Voice settings', 'sliders', e => {
      if (settings.matches(':popover-open') && shown === 'all') settings.hidePopover();
      else if (!e.detail || !controlsHadPanel) showSettings(toggleSettings, 'all');
      controlsHadPanel = false;
    });
    toggleSettings.onpointerdown = () => { controlsHadPanel = settings.matches(':popover-open') && shown === 'all'; };
    toggleSettings.dataset.action = 'voice-controls';
    toggleSettings.dataset.ctl = 'call:voice-controls';
    toggleSettings.setAttribute('aria-haspopup', 'dialog');
    toggleSettings.setAttribute('aria-expanded', 'false');
    settings.ontoggle = () => {
      const open = settings.matches(':popover-open');
      stopListening();
      if (open) {
        listening = new AbortController();
        const signal = AbortSignal.any([listening.signal, call.life.signal]);
        for (const [target, type] of [[window, 'resize'], [window.visualViewport, 'resize'], [window.visualViewport, 'scroll'], [screen.orientation, 'change']]) {
          target?.addEventListener(type, replaceSettings, { signal });
        }
        resized?.observe(settings);
        placeSettings();
      } else { placedBy = null; resized?.unobserve(settings); }
      paintOpeners();
      if (!open && settings.contains(call.popoverTester?.element ?? null)) call.popoverTester.stop();
    };
    // Voice controls says expanded only when it opened them (a dock caret
    // or Choose… is the opener otherwise: one trigger expanded).
    const paintOpeners = () => {
      const open = settings.matches(':popover-open');
      const fromToggle = open && settings.shownFrom === toggleSettings;
      toggleSettings.setAttribute('aria-expanded', String(fromToggle));
      toggleSettings.classList.toggle('is-active', fromToggle);
      const fromGear = open && settings.shownFrom === dockGear;
      dockGear.setAttribute('aria-expanded', String(fromGear));
      dockGear.classList.toggle('is-active', fromGear);
    };
    const heading = node('h3', views.all);
    const inputPart = node('div', '', 'vp-part vp-input');
    const outputPart = node('div', '', 'vp-part vp-output');
    // In the combined view each part is named; alone, the heading names it.
    inputPart.append(node('h4', 'Input', 'vp-part-title'));
    outputPart.append(node('h4', 'Speaker', 'vp-part-title'));
    settings.append(heading, inputPart, outputPart);
    setView('all');
    if (navigator.mediaDevices?.enumerateDevices) {
      inputPart.append(this.deviceControl(call, false));
      if (HTMLMediaElement.prototype.setSinkId) outputPart.append(this.deviceControl(call, true));
    }
    const volumes = call.mixer = createPersonalMixer(this, call, syncRangeFill,
      () => shown !== 'input' && settings.matches(':popover-open'));
    outputPart.append(volumes.root);
    const sensitivity = call.listening ? null : this.sensitivityControls(call);
    const advanced = node('details', '', 'mix-duck');
    advanced.append(node('summary', 'Advanced'));
    advanced.open = this.preferences?.sens === 'manual';
    // What may have changed elsewhere (Settings, a shortcut) since it was
    // last open: the volumes and the sensitivity, read again on every show.
    const refreshViews = () => { volumes.refresh(); sensitivity?.refresh(); };
    if (!call.listening) {
      const [modeLabel, gainLabel] = this.inputSettings(call);
      inputPart.append(modeLabel, gainLabel, advanced);
      advanced.append(...sensitivity.rows);
    }
    const echoLabel = node('label', '', 'check');
    const echo = call.echoField = node('input');
    echo.type = 'checkbox';
    echo.checked = call.echo.checked;
    echo.onchange = async () => {
      call.popoverTester?.stop();
      const desired = echo.checked;
      echo.disabled = true;
      try {
        await this.setEcho(desired);
      } catch {
        echo.checked = call.echo.checked;
        if (this.call === call) this.notice.textContent = 'Couldn’t change echo cancellation on this microphone.';
      } finally {
        echo.disabled = false;
      }
    };
    echoLabel.append(echo, document.createTextNode('Echo cancellation'));
    if (!call.listening) advanced.append(echoLabel);
    if (!call.listening || recover) {
      const popoverTester = call.popoverTester = createPrivateMicTester(this, {
        callPopover: true,
        getDeviceId: () => call.inputId ?? call.mic.value,
        signal: call.life.signal,
      });
      inputPart.append(popoverTester.element);
    }
    if (this.openPreferences) {
      const prefs = button('Voice & video settings', () => {
        call.popoverTester?.stop();
        settings.hidePopover(); this.openPreferences();
      });
      prefs.dataset.ctl = 'call:preferences';
      prefs.setAttribute('aria-haspopup', 'dialog');
      prefs.setAttribute('aria-expanded', 'false');
      settings.append(prefs);
    }
    const share = labelButton('Go live', 'share', () => {});
    share.classList.add('vc-icon');
    share.dataset.action = 'share-voice-screen';
    if (this.screenShare) this.screenShare.bindDock(call.channel, share);
    else share.hidden = true;
    const soundboardBtn = iconButton('Soundboard', 'music', () => {
      this.onOpenSoundboard?.(soundboardBtn);
    });
    soundboardBtn.dataset.action = 'open-soundboard';
    soundboardBtn.dataset.ctl = 'call:soundboard';
    soundboardBtn.setAttribute('aria-haspopup', 'dialog');
    soundboardBtn.setAttribute('aria-expanded', 'false');
    const sbBar = call.soundboardBar = node('div', '', 'soundboard-now-playing');
    sbBar.hidden = true;
    const actions = node('div', '', 'vc-btns');
    if (call.listening) {
      // Listening only: the status itself returns to the call (above).
      const turnOn = labelButton('Turn on mic', 'mic', () => this.activateMic(call));
      turnOn.title = 'Turn on microphone';
      turnOn.setAttribute('aria-label', turnOn.title);
      turnOn.dataset.action = 'panel-turn-on-mic';
      turnOn.classList.add('vc-turn-on');
      actions.classList.add('is-listening');
      actions.append(turnOn, leave);
    } else {
      actions.append(share, leave);
    }
    panel.classList.toggle('listening-only', !!call.listening);
    panel.append(actions);
    // Microphone, deafen, soundboard and device controls for the sidebar
    // (desktop away from the stage); the me strip and the call dock mirror
    // mute and deafen through paintControls().
    const controlsRow = node('div', '', 'voice-controls vc-tools');
    controlsRow.setAttribute('role', 'group');
    controlsRow.setAttribute('aria-label', 'Voice controls');
    controlsRow.append(mute, deafen, soundboardBtn, toggleSettings);
    this.replaceVoiceBar(panel, sbBar, controlsRow, hold, settings);
    const split = (output) => {
      const pair = node('span', '', 'device-split split');
      const main = iconButton(output ? 'Deafen' : 'Mute', output ? 'head' : 'mic', output ? toggleDeaf : toggleMute);
      main.dataset.action = output ? 'dock-deafen' : 'dock-mute';
      // Each caret shows its own view; clicked again, it hides it (the
      // pointer's light dismiss closes it first: the click must not show it
      // again).
      const own = output ? 'output' : 'input';
      let caretHad = false;
      const caret = iconButton(output ? 'Speaker and volume' : 'Microphone and input', 'down', (e) => {
        const had = caretHad;
        caretHad = false;
        if (settings.matches(':popover-open') && shown === own && settings.shownFrom === caret) { settings.hidePopover(); return; }
        if (e.detail && had) return;
        showSettings(caret, own);
        (output ? call.outputField ?? volumes.first : call.inputField)?.focus();
      });
      caret.onpointerdown = () => { caretHad = settings.matches(':popover-open') && shown === own && settings.shownFrom === caret; };
      caret.classList.add('dock-caret');
      caret.dataset.action = output ? 'output-device' : 'input-device';
      caret.dataset.ctl = 'call:' + caret.dataset.action;
      caret.setAttribute('aria-haspopup', 'dialog');
      caret.setAttribute('aria-expanded', 'false');
      // The mixer is available even when the OS controls output routing.
      pair.append(main, caret);
      return [pair, main];
    };
    // "Choose…" in the unplug banner: the same device popover, from the
    // visible caret (or the panel's Voice controls), focused on the field.
    this.openDevicePicker = (target, output) => {
      if (target !== this.call) return;
      const anchor = [...document.querySelectorAll('[data-action=' + (output ? 'output-device' : 'input-device') + '], [data-action=voice-controls], body[data-layout="phone"] [data-action=dock-settings]')].find(x => x.checkVisibility());
      showSettings(anchor, anchor?.dataset.action === (output ? 'output-device' : 'input-device') ? (output ? 'output' : 'input') : 'all');
      (output ? call.outputField : call.inputField)?.focus();
    };
    const dock = node('div', '', 'dockbar');
    const dockShare = labelButton('Go live', 'share', () => this.screenShare?.activate(call.channel,dockShare));
    dockShare.dataset.ctl = 'call:stage-sharing';
    share.dataset.ctl = 'call:panel-sharing';
    dockShare.hidden = share.hidden;
    dockShare.dataset.action = 'share-voice-screen';
    dockShare.classList.add('dock-live');
    const dockLeave = iconButton('Leave ' + call.name, 'phoneoff', () => this.endCall());
    dockLeave.classList.add('dock-leave');
    dockLeave.dataset.action = 'dock-leave';
    dockLeave.dataset.shortcutFor = 'leave-call';
    dockLeave.dataset.title = 'Leave ' + call.name;
    const dockSound = iconButton('Soundboard', 'music', e => this.onOpenSoundboard?.(e.currentTarget));
    dockSound.dataset.action = 'dock-soundboard';
    dockSound.dataset.ctl = 'call:dock-soundboard';
    dockSound.setAttribute('aria-haspopup', 'dialog');
    dockSound.setAttribute('aria-expanded', 'false');
    // On a phone the dock has no device carets (and the sidebar's Voice
    // controls is off the stage): its gear shows the voice controls (the
    // devices, Transmit, and Voice & video settings at their foot), and
    // tapped again hides them. Elsewhere it opens Settings › Voice & video.
    // A tap on it while they are open closes them: the pointer's light
    // dismiss closes them before the click, so the click must not show them
    // again.
    let gearHadPanel = false;
    const dockGear = iconButton('Voice settings', 'gear', () => {
      const had = gearHadPanel;
      gearHadPanel = false;
      if (document.body.dataset.layout !== 'phone') { this.openPreferences?.(); return; }
      if (settings.matches(':popover-open')) { settings.hidePopover(); return; }
      if (!had) showSettings(dockGear, 'all');
    });
    dockGear.onpointerdown = () => { gearHadPanel = settings.matches(':popover-open'); };
    dockGear.dataset.action = 'dock-settings';
    dockGear.dataset.ctl = 'call:dock-settings';
    dockGear.setAttribute('aria-haspopup', 'dialog');
    dockGear.setAttribute('aria-expanded', 'false');
    const [muteSplit, dockMute] = split(false);
    const [deafSplit, dockDeafen] = split(true);
    dock.append(muteSplit, deafSplit, node('span', '', 'vs'), dockShare, dockSound, dockGear, node('span', '', 'vs'), dockLeave);
    dock.append(hold);
    call.dockShare = dockShare;
    call.controls = { mute, deafen, dockMute, dockDeafen, muteSplit, deafSplit };
    this.callDock.replaceChildren(dock);
    this.paintStatus(call);
    this.paintControls();
    paintHints(this.voiceBar);
    paintHints(this.callDock);
    this.paintCrossCall();
    this.syncSoundboardBar();
    if (recover) {
      call.popoverTester.disconnected(recover.partial);
      this.openDevicePicker(call, false);
      call.popoverTester.toggle.focus();
    }
    if (call.keysInstalled) return;
    call.keysInstalled = true;
    const options = { signal: call.life.signal };
    // Push to talk holds while the key that started it is down: the exact
    // binding (Shift G is not G), through the one in-app key rule
    // (shortcuts.mjs inAppKey: not in a text field, not on a control that
    // uses the key, not under a modal dialog), or Space on the hold control
    // itself. The physical key (`code`) is remembered, and only its keyup
    // releases; blur and a hidden page release too.
    window.addEventListener('keydown', (e) => {
      if (!call.connected || call.muted || call.mode !== 'ptt' || e.repeat || composing(e) || call.pttCode) return;
      const plain = !e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey;
      const hotkey = !macOwnsKey(e, true) && shortcutMatches('ptt', e) && inAppKey(e);
      if (!hotkey && !(plain && e.code === 'Space' && e.target === call.hold)) return;
      e.preventDefault();
      this.setSpeaking(call, true);
      call.pttCode = e.code || e.key;
    }, options);
    window.addEventListener('keyup', (e) => {
      if (call.pttCode && (e.code || e.key) === call.pttCode) this.setSpeaking(call, false);
    }, options);
    // A new key from Settings › Keybinds applies at once.
    window.addEventListener('noise:keybinds', () => {
      this.setSpeaking(call, false);
      if (call.hold) call.hold.textContent = holdLabel(this.desktopHoldKey());
      this.paintControls();
      paintHints(this.voiceBar);
      paintHints(this.callDock);
    }, options);
    window.addEventListener('blur', () => this.setSpeaking(call, false), options);
    document.addEventListener('visibilitychange', () => {
      if (document.hidden) this.setSpeaking(call, false);
    }, options);
  }

  // Push to talk applies when the call's transmit mode is PTT, or when the
  // Windows desktop shell has global push-to-talk turned on.
  isPtt(call) {
    return call.mode === 'ptt' || this.desktopPttEnabled;
  }

  setSpeaking(call, pressed) {
    call.pressed = pressed;
    if (!pressed) call.pttCode = null;
    this.applyTransmit(call);
  }

  applyTransmit(call) {
    const ptt = this.isPtt(call);
    const held = !!call.pressed || this.macCall?.held?.(call) || (this.desktopPttEnabled && !!call.desktopPressed);
    const serverMuted = !!(this.serverMuted?.() || this.rooms?.get(call.channel)?.serverMuted?.includes(this.memberId));
    const enabled = !call.activation && call.net !== 'failed' && !this.deafened && !call.muted && !serverMuted && !this.privateTester && (!ptt || held);
    if (call.sendTrack) {
      const talking = !!(call.connected && !call.listening && ptt && enabled && held);
      if (talking !== !!call.pttAudible) {
        call.pttAudible = talking;
        if (ptt && !call.muted && !this.privateTester && call.connected)
          this.cue(talking ? 'press' : 'release');
      }
      call.sendTrack.enabled = enabled;
      const mic = call.stream?.getAudioTracks()[0];
      if (mic) mic.enabled = enabled;
      if (enabled && this.call === call) this.resumeMic();
      this.macCall?.report();
      if (this.call === call && call.connected && globalThis.window?.__noiseDesktop?.reportVoiceState) this.reportDesktopVoice();
      else this.updateGameOverlay?.();
    }
    if (call.hold) {
      call.hold.setAttribute('aria-pressed', String(enabled && ptt));
      call.hold.disabled = this.deafened || call.muted || !call.connected;
    }
  }

  setDesktopPtt(enabled, label = '', vk = 0) {
    this.desktopPttEnabled = !!enabled;
    this.desktopPttLabel = label || '';
    this.desktopPttVk = Number(vk) || 0;
    this.desktopPttByPage = false;
    const call = this.call;
    if (call) {
      call.desktopPressed = false;
      if (call.hold) {
        call.hold.hidden = !this.isPtt(call);
        call.hold.textContent = holdLabel(this.desktopHoldKey());
      }
      this.applyTransmit(call);
      if (this.selectedRoom === call.channel) this.drawStage();
    }
  }

  // The Windows app's push to talk key for the dock, when the app owns
  // push to talk ('' otherwise: the page's own key).
  desktopHoldKey() {
    return this.desktopPttEnabled ? this.desktopPttLabel : '';
  }

  // Global push-to-talk from the desktop shell: flip the outgoing track
  // directly, with no host round-trip.
  desktopPtt(pressed) {
    const call = this.call;
    if (!this.desktopPttEnabled) return;
    // Noise for Windows: the call is on another open server.
    if (!call) {
      sendVoiceKey({ ptt: pressed });
      return;
    }
    call.desktopPressed = pressed;
    if (!call.connected || call.listening) return;
    this.applyTransmit(call);
  }

  // Me strip and shortcuts: mute and deafen work in or out of a call, and in
  // a call they change the one state every control paints from.
  toggleSelfMute(options) {
    const call = this.call;
    if (call?.activation) return false;
    if (call?.listening) return this.activateMic(call, options);
    // A mic action and the headphone action deliberately differ. Change both
    // bits before publishing once, without starting capture or bypassing PTT.
    if (call && (this.serverMuted?.() || this.rooms?.get(call.channel)?.serverMuted?.includes(this.memberId))) return;
    if (this.deafened) {
      if (!call?.connected || this.privateTester || call.busy || this.callSleep?.sleeping(call)) return;
      call.muted = this.premuted = false;
      return this.setDeafened(false);
    }
    this.setMuted(!(call ? call.muted : this.premuted));
  }

  toggleDeafen() {
    this.setDeafened(!this.deafened);
  }

  // Numbers for the statusline and the voice panel's ping chip: call room
  // and round trip, the first watched stream, and voice audio health.
  async connectionStats({ healthOnly = false } = {}) {
    const call = this.call?.connected ? this.call : null;
    const result = { room: call?.name ?? null, rtt: null, audio: null, stream: null, share: null };
    if (call) {
      // Every receiver contributes to loss. One of them also supplies ping,
      // so the closed readout only needs the publisher in a solo call.
      const receivers = [...call.listeners.values()].map(l => l.peer?.pc).filter(Boolean);
      const peers = healthOnly && receivers.length ? receivers : [call.publisher?.pc, ...receivers].filter(Boolean);
      let lost = 0, received = 0, rate = 0, jitter = null, path = null;
      for (const pc of new Set(peers)) {
        const report = await pc.getStats().catch(() => null);
        if (!report) continue;
        const pair = result.rtt == null || (!healthOnly && !path) ? selectedPair(report) : null;
        if (pair) {
          result.rtt ??= pair.rtt;
          path ??= pair.path;
        }
        report.forEach((s) => {
          if (s.type !== 'inbound-rtp' || s.kind !== 'audio') return;
          if (Number.isFinite(s.jitter)) jitter = Math.max(jitter || 0, s.jitter * 1000);
          lost += Math.max(0, s.packetsLost || 0);
          received += s.packetsReceived || 0;
          const codec = s.codecId && report.get(s.codecId);
          if (codec?.clockRate) rate = codec.clockRate;
          if (codec?.sdpFmtpLine) call.fec = /useinbandfec=1/.test(codec.sdpFmtpLine);
        });
      }
      // While the call reconnects, the last healthy numbers stay as they
      // were, marked stale in the details (measuredAt).
      if (this.call !== call || !call.connected) {
        result.room = this.call?.connected ? this.call.name : null;
        result.rtt = null;
        result.audio = null;
        return healthOnly ? result : this.streamStats(result);
      }
      if (call.net === 'retry' || call.net === 'failed') {
        result.rtt = null;
        this.paintStatus(call);
        call.updateConnection?.();
        return healthOnly ? result : this.streamStats(result);
      }
      // Loss over the last interval, not since the call began: a call that
      // recovered reads as recovered.
      const prev = call.lossSample;
      const dLost = prev ? Math.max(0, lost - prev.lost) : 0, dReceived = prev ? Math.max(0, received - prev.received) : 0;
      call.lossSample = { lost, received };
      const interval = dLost + dReceived >= 50 ? (100 * dLost) / (dLost + dReceived) : null;
      result.audio = call.audioStats = (rate || received || lost) ? { jitter, codec:'Opus', khz:Math.round((rate || 48000) / 1000), fec: call.fec,
        loss: interval ?? (lost + received ? (lost / (lost + received)) * 100 : null) } : null;
      call.path = path;
      call.pingText = result.rtt == null ? '' : result.rtt + ' ms';
      call.quality = result.rtt == null || result.rtt < 80 ? 'good' : result.rtt < 160 ? 'ok' : 'bad';
      if (result.rtt != null) call.pings = [...(call.pings || []), result.rtt].slice(-30);
      if (result.rtt != null || result.audio) call.measuredAt = Date.now();
      // Unstable: 3 % or more lost over the interval; clears below 1.5 %.
      if (interval != null && (!call.net || call.net === 'unstable')) {
        const unstable = call.net === 'unstable' ? interval >= 1.5 : interval >= 3;
        call.lossText = unstable ? interval.toFixed(1) + ' % loss' : '';
        this.setNet(call, unstable ? 'unstable' : '');
        if (unstable) this.drawIssue();
      }
      this.paintStatus(call);
      call.updateConnection?.();
    }
    return healthOnly ? result : this.streamStats(result);
  }

  // The statusline describes the stream on screen: a watch in the room
  // that is open now, never a hidden watch in another room.
  streamStats(result) {
    const view = this.activeViews(this.selectedRoom)[0];
    if (view?.stats) {
      const s = view.stats;
      result.rtt ??= s.rtt;
      result.stream = { name: view.name, key: view.key, codec: s.codec, width: s.width, height: s.height, fps: Number.isFinite(s.fps) ? s.fps : null, mbps: s.mbps, buffer: s.buffer };
    }
    const own = this.screenShare?.active;
    if (own?.live && own.channel === this.selectedRoom) result.share = sendMetrics(own,true) || own.status;
    return result;
  }

  // Connection popover (mockup parts › conn): state with signal bars, the
  // host and the actual transport, round-trip sparkline, numbers.
  openConnection(anchor = document.activeElement) {
    const call = this.call;
    if (!call || (!call.connected && call.net !== 'failed')) return;
    removeSurface(this.connectionPop);
    const pop = this.connectionPop = node('section', '', 'connection-pop pop');
    pop.popover = 'auto';
    pop.tabIndex = -1;
    pop.setAttribute('aria-labelledby', 'connection-pop-title');
    const title = node('h3');
    title.id = 'connection-pop-title';
    const path = node('p', '', 'sub');
    const spark = node('div', '', 'spark');
    spark.setAttribute('role', 'img');
    const list = node('div', '', 'kv');
    const note = node('p', '', 'stale-note');
    const update = () => {
      if (!pop.isConnected) return;
      const a = call.audioStats;
      // The same state as the call: connecting, reconnecting, failed,
      // unstable, listening or connected.
      const down = call.net === 'retry' || call.net === 'failed';
      const state = call.net === 'failed' ? 'Voice disconnected' : call.net === 'retry' ? 'Reconnecting… · ' + (this.waitingForHost(call) ? 'waiting for the server' : 'attempt ' + call.attempt + ' of 5')
        : call.net === 'connecting' ? 'Connecting…' : call.net === 'unstable' ? 'Unstable connection' : call.listening ? 'Listening only' : 'Voice connected';
      const stateEl = node('span', state, 'conn-state');
      pop.dataset.net = call.net || '';
      title.replaceChildren(signalBars(down ? 'bad' : call.net === 'unstable' ? 'ok' : call.net === 'connecting' ? 'connecting' : call.quality || 'good'), stateEl);
      // The host's address, as the statusline names it (mockup parts › conn).
      path.textContent = location.host + ' · WebRTC' + (call.path ? ' over ' + call.path : '');
      // Reconnecting or failed: the numbers are the last ones measured.
      const age = call.measuredAt ? Math.max(0, Math.round((Date.now() - call.measuredAt) / 1000)) : null;
      note.hidden = !down;
      if (down) {
        const why = call.net === 'failed' ? this.failure(call).text : call.failKind ? 'Last problem: ' + this.failure(call).short + '.' : '';
        note.textContent = (age == null ? 'Nothing measured yet.' : 'Last measured ' + age + ' s ago; these numbers are stale.') + (why ? ' ' + why : '');
      }
      const rows = [
        ['round trip', call.pingText, call.quality === 'good' && !!call.pingText],
        ['jitter', a?.jitter != null ? a.jitter.toFixed(1) + ' ms' : ''],
        ['packet loss', a?.loss != null ? a.loss.toFixed(1) + ' %' : '', a?.loss != null && a.loss < 1],
        ['codec', a ? a.codec + ' ' + a.khz + ' kHz' + (a.fec === true ? ' · FEC on' : a.fec === false ? ' · FEC off' : '') : ''],
      ];
      list.classList.toggle('is-stale', down);
      list.replaceChildren(...rows.flatMap(([k, v, good]) => [node('span', k), node('b', v || '—', down ? 'stale' : good ? 'g' : '')]));
      const samples = call.pings || [];
      const top = Math.max(50, ...samples);
      const points = samples.map((v, i) => (samples.length > 1 ? (i * 300) / (samples.length - 1) : 300).toFixed(1) + ' ' + (42 - (v / top) * 38).toFixed(1));
      spark.setAttribute('aria-label', samples.length ? 'Round trip over the last ' + samples.length + ' samples, latest ' + samples.at(-1) + ' ms' : 'No round-trip samples yet');
      spark.innerHTML = samples.length ? '<svg viewBox="0 0 300 44" preserveAspectRatio="none" aria-hidden="true"><path class="line" d="M' + points.join(' L') +
        '" fill="none" stroke-width="2"/><path class="fill" d="M' + points.join(' L') + ' V44 H' + (samples.length > 1 ? '0' : '300') + ' Z"/></svg>' : '';
    };
    // As drawn: no Close button. Esc and a click or tap outside close it (popover=auto).
    note.hidden = true;
    pop.append(title, path, note, spark, list);
    document.body.append(pop);
    pop.surfaceSource = anchor instanceof HTMLElement && anchor !== document.body ? anchor : null;
    window.NoiseShell.showFrom(pop, pop.surfaceSource);
    // Above its trigger (below when there is no room), inside the visible
    // view, scrolling past it; placed again when the window resizes.
    const place = () => {
      if (!pop.matches(':popover-open')) return;
      const r = anchor?.isConnected && anchor.getClientRects?.().length ? anchor.getBoundingClientRect() : null;
      pop.style.overflowY = 'auto';
      pop.style.bottom = 'auto';
      placePopup(pop, { anchor: r, side: 'above-left', capHeight: true, edge: 8, gap: 4 });
    };
    place();
    const resizes = new AbortController();
    followViewport(place, resizes.signal);
    pop.focus();
    update();
    place();
    call.updateConnection = update;
    // The stale age ticks while nothing new is measured.
    const ticker = setInterval(() => {
      if (!pop.isConnected) clearInterval(ticker);
      else if (call.net === 'retry' || call.net === 'failed') update();
    }, 1000);
    pop.ontoggle = () => {
      if (pop.matches(':popover-open')) return;
      clearInterval(ticker);
      resizes.abort();
      if (call.updateConnection === update) call.updateConnection = null;
      pop.remove();
      if (document.activeElement === document.body) anchor?.focus?.();
    };
  }

  desktopAction(action) {
    if (action === 'toggle-mute') this.toggleSelfMute({ native: true });
    else if (action === 'toggle-deafen') this.toggleDeafen();
    else if (action === 'stop-browser-share' && this.screenShare?.active?.stream) this.screenShare.stop();
    // Noise for Windows: voice moved to another open server.
    else if (action === 'leave-voice') this.endCall();
  }

  // Both updaters wait for a join or retry, even without a connected call.
  desktopVoiceBusy() {
    const call = this.call;
    return !!call && call.net !== 'failed' && (!call.connected || call.net === 'connecting' ||
      call.net === 'retry' || !!this.hostDown || !!this.networkOffline);
  }

  // Keep the desktop tray menu in sync (fire-and-forget; no-op in browsers).
  reportDesktopVoice() {
    if (this.macCall) this.macCall.report();
    else this.callSleep?.update();
    const bridge = globalThis.window?.__noiseDesktop;
    if (!bridge?.reportVoiceState) return;
    const call = this.call;
    const state = {
      connected: !!call?.connected,
      busy: this.desktopVoiceBusy(),
      // Deafened is muted too: no microphone audio goes out (applyTransmit).
      muted: !!(call && (call.muted || call.listening || this.deafened)),
      deafened: !!(call && this.deafened),
      // The mute toggle can stay off while push-to-talk is released.
      micOn: !!(call?.connected && call.sendTrack?.enabled && call.sendTrack.readyState !== 'ended'
        && !call.listening && !call.muted && !this.deafened && !this.serverMuted?.()),
      listening: !!call?.listening,
      serverMuted: !!(call && this.serverMuted?.()),
      room: call?.name || '',
      ...this.tray?.report(),
    };
    const key = JSON.stringify(state);
    if (key === this.lastVoiceReport) return this.updateGameOverlay?.();
    this.lastVoiceReport = key;
    try {
      Promise.resolve(bridge.reportVoiceState(state)).catch(() => {});
    } catch {}
    // Establish the native voice owner before sending the first roster.
    this.updateGameOverlay?.(true);
  }

  setGameOverlay(enabled) {
    if (this.gameOverlay === enabled) return;
    this.gameOverlay = enabled;
    this.updateGameOverlay();
  }

  // This is a projection of the joined call only. Never open a microphone or
  // request a game list. Both desktop apps expire the roster without a heartbeat.
  updateGameOverlay(heartbeat = false) {
    if (!this.gameOverlay && !this.overlayTimer) return;
    const bridge = globalThis.window?.__noiseDesktop;
    const mac = globalThis.window?.noiseMac;
    const onMac = mac?.features?.includes('gameOverlay');
    const report = members => {
      if (onMac) mac.request('reportGameOverlay', { members }).catch(() => {});
      else bridge?.reportGameOverlay?.(members);
    };
    const call = this.call;
    const room = call?.connected && this.rooms.get(call.channel);
    if (!this.gameOverlay || !(onMac || bridge?.reportGameOverlay) || !room || this.life.signal.aborted) {
      if (this.overlayTimer) {
        clearInterval(this.overlayTimer);
        this.overlayTimer = null;
        this.overlayPictures.clear();
        this.overlayLast = null;
        report([]);
      }
      return;
    }
    if (!this.overlayTimer) {
      this.overlayPictures = new Map();
      this.overlayTimer = setInterval(() => this.updateGameOverlay(true), 5000);
    }
    const preview = new Map(room.preview?.members?.map(m => [m.member_id, m]));
    const people = new Set(room.occupants);
    people.add(this.memberId);
    const rows = [];
    for (const id of people) {
      if (!Number.isSafeInteger(id) || id < 1) continue;
      const self = id === this.memberId;
      const state = preview.get(id);
      const muted = !!(state?.server_muted || room.serverMuted?.includes(id) ||
        (self ? call.muted || call.listening || this.deafened : state?.muted));
      const speaking = !muted && !(self && call.sendTrack?.enabled === false) &&
        this.speakingShown(id, this.speakingMembers.has(id) || (!self && state?.speaking));
      // Swift checks the whole roster, counting scalars rather than UTF-16 units.
      const raw = room.members?.get(id) || '';
      const name = onMac ? [...raw.replace(/[\p{Cc}\p{Cs}\p{Bidi_Control}\u2028\u2029]/gu, '').trim()].slice(0, 48).join('') : raw;
      const row = { id, name: name || 'Member', muted, speaking: !!speaking };
      if (rows.length < 8) rows.push(row);
      else if (speaking) {
        // Keep small calls still and make room for an off-list speaker.
        const index = rows.findLastIndex(r => !r.speaking);
        if (index >= 0) rows[index] = row;
      }
    }
    const pictures = this.overlayPictures;
    for (const id of pictures.keys()) if (!rows.some(r => r.id === id)) pictures.delete(id);
    const key = JSON.stringify(rows);
    let changed = false;
    for (const row of rows) {
      const id = row.id;
      const hash = this.overlayHash?.(id) || '';
      let entry = pictures.get(id);
      if (!entry || entry.hash !== hash) {
        entry = { hash, data: '', dirty: true };
        pictures.set(id, entry);
        this.overlayAvatar?.(id, hash).then(data => {
          if (!data || pictures.get(id) !== entry) return;
          if (onMac && !/^[A-Za-z0-9+/]{5461}[AQgw]==$/.test(data)) return;
          entry.data = data;
          entry.dirty = true;
          this.updateGameOverlay();
        }).catch(() => {});
      }
      if (heartbeat || entry.dirty) {
        if (entry.data || !onMac) row.avatar = entry.data;
        entry.dirty = false;
        changed = true;
      }
    }
    if (!changed && key === this.overlayLast) return;
    this.overlayLast = key;
    report(rows);
  }

  inputSettings(call) {
    const mode = call.modeField = node('select');
    mode.append(new Option('Voice activity', 'vad'), new Option('Push-to-talk', 'ptt'));
    mode.value = call.mode;
    mode.onchange = () => {
      this.setTransmit(mode.value);
    };
    const modeLabel = node('label', 'Input mode');
    modeLabel.append(mode);
    const gainLabel = node('label', '', 'range-field');
    const level = node('span');
    const gain = node('input');
    gain.type = 'range';
    gain.min = 0;
    gain.max = 200;
    gain.step = 5;
    gain.value = Math.round(call.gain * 100);
    call.showGain = percent => {
      gain.value=percent;
      level.textContent = 'Microphone volume · ' + gain.value + '%';
      syncRangeFill(gain);
    };
    let gainSaved = true;
    gain.oninput = () => { gainSaved = this.setGain(Number(gain.value)); };
    gain.onchange = () => { if (!gainSaved) this.micFeedback('Microphone volume changed for this session only.'); };
    call.showGain(Math.round(call.gain*100));
    gainLabel.append(level, gain);
    return [modeLabel, gainLabel];
  }

  // The input view's Sensitivity (voice activity only): Automatic follows
  // the room's noise floor; Manual shows the threshold, −60 to 0 dB. The
  // same preference as Settings › Voice & video (setSensitivity).
  sensitivityControls(call) {
    const prefs = () => this.preferences || {};
    const modeLabel = node('label', 'Sensitivity');
    const mode = node('select');
    mode.append(new Option('Auto', 'auto'), new Option('Manual', 'manual'));
    mode.dataset.field = 'sensitivity';
    modeLabel.append(mode);
    const thresholdLabel = node('label', '', 'range-field');
    const caption = node('span');
    const range = node('input');
    range.type = 'range';
    range.min = -60;
    range.max = 0;
    range.step = 1;
    range.dataset.field = 'threshold';
    thresholdLabel.append(caption, range);
    const paint = () => {
      const n = Number(range.value);
      caption.textContent = 'Threshold · ' + (n < 0 ? '−' : '') + Math.abs(n) + ' dB';
      syncRangeFill(range);
    };
    const refresh = () => {
      const vad = !this.isPtt(call);
      mode.value = prefs().sens === 'manual' ? 'manual' : 'auto';
      range.value = String(Number.isFinite(prefs().threshold) ? prefs().threshold : -40);
      modeLabel.hidden = !vad;
      thresholdLabel.hidden = !vad || mode.value !== 'manual';
      paint();
    };
    mode.onchange = () => { this.setSensitivity(mode.value); refresh(); };
    range.oninput = () => { this.setSensitivity('manual', Number(range.value)); paint(); };
    call.refreshSensitivity = refresh;
    refresh();
    return { rows: [modeLabel, thresholdLabel], refresh };
  }

  syncSoundboardBar() {
    const call = this.call;
    if (!call?.soundboardBar) return;
    const room = this.rooms.get(call.channel);
    const active = Array.isArray(room?.soundboard) ? room.soundboard : room?.soundboard ? [room.soundboard] : [];
    if (!active.length) {
      call.soundboardBar.hidden = true;
      call.soundboardBar.replaceChildren();
      return;
    }
    const latest = active[active.length - 1];
    const summary = active.length === 1
      ? `${latest.emoji || '🔊'} ${latest.name}`
      : `${latest.emoji || '🔊'} ${latest.name} (+${active.length - 1})`;
    const label = node('span', summary, 'sb-playing-label');
    const stopBtn = iconButton('Stop all soundboard audio', 'square', async () => {
      try {
        await this.store.host('soundboard', { op: 'stop', channel_id: call.channel });
      } catch {}
    });
    stopBtn.classList.add('sb-stop-btn');
    stopBtn.dataset.action = 'soundboard-stop-bar';
    call.soundboardBar.replaceChildren(label, stopBtn);
    call.soundboardBar.hidden = false;
  }

  ensureSoundboardListener(call, channel) {
    if (this.networkOffline || this.call !== call || !call.connected || call.soundboardListener || call.net === 'failed') return;
    clearTimeout(call.soundboardRetry);
    call.soundboardRetry = null;
    const media = SOUNDBOARD_TRACKS.map((track) => {
      const el = node('audio');
      el.dataset.source = 'soundboard';
      el.dataset.track = String(track);
      return el;
    });
    this.outputs.append(...media);
    let listener;
    const close = () => { peer.close(); media.forEach((el) => this.discard(el)); };
    const peer = new Peer(this.store, channel, () => {
      if (this.call !== call || call.soundboardListener !== listener) return;
      close();
      call.soundboardListener = null;
      if (call.connected && (!call.net || call.net === 'unstable') && !this.networkOffline) {
        clearTimeout(call.soundboardRetry);
        call.soundboardRetry = setTimeout(() => {
          call.soundboardRetry = null;
          if (this.call === call && call.connected && (!call.net || call.net === 'unstable') && !this.networkOffline) {
            this.ensureSoundboardListener(call, channel);
          }
        }, 2000);
      }
    });
    listener = { close, peer, connected: false };
    call.soundboardListener = listener;
    peer.start(SOUNDBOARD_TRACKS.map((track, i) => ({
      map: { kind: 'audio', track, codec: 'opus', direction: 'watch' },
      receive: (remote) => this.attach(media[i], remote),
    })), () => {
      listener.connected = true;
    }).catch((error) => peer.fail(error));
  }

  syncMics(room) {
    const call = this.call;
    if (!call || this.networkOffline) return;
    const mics = room.tracks.filter((t) =>
      t.kind === 'audio' && t.codec === 'opus' &&
      t.audio_kind === 'microphone' && t.member_id !== this.memberId
    ).sort((a, b) => a.track - b.track);
    // Microphones batch up to sixteen m-lines per receiver; all soundboard
    // audio shares one dedicated persistent receiver watching the reserved
    // soundboard tracks (240..254) without pinning generations, so bursts of
    // overlapping clips open zero new sessions and never disturb microphones.
    const wanted = new Map();
    for (let i = 0; i < mics.length; i += 16) {
      const batch = mics.slice(i, i + 16);
      wanted.set(batch.map((t) => publicationKey(room.channel, t)).join(','), batch);
    }
    for (const [key, listener] of call.listeners) {
      if (!wanted.has(key)) {
        listener.close();
        call.listeners.delete(key);
      }
    }
    for (const [key, batch] of wanted) {
      if (call.listeners.has(key)) continue;
      const media = batch.map((track) => {
        const el = node('audio');
        el.dataset.memberId = String(track.member_id);
        return el;
      });
      this.outputs.append(...media);
      // A receiver is part of the call's media path: its failure goes
      // through the same recovery as the publisher's (mediaFailed).
      const mediaGen = call.mediaGen || 0;
      const peer = new Peer(this.store, room.channel, (error) => {
        if (this.call !== call || call.listeners.get(key) !== listener) return;
        close();
        call.listeners.delete(key);
        // The gateway also closes a receiver when one of its publications
        // ends: once presence drops it, rebuild without a reconnect state.
        const timers = (call.listenerTimers ||= new Set());
        const timer = setTimeout(() => {
          timers.delete(timer);
          if (this.call !== call || (call.mediaGen || 0) !== mediaGen || call.net === 'failed' || this.networkOffline) return;
          const now = this.rooms.get(room.channel);
          const ended = !now || batch.some(t => !now.tracks.some(x => publicationKey(room.channel, x) === publicationKey(room.channel, t)));
          if (ended || error?.message === 'source_unavailable') { if (now) this.syncMics(now); this.checkHealth(call); }
          else this.mediaFailed(call, error);
        }, 1500);
        timers.add(timer);
      });
      const close = () => { peer.close(); media.forEach((el) => this.discard(el)); };
      const listener = { close, peer, connected: false };
      call.listeners.set(key, listener);
      peer.start(batch.map((track, i) => ({
        map: watchMap(track), receive: (remote) => this.attach(media[i], remote),
      })), () => {
        listener.connected = true;
        this.checkHealth(call);
      }).catch((error) => peer.fail(error));
    }
    this.ensureSoundboardListener(call, room.channel);
  }

  // The host moved this member to another room (rc.4 move_voice_member):
  // track the pending move until the destination loads or the user explicitly
  // cancels, without sending an intermediate leave heartbeat.
  followMove(from, to, { refreshBaseline = null } = {}) {
    if (!Number.isSafeInteger(to) || from === to) return false;
    let mode, muted, inputId;
    if (this.call?.channel === from) {
      mode = this.call.listening ? 'listen' : 'mic';
      if (mode === 'mic') inputId = this.call.mic?.value;
      muted = !!this.call.muted;
      this.cue('move');
      // Tear down the old room quietly without sending a leave heartbeat;
      // the server already moved this member's lease to `to`.
      this.endCall({ quiet: true, moved: true, suppressRoomChange: true });
    } else if (this.pendingMove?.to === from) {
      mode = this.pendingMove.mode;
      inputId = this.pendingMove.inputId;
      muted = !!this.pendingMove.muted;
      clearTimeout(this.pendingMoveTimer);
      this.pendingMoveTimer = null;
      this.cue('move');
    } else {
      return false;
    }
    this.failedMove = null;
    this.interruptedCall = null;
    this.dismissJoin();
    const move = { from, to, mode, muted, inputId, refreshBaseline, slow: false };
    const dest = this.rooms.get(to);
    if (dest && !dest.unavailable && !this.networkOffline) {
      this.pendingMove = move;
      this.completePendingMove();
      return true;
    }
    this.armMove(move);
    this.announce('Moving to ' + (dest?.name || 'another room') + '…');
    return true;
  }

  armMove(move) {
    clearTimeout(this.pendingMoveTimer);
    this.premuted = !!move.muted;
    this.pendingMove = move;
    this.refreshMicTests();
    const timer = setTimeout(() => {
      if (this.pendingMoveTimer !== timer || this.pendingMove !== move) return;
      this.pendingMoveTimer = null;
      // Surface a non-destructive Try again / Cancel nudge without releasing
      // the server voice slot: a queued refresh can still complete the move.
      move.slow = true;
      this.drawRejoinBar();
      this.drawIssue();
      this.announce('Still moving to ' + (this.rooms.get(move.to)?.name || 'another room') + '. Taking longer than expected.');
    }, this.pendingMoveTimeoutMs);
    this.pendingMoveTimer = timer;
    this.drawRejoinBar();
    this.drawIssue();
    this.onStateChange?.();
    this.onRequestRefresh?.();
  }

  markMoveLeft(channel) {
    this.left = { channel, n: (this.left?.n ?? 0) + 1 };
    const room = this.rooms.get(channel);
    if (room?.occupants?.includes(this.memberId)) {
      room.occupants = room.occupants.filter((id) => id !== this.memberId);
    }
  }

  setMoveFailure(move, reason, { canRetry = false, release = true } = {}) {
    if (!move) return false;
    clearTimeout(this.pendingMoveTimer);
    this.pendingMoveTimer = null;
    this.pendingMove = null;
    const name = move.name || this.rooms.get(move.to)?.name || 'that room';
    this.failedMove = {
      from: move.from ?? null,
      to: move.to,
      name,
      mode: move.mode,
      muted: !!move.muted,
      reason,
      canRetry: !!canRetry,
    };
    if (release) this.markMoveLeft(move.to);
    this.drawRejoinBar();
    this.drawIssue();
    this.redraw();
    const text = 'Couldn’t move to ' + name + '. ' + reason;
    this.notice.classList.add('is-announcement');
    this.notice.textContent = text;
    this.announce(text);
    if (release) this.onRoomChange?.();
    return true;
  }

  completePendingMove() {
    const move = this.pendingMove;
    if (!move || this.networkOffline) return false;
    const room = this.rooms.get(move.to);
    if (!room || room.unavailable) return false;
    // A room made a moment ago can be listed before this member's rights in it
    // are read. Unknown is not refused: ask for them once and keep waiting.
    if (this.joinUnsure?.(move.to)) {
      if (!move.asked) { move.asked = true; this.armMove(move); }
      return false;
    }
    const blocked = this.joinBlocked?.(move.to, { ignoreChannel: move.from });
    if (blocked) {
      const accessBlocked = !!this.joinBlocked?.(move.to, { accessOnly: true });
      this.setMoveFailure(move, blocked, { canRetry: !accessBlocked, release: true });
      return false;
    }
    clearTimeout(this.pendingMoveTimer);
    this.pendingMoveTimer = null;
    this.pendingMove = null;
    this.failedMove = null;
    this.premuted = !!move.muted;
    this.openRoom?.(move.to);
    this.confirmJoin(move.to, move.mode, null, { followingMove: true, moveFrom: move.from, devices: this.keptInput(move.inputId) });
    if (this.call?.channel !== move.to) {
      this.setMoveFailure({ ...move, name: room.name || 'that room' }, 'Your voice connection couldn’t be started. Try again.', {
        canRetry: true,
        release: true,
      });
      return false;
    }
    return true;
  }

  cancelPendingMove({ releaseServer = true, announce = true } = {}) {
    const move = this.pendingMove;
    if (!move) return false;
    clearTimeout(this.pendingMoveTimer);
    this.pendingMoveTimer = null;
    this.pendingMove = null;
    this.failedMove = null;
    const targetName = this.rooms.get(move.to)?.name || 'another room';
    if (releaseServer) this.markMoveLeft(move.to);
    this.drawRejoinBar();
    this.drawIssue();
    this.redraw();
    if (announce) {
      this.notice.classList.add('is-announcement');
      this.notice.textContent = 'Cancelled moving to ' + targetName + '.';
      this.announce('Cancelled moving to ' + targetName);
    }
    if (releaseServer) this.onRoomChange?.();
    return true;
  }

  recordMoveFailure(call, reason, { canRetry = true } = {}) {
    if (!call) return;
    this.setMoveFailure({
      from: call.moveFrom ?? null,
      to: call.channel,
      name: call.name || this.rooms.get(call.channel)?.name || 'that room',
      mode: call.listening ? 'listen' : 'mic',
      muted: !!call.muted,
      inputId: call.listening ? undefined : call.mic?.value,
    }, reason, { canRetry, release: false });
  }

  retryFailedMove() {
    const fm = this.failedMove;
    if (!fm || this.networkOffline) return Promise.resolve(false);
    this.failedMove = null;
    this.drawRejoinBar();
    this.drawIssue();
    const room = this.rooms.get(fm.to);
    if (room && !room.unavailable) {
      const blocked = this.joinBlocked?.(fm.to, { ignoreChannel: fm.from });
      if (blocked) {
        const accessBlocked = !!this.joinBlocked?.(fm.to, { accessOnly: true });
        this.setMoveFailure(fm, blocked, { canRetry: !accessBlocked, release: false });
        return Promise.resolve(false);
      }
      this.premuted = !!fm.muted;
      this.openRoom?.(fm.to);
      return this.confirmJoin(fm.to, fm.mode, null, { followingMove: true, moveFrom: fm.from, devices: this.keptInput(fm.inputId) });
    }
    this.armMove({ from: fm.from, to: fm.to, mode: fm.mode, muted: !!fm.muted, inputId: fm.inputId, refreshBaseline: null, slow: false });
    return Promise.resolve(false);
  }

  dismissFailedMove() {
    if (!this.failedMove) return;
    this.failedMove = null;
    this.drawRejoinBar();
    this.drawIssue();
    this.onStateChange?.();
  }

  // Disconnected by a moderator: the call or any pending move ends here too.
  followDisconnect(channel) {
    if (this.failedMove && (channel == null || this.failedMove.to === channel || this.failedMove.from === channel)) {
      this.dismissFailedMove();
    }
    if (this.pendingMove && (channel == null || this.pendingMove.to === channel || this.pendingMove.from === channel)) {
      this.cue('lost');
      this.cancelPendingMove({ releaseServer: false, announce: false });
      return;
    }
    if (this.call?.channel === channel) {
      this.cue('lost');
      this.endCall({ quiet: true });
    }
  }
  endCall({ preserveInterrupted = false, moved = false, quiet = false, suppressRoomChange = false } = {}) {
    const call = this.call;
    if (!call) return;
    this.callSleep?.ended(call, moved || preserveInterrupted);
    if (this.screenShare?.active?.channel === call.channel) this.screenShare.stop();
    if (!preserveInterrupted) {
      this.interruptedCall = null;
      if (!this.networkOffline || (!this.watching.size && !this.screenShare?.active)) {
        clearTimeout(this.offlineGraceTimer);
        this.offlineGraceTimer = null;
      }
    }
    const wasConnected = call.connected;
    const active = document.activeElement;
    const focusLost = !active || active === document.body || this.mount.contains(active);
    clearTimeout(call.deadline);
    clearTimeout(call.retry);
    clearTimeout(call.autoRetry);
    clearTimeout(call.decoderReporting?.timer);
    clearInterval(call.gateTimer);
    call.gateTimer = 0;
    call.gateClock?.stop();
    call.gateClock = null;
    // A publish still waiting on presence must not start a publisher after Leave.
    call.publishGen = (call.publishGen || 0) + 1;
    call.mediaGen = (call.mediaGen || 0) + 1;
    if (call.listenerTimers) { for (const t of call.listenerTimers) clearTimeout(t); call.listenerTimers.clear(); }
    removeSurface(this.connectionPop);
    this.finishActivation(call, false);
    this.micToast?.remove();
    this.privateTester?.stop();
    this.call = null;
    this.restoreCallOutput(call);
    this.updateGameOverlay?.();
    // Out of the room as this page draws it now, not when the host's next
    // presence says so (app.mjs keeps replies it sent before it heard of
    // the Leave from listing this member there again).
    if (!moved) {
      this.left = { channel: call.channel, n: (this.left?.n ?? 0) + 1 };
      const room = this.rooms.get(call.channel);
      if (room?.occupants?.includes(this.memberId)) room.occupants = room.occupants.filter((id) => id !== this.memberId);
    }
    // A join the host refused was never in the room: the caller says why.
    const refused = moved && !wasConnected;
    if (refused && !quiet) this.notice.textContent = '';
    else if (!(moved && quiet)) {
      this.notice.classList.add('is-announcement');
      this.notice.textContent = preserveInterrupted ? 'Offline · Voice paused in ' + call.name + '.' : 'Left ' + call.name + '.';
    }
    this.callDock.replaceChildren();
    call.settled.done(false);
    this.stopSpeakingMonitor();
    if (wasConnected && !moved && !quiet && !preserveInterrupted) {
      this.cue('leave');
      this.onConversationEnd?.();
    }
    if ((wasConnected || call.claiming || call.followingMove) && !suppressRoomChange) this.onRoomChange?.();
    call.life.abort();
    call.stopDeviceMonitor?.();
    this.stopPreview(call);
    stopStream(call.stream);
    call.sendTrack?.stop();
    call.nsNode?.destroy();
    call.nsNode = null;
    call.nsActive = false;
    call.transmit?.close().catch(() => {});
    call.publisher?.close();
    call.publisher = null;
    call.listeners.forEach((listener) => listener.close());
    clearTimeout(call.soundboardRetry);
    call.soundboardRetry = null;
    call.soundboardListener?.close();
    call.soundboardListener = null;
    this.screenShare?.bindDock(null,null);
    // Mute and deafen are the person's state, not the call's: they carry
    // over to the next call (the me strip shows and changes them anywhere).
    this.premuted = !!call.muted;
    for (const audio of this.outputs.querySelectorAll('audio')) {
      audio.muted = audio.dataset.sinkOnly === 'true' || !!(this.deafened || this.outputPaused);
    }
    if (this.boostCtx && !this.memberPipes.size) {
      this.boostCtx.close().catch(() => {});
      this.boostCtx = null;
    }
    this.syncAudioSession();
    this.reportDesktopVoice();
    this.replaceVoiceBar();
    this.redraw();
    if (!refused && !(moved && quiet)) this.announce(preserveInterrupted ? 'Offline. Voice paused in ' + call.name : 'Left ' + call.name);
    // Focus was on a control that is gone: the room's Join, else the
    // picture still playing or the viewer bar, else the room's sidebar
    // entry or the stage; never the page.
    if (focusLost && (!document.activeElement || document.activeElement === document.body || !document.activeElement.isConnected)) {
      this.lastFocus = null;
      this.focusFirst([
        ...(this.selectedRoom === call.channel ? this.joinArea.querySelectorAll('.join-prompt [data-action=confirm-voice], [data-action=show-join]') : []),
        ...this.tiles.querySelectorAll('.media-tile:not([hidden])'),
        ...this.viewerBar.querySelectorAll('button'),
        this.rooms.get(call.channel)?.channelButton,
      ]) || this.rescueFocus();
    }
  }

  // The call's controls drawn anew: what goes is removed closed (its Voice
  // controls popover, if open, through the page's surface manager).
  replaceVoiceBar(...nodes) {
    const keep = new Set(nodes);
    removeSurface(...this.stage.querySelectorAll(':scope > .voice-popover'));
    removeSurface(...[...this.voiceBar.children].filter((n) => !keep.has(n)));
    this.voiceBar.replaceChildren(...nodes);
  }

  watch(channel, track, replacement = null) {
    const room = this.rooms.get(channel);
    const key = publicationKey(channel, track);
    if (this.watching.has(key)) return this.watching.get(key).settled.promise;
    if (this.networkOffline || !room || track.member_id === this.memberId || this.watching.size >= 2 ||
        !room.tracks.some((t) => publicationKey(channel, t) === key)) return Promise.resolve(false);
    this.notice.textContent = '';
    this.clearEnded();
    this.stageView = 'stream';
    // A stream opened beside another shows at the same size (drawStage).
    this.focusTile = null;
    const name = room.members.get(track.member_id) || 'Member';
    const figure = node('figure', '', 'media-tile');
    figure.tabIndex = 0;
    figure.setAttribute('aria-label', name + '’s stream');
    const video = node('video');
    video.muted = video.playsInline = video.disableRemotePlayback = true;
    video.setAttribute('aria-hidden', 'true');
    // A phone fills the screen its own way (mobile.mjs: two streams, the
    // window when fullscreen is refused, the safe areas).
    const toggleFull = () => {
      if (this.onFullscreen?.(figure)) return;
      if (document.fullscreenElement === figure) document.exitFullscreen?.().catch(() => {});
      else figure.requestFullscreen?.().catch(() => {});
    };
    video.ondblclick = toggleFull;

    // Top left: LIVE, who and what, how many watch (mockup streamOv `who`).
    const who = node('div', '', 'ov tl');
    const whoGlass = node('span', '', 'glass stream-who');
    const viewers = node('span', '', 'glass viewer-count');
    who.append(node('span', 'LIVE', 'live'), whoGlass, viewers);
    const paintWho = live => {
      const title = !live.paused && live.title ? ' · ' + streamTitle(live.title, name) : '';
      if (whoGlass.dataset.title !== title) {
        whoGlass.dataset.title = title;
        whoGlass.replaceChildren(this.memberBadge(live.member_id), node('b', name), node('span', title, 'stream-title'));
      }
      viewers.hidden = !Number.isSafeInteger(live.viewers) || live.viewers < 0;
      if (!viewers.hidden) {
        viewers.replaceChildren(svgIcon('eye', 'xs'), String(live.viewers));
        viewers.title = live.viewers + ' watching';
        viewers.setAttribute('aria-label', viewers.title);
      }
    };
    // Top right: the quality chip, full and short (mockup `qual`).
    const quality = node('div', '', 'ov tr');
    const chip = button('', () => toggleStats(statsBox.hidden, chip));
    chip.className = 'glass mono spec-pill';
    chip.dataset.streamAction = 'stats';
    chip.dataset.shortcutFor = 'stream-stats';
    chip.dataset.title = 'Stream quality and stats';
    chip.setAttribute('aria-expanded', 'false');
    const dot = node('span', '', 'gd');
    const full = node('span', '', 'qfull'), short = node('span', '', 'qshort');
    const duoQuality = node('span','','duo-quality');
    chip.append(dot, full, short, duoQuality);
    quality.append(chip);
    // Bottom left: this stream's own volume (mockup `svol`).
    const volume = node('div', '', 'ov bl stream-volume');
    const volGlass = node('span', '', 'glass vol');
    const speaker = button('', () => { view.autoSound = false; this.toggleGame(view); });
    speaker.className = 'stream-speaker';
    speaker.dataset.action = 'stream-audio';
    const volSlider = node('input', '', 'tr studio-range stream-vol-slider');
    volSlider.type = 'range';
    volSlider.min = '0';
    volSlider.max = '100';
    // The stream's own volume as this member last set it for this person
    // (rc.8), else the game audio volume from Settings.
    const savedPct = this.streamVolumeOf(track.member_id);
    const initPct = savedPct ?? Math.round((this.gameVolume ?? 1) * 100);
    volSlider.value = String(initPct);
    volSlider.setAttribute('aria-valuetext', initPct + '%');
    volSlider.setAttribute('aria-label', name + '’s stream volume');
    syncRangeFill(volSlider);
    const volReadout = node('span', initPct + '%', 'mono stream-vol-readout');
    volSlider.oninput = () => {
      const pct = Number(volSlider.value);
      syncRangeFill(volSlider);
      volReadout.textContent = pct + '%';
      volSlider.setAttribute('aria-valuetext', pct + '%');
      view.volume = pct / 100;
      view.autoSound = false;
      if (this.game?.view === view) this.setGameVolume(this.duckedGameVolume(view));
      else if (pct > 0 && view.gameTrack) this.toggleGame(view);
    };
    volSlider.onchange = () => this.rememberStreamVolume(track.member_id, Number(volSlider.value));
    volGlass.append(speaker, volSlider, volReadout);
    volume.append(volGlass);

    // Bottom right: Stop watching, Stats, Pop out, Theater, Fullscreen.
    const actions = node('div', '', 'ov br stream-actions');
    const stop = button('', () => this.stopWatch(key, true));
    stop.className = 'glass stream-stop';
    stop.append(svgIcon('x', 'xs'), node('span', 'Stop watching', 'stop-label'));
    const pop = button('', () => {
      if (document.pictureInPictureElement === video) document.exitPictureInPicture().catch(e => this.report(e));
      else video.requestPictureInPicture?.().catch(e => this.report(e));
    });
    pop.disabled = !document.pictureInPictureEnabled;
    const theaterBtn = button('', () => this.setTheater(!this.theater));
    theaterBtn.setAttribute('aria-pressed', String(this.theater));
    const fullBtn = button('', toggleFull);
    // Phone: the stream's volume opens from a 44 px button (mockup mvid).
    const volBtn = button('', () => {
      const open = !figure.classList.contains('show-volume');
      // One panel at a time over a small picture: volume or stats.
      if (open && !statsBox.hidden) toggleStats(false);
      figure.classList.toggle('show-volume', open);
      volBtn.setAttribute('aria-expanded', String(open));
      this.schedulePlaybackFit();
      if (open) volSlider.focus({preventScroll:true});
    });
    volBtn.className = 'glass ibtn stream-vol-btn';
    volBtn.setAttribute('aria-expanded', 'false');
    volBtn.setAttribute('aria-label', 'Stream volume');
    volBtn.title = 'Stream volume';
    volBtn.append(svgIcon('sliders', 's'));
    const phoneSpeaker = button('', () => speaker.click());
    phoneSpeaker.className = 'glass ibtn phone-speaker';
    phoneSpeaker.setAttribute('aria-label', 'Play stream audio');
    const keyed = [['stop', stop, 'Stop watching', 'x'], ['pop', pop, 'Pop out', 'pip'], ['theater', theaterBtn, 'Theater', 'theater'], ['full', fullBtn, 'Fullscreen', 'max']];
    for (const [id, control, label, symbol] of keyed) {
      control.dataset.streamAction = id;
      control.dataset.shortcutFor = 'stream-' + id;
      control.dataset.title = label;
      control.setAttribute('aria-label', id === 'stop' ? 'Stop watching ' + name + '’s stream' : label);
      if (id !== 'stop') {
        control.className = 'glass ibtn';
        control.append(svgIcon(symbol, 'xs'));
      }
    }
    actions.append(stop, pop, theaterBtn, phoneSpeaker, volBtn, fullBtn);

    // Stream stats (mockup parts › stats): inside the picture, scrolls when
    // the picture is short. The panel is a focusable region, so the keyboard
    // scrolls it (arrows, Page Down); Esc returns to the control that opened it.
    const statsBox = node('div', '', 'stream-stats-overlay panel');
    statsBox.hidden = true;
    statsBox.setAttribute('role', 'region');
    statsBox.setAttribute('aria-label', name + '’s stream stats');
    statsBox.tabIndex = 0;
    let statsOpener = null;
    // Esc still closes the panel after Tab has moved focus out of the
    // picture (the figure's own keydown no longer sees it). Anything that
    // handled Esc itself (a menu, a dialog) marks the event and wins.
    const statsEscape = e => {
      if (e.key !== 'Escape' || e.defaultPrevented || statsBox.hidden || e.target.closest?.('.media-tile')) return;
      if (this.lastStats !== view) return;
      toggleStats(false);
      e.preventDefault();
    };
    const toggleStats = (open = statsBox.hidden, opener = document.activeElement) => {
      document.removeEventListener('keydown', statsEscape);
      if (open) document.addEventListener('keydown', statsEscape);
      if (open && figure.classList.contains('show-volume')) {
        figure.classList.remove('show-volume');
        volBtn.setAttribute('aria-expanded', 'false');
      }
      const wasOpen = !statsBox.hidden;
      statsBox.hidden = !open;
      figure.classList.toggle('show-stats', open);
      chip.setAttribute('aria-expanded', String(open));
      this.paintChip(view);
      this.schedulePlaybackFit();
      if (open) {
        this.lastStats = view;
        this.paintViewStats(view);
        if (!view.native) this.sampleView(view);
        if (!wasOpen) {
          statsOpener = figure.contains(opener) && opener !== statsBox ? opener : figure;
          statsBox.scrollTop = 0;
          statsBox.focus({preventScroll:true});
        }
      } else if (wasOpen) {
        if (this.lastStats === view) this.lastStats = null;
        const from = document.activeElement;
        if (statsBox.contains(from) || from === chip || from === document.body) {
          const target = [statsOpener, view.more, chip, figure].find(el => el?.isConnected && el.checkVisibility());
          target?.focus({preventScroll:true});
        }
      }
    };
    const state = node('span', 'Connecting…', 'stream-connecting shimmer');
    const cancel = replacement && button('Cancel', () => {
      if (this.watching.get(key) === view && view.replacement) this.stopWatch(key, true);
    });
    if (cancel) {
      state.className = 'stream-connecting replacement-pending';
      cancel.className = 'btn switch-cancel';
      cancel.setAttribute('aria-label', 'Cancel connecting to ' + name + '’s stream');
      state.append(cancel);
    }
    // The browser held the stream's sound back (autoplay): one clear way on.
    const soundBtn = button('', () => { if (this.game?.view === view) this.enablePlayback(this.game.audio); });
    soundBtn.className = 'glass stream-sound';
    soundBtn.dataset.action = 'stream-sound';
    soundBtn.append(svgIcon('vol', 'xs'), node('span', 'Click for sound'));
    soundBtn.hidden = true;
    const previewCaption = node('div', '', 'share-offer-footer watched-preview-footer');
    const info = node('div', '', 'share-offer-info');
    info.append(node('strong', name + '’s stream', 'share-offer-title'), node('small', 'Watching · live in ' + room.name, 'share-offer-sub'));
    // Already watched: Grid offers Focus, not Watch.
    const expand = button('', () => this.setStageView('stream'));
    expand.classList.add('watch-cta');
    expand.setAttribute('aria-label', 'Show ' + name + '’s stream in Focus');
    expand.append(svgIcon('focus'), node('span', 'Focus'));
    previewCaption.append(info, expand);
    const picture = node('div', '', 'stream-picture');
    picture.append(video, who, quality, volume, actions, statsBox, soundBtn, state);
    figure.append(picture, previewCaption);
    figure.onkeydown = e => {
      if (e.key === 'Escape' && (!statsBox.hidden || figure.classList.contains('show-volume'))) {
        if (!statsBox.hidden) toggleStats(false);
        else {
          const fromVolume = figure.querySelector('.stream-volume')?.contains(document.activeElement);
          figure.classList.remove('show-volume');
          volBtn.setAttribute('aria-expanded', 'false');
          this.schedulePlaybackFit();
          (fromVolume && volBtn.checkVisibility() ? volBtn : figure).focus({preventScroll:true});
        }
        e.stopPropagation();
        e.preventDefault();
      }
    };
    // Resolves true once the stream's connection is up, false if it stops first.
    const legId = 'leg-' + (++this.nextLegSeq);
    const view = { started: Date.now(), channel, key, legId, track, replacement, publication: replacement?.publication || track, name, figure, video, speaker, phoneSpeaker, soundBtn, autoSound: replacement?.autoSound ?? true, allowOriginal: replacement?.allowOriginal ?? true, volumeBox: volume, volSlider, volReadout, theaterBtn,
      chip, dot, full, short, duoQuality, statsBox, toggleStats, statsEscape, paintWho, stats: null, trace: [],
      framesPresented: 0, lastPresentedAt: null, vfcHandle: null, vfcSupported: typeof video.requestVideoFrameCallback === 'function', settled: settleable() };
    // A displayed default is not an override. Keep following Settings
    // until the viewer adjusts this person's stream slider.
    view.volume = savedPct == null ? null : savedPct / 100;
    // Right-click: the stream's own menu, in every layout (rc.8).
    figure.addEventListener('contextmenu', (e) => {
      if (!this.onStreamMenu || e.target.closest('input')) return;
      e.preventDefault();
      this.onStreamMenu(view, e);
    });
    this.watching.set(key, view);
    bindPlaybackControls(this, view, { picture, actions, stop, pop, volBtn, volGlass, whoGlass });
    this.bindFocusTile(figure);
    this.tiles.append(figure);
    // The Fullscreen control says what it does now (rc.3 F-21).
    view.paintFull = () => {
      const on = document.fullscreenElement === figure;
      fullBtn.dataset.title = on ? 'Exit fullscreen' : 'Fullscreen';
      fullBtn.setAttribute('aria-label', fullBtn.dataset.title);
      fullBtn.setAttribute('aria-pressed', String(on));
      paintHints(figure);
    };
    document.addEventListener('fullscreenchange', view.paintFull);
    paintHints(figure);
    this.paintChip(view);
    this.redraw();
    this.updateGameAudio(view, room.tracks.find(t => publicationKey(channel,t) === key) || track, room);
    const connected = () => {
      if (view.replacement) {
        view.replacement = null;
        if (document.activeElement === cancel) figure.focus({preventScroll:true});
        state.textContent = 'Waiting for video…';
      }
      view.connected = true;
      view.settled.done(true);
      this.autoSound(view);
    };
    const receive = (publication) => {
      if (this.watching.get(key) !== view || view.stopping || view.peer || this.networkOffline) return;
      view.publication = publication;
      const peer = view.peer = new Peer(this.store, channel, (error) => {
        if (this.watching.get(key) !== view || view.peer !== peer || view.stopping) return;
        if (view.replacement && !['forbidden','not_found','unauthenticated','member_removed','server_identity_changed'].includes(error.message))
          return this.stopWatch(key, false, error.message === 'unsupported_codec' ? 'unsupported' : 'connection');
        this.stopWatch(key);
        this.report(error, channel);
      });
      video.onplaying = () => {
        state.remove();
        if (!view.vfcSupported) view.resumeFrame?.();
        this.paintChip(view);
      };
      video.onresize = () => {
        if (view.stats && video.videoWidth && video.videoHeight) {
          view.stats.width = video.videoWidth;
          view.stats.height = video.videoHeight;
        }
        this.paintChip(view);
        if (!view.statsBox.hidden) this.paintViewStats(view);
        this.fitStreams();
      };
      if (view.vfcSupported) {
        const onFrame = (now, metadata) => {
          if (this.watching.get(key) !== view || view.stopping) {
            view.vfcHandle = null;
            return;
          }
          view.vfcHandle = video.requestVideoFrameCallback(onFrame);
          view.resumeFrame?.();
          view.framesPresented = (view.framesPresented || 0) + 1;
          // A single callback can cover several submissions to the compositor.
          view.compositorFrames = metadata?.presentedFrames;
          view.compositorAt = metadata?.presentationTime ?? now;
          view.lastPresentedAt = Date.now();
          this.reportQuality?.frame?.(view, now);
        };
        view.vfcHandle = video.requestVideoFrameCallback(onFrame);
      }
      // One sampler per stream: its chip, its stats panel and (when it is the
      // visible stream) the statusline all read this stream's own numbers.
      view.sampler = setInterval(() => this.sampleView(view), 1000);
      peer.start([{ map: watchMap(publication), receive: (remote, receiver) => {
        if (this.watching.get(key) !== view || view.stopping) return;
        view.videoReceiver = receiver;
        view.playoutMs = 50;
        this.attach(video, remote);
      } }], () => {
        if (this.watching.get(key) !== view || view.stopping) return;
        connected();
        this.reportQuality?.(this.rooms.get(view.channel), view, view.publication, false);
      }).catch((error) => peer.fail(error));
    };
    const browser = () => this.decodeState(view.replacement?.publication || track).then(async problem => {
      if (this.watching.get(key) !== view || view.stopping) return;
      if (view.replacement) {
        const selected = view.replacement.publication;
        if (problem === 'unsupported') return this.stopWatch(key, false, problem);
        const live = this.rooms.get(channel)?.tracks.find(t => publicationKey(channel, t) === publicationKey(channel, selected));
        if (!live || live.codec !== selected.codec || live.format?.height !== selected.format?.height) {
          return this.stopWatch(key, false, 'ended');
        }
        receive(live);
        return;
      }
      if (!problem) { receive(track); return; }
      const smooth = await smoothRendition(this, channel, track);
      if (this.watching.get(key) !== view || view.stopping || this.networkOffline) return;
      if (smooth) {
        view.allowOriginal = problem === 'heavy';
        receive(smooth);
        this.paintChip(view);
        return;
      }
      state.remove();
      const mid = node('div','','decode-state');
      const codecName = ({h265:'HEVC',h264:'H.264'})[track.codec] || track.codec.toUpperCase();
      const title = problem === 'unsupported' ? 'This device can’t play this stream.' : '4K ' + codecName + ' may stutter';
      mid.append(node('b',title),node('span',problem === 'unsupported' ? 'No ' + codecName + ' decoder' : 'This device may struggle at full resolution.'));
      const actions = node('div');
      if (problem === 'heavy') {
        // The decoder's estimate is not the last word: the member may try the
        // full stream anyway (a fast CPU often keeps up).
        const anyway = button('Watch anyway', () => { view.decodeOverlay = false; video.removeAttribute('poster'); mid.remove(); receive(track); figure.focus(); });
        actions.append(anyway);
        const guidance = node('small', 'This device reports that software decoding at the source resolution may drop frames.');
        guidance.hidden = true;
        const why = button('Why?', () => {
          guidance.hidden = !guidance.hidden;
          why.setAttribute('aria-expanded', String(!guidance.hidden));
        });
        why.classList.add('why');
        why.setAttribute('aria-expanded', 'false');
        actions.append(why);
        mid.append(actions, guidance);
      } else mid.append(actions);
      const callLine = node('small',this.call ? 'You’re still in ' + this.call.name + ' · ' : '');
      const destination = this.call?.channel === channel ? 'the ' + room.name + ' call' : view.origin?.label || room.name;
      const back = button('Back to ' + destination,()=>this.stopWatch(key,true));
      back.className = 'back'; callLine.append(back); mid.append(callLine);
      picture.append(mid); view.decodeOverlay = true; this.paintStills(); this.announce(title); mid.querySelector('button').focus();
      // A heavy stream can still be watched by explicit choice, and that
      // connection settles the original Watch; leaving settles it false.
      if (problem === 'unsupported') view.settled.done(false);
    });
    const native = view.publication.track === track.track && nativeCodecs(this);
    if (!native || !Number.isSafeInteger(track.generation)) browser();
    else native.then(supported => {
      if (this.watching.get(key) !== view || view.stopping) return;
      if (this.networkOffline) { this.stopWatch(key); return; }
      if (this.nativePlayback === false || !supported?.has(track.codec)) { browser(); return; }
      view.vfcSupported = false;
      view.native = startNativeView(this, view, {
        ready: () => {
          connected();
          state.remove();
        },
        ended: () => this.streamEnded(view),
        fallback: () => {
          view.native = null;
          view.nativeWatchId = null;
          this.reportQuality?.stop?.(view);
          view.stats = null;
          view.connected = false;
          view.vfcSupported = typeof video.requestVideoFrameCallback === 'function';
          // A failed join or stale generation says nothing about the GPU.
          // Keep this watch in the browser, but let a later Watch try again.
          if (this.networkOffline || this.life.signal.aborted) { this.stopWatch(key); return; }
          picture.append(state);
          view.browserFallback = true;
          this.announce('Trying browser playback.');
          browser();
        },
      });
    });
    return view.settled.promise;
  }

  setNativePlayback(enabled) {
    if (this.nativePlayback === enabled) return;
    this.nativePlayback = enabled;
    if (this.call) {
      clearTimeout(this.call.decoderReporting?.timer);
      this.call.decoderReporting = null;
      this.reportDecoders(this.call);
    }
  }

  async decodeState(track) {
    if (!SUPPORTED_VIDEO_CODECS.includes(track.codec) || !codecs('video',track.codec).length) return 'unsupported';
    if (!['av1','h264','h265'].includes(track.codec) || !(track.format?.height >= 2160)) return null;
    const info = await this.decoderInfo(track.codec,track.format);
    // Generic H.26x estimates omit the negotiated profile. If RTP advertises
    // the codec, leave the option to try the actual stream.
    if (info?.supported === false) return track.codec === 'av1' ? 'unsupported' : 'heavy';
    return info?.smooth === false && info.powerEfficient === false ? 'heavy' : null;
  }

  async decoderInfo(codec,format) {
    let timer, pc;
    try {
      const mac = (codec === 'av1' || codec === 'h265') && isMacApp();
      if (mac) {
        if (!codecs('video',codec).length) return {supported:false};
        pc = new RTCPeerConnection({iceServers:[],bundlePolicy:'max-bundle'});
      }
      const estimate = navigator.mediaCapabilities?.decodingInfo({type:'webrtc',video:{
        contentType:'video/' + codec.toUpperCase(),width:format.width,height:format.height,
        framerate:format.fps || 60,bitrate:format.bitrate || 15000000}});
      if (!estimate) return null;
      const probe = Promise.all([estimate, mac ? macReceiveOffer(codec,pc) : true]);
      const [info, offered] = await Promise.race([probe, new Promise(resolve => {
        timer = setTimeout(() => resolve([null,true]), 1000);
      })]);
      if (!offered) return {supported:false};
      if (!mac || !info) return info;
      // WebKit can under-report AV1 power efficiency (bug 311593).
      // This is a room capability, never a measurement of live playback.
      const hardware = codec === 'av1' ? window.noiseMac.av1HardwareDecode : window.noiseMac.hevcHardwareDecode;
      // Some Mac WebKit builds return an empty file estimate for the AV1
      // WebRTC query. It says nothing about RTP. Trust the actual recvonly
      // offer plus VideoToolbox in that case, never a negative RTC result.
      if (codec === 'av1' && info.configuration?.type === 'file' && !info.configuration.video)
        return hardware === true ? {supported:true,powerEfficient:true} : null;
      if (info.supported !== true) return info.supported === false ? info : null;
      return {...info, powerEfficient:hardware === true};
    } catch { return null; }
    finally { clearTimeout(timer); pc?.close(); }
  }

  async reportDecoders(call) {
    if (!call?.connected || this.call !== call || this.networkOffline || this.hostDown) return;
    const lease = () => {
      const room = this.rooms.get(call.channel);
      return room?.streaming ? room.preview?.members?.find(m => m.member_id === this.memberId)?.occupancy : undefined;
    };
    const occupancy = lease();
    const client_id = this.clientId?.();
    if (!Number.isSafeInteger(occupancy) || !client_id) return;
    // A quiet room can go 20 seconds without a refresh. Retry transient
    // failures independently of rendering, only for this call and lease.
    let state = call.decoderReporting;
    if (state?.occupancy !== occupancy || state.client_id !== client_id) {
      clearTimeout(state?.timer);
      state = call.decoderReporting = {occupancy, client_id, attempts:0};
    }
    if (state.blocked) return;
    state.blocked = true;
    let complete = false;
    try {
      const native = await nativeCodecs(this);
      const reports = await Promise.all(['av1','h264','vp9','vp8','h265'].map(async codec=>{
        if (native?.has(codec)) return {codec,state:'hardware'};
        const info = await this.decoderInfo(codec,{width:2560,height:1440,fps:60});
        return {codec,state:!codecs('video',codec).length || info?.supported === false ? 'unsupported' :
          !info ? 'unknown' : info.powerEfficient ? 'hardware' : 'software'};
      }));
      if (this.call !== call || !call.connected || this.networkOffline || this.hostDown ||
          call.decoderReporting !== state || lease() !== occupancy || this.clientId?.() !== client_id) return;
      const signature = reports.map(r => r.state).join(',');
      if (state.sent !== signature) {
        await this.store.host('streaming',{op:'report_decoders',channel:call.channel,occupancy,client_id,reports});
        state.sent = signature;
      }
      complete = !this.nativeRetryAfter && reports.every(r => r.state !== 'unknown');
    } catch {
      // The first post can race the host's lease registration.
    } finally {
      const delay = [1000, 5000, 30000][state.attempts++];
      if (!complete && delay && this.call === call && call.decoderReporting === state) {
        state.timer = setTimeout(() => {
          if (call.decoderReporting !== state) return;
          state.blocked = false;
          this.reportDecoders(call);
        }, delay);
      }
    }
  }

  // A stream's numbers from its own receiver, about once a second.
  async sampleView(view) {
    const pc = view.peer?.pc;
    if (!pc || this.watching.get(view.key) !== view || view.stopping || view.samplingPc === pc) return;
    view.samplingPc = pc;
    let report;
    try {
      report = await pc.getStats().catch(() => null);
    } finally {
      if (view.samplingPc === pc) view.samplingPc = null;
    }
    if (!report || this.watching.get(view.key) !== view || view.stopping || view.peer?.pc !== pc) return;
    recordReceiverSample(view, report, { blocked: this.blocked?.has?.(view.video) });
    updateVideoPlayout(view);
    if (view.stats) view.stats.playoutMs = view.playoutMs;
    this.reportQuality?.(this.rooms.get(view.channel), view, view.publication, false);
    if (!view.legId) {
      this.nextLegSeq = (this.nextLegSeq || 0) + 1;
      view.legId = 'leg-' + this.nextLegSeq;
    }
    const legId = view.legId;
    const trace = view.trace;
    if (this.legTraces) {
      this.legTraces.set(legId, trace);
      while (this.legTraces.size > 8) {
        const oldest = this.legTraces.keys().next().value;
        if (oldest === undefined) break;
        this.legTraces.delete(oldest);
      }
    }
    this.paintChip(view);
    if (!view.statsBox.hidden) this.paintViewStats(view);
  }

  getDiagnosticTraces() {
    const out = {};
    for (const [legId, entries] of this.legTraces || []) {
      out[legId] = entries.map((e) => ({ ...e }));
    }
    return out;
  }

  // Use the picture's own volume path, including its per-person preference.
  streamMenu(view) {
    const control = id => view.figure.querySelector('[data-stream-action="' + id + '"]');
    const entries = [];
    const current = () => this.watching.get(view.key) === view && !view.stopping;
    if (view.gameTrack) {
      const row = node('div', '', 'menu-volume');
      const text = node('span', '', 'menu-volume-label tabular');
      const slider = view.volSlider.cloneNode();
      slider.className = 'studio-range member-vol-slider';
      const show = () => {
        slider.value = view.volSlider.value;
        slider.setAttribute('aria-valuetext', slider.value + '%');
        text.textContent = 'Volume · ' + slider.value + '%';
        syncRangeFill(slider);
      };
      show();
      slider.oninput = () => {
        if (!current() || !view.gameTrack) return;
        view.volSlider.value = slider.value;
        view.volSlider.oninput();
        show();
        const mute = row.parentNode?.querySelector('[data-key="audio"]');
        if (mute) {
          mute.querySelector('span').textContent = 'Mute stream audio';
          mute.querySelector('use').setAttribute('href', '#i-volx');
        }
      };
      slider.onchange = () => { if (current() && view.gameTrack) view.volSlider.onchange(); };
      row.append(text, slider);
      const on = this.game?.view === view;
      entries.push(row, { symbol: on ? 'volx' : 'vol', label: on ? 'Mute stream audio' : 'Play stream audio',
        key: 'audio', run: () => { if (current() && view.gameTrack) view.speaker.click(); } });
    }
    const full = document.fullscreenElement === view.figure;
    entries.push({ symbol: 'max', label: full ? 'Exit fullscreen' : 'Fullscreen', key: 'full', run: () => control('full')?.click() });
    entries.push({ symbol: 'theater', label: this.theater ? 'Exit theater' : 'Theater', key: 'theater', run: () => view.theaterBtn.click() });
    const pop = control('pop');
    if (pop && !pop.disabled && !view.native) entries.push({ symbol: 'pip', label: document.pictureInPictureElement === view.video ? 'Back from pop-out' : 'Pop out', key: 'pop', run: () => pop.click() });
    const leads = this.stageView === 'stream' && (this.focusTile === view.figure || this.stage.dataset.streamCount === '1');
    if (!leads) entries.push({ symbol: 'focus', label: 'Focus', key: 'focus', run: () => { if (current()) { this.focusTile = view.figure; this.setStageView('stream'); } } });
    entries.push({ symbol: 'chart', label: 'Stats', key: 'stats', run: () => { if (current()) view.toggleStats(true, view.chip); } });
    entries.push('sep', { symbol: 'x', label: 'Stop watching', key: 'stop', run: () => { if (current()) this.stopWatch(view.key, true); } });
    return entries;
  }

  paintChip(view) {
    const s = view.stats;
    const publication = view.publication || view.track;
    // Prefer live decoded video dimensions over cached stats; never fabricate
    // decoded dimensions or measured FPS from source rendition metadata.
    const width = view.video?.videoWidth || s?.width || 0;
    const height = view.video?.videoHeight || s?.height || 0;
    const fps = Number.isFinite(s?.fps) ? s.fps : null;
    const codec = s?.codec || String(publication?.codec || '').toUpperCase();
    const full = [codec, width && height ? width + '×' + height : '', fps != null ? fps + ' fps' : '', s?.mbps != null ? s.mbps.toFixed(1) + ' Mbps' : ''].filter(Boolean).join(' · ');
    const tier = height >= 2160 ? '4K' : height >= 1440 ? '1440p' : height ? height + 'p' : '';
    const shortTier = tier ? (fps != null ? (fps === 0 ? tier + ' · 0 fps' : tier + fps) : tier) : (fps != null ? fps + ' fps' : '');
    const short = [codec, shortTier].filter(Boolean).join(' · ');
    if (view.full.textContent !== full) view.full.textContent = full;
    if (view.short.textContent !== short) view.short.textContent = short;
    const duo = [codec, tier, fps != null ? fps + ' fps' : ''].filter(Boolean).join(' · ');
    if (view.duoQuality.textContent !== duo) view.duoQuality.textContent = duo;
    view.chip.hidden = !full && !view.picture?.dataset.playback;
    view.dot.hidden = s?.hw == null && !s?.sustainedFreeze;
    view.dot.classList.toggle('amber', s?.hw === false || s?.sustainedFreeze === true);
    const label = 'Stream quality: ' + full + (s?.hw === true ? ', hardware decode' : s?.hw === false ? ', software or limited decode' : '') + (s?.limitingReason ? ', ' + s.limitingReason : '') + '. Open stats';
    const mode = view.picture?.dataset.playback;
    const waiting = !shortTier && mode;
    const closing = !!view.statsBox && !view.statsBox.hidden;
    const accessible = waiting ? (closing ? 'Close stats' : 'Open stats · No reading yet') :
      closing ? label.replace(/Open stats$/, 'Close stats') : label;
    if (mode === 'duo') view.chip.setAttribute('aria-pressed', String(!!closing));
    else view.chip.removeAttribute('aria-pressed');
    if (view.chip.getAttribute('aria-label') !== accessible) view.chip.setAttribute('aria-label', accessible);
    view.fitReading?.({ tier, shortTier, fps, codec: s?.receivedCodec ?? s?.codec });
    // The tooltip names the current Stats key, also right after a rebind.
    const key = document.body.dataset.shortcutHints === 'on' && shortcutLabel('stream-stats');
    const title = (closing ? 'Close stats' : 'Stream quality and stats') + (key ? ' (' + key + ')' : '');
    if (view.chip.title !== title) view.chip.title = title;
  }

  paintViewStats(view) {
    const s = view.stats || {};
    const fmtAgo = (ms) => ms == null ? null : (ms / 1000).toFixed(1) + 's ago';
    const lastFrame = s.msSinceDecoded != null
      ? fmtAgo(s.msSinceDecoded) + (s.msSincePresented != null ? ' (shown ' + fmtAgo(s.msSincePresented) + ')' : '')
      : (s.playbackState === 'startup' ? 'none yet' : null);
    const lossDisplay = s.recentLoss === undefined ? s.loss : s.recentLoss;
    const rows = [
      ['codec', s.codec ? s.codec + (s.hw === true ? ' · hw decode' : s.hw === false ? ' · software or limited' : '') : null],
      ['received', s.width && s.height ? s.width + '×' + s.height : null],
      ['frame rate', s.fps != null ? s.fps + (s.sourceFps ? ' / ' + s.sourceFps : '') + ' fps' : (s.sourceFps ? '— / ' + s.sourceFps + ' fps' : null), !s.sustainedFreeze && s.fps != null && s.sourceFps && s.fps >= s.sourceFps * 0.95],
      ['last frame', lastFrame, !s.sustainedFreeze && s.msSinceDecoded != null && s.msSinceDecoded < 1000],
      ['bitrate', s.mbps != null ? s.mbps.toFixed(1) + ' Mbps' : null],
      ['jitter buffer', s.buffer != null ? s.buffer + ' ms' : null],
      ['dropped · freezes', s.dropped != null || s.freezes != null ? (s.dropped ?? '—') + ' · ' + (s.freezes ?? '—') + (s.freezes > 0 && s.freezesDur > 0 ? ` (${s.freezesDur.toFixed(1)}s)` : '') : null, !s.sustainedFreeze && s.dropped === 0],
      ['keyframes', s.keyFrames != null ? String(s.keyFrames) : null],
      ['packet loss', lossDisplay != null ? lossDisplay.toFixed(2) + ' %' : null, lossDisplay === 0],
      ['path', s.path],
    ];
    if (view.browserFallback) rows.push(['playback', 'Browser decoder after native playback failed']);
    if (view.native && s.compositorFps != null) rows.push(['presented', s.compositorFps + ' fps']);
    if (s.playbackState && s.playbackState !== 'active') rows.push(['state', s.playbackState]);
    if (s.limitingReason) rows.push(['limiting', s.limitingReason]);
    if (view.picture?.dataset.playback && !view.video?.videoHeight && !s.height && !Number.isFinite(s.fps)) {
      const offered = view.publication?.codec || view.track?.codec;
      const pending = node('div', 'Waiting for video');
      if (offered) pending.append(node('div', String(offered).toUpperCase() + ' · advertised'));
      view.statsBox.replaceChildren(pending);
      return;
    }
    const list = node('div', '', 'kv');
    for (const [label, value, good] of rows) list.append(node('span', label), node('b', value ?? '—', good ? 'g' : ''));
    // Never replace a focused upgrade button as the samples refresh.
    const original = view.allowOriginal && view.connected && view.track?.format?.height >= 2160 &&
      view.publication?.rendition_of === view.track.track;
    if (original && !view.upgrade) {
      view.upgrade = button('Watch in 4K', () => watchOriginal(this, view));
      view.upgrade.className = 'btn';
      view.upgrade.title = '4K may stutter on this device';
    }
    if (original && !view.statsBox.contains(view.upgrade)) view.statsBox.prepend(view.upgrade);
    if (!original) view.upgrade?.remove();
    const previous = view.statsBox.querySelector(':scope > div');
    if (previous) previous.replaceWith(list);
    else view.statsBox.append(list);
  }

  // Keep the receiver connected while the sender withholds media. The
  // unpause event may beat the first new frame, so keep the cover until
  // the decoder presents one. Never use a cached poster or a frozen frame.
  paintStreamPause(view, live, room) {
    const { figure, picture, video, pop, stop } = view;
    const name = room.members.get(live.member_id) || 'Member';
    const finish = () => {
      if (view.track.paused || view.stopping || this.watching.get(view.key) !== view) return;
      view.paused = false;
      view.cover.remove();
      view.cover = null;
      figure.classList.remove('stream-paused');
      figure.setAttribute('aria-label', name + '’s stream');
      pop.disabled = !!view.native || !document.pictureInPictureEnabled;
      video.disablePictureInPicture = false;
      this.schedulePlaybackFit();
    };
    if (!live.paused) {
      if (view.resumeFrame) return;
      const ready = view.resumeFrame = () => {
        if (view.resumeFrame !== ready) return;
        view.resumeFrame = null;
        finish();
      };
      if (view.native) view.native.pause(false);
      else if (view.decodeOverlay) ready();
      else if (!view.vfcSupported) video.addEventListener('timeupdate', ready, {once:true});
      return;
    }
    if (view.resumeFrame) view.resumeFrame = null;
    if (!view.paused) {
      const focused = picture.contains(document.activeElement);
      view.paused = true;
      video.removeAttribute('poster');
      video.disablePictureInPicture = pop.disabled = true;
      if (document.pictureInPictureElement === video) document.exitPictureInPicture?.().catch(() => {});
      if (video.webkitPresentationMode === 'picture-in-picture') video.webkitSetPresentationMode?.('inline');
      if (document.fullscreenElement === video) document.exitFullscreen?.().catch(() => {});
      if (!view.statsBox.hidden) view.toggleStats(false);
      figure.classList.add('stream-paused');
      view.cover = node('div', '', 'stream-paused-cover');
      view.cover.setAttribute('role','status');
      picture.append(view.cover);
      if (focused && document.activeElement !== stop) stop.focus({preventScroll:true});
      this.reportQuality?.frame?.(view,null);
    }
    view.native?.pause(true);
    if (view.cover.dataset.name !== name) {
      view.cover.dataset.name = name;
      view.cover.replaceChildren(this.memberBadge(live.member_id), node('b',name), node('span','Sharing paused'));
      figure.setAttribute('aria-label', name + ' paused sharing');
    }
  }

  updateGameAudio(view, live, room) {
    view.track = live;
    if (live.paused || view.paused) this.paintStreamPause(view, live, room);
    if (view.publication && view.publication.track !== live.track) {
      const rendition = room.tracks.find((t) => t.track === view.publication.track && t.kind === 'video' && t.member_id === live.member_id);
      view.publication = rendition || live;
    } else {
      view.publication = live;
    }
    view.paintWho(live);
    const gameTrack = !live.paused && live.member_id !== this.memberId && room.tracks.find((t) => t.track === live.game_audio_track &&
      t.kind === 'audio' && t.audio_kind === 'game' && t.codec === 'opus' && t.member_id === live.member_id);
    const key = gameTrack && publicationKey(view.channel, gameTrack);
    // Audio can disappear for several presence updates during a source
    // switch. Follow the listener's selected picture, even when its old
    // peer ended first. Never retry a failed generation on every redraw.
    const selection = this.gameSelection;
    const follow = selection?.view === view && selection.key !== key;
    if (follow && this.game?.view === view) {
      // We are stopping a working peer because its listing changed.
      // The same publication may return. Keep failed peers' keys intact
      // so an unchanged listing cannot start a retry loop.
      selection.key = null;
      // Repaint once below after rebinding. A transient empty selection
      // would remove the active slider mid-drag on a same-picture restart.
      this.stopGame({ repaint:false });
    }
    view.gameTrack = gameTrack;
    if (follow && gameTrack && !this.networkOffline) this.toggleGame(view);
    else this.autoSound(view);
    // A stream without its own audio has no volume to set.
    view.volumeBox.hidden = !gameTrack;
    view.figure.classList.toggle('has-audio', !!gameTrack);
    this.paintSpeaker(view);
  }

  // A stream's own sound plays with its picture (Watch is the gesture),
  // also when its sound is published after the picture (rc.8), unless the
  // viewer chose otherwise or already hears another stream's. That happens
  // once, when it is ready to sound: if another stream has the game audio
  // then, the chance is used up all the same, so it never comes on later
  // by itself (when that other stream is muted or stops).
  autoSound(view) {
    if (!view.autoSound || !view.connected || !view.gameTrack || view.stopping || this.networkOffline || !this.watching.has(view.key)) return;
    view.autoSound = false;
    if (!this.game) this.toggleGame(view);
  }

  streamVolumes() {
    try { return JSON.parse(localStorage.getItem('noise.web.streamVolumes.v1') || '{}') || {}; } catch { return {}; }
  }
  streamVolumeOf(memberId) {
    const pct = this.streamVolumes()[memberId];
    return Number.isInteger(pct) && pct >= 0 && pct <= 100 ? pct : null;
  }
  rememberStreamVolume(memberId, pct) {
    if (!Number.isInteger(pct) || pct < 0 || pct > 100) return;
    try { localStorage.setItem('noise.web.streamVolumes.v1', JSON.stringify({ ...this.streamVolumes(), [memberId]: pct })); } catch {}
  }

  resetStreamVolume(view) {
    if (this.game?.view !== view) return false;
    try {
      const saved = this.streamVolumes();
      delete saved[view.track.member_id];
      localStorage.setItem('noise.web.streamVolumes.v1', JSON.stringify(saved));
    } catch { return false; }
    view.volume = null;
    const pct = Math.round((this.gameVolume ?? 1) * 100);
    view.volSlider.value = pct;
    view.volSlider.setAttribute('aria-valuetext', pct + '%');
    syncRangeFill(view.volSlider);
    view.volReadout.textContent = pct + '%';
    this.setGameVolume(this.duckedGameVolume(view));
    return true;
  }

  paintSpeaker(view) {
    const on = this.game?.view === view;
    this.call?.mixer?.stream();
    view.soundBtn.hidden = !(on && this.blocked.has(this.game.audio));
    // Click for sound used from the keyboard: focus stays on the picture's sound.
    if (view.soundBtn.hidden && document.activeElement === view.soundBtn) view.speaker.focus({ preventScroll: true });
    view.speaker.replaceChildren(svgIcon(on ? 'vol' : 'volx', 'xs'),node('span',on ? 'Game audio on · Mute' : 'Listen to game','game-label'));
    view.speaker.setAttribute('aria-pressed', String(on));
    view.speaker.setAttribute('aria-label', on ? 'Mute ' + view.name + '’s stream' : 'Play ' + view.name + '’s stream audio');
    view.speaker.title = on ? 'Mute game audio' : 'Listen to game';
    if (view.phoneSpeaker) {
      view.phoneSpeaker.replaceChildren(svgIcon(on ? 'vol' : 'volx', 's'));
      view.phoneSpeaker.setAttribute('aria-pressed', String(on));
      view.phoneSpeaker.title = view.speaker.getAttribute('aria-label');
      view.phoneSpeaker.setAttribute('aria-label', view.phoneSpeaker.title);
    }
    view.paintSwitch?.(on);
  }

  restoreCallOutput(call) {
    if (call.joinOutputId == null || this.life.signal.aborted) return;
    this.outputGen = (this.outputGen || 0) + 1;
    if (this.outputId !== call.joinOutputId) return;
    const id = this.preferences?.outputId || '';
    // Ending a call is not permission to send another stream to speakers.
    if (this.outputPaused) {
      this.outputId = id;
      this.clearDeviceNotice('output');
      this.profiles?.lost();
      return;
    }
    this.setOutput(id, {remember:false}).catch(() => this.profiles?.lost());
  }

  toggleGame(view) {
    const already = this.game?.view === view;
    this.stopGame();
    this.gameSelection = null;
    if (already || this.networkOffline || view.stopping || !view.gameTrack || !this.watching.has(view.key)) return;
    const audio = node('audio');
    audio.dataset.source = 'game';
    audio.muted = !!(this.deafened || this.outputPaused);
    this.outputs.append(audio);
    const peer = new Peer(this.store, view.channel, (error) => {
      if (this.game?.peer !== peer) return;
      this.stopGame();
      this.report(error, view.channel);
    });
    this.game = { view, key: publicationKey(view.channel, view.gameTrack), audio, peer };
    this.gameSelection = { view, key: this.game.key };
    audio.volume = this.duckedGameVolume(view);
    this.paintSpeaker(view);
    peer.start([{ map: watchMap(view.gameTrack), receive: (track) => this.attach(audio, track) }]).catch((error) => peer.fail(error));
  }

  stopGame({ repaint = true } = {}) {
    if (!this.game) return;
    const { view, peer, audio } = this.game;
    this.game = null;
    peer.close();
    this.discard(audio);
    if (repaint) this.paintSpeaker(view);
  }

  clearEnded() {
    clearTimeout(this.endedTimer);
    this.ended?.el.remove();
    this.ended = null;
  }

  // A stream still watched in another room once `view` stops, unless you
  // are in `view`'s room's call (you stay on its stage).
  watchedElsewhere(view) {
    if (this.call?.channel === view.channel) return null;
    return [...this.watching.values()].find((other) => other !== view && other.channel !== view.channel) ?? null;
  }

  // The room whose stage shows once `view` stops (as returnFromWatch
  // decides), or null when it goes back to a chat: the phone layout leaves
  // its fullscreen first when no watched stream would be on that stage.
  stageAfterStop(view) {
    if (this.selectedRoom !== view.channel) return this.selectedRoom ?? null;
    if (this.activeViews(view.channel).some((other) => other !== view)) return view.channel;
    const other = this.watchedElsewhere(view);
    if (other) return other.channel;
    return this.call?.channel === view.channel || !view.origin ? view.channel : null;
  }

  returnFromWatch(view) {
    if (this.selectedRoom !== view.channel || this.activeViews(view.channel).length) return;
    // Two streams in two rooms (WP13): the other one's stage shows.
    const other = this.watchedElsewhere(view);
    if (other) { this.openRoom?.(other.channel); return; }
    if (this.call?.channel !== view.channel && view.origin) this.restoreOrigin?.(view.origin);
    if (this.selectedRoom !== view.channel) return;
    (this.joinArea.querySelector('[data-action=show-join], .join-prompt [data-action=confirm-voice]') || this.participants.querySelector('.tile-watch') || this.stage).focus({preventScroll:true});
  }

  // The stream stopped while it was on screen: its last picture stays,
  // darkened, under the notice for five seconds, then the viewer goes back
  // where they pressed Watch (or stays in their call).
  streamEnded(view) {
    if (view.replacement) return this.stopWatch(view.key, false, 'ended');
    const visible = this.selectedRoom === view.channel && !this.life.signal.aborted && !view.figure.hidden;
    let still = null;
    if (visible && !view.paused && view.video.videoWidth) {
      still = node('canvas', '', 'ended-frame');
      still.width = Math.min(1280, view.video.videoWidth);
      still.height = Math.round(still.width * view.video.videoHeight / view.video.videoWidth);
      try { still.getContext('2d').drawImage(view.video, 0, 0, still.width, still.height); } catch { still = null; }
    }
    const stopped = this.stopWatch(view.key);
    if (this.watching.get(view.key) === view) stopped.then(() => this.endedNotice(view, visible, still));
    else this.endedNotice(view, visible, still);
  }

  endedNotice(view, visible, still) {
    if (this.life?.signal?.aborted || !visible || this.selectedRoom !== view.channel || this.activeViews(view.channel).length) return;
    // Another stream of the watch session still on in another room: its
    // stage takes over at once, as when one is stopped (WP13).
    if (this.watchedElsewhere(view)) {
      this.announce(view.name + ' stopped streaming');
      this.returnFromWatch(view);
      return;
    }
    this.clearEnded();
    const room = this.rooms.get(view.channel);
    const destination = this.call?.channel === view.channel ? 'the ' + (room?.name || 'voice') + ' call' : view.origin?.label || room?.name || 'the room';
    const finish = () => { this.clearEnded(); this.drawStage(); this.returnFromWatch(view); };
    const el = node('figure', '', 'media-tile stream-ended');
    const picture = node('div', '', 'stream-picture stv');
    if (still) picture.append(still);
    // Announced once, by the call's announcer below; the notice itself is
    // not a second live region.
    const mid = node('div', '', 'mid');
    const back = button('Back to ' + destination, finish);
    back.dataset.action = 'ended-back';
    mid.append(node('b', view.name + ' stopped streaming'), document.createTextNode('You watched for ' + formatDuration(Date.now() - view.started)), back);
    picture.append(mid);
    el.append(picture);
    this.ended = { channel: view.channel, el };
    this.tiles.append(el);
    this.drawStage();
    back.focus();
    this.announce(view.name + ' stopped streaming');
    this.endedTimer = setTimeout(finish, 5000);
  }

  // Before a watched stream's tile goes, beforeStopWatch (the phone layout)
  // may ask for a moment (a promise): a fullscreen that would show nothing
  // once it goes is left first, so no frame shows an empty fullscreen. The
  // promise resolves as soon as that fullscreen is gone, however it ends
  // (the exit tried again while the browser refuses it, then waited for),
  // so the tile and its stream stay until then; a second stop meanwhile
  // waits too.
  // Resolves once the tile has gone. `restore`: a stop by the viewer, who
  // then goes back where they pressed Watch (returnFromWatch).
  stopWatch(key, restore = false, failure = null) {
    const view = this.watching.get(key);
    if (!view) return Promise.resolve();
    if (view.stopping) return view.stopping;
    if (view.replacement) {
      view.replacement.cancelled = restore;
      view.replacement.failure = failure;
    }
    this.reportQuality?.stop?.(view);
    const first = this.beforeStopWatch?.(view);
    if (first) {
      view.stopping = Promise.resolve(first).catch(() => {}).then(() => this.finishStopWatch(key, view, restore));
      return view.stopping;
    }
    this.finishStopWatch(key, view, restore);
    return Promise.resolve();
  }

  finishStopWatch(key, view, restore = false) {
    if (this.watching.get(key) !== view) return;
    const focused = view.replacement && view.figure.contains(document.activeElement);
    view.settled.done(false);
    clearInterval(view.sampler);
    if (view.vfcHandle != null) view.video?.cancelVideoFrameCallback?.(view.vfcHandle);
    view.vfcHandle = null;
    document.removeEventListener('keydown', view.statsEscape);
    if (this.lastStats === view) this.lastStats = null;
    view.releasePlayback?.();
    document.removeEventListener('fullscreenchange', view.paintFull);
    this.watching.delete(key);
    if (this.gameSelection?.view === view) this.gameSelection = null;
    if (this.game?.view === view) this.stopGame();
    view.native?.stop();
    view.peer?.close();
    this.discard(view.video);
    view.figure.remove();
    if (!this.activeViews(this.selectedRoom).length && this.theater) this.setTheater(false);
    this.redraw();
    if (view.replacement) finishReplacement(this, view, focused);
    else if (restore) this.returnFromWatch(view);
  }

  removeRoom(channel) {
    if (this.prompt?.channel === channel) this.dismissJoin();
    this.rooms.get(channel)?.controls.replaceChildren();
    this.rooms.delete(channel);
    this.macCall?.report();
    this.callSleep?.update();
    if (this.call?.channel === channel) this.endCall();
    for (const [key, view] of this.watching) if (view.channel === channel) this.stopWatch(key);
    if (this.selectedRoom === channel) this.drawStage();
  }

  retainRooms(ids) {
    const allowed = new Set(ids);
    for (const channel of this.rooms.keys()) if (!allowed.has(channel)) this.removeRoom(channel);
    if (this.interruptedCall && !allowed.has(this.interruptedCall.channel)) {
      this.interruptedCall = null;
      this.drawIssue();
      this.drawRejoinBar();
    }
  }

  reset() {
    this.macCall?.reset();
    this.callSleep?.reset();
    this.privateTester?.stop();
    this.replacementChooser?.close(false);
    this.reportQuality?.reset?.();
    clearInterval(this.stateClock);
    clearTimeout(this.offlineGraceTimer);
    this.offlineGraceTimer = null;
    clearTimeout(this.pendingMoveTimer);
    this.pendingMoveTimer = null;
    this.pendingMove = null;
    this.failedMove = null;
    this.networkOffline = false;
    this.hostDown = false;
    this.screenShare?.setNetworkOffline?.(false);
    this.interruptedCall = null;
    this.dismissJoin();
    this.clearEnded();
    this.stopStills();
    this.stillPublisher?.stop();
    this.stillPublisher = null;
    this.legTraces?.clear();
    this.retainRooms([]);
    if (this.call) this.endCall();
    for (const key of [...this.watching.keys()]) this.stopWatch(key);
    this.stopGame();
    this.drawRejoinBar();
    this.notice.textContent = '';
  }

  close() {
    this.life.abort();
    this.reset();
    if (this.boostCtx) {
      this.boostCtx.close().catch(() => {});
      this.boostCtx = null;
    }
    this.mount.replaceChildren();
  }
}
