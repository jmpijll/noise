// Headless browser->browser WebRTC throughput, live cap updates & loss-recovery verification (rc.8 P8-R / rc.9).
// Proves:
// 1. Answer SDP separates startup bitrate (2 Mbps) from negotiated ceiling headroom (>=20 Mbps).
// 2. A live upgrade from 2 to 20 Mbps via setParameters + set_publication ramps above 10 Mbps
//    on loopback with live decoded cadence, 1280x720 dimensions, and health overview metrics.
// 3. A live downgrade from 20 to 2 Mbps actually lowers live sent/received payload while keeping
//    decoded cadence and dimensions healthy.
// 4. A short (100 ms) UDP RTP loss burst recovers within ~1 s instead of freezing.
// Content modes (default unchanged): NOISE_TEST_HARD_CUTS=1 paints full-frame
// random noise every frame (pathological); --motion-recovery tests the motion
// policy; --scene-cuts paints a seeded synthetic scene with a hard cut every 60
// frames (--scene-cut-frames=N to change; --detail-hint sets contentHint
// 'detail'; --scene-profile=detailed|lightweight selects the representative
// multi-layer fine-detail load [default] or the original lightweight comparison
// scene), under the same fixed-size phase 1-3 gates.
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import dgram from 'node:dgram';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { pickFreeUdpPort, pickLocalRtcIp } from '../test-browser-media.mjs';

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const motionRecovery = process.argv.includes('--motion-recovery');
const sceneCuts = process.argv.includes('--scene-cuts');
const sceneCutArg = process.argv.find((a) => a.startsWith('--scene-cut-frames='));
const sceneCutFrames = sceneCutArg ? Number(sceneCutArg.split('=')[1]) : 60;
if (sceneCuts && (motionRecovery || process.env.NOISE_TEST_HARD_CUTS === '1')) {
  throw new Error('--scene-cuts is a separate content mode; do not combine it with --motion-recovery or NOISE_TEST_HARD_CUTS=1');
}
const detailHint = process.argv.includes('--detail-hint');
if (detailHint && !sceneCuts) throw new Error('--detail-hint is only for --scene-cuts runs');
const sceneProfileArg = process.argv.find((a) => a.startsWith('--scene-profile='));
const sceneProfile = sceneProfileArg ? sceneProfileArg.split('=')[1] : 'detailed';
if (sceneProfileArg && !sceneCuts) throw new Error('--scene-profile is only for --scene-cuts runs');
if (sceneProfile !== 'detailed' && sceneProfile !== 'lightweight') {
  throw new Error('--scene-profile must be "detailed" or "lightweight"');
}
if (!Number.isInteger(sceneCutFrames) || sceneCutFrames < 2) throw new Error('--scene-cut-frames must be an integer >= 2');

function isRtpPacket(buf) {
  return buf.length >= 12 && (buf[0] & 0xc0) === 0x80 && !(buf[1] >= 192 && buf[1] <= 223);
}

// Per-client-endpoint UDP forwarder so ICE-lite sees a distinct source port for
// each browser while allowing deterministic RTP loss-burst injection.
async function startUdpProxy(bindIp, listenPort, targetHost, targetPort) {
  const sockOpts = { type: 'udp4', recvBufferSize: 4 * 1024 * 1024, sendBufferSize: 4 * 1024 * 1024 };
  const front = dgram.createSocket(sockOpts);
  const peers = new Map();
  const state = { dropRtp: false, droppedRtp: 0, forwarded: 0 };

  front.on('message', (msg, rinfo) => {
    const key = `${rinfo.address}:${rinfo.port}`;
    let entry = peers.get(key);
    if (!entry) {
      const up = dgram.createSocket(sockOpts);
      const queued = [];
      entry = { up, rinfo, ready: false, queued };
      peers.set(key, entry);
      up.on('message', (reply) => {
        if (state.dropRtp && isRtpPacket(reply)) {
          state.droppedRtp++;
          return;
        }
        state.forwarded++;
        front.send(reply, rinfo.port, rinfo.address);
      });
      up.bind(0, bindIp, () => {
        entry.ready = true;
        for (const pkt of entry.queued) {
          state.forwarded++;
          up.send(pkt, targetPort, targetHost);
        }
        entry.queued.length = 0;
      });
    }
    if (state.dropRtp && isRtpPacket(msg)) {
      state.droppedRtp++;
      return;
    }
    if (!entry.ready) {
      entry.queued.push(Buffer.from(msg));
      return;
    }
    state.forwarded++;
    entry.up.send(msg, targetPort, targetHost);
  });

  await new Promise((resolve, reject) => {
    front.once('error', reject);
    front.bind(listenPort, bindIp, resolve);
  });

  return {
    state,
    close() {
      for (const { up } of peers.values()) {
        try { up.close(); } catch {}
      }
      peers.clear();
      try { front.close(); } catch {}
    },
  };
}

async function rpc(origin, pin, session, area, command) {
  const r = await fetch(`${origin}/api/v1/request`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Noise-Server-Pin': pin },
    body: JSON.stringify({ session, request: { area, command } }),
  });
  const body = await r.json();
  if (!body.ok) throw new Error(`${area} failed: ${body.error}`);
  return body.result;
}

installCleanup();
const binary = process.env.NOISE_TEST_SERVER_BINARY;
const rtcIp = pickLocalRtcIp();
const rtcPort = await pickFreeUdpPort();
const proxyPort = await pickFreeUdpPort();
const proxy = await startUdpProxy(rtcIp, proxyPort, rtcIp, rtcPort);

const h = await startDevUi({
  binary,
  port: 0,
  seed: 'empty',
  voice: false,
  sessionFile: false,
  log: () => {},
  env: {
    NOISE_RTC_ADDR: `${rtcIp}:${rtcPort}`,
    NOISE_RTC_PUBLIC_ADDR: `${rtcIp}:${proxyPort}`,
    NOISE_VIDEO_BUDGET_KBPS: '100000',
  },
});

let pubBrowser;
let viewBrowser;
try {
  // Invite a second member so publisher and viewer are distinct sessions.
  const ownerToken = h.members.jamie.token;
  const inv = await h.invite('jamie', { maxUses: 1 });
  const viewerToken = crypto.randomBytes(32).toString('base64url');
  await h.api(null, 'account', {
    op: 'join',
    invite: inv.invite,
    join_secret: viewerToken,
    display_name: 'Viewer',
  });
  const channel = h.channels.voice;

  // Launch headless Chromium/Edge peers (disableGpu keeps owner's PC GPU untouched).
  pubBrowser = await launchBrowser({ label: 'p8r-pub', disableGpu: true, profileRoot: h.profiles });
  viewBrowser = await launchBrowser({ label: 'p8r-view', disableGpu: true, profileRoot: h.profiles });
  await pubBrowser.navigate(h.origin + '/client/');
  await viewBrowser.navigate(h.origin + '/client/');

  const pubArgs = JSON.stringify({
    origin: h.origin,
    pin: h.pin,
    session: ownerToken,
    channel,
    track: 11,
    targetKbps: 2000,
    hardCuts: motionRecovery || process.env.NOISE_TEST_HARD_CUTS === '1',
    motionRecovery,
    sceneCutFrames: sceneCuts ? sceneCutFrames : 0,
    sceneProfile: sceneCuts ? sceneProfile : null,
    detailHint,
  });

  // Start high-entropy 1280x720@30 video publisher requesting 2 Mbps initially,
  // then step up to 20 Mbps and back down to verify negotiated cap updates.
  const pubStarted = await pubBrowser.evaluate(`(async (cfg) => {
    const canvas = document.createElement('canvas');
    canvas.width = 1280;
    canvas.height = 720;
    const ctx = canvas.getContext('2d');
    // Change one textured band per frame. A full hard cut every 33 ms
    // overwhelms software encoders at 2 Mbps and prevents temporal prediction.
    const cells = document.createElement('canvas');
    cells.width = cfg.hardCuts ? 320 : 160;
    cells.height = cfg.hardCuts ? 180 : 90;
    const small = cells.getContext('2d');
    const img = small.createImageData(cells.width, cells.height);
    const u32 = new Uint32Array(img.data.buffer);
    ctx.imageSmoothingEnabled = false;
    let seed = 0x12345678;
    u32.fill(0xff171619);
    window.__easeMotion = () => {
      cfg.hardCuts = false;
      u32.fill(0xff171619);
    };
    const paint = () => {
      // Only a fifth of the scene changes. The other four fifths stay
      // static so a keyframe can also fit in a low-rate sender's budget.
      const end = cfg.hardCuts ? u32.length : u32.length / 5;
      for (let i = 0; i < end; i++) {
        seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5;
        // Bounded contrast lets the encoder quantize texture at low rates
        // instead of having to throw away nearly every frame to meet 2 Mbps.
        u32[i] = cfg.hardCuts ? (seed | 0xff000000) >>> 0 : ((seed & 0x7f7f7f) + 0xff303030) >>> 0;
      }
      small.putImageData(img, 0, 0);
      ctx.drawImage(cells, 0, 0, canvas.width, canvas.height);
    };
    // Opt-in representative content: every frame is a pure function of its
    // index (seeded xorshift), so runs repeat exactly. Every sceneCutFrames
    // frames the shot is replaced by a new seeded scene.
    // - 'detailed' (default): two pre-rendered bounded-contrast fine-textured
    //   1600x900 layers moving in counter-parallax with gentle bounded zoom
    //   plus eight crisp moving UI/telemetry cards and a status bar. Defeats
    //   single-vector scroll ME at OpenH264's SCREEN_CONTENT_REAL_TIME QP floor
    //   while remaining highly compressible at 2 Mbps (unlike white noise).
    // - 'lightweight': preserves the original single-layer rigid-pan scene as a
    //   repeatable comparison baseline.
    const scene = cfg.sceneCutFrames > 0 && (() => {
      const profile = cfg.sceneProfile === 'lightweight' ? 'lightweight' : 'detailed';
      const shot = document.createElement('canvas');
      shot.width = 1600;
      shot.height = 900;
      const sctx = shot.getContext('2d');
      const rng = (s) => () => { s ^= s << 13; s ^= s >>> 17; s ^= s << 5; return (s >>> 0) / 4294967296; };
      const stats = window.__sceneStats = { frames: 0, cuts: 0, cutFrames: cfg.sceneCutFrames, profile };
      if (profile === 'lightweight') {
        const grain = document.createElement('canvas');
        grain.width = 400;
        grain.height = 225;
        const gctx = grain.getContext('2d');
        const grainImg = gctx.createImageData(grain.width, grain.height);
        const sprite = document.createElement('canvas');
        sprite.width = sprite.height = 96;
        const pctx = sprite.getContext('2d');
        let sprites = [];
        const build = (n) => {
          const r = rng((0x9e3779b9 ^ Math.imul(n + 1, 0x85ebca6b)) | 1);
          const hue = Math.floor(r() * 360);
          const bg = sctx.createLinearGradient(0, 0, shot.width, shot.height);
          bg.addColorStop(0, 'hsl(' + hue + ' 45% 22%)');
          bg.addColorStop(1, 'hsl(' + ((hue + 140) % 360) + ' 50% 58%)');
          sctx.fillStyle = bg;
          sctx.fillRect(0, 0, shot.width, shot.height);
          for (let i = 0; i < 48; i++) {
            sctx.fillStyle = 'hsl(' + Math.floor(r() * 360) + ' ' + (30 + Math.floor(r() * 50)) + '% ' + (20 + Math.floor(r() * 60)) + '%)';
            const x = r() * shot.width, y = r() * shot.height, w = 30 + r() * 260, h = 20 + r() * 200;
            if (r() < 0.5) sctx.fillRect(x, y, w, h);
            else { sctx.beginPath(); sctx.ellipse(x, y, w / 2, h / 2, r() * Math.PI, 0, Math.PI * 2); sctx.fill(); }
          }
          // Bounded-amplitude film grain, smoothed when upscaled: texture an
          // encoder must spend bits on, unlike the full-range per-frame noise.
          const g32 = new Uint32Array(grainImg.data.buffer);
          for (let i = 0; i < g32.length; i++) {
            const v = 96 + Math.floor(r() * 64);
            g32[i] = (0xff << 24 | v << 16 | v << 8 | v) >>> 0;
          }
          gctx.putImageData(grainImg, 0, 0);
          sctx.save();
          sctx.globalAlpha = 0.3;
          sctx.globalCompositeOperation = 'overlay';
          sctx.imageSmoothingEnabled = true;
          sctx.drawImage(grain, 0, 0, shot.width, shot.height);
          sctx.restore();
          sprites = Array.from({ length: 8 }, () => ({
            x: r() * 1184, y: r() * 576, dx: (3 + r() * 8) * (r() < 0.5 ? -1 : 1), dy: (3 + r() * 8) * (r() < 0.5 ? -1 : 1),
            sx: Math.floor(r() * 304), sy: Math.floor(r() * 129),
          }));
          pctx.drawImage(grain, 0, 0, 96, 96, 0, 0, 96, 96);
          pctx.fillStyle = 'hsl(' + ((hue + 60) % 360) + ' 70% 50% / 0.6)';
          pctx.fillRect(0, 0, 96, 96);
        };
        return () => {
          const f = stats.frames++;
          const shotIndex = Math.floor(f / cfg.sceneCutFrames);
          if (f % cfg.sceneCutFrames === 0) {
            build(shotIndex);
            if (f > 0) stats.cuts++;
          }
          const local = f % cfg.sceneCutFrames;
          const px = (local * 4) % 320;
          const py = 90 + Math.round(60 * Math.sin(local / 45));
          ctx.drawImage(shot, px, py, 1280, 720, 0, 0, 1280, 720);
          for (const s of sprites) {
            const t = local;
            let x = s.x + s.dx * t, y = s.y + s.dy * t;
            x = Math.abs(((x % 2368) + 2368) % 2368); if (x > 1184) x = 2368 - x;
            y = Math.abs(((y % 1152) + 1152) % 1152); if (y > 576) y = 1152 - y;
            ctx.drawImage(sprite, x, y);
          }
          ctx.fillStyle = '#101014';
          ctx.fillRect(0, 680, 1280, 40);
          ctx.fillStyle = '#e8e8f0';
          ctx.font = '24px monospace';
          ctx.fillText('scene ' + shotIndex + ' frame ' + f, 16, 708);
        };
      }

      const mid = document.createElement('canvas');
      mid.width = 1600;
      mid.height = 900;
      const mctx = mid.getContext('2d');
      const tex = document.createElement('canvas');
      tex.width = 400;
      tex.height = 225;
      const tctx = tex.getContext('2d');
      const texImg = tctx.createImageData(tex.width, tex.height);
      const t32 = new Uint32Array(texImg.data.buffer);
      const cardW = 128, cardH = 96, cardCount = 8, vpH = 680;
      const cardAtlas = document.createElement('canvas');
      cardAtlas.width = cardW;
      cardAtlas.height = cardH * cardCount;
      const cctx = cardAtlas.getContext('2d');
      const cardImg = cctx.createImageData(cardW, cardH);
      const c32 = new Uint32Array(cardImg.data.buffer);
      const bounce = (v, max) => {
        if (max <= 0) return 0;
        const p = 2 * max;
        const m = ((v % p) + p) % p;
        return m > max ? p - m : m;
      };
      const buildLayer = (lctx, r, baseHue, sat, lightA, lightB, gridStep) => {
        const bg = lctx.createLinearGradient(0, 0, shot.width, shot.height);
        bg.addColorStop(0, 'hsl(' + baseHue + ' ' + sat + '% ' + lightA + '%)');
        bg.addColorStop(1, 'hsl(' + ((baseHue + 140) % 360) + ' ' + (sat + 5) + '% ' + lightB + '%)');
        lctx.fillStyle = bg;
        lctx.fillRect(0, 0, shot.width, shot.height);
        for (let i = 0; i < 36; i++) {
          lctx.fillStyle = 'hsl(' + Math.floor(r() * 360) + ' ' + (32 + Math.floor(r() * 48)) + '% ' + (22 + Math.floor(r() * 54)) + '%)';
          const x = r() * shot.width, y = r() * shot.height, w = 32 + r() * 220, h = 24 + r() * 170;
          if (r() < 0.5) lctx.fillRect(x, y, w, h);
          else { lctx.beginPath(); lctx.ellipse(x, y, w / 2, h / 2, r() * Math.PI, 0, Math.PI * 2); lctx.fill(); }
        }
        // Crisp 4x4 bounded-contrast surface texture (half-range 60 at 0.52 alpha
        // -> ~+/-31 effective variation): survives QP 26 detail mode while
        // quantizing cleanly at 2 Mbps.
        for (let i = 0; i < t32.length; i++) {
          const lum = 128 + Math.round((r() - 0.5) * 120);
          const chr = Math.round((r() - 0.5) * 36);
          const rv = Math.max(0, Math.min(255, lum + chr));
          const gv = Math.max(0, Math.min(255, lum));
          const bv = Math.max(0, Math.min(255, lum - chr));
          t32[i] = (0xff000000 | (bv << 16) | (gv << 8) | rv) >>> 0;
        }
        tctx.putImageData(texImg, 0, 0);
        lctx.save();
        lctx.globalAlpha = 0.52;
        lctx.imageSmoothingEnabled = false;
        lctx.drawImage(tex, 0, 0, shot.width, shot.height);
        lctx.fillStyle = 'rgba(224, 228, 236, 0.14)';
        for (let x = 0; x < shot.width; x += gridStep) lctx.fillRect(x, 0, 1, shot.height);
        for (let y = 0; y < shot.height; y += gridStep) lctx.fillRect(0, y, shot.width, 1);
        lctx.restore();
      };
      let cards = [];
      const build = (n) => {
        const r = rng((0x9e3779b9 ^ Math.imul(n + 1, 0x85ebca6b)) | 1);
        const hue = Math.floor(r() * 360);
        buildLayer(sctx, r, hue, 45, 22, 54, 24);
        buildLayer(mctx, r, (hue + 95) % 360, 48, 28, 58, 32);
        cards = Array.from({ length: cardCount }, (_, idx) => {
          const x = r() * (canvas.width - cardW);
          const y = r() * (vpH - cardH);
          const dx = (4 + r() * 7) * (r() < 0.5 ? -1 : 1);
          const dy = (3 + r() * 6) * (r() < 0.5 ? -1 : 1);
          const br = 54 + Math.floor(r() * 58);
          const bg = 54 + Math.floor(r() * 58);
          const bb = 62 + Math.floor(r() * 64);
          const border = (0xff000000 | (228 << 16) | (216 << 8) | 212) >>> 0;
          const header = (0xff000000 | (Math.min(255, bb + 26) << 16) | (Math.min(255, bg + 22) << 8) | Math.min(255, br + 22)) >>> 0;
          const body = (0xff000000 | (bb << 16) | (bg << 8) | br) >>> 0;
          for (let py = 0; py < cardH; py++) {
            const textRow = py >= 16 && (py % 8) >= 2 && (py % 8) <= 6;
            const rowOff = py * cardW;
            for (let px = 0; px < cardW; px++) {
              if (px < 2 || py < 2 || px >= cardW - 2 || py >= cardH - 2) c32[rowOff + px] = border;
              else if (py < 14) c32[rowOff + px] = header;
              else if (textRow && px >= 6 && px < cardW - 6 && (px % 4) < 3) {
                const d = Math.round((r() - 0.5) * 76);
                const rv = Math.max(16, Math.min(244, br + d));
                const gv = Math.max(16, Math.min(244, bg + d));
                const bv = Math.max(16, Math.min(244, bb + d));
                c32[rowOff + px] = (0xff000000 | (bv << 16) | (gv << 8) | rv) >>> 0;
              } else c32[rowOff + px] = body;
            }
          }
          cctx.putImageData(cardImg, 0, idx * cardH);
          return { x, y, dx, dy };
        });
      };
      return () => {
        const f = stats.frames++;
        const shotIndex = Math.floor(f / cfg.sceneCutFrames);
        if (f % cfg.sceneCutFrames === 0) {
          build(shotIndex);
          if (f > 0) stats.cuts++;
        }
        const local = f % cfg.sceneCutFrames;
        const zoom = 1.04 + 0.04 * Math.sin(local / 22);
        const srcW = canvas.width / zoom;
        const srcH = vpH / zoom;
        const px1 = bounce(local * 3.5, shot.width - srcW);
        const py1 = bounce((shot.height - srcH) * 0.4 + local * 1.4, shot.height - srcH);
        ctx.imageSmoothingEnabled = true;
        ctx.globalAlpha = 1;
        ctx.drawImage(shot, px1, py1, srcW, srcH, 0, 0, canvas.width, vpH);
        const maxPx2 = mid.width - canvas.width;
        const maxPy2 = mid.height - vpH;
        const px2 = maxPx2 - bounce(local * 4.5, maxPx2);
        const py2 = maxPy2 - bounce(maxPy2 * 0.3 + local * 2.1, maxPy2);
        ctx.globalAlpha = 0.44;
        ctx.drawImage(mid, px2, py2, canvas.width, vpH, 0, 0, canvas.width, vpH);
        ctx.globalAlpha = 1;
        for (let i = 0; i < cards.length; i++) {
          const c = cards[i];
          const x = Math.round(bounce(c.x + c.dx * local, canvas.width - cardW));
          const y = Math.round(bounce(c.y + c.dy * local, vpH - cardH));
          ctx.drawImage(cardAtlas, 0, i * cardH, cardW, cardH, x, y, cardW, cardH);
        }
        ctx.fillStyle = '#101014';
        ctx.fillRect(0, vpH, canvas.width, canvas.height - vpH);
        ctx.fillStyle = '#3a4658';
        ctx.fillRect(920, 694, 340, 12);
        ctx.fillStyle = '#7cd4ff';
        ctx.fillRect(920, 694, Math.round(340 * ((local + 1) / cfg.sceneCutFrames)), 12);
        ctx.fillStyle = '#e8e8f0';
        ctx.font = '24px monospace';
        ctx.fillText('scene ' + shotIndex + ' frame ' + f + ' [detailed]', 16, 708);
      };
    })();
    const draw = scene || paint;
    draw();
    window.__paintTimer = setInterval(draw, 33);
    const stream = canvas.captureStream(30);
    const [track] = stream.getVideoTracks();
    // The product's fixed-resolution (detail) share sets contentHint
    // 'detail'; this harness historically uses 'motion'. --detail-hint
    // (scene mode only) matches the product for the detail-floor question.
    track.contentHint = cfg.detailHint ? 'detail' : 'motion';

    const pc = window.__pubPc = new RTCPeerConnection({ bundlePolicy: 'max-bundle' });
    const tx = pc.addTransceiver(track, {
      direction: 'sendonly',
      sendEncodings: [{ maxBitrate: cfg.targetKbps * 1000, maxFramerate: 30, scaleResolutionDownBy: 1, priority: 'high', networkPriority: 'high' }],
    });
    const caps = RTCRtpSender.getCapabilities('video')?.codecs || [];
    const { preferredCodecs } = await import('/client/room-media.mjs');
    const pick = cfg.motionRecovery
      ? await (await import('/client/screen-share.mjs')).chooseVideoCodec('auto', {
          height: 720, fps: 30, bitrate: cfg.targetKbps * 1000, maintainFps: true,
        })
      : ['h264', 'vp8'].find((c) => caps.some((x) => x.mimeType.toLowerCase() === 'video/' + c));
    // Match the shipping client's codec preference list so video/rtx stays
    // negotiated for NACK retransmission and RTX bandwidth probing.
    const allowed = preferredCodecs('video', pick, true);
    tx.setCodecPreferences(allowed);
    await pc.setLocalDescription(await pc.createOffer());
    const gatherEnd = performance.now() + 5000;
    while (pc.iceGatheringState !== 'complete' && performance.now() < gatherEnd) {
      await new Promise((r) => setTimeout(r, 25));
    }
    const r = await fetch(cfg.origin + '/api/v1/request', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Noise-Server-Pin': cfg.pin },
      body: JSON.stringify({
        session: cfg.session,
        request: {
          area: 'rtc',
          command: {
            channel: cfg.channel,
            sdp: pc.localDescription.sdp,
            tracks: [{ mid: tx.mid, track: cfg.track, kind: 'video', direction: 'publish', codec: pick }],
            video_target_kbps: cfg.targetKbps,
          },
        },
      }),
    });
    const body = await r.json();
    if (!body.ok) throw new Error('pub rtc failed: ' + body.error);
    await pc.setRemoteDescription({ type: 'answer', sdp: body.result.sdp });
    const applySenderParams = async (useScalability) => {
      const params = tx.sender.getParameters();
      params.degradationPreference = cfg.motionRecovery ? 'maintain-framerate' : 'maintain-resolution';
      if (params.encodings?.[0]) {
        params.encodings[0].maxBitrate = cfg.targetKbps * 1000;
        params.encodings[0].maxFramerate = 30;
        if (useScalability) params.encodings[0].scalabilityMode = 'L1T1';
      }
      await tx.sender.setParameters(params);
    };
    try { await applySenderParams(true); }
    catch { await applySenderParams(false); }
    const connEnd = performance.now() + 8000;
    while (pc.connectionState !== 'connected' && performance.now() < connEnd) {
      await new Promise((r) => setTimeout(r, 40));
    }
    if (pc.connectionState !== 'connected') throw new Error('pub not connected: ' + pc.connectionState);
    if (cfg.motionRecovery || cfg.detailHint) {
      const { ScreenShare } = await import('/client/screen-share.mjs');
      const share = Object.create(ScreenShare.prototype);
      share.draw = () => {};
      share.active = { peer: { pc }, stream, codec: pick, options: { maintainFps: cfg.motionRecovery, resolution: 720, fps: 30 } };
      window.__motionState = () => ({
        scale: tx.sender.getParameters().encodings[0].scaleResolutionDownBy || 1,
        starved: share.active.motionStarved, healthy: share.active.motionHealthy,
        fps: share.active.metrics?.fps,
      });
      share.watchQuality(share.active);
    }
    const sdp = body.result.sdp;
    const asMatch = /^b=AS:([0-9]+)/m.exec(sdp);
    const maxMatch = /x-google-max-bitrate=([0-9]+)/.exec(sdp);
    return {
      codec: pick,
      sdpHasStart: sdp.includes('x-google-start-bitrate=' + cfg.targetKbps),
      bAsKbps: asMatch ? Number(asMatch[1]) : 0,
      maxBitrateKbps: maxMatch ? Number(maxMatch[1]) : 0,
    };
  })(${pubArgs})`);
  assert.ok(pubStarted.sdpHasStart, 'answer SDP should advertise startup x-google-start-bitrate=2000: ' + JSON.stringify(pubStarted));
  assert.ok(pubStarted.bAsKbps >= 20000, 'answer SDP b=AS should preserve upgrade headroom >=20000 kbps: ' + JSON.stringify(pubStarted));
  assert.ok(pubStarted.maxBitrateKbps >= 20000, 'answer SDP x-google-max-bitrate should preserve upgrade headroom >=20000 kbps: ' + JSON.stringify(pubStarted));
  if (sceneCuts) console.log('content: --scene-cuts, profile ' + sceneProfile + ', hard cut every ' + sceneCutFrames + ' painted frames, contentHint ' + (detailHint ? 'detail' : 'motion'));
  console.log('ok 1 publisher connected with codec=' + pubStarted.codec + ', start=2000 kbps, negotiated ceiling=' + Math.min(pubStarted.bAsKbps, pubStarted.maxBitrateKbps) + ' kbps');

  // Connect viewer immediately after publisher answer (exercises watch_video_kbps lookup).
  const viewArgs = JSON.stringify({
    origin: h.origin,
    pin: h.pin,
    session: viewerToken,
    channel,
    track: 11,
    codec: pubStarted.codec,
  });
  await viewBrowser.evaluate(`(async (cfg) => {
    const pc = window.__viewPc = new RTCPeerConnection({ bundlePolicy: 'max-bundle' });
    const video = window.__viewVideo = document.createElement('video');
    video.autoplay = true;
    video.muted = true;
    document.body.append(video);
    pc.ontrack = (ev) => {
      if (ev.receiver) {
        if ('jitterBufferTarget' in ev.receiver) ev.receiver.jitterBufferTarget = 50;
        if ('playoutDelayHint' in ev.receiver) ev.receiver.playoutDelayHint = 0.05;
      }
      video.srcObject = new MediaStream([ev.track]);
      video.play().catch(() => {});
    };
    const { preferredCodecs } = await import('/client/room-media.mjs');
    const rx = pc.addTransceiver('video', { direction: 'recvonly' });
    const allowed = preferredCodecs('video', cfg.codec, false);
    rx.setCodecPreferences(allowed);
    await pc.setLocalDescription(await pc.createOffer());
    const gatherEnd = performance.now() + 5000;
    while (pc.iceGatheringState !== 'complete' && performance.now() < gatherEnd) {
      await new Promise((r) => setTimeout(r, 25));
    }
    const r = await fetch(cfg.origin + '/api/v1/request', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Noise-Server-Pin': cfg.pin },
      body: JSON.stringify({
        session: cfg.session,
        request: {
          area: 'rtc',
          command: {
            channel: cfg.channel,
            sdp: pc.localDescription.sdp,
            tracks: [{ mid: rx.mid, track: cfg.track, kind: 'video', direction: 'watch', codec: cfg.codec }],
          },
        },
      }),
    });
    const body = await r.json();
    if (!body.ok) throw new Error('view rtc failed: ' + body.error);
    await pc.setRemoteDescription({ type: 'answer', sdp: body.result.sdp });
    const connEnd = performance.now() + 8000;
    while (pc.connectionState !== 'connected' && performance.now() < connEnd) {
      await new Promise((r) => setTimeout(r, 40));
    }
    if (pc.connectionState !== 'connected') throw new Error('viewer not connected: ' + pc.connectionState);
  })(${viewArgs})`);

  const readPubStats = () => pubBrowser.evaluate(`(async () => {
    const report = await window.__pubPc.getStats();
    const { selectVideoRtp } = await import('/client/streaming.mjs');
    const out = selectVideoRtp(report.values(), window.__pubSelection ||= {}, true);
    let pair = null;
    for (const s of report.values()) {
      if (s.type === 'candidate-pair' && (s.selected || s.nominated)) pair = s;
    }
    return {
      ts: out?.timestamp || 0,
      bytes: out?.bytesSent || 0,
      sourceFrames: report.get(out?.mediaSourceId)?.frames ?? null,
      hint: window.__pubPc.getSenders().find(s => s.track?.kind === 'video')?.track.contentHint,
      sentFrames: out?.framesSent ?? null,
      frames: out?.framesEncoded || 0,
      kf: out?.keyFramesEncoded || 0,
      plis: out?.pliCount || 0,
      rtxSent: out?.retransmittedPacketsSent || 0,
      targetBps: out?.targetBitrate || 0,
      bweBps: pair?.availableOutgoingBitrate || 0,
      limit: out?.qualityLimitationReason || 'none',
    };
  })()`);

  const readViewStats = () => viewBrowser.evaluate(`(async () => {
    const report = await window.__viewPc.getStats();
    const { selectVideoRtp } = await import('/client/streaming.mjs');
    const inc = selectVideoRtp(report.values(), window.__viewSelection ||= {});
    return {
      ts: inc?.timestamp || 0,
      bytes: inc?.bytesReceived || 0,
      receivedFrames: inc?.framesReceived ?? null,
      frames: inc?.framesDecoded || 0,
      kf: inc?.keyFramesDecoded || 0,
      nacks: inc?.nackCount || 0,
      freezes: inc?.freezeCount || 0,
      freezesDur: inc?.totalFreezesDuration || 0,
      width: inc?.frameWidth || 0,
      height: inc?.frameHeight || 0,
    };
  })()`);

  const setPubBitrate = async (kbps) => {
    const info = (await rpc(h.origin, h.pin, ownerToken, 'presence', { channel })).tracks.find((t) => t.track === 11);
    assert.ok(info, 'published video track should be present');
    await pubBrowser.evaluate(`(async (bps) => {
      const s = window.__pubPc.getSenders().find((x) => x.track?.kind === 'video');
      const p = s.getParameters();
      p.encodings[0].maxBitrate = bps;
      await s.setParameters(p);
    })(${kbps * 1000})`);
    await rpc(h.origin, h.pin, ownerToken, 'streaming', {
      op: 'set_publication',
      channel,
      track: 11,
      generation: info.generation,
      requested_kbps: kbps,
      title: 'Synthetic',
    });
    const updated = (await rpc(h.origin, h.pin, ownerToken, 'presence', { channel })).tracks.find((t) => t.track === 11);
    assert.equal(updated?.allocation?.requested_kbps, kbps, 'host should record requested_kbps=' + kbps);
    assert.equal(updated?.allocation?.effective_kbps, kbps, 'host should grant effective_kbps=' + kbps);
  };

  // Measure the real motion policy separately from the fixed-size bandwidth
  // check. Reduced resolution is allowed only during the pressure phase.
  if (motionRecovery) {
    let prev = await readViewStats();
    const sample = async () => {
      await sleep(1000);
      const v = await readViewStats();
      const dt = v.ts - prev.ts;
      const fps = dt > 0 ? (v.frames - prev.frames) * 1000 / dt : 0;
      const mbps = dt > 0 ? (v.bytes - prev.bytes) * 8 / (dt * 1000) : 0;
      prev = v;
      console.log('motion', v.width, v.height, fps.toFixed(1), mbps.toFixed(2), await pubBrowser.evaluate('window.__motionState()'));
      return { ...v, fps, mbps };
    };
    let moving = 0;
    for (let i = 0; i < 12; i++) {
      const v = await sample();
      if (i >= 6 && v.fps >= 10 && v.height >= 180 && v.mbps > 0 && v.mbps < 4.5) moving++;
    }
    await setPubBitrate(20000);
    await pubBrowser.evaluate('window.__easeMotion()');
    let restored = 0;
    for (let i = 0; i < 30 && restored < 3; i++) {
      const v = await sample();
      restored = v.fps >= 20 && v.width === 1280 && v.height === 720 ? restored + 1 : 0;
    }
    assert.ok(moving >= 5, 'Need at least 10 decoded fps for five of six low-rate samples');
    assert.equal(restored, 3, 'Need full-size playback for three consecutive seconds after pressure clears');
    console.log('Motion protection and recovery passed');
  } else {
  // Phase 1: Live upgrade from 2 -> 20 Mbps and confirm ramp > 10 Mbps on loopback
  // alongside live decoded cadence and 1280x720 dimensions.
  await sleep(1500);
  await setPubBitrate(20000);
  let peakSendMbps = 0;
  let peakRecvMbps = 0;
  let peakTargetMbps = 0;
  let peakBweMbps = 0;
  let peakDecodedFps = 0;
  let lastDims = { width: 0, height: 0 };
  let prevPub = await readPubStats();
  let prevView = await readViewStats();
  // Preserve cumulative handoff counts even if the upgrade assertion fails.
  // A slow encoder and a slow receiver both appear as low decoded fps.
  const startPub = prevPub, startView = prevView;
  let senderReset = false;
  const limits = {};
  let upgraded = false;
  const rampEnd = Date.now() + 60000;
  while (Date.now() < rampEnd) {
    await sleep(750);
    const curPub = await readPubStats();
    const curView = await readViewStats();
    const dtPub = curPub.ts - prevPub.ts;
    const dtView = curView.ts - prevView.ts;
    // Chromium can recreate the media source and encoder when the hint
    // changes. Even a positive end-to-end counter difference may undercount.
    const reset = curPub.hint !== prevPub.hint || curPub.kf < prevPub.kf ||
      curPub.frames < prevPub.frames || curPub.bytes < prevPub.bytes ||
      (curPub.sourceFrames != null && curPub.sourceFrames < prevPub.sourceFrames);
    senderReset ||= reset;
    const sendMbps = dtPub > 0 ? ((curPub.bytes - prevPub.bytes) * 8) / (dtPub * 1000) : 0;
    const recvMbps = dtView > 0 ? ((curView.bytes - prevView.bytes) * 8) / (dtView * 1000) : 0;
    const decodedFps = dtView > 0 ? ((curView.frames - prevView.frames) * 1000) / dtView : 0;
    peakSendMbps = Math.max(peakSendMbps, sendMbps);
    peakRecvMbps = Math.max(peakRecvMbps, recvMbps);
    peakDecodedFps = Math.max(peakDecodedFps, decodedFps);
    limits[curPub.limit] = (limits[curPub.limit] || 0) + 1;
    if (process.env.NOISE_TRACE_RATES) console.log(JSON.stringify({
      framesEncoded: curPub.frames - prevPub.frames, framesDecoded: curView.frames - prevView.frames,
      limit: curPub.limit, hint: curPub.hint, sendMbps: ((curPub.bytes - prevPub.bytes) * 8 / (dtPub * 1000)).toFixed(2),
      targetMbps: curPub.targetBps / 1e6, bweMbps: curPub.bweBps / 1e6, kf: curPub.kf,
    }));
    lastDims = { width: curView.width, height: curView.height };
    peakTargetMbps = Math.max(peakTargetMbps, curPub.targetBps / 1e6);
    peakBweMbps = Math.max(peakBweMbps, curPub.bweBps / 1e6);
    prevPub = curPub;
    prevView = curView;
    if (!reset && sendMbps > 10 && recvMbps > 10 && decodedFps >= 10 && lastDims.width === 1280 && lastDims.height === 720) {
      const current = (await rpc(h.origin, h.pin, ownerToken, 'health', { op: 'overview' })).video.metrics;
      if (current.remb_kbps > 10000 && current.viewer_bwe_kbps > 10000) {
        upgraded = true;
        break;
      }
    }
  }

  const healthBeforeLoss = await rpc(h.origin, h.pin, ownerToken, 'health', { op: 'overview' });
  const mBefore = healthBeforeLoss.video.metrics;
  const delta = (a, b) => Number.isFinite(a) && Number.isFinite(b) && b >= a ? b - a : null;
  console.log('upgrade counters:', JSON.stringify({
    publisherMs: delta(startPub.ts, prevPub.ts),
    viewerMs: delta(startView.ts, prevView.ts),
    senderReset,
    source: senderReset ? null : delta(startPub.sourceFrames, prevPub.sourceFrames),
    encoded: senderReset ? null : delta(startPub.frames, prevPub.frames),
    sent: senderReset ? null : delta(startPub.sentFrames, prevPub.sentFrames),
    received: delta(startView.receivedFrames, prevView.receivedFrames),
    decoded: delta(startView.frames, prevView.frames),
    limitSamples: limits,
    scene: sceneCuts ? await pubBrowser.evaluate('window.__sceneStats') : undefined,
  }));
  console.log(
    `upgrade throughput: peakSend=${peakSendMbps.toFixed(2)} Mbps, peakRecv=${peakRecvMbps.toFixed(2)} Mbps, ` +
    `peakTarget=${peakTargetMbps.toFixed(2)} Mbps, peakBwe=${peakBweMbps.toFixed(2)} Mbps, ` +
    `decodedFps=${peakDecodedFps.toFixed(1)}, dims=${lastDims.width}x${lastDims.height}, ` +
    `healthMetrics=${JSON.stringify(mBefore)}`
  );
  // The moving scene may compress well below 10 Mbps even at full
  // cadence. Keep the throughput failure, but still measure low-rate
  // cadence and repair. The saturation workload continues to fail fast.
  let upgradeError;
  try {
    assert.ok(upgraded, 'Expected send, receive, decode and feedback thresholds together in a single sample');
    assert.ok(peakSendMbps > 10.0, `Expected live upgrade 2->20 Mbps sender to ramp > 10 Mbps, got ${peakSendMbps.toFixed(2)} Mbps`);
    assert.ok(peakRecvMbps > 10.0, `Expected live upgrade 2->20 Mbps viewer to receive > 10 Mbps, got ${peakRecvMbps.toFixed(2)} Mbps`);
    assert.ok(peakDecodedFps >= 10, `Expected decoded cadence >= 10 fps during live upgrade, got ${peakDecodedFps.toFixed(1)} fps`);
    assert.deepEqual(lastDims, { width: 1280, height: 720 }, 'Expected decoded dimensions to stay 1280x720');
    assert.ok(mBefore.remb_kbps > 10000, `Expected REMB > 10000 kbps, got ${mBefore.remb_kbps}`);
    assert.ok(mBefore.viewer_bwe_kbps > 10000, `Expected viewer_bwe_kbps > 10000 kbps, got ${mBefore.viewer_bwe_kbps}`);
    assert.equal(mBefore.relay_full_drops, 0, 'Expected zero relay_full_drops on clean loopback');
    console.log('ok 2 live 2->20 Mbps upgrade ramped above 10 Mbps with decoded 1280x720 cadence and health metrics');
  } catch (error) {
    if (!sceneCuts) throw error;
    upgradeError = error;
    console.error('Scene upgrade failed:', error.message);
  }

  // Phase 2: Live downgrade 20 -> 2 Mbps and confirm payload drops while frames keep decoding.
  await setPubBitrate(2000);
  await sleep(1500);
  let lowSendMbps = Infinity;
  let lowRecvMbps = Infinity;
  let downDecodedFps = 0;
  let downDims = { width: 0, height: 0 };
  prevPub = await readPubStats();
  prevView = await readViewStats();
  let downgraded = false;
  const sceneSamples = [];
  const downEnd = Date.now() + 15000;
  while (Date.now() < downEnd) {
    await sleep(750);
    const curPub = await readPubStats();
    const curView = await readViewStats();
    const dtPub = curPub.ts - prevPub.ts;
    const dtView = curView.ts - prevView.ts;
    if (dtPub <= 0 || dtView <= 0) continue;
    lowSendMbps = ((curPub.bytes - prevPub.bytes) * 8) / (dtPub * 1000);
    lowRecvMbps = ((curView.bytes - prevView.bytes) * 8) / (dtView * 1000);
    downDecodedFps = ((curView.frames - prevView.frames) * 1000) / dtView;
    downDims = { width: curView.width, height: curView.height };
    prevPub = curPub;
    prevView = curView;
    if (sceneCuts) {
      // Cover at least three scheduled cuts at the default cadence.
      sceneSamples.push({ fps: downDecodedFps, ...downDims, lowSendMbps, lowRecvMbps });
      if (sceneSamples.length < 8) continue;
    }
    if (lowSendMbps > 0 && lowSendMbps < 4.5 && lowRecvMbps > 0 && lowRecvMbps < 4.5 && downDecodedFps >= 10) {
      downgraded = true;
      break;
    }
  }
  console.log(
    `downgrade throughput: lowSend=${lowSendMbps.toFixed(2)} Mbps, lowRecv=${lowRecvMbps.toFixed(2)} Mbps, ` +
    `decodedFps=${downDecodedFps.toFixed(1)}, dims=${downDims.width}x${downDims.height}`
  );
  if (sceneCuts) console.log('low-rate scene samples', JSON.stringify(sceneSamples));
  assert.ok(downgraded, 'Expected low-rate payload and continuing decode in the same interval');
  assert.ok(lowSendMbps < 4.5, `Expected live downgrade 20->2 Mbps sender to drop below 4.5 Mbps, got ${lowSendMbps.toFixed(2)} Mbps`);
  assert.ok(lowRecvMbps < 4.5, `Expected live downgrade 20->2 Mbps viewer to drop below 4.5 Mbps, got ${lowRecvMbps.toFixed(2)} Mbps`);
  assert.ok(downDecodedFps >= 10, `Expected decoded cadence >= 10 fps after downgrade, got ${downDecodedFps.toFixed(1)} fps`);
  assert.deepEqual(downDims, { width: 1280, height: 720 }, 'Expected decoded dimensions to stay 1280x720 after downgrade');
  if (sceneCuts) console.log('scene after downgrade:', JSON.stringify(await pubBrowser.evaluate('window.__sceneStats')));
  if (sceneCuts) assert.ok(sceneSamples.every(s => s.fps >= 10 && s.width === 1280 && s.height === 720),
    'Expected at least 10 decoded fps at 1280x720 in every low-rate scene sample');
  console.log('ok 3 live 20->2 Mbps request kept payload below 4.5 Mbps with decoded 1280x720 cadence');

  // Restore high bitrate before Phase 3 loss-burst check.
  await setPubBitrate(20000);
  await sleep(1000);

  // Phase 3: Inject a short (100 ms) RTP loss burst and verify recovery within ~1 s.
  const preLossPub = await readPubStats();
  const preLossView = await readViewStats();
  proxy.state.dropRtp = true;
  await sleep(100);
  proxy.state.dropRtp = false;
  const burstEndedAt = performance.now();
  const droppedDuringBurst = proxy.state.droppedRtp;
  assert.ok(droppedDuringBurst > 0, 'UDP proxy should have dropped RTP packets during the loss burst');

  // Measure time from burst end until the viewer decodes fresh motion (+2 frames
  // after baseline, proving recovery instead of a multi-second freeze).
  const baseline = await readViewStats();
  let resumedMs = null;
  let steadyMs = null;
  let postView = baseline;
  const recoverDeadline = performance.now() + 3000;
  while (performance.now() < recoverDeadline) {
    await sleep(15);
    postView = await readViewStats();
    if (resumedMs === null && postView.frames >= baseline.frames + 2) {
      resumedMs = performance.now() - burstEndedAt;
    }
    if (postView.frames >= baseline.frames + 5) {
      steadyMs = performance.now() - burstEndedAt;
      break;
    }
  }
  const postLossPub = await readPubStats();
  const healthAfterLoss = await rpc(h.origin, h.pin, ownerToken, 'health', { op: 'overview' });
  const mAfter = healthAfterLoss.video.metrics;
  console.log(
    `loss recovery: droppedRtp=${droppedDuringBurst}, resumedMs=${resumedMs?.toFixed(0)}, ` +
    `steadyMs=${steadyMs?.toFixed(0)}, kfDelta=${postView.kf - preLossView.kf}, ` +
    `nackDelta=${postView.nacks - preLossView.nacks}, rtxSentDelta=${postLossPub.rtxSent - preLossPub.rtxSent}, ` +
    `framesDelta=${postView.frames - baseline.frames}, plisSent=${mAfter.publish_plis_sent}, ` +
    `watchKfReq=${mAfter.watch_keyframe_requests}`
  );
  assert.ok(resumedMs !== null && resumedMs <= 1200, `Expected video to resume within ~1 s after loss burst, took ${resumedMs} ms`);
  assert.ok(steadyMs !== null && steadyMs <= 1500, `Expected steady frames within 1.5 s after loss burst, took ${steadyMs} ms`);
  console.log(`ok 4 100 ms RTP loss burst resumed in ${resumedMs.toFixed(0)} ms (steady +5 frames in ${steadyMs.toFixed(0)} ms)`);
  if (upgradeError) throw upgradeError;
  }
} finally {
  if (pubBrowser) await pubBrowser.close().catch(() => {});
  if (viewBrowser) await viewBrowser.close().catch(() => {});
  await h.close().catch(() => {});
  proxy.close();
}
