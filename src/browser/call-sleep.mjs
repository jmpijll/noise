// A call and the device's sleep, for every client (W192, W194). The Mac app
// (mac-call.mjs) and Noise for Windows say when the device sleeps and wakes.
// A browser has no such event: there a timer that comes far too late does.
// While the device sleeps, and until the call is checked after waking, nothing
// reconnects it. A call that did not survive ends quietly, with one offer to
// rejoin without the microphone. design: call, mic
import { textElIf as element } from './dom.mjs';

const TICK_MS = 15_000;
// A hidden tab's timers run at least once a minute, so a longer gap means the
// page or the device stood still.
const ASLEEP_MS = 90_000;
// A lost connection can take this long to show after waking.
const SETTLE_MS = 60_000;

// `outputName`: the current output's name, or ''. `needsOutput`: '' means no
// output rather than one this client cannot name (the Mac app).
export function installCallSleep(media, { valid, remoteVoice, verifyVoice, outputName, refresh, needsOutput = false }) {
  const { signal } = media.life;
  const active = () => !signal.aborted && valid();
  const devices = globalThis.navigator?.mediaDevices;
  const clock = !globalThis.window?.noiseMac; // macOS names the sleep itself
  let seen = Date.now(), list = [], sleep, woke, offer;

  outputName ??= () => list.find(d => d.kind === 'audiooutput' && d.deviceId === (media.outputId || 'default'))
    ?.label.replace(/^Default - /, '') || '';
  refresh ??= async () => {
    list = await devices?.enumerateDevices?.().catch(() => null) ?? list;
    if (!active()) return false;
    update();
    return true;
  };

  function dismiss() {
    offer = null;
    media.clearDeviceNotice('wake');
  }

  function update() {
    if (!offer) return;
    if (media.call || !active() || remoteVoice() || !media.rooms.has(offer.channel)) dismiss();
    else showOffer();
  }

  function showOffer() {
    const saved = offer;
    if (!saved || !active() || media.call || remoteVoice() || media.pendingMove) return;
    if (media.networkOffline || media.store.offlineView) { // back with the server
      saved.signature = '';
      return media.clearDeviceNotice('wake');
    }
    const room = media.rooms.get(saved.channel);
    if (!room || room.unavailable || media.joinBlocked?.(saved.channel, {accessOnly:true})) return dismiss();
    const route = outputName();
    const available = !media.outputPaused && (route || !needsOutput);
    const message = available ? (route ? 'Speaker · ' + route + '. ' : '') + 'Your microphone stays off until you turn it on.'
      : 'Playback paused. Choose a speaker before rejoining.';
    const signature = JSON.stringify([room.name,media.outputId,media.outputGen,message]);
    if (saved.signature === signature) return;
    saved.signature = signature;
    saved.name = room.name;
    media.deviceNotice('wake', 'Call ended during sleep · ' + room.name, message, [
      ['Dismiss', dismiss],
      available ? ['Rejoin muted', () => rejoin(saved, signature)] : ['Choose speaker', () => media.chooseDevice(true)],
    ], true);
  }

  async function rejoin(saved = offer, signature = offer?.signature) {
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
    if (!await refresh() || !current() || (needsOutput && !outputName()) || media.rooms.get(saved.channel)?.name !== saved.name) return;
    if (media.outputId && media.canRouteOutput()) {
      try { await element('audio').setSinkId(media.outputId); }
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

  function fellAsleep() {
    const call = media.call;
    if (call?.connected || call?.joinedOnce) sleep = { call };
    woke = null;
    dismiss();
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
    if (media.call === saved.call) woke = { call: saved.call, until: Date.now() + SETTLE_MS };
    await makeOffer(saved.call);
  }

  async function makeOffer(call) {
    if (media.call || remoteVoice() || media.pendingMove) return;
    offer = { channel:call.channel, member:media.memberId };
    await refresh();
  }

  // Runs on every tick, on return to the page, and before any reconnect, so
  // the first timer or event after waking notices it, whichever that is.
  function check() {
    if (!clock) return;
    const now = Date.now(), gap = now - seen;
    seen = now;
    if (gap < ASLEEP_MS || !active()) return;
    if (!sleep) fellAsleep();
    void wake();
  }

  media.callSleep = {
    update, rejoin, check, wake,
    sleep: fellAsleep,
    get offering() { return !!(sleep || offer); },
    sleeping(call) { check(); return !!sleep && sleep.call === call; },
    // The call outlived the sleep, but its connection did not after all: a
    // live microphone never comes back by itself.
    reopensMic(call) {
      if (woke?.call !== call || Date.now() > woke.until || call.listening || call.muted || call.activation) return false;
      woke = null;
      media.endCall({quiet:true,preserveInterrupted:true});
      void makeOffer(call);
      return true;
    },
    ended(call, interrupted) { if (sleep?.call === call && !interrupted) sleep = null; },
    reset() { sleep = woke = null; dismiss(); },
  };
  signal.addEventListener('abort', () => media.callSleep.reset(), {once:true});
  if (!clock) return;
  const timer = setInterval(check, TICK_MS);
  signal.addEventListener('abort', () => clearInterval(timer), {once:true});
  for (const [target, type] of [[window,'focus'],[window,'pageshow'],[window,'online'],[document,'resume'],[document,'visibilitychange']])
    target.addEventListener(type, check, {signal, capture:true});
  // Noise for Windows. Locking changes nothing for the call (W192). A sleep
  // it did not report shows as a gap before whichever event comes first.
  window.addEventListener('noise-desktop-lifecycle', ({detail}) => {
    check();
    if (detail?.type === 'sleep') fellAsleep();
    else if (detail?.type === 'wake') void wake();
  }, {signal});
  devices?.addEventListener?.('devicechange', () => { if (offer) void refresh(); }, {signal});
  media.profiles?.subscribe(update);
}
