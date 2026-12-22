// Private mic-test controls. Live audio ends at the meter. No recording is
// requested until an explicit button press, and replay uses a separate output.
import { textElIf as node } from './dom.mjs';
import { icon } from './icons.mjs';
import { knownDefaultInput } from './device-profiles.mjs';

function action(label, key, run) {
  const button = node('button', label, 'btn');
  button.type = 'button';
  button.dataset.action = key;
  button.onclick = run;
  return button;
}

function line(...children) {
  const row = node('div', '', 'mic-detail-row');
  row.append(...children);
  return row;
}

// Recovery selections are local to the test. Nothing changes the call route,
// saved devices or defaults. Revalidate both name and id on activation.
export async function micRecovery(root, { start, valid }) {
  const devices = async () => {
    try { return await navigator.mediaDevices.enumerateDevices(); }
    catch { return []; }
  };
  const message = node('span', '', 'mic-notice');
  message.setAttribute('role', 'status');
  const select = node('select');
  select.setAttribute('aria-label', 'Choose test input');
  const choose = action('Choose input', 'choose-test-input', () => {
    picker.hidden = false;
    select.focus();
  });
  const test = action('Test input', 'test-selected-input', () => check(selected, false));
  const picker = line(select, test);
  const shortcut = action('', 'test-default-input', () => check(suggested, true));
  let selected, suggested, inputs, checking = false;
  function refresh(list) {
    inputs = list.filter(d => d.kind === 'audioinput' && d.deviceId &&
      !['default','communications'].includes(d.deviceId) && d.label?.trim());
    suggested = knownDefaultInput(list);
    shortcut.hidden = !suggested;
    shortcut.textContent = suggested ? 'Test with ' + suggested.label : '';
    select.replaceChildren(new Option('Choose input', ''), ...inputs.map(d => new Option(d.label, d.deviceId)));
    selected = null;
    test.disabled = picker.hidden = true;
    if (!inputs.length) message.textContent = 'Reconnect a mic and retry.';
  }
  select.onchange = () => {
    selected = inputs.find(d => d.deviceId === select.value);
    test.disabled = !selected;
  };
  async function check(expected, useDefault) {
    if (!expected || !valid() || checking) return;
    checking = true;
    const list = await devices();
    checking = false;
    if (!valid()) return;
    const current = useDefault ? knownDefaultInput(list) :
      list.find(d => d.kind === 'audioinput' && d.deviceId === expected.deviceId);
    if (current?.deviceId === expected.deviceId && current.label === expected.label) {
      start(current);
    } else {
      message.textContent = 'The input changed. Choose a mic again.';
      refresh(list);
      choose.focus();
    }
  }
  const list = await devices();
  if (!valid()) return;
  refresh(list);
  root.append(line(choose, shortcut), picker, message);
}

function gainControls(root, { getGain, previewGain, saveGain, syncRangeFill }) {
  const level = node('input', '', 'studio-range');
  level.type = 'range';
  level.setAttribute('aria-label', 'Microphone volume preview');
  level.min = '0';
  level.max = '200';
  level.step = '5';
  const notice = node('span', '', 'mic-notice');
  const reading = node('span', '', 'tabular');
  const saved = node('span');
  const error = node('span', '', 'mic-notice');
  error.setAttribute('role', 'status');
  const use = action('Use this level', 'apply-test-gain', () => {
    if (!root.contains(use) || level.disabled) return;
    if (saveGain(Number(level.value)) === false) {
      error.textContent = 'Could not save this level. Try again.';
      return;
    }
    savedGainChanged(Number(level.value) / 100);
    level.focus();
  });
  const adjust = action('Adjust level', 'adjust-test-gain', () => {
    editor.hidden = !editor.hidden;
    adjust.setAttribute('aria-expanded', String(!editor.hidden));
    adjust.textContent = editor.hidden ? 'Adjust level' : 'Hide slider';
    if (!editor.hidden) level.focus();
  });
  adjust.setAttribute('aria-expanded', 'false');
  const hint = line(notice, adjust);
  const editor = node('div', '', 'mic-gain-preview');
  editor.append(line('Microphone volume · Test only', reading), level, line(saved, use), error);
  hint.hidden = editor.hidden = true;
  root.append(hint, editor);
  let current, highSince;
  function paint() {
    error.textContent = '';
    reading.textContent = level.value + '%';
    level.setAttribute('aria-valuetext', reading.textContent);
    use.disabled = current === Number(level.value);
    syncRangeFill(level);
  }
  function savedGainChanged(value) {
    if (current === Math.round(value * 100)) return;
    current = Math.round(value * 100);
    saved.textContent = 'Saved · ' + current + '%';
    level.value = String(current);
    paint();
    previewGain(value);
  }
  savedGainChanged(getGain());
  level.oninput = () => {
    if (!root.contains(level) || level.disabled) return;
    paint();
    previewGain(Number(level.value) / 100);
  };
  return {
    savedGainChanged,
    update(now, high) {
      if (!high) highSince = null;
      else highSince ??= now;
      if (high && now - highSince > 450 && notice.textContent !== 'High mic level') {
        hint.hidden = false;
        notice.textContent = 'High mic level';
      }
      if (!high && notice.textContent === 'High mic level') notice.textContent = 'Microphone volume';
    },
    lock(active) {
      adjust.disabled = level.disabled = active;
      use.disabled = active || current === Number(level.value);
    },
  };
}

function commonEffects(settings, requested = {}) {
  const names = [
    ['echoCancellation','echo cancellation'], ['noiseSuppression','noise suppression'],
    ['autoGainControl','automatic gain'],
  ];
  const effects = names.filter(([key]) => settings[key]).map(([,label]) => label);
  const unknown = names.filter(([key]) => settings[key] == null && requested[key]).map(([,label]) => label);
  const common = effects.length ? 'Both versions include ' + effects.join(', ') + '.' :
    'Both versions use the same device input.';
  return common + (unknown.length ? ' Your device did not confirm the requested ' + unknown.join(', ') + '.' : '');
}

// An interrupted browser can leave resume() pending even after the tab is
// visible again. Do not start a late recording when that promise settles.
export async function resumeMicTest(context, signal) {
  if (signal?.aborted) throw Error('Audio interrupted');
  let timer, cancel;
  try {
    const stop = new Promise((_, reject) => {
      cancel = () => reject(Error('Audio interrupted'));
      signal?.addEventListener('abort', cancel, {once:true});
      timer = setTimeout(cancel, 2500);
    });
    await Promise.race([context.resume(), stop]);
    if (context.state !== 'running') throw Error('Audio interrupted');
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener('abort', cancel);
  }
}

export function micComparison(root, options) {
  const { audio, context, settings, testInput, getOutputId, outputPaused } = options;
  const life = new AbortController();
  const peak = node('span', '', 'mic-notice mic-peak');
  if (testInput) root.append(node('span', 'Testing only · ' + testInput.label));
  root.append(peak);
  const gain = options.saveGain ? gainControls(root, options) : null;
  const note = node('span');
  note.hidden = true;
  note.setAttribute('role', 'status');
  function status(text, warn = false) {
    note.hidden = false;
    note.classList.toggle('mic-notice', warn);
    note.textContent = text;
  }
  const privacy = node('span', 'Only on this device · Deleted on close');
  const quiet = node('span', 'Very quiet recording. Try speaking closer to the mic.', 'mic-notice');
  const progress = node('progress');
  progress.max = 5;
  progress.setAttribute('aria-label', 'Test clip progress');
  const clock = node('span', '', 'tabular');
  const timeline = line(progress, clock);
  const record = action('Record 5 seconds', 'record-mic-test', capture);
  const play = action('', 'play-mic-test', replay);
  function playLabel(active) {
    play.replaceChildren(icon(active ? 'square' : 'play', 0, 's'), active ? 'Stop playback' : 'Play');
  }
  playLabel(false);
  const without = action('Without Strong', 'test-without-strong', () => select(false));
  const withStrong = action('With Strong', 'test-with-strong', () => select(true));
  const variants = line(without, withStrong);
  const take = node('div', '', 'mic-take');
  take.append(privacy, timeline, quiet, line(variants, line(play,record)));
  root.append(take, note);
  let strong = true, recording = false, started, peakTimer, lastPeak = -Infinity;
  let playback = null, deferredGain;
  function savedGainChanged(value) {
    if (recording) deferredGain = value;
    else if (gain) gain.savedGainChanged(value);
    else options.previewGain(value);
  }
  const effects = commonEffects(settings, options.requestedSettings);
  function routingHelp() {
    return getOutputId() && HTMLMediaElement.prototype.setSinkId ? '' : ' Your system controls playback routing.';
  }
  function select(enabled) {
    strong = enabled;
    without.setAttribute('aria-pressed', String(!enabled));
    withStrong.setAttribute('aria-pressed', String(enabled));
    if (playback?.started != null) audio.setStrong(enabled);
  }
  select(true);
  play.hidden = quiet.hidden = variants.hidden = timeline.hidden = true;

  function position(seconds) {
    const elapsed = Math.min(5, Math.max(0, seconds));
    progress.value = elapsed;
    const label = '0:0' + Math.floor(elapsed) + ' / 0:05';
    if (clock.textContent !== label) clock.textContent = label;
  }

  async function capture() {
    if (life.signal.aborted || recording || !audio.canRecord || take.hidden) return;
    finishPlayback();
    recording = true;
    record.setAttribute('aria-disabled', 'true');
    play.disabled = true;
    gain?.lock(true);
    try {
      if (context.state !== 'running') {
        status('Resuming audio…');
        await resumeMicTest(context, life.signal);
        if (life.signal.aborted || !audio.canRecord) return;
      }
      started = context.currentTime;
      position(0);
      timeline.hidden = false;
      play.hidden = variants.hidden = quiet.hidden = true;
      record.textContent = 'Recording…';
      status('Recording for five seconds.');
      const result = await audio.record();
      if (life.signal.aborted || !audio.canRecord) return;
      position(5);
      quiet.hidden = !result.quiet;
      variants.hidden = play.hidden = false;
      status(effects + routingHelp());
      record.textContent = 'Record again';
    } catch {
      if (life.signal.aborted || !audio.canRecord) return;
      status('Recording interrupted. Try again.', true);
      if (started != null) {
        timeline.hidden = true;
        record.textContent = 'Record 5 seconds';
      }
    } finally {
      recording = false;
      started = null;
      play.disabled = false;
      if (!life.signal.aborted && deferredGain != null) savedGainChanged(deferredGain);
      deferredGain = undefined;
      record.removeAttribute('aria-disabled');
      gain?.lock(false);
    }
  }

  // Never connect live mic nodes to a sink. An explicit output must be
  // selected successfully before scheduling even the first recorded sample.
  function finishPlayback(message = '') {
    const previous = playback;
    if (!previous) return;
    playback = null;
    audio.stopPlayback();
    if (previous.player) {
      previous.player.pause();
      previous.player.srcObject = null;
      for (const track of previous.destination?.stream.getTracks() ?? []) track.stop();
    }
    if (message) status(message, true);
    playLabel(false);
  }
  function pausePlayback() {
    finishPlayback('Playback paused. Check your output, then press Play.' + routingHelp());
  }
  async function replay() {
    if (life.signal.aborted || recording || play.hidden) return;
    if (playback) return finishPlayback();
    if (outputPaused()) {
      status('Choose an output before playing.' + routingHelp(), true);
      return;
    }
    const route = getOutputId();
    const session = playback = { route };
    playLabel(true);
    status(effects + routingHelp());
    try {
      if (context.state !== 'running') await resumeMicTest(context, life.signal);
      if (playback !== session) return;
      let destination = context.destination;
      if (route) {
        const player = session.player = new Audio();
        destination = session.destination = context.createMediaStreamDestination();
        await player.setSinkId(route);
        if (playback !== session) return;
        player.srcObject = destination.stream;
        await player.play();
      }
      if (playback !== session) return;
      if (context.state !== 'running' || outputPaused() || route !== getOutputId()) return pausePlayback();
      session.started = context.currentTime;
      audio.play({strong, destination, onEnded() {
        if (playback === session) {
          finishPlayback();
          position(5);
        }
      }});
    } catch {
      if (playback === session) finishPlayback('Could not play on that output. Check your sound settings.');
    }
  }
  function unavailable() {
    finishPlayback();
    take.hidden = true;
    status(options.suppressionForced
      ? 'This device kept noise suppression on. Live meter only.'
      : 'Strong unavailable. Live meter only.', true);
  }
  if (!audio.canRecord || options.suppressionForced) unavailable();
  context.addEventListener('statechange', () => {
    if (context.state === 'running') return;
    if (started != null) audio.clear();
    if (playback?.started != null) pausePlayback();
  }, {signal:life.signal});
  navigator.mediaDevices?.addEventListener?.('devicechange', pausePlayback, {signal: life.signal});
  return {
    get recording() { return recording; },
    unavailable, pausePlayback,
    savedGainChanged,
    peak() {
      const now = performance.now();
      if (now - lastPeak < 1800) return;
      lastPeak = now;
      peak.textContent = 'Loud peak reduced';
      clearTimeout(peakTimer);
      peakTimer = setTimeout(() => { peak.textContent = ''; }, 1500);
    },
    tick(now, high) {
      gain?.update(now, high);
      if (started != null) position(context.currentTime - started);
      if (!playback) return;
      if (outputPaused() || playback.route !== getOutputId()) pausePlayback();
      else if (playback.started != null) position(context.currentTime - playback.started);
    },
    destroy() {
      life.abort();
      finishPlayback();
      clearTimeout(peakTimer);
    },
  };
}
