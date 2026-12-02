import { Peer, allocateTracks } from './room-media.mjs';

function senderCodecs(kind, codec) {
  return globalThis.RTCRtpSender?.getCapabilities?.(kind)?.codecs.filter(
    (c) => c.mimeType.toLowerCase() === kind + '/' + codec,
  ) || [];
}

// Probe the encoder at what this share will actually send (capped at
// 1080p so capable GPUs are not misclassified by a 4K probe). AV1 is kept only
// when the browser explicitly reports hardware-efficient support.
async function chooseVideoCodec(preferred, target = {}) {
  const canAv1 = senderCodecs('video', 'av1').length > 0;
  const canVp8 = senderCodecs('video', 'vp8').length > 0;
  if (preferred === 'av1' && canAv1) return 'av1';
  if (preferred === 'vp8' && canVp8) return 'vp8';
  if (!canAv1) return 'vp8';
  if (!canVp8) return 'av1';
  const targetHeight = Number(target.height) || 2160;
  const height = Math.min(1080, targetHeight);
  const width = Math.round((height * 16) / 9);
  const framerate = Number(target.fps) || 60;
  const bitrate = Math.min(Number(target.bitrate) || 10_000_000, 10_000_000);
  try {
    if (navigator.mediaCapabilities?.encodingInfo) {
      const info = await navigator.mediaCapabilities.encodingInfo({
        type: 'webrtc',
        video: { contentType: 'video/AV1', width, height, bitrate, framerate },
      });
      if (info && (!info.supported || !info.powerEfficient)) return 'vp8';
    }
  } catch {}
  return 'av1';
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
  const base = height <= 720 ? 6_000_000 : height <= 1080 ? 10_000_000 : height <= 1440 ? 16_000_000 : 25_000_000;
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
      try {
        await connect(videoCodec);
      } catch (err) {
        const retry = this.active === active && this.preferences.codec === 'auto' &&
          videoCodec === 'av1' && err?.message === 'unsupported_codec';
        if (!retry) throw err;
        console.warn('Noise: AV1 screen share was refused; retrying with VP8', err);
        active.status = 'Connecting share (VP8)…';
        this.draw();
        await connect('vp8');
      }
    } catch (e) {
      this.failed(active, e);
    }
  }

  sharingStatus(active) {
    const [audio] = active.stream?.getAudioTracks() || [];
    let text = audio?.readyState === 'live' ? 'Sharing picture and source audio' : 'Sharing picture only';
    if (active.limit) text += ' · Limited by ' + (active.limit === 'cpu' ? 'CPU' : 'bandwidth');
    return text;
  }

  // Sample the sender's stats so the sharer can see when the encoder is
  // throttled by CPU or bandwidth.
  watchQuality(active) {
    clearInterval(active.qualityTimer);
    active.qualityTimer = setInterval(async () => {
      const pc = active.peer?.pc;
      if (this.active !== active || !pc) return;
      try {
        const report = await pc.getStats();
        let outbound = null;
        report.forEach((s) => {
          if (s.type === 'outbound-rtp' && s.kind === 'video') outbound = s;
        });
        const reason = outbound?.qualityLimitationReason;
        const limit = reason === 'cpu' || reason === 'bandwidth' ? reason : null;
        if (this.active !== active || limit === (active.limit ?? null)) return;
        active.limit = limit;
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
