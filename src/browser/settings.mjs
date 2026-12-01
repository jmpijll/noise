const $ = (id) => document.getElementById(id);
const defaults = { voiceVolume: 100, gameVolume: 100, fps: 120, bitrate: 0, audio: true };
const prefsKey = 'noise.web.media.v1';

function loadPrefs() {
  let prefs;
  try { prefs = JSON.parse(localStorage.getItem(prefsKey)); } catch {}
  const result = { ...defaults };
  for (const key of ['voiceVolume', 'gameVolume']) {
    if (Number.isInteger(prefs?.[key]) && prefs[key] >= 0 && prefs[key] <= 100) result[key] = prefs[key];
  }
  if ([30, 60, 120].includes(prefs?.fps)) result.fps = prefs.fps;
  if ([0, 5, 10, 25, 50, 100].includes(prefs?.bitrate)) result.bitrate = prefs.bitrate;
  if (typeof prefs?.audio === 'boolean') result.audio = prefs.audio;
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
    const owner = me.rank === 'owner';
    $('open-admin').hidden = $('new-channel').hidden = document.querySelector('[data-page="server"]').hidden = !owner;
    on('open-settings', 'click', () => this.open('profile'));
    on('open-admin', 'click', () => this.open('server'));
    on('new-channel', 'click', () => { this.open('server'); $('channel-create-name').focus(); });
    on('settings-close', 'click', () => $('settings-editor').close());
    on('settings-editor', 'close', () => { $('profile-image').value = ''; this.pictureVersion++; });
    for (const link of document.querySelectorAll('[data-page]'))
      link.addEventListener('click', () => this.page(link.dataset.page), { signal: this.life.signal });
    this.pictureVersion = 0;
    this.roleRequest = 0;
    on('profile-image', 'change', async () => {
      const version = ++this.pictureVersion;
      this.avatar = undefined;
      try {
        const rgba = await encodePicture($('profile-image').files[0]);
        if (this.pictureVersion !== version || this.life.signal.aborted) return;
        this.avatar = rgba;
        this.preview();
      } catch (e) {
        if (this.pictureVersion !== version || this.life.signal.aborted) return;
        $('profile-image').value = '';
        this.note(e.message);
      }
    });
    on('profile-default', 'click', () => {
      this.pictureVersion++;
      $('profile-image').value = '';
      this.avatar = '';
      this.preview();
    });
    on('profile-name', 'input', () => this.preview());
    const api = (op, fields) => store.host('account', { op, ...fields });
    const save = (id, run, message) => {
      on(id, 'submit', async (event) => {
        event.preventDefault();
        if (this.busy) return;
        this.busy = true;
        const submit = $(id).querySelector('button[type="submit"]');
        submit.disabled = true;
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
        finally { this.busy = false; if (!this.life.signal.aborted) submit.disabled = false; }
      });
    };
    save('profile-form', async () => {
      const name = $('profile-name').value.trim();
      if (!name) throw Error('Enter a nickname.');
      const file = $('profile-image').files[0];
      const rgba = file ? await encodePicture(file) : this.avatar;
      await api('set_profile', { display_name: name, ...(rgba !== undefined && { avatar_rgba: rgba }) });
      return () => this.profileFields();
    }, 'Profile saved.');
    save('section-form', async () => {
      const row = await api('create_section', { name: $('section-name').value.trim() });
      return () => { $('section-name').value = ''; $('channel-section').value = row.section_id; };
    }, 'Section created.');
    save('channel-form', async () => {
      const icon = await encodePicture($('channel-image').files[0]);
      const row = await api('create_channel', {
        name: $('channel-create-name').value.trim(), kind: $('channel-kind').value,
        private: $('channel-private').checked, section_id: Number($('channel-section').value) || null,
        ...(icon && { icon_rgba: icon }),
      });
      return () => { $('channel-form').reset(); $('manage-channel').value = row.channel_id; this.manageFields(); };
    }, 'Channel created.');
    on('manage-channel', 'change', () => this.manageFields());
    save('move-form', async () => {
      await api('set_channel_section', {
        channel_id: Number($('manage-channel').value),
        section_id: Number($('manage-section').value) || null,
      });
    }, 'Channel moved.');
    save('icon-form', async () => {
      await api('set_channel_icon', { channel_id: Number($('manage-channel').value), rgba: await encodePicture($('manage-image').files[0]) });
      return () => { $('manage-image').value = ''; };
    }, 'Channel icon saved.');
    on('channel-default', 'click', async () => {
      if (this.busy) return;
      this.busy = true;
      try {
        await api('set_channel_icon', { channel_id: Number($('manage-channel').value), rgba: '' });
        await sync();
        if (!this.life.signal.aborted) { $('manage-image').value = ''; this.note('Default icon restored.'); }
      } catch (e) { if (!this.life.signal.aborted) this.note(e.message); }
      finally { this.busy = false; }
    });
    on('role-settings', 'toggle', async () => {
      if (!$('role-settings').open || !owner) return;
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
    on('settings-theme', 'change', () => {
      $('shell-theme').value = $('settings-theme').value;
      $('shell-theme').dispatchEvent(new Event('change'));
      this.themes();
    });
    on('settings-create-theme', 'click', () => $('new-theme').click());
    on('settings-edit-theme', 'click', () => $('edit-theme').click());
    on('theme-editor', 'close', () => this.themes());
    this.media = media;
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
    for (const [id, key] of Object.entries({ 'voice-volume': 'voiceVolume', 'game-volume': 'gameVolume', 'share-fps': 'fps', 'share-bitrate': 'bitrate', 'share-audio': 'audio' })) {
      const el = $(id);
      if (key === 'audio') el.checked = this.prefs.audio;
      else el.value = this.prefs[key];
      on(id, 'input', () => {
        this.prefs[key] = key === 'audio' ? el.checked : Number(el.value);
        try { localStorage.setItem(prefsKey, JSON.stringify(this.prefs)); } catch {}
        media.setVolumes(this.prefs);
      });
    }
  }

  update(channels, sections, members) {
    this.channels = channels;
    this.sections = sections;
    this.members = members;
    const own = members.find((m) => m.member_id === this.me.member_id);
    if (own) Object.assign(this.me, own);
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
      node.textContent = Array.from(name.trim())[0]?.toLocaleUpperCase() || '•';
      node.dataset.tint = String((id || 0) % 5);
    } else {
      const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
      const use = document.createElementNS(svg.namespaceURI, 'use');
      use.setAttribute('href', row.kind === 'voice' ? '#i-headphones' : '#i-hash');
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

  themes() {
    const selector = $('shell-theme');
    $('settings-theme').replaceChildren(...Array.from(selector.children, (el) => el.cloneNode(true)));
    $('settings-theme').value = selector.value;
    $('settings-edit-theme').hidden = $('edit-theme').hidden;
  }

  profileFields() {
    this.pictureVersion++;
    this.avatar = undefined;
    $('profile-image').value = '';
    $('profile-name').value = this.me.display_name;
    this.preview();
  }

  preview() {
    const row = { ...this.me, ...(this.avatar !== undefined && { avatar_hash: null }) };
    const badge = this.badge('member', row, $('profile-name').value || this.me.display_name);
    if (this.avatar) paint(badge, this.avatar);
    $('profile-preview').replaceChildren(badge);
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

  manageFields() {
    const channel = this.channels.find((c) => c.channel_id === Number($('manage-channel').value));
    $('manage-section').value = channel?.section_id || '';
    $('manage-image').value = '';
    $('move-form').hidden = $('icon-form').hidden = !channel;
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
    this.options(); this.profileFields(); this.page(page);
    if (!$('settings-editor').open) $('settings-editor').showModal();
  }

  page(page) {
    if (page === 'server' && this.me.rank !== 'owner') return;
    this.note('');
    for (const link of document.querySelectorAll('[data-page]')) link.setAttribute('aria-pressed', String(link.dataset.page === page));
    for (const panel of document.querySelectorAll('[data-settings]')) panel.hidden = panel.dataset.settings !== page;
    if (page === 'appearance') this.themes();
    if (page === 'media') this.listOutputs();
  }

  close() {
    this.life.abort();
    this.pictures.clear();
    if ($('settings-editor').open) $('settings-editor').close();
    for (const form of $('settings-editor').querySelectorAll('form')) {
      form.reset();
      form.querySelector('button[type="submit"]').disabled = false;
    }
  }
}
