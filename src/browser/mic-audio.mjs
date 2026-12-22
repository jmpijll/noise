// W146, W155–157, W162. The private mic graph never connects its live
// source to speakers. Playback receives only completed in-memory buffers.
import { createVoiceNsNode, ensureWorkletRegistered, voiceNsSupported } from './voice-ns.mjs';

const RATE = 48000;
const FRAMES = RATE * 5;

async function bounded(promise, milliseconds) {
  let timer;
  try {
    return await Promise.race([promise, new Promise((_, reject) => {
      timer = setTimeout(() => reject(Error('Mic processor initialization timed out.')), milliseconds);
    })]);
  } finally { clearTimeout(timer); }
}

function makeLimiter(context, report) {
  return new AudioWorkletNode(context, 'noise-mic-limit', {
    channelCount: 1, channelCountMode: 'explicit', outputChannelCount: [1],
    processorOptions: { report },
  });
}

// Keep calls available without AudioWorklet (e.g. unsupported origins).
// A native compressor has no sample-level event and must never drive W162.
function fallbackLimiter(context) {
  if (!context.createDynamicsCompressor) return context.createGain();
  const node = context.createDynamicsCompressor();
  node.threshold.value = -1;
  node.knee.value = 0;
  node.ratio.value = 20;
  node.attack.value = 0.002;
  node.release.value = 0.08;
  return node;
}

export async function connectMicOutput(context, source, destination) {
  let limiter;
  try {
    await bounded(ensureWorkletRegistered(context), 2500);
    if (context.state === 'closed') return;
    limiter = makeLimiter(context, false);
    limiter.onprocessorerror = () => {
      if (!limiter.onprocessorerror || context.state === 'closed') return;
      limiter.onprocessorerror = null;
      try { source.disconnect(limiter); } catch { /* input may already be detached */ }
      limiter.disconnect();
      source.connect(fallbackLimiter(context)).connect(destination);
    };
  } catch {
    if (context.state === 'closed') return;
    limiter = fallbackLimiter(context);
  }
  source.connect(limiter);
  limiter.connect(destination);
}

// Compare active speech windows rather than amplifying the remaining noise
// after Strong removed a fan. Match by attenuating, never by boosting.
export function matchMicTake(dry, wet) {
  const quietWindow = 960 * 0.004 ** 2;
  let peakWindow = 0;
  const windows = [];
  for (let start = 0; start < dry.length; start += 960) {
    let a = 0, b = 0;
    const end = Math.min(start + 960, dry.length);
    for (let i = start; i < end; i++) {
      a += dry[i] * dry[i];
      b += wet[i] * wet[i];
    }
    windows.push([a, b]);
    peakWindow = Math.max(peakWindow, b);
  }
  // Don't turn down a steady fan to match its suppressed version. Use the
  // middle 80% of audible input windows so a click won't count as speech.
  const audible = windows.map(([input]) => input).filter(value => value >= quietWindow).sort((a, b) => a - b);
  const margin = Math.floor(audible.length / 10);
  const varied = audible.length > 1 && audible.at(-1 - margin) > 2 * audible[margin];
  let a = 0, b = 0;
  for (const [input, clean] of windows) {
    if (clean < peakWindow / 100) continue;
    a += input;
    b += clean;
  }
  // Attenuate by at most 6 dB. With near-silence a ratio isn't meaningful.
  if (varied && peakWindow >= quietWindow && Math.min(a, b) > Math.max(a, b) * 0.001) {
    const louder = a > b ? dry : wet;
    const ratio = Math.max(0.5, Math.sqrt(Math.min(a, b) / Math.max(a, b)));
    for (let i = 0; i < louder.length; i++) louder[i] *= ratio;
    if (louder === wet) peakWindow *= ratio * ratio;
  }
  return { quiet: peakWindow < quietWindow };
}

export async function createMicAudio(context, input, { strong = false, suppressionForced = false, onPeak, onUnavailable } = {}) {
  let handle, processor, destroyed = false, canRecord = false;
  let generation = 0, pending, buffers, playing;
  // Keep the meter attached even if the AudioWorklet fails after startup.
  const output = context.createGain();
  let registered = false;
  try {
    if (!context.audioWorklet) throw Error('Meter only');
    await bounded(ensureWorkletRegistered(context), 2500);
    registered = true;
    if (suppressionForced || !voiceNsSupported() || context.sampleRate !== RATE) throw Error('Meter only');
    // Loading the model must not hold up the level meter indefinitely.
    const loading = createVoiceNsNode(context, { enabled: strong, compare: true });
    try { handle = await bounded(loading, 5000); }
    catch (error) {
      loading.then(node => node.destroy(), () => {});
      throw error;
    }
    processor = handle.node;
    canRecord = true;
  } catch {
    if (registered) {
      try { processor = makeLimiter(context, true); } catch { /* use native compressor */ }
    }
    processor ??= fallbackLimiter(context);
  }

  function stopPlayback() {
    if (!playing) return;
    for (const { source, gain } of playing) {
      source.onended = null;
      try { source.stop(); } catch { /* start failed */ }
      source.disconnect();
      gain.disconnect();
    }
    playing = null;
  }

  function clear() {
    generation++;
    stopPlayback();
    buffers = null;
    if (pending) {
      clearTimeout(pending.timer);
      pending.reject(Error('Microphone recording stopped.'));
      pending = null;
      handle?.node.port.postMessage({ type: 'clear' });
    }
  }

  function unavailable() {
    if (destroyed || !canRecord) return;
    canRecord = false;
    clear();
    onUnavailable?.();
  }

  function disconnect() {
    if (processor.port) processor.port.onmessage = processor.onprocessorerror = null;
    try { input.disconnect(processor); } catch { /* tester already disconnected the input */ }
    processor.disconnect();
    handle?.destroy();
    handle = null;
  }
  if (processor.port) {
    const worklet = processor;
    processor.onprocessorerror = () => {
      if (destroyed || processor !== worklet || context.state === 'closed') return;
      disconnect();
      processor = fallbackLimiter(context);
      input.connect(processor);
      processor.connect(output);
      unavailable();
    };
    processor.port.onmessage = ({ data }) => {
      if (destroyed || processor !== worklet) return;
      if (data === 'peak') return onPeak?.();
      if (data.type === 'unavailable') return unavailable();
      if (!pending || data.type !== 'take' || data.id !== generation) return;
      try {
        const result = matchMicTake(data.dry, data.wet);
        buffers = [data.dry, data.wet].map(samples => {
          const buffer = context.createBuffer(1, FRAMES, RATE);
          buffer.copyToChannel(samples, 0);
          return buffer;
        });
        clearTimeout(pending.timer);
        pending.resolve(result);
        pending = null;
      } catch { unavailable(); }
    };
  }
  input.connect(processor);
  processor.connect(output);
  return {
    output,
    get canRecord() { return canRecord && !destroyed; },
    record() {
      if (destroyed || !canRecord || pending) return Promise.reject(Error('Comparison unavailable.'));
      clear();
      const dry = new Float32Array(FRAMES), wet = new Float32Array(FRAMES);
      return new Promise((resolve, reject) => {
        // A temporary suspension can starve the worklet. Discard only this
        // take so the user can try again after the device resumes.
        pending = { resolve, reject, timer: setTimeout(clear, 8000) };
        try {
          processor.port.postMessage({ type: 'record', id: generation, dry, wet }, [dry.buffer, wet.buffer]);
        } catch { unavailable(); }
      });
    },
    play({ strong: selected, destination, onEnded }) {
      if (destroyed || !buffers) throw Error('No microphone recording.');
      stopPlayback();
      const pair = playing = [];
      try {
        for (const buffer of buffers) {
          const source = context.createBufferSource();
          const gain = context.createGain();
          source.buffer = buffer;
          gain.gain.value = pair.length === Number(selected) ? 1 : 0;
          source.connect(gain).connect(destination);
          pair.push({ source, gain });
        }
        pair[0].source.onended = () => {
          if (playing !== pair) return;
          stopPlayback();
          onEnded?.();
        };
        // One clock and a shared future start. Switching crossfades in place.
        const when = context.currentTime + 0.01;
        for (const { source } of pair) source.start(when);
      } catch (error) {
        stopPlayback();
        throw error;
      }
    },
    setStrong(selected) {
      const now = context.currentTime;
      playing?.forEach(({ gain }, i) => gain.gain.setTargetAtTime(i === Number(selected) ? 1 : 0, now, 0.003));
    },
    stopPlayback,
    clear,
    destroy() {
      if (destroyed) return;
      destroyed = true;
      clear();
      disconnect();
      output.disconnect();
    },
  };
}
