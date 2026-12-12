// Pure-Node check of the --scene-cuts painters and CLI guards in
// web-stream-throughput.mjs: the publisher function parses, both 'detailed'
// (default) and preserved 'lightweight' profiles repeat exactly and cut on
// schedule, detailed mode uses bounded-contrast counter-parallax layers rebuilt
// only on scene cuts (not every-frame white noise), contentHint matches
// --detail-hint, and the default content path and strict gates are unchanged.
// No browser or WebRTC.
//   node --test scripts/test-rc9-scene.mjs
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';

const SRC = new URL('./browser/web-stream-throughput.mjs', import.meta.url);
const OPEN = 'const pubStarted = await pubBrowser.evaluate(`';

function readSource() {
  return fs.readFileSync(SRC, 'utf8');
}

function publisherFunction() {
  const src = readSource();
  const start = src.indexOf(OPEN) + OPEN.length;
  const end = src.indexOf('})(${pubArgs})`);', start);
  assert.ok(start > OPEN.length && end > start, 'publisher evaluate block not found');
  return src.slice(start, end + 2);
}

function parseCliFlags(argv, env = {}) {
  const src = readSource();
  const start = src.indexOf('const motionRecovery =');
  const end = src.indexOf('function isRtpPacket', start);
  assert.ok(start > 0 && end > start, 'CLI parsing block not found');
  const block = src.slice(start, end);
  const fn = new Function(
    'process',
    `${block}\nreturn { motionRecovery, sceneCuts, sceneCutFrames, detailHint, sceneProfile };`,
  );
  return fn({ argv: ['node', 'web-stream-throughput.mjs', ...argv], env });
}

async function paintFrames(cfg, frames, { captureTrack = false } = {}) {
  const calls = [];
  const canvases = [];
  const makeCtx = (canvasId) => new Proxy({}, {
    get: (t, k) => (k in t ? t[k]
      : k === 'createImageData' ? (w, h) => ({ width: w, height: h, data: new Uint8ClampedArray(w * h * 4) })
      : k === 'createLinearGradient' ? () => ({ addColorStop: (...a) => calls.push([canvasId, 'stop', ...a]) })
      : (...a) => {
          const logged = a.map((v) => (v && typeof v === 'object' && '__canvasId' in v
            ? { canvas: v.__canvasId, w: v.width, h: v.height }
            : v && typeof v === 'object' && v.data instanceof Uint8ClampedArray
              ? { imageData: v.data.length, sample: Array.from(v.data.subarray(0, 16)), copy: new Uint8ClampedArray(v.data) }
              : v));
          calls.push([canvasId, k, ...logged]);
        }),
    set: (t, k, v) => {
      t[k] = v;
      calls.push([canvasId, 'set', k, v]);
      return true;
    },
  });
  const saved = {
    document: globalThis.document,
    window: globalThis.window,
    setInterval: globalThis.setInterval,
    RTCPeerConnection: globalThis.RTCPeerConnection,
  };
  let timer = null;
  let track = null;
  globalThis.document = {
    createElement: () => {
      const id = canvases.length;
      const el = {
        __canvasId: id,
        width: 0,
        height: 0,
        getContext: () => makeCtx(id),
        captureStream: () => {
          if (!captureTrack) throw new Error('stop');
          track = { kind: 'video', contentHint: '' };
          return { getVideoTracks: () => [track] };
        },
      };
      canvases.push(el);
      return el;
    },
  };
  globalThis.window = {};
  globalThis.setInterval = (f) => { timer = f; return 1; };
  if (captureTrack) {
    globalThis.RTCPeerConnection = function StopAfterHint() { throw new Error('stop_pc'); };
  }
  try {
    const fn = new Function('return ' + publisherFunction())();
    await assert.rejects(
      fn({ targetKbps: 2000, hardCuts: false, motionRecovery: false, ...cfg }),
      captureTrack ? /stop_pc/ : /stop/,
    );
    const frameBoundaries = [calls.length];
    for (let i = 1; i < frames; i++) {
      timer();
      frameBoundaries.push(calls.length);
    }
    // Strip raw Uint8ClampedArray copies from deterministic call signature string
    const signature = JSON.stringify(calls, (k, v) => (k === 'copy' ? undefined : v));
    return { calls, frameBoundaries, signature, canvases, stats: globalThis.window.__sceneStats, track };
  } finally {
    Object.assign(globalThis, saved);
  }
}

test('detailed scene-cut content (default) is reproducible and cuts every N frames', async () => {
  const a = await paintFrames({ sceneCutFrames: 60 }, 150);
  const b = await paintFrames({ sceneCutFrames: 60, sceneProfile: 'detailed' }, 150);
  assert.equal(a.signature, b.signature);
  assert.deepEqual(a.stats, { frames: 150, cuts: 2, cutFrames: 60, profile: 'detailed' });
  const c = await paintFrames({ sceneCutFrames: 30, sceneProfile: 'detailed' }, 150);
  assert.equal(c.stats.cuts, 4);
  assert.notEqual(a.signature, c.signature);
});

test('original lightweight scene-cut profile is preserved as repeatable comparison', async () => {
  const a = await paintFrames({ sceneCutFrames: 60, sceneProfile: 'lightweight' }, 150);
  const b = await paintFrames({ sceneCutFrames: 60, sceneProfile: 'lightweight' }, 150);
  const det = await paintFrames({ sceneCutFrames: 60, sceneProfile: 'detailed' }, 150);
  assert.equal(a.signature, b.signature);
  assert.deepEqual(a.stats, { frames: 150, cuts: 2, cutFrames: 60, profile: 'lightweight' });
  assert.notEqual(a.signature, det.signature);
  assert.ok(a.calls.some((c) => c[1] === 'set' && c[2] === 'globalCompositeOperation' && c[3] === 'overlay'));
  assert.ok(a.calls.some((c) => c[1] === 'set' && c[2] === 'globalAlpha' && c[3] === 0.3));
  const captions = a.calls.filter((c) => c[0] === 0 && c[1] === 'fillText').map((c) => c[2]);
  assert.equal(captions[0], 'scene 0 frame 0');
  assert.equal(captions[60], 'scene 1 frame 60');
});

test('detailed scene rebuilds textures only on cuts, keeps bounded contrast, and moves layers in counter-parallax', async () => {
  const r = await paintFrames({ sceneCutFrames: 60, sceneProfile: 'detailed' }, 125);
  // Canvas 0: main 1280x720, 1: unused paint cells, 2: shot 1600x900, 3: mid 1600x900, 4: tex 400x225, 5: cardAtlas 128x768
  assert.equal(r.canvases[2].width, 1600);
  assert.equal(r.canvases[2].height, 900);
  assert.equal(r.canvases[3].width, 1600);
  assert.equal(r.canvases[3].height, 900);
  assert.equal(r.canvases[4].width, 400);
  assert.equal(r.canvases[4].height, 225);
  assert.equal(r.canvases[5].width, 128);
  assert.equal(r.canvases[5].height, 768);

  // Offscreen putImageData must happen ONLY on scene-cut frames (0, 60, 120), never on interior frames.
  for (let f = 0; f < 125; f++) {
    const start = f === 0 ? 0 : r.frameBoundaries[f - 1];
    const end = r.frameBoundaries[f];
    const slice = r.calls.slice(start, end);
    const putCount = slice.filter((c) => c[1] === 'putImageData').length;
    if (f % 60 === 0) {
      assert.equal(putCount, 10, `expected 2 layer textures + 8 cards rebuilt on cut frame ${f}`);
    } else {
      assert.equal(putCount, 0, `unexpected per-frame ImageData rebuild on frame ${f}`);
    }
  }

  // Texture bytes on canvas 4 (400x225) must stay bounded within [50, 206] (not 0..255 white noise).
  const texPut = r.calls.find((c) => c[0] === 4 && c[1] === 'putImageData');
  assert.ok(texPut, 'expected texture putImageData call');
  const bytes = texPut[2].copy;
  let minRgb = 255, maxRgb = 0;
  for (let i = 0; i < bytes.length; i += 4) {
    for (let ch = 0; ch < 3; ch++) {
      const v = bytes[i + ch];
      if (v < minRgb) minRgb = v;
      if (v > maxRgb) maxRgb = v;
    }
    assert.equal(bytes[i + 3], 255);
  }
  assert.ok(minRgb >= 50 && maxRgb <= 206, `expected bounded micro-texture contrast in [50..206], got [${minRgb}..${maxRgb}]`);

  // Verify counter-moving parallax on main canvas (0): shot (canvas 2) moves +x while mid (canvas 3) moves -x.
  const shotDraws = r.calls.filter((c) => c[0] === 0 && c[1] === 'drawImage' && c[2]?.canvas === 2);
  const midDraws = r.calls.filter((c) => c[0] === 0 && c[1] === 'drawImage' && c[2]?.canvas === 3);
  const cardDraws = r.calls.filter((c) => c[0] === 0 && c[1] === 'drawImage' && c[2]?.canvas === 5);
  assert.equal(shotDraws.length, 125);
  assert.equal(midDraws.length, 125);
  assert.equal(cardDraws.length, 125 * 8);
  assert.ok(shotDraws[5][3] > shotDraws[0][3], 'base shot layer should pan right early in shot');
  assert.ok(midDraws[5][3] < midDraws[0][3], 'mid parallax layer should pan left in opposition');
  assert.ok(r.calls.some((c) => c[0] === 0 && c[1] === 'set' && c[2] === 'globalAlpha' && c[3] === 0.44));
});

test('detailed scene drawImage crops stay within bounds across long shots', async () => {
  const r = await paintFrames({ sceneCutFrames: 300, sceneProfile: 'detailed' }, 310);
  const mainDraws = r.calls.filter((c) => c[0] === 0 && c[1] === 'drawImage');
  assert.equal(mainDraws.length, 310 * 10); // shot + mid + 8 cards per frame
  for (const [, , src, sx, sy, sw, sh, dx, dy, dw, dh] of mainDraws) {
    assert.ok(sx >= 0 && sy >= 0, `negative source origin: ${sx},${sy}`);
    assert.ok(sx + sw <= src.w + 1e-6 && sy + sh <= src.h + 1e-6, `source crop overflow: ${sx}+${sw}>${src.w} or ${sy}+${sh}>${src.h}`);
    assert.ok(dx >= 0 && dy >= 0 && dx + dw <= 1280 && dy + dh <= 720, `dest rect overflow: ${dx},${dy},${dw},${dh}`);
  }
});

test('detail-hint sets track.contentHint to detail and defaults to motion', async () => {
  const det = await paintFrames({ sceneCutFrames: 60, sceneProfile: 'detailed', detailHint: true }, 1, { captureTrack: true });
  assert.equal(det.track.contentHint, 'detail');
  const mot = await paintFrames({ sceneCutFrames: 60, sceneProfile: 'detailed', detailHint: false }, 1, { captureTrack: true });
  assert.equal(mot.track.contentHint, 'motion');
});

test('default and hard-cut content do not use the scene painter', async () => {
  for (const hardCuts of [false, true]) {
    const r = await paintFrames({ sceneCutFrames: 0, hardCuts }, 3);
    assert.equal(r.stats, undefined);
    assert.ok(!r.signature.includes('fillText'));
  }
});

test('CLI flags validate --scene-profile, --detail-hint, and mode exclusivity', () => {
  assert.deepEqual(parseCliFlags([]), {
    motionRecovery: false,
    sceneCuts: false,
    sceneCutFrames: 60,
    detailHint: false,
    sceneProfile: 'detailed',
  });
  assert.deepEqual(parseCliFlags(['--scene-cuts', '--detail-hint']), {
    motionRecovery: false,
    sceneCuts: true,
    sceneCutFrames: 60,
    detailHint: true,
    sceneProfile: 'detailed',
  });
  assert.deepEqual(parseCliFlags(['--scene-cuts', '--detail-hint', '--scene-profile=lightweight', '--scene-cut-frames=45']), {
    motionRecovery: false,
    sceneCuts: true,
    sceneCutFrames: 45,
    detailHint: true,
    sceneProfile: 'lightweight',
  });
  assert.throws(() => parseCliFlags(['--scene-profile=lightweight']), /only for --scene-cuts/);
  assert.throws(() => parseCliFlags(['--scene-cuts', '--scene-profile=bogus']), /"detailed" or "lightweight"/);
  assert.throws(() => parseCliFlags(['--detail-hint']), /only for --scene-cuts/);
  assert.throws(() => parseCliFlags(['--scene-cuts', '--motion-recovery']), /separate content mode/);
  assert.throws(() => parseCliFlags(['--scene-cuts'], { NOISE_TEST_HARD_CUTS: '1' }), /separate content mode/);
  assert.throws(() => parseCliFlags(['--scene-cuts', '--scene-cut-frames=1']), /integer >= 2/);
});

test('web-stream-throughput negotiates shipping preferredCodecs (with RTX), L1T1, jitterBufferTarget, and keeps strict gates', () => {
  const src = readSource();
  assert.match(src, /preferredCodecs\('video', pick, true\)/);
  assert.match(src, /preferredCodecs\('video', cfg\.codec, false\)/);
  assert.match(src, /scalabilityMode = 'L1T1'/);
  assert.match(src, /jitterBufferTarget = 50/);
  assert.match(src, /peakSendMbps > 10\.0/);
  assert.match(src, /peakRecvMbps > 10\.0/);
  assert.match(src, /peakDecodedFps >= 10/);
  assert.match(src, /mBefore\.remb_kbps > 10000/);
  assert.match(src, /mBefore\.viewer_bwe_kbps > 10000/);
  assert.match(src, /mBefore\.relay_full_drops, 0/);
  assert.match(src, /lowSendMbps < 4\.5/);
  assert.match(src, /lowRecvMbps < 4\.5/);
  assert.match(src, /downDecodedFps >= 10/);
  assert.match(src, /resumedMs <= 1200/);
  assert.match(src, /steadyMs <= 1500/);
  assert.match(src, /if \(upgradeError\) throw upgradeError;/);
});
