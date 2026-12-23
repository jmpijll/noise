import { knownDefaultInput } from './device-profiles.mjs';

const concrete = d => d.deviceId && !['default', 'communications'].includes(d.deviceId);
const sameDevice = (a, b) => !!a && !!b && a.kind === b.kind && a.deviceId === b.deviceId &&
  a.groupId === b.groupId && a.label === b.label;
const working = track => track?.readyState === 'live' && track.enabled && !track.muted;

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

export function macVoiceState(media, call) {
  const deafened = !!media.deafened, listening = !!call.listening;
  const restricted = !!media.serverMuted?.() || !!media.rooms.get(call.channel)?.serverMuted?.includes(media.memberId);
  const canToggle = !deafened && !restricted && !call.activation && !media.privateTester && !call.busy;
  const muted = !!(call.muted || listening || deafened || restricted || call.activation || media.privateTester);
  const mic = call.stream?.getAudioTracks()[0];
  const live = !muted && !media.networkOffline && !media.hostDown && !['retry', 'failed', 'connecting'].includes(call.net)
    && !!call.publisherUp && working(mic) && working(call.sendTrack) && call.transmit?.state === 'running';
  const speaking = live && media.speakingMembers.has(media.memberId);
  const status = deafened ? 'Deafened' : restricted ? 'Muted by a moderator' : listening ? 'Listen only'
    : muted ? 'Muted' : speaking ? 'Speaking' : live ? 'Mic on' : media.isPtt(call) && !call.pressed
      ? 'Push to talk' : 'Mic unavailable';
  const activating = listening && !!call.activation && !restricted && !deafened && !media.privateTester;
  return { muted, deafened, listening, speaking, live, status, canToggle, activating };
}

// Scope commands to the exact menu that offered them. Never interpret a plain
// selection made while muted as "Switch live" when the command reaches JS.
export function installMacCall(media, { valid, remoteVoice, verifyVoice }) {
  const bridge = globalThis.window?.noiseMac;
  if (!bridge?.request) return;
  const { signal } = media.life;
  const active = () => !signal.aborted && valid();
  const devices = navigator.mediaDevices;
  let list = [], systemOutput = '', generation = 0, menu, sent, previousCall, previousStream;
  let sleep, offer;
  const outputName = () => list.find(d => d.kind === 'audiooutput' && d.deviceId === (media.outputId || 'default'))?.label ||
    (media.outputId ? '' : systemOutput);

  function report() {
    const call = active() && media.call?.connected ? media.call : null;
    let state = { connected:false };
    if (call) {
      const voice = macVoiceState(media, call);
      const mic = call.stream?.getAudioTracks()[0];
      const input = mic?.getSettings()?.deviceId || media.currentInputId() || knownDefaultInput(list)?.deviceId || '';
      const output = media.outputId || '';
      const inputs = list.filter(d => d.kind === 'audioinput' && concrete(d) && d.label);
      const outputs = media.canRouteOutput() ? list.filter(d => d.kind === 'audiooutput' && concrete(d) && d.label) : [];
      const systemLabel = outputs.length && systemOutput ? 'System default · ' + systemOutput : systemOutput || 'System default';
      outputs.unshift({ kind:'audiooutput', deviceId:'', label:systemLabel });
      if (!input) inputs.unshift({ kind:'audioinput', deviceId:'', label:mic?.label || 'System default' });
      const signature = JSON.stringify([voice.live, voice.muted, voice.deafened, voice.listening, voice.canToggle,
        input, output, media.outputPaused, call.publishGen, call.mode, call.pressed,
        ...[...inputs,...outputs].map(d => [d.deviceId,d.groupId,d.label])]);
      if (call !== previousCall || call.stream !== previousStream || menu?.signature !== signature) {
        const key = crypto.randomUUID();
        const rows = (items, type) => items.map((device,i) => ({ id:key + type + i, name:device.label, device }));
        menu = { signature, inputs:rows(inputs,'i'), outputs:rows(outputs,'o'), live:voice.live };
      }
      const current = (items, id) => items.find(d => d.device.deviceId === id)?.id || '';
      const item = ({id,name}) => ({id,name});
      state = { connected:true, channel:call.channel, room:media.rooms.get(call.channel)?.name || call.name, ...voice,
        input:current(menu.inputs,input), output:media.outputPaused ? '' : current(menu.outputs,output),
        inputs:menu.inputs.map(item), outputs:menu.outputs.map(item) };
    } else menu = null;
    const changed = previousCall !== call || previousStream !== call?.stream;
    previousCall = call;
    previousStream = call?.stream;
    const value = JSON.stringify(state);
    if (value !== sent) {
      sent = value;
      bridge.request('callState',state).catch(() => { if (sent === value) sent = null; });
    }
    if (changed && call) void refresh();
    if (offer) {
      if (media.call || !active() || remoteVoice() || !media.rooms.has(offer.channel)) dismiss();
      else showOffer();
    }
  }

  async function refresh() {
    const gen = ++generation;
    const [available, name] = await Promise.all([
      devices?.enumerateDevices().catch(() => []), bridge.request('outputName').catch(() => ''),
    ]);
    if (gen !== generation || !active()) return false;
    list = available || [];
    systemOutput = typeof name === 'string' ? name : '';
    report();
    return true;
  }

  async function choose(call, action, id) {
    report();
    const original = menu;
    const mic = action === 'select-input';
    const target = (mic ? menu?.inputs : menu?.outputs)?.find(row => row.id === id)?.device;
    if (!target || (!mic && !media.canRouteOutput()) || (mic && (!target.deviceId ||
        call.stream?.getAudioTracks()[0]?.getSettings().deviceId === target.deviceId))) return;
    const source = mic && original.live && call.stream?.getAudioTracks()[0]?.getSettings();
    const unchanged = () => {
      report();
      return active() && !sleep && original === menu && media.call === call && !call.busy && !call.activation;
    };
    const present = async () => {
      if (!unchanged()) return false;
      const latest = await devices.enumerateDevices();
      if (source?.deviceId && !latest.some(d => d.kind === 'audioinput' && d.deviceId === source.deviceId &&
          (!source.groupId || d.groupId === source.groupId))) return false;
      return (!target.deviceId || latest.some(d => sameDevice(d,target))) && unchanged();
    };
    if (!await present()) return refresh();
    if (!mic) return media.setOutput(target.deviceId);
    if (original.live) {
      // Some WebKit releases don't implement the microphone permission
      // query. There the working track and exact getUserMedia request gate it.
      const permission = await navigator.permissions?.query({name:'microphone'}).catch(() => null);
      if ((permission && permission.state !== 'granted') || !unchanged()) return;
      await media.setInput(target.deviceId, async track => {
        if (!working(track) || track.getSettings().deviceId !== target.deviceId || !await present()) return false;
        return (!permission || permission.state === 'granted') && unchanged();
      });
    } else if (unchanged()) await media.setInput(target.deviceId);
    report();
  }

  function dismiss() {
    offer = null;
    media.clearDeviceNotice('wake');
  }

  function showOffer() {
    const saved = offer;
    if (!saved || !active() || media.call || remoteVoice() || media.pendingMove) return;
    const room = media.rooms.get(saved.channel);
    if (!room || room.unavailable || media.joinBlocked?.(saved.channel, {accessOnly:true})) return dismiss();
    const route = outputName();
    const available = route && !media.outputPaused;
    const message = available ? 'Output · ' + route + '. Your microphone stays off until you turn it on.'
      : 'Playback paused. Choose an output before rejoining.';
    const signature = JSON.stringify([room.name,media.outputId,media.outputGen,message]);
    if (saved.signature === signature) return;
    saved.signature = signature;
    saved.name = room.name;
    media.deviceNotice('wake', 'Call ended during sleep · ' + room.name, message, [
      ['Dismiss', dismiss],
      available ? ['Rejoin muted', () => rejoin(saved, signature)] : ['Choose output', () => media.chooseDevice(true)],
    ], true);
  }

  async function rejoin(saved, signature) {
    const current = () => active() && saved && offer === saved && saved.signature === signature && !sleep &&
      !media.networkOffline && !media.store.offlineView && !media.call && !remoteVoice() && !media.pendingMove &&
      !media.outputPaused && !media.joinBlocked?.(saved.channel);
    if (!signature || !current()) return;
    const [who, directory, access] = await Promise.all(['whoami','list_channels','my_permissions']
      .map(op => media.store.host('account', { op })));
    if (!current()) return;
    const channel = directory.channels.find(c => c.channel_id === saved.channel && c.kind === 'voice' && c.accessible);
    const rights = access.channels?.[saved.channel];
    if (who.member_id !== saved.member || !channel || channel.name !== saved.name ||
        !(access.is_owner || access.server?.includes('administrator') ||
          rights?.includes('view_channels') && rights.includes('connect_voice'))) return dismiss();
    if (!await refresh() || !current() || !outputName() || media.rooms.get(saved.channel)?.name !== saved.name) return;
    if (media.outputId) {
      try { await document.createElement('audio').setSinkId(media.outputId); }
      catch {
        if (current()) media.profiles?.lost();
        return;
      }
      if (!current()) return;
    }
    dismiss();
    // The usual "muted" join still opens a capture track. Use receive-only
    // until the user explicitly activates the microphone (including PTT).
    media.premuted = true;
    await media.confirmJoin(saved.channel,'listen');
  }

  async function wake() {
    const saved = sleep;
    if (!saved || !active()) return;
    const verified = await verifyVoice();
    if (sleep !== saved || !active()) return;
    if (media.call === saved.call && (verified !== 'ok' || !saved.call.connected ||
        ['failed','retry'].includes(saved.call.net) || (!saved.call.listening && !saved.call.publisherUp))) {
      media.endCall({quiet:true,preserveInterrupted:true});
    }
    if (sleep !== saved) return;
    sleep = null;
    if (media.call || remoteVoice() || media.pendingMove) return;
    offer = { channel:saved.call.channel, member:media.memberId };
    await refresh();
  }

  async function handle({type,action,id}) {
    if (!active()) return;
    const call = media.call;
    if (type === 'sleep') {
      if (call?.connected) sleep = { call };
      dismiss();
      menu = null;
      return;
    }
    if (type === 'wake') return wake();
    if (type !== 'action') return;
    if (action === 'devices') return media.openPreferences?.();
    if (action === 'rejoin-muted') return rejoin(offer, offer?.signature);
    if (!call?.connected || sleep) return;
    if (action === 'toggle-mute' && macVoiceState(media,call).canToggle) return media.toggleSelfMute();
    if (action === 'toggle-deafen') return media.toggleDeafen();
    if (action === 'leave-call') return media.endCall();
    if (action === 'share') return media.screenShare?.activate(call.channel,call.dockShare);
    if (action === 'select-input' || action === 'select-output') return choose(call,action,id);
  }

  function reset() {
    sleep = null;
    dismiss();
    report();
  }
  media.macCall = {
    report, reset,
    sleeping: call => !!sleep && sleep.call === call,
    ended(call, interrupted) { if (sleep?.call === call && !interrupted) sleep = null; },
    hint: (items, input, output) => bluetoothHint(items,input,output,systemOutput),
  };
  window.addEventListener('noise-mac', ({detail}) => handle(detail || {}).catch(() => {
    if (active()) media.micFeedback('Check your call and audio devices in Noise.');
  }), { signal });
  devices?.addEventListener('devicechange', refresh, {signal});
  media.profiles?.subscribe(report);
  signal.addEventListener('abort', reset, {once:true});
  report();
  void refresh();
}
