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

export class Peer {
  constructor(store, channel, failed) {
    this.store = store;
    this.channel = channel;
    this.failed = failed;
    this.life = new AbortController();
  }

  async start(entries, connected = () => {}) {
    const { signal } = this.life;
    try {
      signal.throwIfAborted();
      const pc = this.pc = new RTCPeerConnection({ iceServers: [], bundlePolicy: 'max-bundle' });
      pc.onconnectionstatechange = () => {
        if (pc.connectionState === 'connected') {
          clearTimeout(this.timer);
          connected();
        } else if (['failed', 'disconnected', 'closed'].includes(pc.connectionState)) {
          this.fail(Error('The media connection was lost.'));
        }
      };
      const transceivers = entries.map(({ map, track, sendEncodings }) => {
        const tx = pc.addTransceiver(track || map.kind, { direction: track ? 'sendonly' : 'recvonly', ...(track && sendEncodings && { sendEncodings }) });
        const allowed = codecs(map.kind, map.codec, !!track);
        if (!allowed.length || !tx.setCodecPreferences) throw Error('unsupported_codec');
        tx.setCodecPreferences(allowed);
        return tx;
      });
      pc.ontrack = (event) => {
        const entry = entries[transceivers.indexOf(event.transceiver)];
        if (entry?.receive) entry.receive(event.track);
      };
      await pc.setLocalDescription(await pc.createOffer());
      await gather(pc, signal);
      const tracks = entries.map(({ map }, i) => ({ ...map, mid: transceivers[i].mid }));
      const answer = await this.store.host('rtc', {
        channel: this.channel,
        sdp: pc.localDescription.sdp,
        tracks,
      });
      signal.throwIfAborted();
      this.timer = setTimeout(() => this.fail(Error('Could not reach the host’s media port.')), 15000);
      await pc.setRemoteDescription({ type: 'answer', sdp: answer.sdp });
    } catch (error) {
      this.fail(error);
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
    if (!this.pc) return;
    this.pc.onconnectionstatechange = this.pc.ontrack = null;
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
  stream?.getTracks().forEach((track) => track.stop());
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
    this.tiles = node('div', '', 'media-tiles');
    this.outputId = '';
    this.outputs = node('div');
    this.notice = node('p', '', 'media-notice');
    this.notice.setAttribute('role', 'status');
    this.playButton = button('Enable playback', () => {
      for (const media of this.blocked) this.play(media);
    });
    this.playButton.hidden = true;
    this.blocked = new Set();
    mount.replaceChildren(this.voiceBar, this.tiles, this.outputs, this.notice, this.playButton);
    this.life = new AbortController();
    window.addEventListener('pagehide', () => this.reset(), { signal: this.life.signal });
    window.addEventListener('offline', () => this.reset(), { signal: this.life.signal });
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
    const audio = Array.from(this.outputs.querySelectorAll('audio'));
    const changes = await Promise.allSettled(audio.map((el) => el.setSinkId(id)));
    const failure = changes.find((change) => change.status === 'rejected');
    if (failure) {
      this.outputId = previous;
      await Promise.allSettled(Array.from(this.outputs.querySelectorAll('audio'), (el) => el.setSinkId(previous)));
      throw failure.reason;
    }
    for (const el of audio) if (el.srcObject && el.paused) this.play(el);
  }

  setVolumes({ voiceVolume, gameVolume }) {
    this.voiceVolume = voiceVolume / 100;
    this.gameVolume = gameVolume / 100;
    for (const audio of this.outputs.querySelectorAll('audio'))
      audio.volume = audio.dataset.source === 'game' ? this.gameVolume : this.voiceVolume;
  }

  attach(media, track) {
    if (media.tagName === 'AUDIO') media.volume = (media.dataset.source === 'game' ? this.gameVolume : this.voiceVolume) ?? 1;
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
    this.blocked.delete(media);
    this.playButton.hidden = !this.blocked.size;
    detach(media);
  }

  renderRoom(group, room, presence, members) {
    if (this.life.signal.aborted) return;
    const controls = node('div', '', 'room-media-actions');
    group.append(controls);
    const channel = room.channel_id;
    const catalog = { channel, name: room.name, tracks: presence.tracks || [], members, controls };
    this.rooms.set(channel, catalog);
    for (const [key, view] of this.watching) {
      if (view.channel !== channel) continue;
      const live = catalog.tracks.find((t) => publicationKey(channel, t) === key);
      if (!live || live.codec !== view.track.codec) this.stopWatch(key);
      else this.updateGameAudio(view, live, catalog);
    }
    if (this.call?.channel === channel && this.call.connected) this.syncMics(catalog);
    this.drawRoom(catalog);
  }

  drawRoom(room) {
    const join = button('Join voice', () => this.openSetup(room.channel));
    join.dataset.action = 'join-voice';
    join.disabled = !!this.call || !globalThis.RTCPeerConnection;
    if (this.call?.channel === room.channel) join.textContent = this.call.connected ? 'In voice' : 'Joining voice…';
    else if (this.call) join.title = 'Leave your current voice room to join another.';
    const rows = [join];
    for (const track of room.tracks.filter((t) => t.kind === 'video' && t.rendition_of == null)) {
      const name = room.members.get(track.member_id) || 'Member';
      const row = node('div', '', 'media-source');
      const key = publicationKey(room.channel, track);
      const selected = this.watching.has(key);
      const watch = button(selected ? 'Stop watching' : 'Watch stream', () => {
        if (selected) this.stopWatch(key);
        else this.watch(room.channel, track);
      });
      watch.dataset.action = 'watch-stream';
      watch.setAttribute('aria-label', (selected ? 'Stop watching ' : 'Watch ') + name + '’s stream');
      watch.setAttribute('aria-pressed', String(selected));
      const supported = ['av1', 'vp8'].includes(track.codec) && codecs('video', track.codec).length;
      watch.disabled = !selected && (!supported || this.watching.size >= 2);
      row.append(node('span', name + '’s stream'), watch);
      if (!supported) row.append(node('small', 'Unsupported browser codec · ' + (track.codec || 'unknown')));
      else if (watch.disabled) watch.title = 'Stop a stream to watch another.';
      rows.push(row);
    }
    room.controls.replaceChildren(...rows);
  }

  redraw() {
    this.rooms.forEach((room) => this.drawRoom(room));
  }

  openSetup(channel) {
    const room = this.rooms.get(channel);
    if (this.call || !room) return;
    this.notice.textContent = '';
    const call = this.call = {
      channel, name: room.name, listeners: new Map(), connected: false, mode: 'open', gain: 1,
      muted: false, pressed: false, life: new AbortController(),
    };
    const dialog = call.dialog = node('dialog', '', 'media-setup');
    dialog.setAttribute('aria-labelledby', 'mic-setup-heading');
    const title = node('h2', 'Join ' + room.name);
    title.id = 'mic-setup-heading';
    const mic = call.mic = node('select');
    mic.append(new Option('System default', ''));
    const micLabel = node('label', 'Microphone');
    micLabel.append(mic);
    const echo = call.echo = node('input');
    echo.type = 'checkbox';
    const echoLabel = node('label', '', 'check');
    echoLabel.append(echo, document.createTextNode('Speakers (enables echo cancellation)'));
    const check = call.check = button('Check microphone', () => this.capture(call, true));
    const meter = call.meter = node('meter');
    meter.setAttribute('aria-label', 'Microphone level');
    meter.hidden = true;
    meter.max = 1;
    const feedback = call.feedback = node('p');
    feedback.setAttribute('role', 'status');
    const actions = node('div', '', 'dialog-actions');
    const submit = call.submit = button('Join voice', () => this.capture(call, false));
    submit.dataset.action = 'confirm-voice';
    const listen = button('Listen only', () => {
      if (call.busy || this.call !== call) return;
      this.stopPreview(call);
      stopStream(call.stream);
      call.stream = null;
      call.dialog.close(); call.dialog.remove(); call.dialog = null;
      call.connected = true;
      const leave = button('Leave voice', () => this.endCall());
      leave.dataset.action = 'leave-voice';
      this.voiceBar.replaceChildren(node('strong', 'Listening · ' + call.name), leave);
      this.redraw();
      this.syncMics(this.rooms.get(channel));
    });
    listen.dataset.action = 'listen-only';
    if (!navigator.mediaDevices?.getUserMedia) submit.disabled = check.disabled = true;
    actions.append(button('Cancel', () => this.endCall()), listen, submit);
    dialog.append(title, micLabel, echoLabel, ...this.inputSettings(call), check, meter, feedback, actions);
    dialog.oncancel = (e) => { e.preventDefault(); this.endCall(); };
    mic.onchange = echo.onchange = () => {
      this.stopPreview(call);
      stopStream(call.stream);
      call.stream = null;
      call.feedback.textContent = '';
    };
    this.mount.append(dialog);
    dialog.showModal();
    this.populateDevices(call);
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
    } catch {
      // The default device can still be requested on the explicit Join action.
    }
  }

  async capture(call, preview) {
    if (this.call !== call || call.busy) return;
    call.busy = true;
    call.check.disabled = call.mic.disabled = call.echo.disabled = call.submit.disabled = true;
    call.feedback.textContent = 'Opening microphone…';
    try {
      if (!call.stream) {
        const stream = await navigator.mediaDevices.getUserMedia({ audio: {
          ...(call.mic.value ? { deviceId: { exact: call.mic.value } } : {}),
          echoCancellation: call.echo.checked, noiseSuppression: false, autoGainControl: false,
        }, video: false });
        if (this.call !== call) { stopStream(stream); return; }
        call.stream = stream;
        const mic = stream.getAudioTracks()[0];
        if (!mic) throw Error('The microphone produced no audio track.');
        mic.onended = () => {
          if (this.call !== call || call.stream !== stream) return;
          this.endCall();
          this.notice.textContent = 'The microphone disconnected.';
        };
      }
      if (preview) {
        await this.populateDevices(call);
        if (this.call !== call) return;
        this.stopPreview(call);
        const context = call.context = new AudioContext();
        const analyser = context.createAnalyser();
        context.createMediaStreamSource(call.stream).connect(analyser);
        await context.resume();
        if (this.call !== call) return;
        const samples = new Float32Array(analyser.fftSize);
        call.meter.hidden = false;
        const update = () => {
          analyser.getFloatTimeDomainData(samples);
          call.meter.value = Math.min(1, Math.sqrt(samples.reduce((v, x) => v + x * x, 0) / samples.length) * 4);
          call.frame = requestAnimationFrame(update);
        };
        update();
        call.feedback.textContent = 'Speak to check the level. Only you can see this preview.';
      } else {
        this.stopPreview(call);
        const context = call.transmit = new AudioContext({ sampleRate: 48000 });
        const source = context.createMediaStreamSource(call.stream);
        const gain = call.gainNode = context.createGain();
        gain.gain.value = call.gain;
        const destination = context.createMediaStreamDestination();
        source.connect(gain).connect(destination);
        call.sendTrack = destination.stream.getAudioTracks()[0];
        this.setSpeaking(call, false);
        await context.resume();
        if (this.call !== call) return;
        call.dialog.close();
        call.dialog.remove();
        call.dialog = null;
        this.drawCall(call);
        this.publish(call);
      }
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
    } finally {
      call.busy = false;
      call.check.disabled = call.mic.disabled = call.echo.disabled = call.submit.disabled = false;
    }
  }

  stopPreview(call) {
    cancelAnimationFrame(call.frame);
    call.context?.close().catch(() => {});
    call.context = null;
    call.meter.hidden = true;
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
        this.drawCall(call);
        this.redraw();
        const room = this.rooms.get(call.channel);
        if (room) this.syncMics(room);
      });
    } catch (error) {
      if (this.call !== call) return;
      this.endCall();
      this.report(error, call.channel);
    }
  }

  drawCall(call) {
    const state = node('strong', (call.connected ? 'In voice · ' : 'Connecting · ') + call.name);
    const mute = button(call.muted ? 'Unmute mic' : 'Mute mic', () => {
      call.muted = !call.muted;
      this.setSpeaking(call, false);
      mute.textContent = call.muted ? 'Unmute mic' : 'Mute mic';
      mute.setAttribute('aria-pressed', String(call.muted));
    });
    mute.dataset.action = 'mute-mic';
    mute.setAttribute('aria-pressed', String(call.muted));
    const leave = button('Leave voice', () => this.endCall());
    leave.dataset.action = 'leave-voice';
    const hold = call.hold = button('Hold to talk (V)', () => {});
    hold.dataset.action = 'hold-to-talk';
    hold.hidden = call.mode !== 'ptt';
    this.setSpeaking(call, false);
    hold.onpointerdown = (e) => {
      if (e.button !== 0 || !e.isPrimary || call.muted) return;
      hold.setPointerCapture(e.pointerId);
      this.setSpeaking(call, true);
    };
    hold.onpointerup = hold.onpointercancel = hold.onlostpointercapture = hold.onblur = () => this.setSpeaking(call, false);
    const settings = node('details', '', 'media-call-settings');
    settings.append(node('summary', 'Microphone settings'), ...this.inputSettings(call));
    const echoLabel = node('label', '', 'check');
    const echo = node('input');
    echo.type = 'checkbox';
    echo.checked = call.echo.checked;
    echo.onchange = async () => {
      const desired = echo.checked;
      echo.disabled = true;
      try {
        await call.stream.getAudioTracks()[0].applyConstraints({
          echoCancellation: desired, autoGainControl: false, noiseSuppression: false,
        });
        call.echo.checked = desired;
      } catch {
        echo.checked = call.echo.checked;
        if (this.call === call) this.notice.textContent = 'Could not change echo cancellation on this microphone.';
      } finally {
        echo.disabled = false;
      }
    };
    echoLabel.append(echo, document.createTextNode('Echo cancellation'));
    settings.append(echoLabel);
    this.voiceBar.replaceChildren(state, mute, hold, leave, settings);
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

  setSpeaking(call, pressed) {
    call.pressed = pressed;
    const enabled = !call.muted && (call.mode === 'open' || pressed);
    if (call.sendTrack) {
      call.sendTrack.enabled = enabled;
      call.stream.getAudioTracks()[0].enabled = enabled;
    }
    if (call.hold) {
      call.hold.setAttribute('aria-pressed', String(enabled && call.mode === 'ptt'));
      call.hold.disabled = call.muted || !call.connected;
    }
  }

  inputSettings(call) {
    const mode = node('select');
    mode.append(new Option('Open mic', 'open'), new Option('Push to talk', 'ptt'));
    mode.value = call.mode;
    mode.onchange = () => {
      call.mode = mode.value;
      this.setSpeaking(call, false);
      if (call.hold) call.hold.hidden = call.mode !== 'ptt';
    };
    const modeLabel = node('label', 'Transmit');
    modeLabel.append(mode);
    const gainLabel = node('label');
    const level = node('span');
    const gain = node('input');
    gain.type = 'range';
    gain.min = 0;
    gain.max = 200;
    gain.step = 5;
    gain.value = Math.round(call.gain * 100);
    const change = () => {
      level.textContent = 'Microphone gain · ' + gain.value + '%';
      call.gain = Number(gain.value) / 100;
      if (call.gainNode && call.transmit?.state !== 'closed')
        call.gainNode.gain.setTargetAtTime(call.gain, call.transmit.currentTime, 0.01);
    };
    gain.oninput = change;
    change();
    gainLabel.append(level, gain);
    return [modeLabel, gainLabel];
  }

  syncMics(room) {
    const call = this.call;
    const tracks = room.tracks.filter((t) => t.kind === 'audio' && t.audio_kind === 'microphone' &&
      t.member_id !== this.memberId && t.codec === 'opus').sort((a, b) => a.track - b.track);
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
      const media = batch.map(() => node('audio'));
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
      })));
    }
  }

  endCall() {
    const call = this.call;
    if (!call) return;
    this.call = null;
    call.life.abort();
    this.stopPreview(call);
    stopStream(call.stream);
    call.sendTrack?.stop();
    call.transmit?.close().catch(() => {});
    call.publisher?.close();
    call.listeners.forEach((listener) => listener.close());
    if (call.dialog?.open) call.dialog.close();
    call.dialog?.remove();
    this.voiceBar.replaceChildren();
    this.redraw();
  }

  watch(channel, track) {
    const room = this.rooms.get(channel);
    const key = publicationKey(channel, track);
    if (!room || this.watching.has(key) || this.watching.size >= 2 ||
        !room.tracks.some((t) => publicationKey(channel, t) === key)) return;
    this.notice.textContent = '';
    const name = room.members.get(track.member_id) || 'Member';
    const figure = node('figure', '', 'media-tile');
    const video = node('video');
    video.muted = video.playsInline = video.controls = true;
    video.setAttribute('aria-label', name + '’s stream');
    const caption = node('figcaption');
    const state = node('span', 'Connecting…');
    const game = button('Listen to game', () => this.toggleGame(view));
    const stop = button('Stop watching', () => this.stopWatch(key));
    caption.append(node('strong', name + '’s stream'), state, game, stop);
    figure.append(video, caption);
    const view = { channel, key, track, figure, video, game };
    this.watching.set(key, view);
    this.tiles.append(figure);
    this.redraw();
    this.updateGameAudio(view, track, room);
    const peer = view.peer = new Peer(this.store, channel, (error) => {
      this.stopWatch(key);
      this.report(error, channel);
    });
    video.onplaying = () => state.remove();
    peer.start([{ map: watchMap(track), receive: (remote) => this.attach(video, remote) }]);
  }

  updateGameAudio(view, live, room) {
    const gameTrack = room.tracks.find((t) => t.track === live.game_audio_track &&
      t.kind === 'audio' && t.audio_kind === 'game' && t.codec === 'opus' && t.member_id === live.member_id);
    const key = gameTrack && publicationKey(view.channel, gameTrack);
    if (this.game?.view === view && this.game.key !== key) this.stopGame();
    view.gameTrack = gameTrack;
    view.game.hidden = !gameTrack;
    view.game.setAttribute('aria-pressed', String(this.game?.view === view));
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
    view.game.textContent = 'Mute game';
    view.game.setAttribute('aria-pressed', 'true');
    peer.start([{ map: watchMap(view.gameTrack), receive: (track) => this.attach(audio, track) }]);
  }

  stopGame() {
    if (!this.game) return;
    const { view, peer, audio } = this.game;
    this.game = null;
    peer.close();
    this.discard(audio);
    view.game.textContent = 'Listen to game';
    view.game.setAttribute('aria-pressed', 'false');
  }

  stopWatch(key) {
    const view = this.watching.get(key);
    if (!view) return;
    this.watching.delete(key);
    if (this.game?.view === view) this.stopGame();
    view.peer?.close();
    this.discard(view.video);
    view.figure.remove();
    this.redraw();
  }

  removeRoom(channel) {
    this.rooms.get(channel)?.controls.replaceChildren();
    this.rooms.delete(channel);
    if (this.call?.channel === channel) this.endCall();
    for (const [key, view] of this.watching) if (view.channel === channel) this.stopWatch(key);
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
    this.mount.replaceChildren();
  }
}
