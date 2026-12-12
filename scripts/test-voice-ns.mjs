// Unit test for the vendored FastEnhancer Tiny neural voice noise suppressor
// (`src/browser/voice-ns.mjs` + `assets/voice-ns/`).
// Runs a short 48 kHz synthetic noisy clip (broadband noise + voiced speech
// formant signal) through both the SIMD and scalar WASM modules and verifies
// that background noise energy drops sharply while speech-band energy stays.

import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createOfflineVoiceNs } from '../src/browser/voice-ns.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const ASSET_DIR = path.join(ROOT, 'assets', 'voice-ns');
const SR = 48000;

// Deterministic PRNG (Mulberry32) so the synthetic clip is reproducible.
function mulberry32(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6D2B79F5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

// Simple 2-pole resonant bandpass biquad to shape glottal harmonics into vowel formants.
function applyFormant(input, freq, bw) {
  const r = Math.exp(-Math.PI * bw / SR);
  const a1 = -2 * r * Math.cos(2 * Math.PI * freq / SR);
  const a2 = r * r;
  const gain = 1 - r;
  const out = new Float32Array(input.length);
  let y1 = 0, y2 = 0;
  for (let i = 0; i < input.length; i++) {
    const y = gain * input[i] - a1 * y1 - a2 * y2;
    y2 = y1; y1 = y;
    out[i] = y;
  }
  return out;
}

// Synthesize a 3.0 s clip at 48 kHz:
//   0.0 - 1.0 s: broadband noise only
//   1.0 - 2.2 s: speech-like voiced syllables (time-varying F0 + F1/F2/F3 formants) + noise
//   2.2 - 3.0 s: broadband noise only
function makeSyntheticNoisyClip() {
  const len = SR * 3;
  const rand = mulberry32(0x4E015E);
  const noise = new Float32Array(len);
  const glottal = new Float32Array(len);

  let phase = 0;
  for (let i = 0; i < len; i++) {
    const t = i / SR;
    // White-ish noise (approx Gaussian via sum of 3 uniforms)
    noise[i] = ((rand() + rand() + rand()) / 3 - 0.5) * 0.14;
    if (t >= 1.0 && t < 2.2) {
      // Natural-sounding pitch contour (135..175 Hz) with syllable envelope (~4 Hz)
      const f0 = 150 + 22 * Math.sin(2 * Math.PI * 1.3 * t);
      phase += f0 / SR;
      if (phase >= 1) phase -= 1;
      // Glottal sawtooth-like rich harmonic pulse
      const env = Math.pow(Math.max(0, Math.sin(Math.PI * ((t - 1.0) / 0.3))), 0.6);
      const pulse = (phase < 0.15 ? (phase / 0.15) : (1 - (phase - 0.15) / 0.85)) * 2 - 1;
      glottal[i] = pulse * env;
    }
  }
  // Three speech formants (F1=550 Hz, F2=1450 Hz, F3=2550 Hz)
  const f1 = applyFormant(glottal, 550, 90);
  const f2 = applyFormant(glottal, 1450, 120);
  const f3 = applyFormant(glottal, 2550, 160);
  const speech = new Float32Array(len);
  const noisy = new Float32Array(len);
  for (let i = 0; i < len; i++) {
    speech[i] = (f1[i] * 0.55 + f2[i] * 0.35 + f3[i] * 0.20) * 0.65;
    noisy[i] = speech[i] + noise[i];
  }
  return { speech, noise, noisy };
}

function rms(buf, startSec, endSec) {
  const s = Math.floor(startSec * SR), e = Math.floor(endSec * SR);
  let sum = 0;
  for (let i = s; i < e; i++) sum += buf[i] * buf[i];
  return Math.sqrt(sum / Math.max(1, e - s));
}

// Compute speech-band (300..3400 Hz) power via simple Goertzel / DFT over voiced window
function speechBandRms(buf, startSec, endSec) {
  const s = Math.floor(startSec * SR), e = Math.floor(endSec * SR);
  const seg = buf.subarray(s, e);
  // 2nd-order bandpass around 300..3400 Hz via cascade of 300 Hz HP + 3400 Hz LP
  const hpW = 2 * Math.PI * 300 / SR;
  const hpA = Math.sin(hpW) / Math.SQRT2;
  const hpA0 = 1 + hpA;
  const hb0 = ((1 + Math.cos(hpW)) / 2) / hpA0;
  const hb1 = (-(1 + Math.cos(hpW))) / hpA0;
  const hb2 = hb0;
  const ha1 = (-2 * Math.cos(hpW)) / hpA0;
  const ha2 = (1 - hpA) / hpA0;

  const lpW = 2 * Math.PI * 3400 / SR;
  const lpA = Math.sin(lpW) / Math.SQRT2;
  const lpA0 = 1 + lpA;
  const lb0 = ((1 - Math.cos(lpW)) / 2) / lpA0;
  const lb1 = (1 - Math.cos(lpW)) / lpA0;
  const lb2 = lb0;
  const la1 = (-2 * Math.cos(lpW)) / lpA0;
  const la2 = (1 - lpA) / lpA0;

  let hx1 = 0, hx2 = 0, hy1 = 0, hy2 = 0;
  let lx1 = 0, lx2 = 0, ly1 = 0, ly2 = 0;
  let sum = 0;
  for (let i = 0; i < seg.length; i++) {
    const x = seg[i];
    const h = hb0 * x + hb1 * hx1 + hb2 * hx2 - ha1 * hy1 - ha2 * hy2;
    hx2 = hx1; hx1 = x; hy2 = hy1; hy1 = h;
    const l = lb0 * h + lb1 * lx1 + lb2 * lx2 - la1 * ly1 - la2 * ly2;
    lx2 = lx1; lx1 = h; ly2 = ly1; ly1 = l;
    sum += l * l;
  }
  return Math.sqrt(sum / Math.max(1, seg.length));
}

const toDb = (ratio) => 20 * Math.log10(Math.max(ratio, 1e-12));

async function runVariant(name, wasmFile, simd, clip) {
  const wasmBytes = fs.readFileSync(path.join(ASSET_DIR, wasmFile));
  const weightBytes = fs.readFileSync(path.join(ASSET_DIR, 'fastenhancer-tiny.bin'));
  const ns = await createOfflineVoiceNs(wasmBytes, weightBytes, simd);
  assert.equal(ns.hop, 512, `${name}: expected 512-sample (10.67 ms) hop`);
  const out = ns.process(clip.noisy);
  ns.destroy();

  for (let i = 0; i < out.length; i++) {
    assert.ok(Number.isFinite(out[i]), `${name}: non-finite sample at ${i}`);
  }

  // Compensate for 512-sample (10.67 ms) algorithmic STFT delay when measuring windows
  const lagSec = 512 / SR;
  const noiseInPre = rms(clip.noisy, 0.25, 0.90);
  const noiseOutPre = rms(out, 0.25 + lagSec, 0.90 + lagSec);
  const noiseInPost = rms(clip.noisy, 2.35, 2.90);
  const noiseOutPost = rms(out, 2.35 + lagSec, 2.90 + lagSec);

  const preDropDb = toDb(noiseInPre / noiseOutPre);
  const postDropDb = toDb(noiseInPost / noiseOutPost);

  const speechClean = speechBandRms(clip.speech, 1.05, 2.15);
  const speechOut = speechBandRms(out, 1.05 + lagSec, 2.15 + lagSec);
  const speechRetainDb = toDb(speechOut / speechClean);

  const inSnrDb = toDb(speechClean / noiseInPre);
  const outSnrDb = toDb(speechOut / noiseOutPre);

  console.log(
    `${name.padEnd(8)} hop=${ns.hop} preNoiseDrop=${preDropDb.toFixed(1)}dB ` +
    `postNoiseDrop=${postDropDb.toFixed(1)}dB speechBandDelta=${speechRetainDb.toFixed(1)}dB ` +
    `SNR: ${inSnrDb.toFixed(1)}dB -> ${outSnrDb.toFixed(1)}dB`
  );

  assert.ok(preDropDb >= 15.0, `${name}: expected >= 15 dB pre-speech noise drop, got ${preDropDb.toFixed(1)} dB`);
  assert.ok(postDropDb >= 15.0, `${name}: expected >= 15 dB post-speech noise drop, got ${postDropDb.toFixed(1)} dB`);
  assert.ok(speechRetainDb >= -4.0 && speechRetainDb <= 3.0, `${name}: speech-band energy drifted too far (${speechRetainDb.toFixed(1)} dB)`);
  assert.ok(outSnrDb - inSnrDb >= 12.0, `${name}: expected >= 12 dB SNR improvement, got ${(outSnrDb - inSnrDb).toFixed(1)} dB`);
  return out;
}

const clip = makeSyntheticNoisyClip();
const outSimd = await runVariant('simd', 'fastenhancer-tiny-simd.wasm', true, clip);
const outScalar = await runVariant('scalar', 'fastenhancer-tiny-scalar.wasm', false, clip);

let maxDiff = 0;
for (let i = 0; i < outSimd.length; i++) {
  const d = Math.abs(outSimd[i] - outScalar[i]);
  if (d > maxDiff) maxDiff = d;
}
console.log(`SIMD vs scalar max sample diff: ${maxDiff.toExponential(2)}`);
assert.ok(maxDiff < 1e-3, `SIMD and scalar diverged: maxDiff=${maxDiff}`);
console.log('PASS: test-voice-ns');
