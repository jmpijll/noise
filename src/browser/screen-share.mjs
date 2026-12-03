import { Peer, allocateTracks } from './room-media.mjs';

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
    case 'h264': return ['video/H264; profile-level-id=640032', 'video/H264; profile-level-id=42e01f'];
    case 'vp9': return ['video/VP9; profile-id=0'];
    case 'vp8': return ['video/VP8'];
    default: return [];
  }
}

async function isHardwareEfficient(codec, { width, height, framerate, bitrate }) {
  if (!navigator.mediaCapabilities?.encodingInfo) return null;
  for (const contentType of capabilityContentTypes(codec)) {
    try {
      const info = await navigator.mediaCapabilities.encodingInfo({
        type: 'webrtc',
        video: { contentType, width, height, bitrate, framerate },
      });
      if (info?.supported && info?.powerEfficient) return true;
    } catch {}
  }
  return false;
}

// Pick the highest-performance hardware-accelerated codec available.
// Chrome's MediaCapabilities often reports H.264 as !powerEfficient on Windows even
// when D3D12VideoEncodeAccelerator/NVENC runs full 4K60 hardware H.264, while
// reporting VP9 as powerEfficient via a slower Intel iGPU MFT that stalls at 4K.
// Auto priority: verified HW AV1 -> H.264 (universal GPU HW) -> VP9 -> VP8.
async function chooseVideoCodec(preferred, target = {}) {
  const available = ALL_VIDEO_CODECS.filter((c) => senderCodecs('video', c).length > 0);
  if (preferred && preferred !== 'auto' && available.includes(preferred)) return preferred;
  const candidates = AUTO_VIDEO_ORDER.filter((c) => available.includes(c));
  if (!candidates.length) return 'vp8';
  const targetHeight = Number(target.height) || 2160;
  const height = Math.min(1080, targetHeight);
  const width = Math.round((height * 16) / 9);
  const framerate = Number(target.fps) || 60;
  const bitrate = Math.min(Number(target.bitrate) || 10_000_000, 10_000_000);
  const probeCfg = { width, height, framerate, bitrate };

  // Use AV1 in Auto only when the browser confirms real hardware AV1 encoding
  // (avoids falling into software libaom at ~20 fps on 4K shares).
  if (candidates.includes('av1')) {
    const hwAv1 = await isHardwareEfficient('av1', probeCfg);
    if (hwAv1 === true) return 'av1';
  }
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
    this.getNativeCredentials = getNativeCredentials;
    const desktop = window.__noiseDesktop;
    if (desktop?.startNativeShare && getNativeCredentials) {
      desktop.getState().then((state) => {
        if (store.cancel.signal.aborted) return;
        this.nativeAvailable = state.nativeShareAvailable === true;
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
    const svg = document.createElementNS('http://www.w3.org/2000/svg','svg');
    const use = document.createElementNS(svg.namespaceURI,'use');
    use.setAttribute('href','#i-monitor'); svg.setAttribute('aria-hidden','true'); svg.append(use); control.append(svg);
    const status = document.createElement('small');
    status.setAttribute('role', 'status');
    parent.append(control, status);
    this.rooms.set(room.channel_id, { control, status, tracks: presence.tracks });
    control.onclick = () => (this.active ? this.stop() : this.start(room.channel_id));
    this.draw();
  }

  bindDock(channel, control) {
    this.dock = control ? {channel, control} : null;
    if (control) {
      control.onclick = () => this.active ? this.stop() : this.start(channel);
      this.updateControl(channel,control);
    }
  }

  updateControl(channel, control) {
    const current = this.active?.channel === channel;
    control.title = current ? 'Stop sharing' : this.browserRetry === channel ? 'Choose a screen in the browser' : 'Share screen';
    control.setAttribute('aria-label',control.title);
    control.setAttribute('aria-pressed',String(!!current));
    control.classList.toggle('is-active', !!current);
    control.disabled = !!(this.active && !current) ||
      (!(this.nativeAvailable && this.preferences.nativeGpu !== false) &&
        (!navigator.mediaDevices?.getDisplayMedia || !globalThis.RTCPeerConnection));
  }

  draw() {
    if (this.dock) this.updateControl(this.dock.channel,this.dock.control);
    for (const [channel, room] of this.rooms) {
      const current = this.active?.channel === channel;
      this.updateControl(channel,room.control);
      room.status.textContent = current
        ? this.active.status
        : this.error?.channel === channel
          ? this.error.text
          : '';
    }
    this.onStateChange?.();
  }

  async start(channel) {
    if (this.active) return;
    this.error = null;
    const active = (this.active = { channel, status: 'Choose what to share…' });
    this.draw();
    const browserRetry = this.browserRetry === channel;
    this.browserRetry = null;
    if (this.nativeAvailable && this.preferences.nativeGpu !== false && !browserRetry) {
      try {
        active.status = 'Choose a screen or window (Native NVENC)…';
        this.draw();
        const presence = await this.store.host('presence', { channel });
        if (this.active !== active) return;
        const [track] = allocateTracks(presence.tracks, 1);
        active.track = track;
        active.fps = Number(this.preferences.fps) || 60;
        const bitrate = Number(this.preferences.bitrate);
        active.kbps = bitrate ? bitrate * 1000 : Math.round(autoBitrateBps(this.preferences.resolution, active.fps) / 1000);
        active.nativePending = true;
        const result = await window.__noiseDesktop.startNativeShare({
          channel, track, fps: active.fps, kbps: active.kbps, mode: bitrate ? 'manual' : 'auto',
          color: 'sdr', ...this.getNativeCredentials(),
        });
        if (this.active !== active) return;
        active.nativeId = result.shareId;
        for (const detail of active.earlyEvents || []) this.nativeStatus(detail);
        delete active.earlyEvents;
        return;
      } catch {
        if (this.active !== active) return;
        active.nativePending = false;
        active.fallback = true;
      }
    }
    await this.startBrowser(active);
  }

  nativeStatus(detail) {
    const active = this.active;
    if (!active?.nativePending || !detail) return;
    if (active.nativeId == null) {
      (active.earlyEvents ||= []).push(detail);
      return;
    }
    if (detail.shareId !== active.nativeId) return;
    if (detail.state === 'ready') {
      active.nativeReady = true;
      active.status = `Sharing via Native NVENC AV1 · ${active.fps} fps · ${active.kbps / 1000} Mbps`;
      this.draw();
    } else if (['cancelled', 'ended', 'error'].includes(detail.state)) {
      active.nativePending = false;
      if (detail.state === 'cancelled' || (detail.state === 'ended' && active.nativeReady)) {
        this.stop();
      } else if (active.nativeReady) {
        this.failed(active, Error(detail.message || 'Native capture ended.'));
      } else {
        active.fallback = true;
        void this.startBrowser(active);
      }
    }
  }

  async startBrowser(active) {
    const { channel } = active;
    if (active.fallback) {
      active.status = 'Choose what to share in the browser…';
      this.draw();
    }
    try {
      const res = resolutionConstraints(this.preferences.resolution);
      const fps = Number(this.preferences.fps) || 60;
      // The chooser must open in the original click event. It can return video alone.
      const stream = await navigator.mediaDevices.getDisplayMedia({
        video: { ...res, frameRate: { ideal: fps, max: fps } },
        audio: this.preferences.audio,
        selfBrowserSurface: 'exclude',
        systemAudio: 'exclude',
      });
      if (this.active !== active) {
        for (const t of stream.getTracks()) t.stop();
        return;
      }
      active.stream = stream;
      const [video] = stream.getVideoTracks(),
        [audio] = stream.getAudioTracks();
      if (!video || video.readyState === 'ended')
        throw Error('There is no active picture to share.');
      video.onended = () => this.stop();
      if (audio)
        audio.onended = () => {
          if (this.active !== active) return;
          active.status = 'Sharing picture · Source audio ended' + (active.limit ? ' · Limited by ' + (active.limit === 'cpu' ? 'CPU' : 'bandwidth') : '');
          this.draw();
        };
      active.status = 'Connecting share…';
      this.draw();
      const presence = await this.store.host('presence', { channel });
      if (this.active !== active) return;
      const [v, a] = allocateTracks(presence.tracks, audio ? 2 : 1);
      active.track = v;
      const maxBitrate = this.preferences.bitrate
        ? this.preferences.bitrate * 1_000_000
        : autoBitrateBps(this.preferences.resolution, fps);
      const videoCodec = await chooseVideoCodec(this.preferences.codec, {
        height: this.preferences.resolution, fps, bitrate: maxBitrate,
      });
      if (this.active !== active) return;
      const buildEntries = (codec) => {
        const list = [
          {
            track: video,
            sendEncodings: [{ maxFramerate: fps, maxBitrate, scaleResolutionDownBy: 1.0, priority: 'high', networkPriority: 'high' }],
            scalabilityMode: 'L1T1',
            degradationPreference: 'maintain-resolution',
            map: { kind: 'video', direction: 'publish', track: v, codec },
          },
        ];
        if (audio)
          list.push({
            track: audio,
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
      const onConnected = () => {
        if (this.active !== active) return;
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
      const tryList = this.preferences.codec === 'auto'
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
      if (active.fallback && !active.stream && e.name === 'InvalidStateError' && this.active === active) {
        // Chromium can require a fresh click after the native picker used up transient activation.
        this.browserRetry = channel;
        this.failed(active, Error('Select Share screen to open the browser picker.'));
      } else {
        this.failed(active, e);
      }
    }
  }

  sharingStatus(active) {
    const [audio] = active.stream?.getAudioTracks() || [];
    let text = audio?.readyState === 'live' ? 'Sharing picture and source audio' : 'Sharing picture only';
    if (active.statsSummary) text += ' · ' + active.statsSummary;
    if (active.limit) text += ' · Limited by ' + (active.limit === 'cpu' ? 'CPU' : 'bandwidth');
    return text;
  }

  // Sample the sender's stats so the sharer can see live resolution, FPS,
  // bitrate, hardware/software encoder status, and any CPU/bandwidth throttling.
  watchQuality(active) {
    clearInterval(active.qualityTimer);
    let previous;
    active.qualityTimer = setInterval(async () => {
      const pc = active.peer?.pc;
      if (this.active !== active || !pc) return;
      try {
        const report = await pc.getStats();
        if (this.active !== active || pc !== active.peer?.pc) return;
        const stats = Array.from(report.values());
        const outbound = stats.find((s) => s.type === 'outbound-rtp' && s.kind === 'video' && !s.isRemote);
        if (!outbound || (previous?.id === outbound.id && previous.timestamp >= outbound.timestamp)) return;
        const source = report.get(outbound.mediaSourceId) || stats.find((s) => s.type === 'media-source' && s.kind === 'video');
        const transport = report.get(outbound.transportId);
        const pair = report.get(transport?.selectedCandidatePairId);
        const remote = report.get(outbound.remoteId) ||
          stats.find((s) => s.type === 'remote-inbound-rtp' && s.kind === 'video' && s.localId === outbound.id);
        const prev = previous?.id === outbound.id ? previous : {};
        previous = outbound;
        const dt = outbound.timestamp - prev.timestamp;
        const frames = outbound.framesEncoded - prev.framesEncoded;
        const bytes = outbound.bytesSent - prev.bytesSent;
        const mbps = dt > 0 && bytes >= 0 ? bytes * 8 / (dt * 1000) : NaN;
        const encMs = frames > 0 ? (outbound.totalEncodeTime - prev.totalEncodeTime) * 1000 / frames : NaN;
        const fps = outbound.framesPerSecond ?? (dt > 0 ? frames * 1000 / dt : NaN);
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
        active.limit = reason === 'cpu' || reason === 'bandwidth' ? reason : null;
        active.statsSummary = summary;
        active.diagnostics = [
          `Capture ${fmt(source?.framesPerSecond)} fps · Encoded ${fmt(fps)} fps · ${fmt(outbound.frameWidth)}×${fmt(outbound.frameHeight)}`,
          `Encoder ${impl || '—'}${tag} · ${fmt(encMs, 2)} ms/frame · Limitation ${reason || '—'}`,
          `Payload ${fmt(mbps, 1)} Mbps · Target ${fmt(outbound.targetBitrate / 1e6, 1)} Mbps`,
          `BWE ${fmt(pair?.availableOutgoingBitrate / 1e6, 1)} Mbps · RTT ${fmt(pair?.currentRoundTripTime * 1000)} ms`,
          `Remote loss ${fmt(remote?.fractionLost * 100, 2)}% · ${fmt(remote?.packetsLost)} packets lost`,
        ].join('\n');
        active.status = this.sharingStatus(active);
        this.draw();
      } catch (error) {
        console.warn('Noise: could not read screen share stats', error);
      }
    }, 2000);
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
    this.stop();
  }

  stop() {
    const active = this.active;
    this.active = null;
    if (active?.nativePending) window.__noiseDesktop.stopNativeShare().catch(() => {});
    clearInterval(active?.qualityTimer);
    active?.peer?.close();
    for (const t of active?.stream?.getTracks() || []) {
      t.onended = null;
      t.stop();
    }
    this.draw();
  }

  retainRooms(ids) {
    if (this.active && !ids.includes(this.active.channel)) this.stop();
    for (const id of this.rooms.keys()) if (!ids.includes(id)) this.rooms.delete(id);
  }

  close() {
    this.stop();
    this.rooms.clear();
  }
}
