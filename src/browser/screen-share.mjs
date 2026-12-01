import { Peer, allocateTracks } from './room-media.mjs';

export class ScreenShare {
  constructor(store, preferences = { fps: 120, audio: true, bitrate: 0 }) {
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
      // The chooser must open in the original click event. It can return video alone.
      const stream = await navigator.mediaDevices.getDisplayMedia({
        video: { width: { ideal: 3840 }, height: { ideal: 2160 }, frameRate: { ideal: this.preferences.fps, max: this.preferences.fps } },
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
          active.status = 'Sharing picture · Source audio ended';
          this.draw();
        };
      active.status = 'Connecting share…';
      this.draw();
      const presence = await this.store.host('presence', { channel });
      if (this.active !== active) return;
      const [v, a] = allocateTracks(presence.tracks, audio ? 2 : 1);
      const entries = [
        { track: video, sendEncodings: [{ maxFramerate: this.preferences.fps,
            ...(this.preferences.bitrate && { maxBitrate: this.preferences.bitrate * 1000000 }) }], map: { kind: 'video', direction: 'publish', track: v, codec: 'vp8' } },
      ];
      if (audio)
        entries.push({
          track: audio,
          map: {
            kind: 'audio',
            direction: 'publish',
            track: a,
            codec: 'opus',
            audio_source: { kind: 'game', video_track: v },
          },
        });
      active.peer = new Peer(this.store, channel, (err) => this.failed(active, err));
      await active.peer.start(entries, () => {
        if (this.active !== active) return;
        active.status =
          audio?.readyState === 'live'
            ? 'Sharing picture and source audio'
            : 'Sharing picture only';
        this.draw();
      });
    } catch (e) {
      this.failed(active, e);
    }
  }

  failed(active, error) {
    if (this.active !== active) return;
    const text =
      error.name === 'NotAllowedError'
        ? 'Screen sharing was cancelled or denied.'
        : {
            browser_media_disabled: 'Browser media is disabled on this host.',
            track_busy: 'A track was just taken. Try sharing again.',
          }[error.message] || error.message;
    this.error = { channel: active.channel, text };
    this.stop();
  }

  stop() {
    const active = this.active;
    this.active = null;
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
