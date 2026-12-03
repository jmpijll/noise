import { renderInviteManagement } from './invite-management.mjs';
import { createMicTester, syncRangeFill } from './room-media.mjs';
import { uploadSoundboardClip, formatDuration } from './extras.mjs';
const $ = (id) => document.getElementById(id);
const defaults = { voiceVolume: 100, gameVolume: 100, soundboardVolume: 100, chimes: true, fps: 60, bitrate: 0, audio: true, resolution: 2160, codec: 'auto', nativeGpu: true };
const prefsKey = 'noise.web.media.v1';

function loadPrefs() {
  let prefs;
  try { prefs = JSON.parse(localStorage.getItem(prefsKey)); } catch {}
  const result = { ...defaults };
  for (const key of ['voiceVolume', 'gameVolume']) {
    if (Number.isInteger(prefs?.[key]) && prefs[key] >= 0 && prefs[key] <= 100) result[key] = prefs[key];
  }
  if (Number.isInteger(prefs?.soundboardVolume) && prefs.soundboardVolume >= 0 && prefs.soundboardVolume <= 200) {
    result.soundboardVolume = prefs.soundboardVolume;
  }
  if (typeof prefs?.chimes === 'boolean') result.chimes = prefs.chimes;
  if ([30, 60, 120].includes(prefs?.fps)) result.fps = prefs.fps;
  if ([0, 5, 10, 25, 50, 100].includes(prefs?.bitrate)) result.bitrate = prefs.bitrate;
  if ([720, 1080, 1440, 2160].includes(prefs?.resolution)) result.resolution = prefs.resolution;
  if (['auto', 'av1', 'h265', 'h264', 'vp9', 'vp8'].includes(prefs?.codec)) result.codec = prefs.codec;
  if (typeof prefs?.nativeGpu === 'boolean') result.nativeGpu = prefs.nativeGpu;
  if (typeof prefs?.audio === 'boolean') result.audio = prefs.audio;
  result.joinMode = ['mic','listen','setup'].includes(prefs?.joinMode) ? prefs.joinMode : 'mic';
  result.inputId = typeof prefs?.inputId === 'string' ? prefs.inputId : '';
  result.outputId = typeof prefs?.outputId === 'string' ? prefs.outputId : '';
  result.transmit = prefs?.transmit === 'ptt' ? 'ptt' : 'open';
  result.micGain = Number.isInteger(prefs?.micGain) && prefs.micGain >= 0 && prefs.micGain <= 200 ? prefs.micGain : 100;
  result.echo = prefs?.echo === true;
  return result;
}

async function encodePicture(file) {
  if (!file) return undefined;
  if (!['image/png', 'image/jpeg', 'image/webp'].includes(file.type))
    throw Error('Choose a PNG, JPEG or WebP image.');
  if (file.size > 8 * 1024 * 1024) throw Error('Choose an image smaller than 8 MB.');
  const bitmap = await createImageBitmap(file);
  try {
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 32;
    const context = canvas.getContext('2d');
    const side = Math.min(bitmap.width, bitmap.height);
    context.imageSmoothingQuality = 'high';
    context.drawImage(bitmap, (bitmap.width - side) / 2, (bitmap.height - side) / 2, side, side, 0, 0, 32, 32);
    return btoa(String.fromCharCode(...context.getImageData(0, 0, 32, 32).data));
  } finally { bitmap.close(); }
}

function paint(node, rgba) {
  const bytes = Uint8ClampedArray.from(atob(rgba), (c) => c.charCodeAt(0));
  if (bytes.length !== 4096) return;
  const canvas = document.createElement('canvas');
  canvas.width = canvas.height = 32;
  canvas.getContext('2d').putImageData(new ImageData(bytes, 32, 32), 0, 0);
  node.replaceChildren(canvas);
}

export class Settings {
  constructor(store, me, sync, media) {
    this.store = store;
    this.me = me;
    this.sync = sync;
    this.sections = [];
    this.channels = [];
    this.pictures = new Map();
    this.prefs = loadPrefs();
    this.life = new AbortController();
    const on = (id, event, fn) => $(id).addEventListener(event, fn, { signal: this.life.signal });
    this.refreshScope();
    on('open-settings', 'click', () => this.open('profile'));
    on('settings-close', 'click', () => $('settings-editor').close());
    on('settings-editor', 'close', () => {
      $('profile-image').value = '';
      $('channel-image').value = '';
      $('manage-image').value = '';
      this.createIcon = undefined;
      this.createIconName = '';
      this.pictureVersion++;
      this.createIconVersion++;
      this.micTester?.stop();
    });
    for (const link of document.querySelectorAll('[data-page]'))
      link.addEventListener('click', () => this.page(link.dataset.page), { signal: this.life.signal });
    this.pictureVersion = 0;
    this.createIconVersion = 0;
    this.createIcon = undefined;
    this.createIconName = '';
    this.avatarName = '';
    this.roleRequest = 0;
    on('profile-choose', 'click', () => $('profile-image').click());
    on('profile-image', 'change', async () => {
      const version = ++this.pictureVersion;
      const file = $('profile-image').files[0];
      if (!file) return;
      this.avatar = undefined;
      this.avatarName = '';
      try {
        const rgba = await encodePicture(file);
        if (this.pictureVersion !== version || this.life.signal.aborted) return;
        this.avatar = rgba;
        this.avatarName = file.name || 'image';
        this.preview();
      } catch (e) {
        if (this.pictureVersion !== version || this.life.signal.aborted) return;
        $('profile-image').value = '';
        this.preview(e.message);
      }
    });
    on('profile-default', 'click', () => {
      this.pictureVersion++;
      $('profile-image').value = '';
      this.avatar = '';
      this.avatarName = '';
      this.preview();
    });
    on('profile-name', 'input', () => this.preview());
    on('profile-bio', 'input', () => this.preview());
    on('channel-choose', 'click', () => $('channel-image').click());
    on('channel-kind', 'change', () => this.createChannelPreview());
    on('channel-image', 'change', async () => {
      const version = ++this.createIconVersion;
      const file = $('channel-image').files[0];
      if (!file) return;
      this.createIcon = undefined;
      this.createIconName = '';
      try {
        const rgba = await encodePicture(file);
        if (this.createIconVersion !== version || this.life.signal.aborted) return;
        this.createIcon = rgba;
        this.createIconName = file.name || 'image';
        this.createChannelPreview();
      } catch (e) {
        if (this.createIconVersion !== version || this.life.signal.aborted) return;
        $('channel-image').value = '';
        this.createChannelPreview(e.message);
      }
    });
    on('channel-image-default', 'click', () => {
      this.createIconVersion++;
      $('channel-image').value = '';
      this.createIcon = undefined;
      this.createIconName = '';
      this.createChannelPreview();
    });
    const api = (op, fields) => store.host('account', { op, ...fields });
    const save = (id, run, message) => {
      on(id, 'submit', async (event) => {
        event.preventDefault();
        if (this.busy) return;
        this.busy = true;
        const submit = $(id).querySelector('button[type="submit"]');
        if (submit) submit.disabled = true;
        this.note('Saving…');
        try {
          const after = await run();
          if (this.life.signal.aborted) return;
          await sync();
          if (this.life.signal.aborted) return;
          this.options();
          after?.();
          this.note(message);
        } catch (e) { if (!this.life.signal.aborted) this.note(e.message.replaceAll('_', ' ')); }
        finally {
          this.busy = false;
          if (!this.life.signal.aborted) {
            if (submit) submit.disabled = id === 'profile-form' && !this.profileChanged();
            this.syncManagePickerButtons();
          }
        }
      });
    };
    save('profile-form', async () => {
      const name = $('profile-name').value.trim();
      if (!name) throw Error('Enter a nickname.');
      const bio = $('profile-bio').value.trim();
      const file = $('profile-image').files[0];
      const rgba = file ? await encodePicture(file) : this.avatar;
      const patch = { display_name: name };
      if (rgba !== undefined) patch.avatar_rgba = rgba;
      if (bio !== (this.me.bio || '')) patch.bio = bio;
      await api('set_profile', patch);
      return () => this.profileFields();
    }, 'Profile saved.');
    save('section-form', async () => {
      const row = await api('create_section', { name: $('section-name').value.trim() });
      return () => { $('section-name').value = ''; $('channel-section').value = row.section_id; };
    }, 'Section created.');
    save('channel-form', async () => {
      const file = $('channel-image').files[0];
      const icon = file ? await encodePicture(file) : this.createIcon;
      const row = await api('create_channel', {
        name: $('channel-create-name').value.trim(), kind: $('channel-kind').value,
        private: $('channel-private').checked, section_id: Number($('channel-section').value) || null,
        ...(icon && { icon_rgba: icon }),
      });
      return () => {
        this.createIconVersion++;
        this.createIcon = undefined;
        this.createIconName = '';
        $('channel-form').reset();
        this.createChannelPreview();
        $('manage-channel').value = row.channel_id;
        this.manageFields();
      };
    }, 'Channel created.');
    on('manage-channel', 'change', () => this.manageFields());
    const applyManageSection = async () => {
      const channelId = Number($('manage-channel').value);
      const sectionId = Number($('manage-section').value) || null;
      const channel = this.channels.find((c) => c.channel_id === channelId);
      if (!channel) return;
      if ((channel.section_id ?? null) === sectionId) {
        this.note('Channel moved.');
        return;
      }
      if (this.busy) return;
      this.busy = true;
      $('manage-channel').disabled = $('manage-section').disabled = true;
      this.note('Moving channel…');
      try {
        await api('set_channel_section', { channel_id: channelId, section_id: sectionId });
        if (this.life.signal.aborted) return;
        await sync();
        if (this.life.signal.aborted) return;
        this.options();
        this.note('Channel moved.');
      } catch (e) {
        if (!this.life.signal.aborted) {
          $('manage-section').value = channel.section_id || '';
          this.note(e.message.replaceAll('_', ' '));
        }
      } finally {
        this.busy = false;
        if (!this.life.signal.aborted) $('manage-channel').disabled = $('manage-section').disabled = false;
      }
    };
    on('manage-section', 'change', applyManageSection);
    on('move-form', 'submit', (event) => { event.preventDefault(); applyManageSection(); });
    on('manage-choose', 'click', () => $('manage-image').click());
    const applyManageIcon = async (file) => {
      if (!file || this.busy) return;
      const channelId = Number($('manage-channel').value);
      const channel = this.channels.find((c) => c.channel_id === channelId);
      if (!channel) return;
      this.busy = true;
      $('manage-choose').disabled = $('channel-default').disabled = $('manage-channel').disabled = true;
      this.setPickerState('manage-image-state', 'Saving icon…');
      this.note('Saving…');
      try {
        const rgba = await encodePicture(file);
        if (this.life.signal.aborted) return;
        const preview = this.badge('channel', { ...channel, icon_hash: null });
        paint(preview, rgba);
        $('manage-preview').replaceChildren(preview);
        await api('set_channel_icon', { channel_id: channelId, rgba });
        if (this.life.signal.aborted) return;
        await sync();
        if (this.life.signal.aborted) return;
        $('manage-image').value = '';
        this.options();
        this.note('Channel icon saved.');
      } catch (e) {
        if (!this.life.signal.aborted) {
          $('manage-image').value = '';
          this.manageFields(e.message.replaceAll('_', ' '));
          this.note(e.message.replaceAll('_', ' '));
        }
      } finally {
        this.busy = false;
        if (!this.life.signal.aborted) {
          $('manage-channel').disabled = false;
          this.syncManagePickerButtons();
        }
      }
    };
    on('manage-image', 'change', () => applyManageIcon($('manage-image').files[0]));
    on('icon-form', 'submit', (event) => {
      event.preventDefault();
      const file = $('manage-image').files[0];
      if (file) applyManageIcon(file);
    });
    on('channel-default', 'click', async () => {
      const channelId = Number($('manage-channel').value);
      const channel = this.channels.find((c) => c.channel_id === channelId);
      if (this.busy || !channel || !channel.icon_hash) return;
      this.busy = true;
      $('manage-choose').disabled = $('channel-default').disabled = $('manage-channel').disabled = true;
      this.setPickerState('manage-image-state', 'Restoring default…');
      this.note('Saving…');
      try {
        await api('set_channel_icon', { channel_id: channelId, rgba: '' });
        if (this.life.signal.aborted) return;
        await sync();
        if (this.life.signal.aborted) return;
        $('manage-image').value = '';
        this.options();
        this.note('Default icon restored.');
      } catch (e) {
        if (!this.life.signal.aborted) {
          this.manageFields(e.message.replaceAll('_', ' '));
          this.note(e.message.replaceAll('_', ' '));
        }
      } finally {
        this.busy = false;
        if (!this.life.signal.aborted) {
          $('manage-channel').disabled = false;
          this.syncManagePickerButtons();
        }
      }
    });
    on('role-settings', 'toggle', async () => {
      if (!$('role-settings').open || this.me.rank !== 'owner') return;
      try { await this.roles(); } catch (e) { if (!this.life.signal.aborted) this.note(e.message); }
    });
    for (const id of ['access-role', 'role-member', 'role-channel'])
      on(id, 'change', () => this.roleActions());
    save('role-form', async () => {
      const row = await api('create_role', { name: $('role-name').value.trim() });
      await this.roles();
      return () => { $('role-name').value = ''; $('access-role').value = row.role_id; this.roleActions(); };
    }, 'Role created.');
    for (const target of ['member', 'channel']) {
      save('role-' + target + '-form', async () => {
        const role = this.selectedRole();
        const id = Number($('role-' + target).value);
        const granted = role?.[target + '_ids'].includes(id);
        const op = target === 'member' ? (granted ? 'unassign_role' : 'assign_role')
          : (granted ? 'revoke_channel' : 'grant_channel');
        if (!role || !id) throw Error('Choose a role and ' + target + '.');
        await api(op, { role_id: role.role_id, [target + '_id']: id });
        await this.roles();
      }, 'Access updated.');
    }
    $('join-mode').value = this.prefs.joinMode;
    on('join-mode','change', () => {
      this.prefs.joinMode = $('join-mode').value;
      try { localStorage.setItem(prefsKey, JSON.stringify(this.prefs)); } catch {}
    });
    this.media = media;
    media.preferences = this.prefs;
    this.initDesktop();
    media.outputId = this.prefs.outputId;
    const reflectVoice = () => {
      $('prefs-transmit').value = this.prefs.transmit;
      $('prefs-gain').value = this.prefs.micGain;
      $('prefs-gain-label').textContent = 'Microphone gain · ' + this.prefs.micGain + '%';
      syncRangeFill($('prefs-gain'));
      $('prefs-echo').checked = this.prefs.echo;
      $('prefs-input').value = this.prefs.inputId;
      this.micTester?.setGain(this.prefs.micGain / 100);
    };
    media.onVoiceChange = () => {
      try { localStorage.setItem(prefsKey, JSON.stringify(this.prefs)); } catch {}
      reflectVoice();
    };
    reflectVoice();
    on('prefs-transmit', 'change', () => media.setTransmit($('prefs-transmit').value));
    on('prefs-gain', 'input', () => media.setGain(Number($('prefs-gain').value)));
    for (const [id, change] of [['prefs-input', () => media.setInput($('prefs-input').value)],
                                ['prefs-echo', () => media.setEcho($('prefs-echo').checked)]]) {
      on(id, 'change', async () => {
        this.micTester.stop();
        $('prefs-input').disabled = $('prefs-echo').disabled = true;
        try { await change(); this.note(''); }
        catch (e) { if (!this.life.signal.aborted) { reflectVoice(); this.note(e.message || 'Could not change the microphone setting.'); } }
        finally { if (!this.life.signal.aborted) $('prefs-input').disabled = $('prefs-echo').disabled = false; }
      });
    }
    for (const button of document.querySelectorAll('[data-media-page]'))
      button.addEventListener('click', () => this.mediaPage(button.dataset.mediaPage), { signal: this.life.signal });
    this.micTester = createMicTester({
      getDeviceId: () => this.media?.currentInputId?.() || '',
      getEchoCancellation: () => this.media?.currentEcho?.() || false,
      getGain: () => this.media?.currentGain?.() ?? 1,
      onStreamReady: () => this.listInputs(),
      onTestingChange: (testing) => this.media?.setExternalTesting?.(testing),
      signal: this.life.signal,
    });
    $('settings-mic-test')?.replaceChildren(this.micTester.element);
    const outputsSupported = !!HTMLMediaElement.prototype.setSinkId && !!navigator.mediaDevices?.enumerateDevices;
    $('output-field').hidden = !outputsSupported;
    $('choose-output').hidden = !outputsSupported || !navigator.mediaDevices?.selectAudioOutput;
    const chooseOutput = async (prompt) => {
      const field = $('audio-output'), choose = $('choose-output');
      field.disabled = choose.disabled = true;
      try {
        const device = prompt ? await navigator.mediaDevices.selectAudioOutput() : null;
        const id = device?.deviceId ?? field.value;
        await media.setOutput(id);
        if (this.life.signal.aborted) return;
        await this.listOutputs(device);
        this.note('Audio output updated.');
      } catch (e) {
        if (!this.life.signal.aborted) { field.value = media.outputId; this.note(e.message || 'Could not change the audio output.'); }
      } finally { if (!this.life.signal.aborted) field.disabled = choose.disabled = false; }
    };
    on('audio-output', 'change', () => chooseOutput(false));
    on('choose-output', 'click', () => chooseOutput(true));
    const volumeReadouts = {
      'voice-volume': ['voice-volume-label', 'Voice volume'],
      'game-volume': ['game-volume-label', 'Game audio volume'],
      'soundboard-volume': ['soundboard-volume-label', 'Soundboard volume'],
    };
    const updateVolumeReadout = (id, value) => {
      const entry = volumeReadouts[id];
      if (!entry) return;
      const labelEl = $(entry[0]);
      if (labelEl) labelEl.textContent = entry[1] + ' · ' + value + '%';
      syncRangeFill($(id));
    };
    for (const [id, key] of Object.entries({ 'voice-volume': 'voiceVolume', 'game-volume': 'gameVolume', 'soundboard-volume': 'soundboardVolume', 'prefs-chimes': 'chimes', 'share-fps': 'fps', 'share-bitrate': 'bitrate', 'share-resolution': 'resolution', 'share-codec': 'codec', 'share-audio': 'audio', 'share-native-gpu': 'nativeGpu' })) {
      const el = $(id);
      if (!el) continue;
      if (el.type === 'checkbox') el.checked = !!this.prefs[key];
      else el.value = String(this.prefs[key]);
      updateVolumeReadout(id, el.value);
      const applyPref = () => {
        this.prefs[key] = (el.type === 'checkbox') ? el.checked : key === 'codec' ? el.value : Number(el.value);
        try { localStorage.setItem(prefsKey, JSON.stringify(this.prefs)); } catch {}
        updateVolumeReadout(id, el.value);
        media.setVolumes(this.prefs);
      };
      on(id, 'input', applyPref);
      on(id, 'change', applyPref);
    }
    on('emoji-upload-form', 'submit', async (e) => {
      e.preventDefault();
      if (this.busy) return;
      const name = $('emoji-upload-name').value.trim();
      const file = $('emoji-upload-file').files[0];
      if (!name || !file) return;
      if (file.size > 256 * 1024) { this.note('Emoji file must be 256 KB or smaller.'); return; }
      this.busy = true;
      this.note('Uploading emoji…');
      try {
        const bytes = new Uint8Array(await file.arrayBuffer());
        let bin = '';
        for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
        await api('create_emoji', { name, content_type: file.type || 'image/png', data_b64: btoa(bin) });
        if (this.life.signal.aborted) return;
        $('emoji-upload-form').reset();
        await this.onExtrasChanged?.();
        await this.renderEmojiManager();
        this.note('Emoji :' + name + ': added.');
      } catch (err) {
        if (!this.life.signal.aborted) this.note(err.message.replaceAll('_', ' '));
      } finally { this.busy = false; }
    });
    on('soundboard-upload-form', 'submit', async (e) => {
      e.preventDefault();
      if (this.busy) return;
      const name = $('sb-upload-name').value.trim();
      const emoji = $('sb-upload-emoji').value.trim() || '🔊';
      const file = $('sb-upload-file').files[0];
      if (!name || !file) return;
      this.busy = true;
      const submit = $('sb-upload-submit');
      if (submit) submit.disabled = true;
      try {
        await uploadSoundboardClip(this.store, file, name, emoji, (msg) => {
          if (!this.life.signal.aborted) this.note(msg);
        });
        if (this.life.signal.aborted) return;
        $('soundboard-upload-form').reset();
        $('sb-upload-emoji').value = '🔊';
        await this.onExtrasChanged?.();
        await this.renderSoundboardManager();
        this.note('Soundboard clip "' + name + '" uploaded.');
      } catch (err) {
        if (!this.life.signal.aborted) this.note(err.message.replaceAll('_', ' '));
      } finally {
        this.busy = false;
        if (submit && !this.life.signal.aborted) submit.disabled = false;
      }
    });
  }

  update(channels, sections, members) {
    this.channels = channels;
    this.sections = sections;
    this.members = members;
    const own = members.find((m) => m.member_id === this.me.member_id);
    if (own) Object.assign(this.me, own);
    this.refreshScope();
    $('user-name').textContent = this.me.display_name;
    $('my-avatar').replaceChildren(this.badge('member', this.me));
  }

  badge(kind, row, name = row?.display_name || 'Member') {
    const member = kind === 'member';
    const node = document.createElement('span');
    node.className = member ? 'avatar' : 'channel-icon';
    node.setAttribute('aria-hidden', 'true');
    const id = member ? row?.member_id : row?.channel_id;
    const hash = member ? row?.avatar_hash : row?.icon_hash;
    if (member) {
      const portrait = document.createElement('img');
      portrait.alt = '';
      portrait.src = '/client/portraits.svg';
      portrait.className = 'default-portrait';
      portrait.style.objectPosition = ((Math.max(1, id || 1) - 1) % 4) * 100 / 3 + '% center';
      node.append(portrait);
    } else {
      const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
      const use = document.createElementNS(svg.namespaceURI, 'use');
      use.setAttribute('href', row.kind === 'voice' ? '#i-volume-2' : '#i-hash');
      svg.append(use); node.append(svg);
    }
    if (hash && id) {
      const key = [kind, id, hash].join('/');
      if (!this.pictures.has(key)) {
        if (this.pictures.size >= 256) this.pictures.delete(this.pictures.keys().next().value);
        const fetchPicture = this.store.host('account', member
          ? { op: 'get_member_avatar', member_id: id }
          : { op: 'get_channel_icon', channel_id: id })
          .then((r) => r.hash === hash && r.rgba)
          .catch(() => { this.pictures.delete(key); return null; });
        this.pictures.set(key, fetchPicture);
      }
      this.pictures.get(key).then((rgba) => { if (rgba && !this.life.signal.aborted) paint(node, rgba); });
    }
    return node;
  }

  note(text) { $('settings-status').textContent = text; }

  refreshScope() {
    const owner = this.me.rank === 'owner';
    const invites = owner || this.me.rank === 'moderator';
    for (const page of ['server','sections','access'])
      document.querySelector('[data-page=' + page + ']').hidden = !owner;
    $('settings-server-label').hidden = !invites;
    if (!invites) $('invite-management').replaceChildren();
    document.querySelector('[data-page=invites]').hidden = !invites;
    if ((!owner && ['server','sections','access'].includes(this.activePage)) || (!invites && this.activePage === 'invites')) this.page('profile');
  }

  setPickerState(id, text, isError = false) {
    const el = $(id);
    if (!el) return;
    el.textContent = text;
    if (isError) el.dataset.state = 'error';
    else delete el.dataset.state;
  }

  profileFields() {
    this.pictureVersion++;
    this.avatar = undefined;
    this.avatarName = '';
    $('profile-image').value = '';
    $('profile-name').value = this.me.display_name;
    if ($('profile-bio')) $('profile-bio').value = this.me.bio || '';
    this.preview();
  }

  profileChanged() {
    const name = $('profile-name').value.trim();
    const bio = $('profile-bio') ? $('profile-bio').value.trim() : (this.me.bio || '');
    return !!name && (name !== this.me.display_name || bio !== (this.me.bio || '') || !!this.avatar || (this.avatar === '' && !!this.me.avatar_hash));
  }

  preview(errorText = '') {
    $('profile-form').querySelector('button[type="submit"]').disabled = this.busy || !this.profileChanged();
    const row = { ...this.me, ...(this.avatar !== undefined && { avatar_hash: null }) };
    const badge = this.badge('member', row, $('profile-name').value || this.me.display_name);
    if (this.avatar) paint(badge, this.avatar);
    $('profile-preview').replaceChildren(badge);
    const hasCustom = !!this.avatar || (this.avatar === undefined && !!this.me.avatar_hash);
    $('profile-default').disabled = !hasCustom;
    if (errorText) {
      this.setPickerState('profile-image-state', errorText, true);
    } else if (this.avatar) {
      this.setPickerState('profile-image-state', 'Selected · ' + (this.avatarName || 'image') + ' (save to apply)');
    } else if (this.avatar === '' && this.me.avatar_hash) {
      this.setPickerState('profile-image-state', 'Default avatar (save to apply)');
    } else if (this.me.avatar_hash) {
      this.setPickerState('profile-image-state', 'Custom avatar');
    } else {
      this.setPickerState('profile-image-state', 'Using default avatar');
    }
  }

  createChannelPreview(errorText = '') {
    const kind = $('channel-kind')?.value || 'text';
    const badge = this.badge('channel', { kind, icon_hash: null });
    if (this.createIcon) paint(badge, this.createIcon);
    $('channel-preview')?.replaceChildren(badge);
    const resetBtn = $('channel-image-default');
    if (resetBtn) resetBtn.disabled = !this.createIcon;
    if (errorText) {
      this.setPickerState('channel-image-state', errorText, true);
    } else if (this.createIcon) {
      this.setPickerState('channel-image-state', 'Selected · ' + (this.createIconName || 'image'));
    } else {
      this.setPickerState('channel-image-state', 'Using default icon');
    }
  }

  options() {
    const set = (id, options) => {
      const select = $(id), previous = select.value;
      select.replaceChildren(...options);
      if (options.some((o) => o.value === previous)) select.value = previous;
    };
    for (const id of ['channel-section', 'manage-section']) set(id, [
      new Option('No section', ''), ...this.sections.map((s) => new Option(s.name, s.section_id)),
    ]);
    set('manage-channel', this.channels.map((c) => new Option(c.name, c.channel_id)));
    this.manageFields();
    if ($('role-settings').open && this.roleList) this.roleOptions();
  }

  syncManagePickerButtons() {
    const channel = this.channels.find((c) => c.channel_id === Number($('manage-channel').value));
    $('manage-choose').disabled = !channel || !!this.busy;
    $('channel-default').disabled = !channel || !channel.icon_hash || !!this.busy;
  }

  manageFields(errorText = '') {
    const channel = this.channels.find((c) => c.channel_id === Number($('manage-channel').value));
    $('manage-section').value = channel?.section_id || '';
    $('manage-image').value = '';
    $('move-form').hidden = $('icon-form').hidden = !channel;
    if (channel) {
      $('manage-preview').replaceChildren(this.badge('channel', channel));
      if (errorText) this.setPickerState('manage-image-state', errorText, true);
      else this.setPickerState('manage-image-state', channel.icon_hash ? 'Custom icon' : 'Using default icon');
    } else {
      $('manage-preview').replaceChildren();
      this.setPickerState('manage-image-state', '');
    }
    this.syncManagePickerButtons();
  }

  mediaPage(name) {
    if (name !== 'microphone') this.micTester.stop();
    for (const button of document.querySelectorAll('[data-media-page]')) {
      const active = name === button.dataset.mediaPage;
      button.setAttribute('aria-pressed',String(active));
      $(button.getAttribute('aria-controls')).hidden = !active;
    }
    document.querySelector('[data-settings=media]').scrollTop = 0;
    if (name === 'microphone') this.listInputs();
    if (name === 'playback') this.listOutputs();
  }
  async listInputs() {
    let devices = [];
    try { devices = await navigator.mediaDevices.enumerateDevices(); } catch {}
    if (this.life.signal.aborted) return;
    const options = new Map([['', 'System default']]);
    for (const d of devices) if (d.kind === 'audioinput' && d.deviceId && d.deviceId !== 'default')
      options.set(d.deviceId,d.label || 'Microphone '+options.size);
    const id = this.prefs.inputId;
    if (!options.has(id)) options.set(id,'Saved microphone (unavailable)');
    $('prefs-input').replaceChildren(...Array.from(options, ([value,label]) => new Option(label,value)));
    $('prefs-input').value = id;
  }
  async listOutputs(chosen) {
    if ($('output-field').hidden) return;
    let devices = [];
    try { devices = await navigator.mediaDevices.enumerateDevices(); } catch {}
    if (this.life.signal.aborted) return;
    const options = new Map([['', 'System default']]);
    for (const device of devices) {
      if (device.kind === 'audiooutput' && device.deviceId)
        options.set(device.deviceId, device.label || 'Output ' + options.size);
    }
    if (chosen) options.set(chosen.deviceId, chosen.label || 'Selected output');
    if (!options.has(this.media.outputId)) options.set(this.media.outputId, 'Previous output');
    const select = $('audio-output');
    select.replaceChildren(...Array.from(options, ([value, label]) => new Option(label, value)));
    select.value = this.media.outputId;
  }

  async roles() {
    const request = ++this.roleRequest;
    const { roles } = await this.store.host('account', { op: 'list_roles' });
    if (this.life.signal.aborted || this.roleRequest !== request) return;
    this.roleList = roles;
    this.roleOptions();
  }

  roleOptions() {
    const set = (id, entries) => {
      const select = $(id), previous = select.value;
      select.replaceChildren(...entries.map(([value, name]) => new Option(name, value)));
      if (entries.some(([value]) => String(value) === previous)) select.value = previous;
    };
    set('access-role', this.roleList.map((r) => [r.role_id, r.name]));
    set('role-member', (this.members || []).map((m) => [m.member_id, m.display_name]));
    set('role-channel', this.channels.filter((c) => c.private).map((c) => [c.channel_id, c.name]));
    this.roleActions();
  }

  selectedRole() {
    return this.roleList?.find((r) => r.role_id === Number($('access-role').value));
  }

  roleActions() {
    const role = this.selectedRole();
    for (const target of ['member', 'channel']) {
      const id = Number($('role-' + target).value);
      const form = $('role-' + target + '-form');
      form.hidden = !role || !id;
      const active = role?.[target + '_ids'].includes(id);
      form.querySelector('button').textContent = target === 'member'
        ? (active ? 'Remove role from member' : 'Assign role')
        : (active ? 'Revoke channel access' : 'Grant channel access');
    }
  }

  open(page) {
    $('role-settings').open = false;
    this.createIcon = undefined;
    this.createIconName = '';
    $('channel-image').value = '';
    this.options(); this.profileFields(); this.createChannelPreview(); this.page(page);
    if (!$('settings-editor').open) $('settings-editor').showModal();
      document.querySelector('.settings-pages [aria-pressed=true]')?.focus();
  }

  page(page) {
    if (['server','sections','access'].includes(page) && this.me.rank !== 'owner') return;
    if (page === 'invites' && !['owner','moderator'].includes(this.me.rank)) return;
    if (this.activePage === 'media' && page !== 'media') this.micTester?.stop();
    this.activePage = page;
    this.note('');
    for (const link of document.querySelectorAll('[data-page]')) link.setAttribute('aria-pressed', String(link.dataset.page === page));
    for (const panel of document.querySelectorAll('[data-settings]')) {
      panel.hidden = panel.dataset.settings !== page;
      if (!panel.hidden) panel.scrollTop = 0;
    }
    if (page === 'invites') renderInviteManagement($('invite-management'), this.store, this.life.signal);
    if (page === 'emojis') this.renderEmojiManager();
    if (page === 'soundboard') this.renderSoundboardManager();
    if (page === 'connection') $('connection-host').textContent = location.host;
    if (page === 'access') $('role-settings').open = true;
    if (page === 'media') this.mediaPage('microphone');
    if (page === 'desktop') this.loadDesktopState().catch((e) => this.note('Could not read desktop settings' + (e?.message ? ': ' + e.message : '.')));
  }

  // Noise for Windows (WebView2) exposes `window.__noiseDesktop`; browsers
  // never show this page.
  initDesktop() {
    const bridge = window.__noiseDesktop;
    if (!bridge) return;
    document.querySelector('[data-page=desktop]').hidden = false;
    const signal = this.life.signal;
    for (const input of document.querySelectorAll('[data-desktop-pref]')) {
      input.addEventListener('change', async () => {
        const key = input.dataset.desktopPref;
        const value = input.checked;
        input.disabled = true;
        try {
          await this.saveDesktopPrefs({ [key]: value });
        } catch (e) {
          if (signal.aborted) return;
          input.checked = !value;
          this.note('Could not save this desktop setting' + (e?.message ? ': ' + e.message : '.'));
        } finally {
          input.disabled = false;
        }
      }, { signal });
    }
    $('desktop-ptt-key').addEventListener('click', () => this.captureDesktopPttKey(), { signal });
    $('desktop-check-updates').addEventListener('click', () => this.checkDesktopUpdates(), { signal });
    // Load the saved push-to-talk setup right away so the live call honours it.
    this.loadDesktopState().catch(() => {});
  }

  applyDesktopState(state) {
    const prefs = state?.prefs && typeof state.prefs === 'object' ? { ...state, ...state.prefs } : state;
    if (!prefs || typeof prefs !== 'object') return;
    this.desktop = { ...(this.desktop || {}), ...prefs };
    $('share-native-gpu').parentElement.hidden = this.desktop.nativeShareAvailable !== true;
    for (const input of document.querySelectorAll('[data-desktop-pref]')) {
      const value = this.desktop[input.dataset.desktopPref];
      if (typeof value === 'boolean') input.checked = value;
    }
    const label = this.desktop.pttLabel || (this.desktop.pttVk ? 'Key ' + this.desktop.pttVk : 'Not set');
    const keyButton = $('desktop-ptt-key');
    if (!keyButton.dataset.capturing) keyButton.textContent = label;
    this.media?.setDesktopPtt?.(!!this.desktop.pttEnabled, this.desktop.pttLabel || '');
  }

  async loadDesktopState() {
    const bridge = window.__noiseDesktop;
    if (!bridge?.getState) return;
    this.applyDesktopState(await bridge.getState());
  }

  async saveDesktopPrefs(changes) {
    const bridge = window.__noiseDesktop;
    if (!bridge?.setPrefs) throw Error('This version of Noise for Windows cannot change settings.');
    const result = await bridge.setPrefs(changes);
    if (this.life.signal.aborted) return;
    this.applyDesktopState(result && typeof result === 'object' ? { ...changes, ...result } : changes);
  }

  async captureDesktopPttKey() {
    const bridge = window.__noiseDesktop;
    const keyButton = $('desktop-ptt-key');
    if (!bridge?.capturePttKey || keyButton.dataset.capturing) return;
    keyButton.dataset.capturing = 'true';
    keyButton.classList.add('is-capturing');
    keyButton.textContent = 'Press a key or mouse button…';
    try {
      const picked = await bridge.capturePttKey();
      if (this.life.signal.aborted) return;
      const pttVk = picked?.pttVk ?? picked?.vk;
      const pttLabel = picked?.pttLabel ?? picked?.label;
      delete keyButton.dataset.capturing;
      if (pttVk == null || !pttLabel) {
        this.applyDesktopState(this.desktop || {});
        return;
      }
      await this.saveDesktopPrefs({ pttVk, pttLabel });
      this.note('Push-to-Talk key set to ' + pttLabel + '.');
    } catch (e) {
      if (!this.life.signal.aborted) this.note('Could not set the Push-to-Talk key' + (e?.message ? ': ' + e.message : '.'));
    } finally {
      delete keyButton.dataset.capturing;
      keyButton.classList.remove('is-capturing');
      if (!this.life.signal.aborted) this.applyDesktopState(this.desktop || {});
    }
  }

  async checkDesktopUpdates() {
    const bridge = window.__noiseDesktop;
    const status = $('desktop-update-status');
    const control = $('desktop-check-updates');
    if (!bridge?.checkUpdates) return;
    control.disabled = true;
    status.replaceChildren(document.createTextNode('Checking for updates…'));
    try {
      const info = (await bridge.checkUpdates()) || {};
      if (this.life.signal.aborted) return;
      const current = info.current ?? info.currentVersion ?? info.current_version ?? this.desktop?.version ?? '';
      const latest = info.latest ?? info.latestVersion ?? info.latest_version ?? '';
      const url = info.url ?? info.downloadUrl ?? info.download_url ?? '';
      const available = info.updateAvailable ?? info.update_available ?? info.available ?? (!!latest && !!current && latest !== current);
      if (info.error) {
        status.replaceChildren(document.createTextNode('Could not check for updates: ' + info.error));
      } else if (available) {
        status.replaceChildren(document.createTextNode('Noise ' + (latest || 'update') + ' is available' + (current ? ' (you have ' + current + ')' : '') + '. '));
        if (url) {
          const link = document.createElement('a');
          link.href = url;
          link.textContent = 'Download';
          link.rel = 'noopener noreferrer';
          link.addEventListener('click', (e) => {
            e.preventDefault();
            try { Promise.resolve(bridge.openExternal?.(url)).catch(() => {}); } catch {}
          });
          status.append(link);
        }
      } else {
        status.replaceChildren(document.createTextNode('Noise is up to date' + (current ? ' (' + current + ')' : '') + '.'));
      }
    } catch (e) {
      if (!this.life.signal.aborted) status.replaceChildren(document.createTextNode('Could not check for updates' + (e?.message ? ': ' + e.message : '.')));
    } finally {
      control.disabled = false;
    }
  }

  async renderEmojiManager() {
    const list = $('emoji-manager-list');
    if (!list) return;
    const isMod = ['owner', 'moderator'].includes(this.me.rank);
    $('emoji-upload-form').hidden = !isMod;
    try {
      const { emojis = [] } = await this.store.host('account', { op: 'list_emojis' });
      if (this.life.signal.aborted) return;
      if (!emojis.length) {
        const empty = document.createElement('p');
        empty.className = 'empty';
        empty.textContent = 'No custom emojis yet.';
        list.replaceChildren(empty);
        return;
      }
      const rows = emojis.map((em) => {
        const card = document.createElement('div');
        card.className = 'manager-item';
        const label = document.createElement('span');
        label.textContent = ':' + em.name + ':';
        card.append(label);
        if (isMod) {
          const del = document.createElement('button');
          del.type = 'button';
          del.className = 'chrome-btn';
          del.textContent = 'Delete';
          del.onclick = async () => {
            try {
              await this.store.host('account', { op: 'delete_emoji', emoji_id: em.emoji_id });
              await this.onExtrasChanged?.();
              await this.renderEmojiManager();
            } catch (e) { this.note(e.message.replaceAll('_', ' ')); }
          };
          card.append(del);
        }
        return card;
      });
      list.replaceChildren(...rows);
    } catch {}
  }

  async renderSoundboardManager() {
    const list = $('soundboard-manager-list');
    if (!list) return;
    const isMod = ['owner', 'moderator'].includes(this.me.rank);
    try {
      const { clips = [] } = await this.store.host('account', { op: 'list_soundboard' });
      if (this.life.signal.aborted) return;
      if (!clips.length) {
        const empty = document.createElement('p');
        empty.className = 'empty';
        empty.textContent = 'No soundboard clips yet. Upload one above!';
        list.replaceChildren(empty);
        return;
      }
      const rows = clips.map((clip) => {
        const card = document.createElement('div');
        card.className = 'manager-item';
        const info = document.createElement('span');
        info.textContent = `${clip.emoji || '🔊'} ${clip.name} · ${formatDuration(clip.duration_ms)}`;
        card.append(info);
        if (isMod || clip.uploaded_by === this.me.member_id) {
          const del = document.createElement('button');
          del.type = 'button';
          del.className = 'chrome-btn';
          del.textContent = 'Delete';
          del.onclick = async () => {
            try {
              await this.store.host('account', { op: 'delete_soundboard_clip', clip_id: clip.clip_id });
              await this.onExtrasChanged?.();
              await this.renderSoundboardManager();
            } catch (e) { this.note(e.message.replaceAll('_', ' ')); }
          };
          card.append(del);
        }
        return card;
      });
      list.replaceChildren(...rows);
    } catch {}
  }

  close() {
    this.micTester?.stop();
    this.life.abort();
    this.pictures.clear();
    if ($('settings-editor').open) $('settings-editor').close();
    for (const form of $('settings-editor').querySelectorAll('form')) {
      form.reset();
      const submit = form.querySelector('button[type="submit"]');
      if (submit) submit.disabled = false;
    }
  }
}
