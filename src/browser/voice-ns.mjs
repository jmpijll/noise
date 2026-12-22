// Client-side neural voice noise suppression (FastEnhancer Tiny, 48 kHz WASM).
// Loads the versioned WASM binary and model weights once per page and runs
// inference inside an AudioWorkletProcessor (`voice-ns-worklet.js`).

const EXPORT_MAP_SIMD = Object.freeze({
  _fe_init: 'h', _fe_weight_count: 'i', _malloc: 'j', _free: 'k',
  _fe_create: 'l', _fe_process: 'm', _fe_process_frame: 'n', _fe_process_buffered: 'o',
  _fe_get_input_ptr: 'p', _fe_get_output_ptr: 'q', _fe_process_inplace: 'r',
  _fe_set_hpf: 's', _fe_set_agc: 't', _fe_reset: 'u', _fe_destroy: 'v',
  _fe_get_hop_size: 'w', _fe_get_n_fft: 'x',
});

const EXPORT_MAP_SCALAR = Object.freeze({
  _fe_init: 'h', _fe_weight_count: 'i', _malloc: 'j', _fe_create: 'k',
  _free: 'l', _fe_process: 'm', _fe_process_frame: 'n', _fe_process_inplace: 'o',
  _fe_get_input_ptr: 'p', _fe_get_output_ptr: 'q', _fe_set_hpf: 'r',
  _fe_set_agc: 's', _fe_reset: 't', _fe_destroy: 'u', _fe_get_hop_size: 'v',
  _fe_get_n_fft: 'w',
});

// Minimal valid WASM module containing a v128.const instruction to test SIMD support.
const SIMD_PROBE = new Uint8Array([
  0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 123,
  3, 2, 1, 0, 10, 10, 1, 8, 0, 65, 0, 253, 15, 253, 98, 11,
]);

let simdSupported = null;
export function detectSimd() {
  if (simdSupported === null) {
    try { simdSupported = typeof WebAssembly === 'object' && WebAssembly.validate(SIMD_PROBE); }
    catch { simdSupported = false; }
  }
  return simdSupported;
}

export function voiceNsSupported() {
  return typeof WebAssembly === 'object'
    && typeof AudioWorkletNode === 'function'
    && typeof BaseAudioContext !== 'undefined'
    && 'audioWorklet' in BaseAudioContext.prototype;
}

export function exportMapFor(simd) {
  return simd ? EXPORT_MAP_SIMD : EXPORT_MAP_SCALAR;
}

let cachedAssets = null;
const registeredContexts = new WeakMap();

async function fetchBuffer(url) {
  const res = await fetch(url, { credentials: 'omit' });
  if (!res.ok) throw Error('Failed to fetch voice model asset: ' + res.status);
  return res.arrayBuffer();
}

export function loadVoiceNsAssets(baseUrl = import.meta.url) {
  cachedAssets ??= (async () => {
    const simd = detectSimd();
    const wasmFile = simd ? './fastenhancer-tiny-simd.wasm' : './fastenhancer-tiny-scalar.wasm';
    const [wasmBytes, weightBytes] = await Promise.all([
      fetchBuffer(new URL(wasmFile, baseUrl).href),
      fetchBuffer(new URL('./fastenhancer-tiny.bin', baseUrl).href),
    ]);
    return { wasmBytes, weightBytes, exportMap: exportMapFor(simd), simd };
  })().catch((err) => { cachedAssets = null; throw err; });
  return cachedAssets;
}

export function ensureWorkletRegistered(context, baseUrl = import.meta.url) {
  let pending = registeredContexts.get(context);
  if (!pending) {
    const workletUrl = new URL('./voice-ns-worklet.js', baseUrl).href;
    pending = context.audioWorklet.addModule(workletUrl).catch((err) => {
      registeredContexts.delete(context);
      throw err;
    });
    registeredContexts.set(context, pending);
  }
  return pending;
}

/**
 * Creates a ready-to-connect AudioWorkletNode running FastEnhancer Tiny at 48 kHz.
 * Returns `{ node, setBypass(bool), destroy(), hop }`.
 */
export async function createVoiceNsNode(context, { enabled = true, compare = false, baseUrl = import.meta.url, timeoutMs = 8000 } = {}) {
  if (!voiceNsSupported()) throw Error('AudioWorklet or WebAssembly is unavailable.');
  if (context.sampleRate !== 48000) throw Error('Voice noise suppression requires 48 kHz audio.');

  const [assets] = await Promise.all([
    loadVoiceNsAssets(baseUrl),
    ensureWorkletRegistered(context, baseUrl),
  ]);
  if (context.state === 'closed') throw Error('AudioContext closed before noise suppression initialized.');

  const node = new AudioWorkletNode(context, compare ? 'noise-private-test' : 'noise-voice-ns', {
    numberOfInputs: 1,
    numberOfOutputs: 1,
    channelCount: 1,
    channelCountMode: 'explicit',
    outputChannelCount: [1],
  });

  const wasmCopy = assets.wasmBytes.slice(0);
  const weightCopy = assets.weightBytes.slice(0);

  const hop = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      cleanup();
      reject(Error('Voice noise suppression timed out while initializing.'));
    }, timeoutMs);
    const onMessage = (event) => {
      const msg = event.data;
      if (msg?.type === 'ready') { cleanup(); resolve(msg.hop); }
      else if (msg?.type === 'error') { cleanup(); reject(Error(msg.message || 'Voice noise suppression failed.')); }
    };
    const onProcessorError = (event) => {
      cleanup();
      reject(Error(event?.message || 'Voice noise suppression processor error.'));
    };
    const cleanup = () => {
      clearTimeout(timer);
      node.port.removeEventListener('message', onMessage);
      node.removeEventListener('processorerror', onProcessorError);
    };
    node.port.addEventListener('message', onMessage);
    node.addEventListener('processorerror', onProcessorError);
    node.port.start?.();
    node.port.postMessage(
      { type: 'init', wasmBytes: wasmCopy, weightBytes: weightCopy, exportMap: assets.exportMap, bypass: !enabled },
      [wasmCopy, weightCopy],
    );
  }).catch((err) => {
    try { node.port.postMessage({ type: 'destroy' }); } catch {}
    try { node.disconnect(); } catch {}
    throw err;
  });

  let destroyed = false;
  return {
    node,
    hop,
    setBypass(value) {
      if (!destroyed) node.port.postMessage({ type: 'bypass', value: !!value });
    },
    destroy() {
      if (destroyed) return;
      destroyed = true;
      try { node.port.postMessage({ type: 'destroy' }); } catch {}
      try { node.disconnect(); } catch {}
    },
  };
}

/**
 * A tick every `periodMs` from the audio thread, for the voice gate: a hidden
 * tab slows setInterval to about once a second, but not this. `source` is
 * any node of the context's graph (it is only listened to for a place in the
 * graph; nothing is changed or heard). Resolves `{ stop() }`.
 */
export async function createGateClock(context, source, onTick, periodMs = 20) {
  if (typeof AudioWorkletNode !== 'function' || !context?.audioWorklet) throw Error('AudioWorklet is unavailable.');
  await ensureWorkletRegistered(context);
  if (context.state === 'closed') throw Error('AudioContext closed before the gate clock started.');
  const node = new AudioWorkletNode(context, 'noise-gate-clock', {
    numberOfInputs: 1,
    numberOfOutputs: 0,
    processorOptions: { period: Math.round(context.sampleRate * periodMs / 1000) },
  });
  node.port.onmessage = () => onTick();
  source.connect(node);
  return {
    stop() {
      node.port.onmessage = null;
      try { node.port.postMessage({ type: 'stop' }); } catch {}
      try { source.disconnect(node); } catch {}
    },
  };
}

/**
 * Synchronous/offline WASM runner for unit testing and diagnostics (Node.js or browser).
 */
export async function createOfflineVoiceNs(wasmBytes, weightBytes, simd = true) {
  const exportMap = exportMapFor(simd);
  const mod = await WebAssembly.compile(wasmBytes);
  const imports = {};
  for (const imp of WebAssembly.Module.imports(mod)) {
    imports[imp.module] ??= {};
    if (imp.kind === 'function') imports[imp.module][imp.name] = () => 0;
  }
  const instance = await WebAssembly.instantiate(mod, imports);
  const memory = Object.values(instance.exports).find((v) => v instanceof WebAssembly.Memory);
  const wasm = {};
  for (const [name, key] of Object.entries(exportMap)) wasm[name] = instance.exports[key];

  const wLen = weightBytes.byteLength;
  const wPtr = wasm._malloc(wLen);
  new Uint8Array(memory.buffer).set(new Uint8Array(weightBytes), wPtr);
  let statePtr = 0;
  try { statePtr = wasm._fe_init(0, wPtr, wLen); }
  finally { wasm._free(wPtr); }
  if (!statePtr) throw Error('fe_init failed');

  const hop = wasm._fe_get_hop_size(statePtr);
  const inPtr = wasm._fe_get_input_ptr(statePtr);
  const outPtr = wasm._fe_get_output_ptr(statePtr);

  return {
    hop,
    process(samples) {
      const n = samples.length;
      const padded = Math.ceil(n / hop) * hop;
      const out = new Float32Array(padded);
      const frame = new Float32Array(hop);
      for (let off = 0; off < padded; off += hop) {
        frame.fill(0);
        const avail = Math.min(hop, n - off);
        if (avail > 0) frame.set(samples.subarray(off, off + avail), 0);
        new Float32Array(memory.buffer).set(frame, inPtr >> 2);
        wasm._fe_process_inplace(statePtr);
        out.set(new Float32Array(memory.buffer).subarray(outPtr >> 2, (outPtr >> 2) + hop), off);
      }
      return out.subarray(0, n);
    },
    destroy() {
      if (statePtr) { wasm._fe_destroy(statePtr); statePtr = 0; }
    },
  };
}
