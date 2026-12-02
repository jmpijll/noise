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
  constructor(store, preferences = { fps: 60, audio: true, bitrate: 0, resolution: 2160, codec: 'auto' }) {
    this.preferences = preferences;
    this.store = store;
    this.rooms = new Map();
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
    control.title = current ? 'Stop sharing' : 'Share screen';
    control.setAttribute('aria-label',control.title);
    control.setAttribute('aria-pressed',String(!!current));
    control.classList.toggle('is-active', !!current);
    control.disabled = !!(this.active && !current) || !navigator.mediaDevices?.getDisplayMedia || !globalThis.RTCPeerConnection;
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
      // Real getDisplayMedia() tracks default to WebRTC's "detail" (screensharing)
      // mode, which caps FPS/bitrate on 3D games and enables 2-layer temporal SVC.
      // Hint "motion" for 60/120 fps shares to unlock full-rate hardware encoding
      // while degradationPreference='maintain-resolution' preserves native sharpness.
      try {
        if ('contentHint' in video) video.contentHint = fps >= 60 ? 'motion' : 'detail';
      } catch {}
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
      this.failed(active, e);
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
    let prevBytes = 0, prevTs = 0;
    active.qualityTimer = setInterval(async () => {
      const pc = active.peer?.pc;
      if (this.active !== active || !pc) return;
      try {
        const report = await pc.getStats();
        let outbound = null;
        report.forEach((s) => {
          if (s.type === 'outbound-rtp' && s.kind === 'video') outbound = s;
        });
        if (this.active !== active || !outbound) return;
        const reason = outbound.qualityLimitationReason;
        const limit = reason === 'cpu' || reason === 'bandwidth' ? reason : null;
        const w = outbound.frameWidth || 0;
        const h = outbound.frameHeight || 0;
        const fps = outbound.framesPerSecond ? Math.round(outbound.framesPerSecond) : 0;
        let mbps = '';
        if (typeof outbound.bytesSent === 'number') {
          if (prevTs > 0 && outbound.timestamp > prevTs) {
            mbps = (((outbound.bytesSent - prevBytes) * 8) / ((outbound.timestamp - prevTs) * 1000)).toFixed(1) + ' Mbps';
          }
          prevBytes = outbound.bytesSent;
          prevTs = outbound.timestamp;
        }
        const impl = String(outbound.encoderImplementation || '').toLowerCase();
        const hwTag = !impl ? ''
          : (impl.includes('libvpx') || impl.includes('libaom') || impl.includes('openh264') || impl.includes('software')) ? ' SW' : ' HW';
        const parts = [];
        if (w && h) parts.push(`${h}p${fps || ''}`);
        if (active.codec) parts.push(active.codec.toUpperCase() + hwTag);
        if (mbps) parts.push(mbps);
        const summary = parts.join(' · ');
        if (limit === (active.limit ?? null) && summary === (active.statsSummary || '')) return;
        active.limit = limit;
        active.statsSummary = summary;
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
