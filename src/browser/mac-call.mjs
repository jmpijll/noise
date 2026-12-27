import { knownDefaultInput } from './device-profiles.mjs';
import { installCallSleep } from './call-sleep.mjs';

const concrete = d => d.deviceId && !['default', 'communications'].includes(d.deviceId);
const sameDevice = (a, b) => !!a && !!b && a.kind === b.kind && a.deviceId === b.deviceId &&
  a.groupId === b.groupId && a.label === b.label;
const working = track => track?.readyState === 'live' && track.enabled && !track.muted;

export function macVoiceState(media, call) {
  const deafened = !!media.deafened, listening = !!call.listening;
  const restricted = !!media.serverMuted?.() || !!media.rooms.get(call.channel)?.serverMuted?.includes(media.memberId);
  const canToggle = !(deafened && listening) && !restricted && !call.activation && !media.privateTester && !call.busy;
  const muted = !!(call.muted || listening || deafened || restricted || call.activation || media.privateTester);
  const mic = call.stream?.getAudioTracks()[0];
  const live = !muted && !media.networkOffline && !media.hostDown && !['retry', 'failed', 'connecting'].includes(call.net)
    && !!call.publisherUp && working(mic) && working(call.sendTrack) && call.transmit?.state === 'running';
  const speaking = live && media.speakingMembers.has(media.memberId);
  const status = deafened ? 'Deafened' : restricted ? 'Muted by a moderator' : listening ? 'Listening only'
    : muted ? 'Muted' : speaking ? 'Speaking' : live ? 'Mic on' : media.isPtt(call) && !call.pressed
      ? 'Push-to-talk' : 'Mic unavailable';
  const activating = listening && !!call.activation && !restricted && !deafened && !media.privateTester;
  return { muted, deafened, listening, speaking, live, status, canToggle, activating };
}

// A native hold belongs to one connected PTT call. The page key and the
// pointer have their own lifetime (call.pressed). Never acquire a track here.
function macTalk(media, active) {
  let target, suspended = false;
  const connected = call => active() && !suspended && call?.connected && call === media.call &&
    media.isPtt(call) && !media.hostDown && !media.networkOffline && !['connecting','retry','failed'].includes(call.net);
  const allowed = call => connected(call) && !call.busy && !call.activation && !media.privateTester &&
    !call.listening && !call.muted && !media.deafened && !media.serverMuted?.() &&
    !media.rooms.get(call.channel)?.serverMuted?.includes(media.memberId) &&
    call.publisherUp && call.sendTrack?.readyState === 'live' && call.stream?.getAudioTracks()[0]?.readyState === 'live';
  function stop(t) {
    if (!t?.until) return;
    clearTimeout(t.timer);
    t.until = 0;
    media.applyTransmit(t.call);
  }
  function clear() {
    const old = target;
    target = null;
    if (!old) return;
    // Lock, a connection change and Leave invalidate both sources of talk.
    if (old.call.pressed) {
      old.call.pressed = false;
      old.call.pttCode = null;
      if (!old.until) media.applyTransmit(old.call);
    }
    stop(old);
  }
  function sync(call) {
    if (target && (target.call !== call || !connected(call))) clear();
    if (!target && connected(call)) target = { call, id:crypto.randomUUID().toLowerCase() };
    if (target?.until && !allowed(call)) stop(target);
    return target?.id;
  }
  function event({ pttId, pressed, expiresAt }) {
    const t = target;
    if (!t || pttId !== t.id) return;
    if (pressed === false) {
      t.down = false;
      stop(t);
      return;
    }
    if (pressed !== true || t.down) return;
    // A repeat cannot extend a grant, even after expiry or a rejected press.
    t.down = true;
    const now = Date.now();
    if (!Number.isFinite(expiresAt) || expiresAt <= now || !allowed(t.call)) return;
    t.until = Math.min(expiresAt, now + 30_000);
    t.timer = setTimeout(() => stop(t), Math.floor(t.until - now));
    media.applyTransmit(t.call);
  }
  return {
    sync, event, clear,
    suspend(value) { suspended = value; if (value) clear(); },
    held: call => target?.call === call && target.until > Date.now() && allowed(call),
  };
}

// A key-up can still be in flight when sign-out tears down the call listener.
// Between sessions there is no gate to close. Keep no media references here.
function acknowledgeLateRelease(event) {
  const { detail } = event;
  if (detail?.type === 'ptt' && detail.pressed === false) event.preventDefault();
}

// Scope commands to the exact menu that offered them. Never interpret a plain
// selection made while muted as "Switch live" when the command reaches JS.
export function installMacCall(media, guards) {
  installCallMenus(media, guards, false);
}

export function installWindowsTray(media, guards) {
  installCallSleep(media, guards);
  installCallMenus(media, guards, true);
}

function installCallMenus(media, { valid, remoteVoice, verifyVoice }, windows) {
  const bridge = globalThis.window?.noiseMac;
  if (!windows && !bridge?.request) return;
  const { signal } = media.life;
  const active = () => !signal.aborted && valid();
  const talk = bridge?.features?.includes('voiceHotkeys') ? macTalk(media, active) : null;
  const devices = navigator.mediaDevices;
  let list = [], systemOutput = '', generation = 0, menu, sent, previousCall, previousStream;
  const outputName = () => list.find(d => d.kind === 'audiooutput' && d.deviceId === (media.outputId || 'default'))?.label ||
    (media.outputId ? '' : systemOutput);

  let callId;
  function report() {
    const call = active() && media.call?.connected ? media.call : null;
    if (windows && previousCall !== call) {
      callId = call ? crypto.randomUUID() : null;
      list = [];
      generation++;
    }
    const pttId = talk?.sync(call);
    let state = { connected:false };
    if (call) {
      const voice = macVoiceState(media, call);
      const mic = call.stream?.getAudioTracks()[0];
      const input = windows ? media.currentInputId() || ''
        : mic?.getSettings()?.deviceId || media.currentInputId() || knownDefaultInput(list)?.deviceId || '';
      const output = media.outputId || '';
      const inputs = list.filter(d => d.kind === 'audioinput' && concrete(d) && d.label);
      const outputs = media.canRouteOutput() ? list.filter(d => d.kind === 'audiooutput' && concrete(d) && d.label) : [];
      const systemLabel = outputs.length && systemOutput ? 'System default · ' + systemOutput : systemOutput || 'System default';
      if (!windows || media.canRouteOutput()) outputs.unshift({ kind:'audiooutput', deviceId:'', label:systemLabel });
      if (windows ? inputs.length : !input) inputs.unshift({ kind:'audioinput', deviceId:'', label:windows ? 'System default' : mic?.label || 'System default' });
      const signature = JSON.stringify([voice.live, voice.muted, voice.deafened, voice.listening, voice.canToggle,
        input, output, media.outputPaused, call.publishGen, call.mode, call.pressed, call.net,
        ...list.filter(d => d.deviceId === 'default').map(d => [d.kind,d.groupId,d.label]),
        ...[...inputs,...outputs].map(d => [d.deviceId,d.groupId,d.label])]);
      if (call !== previousCall || call.stream !== previousStream || menu?.signature !== signature) {
        const key = crypto.randomUUID();
        const rows = (items, type) => {
          if (windows && items.length > 16) {
            const selected = items.find(d => d.deviceId === (type === 'i' ? input : output));
            items = items.slice(0,16);
            if (selected && !items.includes(selected)) items[15] = selected;
          }
          return items.map((device,i) => ({ id:key + type + i, name:device.label, device }));
        };
        menu = { signature, inputs:rows(inputs,'i'), outputs:rows(outputs,'o'), live:voice.live };
      }
      const current = (items, id) => items.find(d => d.device.deviceId === id)?.id || '';
      const item = ({id,name}) => windows
        ? {id, label:Array.from(name.replace(/[\p{Cc}\p{Bidi_Control}\p{Zl}\p{Zp}]/gu,' ').trim()).slice(0,64).join('')}
        : {id,name};
      state = { connected:true, channel:call.channel, room:media.rooms.get(call.channel)?.name || call.name, ...voice,
        input:current(menu.inputs,input), output:media.outputPaused ? '' : current(menu.outputs,output),
        inputs:menu.inputs.map(item), outputs:menu.outputs.map(item) };
      if (pttId) state.pttId = pttId;
    } else menu = null;
    const changed = previousCall !== call || previousStream !== call?.stream;
    previousCall = call;
    previousStream = call?.stream;
    if (windows) {
      if (changed && call) void refresh();
      return call ? {callId, inputs:state.inputs, outputs:state.outputs, inputId:state.input, outputId:state.output} : {};
    }
    if (active() && media.desktopVoiceBusy()) state.busy = true;
    const value = JSON.stringify(state);
    // Clear the roster before giving up native ownership of the call.
    if (!call) media.updateGameOverlay?.();
    if (value !== sent) {
      sent = value;
      bridge.request('callState',state).catch(() => { if (sent === value) sent = null; });
    }
    if (call) media.updateGameOverlay?.(changed);
    if (changed && call) void refresh();
    media.callSleep?.update();
  }

  async function refresh() {
    if (windows && (!active() || !media.call?.connected)) return false;
    const gen = ++generation;
    const [available, name] = await Promise.all([
      devices?.enumerateDevices?.().catch(() => []), windows ? '' : bridge.request('outputName').catch(() => ''),
    ]);
    if (gen !== generation || !active()) return false;
    list = available || [];
    systemOutput = typeof name === 'string' ? name : '';
    if (windows) media.reportDesktopVoice();
    else report();
    return true;
  }

  async function choose(call, action, id) {
    report();
    const original = menu;
    const mic = action === 'select-input';
    const target = (mic ? menu?.inputs : menu?.outputs)?.find(row => row.id === id)?.device;
    if (!target || !devices?.enumerateDevices || (!mic && !media.canRouteOutput())) return;
    if (mic && (windows ? media.currentInputId() === target.deviceId
        : !target.deviceId || call.stream?.getAudioTracks()[0]?.getSettings().deviceId === target.deviceId)) return;
    const existing = call.stream?.getAudioTracks()[0];
    const replace = mic && (windows ? !call.listening : original.live);
    const source = replace && existing?.getSettings();
    if (windows && replace && (!source || existing.readyState !== 'live' || !call.gainNode || !call.publisherUp)) return;
    const unchanged = () => {
      report();
      return active() && !media.callSleep.sleeping(call) && original === menu && media.call === call && !call.busy && !call.activation &&
        !media.networkOffline && !media.hostDown && !['failed','retry','connecting'].includes(call.net) &&
        (!replace || (existing?.readyState === 'live' && call.stream?.getAudioTracks()[0] === existing));
    };
    const present = async () => {
      if (!unchanged()) return false;
      const latest = await devices.enumerateDevices();
      if (source?.deviceId && !latest.some(d => d.kind === 'audioinput' && d.deviceId === source.deviceId &&
          (!source.groupId || d.groupId === source.groupId))) return false;
      if (windows && !target.deviceId) {
        const alias = rows => rows.find(d => d.kind === target.kind && d.deviceId === 'default');
        if ((alias(list) || alias(latest)) && !sameDevice(alias(list),alias(latest))) return false;
      }
      return (!target.deviceId || latest.some(d => sameDevice(d,target))) && unchanged();
    };
    if (!await present()) return refresh();
    if (!mic) return media.setOutput(target.deviceId, windows ? { verify:present } : undefined);
    if (replace) {
      // Some WebKit releases don't implement the microphone permission
      // query. There the working track and exact getUserMedia request gate it.
      const permission = await navigator.permissions?.query({name:'microphone'}).catch(() => null);
      if (((windows || permission) && permission?.state !== 'granted') || !unchanged()) return;
      await media.setInput(target.deviceId, async track => {
        if (!working(track)) return false;
        if (windows) track.enabled = false; // keep the candidate silent until committed
        if (!await present()) return false;
        const actual = track.getSettings().deviceId;
        if (target.deviceId ? actual !== target.deviceId : actual !== 'default' && actual !== knownDefaultInput(list)?.deviceId) return false;
        return (!permission || permission.state === 'granted') && unchanged();
      });
    } else if (unchanged()) await media.setInput(target.deviceId);
    report();
  }

  // W197: the menu bar's Switch live command, from the window's own list. The
  // app checks the click and the call; choose() then checks the new track.
  async function switchLive(deviceId) {
    if (!bridge.features?.includes?.('liveInputSwitch')) throw Error('Use Switch live in the Noise menu bar to change a live mic.');
    if (!deviceId) throw Error('Choose a mic by name while yours is on.');
    report();
    const call = media.call, row = menu?.inputs.find(r => r.device.deviceId === deviceId);
    if (row) {
      await bridge.request('switchLiveInput', { id:row.id });
      if (media.call === call) await choose(call, 'select-input', row.id);
    }
    if (media.call === call && call.inputId !== deviceId) throw Error('Couldn’t switch your mic. The current one is still on.');
  }

  async function handle(detail) {
    const {type,action,id} = detail;
    if (!active()) return;
    const call = media.call;
    if (type === 'lock' || type === 'sleep') talk?.suspend(true);
    if (type === 'unlock' || type === 'wake') talk?.suspend(false);
    if (type === 'unlock' || type === 'lock') return report();
    if (type === 'sleep') {
      media.callSleep.sleep();
      menu = null;
      return;
    }
    if (type === 'wake') { await media.callSleep.wake(); report(); return; }
    if (type === 'ptt') return call?.connected && media.setSpeaking(call, detail.pressed === true && media.isPtt(call));
    if (type !== 'action') return;
    if (action === 'devices') return media.openPreferences?.();
    if (action === 'rejoin-muted') return media.callSleep.rejoin();
    // Also while connecting, reconnecting or asleep: the app closes a page
    // that still reports its call.
    if (action === 'leave-call') return media.endCall();
    if (!call?.connected || media.callSleep.sleeping(call)) return;
    if (action === 'toggle-mute' && macVoiceState(media,call).canToggle) return media.toggleSelfMute({ native: true });
    if (action === 'toggle-deafen') return media.toggleDeafen();
    if (action === 'share') return media.screenShare?.activate(call.channel,call.dockShare);
    if (action === 'select-input' || action === 'select-output') return choose(call,action,id);
  }

  function reset() {
    talk?.clear();
    media.callSleep.reset();
    report();
  }
  if (windows) {
    media.tray = { report };
    devices?.addEventListener('devicechange', () => {
      menu = null;
      void refresh();
    }, { signal });
    window.addEventListener('noise-desktop-tray', ({ detail }) => {
      const call = media.call;
      if (!active() || !call?.connected || media.callSleep.sleeping(call)) return;
      const { action, id } = detail || {};
      if (action === 'open-audio-settings') return media.openPreferences?.();
      if (action !== 'select-input' && action !== 'select-output') return;
      choose(call, action, id).catch(() => {
        if (active() && media.call === call) media.micFeedback('Couldn’t switch audio devices. Check Voice & video.');
      }).finally(refresh);
    }, { signal });
    return;
  }
  media.macCall = {
    report, reset, switchLive, held:talk?.held,
    systemOutput: () => systemOutput,
  };
  installCallSleep(media, { valid, remoteVoice, verifyVoice, outputName, refresh, needsOutput:true });
  window.removeEventListener('noise-mac', acknowledgeLateRelease);
  window.addEventListener('noise-mac', event => {
    const detail = event.detail || {};
    if (detail.type === 'ptt' && ('pttId' in detail || 'expiresAt' in detail)) {
      // WebKit waits for this synchronous acknowledgement, even for an
      // already expired, retired or unknown hold. Never acknowledge first.
      talk?.event(detail);
      if (detail.pressed === false) event.preventDefault();
      return;
    }
    // The local, cross-server key still uses the original untagged events.
    const action = handle(detail);
    if (detail.type === 'ptt' && detail.pressed === false) event.preventDefault();
    action.catch(() => {
      if (active()) media.micFeedback('Check your call and audio devices in Noise.');
    });
  }, { signal });
  devices?.addEventListener('devicechange', refresh, {signal});
  media.profiles?.subscribe(report);
  signal.addEventListener('abort', () => {
    reset();
    window.addEventListener('noise-mac', acknowledgeLateRelease);
  }, { once:true });
  report();
  void refresh();
}
