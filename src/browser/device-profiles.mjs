// Local, origin-scoped audio choices. A label is display text, never an identity.
// Restoring preferences must never take the capture path (including setInput).
const key = 'noise.web.headsets.v1';
const named = id => typeof id === 'string' && id.length > 0 && id.length <= 512 && !['default','communications'].includes(id);
const input = d => d.kind === 'audioinput' && named(d.deviceId);
const output = d => d.kind === 'audiooutput' && named(d.deviceId);
const fields = ['ns', 'echo', 'agc'];
const snapshot = prefs => ({
  inputId: named(prefs.inputId) ? prefs.inputId : '', ns: prefs.ns ?? 'standard', echo: !!prefs.echo, agc: prefs.agc !== false,
});
const valid = r => r && named(r.id) && typeof r.label === 'string' && r.label.trim() && r.label.length <= 512 &&
  typeof r.enabled === 'boolean' && (r.inputId === '' || named(r.inputId)) && ['off','standard','strong'].includes(r.ns) &&
  typeof r.echo === 'boolean' && typeof r.agc === 'boolean';

export function knownDefaultInput(devices) {
  const aliases = devices.filter(d => d.kind === 'audioinput' && d.deviceId === 'default');
  // With no default alias the browser lists the default capture device first.
  const matches = aliases.length ? devices.filter(d => input(d) && d.groupId && d.groupId === aliases[0].groupId)
    : devices.filter(d => d.kind === 'audioinput' && d.deviceId !== 'communications').slice(0, 1);
  return matches.length === 1 && input(matches[0]) && matches[0].label?.trim() ? matches[0] : null;
}

// W182: a Bluetooth headset plays worse while its own microphone is open.
export function bluetoothHint(devices, inputId, outputId, systemOutput = '') {
  const input = inputId ? devices.find(d => d.kind === 'audioinput' && d.deviceId === inputId)
    : knownDefaultInput(devices);
  const output = devices.find(d => d.kind === 'audiooutput' && d.deviceId === (outputId || 'default'));
  const label = output?.label || (!outputId && systemOutput);
  if (!input?.label || !/\b(bluetooth|airpods|hands.free|hfp)\b/i.test(input.label + ' ' + (label || ''))) return '';
  const headset = s => s.replace(/^Default - |\b(microphone|mic|headphones|output|input)\b/gi, '').trim().toLowerCase();
  if (!(input.groupId && input.groupId === output?.groupId) &&
      !(label && headset(input.label) && headset(input.label) === headset(label))) return '';
  return 'Using this Bluetooth microphone may lower headphone sound quality. Choose another microphone to keep playback quality.';
}

export class DeviceProfiles {
  constructor(media, devices = navigator.mediaDevices, storage = () => localStorage) {
    this.media = media;
    this.devices = devices;
    this.storage = storage;
    this.listeners = new Set();
    this.generation = 0;
    this.rows = [];
    this.read();
  }

  read() {
    try {
      const data = JSON.parse(this.storage().getItem(key) || '{}');
      this.rows = Array.isArray(data?.rows) ? data.rows.filter(valid).slice(0, 64) : [];
      this.speakers = named(data?.speakers) ? data.speakers : '';
    } catch { this.rows = []; this.speakers = ''; }
  }

  start() {
    const { signal } = this.media.life;
    const refresh = () => this.refresh().catch(() => {});
    this.devices?.addEventListener?.('devicechange', refresh, {signal});
    document.addEventListener('visibilitychange', () => { if (!document.hidden) refresh(); }, {signal});
    window.addEventListener('storage', e => {
      if (e.key === key || e.key === null) { this.read(); this.emit(); }
    }, {signal});
    signal.addEventListener('abort', () => { this.listeners.clear(); this.generation++; }, {once:true});
    refresh();
  }

  subscribe(listener) { this.listeners.add(listener); return () => this.listeners.delete(listener); }
  emit() { for (const listener of this.listeners) listener(); }
  list() { return this.rows.map(r => ({...r, connected: !!this.outputs?.has(r.id)})); }
  get(id) { return this.rows.find(r => r.id === id); }
  save(rows, speakers = this.speakers) {
    if (rows.length > 64 || !rows.every(valid)) throw new Error('Check the headset and saved devices.');
    this.storage().setItem(key, JSON.stringify({rows, speakers}));
    this.rows = rows;
    this.speakers = speakers;
    this.emit();
  }

  enable(id, label, enabled) {
    if (id !== this.media.outputId || !named(id)) throw new Error('Select this speaker first.');
    const saved = this.get(id) || snapshot(this.media.preferences);
    this.save([...this.rows.filter(r => r.id !== id), {...saved, id, label, enabled}]);
  }

  forget(id) {
    const old = this.get(id);
    this.save(this.rows.filter(r => r.id !== id));
    return () => { if (old && !this.get(id)) this.save([...this.rows, old]); };
  }

  async relink(oldId, id, label) {
    const old = this.get(oldId);
    if (!old || this.get(id) || this.media.outputId !== id || this.outputs?.has(oldId)) throw new Error('Check the selected headset.');
    const replacement = {...old, id, label};
    const swap = (from, to) => {
      if (this.get(from.id) !== from || this.get(to.id)) throw new Error('The saved setup changed.');
      this.save(this.rows.map(r => r === from ? to : r));
    };
    swap(old, replacement);
    const previous = snapshot(this.media.preferences);
    try { await this.media.applySetup(replacement); }
    catch (error) { swap(replacement, old); throw error; }
    return async () => {
      swap(replacement, old);
      if (this.media.outputId === id) await this.media.applySetup(previous);
    };
  }

  edited(id, field, value, previous) {
    const old = this.get(id);
    if (!old || id !== this.media.outputId || ![...fields,'inputId'].includes(field)) return;
    const updated = {...old, [field]:value};
    this.save(this.rows.map(r => r === old ? updated : r));
    if (field === 'inputId') return;
    const undo = async () => {
      const now = this.get(id);
      if (!now || now[field] !== value) return;
      this.save(this.rows.map(r => r === now ? {...r, [field]:old[field]} : r));
      if (this.media.outputId === id && this.media.preferences[field] === value)
        await this.media.applyMicPreference(field, previous, false);
    };
    if (!this.media.onProfileSaved?.(old.label, undo))
      this.media.deviceNotice('saved', old.label, 'Mic settings saved.', [['Undo', undo]]);
  }

  routed(previous, remember) {
    const m = this.media;
    if (remember) {
      const speaker = [m.outputId, previous].map(id => this.outputs?.get(id))
        .find(d => d && /\bspeakers?\b/i.test(d.label) && !this.get(d.deviceId));
      if (speaker && speaker.deviceId !== this.speakers) {
        try { this.save(this.rows, speaker.deviceId); } catch { /* Playback is independent of storage. */ }
      }
    }
    m.clearDeviceNotice('output');
    m.clearDeviceNotice('setup');
    this.emit();
  }

  lost() {
    const m = this.media;
    if (m.outputPaused && m.deviceNotices?.has('output') && this.lostSpeaker === this.outputs?.get(this.speakers)?.label) return;
    m.pauseOutput();
    const speaker = this.outputs?.get(this.speakers);
    this.lostSpeaker = speaker?.label;
    const actions = [];
    if (speaker?.label && speaker.deviceId !== m.outputId) actions.push(['Use ' + speaker.label, async () => {
      const gen = m.outputGen;
      const available = await this.devices.enumerateDevices();
      if (m.life.signal.aborted || gen !== m.outputGen || !m.outputPaused) return;
      if (!available.some(d => output(d) && d.deviceId === speaker.deviceId)) return this.refresh();
      await m.setOutput(speaker.deviceId);
    }]);
    if (!m.outputId) actions.push(['Use system default', () => m.setOutput('')]);
    actions.push(['Choose speaker', () => m.chooseDevice(true)]);
    m.deviceNotice('output', 'Sound paused', 'Speaker disconnected. Choose where to listen.', actions, true);
  }

  async refresh() {
    const token = ++this.generation;
    const m = this.media;
    const devices = await this.devices.enumerateDevices();
    if (token !== this.generation || m.life.signal.aborted) return;
    const before = this.outputs;
    this.outputs = new Map(devices.filter(output).map(d => [d.deviceId,d]));
    this.inputs = new Set(devices.filter(input).map(d => d.deviceId));
    if (m.call?.micIssue === 'unplug') m.call.recoveryInput?.();
    this.emit();
    if (!m.canRouteOutput() || !named(m.outputId) && !this.rows.length) return;
    if (named(m.outputId) && !this.outputs.has(m.outputId) && (before?.has(m.outputId) || m.call || m.game)) this.lost();
    if (!before) return;
    if (before.has(m.outputId) && !this.outputs.has(m.outputId)) m.clearDeviceNotice('setup');
    const returning = this.rows.find(r => r.enabled && this.outputs.has(r.id) && !before.has(r.id));
    if (!returning || m.outputId === returning.id && !m.outputPaused) return;
    const gen = m.outputGen;
    const restore = async () => {
      if (m.life.signal.aborted || gen !== m.outputGen || !this.get(returning.id)?.enabled || !this.outputs.has(returning.id)) return;
      await this.restore(this.get(returning.id));
    };
    if (!m.outputPaused && (this.get(m.outputId)?.enabled || m.call?.joinOutputId != null)) {
      m.deviceNotice('setup', returning.label + ' connected', 'Keep listening here or switch outputs.',
        [['Switch to ' + returning.label, restore], ['Stay', () => {}]]);
    } else {
      try { await restore(); }
      catch { m.deviceNotice('setup', 'Couldn’t restore ' + returning.label, 'Check your audio settings.', [['Choose speaker', () => m.chooseDevice(true)]]); }
    }
  }

  async restore(row) {
    const m = this.media;
    const previous = {id:m.outputId, paused:!!m.outputPaused, ...snapshot(m.preferences)};
    const transient = m.call?.joinOutputId != null;
    const routed = await m.setOutput(row.id, {remember:!transient});
    if (routed === false || m.life.signal.aborted || m.outputId !== row.id) return;
    const gen = m.outputGen;
    if (transient && m.call) m.call.joinOutputId = row.id;
    const current = () => !m.life.signal.aborted && gen === m.outputGen && m.outputId === row.id;
    const undo = async () => {
      if (!current()) return;
      if (previous.paused || named(previous.id) && !this.outputs.has(previous.id)) {
        m.outputId = previous.id;
        if (!transient) m.rememberVoice('outputId', previous.id);
        this.lost();
      } else if (await m.setOutput(previous.id, {remember:!transient}) === false) return;
      if (transient && m.call) m.call.joinOutputId = previous.id;
      await m.applySetup(previous);
    };
    try { await m.applySetup(row); }
    catch (error) { await undo(); throw error; }
    if (!current()) return;
    const missing = row.inputId && !this.inputs.has(row.inputId);
    const actions = [['Undo', undo]];
    if (missing) actions.push(['Choose input', () => m.chooseDevice(false)]);
    const mic = m.call?.stream ? 'Current mic unchanged.' : 'Mic stays off.';
    m.deviceNotice('setup', row.label + ' restored', (missing ? 'Saved mic unavailable. ' : '') + mic, actions);
  }
}
