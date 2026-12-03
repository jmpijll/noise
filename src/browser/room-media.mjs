import { playChime } from './extras.mjs';

function node(tag, text = '', className = '') {
  const el = document.createElement(tag);
  if (text) el.textContent = text;
  if (className) el.className = className;
  return el;
}

function button(label, click) {
  const el = node('button', label, 'media-button');
  el.type = 'button';
  el.onclick = click;
  return el;
}

function svgIcon(symbol, className = '') {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  const use = document.createElementNS(svg.namespaceURI, 'use');
  use.setAttribute('href', '#i-' + symbol);
  svg.setAttribute('aria-hidden', 'true');
  if (className) svg.setAttribute('class', className);
  svg.append(use);
  return svg;
}

function iconButton(label, symbol, click) {
  const control = button('', click);
  control.classList.add('dock-button');
  control.append(svgIcon(symbol));
  control.setAttribute('aria-label', label);
  control.title = label;
  return control;
}

function formatSpec(track, width = 0, height = 0) {
  const parts = [];
  const w = width || track?.format?.width || 0;
  const h = height || track?.format?.height || 0;
  const fps = track?.format?.fps || 0;
  if (w && h) parts.push(fps ? `${h}p${fps}` : `${w}×${h}`);
  else if (fps) parts.push(`${fps} fps`);
  if (track?.codec) parts.push(String(track.codec).toUpperCase());
  return parts.join(' · ');
}

function codecs(kind, codec, sending = false) {
  const rtp = sending ? globalThis.RTCRtpSender : globalThis.RTCRtpReceiver;
  return rtp?.getCapabilities?.(kind)?.codecs.filter(
    (c) => c.mimeType.toLowerCase() === kind + '/' + codec,
  ) || [];
}

function mediaError(err) {
  const messages = {
    NotAllowedError: 'Microphone access was denied. Allow it in your browser’s site settings.',
    NotFoundError: 'No microphone was found.',
    NotReadableError: 'The browser could not open this microphone.',
    OverconstrainedError: 'This microphone is no longer available.',
    browser_media_disabled: 'The host has browser media turned off.',
    unsupported_codec: 'This stream uses a codec the browser and host cannot negotiate.',
    server_busy: 'The host is at its media connection limit.',
    track_busy: 'The microphone track is in use. Try joining again.',
    forbidden: 'You no longer have access to this room.',
    not_found: 'This room is no longer available.',
    source_unavailable: 'That publication has ended.',
    upstream_unavailable: 'The host’s media gateway is unavailable.',
  };
  return messages[err.name] || messages[err.message] || err.message;
}

// The gateway accepts complete, non-trickled offers. A peer can be disposed
// while gathering, waiting for the host, or applying the answer.
function gather(pc, signal) {
  signal.throwIfAborted();
  if (pc.iceGatheringState === 'complete') return Promise.resolve();
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => finish(Error('Media network discovery timed out.')), 8000);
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
function preferredCodecs(kind, codec, sending = false) {
  let chosen = codecs(kind, codec, sending);
  if (!chosen.length || kind !== 'video') return chosen;
  if (codec === 'h264' && chosen.length > 1) {
    chosen = [...chosen].sort((a, b) => h264Rank(a.sdpFmtpLine) - h264Rank(b.sdpFmtpLine));
  }
  const rtp = sending ? globalThis.RTCRtpSender : globalThis.RTCRtpReceiver;
  const rtx = rtp?.getCapabilities?.(kind)?.codecs.filter((c) => c.mimeType.toLowerCase() === 'video/rtx') || [];
  return [...chosen, ...rtx];
}

const DISCONNECT_GRACE_MS = 5000;

// Why the encoder is reducing quality, when it is for a reason the user can act on.
export function qualityLimit(outbound) {
  const reason = outbound?.qualityLimitationReason;
  return reason === 'cpu' ? 'CPU' : reason === 'bandwidth' ? 'bandwidth' : '';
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
  async start(entries, connected = () => {}) {
    const { signal } = this.life;
    signal.throwIfAborted();
    const pc = this.pc = new RTCPeerConnection({ iceServers: [], bundlePolicy: 'max-bundle' });
    let wasConnected = false;
    const lost = () => this.fail(Error('The media connection was lost.'));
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
    const transceivers = entries.map(({ map, track, sendEncodings }) => {
      const tx = pc.addTransceiver(track || map.kind, { direction: track ? 'sendonly' : 'recvonly', ...(track && sendEncodings && { sendEncodings }) });
      const allowed = preferredCodecs(map.kind, map.codec, !!track);
      if (!allowed.length || !tx.setCodecPreferences) throw Error('unsupported_codec');
      tx.setCodecPreferences(allowed);
      return tx;
    });
    pc.ontrack = (event) => {
      const receiver = event.receiver;
      if (receiver) {
        const isVideo = event.track?.kind === 'video';
        const targetMs = isVideo ? 20 : 15;
        try {
          if ('jitterBufferTarget' in receiver) receiver.jitterBufferTarget = targetMs;
          if ('playoutDelayHint' in receiver) receiver.playoutDelayHint = targetMs / 1000;
        } catch {}
      }
      const entry = entries[transceivers.indexOf(event.transceiver)];
      if (entry?.receive) entry.receive(event.track);
    };
    await pc.setLocalDescription(await pc.createOffer());
    await gather(pc, signal);
    const tracks = entries.map(({ map }, i) => ({ ...map, mid: transceivers[i].mid }));
    const offer = { channel: this.channel, sdp: pc.localDescription.sdp, tracks };
    const videoBitrate = entries.find((e) => e.track && e.map.kind === 'video')?.sendEncodings?.[0]?.maxBitrate;
    if (videoBitrate > 0) offer.video_target_kbps = Math.round(videoBitrate / 1000);
    const answer = await this.store.host('rtc', offer);
    signal.throwIfAborted();
    this.timer = setTimeout(() => this.fail(Error('Could not reach the host’s media port.')), 15000);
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
        if (scalabilityMode) {
          try {
            await applyParams(false);
            continue;
          } catch (fallbackError) {
            console.warn('Noise: could not apply sender parameters', fallbackError);
            continue;
          }
        }
        console.warn('Noise: could not apply sender parameters', error);
      }
    }
  }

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

function publicationKey(channel, track) {
  return [channel, track.track, track.generation, track.member_id].join('/');
}

export function allocateTracks(tracks, count) {
  const used = new Set(tracks.map((t) => t.track));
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

function setButtonSymbol(control, symbol) {
  const use = control?.querySelector('use');
  if (use) use.setAttribute('href', '#i-' + symbol);
}

export function syncRangeFill(input) {
  const min = Number(input.min || 0);
  const max = Number(input.max || 100);
  const pct = max > min ? ((Number(input.value) - min) / (max - min)) * 100 : 0;
  input.style.setProperty('--range-pct', Math.max(0, Math.min(100, pct)).toFixed(1) + '%');
}

// Local opt-in microphone check. Never transmits, never routes to speakers, and
// releases both the MediaStream and AudioContext on stop, error, close or abort.
export function createMicTester({
  getDeviceId = () => '',
  getEchoCancellation = () => false,
  getGain = () => 1,
  onTestingChange = () => {},
  onStreamReady = () => {},
  signal,
} = {}) {
  const root = node('div', '', 'mic-test');
  const row = node('div', '', 'mic-test-row');
  const toggle = button('Test microphone', () => {
    if (running) stop();
    else start();
  });
  toggle.classList.add('mic-test-toggle');
  toggle.dataset.action = 'test-mic';
  toggle.setAttribute('aria-pressed', 'false');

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
  root.append(row, status);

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
  let analyser = null;
  let frame = 0;

  function setStatus(text, state = '') {
    status.textContent = text;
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
    try { source?.disconnect(); } catch {}
    try { gainNode?.disconnect(); } catch {}
    try { analyser?.disconnect(); } catch {}
    source = gainNode = analyser = null;
    stopStream(stream);
    stream = null;
    if (context) {
      context.close().catch(() => {});
      context = null;
    }
  }

  function stop(message = '', isError = false) {
    const wasRunning = running;
    runId++;
    running = false;
    cleanupAudio();
    resetMeter();
    toggle.disabled = !supported;
    toggle.setAttribute('aria-pressed', 'false');
    toggle.textContent = isError ? 'Retry mic test' : 'Test microphone';
    if (message) setStatus(message, isError ? 'error' : '');
    else if (supported) setStatus('');
    if (wasRunning) onTestingChange(false);
  }

  async function start() {
    if (!supported || running || signal?.aborted) return;
    const current = ++runId;
    running = true;
    toggle.disabled = true;
    toggle.setAttribute('aria-pressed', 'true');
    toggle.textContent = 'Starting…';
    setStatus('Opening microphone…', 'quiet');
    onTestingChange(true);
    try {
      const id = getDeviceId();
      const acquired = await navigator.mediaDevices.getUserMedia({
        audio: {
          ...(id ? { deviceId: { exact: id } } : {}),
          echoCancellation: !!getEchoCancellation(),
          noiseSuppression: false,
          autoGainControl: false,
        },
        video: false,
      });
      if (runId !== current || signal?.aborted) {
        stopStream(acquired);
        return;
      }
      stream = acquired;
      const track = stream.getAudioTracks()[0];
      if (!track || track.readyState === 'ended') throw Error('The microphone produced no audio track.');
      track.onended = () => {
        if (runId === current) stop('The microphone disconnected.', true);
      };
      onStreamReady();
      const Ctx = globalThis.AudioContext || globalThis.webkitAudioContext;
      context = new Ctx();
      source = context.createMediaStreamSource(stream);
      gainNode = context.createGain();
      gainNode.gain.value = Math.max(0, Math.min(2, Number(getGain()) || 0));
      analyser = context.createAnalyser();
      analyser.fftSize = 1024;
      analyser.smoothingTimeConstant = 0.2;
      source.connect(gainNode).connect(analyser);
      await context.resume();
      if (runId !== current || signal?.aborted) {
        cleanupAudio();
        return;
      }
      const samples = new Float32Array(analyser.fftSize);
      let peak = 0;
      let lastSignalAt = 0;
      let lastAnnounceAt = 0;
      let lastZone = '';
      const startedAt = performance.now();
      meter.hidden = false;
      toggle.disabled = false;
      toggle.textContent = 'Stop mic test';
      setStatus('Quiet · speak to test (local only)', 'quiet');

      const tick = (now) => {
        if (runId !== current || !analyser) return;
        analyser.getFloatTimeDomainData(samples);
        let sum = 0;
        for (let i = 0; i < samples.length; i++) sum += samples[i] * samples[i];
        const rms = Math.sqrt(sum / samples.length);
        const pct = rms < 0.002
          ? 0
          : Math.max(0, Math.min(100, Math.round(((20 * Math.log10(rms) + 54) / 54) * 100)));
        peak = Math.max(pct, peak - 1.5);
        const zone = pct >= 92 ? 'clip' : pct >= 78 ? 'hot' : pct >= 4 ? 'active' : 'quiet';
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
            setStatus('Loud · lower microphone gain (local only)', 'warn');
          } else if (!isQuiet && pct >= 4) {
            meter.setAttribute('aria-valuetext', pct + '% signal');
            setStatus('Signal detected · ' + pct + '% (local only)', 'ok');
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
      stop(mediaError(error), true);
    }
  }

  function setGain(value) {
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
    setGain,
    isRunning: () => running,
  };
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
    this.voiceBar = node('div', '', 'media-call');
    this.stage = node('section', '', 'voice-stage');
    this.stage.setAttribute('aria-label', 'Voice room');
    this.stage.hidden = true;
    this.stageBody = node('div', '', 'voice-stage-grid');
    this.participants = node('div', '', 'voice-participants');
    this.tiles = node('div', '', 'media-tiles');
    this.stageBody.append(this.tiles, this.participants);
    this.stageFooter = node('div', '', 'voice-footer-bar tabular');
    this.stageFooter.hidden = true;
    this.stage.append(this.stageBody, this.stageFooter);
    this.stageView = 'stream';
    this.stageCards = new Map();
    this.theater = false;
    this.outputId = '';
    this.outputs = node('div');
    this.userVolumesKey = 'noise.web.userVolumes.v1';
    this.userVolumes = new Map();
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
    this.speakingProbes = new Map(); // key -> { memberId, analyser, source, buf, audioEl? }
    this.speakingTimer = null;
    this.notice = node('p', '', 'media-notice');
    this.notice.setAttribute('role', 'status');
    this.playButton = button('Enable playback', () => {
      for (const media of this.blocked) this.play(media);
    });
    this.playButton.hidden = true;
    this.blocked = new Set();
    this.externalTesting = false;
    mount.replaceChildren(this.voiceBar, this.notice, this.playButton, this.stage, this.outputs);
    document.getElementById('voice-dock')?.replaceChildren(this.voiceBar);
    this.life = new AbortController();
    window.addEventListener('pagehide', () => this.reset(), { signal: this.life.signal });
    window.addEventListener('offline', () => this.reset(), { signal: this.life.signal });
    window.addEventListener('noise:server-name', () => {
      if (this.call) this.refreshDockServer();
    }, { signal: this.life.signal });
    // Windows desktop shell (WebView2): global push-to-talk and hotkeys.
    // These events are only ever dispatched by the desktop bridge.
    this.desktopPttEnabled = false;
    this.desktopPttLabel = '';
    this.lastVoiceReport = '';
    window.addEventListener('noise-desktop-ptt', (e) => this.desktopPtt(!!e.detail?.pressed), { signal: this.life.signal });
    window.addEventListener('noise-desktop-action', (e) => {
      this.desktopAction(typeof e.detail === 'string' ? e.detail : e.detail?.action);
    }, { signal: this.life.signal });
    store.cancel.signal.addEventListener('abort', () => this.close(), { signal: this.life.signal });
  }

  report(error, channel) {
    if (this.life.signal.aborted) return;
    if (['forbidden', 'not_found'].includes(error.message)) this.removeRoom(channel);
    if (['unauthenticated', 'member_removed', 'server_identity_changed'].includes(error.message)) {
      this.reset();
      this.onError(error);
      return;
    }
    this.notice.textContent = mediaError(error);
  }

  play(media) {
    const stream = media.srcObject;
    media.play().then(() => {
      if (media.srcObject !== stream) return;
      this.blocked.delete(media);
      this.playButton.hidden = !this.blocked.size;
    }).catch((err) => {
      if (media.srcObject !== stream || err.name === 'AbortError') return;
      this.blocked.add(media);
      this.playButton.hidden = false;
    });
  }

  async setOutput(id) {
    await document.createElement('audio').setSinkId(id);
    const previous = this.outputId;
    this.outputId = id;
    const audio = Array.from(this.outputs.querySelectorAll('audio:not([data-sink-only="true"])'));
    const changes = await Promise.allSettled(audio.map((el) => el.setSinkId(id)));
    const failure = changes.find((change) => change.status === 'rejected');
    if (failure) {
      this.outputId = previous;
      await Promise.allSettled(Array.from(this.outputs.querySelectorAll('audio:not([data-sink-only="true"])'), (el) => el.setSinkId(previous)));
      throw failure.reason;
    }
    for (const el of audio) if (el.srcObject && el.paused) this.play(el);
    if(this.call?.outputField)this.call.outputField.value=id;
    this.rememberVoice('outputId',id);
  }

  getUserVolume(memberId) {
    const value = this.userVolumes.get(Number(memberId));
    return Number.isInteger(value) ? value : 100;
  }

  setUserVolume(memberId, percent) {
    const id = Number(memberId);
    if (!Number.isInteger(id)) return;
    const pct = Math.max(0, Math.min(200, Math.round(Number(percent) || 0)));
    if (pct === 100) this.userVolumes.delete(id);
    else this.userVolumes.set(id, pct);
    try {
      localStorage.setItem(this.userVolumesKey, JSON.stringify(Object.fromEntries(this.userVolumes)));
    } catch {}
    this.applyMemberAudioVolumes();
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
        audio.volume = this.gameVolume ?? 1;
        continue;
      }
      if (audio.dataset.source === 'soundboard') {
        const gain = Math.max(0, Math.min(2, this.soundboardVolume ?? 1));
        const pipe = this.memberPipes.get(audio);
        if (pipe?.gainNode && pipe.ctx?.state !== 'closed') {
          audio.volume = 1;
          pipe.gainNode.gain.setTargetAtTime(gain, pipe.ctx.currentTime, 0.01);
        } else if (gain > 1 && pipe?.rawTrack && (globalThis.AudioContext || globalThis.webkitAudioContext)) {
          this.enableAudioBoost(audio, pipe, gain);
        } else {
          audio.volume = Math.max(0, Math.min(1, gain));
        }
        continue;
      }
      const memberId = Number(audio.dataset.memberId);
      const gain = Number.isInteger(memberId) ? this.effectiveVoiceGain(memberId) : (this.voiceVolume ?? 1);
      const pipe = this.memberPipes.get(audio);
      if (pipe?.gainNode && pipe.ctx?.state !== 'closed') {
        audio.volume = 1;
        pipe.gainNode.gain.setTargetAtTime(gain, pipe.ctx.currentTime, 0.01);
      } else if (gain > 1 && pipe?.rawTrack && (globalThis.AudioContext || globalThis.webkitAudioContext)) {
        this.enableAudioBoost(audio, pipe, gain);
      } else {
        audio.volume = Math.max(0, Math.min(1, gain));
      }
    }
  }

  enableAudioBoost(audio, pipe, gain) {
    try {
      const Ctx = globalThis.AudioContext || globalThis.webkitAudioContext;
      if (!this.boostCtx || this.boostCtx.state === 'closed') this.boostCtx = new Ctx();
      const ctx = this.boostCtx;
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
      const dest = ctx.createMediaStreamDestination();
      source.connect(gainNode).connect(dest);
      ctx.resume().catch(() => {});
      pipe.ctx = ctx;
      pipe.sink = sink;
      pipe.source = source;
      pipe.gainNode = gainNode;
      audio.volume = 1;
      audio.srcObject = dest.stream;
      if (this.outputId && audio.setSinkId) {
        audio.setSinkId(this.outputId).then(() => this.play(audio), () => {});
      } else {
        this.play(audio);
      }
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
      if (view.volSlider) {
        view.volSlider.value = String(pct);
        syncRangeFill(view.volSlider);
      }
      if (view.volReadout) view.volReadout.textContent = pct + '%';
    }
  }

  ensureSpeakingMonitor() {
    if (this.speakingTimer || this.life.signal.aborted) return;
    this.speakingTimer = setInterval(() => {
      if (!this.call) { this.stopSpeakingMonitor(); return; }
      const next = new Set();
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
          if (rms > 0.015) next.add(probe.memberId);
        } catch {}
      }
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

  stopSpeakingMonitor() {
    if (this.speakingTimer) {
      clearInterval(this.speakingTimer);
      this.speakingTimer = null;
    }
    for (const probe of this.speakingProbes.values()) {
      try { probe.source?.disconnect(); } catch {}
      try { probe.analyser?.disconnect(); } catch {}
    }
    this.speakingProbes.clear();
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
      if (!this.boostCtx || this.boostCtx.state === 'closed') this.boostCtx = new Ctx();
      const ctx = this.boostCtx;
      if (ctx.state === 'suspended') ctx.resume().catch(() => {});
      const source = ctx.createMediaStreamSource(new MediaStream([track]));
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 256;
      source.connect(analyser);
      this.speakingProbes.set(key, { memberId, source, analyser, buf: new Float32Array(analyser.fftSize) });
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

  applySpeakingClasses() {
    const active = this.speakingMembers;
    for (const el of document.querySelectorAll('.voice-participant[data-member-id], #channels .room-member[data-member-id], #online-members .member[data-member-id]')) {
      const id = Number(el.dataset.memberId);
      el.classList.toggle('is-speaking', active.has(id));
    }
  }

  currentInputId() { return this.call?.inputId ?? this.call?.mic?.value ?? this.preferences?.inputId ?? ''; }
  currentEcho() { return this.call?.echo?.checked ?? this.preferences?.echo ?? false; }
  currentGain() { return this.call?.gain ?? (this.preferences?.micGain ?? 100) / 100; }
  rememberVoice(key,value) {
    if (this.preferences) this.preferences[key] = value;
    this.onVoiceChange?.();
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
  }
  setGain(percent) {
    const call=this.call;
    if (call) {
      call.gain=percent/100;
      call.popoverTester?.setGain(call.gain);
      call.setupTester?.setGain(call.gain);
      if (call.gainNode && call.transmit?.state !== 'closed')
        call.gainNode.gain.setTargetAtTime(call.gain,call.transmit.currentTime,.01);
      call.showGain?.(percent);
    }
    this.rememberVoice('micGain',percent);
  }
  async setEcho(enabled) {
    const call=this.call;
    call?.popoverTester?.stop();
    if (call?.stream) await call.stream.getAudioTracks()[0].applyConstraints({
      echoCancellation:enabled, autoGainControl:false, noiseSuppression:false,
    });
    if (this.call!==call) return;
    if (call?.echo) call.echo.checked=enabled;
    if (call?.echoField) call.echoField.checked=enabled;
    this.rememberVoice('echo',enabled);
  }
  async setInput(id) {
    const call=this.call;
    call?.popoverTester?.stop();
    if (call?.gainNode && !call.listening) {
      const incoming=await this.requestMic(call,id);
      let installed=false;
      try {
        if (this.call!==call) return;
        const next=call.transmit.createMediaStreamSource(incoming);
        this.monitorMic(call,incoming);
        next.connect(call.gainNode);
        call.inputNode.disconnect();
        const previous=call.stream;
        call.inputNode=next;call.stream=incoming;installed=true;
        this.setSpeaking(call,false);stopStream(previous);
      } finally { if (!installed) stopStream(incoming); }
    }
    if(call){call.inputId=id;if(call.inputField)call.inputField.value=id;}
    this.rememberVoice('inputId',id);
  }
  setExternalTesting(testing) {
    this.externalTesting = !!testing;
    if (this.call) this.setSpeaking(this.call, false);
  }

  attach(media, track) {
    if (media.tagName === 'AUDIO') {
      media.muted = !!this.deafened;
      const memberId = Number(media.dataset.memberId);
      if (media.dataset.source === 'soundboard') {
        const gain = Math.max(0, Math.min(2, this.soundboardVolume ?? 1));
        const pipe = { rawTrack: track };
        this.memberPipes.set(media, pipe);
        if (gain > 1 && (globalThis.AudioContext || globalThis.webkitAudioContext)) {
          this.enableAudioBoost(media, pipe, gain);
          return;
        }
        media.volume = Math.max(0, Math.min(1, gain));
      } else if (media.dataset.source !== 'game' && Number.isInteger(memberId)) {
        this.attachSpeakingProbe(media, memberId, track);
        const gain = this.effectiveVoiceGain(memberId);
        const pipe = { rawTrack: track };
        this.memberPipes.set(media, pipe);
        if (gain > 1 && (globalThis.AudioContext || globalThis.webkitAudioContext)) {
          this.enableAudioBoost(media, pipe, gain);
          return;
        }
        media.volume = Math.max(0, Math.min(1, gain));
      } else {
        media.volume = (media.dataset.source === 'game' ? this.gameVolume : this.voiceVolume) ?? 1;
      }
    }
    const stream = new MediaStream([track]);
    media.srcObject = stream;
    if (media.tagName === 'AUDIO' && this.outputId) {
      media.setSinkId(this.outputId).then(() => {
        if (media.srcObject === stream) this.play(media);
      }, () => {
        if (media.srcObject === stream) this.notice.textContent = 'Choose an available audio output in Settings to resume playback.';
      });
    } else this.play(media);
  }

  discard(media) {
    this.detachSpeakingProbe(media);
    this.cleanupAudioPipe(media);
    this.blocked.delete(media);
    this.playButton.hidden = !this.blocked.size;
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
      (t) => t.kind === 'video' && t.rendition_of == null &&
        SUPPORTED_VIDEO_CODECS.includes(t.codec) && codecs('video', t.codec).length,
    );
  }

  setStageView(mode) {
    const room = this.rooms.get(this.selectedRoom);
    if (!room) return;
    if (mode === 'stream') {
      const active = this.activeViews(room.channel);
      if (!active.length) {
        const first = this.playableVideos(room.channel)[0];
        if (!first) return;
        this.stageView = 'stream';
        this.watch(room.channel, first);
        return;
      }
      this.stageView = 'stream';
    } else {
      this.stageView = 'grid';
      if (this.theater) this.setTheater(false);
    }
    this.drawStage();
    this.onStateChange?.();
  }

  setTheater(enabled) {
    const next = !!enabled && this.activeViews(this.selectedRoom).length > 0 && this.stageView !== 'grid';
    if (this.theater === next) return;
    this.theater = next;
    for (const view of this.watching.values()) {
      if (view.theaterBtn) {
        view.theaterBtn.classList.toggle('is-active', next);
        view.theaterBtn.setAttribute('aria-pressed', String(next));
      }
    }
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
    return {
      roomName: room.name,
      occupantsCount: people.size,
      liveStreamCount: videos.length,
      hasPlayableStream: playable.length > 0,
      watchedNames: watched.map((v) => room.members.get(v.track.member_id) || 'Member'),
      isStreamFocus: watched.length > 0 && this.stageView !== 'grid',
      hasWatched: watched.length > 0,
      isJoined: this.call?.channel === channel,
    };
  }

  memberVoiceInfo(memberId) {
    const isSelf = memberId === this.memberId;
    for (const room of this.rooms.values()) {
      const inRoom = room.occupants.includes(memberId) ||
        (isSelf && this.call?.channel === room.channel && this.call.connected);
      if (!inRoom) continue;
      const isStreaming = room.tracks.some((t) => t.kind === 'video' && t.rendition_of == null && t.member_id === memberId) ||
        (isSelf && this.screenShare?.active?.channel === room.channel && !!(this.screenShare.active.stream || this.screenShare.active.nativeReady));
      const hasMic = room.tracks.some((t) => t.kind === 'audio' && t.audio_kind === 'microphone' && t.member_id === memberId);
      return {
        channelId: room.channel,
        roomName: room.name,
        isStreaming,
        isDeafened: isSelf && !!this.deafened,
        isMuted: isSelf && !!(this.call?.muted || this.deafened),
        isListening: isSelf ? !!this.call?.listening : !hasMic,
      };
    }
    if (isSelf && this.call) {
      return {
        channelId: this.call.channel,
        roomName: this.call.name,
        isStreaming: this.screenShare?.active?.channel === this.call.channel && !!(this.screenShare.active.stream || this.screenShare.active.nativeReady),
        isDeafened: !!this.deafened,
        isMuted: !!(this.call.muted || this.deafened),
        isListening: !!this.call.listening,
      };
    }
    return null;
  }

  renderRoom(group, room, presence, members) {
    if (this.life.signal.aborted) return;
    const controls = node('div', '', 'room-media-actions');
    group.append(controls);
    const channel = room.channel_id;
    controls.hidden = this.selectedRoom === channel;
    const catalog = { channel, name: room.name, tracks: presence.tracks || [], occupants: presence.voice_members ?? presence.members,
      soundboard: presence.soundboard || null, members, controls, channelButton: group.querySelector('.voice-channel') };
    this.rooms.set(channel, catalog);
    for (const [key, view] of this.watching) {
      if (view.channel !== channel) continue;
      const live = catalog.tracks.find((t) => publicationKey(channel, t) === key);
      if (!live || live.codec !== view.track.codec) this.stopWatch(key);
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
    catalog.tracks = presence.tracks || [];
    catalog.occupants = presence.voice_members ?? presence.members;
    catalog.soundboard = presence.soundboard || null;
    catalog.members = members;
    catalog.unavailable = false;
    for (const [key, view] of this.watching) {
      if (view.channel !== channel) continue;
      const live = catalog.tracks.find((t) => publicationKey(channel, t) === key);
      if (live && live.codec === view.track.codec) view.track = live;
    }
  }

  watchAction(room, track) {
    const name = room.members.get(track.member_id) || 'Member';
    const row = node('div', '', 'media-source');
    const key = publicationKey(room.channel, track);
    const selected = this.watching.has(key);
    const watch = button('', () => {
      if (selected) this.stopWatch(key);
      else {
        this.stageView = 'stream';
        if (this.selectedRoom !== room.channel) this.openRoom?.(room.channel);
        this.watch(room.channel, track);
      }
    });
    watch.dataset.action = 'watch-stream';
    watch.setAttribute('aria-label', (selected ? 'Stop watching ' : 'Watch ') + name + '’s stream');
    watch.setAttribute('aria-pressed', String(selected));
    const supported = SUPPORTED_VIDEO_CODECS.includes(track.codec) && codecs('video', track.codec).length;
    watch.disabled = !selected && (!supported || this.watching.size >= 2);
    watch.textContent = selected ? 'Stop watching' : 'Watch stream';
    row.append(node('span', name + '’s stream'), watch);
    if (!supported) row.append(node('small', 'Unsupported browser codec · ' + (track.codec || 'unknown')));
    if (supported && watch.disabled) watch.title = 'Stop a stream to watch another.';
    return row;
  }

  // The live stream offer card on the room stage. Built once per publication
  // (and, for the sharer, per local capture stream) and refreshed in place so
  // the local preview <video> keeps playing across presence/volume redraws.
  stageShareCard(room, track, localStream = null) {
    const key = publicationKey(room.channel, track);
    const row = node('div', '', 'media-source share-offer');
    const current = { room, track };
    const watch = button('', () => {
      const { room, track } = current;
      if (this.watching.has(key)) this.stopWatch(key);
      else {
        this.stageView = 'stream';
        if (this.selectedRoom !== room.channel) this.openRoom?.(room.channel);
        this.watch(room.channel, track);
      }
    });
    watch.dataset.action = 'watch-stream';
    watch.classList.add('watch-cta');
    const top = node('div', '', 'share-offer-top');
    const tally = node('strong', '', 'share-live-label tally-pill');
    tally.append(node('span', '', 'live-dot'), document.createTextNode('Live'));
    const spec = node('span', '', 'spec-pill tabular');
    top.append(tally, spec);
    const footer = node('div', '', 'share-offer-footer');
    const info = node('div', '', 'share-offer-info');
    const title = node('span', '', 'share-offer-title');
    const sub = node('small', '', 'share-offer-sub');
    info.append(title, sub);
    footer.append(info, watch);
    let preview = null;
    if (localStream) {
      preview = node('video', '', 'share-offer-preview');
      preview.muted = preview.playsInline = preview.autoplay = true;
      preview.setAttribute('aria-hidden', 'true');
      preview.srcObject = localStream;
      preview.play().catch(() => {});
      row.append(preview);
    }
    row.append(top, this.memberBadge(track.member_id), footer);
    const setText = (el, text) => { if (el.textContent !== text) el.textContent = text; };
    const refresh = (room, track) => {
      current.room = room;
      current.track = track;
      const name = room.members.get(track.member_id) || 'Member';
      const selected = this.watching.has(key);
      const supported = SUPPORTED_VIDEO_CODECS.includes(track.codec) && codecs('video', track.codec).length > 0;
      const state = selected ? 'stop' : 'watch';
      if (watch.dataset.state !== state) {
        watch.dataset.state = state;
        if (selected) watch.replaceChildren(document.createTextNode('Stop watching'));
        else watch.replaceChildren(svgIcon('play-solid'), node('span', 'Watch'));
      }
      watch.setAttribute('aria-label', (selected ? 'Stop watching ' : 'Watch ') + name + '’s stream');
      watch.setAttribute('aria-pressed', String(selected));
      watch.disabled = !selected && (!supported || this.watching.size >= 2);
      if (supported && watch.disabled) watch.title = 'Stop a stream to watch another.';
      else watch.removeAttribute('title');
      const ownStats = preview && this.screenShare?.active?.statsSummary;
      const specText = ownStats || formatSpec(track);
      setText(spec, specText);
      spec.hidden = !specText;
      setText(title, name + '’s stream');
      const hasAudio = room.tracks.some((t) => t.track === track.game_audio_track && t.kind === 'audio' && t.audio_kind === 'game');
      let subText = !supported
        ? 'Unsupported codec · ' + (track.codec || 'unknown')
        : hasAudio ? 'Screen share · With audio' : 'Live screen share';
      const limit = preview && this.screenShare?.active?.limit;
      if (limit) subText += ' · Limited by ' + (limit === 'cpu' ? 'CPU' : 'bandwidth');
      setText(sub, subText);
    };
    refresh(room, track);
    return { key, row, preview, stream: localStream, refresh };
  }

  disposeStageCard(card) {
    if (card.preview) {
      card.preview.pause();
      card.preview.srcObject = null;
    }
    card.row.remove();
  }

  // The sharer's own capture stream while it still has a live picture.
  liveLocalShare(channel) {
    const active = this.screenShare?.active;
    const stream = active?.channel === channel ? active.stream : null;
    return stream?.getVideoTracks().some((t) => t.readyState === 'live') ? stream : null;
  }

  drawRoom(room) {
    const join = room.channelButton || button('Join voice', () => this.openSetup(room.channel));
    join.dataset.action = 'join-voice';
    const active = this.call?.channel === room.channel;
    join.disabled = !globalThis.RTCPeerConnection;
    join.setAttribute('aria-pressed', String(active));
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
    for (const view of this.watching.values()) view.figure.hidden = view.channel !== this.selectedRoom;
    if (!room || room.unavailable) {
      this.stage.classList.remove('is-stream-focus', 'is-grid-mode');
      this.stage.dataset.streamCount = '0';
      this.stageFooter.hidden = true;
      for (const card of this.stageCards.values()) this.disposeStageCard(card);
      this.stageCards.clear();
      this.participants.replaceChildren(...(this.selectedRoom == null ? [] : [node('p', 'Room presence unavailable.', 'empty')]));
      return;
    }
    const videos = room.tracks.filter(t => t.kind === 'video' && t.rendition_of == null);
    const watched = this.activeViews(room.channel);
    if (!watched.length && this.theater) this.setTheater(false);
    const focusStream = watched.length > 0 && this.stageView !== 'grid';
    this.stage.classList.toggle('is-stream-focus', focusStream);
    this.stage.classList.toggle('is-grid-mode', !focusStream);
    this.stage.dataset.streamCount = String(watched.length);

    const people = new Set(room.occupants);
    if (this.call?.channel === room.channel && this.call.connected) people.add(this.memberId);
    const cards = [];
    const sharing = new Set(videos.map(t => t.member_id));
    const orderedPeople = [...people].sort((a, b) => Number(sharing.has(b)) - Number(sharing.has(a)));
    for (const id of orderedPeople) {
      const name = room.members.get(id) || 'Member';
      const isSelf = id === this.memberId;
      const isStreaming = videos.some(t => t.member_id === id) ||
        (isSelf && this.screenShare?.active?.channel === room.channel && !!(this.screenShare.active.stream || this.screenShare.active.nativeReady));
      const hasMic = room.tracks.some(t => t.kind === 'audio' && t.audio_kind === 'microphone' && t.member_id === id);
      const isDeafened = isSelf && !!this.deafened;
      const isMuted = isSelf && !!(this.call?.muted || this.deafened);
      const userVol = isSelf ? 100 : this.getUserVolume(id);
      const isLocalMuted = !isSelf && userVol === 0;
      const isListening = isSelf ? !!this.call?.listening : !hasMic;
      const card = node('article', '', 'voice-participant');
      card.dataset.memberId = String(id);
      card.tabIndex = 0;
      card.setAttribute('role', 'button');
      card.setAttribute('aria-label', name + (isSelf ? ' (Your profile)' : ' (Profile and volume)'));
      card.onclick = (e) => this.onInspectMember?.(id, card, e);
      card.oncontextmenu = (e) => { e.preventDefault(); this.onInspectMember?.(id, card, e); };
      card.onkeydown = (e) => {
        if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); this.onInspectMember?.(id, card, e); }
      };
      if (isMuted || isDeafened || isLocalMuted) card.classList.add('is-muted');
      if (isStreaming) card.classList.add('is-sharing');
      if (this.speakingMembers.has(id)) card.classList.add('is-speaking');

      let stateText = '';
      if (isDeafened) stateText = 'Deafened';
      else if (isMuted) stateText = 'Muted';
      else if (isLocalMuted) stateText = 'Muted for you';
      else if (isStreaming) stateText = isSelf ? 'You · Sharing' : 'Sharing';
      else if (isListening) stateText = isSelf ? 'Listening' : 'Listen only';
      else if (isSelf) stateText = 'You';
      else if (userVol !== 100) stateText = userVol + '% vol';

      const roleText = this.memberRole?.(id) || '';

      if (isMuted || isDeafened || isLocalMuted) {
        const top = node('div', '', 'p-tile-top');
        const pill = node('span', '', 'tile-muted-pill');
        pill.setAttribute('aria-label', isDeafened ? 'Deafened' : isLocalMuted ? 'Muted for you' : 'Muted');
        pill.append(svgIcon(isDeafened ? 'headphone-off' : isLocalMuted ? 'volume-x' : 'mic-off'));
        top.append(pill);
        card.append(top);
      } else if (isStreaming) {
        const top = node('div', '', 'p-tile-top');
        const pill = node('span', 'Live', 'tile-live-pill');
        top.append(pill);
        card.append(top);
      }

      card.append(this.memberBadge(id), node('strong', name));
      if (stateText) card.append(node('span', stateText, 'p-state'));
      if (roleText) card.append(node('span', roleText, 'p-role-right'));
      cards.push(card);
    }
    const localStream = this.liveLocalShare(room.channel);
    const usedCards = new Map();
    for (const track of videos) {
      const key = publicationKey(room.channel, track);
      if (this.watching.has(key)) continue;
      const stream = track.member_id === this.memberId ? localStream : null;
      let card = this.stageCards.get(key);
      if (card && card.stream !== stream) card = null;
      if (card) card.refresh(room, track);
      else card = this.stageShareCard(room, track, stream);
      usedCards.set(key, card);
      cards.push(card.row);
    }
    for (const [key, card] of this.stageCards)
      if (usedCards.get(key) !== card) this.disposeStageCard(card);
    this.stageCards = usedCards;
    if (!people.size && !videos.length) cards.push(node('p', 'No one in voice.', 'empty'));
    reconcileChildren(this.participants, cards);

    // Subtle real-state footer bar in grid view (never invents stats)
    this.stageFooter.hidden = focusStream;
    if (!focusStream) {
      const left = node('div', '', 'voice-footer-left');
      const roomSpan = node('span');
      const joinedThis = this.call?.channel === room.channel;
      const voiceStatus = joinedThis
        ? (this.call.listening ? 'Listening only' : this.call.connected ? 'Connected' : 'Connecting')
        : 'Click channel to join voice';
      roomSpan.append(node('strong', room.name), document.createTextNode(' · ' + voiceStatus));
      left.append(roomSpan);
      if (joinedThis && !this.call.listening) {
        left.append(node('span', '', 'footer-sep'));
        left.append(node('span', this.call.mode === 'ptt'
          ? 'Push to talk (' + (this.desktopPttEnabled && this.desktopPttLabel ? this.desktopPttLabel + ' / V' : 'V') + ')'
          : this.desktopPttEnabled ? 'Push to talk (' + (this.desktopPttLabel || 'global key') + ')' : 'Open mic'));
        if (this.call.echo?.checked) {
          left.append(node('span', '', 'footer-sep'));
          left.append(node('span', 'Echo cancellation on'));
        }
      }
      const streamCount = videos.length;
      const right = node('span', streamCount === 0 ? 'No streams live' : streamCount === 1 ? '1 stream live' : streamCount + ' streams live');
      this.stageFooter.replaceChildren(left, right);
    }
  }

  redraw() {
    if (this.life.signal.aborted) return;
    this.rooms.forEach((room) => this.drawRoom(room));
    this.drawStage();
    this.onStateChange?.();
    this.reportDesktopVoice();
  }

  join(channel, mode = 'mic') {
    if (this.call?.channel === channel) return;
    if (this.call) this.endCall();
    this.onBeforeJoin?.();
    this.openSetup(channel, mode);
  }

  openSetup(channel, mode = 'setup') {
    const room = this.rooms.get(channel);
    if (this.call || !room) return;
    this.notice.textContent = '';
    const call = this.call = {
      channel, name: room.name, listeners: new Map(), connected: false, mode: this.preferences?.transmit ?? 'open', gain: (this.preferences?.micGain ?? 100)/100,
      muted: false, pressed: false, life: new AbortController(),
    };
    const dialog = call.dialog = node('dialog', '', 'media-setup');
    dialog.setAttribute('aria-labelledby', 'mic-setup-heading');
    const title = node('h2', 'Join ' + room.name);
    title.id = 'mic-setup-heading';
    const mic = call.mic = node('select');
    mic.append(new Option('System default', ''));
    if(this.preferences?.inputId) mic.add(new Option('Saved microphone',this.preferences.inputId,true,true));
    const micLabel = node('label', 'Microphone');
    micLabel.append(mic);
    const echo = call.echo = node('input');
    echo.type = 'checkbox';
    echo.checked=!!this.preferences?.echo;
    const echoLabel = node('label', '', 'check');
    echoLabel.append(echo, document.createTextNode('Speakers (enables echo cancellation)'));
    const setupTester = call.setupTester = createMicTester({
      getDeviceId: () => mic.value,
      getEchoCancellation: () => echo.checked,
      getGain: () => call.gain,
      onStreamReady: () => this.populateDevices(call),
      signal: call.life.signal,
    });
    const check = call.check = setupTester.toggle;
    const feedback = call.feedback = node('p');
    feedback.setAttribute('role', 'status');
    const actions = node('div', '', 'dialog-actions');
    const submit = call.submit = button('Join voice', () => this.capture(call));
    submit.dataset.action = 'confirm-voice';
    const listen = button('Listen only', () => {
      if (call.busy || this.call !== call) return;
      this.stopPreview(call);
      stopStream(call.stream);
      call.stream = null;
      call.dialog.close(); call.dialog.remove(); call.dialog = null;
      call.connected = true;
      call.listening = true;
      this.onRoomChange?.();
      this.drawCall(call);
      this.redraw();
      this.syncMics(this.rooms.get(channel));
    });
    listen.dataset.action = 'listen-only';
    if (!navigator.mediaDevices?.getUserMedia) submit.disabled = check.disabled = true;
    actions.append(button('Cancel', () => this.endCall()), listen, submit);
    dialog.append(title, micLabel, echoLabel, ...this.inputSettings(call), setupTester.element, feedback, actions);
    dialog.oncancel = (e) => { e.preventDefault(); this.endCall(); };
    mic.onchange = echo.onchange = () => {
      this.stopPreview(call);
      stopStream(call.stream);
      call.stream = null;
      call.feedback.textContent = '';
    };
    this.mount.append(dialog);
    if (mode === 'listen') listen.click();
    else if (mode === 'mic' && !submit.disabled) {
      const topRow = node('div', '', 'voice-dock-room');
      const cancel = iconButton('Cancel connection', 'phone-end', () => this.endCall());
      cancel.classList.add('hangup-btn');
      topRow.append(this.roomLink(call), cancel);
      this.voiceBar.replaceChildren(topRow);
      this.capture(call);
    } else {
      dialog.showModal();
      this.populateDevices(call);
    }
    this.redraw();
  }

  async populateDevices(call) {
    try {
      const devices = await navigator.mediaDevices.enumerateDevices();
      if (this.call !== call || !call.dialog?.open) return;
      const selected = call.mic.value;
      const inputs = devices.filter((d) => d.kind === 'audioinput' && d.deviceId);
      call.mic.replaceChildren(new Option('System default', ''),
        ...inputs.map((d, i) => new Option(d.label || 'Microphone ' + (i + 1), d.deviceId)));
      if (inputs.some((d) => d.deviceId === selected)) call.mic.value = selected;
      else if(selected) call.mic.add(new Option('Saved microphone (unavailable)',selected,true,true));
    } catch {
      // The default device can still be requested on the explicit Join action.
    }
  }

  requestMic(call, id) {
    return navigator.mediaDevices.getUserMedia({audio: {
      ...(id ? {deviceId: {exact: id}} : {}),
      echoCancellation: call.echo.checked, noiseSuppression: false, autoGainControl: false,
    }, video: false});
  }

  monitorMic(call, stream) {
    stream.getAudioTracks()[0].onended = () => {
      if (this.call !== call || call.stream !== stream) return;
      this.endCall();
      this.notice.textContent = 'The microphone disconnected.';
    };
  }

  deviceControl(call, output) {
    const label = node('label',output ? 'Audio output' : 'Microphone');
    const select = node('select');
    if(output)call.outputField=select;else call.inputField=select;
    select.append(new Option('System default',''));
    const selected = () => output ? this.outputId : call.inputId ?? call.mic.value;
    navigator.mediaDevices.enumerateDevices().then(devices => {
      if (this.call !== call) return;
      const candidates = devices.filter(d => d.kind === (output ? 'audiooutput' : 'audioinput') && d.deviceId && d.deviceId !== 'default');
      select.append(...candidates.map((d,i) => new Option(d.label || (output ? 'Output ' : 'Microphone ') + (i+1),d.deviceId)));
      select.value = selected();
    }).catch(() => {});
    select.onchange = async () => {
      call.popoverTester?.stop();
      select.disabled = true;
      try {
        if (output) await this.setOutput(select.value);
        else await this.setInput(select.value);
      } catch (error) {
        if (this.call === call) { select.value = selected(); this.notice.textContent = mediaError(error); }
      } finally { select.disabled = false; }
    };
    label.append(select);
    return label;
  }

  async capture(call) {
    if (this.call !== call || call.busy) return;
    call.busy = true;
    this.stopPreview(call);
    call.check.disabled = call.mic.disabled = call.echo.disabled = call.submit.disabled = true;
    call.feedback.textContent = 'Opening microphone…';
    try {
      if (!call.stream) {
        const stream = await this.requestMic(call,call.mic.value);
        if (this.call !== call) { stopStream(stream); return; }
        call.stream = stream;
        const mic = stream.getAudioTracks()[0];
        if (!mic) throw Error('The microphone produced no audio track.');
        this.monitorMic(call, stream);
      }
      const context = call.transmit = new AudioContext({ sampleRate: 48000 });
      const source = call.inputNode = context.createMediaStreamSource(call.stream);
      const gain = call.gainNode = context.createGain();
      gain.gain.value = call.gain;
      const destination = context.createMediaStreamDestination();
      source.connect(gain).connect(destination);
      call.sendTrack = destination.stream.getAudioTracks()[0];
      this.setSpeaking(call, false);
      await context.resume();
      if (this.call !== call) return;
      this.rememberVoice('inputId',call.mic.value);
      this.rememberVoice('echo',call.echo.checked);
      call.dialog.close();
      call.dialog.remove();
      call.dialog = null;
      this.drawCall(call);
      this.publish(call);
    } catch (error) {
      if (this.call !== call) return;
      this.stopPreview(call);
      stopStream(call.stream);
      call.transmit?.close().catch(() => {});
      call.transmit = null;
      call.sendTrack?.stop();
      call.sendTrack = null;
      call.gainNode = null;
      call.stream = null;
      call.feedback.textContent = mediaError(error);
      if (call.dialog && !call.dialog.open) {
        call.dialog.showModal();
        this.populateDevices(call);
      }
    } finally {
      call.busy = false;
      call.check.disabled = call.mic.disabled = call.echo.disabled = call.submit.disabled = false;
    }
  }

  stopPreview(call) {
    call.setupTester?.stop();
    call.popoverTester?.stop();
  }

  async publish(call) {
    try {
      const presence = await this.store.host('presence', { channel: call.channel });
      if (this.call !== call) return;
      const [track] = allocateTracks(presence.tracks, 1);
      const peer = call.publisher = new Peer(this.store, call.channel, (error) => {
        if (this.call !== call) return;
        if (error.message === 'track_busy' && !call.retried) {
          call.retried = true;
          this.publish(call);
        } else {
          this.endCall();
          this.report(error, call.channel);
        }
      });
      peer.start([{
        map: { kind: 'audio', codec: 'opus', direction: 'publish', track, audio_source: { kind: 'microphone' } },
        track: call.sendTrack,
      }], () => {
        call.connected = true;
        playChime('join', this.chimesEnabled);
        this.attachSpeakingProbe('self', this.memberId, call.sendTrack);
        this.onRoomChange?.();
        this.drawCall(call);
        this.redraw();
        const room = this.rooms.get(call.channel);
        if (room) this.syncMics(room);
      }).catch((error) => peer.fail(error));
    } catch (error) {
      if (this.call !== call) return;
      this.endCall();
      this.report(error, call.channel);
    }
  }

  refreshDockServer() {
    const el = this.voiceBar.querySelector('.sub-muted');
    const server = this.serverName?.() || document.getElementById('server-heading')?.textContent || location.host;
    if (el) el.textContent = ' · ' + server;
  }

  roomLink(call) {
    const link = button('', () => this.openRoom?.(call.channel));
    link.className = 'voice-room-link voice-dock-link';
    link.dataset.action = 'return-to-voice';
    link.title = 'Open ' + call.name;
    const bars = node('span', '', 'signal-bars');
    bars.setAttribute('aria-hidden', 'true');
    bars.append(node('span'), node('span'), node('span'));
    const text = node('span', '', 'voice-dock-text');
    const title = node('span', call.name, 'voice-dock-title');
    const statusWord = call.listening ? 'Listening' : call.connected ? 'In voice' : 'Connecting';
    const server = this.serverName?.() || document.getElementById('server-heading')?.textContent || location.host;
    const sub = node('span', '', 'voice-dock-sub tabular');
    sub.append(document.createTextNode(statusWord), node('span', ' · ' + server, 'sub-muted'));
    text.append(title, sub);
    link.append(bars, text);
    return link;
  }

  drawCall(call) {
    call.popoverTester?.stop();
    call.popoverTester = null;
    const state = this.roomLink(call);
    const mute = iconButton('Mute mic', 'mic', () => {
      call.muted = !call.muted;
      playChime(call.muted ? 'mute' : 'unmute', this.chimesEnabled);
      this.setSpeaking(call, false);
      update();
      this.drawStage();
      this.onStateChange?.();
      this.reportDesktopVoice();
    });
    const deafen = iconButton('Deafen audio', 'headphones', () => {
      this.deafened = !this.deafened;
      playChime(this.deafened ? 'deafen' : 'undeafen', this.chimesEnabled);
      for (const audio of this.outputs.querySelectorAll('audio')) {
        audio.muted = audio.dataset.sinkOnly === 'true' ? true : this.deafened;
      }
      this.setSpeaking(call, false);
      update();
      this.drawStage();
      this.onStateChange?.();
      this.reportDesktopVoice();
    });
    function toggle(control, pressed, label, symbol, danger = false) {
      control.title = label;
      control.setAttribute('aria-label', label);
      control.setAttribute('aria-pressed', String(pressed));
      control.classList.toggle('is-danger', danger && pressed);
      if (symbol) setButtonSymbol(control, symbol);
    }
    const update = () => {
      const micOff = !!(call.muted || call.listening || this.deafened);
      mute.disabled = call.listening || this.deafened;
      toggle(mute, micOff, call.listening ? 'Listening without microphone' : call.muted ? 'Unmute mic' : 'Mute mic', micOff ? 'mic-off' : 'mic', true);
      toggle(deafen, !!this.deafened, this.deafened ? 'Undeafen audio' : 'Deafen audio', this.deafened ? 'headphone-off' : 'headphones', true);
    };
    mute.dataset.action = 'mute-mic';
    deafen.dataset.action = 'deafen-audio';
    update();
    const leave = iconButton('Leave voice', 'phone-end', () => this.endCall());
    leave.dataset.action = 'leave-voice';
    leave.classList.add('hangup-btn');
    const hold = call.hold = button('Hold to talk (V)', () => {});
    hold.dataset.action = 'hold-to-talk';
    hold.hidden = !this.isPtt(call);
    this.setSpeaking(call, false);
    hold.onpointerdown = (e) => {
      if (e.button !== 0 || !e.isPrimary || call.muted) return;
      hold.setPointerCapture(e.pointerId);
      this.setSpeaking(call, true);
    };
    hold.onpointerup = hold.onpointercancel = hold.onlostpointercapture = hold.onblur = () => this.setSpeaking(call, false);
    const settings = node('div', '', 'voice-popover');
    settings.setAttribute('popover', 'auto');
    const toggleSettings = iconButton('Voice controls', 'sliders-horizontal', () => {
      const r = toggleSettings.getBoundingClientRect();
      settings.style.left = Math.max(6, Math.min(innerWidth - 284, r.left)) + 'px';
      settings.style.bottom = Math.max(8, innerHeight - r.top + 6) + 'px';
      settings.togglePopover();
    });
    toggleSettings.dataset.action = 'voice-controls';
    toggleSettings.setAttribute('aria-expanded', 'false');
    settings.ontoggle = () => {
      const open = settings.matches(':popover-open');
      toggleSettings.setAttribute('aria-expanded', String(open));
      toggleSettings.classList.toggle('is-active', open);
      if (!open) call.popoverTester?.stop();
    };
    settings.append(node('h3', 'Voice controls'));
    if (navigator.mediaDevices?.enumerateDevices) {
      if (!call.listening) settings.append(this.deviceControl(call, false));
      if (HTMLMediaElement.prototype.setSinkId) settings.append(this.deviceControl(call, true));
    }
    if (!call.listening) settings.append(...this.inputSettings(call));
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
        if (this.call === call) this.notice.textContent = 'Could not change echo cancellation on this microphone.';
      } finally {
        echo.disabled = false;
      }
    };
    echoLabel.append(echo, document.createTextNode('Echo cancellation'));
    if (!call.listening) {
      settings.append(echoLabel);
      const popoverTester = call.popoverTester = createMicTester({
        getDeviceId: () => call.inputId ?? call.mic.value,
        getEchoCancellation: () => call.echo.checked,
        getGain: () => call.gain,
        onTestingChange: (testing) => {
          call.testing = testing;
          this.setSpeaking(call, false);
        },
        signal: call.life.signal,
      });
      settings.append(popoverTester.element);
    }
    if (this.openPreferences) settings.append(button('Voice & sharing settings', () => {
      call.popoverTester?.stop();
      settings.hidePopover(); this.openPreferences();
    }));
    const share = iconButton('Share screen', 'screen-share', () => {});
    share.dataset.action = 'share-voice-screen';
    if (this.screenShare) this.screenShare.bindDock(call.channel, share);
    else share.hidden = true;
    const soundboardBtn = iconButton('Soundboard', 'music', () => {
      this.onOpenSoundboard?.(soundboardBtn);
    });
    soundboardBtn.dataset.action = 'open-soundboard';
    const sbBar = call.soundboardBar = node('div', '', 'soundboard-now-playing');
    sbBar.hidden = true;
    const topRow = node('div', '', 'voice-dock-room');
    topRow.append(state, leave);
    const controlsRow = node('div', '', 'voice-controls');
    controlsRow.setAttribute('role', 'group');
    controlsRow.setAttribute('aria-label', 'Voice controls');
    controlsRow.append(mute, deafen, share, soundboardBtn, toggleSettings);
    this.voiceBar.replaceChildren(topRow, sbBar, controlsRow, hold, settings);
    this.syncSoundboardBar();
    if (call.keysInstalled) return;
    call.keysInstalled = true;
    const options = { signal: call.life.signal };
    window.addEventListener('keydown', (e) => {
      if (!call.connected || call.muted || call.mode !== 'ptt' || e.repeat || e.altKey || e.ctrlKey || e.metaKey || e.isComposing) return;
      const hotkey = e.code === 'KeyV' && !e.target.closest?.('input, textarea, select, [contenteditable], [role="textbox"]');
      if (!hotkey && !(e.code === 'Space' && e.target === call.hold)) return;
      e.preventDefault();
      this.setSpeaking(call, true);
    }, options);
    window.addEventListener('keyup', (e) => {
      if (e.code === 'KeyV' || e.code === 'Space') this.setSpeaking(call, false);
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
    this.applyTransmit(call);
  }

  applyTransmit(call) {
    const ptt = this.isPtt(call);
    const held = !!call.pressed || (this.desktopPttEnabled && !!call.desktopPressed);
    const enabled = !this.deafened && !call.muted && !call.testing && !this.externalTesting && (!ptt || held);
    if (call.sendTrack) {
      call.sendTrack.enabled = enabled;
      const mic = call.stream?.getAudioTracks()[0];
      if (mic) mic.enabled = enabled;
    }
    if (call.hold) {
      call.hold.setAttribute('aria-pressed', String(enabled && ptt));
      call.hold.disabled = this.deafened || call.muted || !call.connected;
    }
  }

  setDesktopPtt(enabled, label = '') {
    this.desktopPttEnabled = !!enabled;
    this.desktopPttLabel = label || '';
    const call = this.call;
    if (call) {
      call.desktopPressed = false;
      if (call.hold) call.hold.hidden = !this.isPtt(call);
      this.applyTransmit(call);
      if (this.selectedRoom === call.channel) this.drawStage();
    }
  }

  // Global push-to-talk from the desktop shell: flip the outgoing track
  // directly, with no host round-trip.
  desktopPtt(pressed) {
    const call = this.call;
    if (!call || !this.desktopPttEnabled) return;
    call.desktopPressed = pressed;
    if (!call.connected || call.listening) return;
    this.applyTransmit(call);
  }

  desktopAction(action) {
    const call = this.call;
    if (!call?.connected) return;
    const control = action === 'toggle-mute'
      ? this.voiceBar.querySelector('[data-action="mute-mic"]')
      : action === 'toggle-deafen'
        ? this.voiceBar.querySelector('[data-action="deafen-audio"]')
        : null;
    if (control && !control.disabled) control.click();
  }

  // Keep the desktop tray menu in sync (fire-and-forget; no-op in browsers).
  reportDesktopVoice() {
    const bridge = window.__noiseDesktop;
    if (!bridge?.reportVoiceState) return;
    const call = this.call;
    const state = {
      connected: !!call?.connected,
      muted: !!(call && (call.muted || call.listening)),
      deafened: !!(call && this.deafened),
    };
    const key = JSON.stringify(state);
    if (key === this.lastVoiceReport) return;
    this.lastVoiceReport = key;
    try {
      Promise.resolve(bridge.reportVoiceState(state)).catch(() => {});
    } catch {}
  }

  inputSettings(call) {
    const mode = call.modeField = node('select');
    mode.append(new Option('Open mic', 'open'), new Option('Push to talk', 'ptt'));
    mode.value = call.mode;
    mode.onchange = () => {
      this.setTransmit(mode.value);
    };
    const modeLabel = node('label', 'Transmit');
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
      level.textContent = 'Microphone gain · ' + gain.value + '%';
      syncRangeFill(gain);
    };
    gain.oninput = () => this.setGain(Number(gain.value));
    call.showGain(Math.round(call.gain*100));
    gainLabel.append(level, gain);
    return [modeLabel, gainLabel];
  }

  syncSoundboardBar() {
    const call = this.call;
    if (!call?.soundboardBar) return;
    const room = this.rooms.get(call.channel);
    const active = room?.soundboard;
    if (!active) {
      call.soundboardBar.hidden = true;
      call.soundboardBar.replaceChildren();
      return;
    }
    const label = node('span', `${active.emoji || '🔊'} ${active.name}`, 'sb-playing-label');
    const stopBtn = button('Stop', async () => {
      try {
        await this.store.host('soundboard', { op: 'stop', channel_id: call.channel });
      } catch {}
    });
    stopBtn.classList.add('sb-stop-btn');
    call.soundboardBar.replaceChildren(label, stopBtn);
    call.soundboardBar.hidden = false;
  }

  syncMics(room) {
    const call = this.call;
    const tracks = room.tracks.filter((t) =>
      t.kind === 'audio' && t.codec === 'opus' && (
        (t.audio_kind === 'microphone' && t.member_id !== this.memberId) ||
        t.audio_kind === 'soundboard'
      )
    ).sort((a, b) => a.track - b.track);
    // The gateway accepts up to sixteen m-lines and closes the receiver if
    // any pinned publication ends. The publisher stays connected throughout.
    const wanted = new Map();
    for (let i = 0; i < tracks.length; i += 16) {
      const batch = tracks.slice(i, i + 16);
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
        if (track.audio_kind === 'soundboard') el.dataset.source = 'soundboard';
        return el;
      });
      this.outputs.append(...media);
      const peer = new Peer(this.store, room.channel, (error) => {
        if (this.call !== call) return;
        close();
        call.listeners.delete(key);
        this.report(error, room.channel);
      });
      const close = () => { peer.close(); media.forEach((el) => this.discard(el)); };
      call.listeners.set(key, { close });
      peer.start(batch.map((track, i) => ({
        map: watchMap(track), receive: (remote) => this.attach(media[i], remote),
      }))).catch((error) => peer.fail(error));
    }
  }

  endCall() {
    const call = this.call;
    if (!call) return;
    if (this.screenShare?.active?.channel === call.channel) this.screenShare.stop();
    const wasConnected = call.connected;
    this.call = null;
    this.stopSpeakingMonitor();
    if (wasConnected) {
      playChime('leave', this.chimesEnabled);
      this.onRoomChange?.();
    }
    call.life.abort();
    this.stopPreview(call);
    stopStream(call.stream);
    call.sendTrack?.stop();
    call.transmit?.close().catch(() => {});
    call.publisher?.close();
    call.listeners.forEach((listener) => listener.close());
    if (call.dialog?.open) call.dialog.close();
    call.dialog?.remove();
    this.screenShare?.bindDock(null,null);
    this.deafened = false;
    for (const audio of this.outputs.querySelectorAll('audio')) {
      audio.muted = audio.dataset.sinkOnly === 'true';
    }
    if (this.boostCtx && !this.memberPipes.size) {
      this.boostCtx.close().catch(() => {});
      this.boostCtx = null;
    }
    this.voiceBar.replaceChildren();
    this.redraw();
  }

  watch(channel, track) {
    const room = this.rooms.get(channel);
    const key = publicationKey(channel, track);
    if (!room || this.watching.has(key) || this.watching.size >= 2 ||
        !room.tracks.some((t) => publicationKey(channel, t) === key)) return;
    this.notice.textContent = '';
    this.stageView = 'stream';
    const name = room.members.get(track.member_id) || 'Member';
    const figure = node('figure', '', 'media-tile');
    const video = node('video');
    video.muted = video.playsInline = video.disableRemotePlayback = true;
    video.setAttribute('aria-label', name + '’s stream');
    video.ondblclick = () => {
      if (document.fullscreenElement === figure) document.exitFullscreen?.().catch(() => {});
      else figure.requestFullscreen?.().catch(() => {});
    };

    const topOverlay = node('div', '', 'stream-hero-top');
    const tally = node('span', '', 'tally-pill');
    tally.append(node('span', '', 'live-dot'), document.createTextNode('Live · ' + name + '’s stream'));
    const specPill = node('span', formatSpec(track), 'spec-pill tabular');
    specPill.hidden = !specPill.textContent;
    topOverlay.append(tally, specPill);

    const updateSpec = () => {
      const text = formatSpec(view.track, video.videoWidth, video.videoHeight);
      specPill.textContent = text;
      specPill.hidden = !text;
    };
    video.onloadedmetadata = updateSpec;
    video.onresize = updateSpec;

    const caption = node('figcaption', '', 'stream-hero-bar');
    const barLeft = node('div', '', 'stream-bar-left');
    const barRight = node('div', '', 'stream-bar-right');
    const state = node('span', 'Connecting…', 'stream-connecting');
    const game = button('', () => this.toggleGame(view));
    game.classList.add('stream-audio-btn');
    game.append(svgIcon('volume-2'), node('span', 'Listen to game'));

    const volWrap = node('div', '', 'stream-vol-wrap');
    const volSlider = node('input', '', 'studio-range stream-vol-slider');
    volSlider.type = 'range';
    volSlider.min = '0';
    volSlider.max = '100';
    const initPct = Math.round((this.gameVolume ?? 1) * 100);
    volSlider.value = String(initPct);
    volSlider.setAttribute('aria-label', 'Game audio volume');
    syncRangeFill(volSlider);
    const volReadout = node('span', initPct + '%', 'stream-vol-readout tabular');
    volSlider.oninput = () => {
      const pct = Number(volSlider.value);
      syncRangeFill(volSlider);
      volReadout.textContent = pct + '%';
      if (this.onGameVolumeChange) this.onGameVolumeChange(pct);
      else this.setVolumes({ voiceVolume: Math.round((this.voiceVolume ?? 1) * 100), gameVolume: pct });
    };
    volWrap.append(volSlider, volReadout);
    barLeft.append(game, volWrap, state);

    const statsBox = node('div', '', 'stream-stats-overlay tabular');
    statsBox.hidden = true;

    const statsBtn = button('', () => {
      const open = statsBox.hidden;
      statsBox.hidden = !open;
      statsBtn.classList.toggle('is-active', open);
      statsBtn.setAttribute('aria-pressed', String(open));
      if (open) {
        let prevBytes = 0, prevTs = 0;
        const sample = async () => {
          const pc = view.peer?.pc;
          if (!pc || statsBox.hidden) return;
          try {
            const report = await pc.getStats();
            let inbound = null, outbound = null, codec = null, pair = null;
            report.forEach((s) => {
              if (s.type === 'inbound-rtp' && s.kind === 'video') inbound = s;
              else if (s.type === 'outbound-rtp' && s.kind === 'video') outbound = s;
              else if (s.type === 'candidate-pair' && (s.selected || s.nominated)) pair = s;
            });
            if (inbound?.codecId) codec = report.get(inbound.codecId);
            const lines = [];
            const w = video.videoWidth || inbound?.frameWidth || 0;
            const h = video.videoHeight || inbound?.frameHeight || 0;
            const fps = inbound?.framesPerSecond ? Math.round(inbound.framesPerSecond) : (track?.format?.fps || 0);
            if (w && h) lines.push(`Video: ${w}×${h}${fps ? ` @ ${fps} fps` : ''}`);
            const codecName = codec?.mimeType?.split('/')[1]?.toUpperCase() || String(track?.codec || '').toUpperCase();
            const decImpl = String(inbound?.decoderImplementation || '').toLowerCase();
            const decTag = !decImpl ? ''
              : (decImpl.includes('libvpx') || decImpl.includes('dav1d') || decImpl.includes('ffmpeg') || decImpl.includes('openh264') || decImpl.includes('software')) ? ' (SW)' : ' (HW)';
            if (codecName) lines.push(`Codec: ${codecName}${decTag}`);
            if (inbound && typeof inbound.bytesReceived === 'number') {
              if (prevTs > 0 && inbound.timestamp > prevTs) {
                const mbps = ((inbound.bytesReceived - prevBytes) * 8) / ((inbound.timestamp - prevTs) * 1000);
                lines.push(`Bitrate: ${mbps.toFixed(2)} Mbps`);
              }
              prevBytes = inbound.bytesReceived;
              prevTs = inbound.timestamp;
            }
            const netParts = [];
            if (pair && typeof pair.currentRoundTripTime === 'number') {
              netParts.push(`RTT: ${Math.round(pair.currentRoundTripTime * 1000)} ms`);
            }
            if (inbound && typeof inbound.jitterBufferDelay === 'number' && inbound.jitterBufferEmittedCount > 0) {
              const jbMs = Math.round((inbound.jitterBufferDelay / inbound.jitterBufferEmittedCount) * 1000);
              netParts.push(`Buffer: ${jbMs} ms`);
            }
            if (netParts.length) lines.push(netParts.join(' · '));
            if (inbound && typeof inbound.packetsLost === 'number' && typeof inbound.packetsReceived === 'number') {
              const total = inbound.packetsLost + inbound.packetsReceived;
              const pct = total > 0 ? ((inbound.packetsLost / total) * 100).toFixed(2) : '0.00';
              const dropped = typeof inbound.framesDropped === 'number' ? ` · Dropped: ${inbound.framesDropped}` : '';
              lines.push(`Loss: ${pct}% (${inbound.packetsLost})${dropped}`);
            }
            const limit = qualityLimit(outbound);
            if (limit) lines.push(`Limited by: ${limit}`);
            const ownShare = this.screenShare?.active;
            if (track.member_id === this.memberId && ownShare?.channel === channel && ownShare.track === track.track) {
              if (ownShare.statsSummary) lines.push(`Send: ${ownShare.statsSummary}`);
              if (ownShare.diagnostics) lines.push(ownShare.diagnostics);
            }
            statsBox.textContent = lines.length ? lines.join('\n') : 'Collecting stats…';
          } catch (error) {
            console.warn('Noise: could not read stream stats', error);
          }
        };
        sample();
        view.statsTimer = setInterval(sample, 1000);
      } else if (view.statsTimer) {
        clearInterval(view.statsTimer);
        view.statsTimer = null;
      }
    });
    statsBtn.classList.add('stream-action-btn');
    statsBtn.dataset.action = 'toggle-stats';
    statsBtn.setAttribute('aria-pressed', 'false');
    statsBtn.append(svgIcon('activity'), node('span', 'Stats'));

    const theaterBtn = button('', () => this.setTheater(!this.theater));
    theaterBtn.classList.add('stream-action-btn');
    theaterBtn.dataset.action = 'toggle-theater';
    theaterBtn.setAttribute('aria-pressed', String(this.theater));
    theaterBtn.classList.toggle('is-active', this.theater);
    theaterBtn.append(svgIcon('theater'), node('span', 'Theater'));

    const stop = button('', () => this.stopWatch(key));
    stop.classList.add('stream-action-btn', 'is-stop');
    stop.setAttribute('aria-label', 'Stop watching ' + name + '’s stream');
    stop.append(svgIcon('x'), node('span', 'Stop watching'));

    barRight.append(statsBtn, theaterBtn, stop);
    caption.append(barLeft, barRight);
    const previewCaption = node('div', '', 'share-offer-footer watched-preview-footer');
    const info = node('div', '', 'share-offer-info');
    info.append(node('strong', name + '’s stream', 'share-offer-title'), node('small', 'Live in ' + room.name, 'share-offer-sub'));
    const expand = button('', () => this.setStageView('stream'));
    expand.classList.add('watch-cta');
    expand.setAttribute('aria-label', 'Open ' + name + '’s stream');
    expand.append(svgIcon('play-solid'), node('span', 'Watch'));
    previewCaption.append(info, expand);
    figure.append(video, topOverlay, statsBox, caption, previewCaption);
    const view = { channel, key, track, figure, video, game, volWrap, volSlider, volReadout, theaterBtn, specPill, statsTimer: null };
    this.watching.set(key, view);
    this.tiles.append(figure);
    this.redraw();
    this.updateGameAudio(view, track, room);
    const peer = view.peer = new Peer(this.store, channel, (error) => {
      this.stopWatch(key);
      this.report(error, channel);
    });
    video.onplaying = () => {
      state.remove();
      updateSpec();
    };
    peer.start([{ map: watchMap(track), receive: (remote) => this.attach(video, remote) }]).catch((error) => peer.fail(error));
  }

  updateGameAudio(view, live, room) {
    view.track = live;
    const gameTrack = room.tracks.find((t) => t.track === live.game_audio_track &&
      t.kind === 'audio' && t.audio_kind === 'game' && t.codec === 'opus' && t.member_id === live.member_id);
    const key = gameTrack && publicationKey(view.channel, gameTrack);
    if (this.game?.view === view && this.game.key !== key) this.stopGame();
    view.gameTrack = gameTrack;
    view.game.hidden = !gameTrack;
    if (view.volWrap) view.volWrap.hidden = !gameTrack;
    const active = this.game?.view === view;
    view.game.setAttribute('aria-pressed', String(active));
    view.game.classList.toggle('is-active', active);
  }

  toggleGame(view) {
    const already = this.game?.view === view;
    this.stopGame();
    if (already || !view.gameTrack || !this.watching.has(view.key)) return;
    const audio = node('audio');
    audio.dataset.source = 'game';
    this.outputs.append(audio);
    const peer = new Peer(this.store, view.channel, (error) => {
      this.stopGame();
      this.report(error, view.channel);
    });
    this.game = { view, key: publicationKey(view.channel, view.gameTrack), audio, peer };
    view.game.replaceChildren(svgIcon('volume-2'), node('span', 'Mute game'));
    view.game.setAttribute('aria-pressed', 'true');
    view.game.classList.add('is-active');
    peer.start([{ map: watchMap(view.gameTrack), receive: (track) => this.attach(audio, track) }]).catch((error) => peer.fail(error));
  }

  stopGame() {
    if (!this.game) return;
    const { view, peer, audio } = this.game;
    this.game = null;
    peer.close();
    this.discard(audio);
    view.game.replaceChildren(svgIcon('volume-2'), node('span', 'Listen to game'));
    view.game.setAttribute('aria-pressed', 'false');
    view.game.classList.remove('is-active');
  }

  stopWatch(key) {
    const view = this.watching.get(key);
    if (!view) return;
    if (view.statsTimer) { clearInterval(view.statsTimer); view.statsTimer = null; }
    this.watching.delete(key);
    if (this.game?.view === view) this.stopGame();
    view.peer?.close();
    this.discard(view.video);
    view.figure.remove();
    if (!this.activeViews(this.selectedRoom).length && this.theater) this.setTheater(false);
    this.redraw();
  }

  removeRoom(channel) {
    this.rooms.get(channel)?.controls.replaceChildren();
    this.rooms.delete(channel);
    if (this.call?.channel === channel) this.endCall();
    for (const [key, view] of this.watching) if (view.channel === channel) this.stopWatch(key);
    if (this.selectedRoom === channel) this.drawStage();
  }

  retainRooms(ids) {
    const allowed = new Set(ids);
    for (const channel of this.rooms.keys()) if (!allowed.has(channel)) this.removeRoom(channel);
  }

  reset() {
    this.retainRooms([]);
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
