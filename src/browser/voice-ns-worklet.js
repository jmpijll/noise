// Noise real-time neural voice noise suppressor AudioWorklet (FastEnhancer Tiny,
// 48 kHz, 512-sample hop, zero lookahead; 18.67 ms total end-to-end latency).
// Runs entirely on the dedicated audio render thread with zero allocations in process().

/* global registerProcessor, AudioWorkletProcessor, sampleRate */

const QUANTUM = 128;
const MODEL_TINY = 0;
const OVERRUN_LIMIT = 5;
const RECOVERY_FRAMES = 3;
const PROBE_EVERY = 16;

const ABORT_IMPORTS = new Set(['abort', 'c', '__assert_fail', '__cxa_throw']);
const SAFE_STUBS = new Set([
  'emscripten_notify_memory_growth', 'emscripten_resize_heap', '__cxa_atexit',
  '__syscall_openat', '__syscall_fcntl64', '__syscall_ioctl',
  'fd_write', 'fd_read', 'fd_close', 'fd_seek',
  'environ_sizes_get', 'environ_get', 'proc_exit',
  'clock_time_get', 'args_sizes_get', 'args_get',
]);
const MINIFIED_IMPORT = /^[a-z]{1,2}$/;

const nowMs = () => (typeof performance !== 'undefined' && performance.now() > 0)
  ? performance.now()
  : Date.now();

function buildImports(module) {
  const imports = {};
  for (const imp of WebAssembly.Module.imports(module)) {
    imports[imp.module] ??= {};
    if (imp.kind !== 'function') continue;
    if (ABORT_IMPORTS.has(imp.name)) {
      imports[imp.module][imp.name] = () => { throw new Error('WASM abort: ' + imp.name); };
    } else if (SAFE_STUBS.has(imp.name) || (MINIFIED_IMPORT.test(imp.module) && MINIFIED_IMPORT.test(imp.name))) {
      imports[imp.module][imp.name] = () => 0;
    } else {
      throw new Error('Unexpected WASM import: ' + imp.module + '.' + imp.name);
    }
  }
  return imports;
}

class NoiseVoiceNsProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this.ready = false;
    this.destroyed = false;
    this.bypass = true;
    this.autoBypass = false;
    this.overruns = 0;
    this.recoveries = 0;
    this.probe = 0;

    this.wasm = null;
    this.memory = null;
    this.heapBuf = null;
    this.heapF32 = null;
    this.statePtr = 0;
    this.inPtr = 0;
    this.outPtr = 0;
    this.hop = 512;
    this.budgetMs = (512 / (sampleRate || 48000)) * 1000;

    this.inBuf = new Float32Array(512);
    this.outBuf = new Float32Array(512);
    this.inPos = 0;
    this.outPos = 0;

    this.port.onmessage = (event) => this.onMessage(event.data);
  }

  heap() {
    if (this.heapBuf !== this.memory.buffer) {
      this.heapBuf = this.memory.buffer;
      this.heapF32 = new Float32Array(this.heapBuf);
    }
    return this.heapF32;
  }

  onMessage(msg) {
    if (!msg || this.destroyed) return;
    if (msg.type === 'init') {
      this.init(msg);
    } else if (msg.type === 'bypass') {
      const next = !!msg.value;
      if (this.bypass && !next && this.ready && this.statePtr) {
        this.wasm._fe_reset(this.statePtr);
        this.inBuf.fill(0);
        this.outBuf.fill(0);
        this.inPos = 0;
        this.outPos = 0;
        this.autoBypass = false;
        this.overruns = 0;
      }
      this.bypass = next;
    } else if (msg.type === 'destroy') {
      this.destroy();
    }
  }

  init({ wasmBytes, weightBytes, exportMap, bypass }) {
    try {
      if (this.statePtr && this.wasm) {
        this.wasm._fe_destroy(this.statePtr);
        this.statePtr = 0;
      }
      const mod = new WebAssembly.Module(wasmBytes);
      const instance = new WebAssembly.Instance(mod, buildImports(mod));
      let memory = null;
      for (const val of Object.values(instance.exports)) {
        if (val instanceof WebAssembly.Memory) { memory = val; break; }
      }
      if (!memory) throw new Error('WASM memory export missing');
      const wasm = {};
      for (const [name, key] of Object.entries(exportMap)) {
        const fn = instance.exports[key];
        if (typeof fn === 'function') wasm[name] = fn;
      }
      for (const req of ['_malloc', '_free', '_fe_init', '_fe_destroy', '_fe_process_inplace', '_fe_get_input_ptr', '_fe_get_output_ptr', '_fe_get_hop_size', '_fe_reset']) {
        if (typeof wasm[req] !== 'function') throw new Error('Missing WASM export: ' + req);
      }

      const wLen = weightBytes.byteLength;
      const wPtr = wasm._malloc(wLen);
      if (!wPtr) throw new Error('Weight allocation failed');
      new Uint8Array(memory.buffer).set(new Uint8Array(weightBytes), wPtr);
      let statePtr = 0;
      try {
        statePtr = wasm._fe_init(MODEL_TINY, wPtr, wLen);
      } finally {
        wasm._free(wPtr);
      }
      if (!statePtr) throw new Error('fe_init failed');

      const hop = wasm._fe_get_hop_size(statePtr);
      this.memory = memory;
      this.heapBuf = null;
      this.heapF32 = null;
      this.wasm = wasm;
      this.statePtr = statePtr;
      this.hop = hop;
      this.inPtr = wasm._fe_get_input_ptr(statePtr);
      this.outPtr = wasm._fe_get_output_ptr(statePtr);
      this.budgetMs = (hop / (sampleRate || 48000)) * 1000;
      this.inBuf = new Float32Array(hop);
      this.outBuf = new Float32Array(hop);
      this.inPos = 0;
      this.outPos = 0;
      this.bypass = !!bypass;
      this.ready = true;
      this.port.postMessage({ type: 'ready', hop });
    } catch (error) {
      this.ready = false;
      this.port.postMessage({ type: 'error', message: error?.message || String(error) });
    }
  }

  destroy() {
    this.destroyed = true;
    this.ready = false;
    if (this.statePtr && this.wasm) {
      try { this.wasm._fe_destroy(this.statePtr); } catch {}
      this.statePtr = 0;
    }
    this.wasm = null;
    this.memory = null;
    this.heapBuf = null;
    this.heapF32 = null;
  }

  runFrame() {
    const hop = this.hop;
    const f32 = this.heap();
    f32.set(this.inBuf, this.inPtr >> 2);
    const t0 = nowMs();
    this.wasm._fe_process_inplace(this.statePtr);
    const dt = nowMs() - t0;
    const out = this.heap();
    const start = this.outPtr >> 2;

    let finite = true;
    for (let i = 0; i < hop; i++) {
      const s = out[start + i];
      if (!Number.isFinite(s)) { finite = false; break; }
      this.outBuf[i] = s;
    }
    if (!finite) {
      this.outBuf.set(this.inBuf);
      this.wasm._fe_reset(this.statePtr);
      return false;
    }
    if (dt > this.budgetMs) {
      this.overruns++;
      this.recoveries = 0;
      if (this.overruns >= OVERRUN_LIMIT) this.autoBypass = true;
    } else {
      this.overruns = 0;
      if (this.autoBypass) {
        this.recoveries++;
        if (this.recoveries >= RECOVERY_FRAMES) this.autoBypass = false;
      }
    }
    return true;
  }

  process(inputs, outputs) {
    if (this.destroyed) return false;
    const input = inputs[0]?.[0];
    const outChs = outputs[0];
    if (!input || !outChs?.length) return true;
    const output = outChs[0];

    if (!this.ready || this.bypass || input.length !== QUANTUM) {
      output.set(input);
      for (let c = 1; c < outChs.length; c++) outChs[c].set(output);
      return true;
    }

    if (this.autoBypass) {
      output.set(input);
      for (let c = 1; c < outChs.length; c++) outChs[c].set(output);
      this.inBuf.set(input, this.inPos);
      this.inPos += QUANTUM;
      if (this.inPos >= this.hop) {
        this.inPos = 0;
        if (++this.probe >= PROBE_EVERY) {
          this.probe = 0;
          this.runFrame();
        }
      }
      return true;
    }

    // Accumulate 128-sample quanta; run WASM on the 4th quantum (512 samples)
    // and emit the first 128 denoised samples immediately (8 ms framing + 10.67 ms STFT = 18.67 ms).
    this.inBuf.set(input, this.inPos);
    this.inPos += QUANTUM;
    if (this.inPos >= this.hop) {
      this.inPos = 0;
      this.outPos = 0;
      this.frameFailed = !this.runFrame();
    }
    for (let i = 0; i < QUANTUM; i++) output[i] = this.outBuf[this.outPos + i];
    this.outPos += QUANTUM;
    for (let c = 1; c < outChs.length; c++) outChs[c].set(output);
    return true;
  }
}

registerProcessor('noise-voice-ns', NoiseVoiceNsProcessor);

// One render quantum of forward visibility with no extra buffering. The
// envelope reaches its target by the first offending sample and releases
// over ~80 ms. Meter feedback is based on actual attenuation, never RMS.
class PeakGuard {
  constructor() {
    this.gain = 1;
    this.release = Math.exp(-1 / (0.08 * sampleRate));
  }
  apply(source, dest) {
    let peak = 0;
    let peakAt = 0;
    let sanitize = false;
    for (let i = 0; i < source.length; i++) {
      if (!Number.isFinite(source[i])) { sanitize = true; continue; }
      const amplitude = Math.abs(source[i]);
      if (amplitude > peak) { peak = amplitude; peakAt = i; }
    }
    const ceiling = 0.96;
    if (!sanitize && peak <= ceiling && this.gain >= 0.99999) {
      this.gain = 1;
      if (source !== dest) dest.set(source);
      return false;
    }
    const target = peak > ceiling ? ceiling / peak : 1;
    const step = Math.min(0, target - this.gain) / (peakAt + 1);
    for (let i = 0; i < source.length; i++) {
      const sample = Number.isFinite(source[i]) ? source[i] : 0;
      this.gain = this.gain > target
        ? Math.max(target, this.gain + step)
        : target - (target - this.gain) * this.release;
      if (Math.abs(sample) * this.gain > ceiling) this.gain = ceiling / Math.abs(sample);
      dest[i] = sample * this.gain;
    }
    return peak > ceiling;
  }
}

// The outgoing path can never record or send PCM to the page.
class NoiseMicLimit extends AudioWorkletProcessor {
  constructor(options) {
    super();
    this.guard = new PeakGuard();
    this.report = !!options?.processorOptions?.report;
    this.cooldown = 0;
  }
  process(inputs, outputs) {
    const input = inputs[0]?.[0];
    if (!input) return true;
    if (this.guard.apply(input, outputs[0][0]) && this.report && this.cooldown <= 0) {
      this.port.postMessage('peak');
      this.cooldown = sampleRate;
    }
    this.cooldown -= input.length;
    return true;
  }
}
registerProcessor('noise-mic-limit', NoiseMicLimit);

// Only the private test opts into this processor. The ordinary meter has no
// take buffers. They arrive by transfer on Record and leave on completion.
class NoisePrivateTest extends NoiseVoiceNsProcessor {
  constructor() {
    super();
    this.silence = [[new Float32Array(QUANTUM)]];
    this.dry = new Float32Array(QUANTUM);
    this.cooldown = 0;
    this.dryGuard = new PeakGuard();
    this.wetGuard = new PeakGuard();
  }
  reportPeak(peak, frames) {
    if (peak && this.cooldown <= 0) {
      this.port.postMessage('peak');
      this.cooldown = sampleRate;
    }
    this.cooldown -= frames;
  }
  onMessage(msg) {
    if (msg.type === 'record' && this.ready) {
      // Start both paths cleanly, excluding any speech before the click.
      this.wasm._fe_reset(this.statePtr);
      this.inBuf.fill(0);
      this.outBuf.fill(0);
      this.inPos = this.outPos = this.overruns = 0;
      this.frameFailed = this.autoBypass = false;
      this.dryGuard.gain = this.wetGuard.gain = 1;
      this.take = msg;
      this.offset = 0;
    } else {
      if (msg.type === 'clear' || msg.type === 'destroy') this.take = null;
      super.onMessage(msg);
    }
  }
  process(inputs, outputs) {
    if (this.destroyed) return false;
    const input = inputs[0]?.[0];
    if (!input) return true;
    const output = outputs[0][0];
    const take = this.take;
    const monitorDry = this.bypass;
    if (monitorDry && !take && input.length === QUANTUM) {
      this.reportPeak(this.dryGuard.apply(input, output), input.length);
      return true;
    }
    // Exactly 240000 frames (1875 quanta) at 48 kHz. Flush the last frames
    // with zeros instead of feeding any audio after the consent window.
    const flush = take && this.offset >= take.dry.length;
    this.bypass = monitorDry && !take;
    super.process(flush ? this.silence : inputs, outputs);
    this.bypass = monitorDry;
    if (this.ready && (input.length !== QUANTUM || this.frameFailed || this.autoBypass)) {
      this.take = null;
      this.ready = false;
      this.port.postMessage({ type: 'unavailable' });
    }
    // Worklet input arrays are read-only by convention. Track the dry
    // signal independently of the model's output.
    if (!this.ready) {
      this.reportPeak(this.dryGuard.apply(input, output), input.length);
      return true;
    }
    const dry = this.dry;
    const dryPeak = this.dryGuard.apply(flush ? this.silence[0][0] : input, dry);
    const wetPeak = this.wetGuard.apply(output, output);
    if (this.take) {
      const { dry: before, wet: after, id } = this.take;
      if (!flush) before.set(dry, this.offset);
      // 512 samples of STFT delay and 384 of input framing for Tiny.
      const at = this.offset - (2 * this.hop - QUANTUM);
      if (at >= 0) after.set(output, at);
      this.offset += QUANTUM;
      if (at + QUANTUM === after.length) {
        this.take = null;
        this.port.postMessage({ type: 'take', id, dry: before, wet: after }, [before.buffer, after.buffer]);
      }
    }
    if (monitorDry) output.set(dry);
    this.reportPeak(monitorDry ? dryPeak : wetPeak, input.length);
    return true;
  }
}
registerProcessor('noise-private-test', NoisePrivateTest);

// A steady clock for the voice gate: one message every `period` samples,
// counted on the audio thread, which a hidden tab does not slow down (its
// timers run about once a second). It makes no sound and has no output.
class NoiseGateClock extends AudioWorkletProcessor {
  constructor(options) {
    super();
    this.period = Math.max(QUANTUM, options?.processorOptions?.period | 0 || 960);
    this.count = 0;
    this.stopped = false;
    this.port.onmessage = (event) => { if (event.data?.type === 'stop') this.stopped = true; };
  }

  process() {
    if (this.stopped) return false;
    this.count += QUANTUM;
    if (this.count >= this.period) {
      this.count -= this.period;
      this.port.postMessage(0);
    }
    return true;
  }
}

registerProcessor('noise-gate-clock', NoiseGateClock);
