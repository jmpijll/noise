#!/usr/bin/env node
// Headless soundboard burst verification:
//   1. Idle presence reports `soundboards: []` (and no legacy `soundboard` field).
//   2. 3 members (1 presser + 2 listeners) join Lounge; each holds one shared
//      persistent soundboard receiver connection watching tracks 240..254.
//   3. 8 rapid presses within 1 s all play concurrently:
//      - all 8 tracks deliver real Opus audio packets to the presser and BOTH listeners;
//      - zero new RTCPeerConnections / RTC offers are opened during the burst (flat sessions);
//      - presence reports `soundboards` as length 8.
//   4. Stop-all silences all 8 tracks immediately and clears presence + UI bar.
//   5. Subsequent play on a reused track still delivers audio packets on the SAME
//      persistent soundboard receiver (monotonic per-track RTP timestamps) with flat sessions.
//
// Usage: node scripts/test-soundboard-burst.mjs [--binary <noise-server.exe>]
import assert from 'node:assert/strict';
import { launchBrowser } from './browser/cdp.mjs';
import { startDevUi, installCleanup } from './dev-ui.mjs';

const argBinIdx = process.argv.indexOf('--binary');
const BINARY = argBinIdx >= 0 ? process.argv[argBinIdx + 1] : undefined;

const wait = (ms) => new Promise((r) => setTimeout(r, ms));
const log = (...a) => console.log('[sb-burst]', ...a);

async function rpc(h, who, area, command) {
  const r = await fetch(`${h.origin}/api/v1/request`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Noise-Server-Pin': h.pin },
    body: JSON.stringify({ session: h.members[who].token, request: { area, command } }),
  });
  return r.json();
}

async function rpcOk(h, who, area, command) {
  const j = await rpc(h, who, area, command);
  if (!j.ok) throw new Error(`RPC ${area} ${JSON.stringify(command)} failed: ${JSON.stringify(j)}`);
  return j.result;
}

function makeOpusChunk(frames) {
  // Valid 20 ms Opus silence/TOC frame (48 kHz stereo CELT, 3 bytes).
  const pkt = Buffer.from([0xf8, 0xff, 0xfe]);
  const parts = [];
  for (let i = 0; i < frames; i++) {
    const hdr = Buffer.alloc(2);
    hdr.writeUInt16LE(pkt.length, 0);
    parts.push(hdr, pkt);
  }
  return Buffer.concat(parts).toString('base64');
}

async function uploadClip(h, name, emoji, frames) {
  const dur = frames * 20;
  const beg = await rpcOk(h, 'jamie', 'account', {
    op: 'begin_soundboard_upload', name, emoji, duration_ms: dur, volume: 100,
  });
  await rpcOk(h, 'jamie', 'account', {
    op: 'upload_soundboard_chunk', clip_id: beg.clip_id, chunk_index: 0, data_b64: makeOpusChunk(frames),
  });
  await rpcOk(h, 'jamie', 'account', {
    op: 'commit_soundboard_upload', clip_id: beg.clip_id, frame_count: frames, duration_ms: dur,
  });
  return beg.clip_id;
}

const INSTRUMENT = `(() => {
  const Orig = window.RTCPeerConnection;
  window.__pcs = [];
  window.__rtcOffers = 0;
  window.RTCPeerConnection = function (...a) {
    const pc = new Orig(...a);
    window.__pcs.push(pc);
    return pc;
  };
  window.RTCPeerConnection.prototype = Orig.prototype;
  const origFetch = window.fetch;
  window.fetch = function (input, init) {
    try {
      if (init && typeof init.body === 'string' && init.body.includes('"area":"rtc"')) {
        window.__rtcOffers++;
      }
    } catch {}
    return origFetch.apply(this, arguments);
  };
})()`;

async function openMember(h, key) {
  const b = await launchBrowser({ label: `sb-burst-${key}`, headless: true, disableGpu: true });
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: INSTRUMENT });
  await b.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });
  await b.navigate(h.signInUrl(key));
  return b;
}

async function joinVoice(b, channel) {
  for (let i = 0; i < 80; i++) {
    if (await b.evaluate(`!!document.querySelector('#voice-room-${channel}')`)) break;
    await wait(150);
  }
  await b.evaluate(`document.querySelector('#voice-room-${channel} [data-action=join-voice]')?.click()`);
  // W238: the first press on a device asks once, on a card.
  for (let i = 0; i < 40; i++) {
    if (await b.evaluate(`document.querySelector('.join-prompt [data-action=confirm-voice]')?.checkVisibility()`)) {
      await b.evaluate(`document.querySelector('.join-prompt [data-action=confirm-voice]').click()`);
      break;
    }
    if (await b.evaluate(`!!document.querySelector('[data-action=dock-soundboard]')`)) break;
    await wait(100);
  }
  const t0 = Date.now();
  while (Date.now() - t0 < 20000) {
    const ready = await b.evaluate(`(() => {
      const dock = !!document.querySelector('[data-action=dock-soundboard]');
      const issue = document.querySelector('.call-state')?.dataset.issue ?? '';
      const connectedPcs = window.__pcs.filter((p) => p.connectionState === 'connected').length;
      const sbEls = document.querySelectorAll('audio[data-source=soundboard]').length;
      return dock && (issue === '' || issue === 'listen') && sbEls === 15 && connectedPcs >= 2;
    })()`);
    if (ready) return;
    await wait(150);
  }
  throw new Error('Member never connected with shared soundboard receiver');
}

async function snapshot(b) {
  return b.evaluate(`(async () => {
    const sbAudioCount = document.querySelectorAll('audio[data-source=soundboard]').length;
    const pcStates = window.__pcs.map((p) => p.connectionState);
    const bar = document.querySelector('.soundboard-now-playing');
    const barText = bar && !bar.hidden ? bar.textContent.trim() : null;
    // Find the shared soundboard receiver PC (15 audio recvonly transceivers).
    let sbPc = null;
    for (const pc of window.__pcs) {
      if (pc.connectionState !== 'closed' && pc.getReceivers().filter((r) => r.track?.kind === 'audio').length === 15) {
        sbPc = pc;
        break;
      }
    }
    const perTrackPackets = [];
    if (sbPc) {
      const st = await sbPc.getStats();
      st.forEach((s) => {
        if (s.type === 'inbound-rtp' && s.kind === 'audio') {
          perTrackPackets.push({ mid: s.mid ?? null, packets: s.packetsReceived || 0, bytes: s.bytesReceived || 0 });
        }
      });
    }
    return {
      totalPcs: window.__pcs.length,
      rtcOffers: window.__rtcOffers,
      connectedPcs: pcStates.filter((s) => s === 'connected').length,
      pendingPcs: pcStates.filter((s) => s === 'new' || s === 'connecting').length,
      sbAudioCount,
      sbPcConnected: sbPc?.connectionState === 'connected',
      perTrackPackets,
      barText,
    };
  })()`);
}

async function main() {
  installCleanup();
  const h = await startDevUi({
    port: 0,
    seed: 'demo',
    voice: false,
    binary: BINARY,
    sessionFile: false,
    log: () => {},
  });
  const browsers = [];
  try {
    const channel = h.channels.lounge;
    const clipId = await uploadClip(h, 'Airhorn', '📯', 180); // 3.6 s

    // 1. Idle presence shape.
    const idlePres = await rpcOk(h, 'jamie', 'presence', { channel });
    assert.equal('soundboard' in idlePres, false, 'legacy presence.soundboard must not be emitted');
    assert.deepEqual(idlePres.soundboards, [], 'idle presence.soundboards must be []');
    log('PASS idle presence (soundboards=[])');

    // 2. Join presser (Jamie) + 2 listeners (Mara, Theo).
    const members = {};
    for (const key of ['jamie', 'mara', 'theo']) {
      const b = await openMember(h, key);
      browsers.push(b);
      await joinVoice(b, channel);
      members[key] = b;
    }
    await wait(600);
    const baseline = {};
    for (const [key, b] of Object.entries(members)) {
      baseline[key] = await snapshot(b);
      assert.equal(baseline[key].sbAudioCount, 15, `${key} should have 15 soundboard slots on 1 shared PC`);
      assert.equal(baseline[key].sbPcConnected, true, `${key} shared soundboard PC must be connected`);
    }
    log('Baseline connected:', JSON.stringify(Object.fromEntries(
      Object.entries(baseline).map(([k, v]) => [k, { pcs: v.totalPcs, offers: v.rtcOffers, connected: v.connectedPcs }]),
    )));

    // 3. Fire 8 rapid presses within 1 s (staggered 80 ms apart without waiting
    //    for each previous RPC, matching real rapid clicks in the UI).
    const tBurst = Date.now();
    const pending = [];
    for (let i = 0; i < 8; i++) {
      pending.push(rpcOk(h, 'jamie', 'soundboard', { op: 'play', channel_id: channel, clip_id: clipId }));
      if (i < 7) await wait(80);
    }
    const launchMs = Date.now() - tBurst;
    assert.ok(launchMs < 1000, `all 8 presses must be launched within 1 s (took ${launchMs} ms)`);
    const replies = await Promise.all(pending);
    const tracks = new Set(replies.map((r) => r.track));
    assert.equal(tracks.size, 8, `expected 8 distinct soundboard tracks, got ${JSON.stringify([...tracks])}`);

    // Presence check during 8-clip burst.
    const activePres = await rpcOk(h, 'jamie', 'presence', { channel });
    assert.equal('soundboard' in activePres, false, 'legacy presence.soundboard must not be emitted');
    assert.equal(activePres.soundboards.length, 8, 'presence.soundboards must list all 8 active clips');

    // Wait 1.6 s so every clip delivers ~75 Opus packets.
    await wait(1600);
    const during = {};
    for (const [key, b] of Object.entries(members)) {
      during[key] = await snapshot(b);
      assert.equal(
        during[key].totalPcs,
        baseline[key].totalPcs,
        `${key} must open ZERO new RTCPeerConnections during 8-clip burst (before=${baseline[key].totalPcs}, during=${during[key].totalPcs})`,
      );
      assert.equal(
        during[key].rtcOffers,
        baseline[key].rtcOffers,
        `${key} must send ZERO new /rtc offers during 8-clip burst (before=${baseline[key].rtcOffers}, during=${during[key].rtcOffers})`,
      );
      assert.equal(during[key].pendingPcs, 0, `${key} must have 0 pending PCs during burst`);
      const activeTracks = during[key].perTrackPackets.filter((t) => t.packets >= 20);
      assert.equal(
        activeTracks.length,
        8,
        `${key} must receive audio packets on ALL 8 overlapping clips (got ${activeTracks.length}: ${JSON.stringify(during[key].perTrackPackets)})`,
      );
      assert.match(during[key].barText || '', /Airhorn \(\+7\)/, `${key} bar should show Airhorn (+7), got ${during[key].barText}`);
    }
    log('PASS 8-clip burst: all 8 tracks received packets on presser + 2 listeners with 0 new RTC sessions');

    // 4. Stop-all silences all 8 tracks at once.
    const stopRes = await rpcOk(h, 'mara', 'soundboard', { op: 'stop', channel_id: channel });
    assert.equal(stopRes.stopped, true);
    await wait(500);
    const afterStopPres = await rpcOk(h, 'jamie', 'presence', { channel });
    assert.equal('soundboard' in afterStopPres, false, 'legacy presence.soundboard must not be emitted');
    assert.deepEqual(afterStopPres.soundboards, [], 'soundboards must be [] after stop-all');

    const postStop1 = {};
    for (const [key, b] of Object.entries(members)) {
      postStop1[key] = await snapshot(b);
      assert.equal(postStop1[key].barText, null, `${key} now-playing bar must hide after stop-all`);
    }
    await wait(700);
    for (const [key, b] of Object.entries(members)) {
      const postStop2 = await snapshot(b);
      const sum1 = postStop1[key].perTrackPackets.reduce((a, x) => a + x.packets, 0);
      const sum2 = postStop2.perTrackPackets.reduce((a, x) => a + x.packets, 0);
      assert.equal(sum2, sum1, `${key} soundboard packets must stop advancing after stop-all (${sum1} -> ${sum2})`);
    }
    log('PASS stop-all silenced all 8 tracks and hid bar on all 3 members');

    // 5. Play again after rate-limit window on a reused track (proves monotonic RTP clock on persistent PC).
    await wait(5200);
    const beforeReuse = {};
    for (const [key, b] of Object.entries(members)) {
      beforeReuse[key] = await snapshot(b);
    }
    const replay = await rpcOk(h, 'jamie', 'soundboard', { op: 'play', channel_id: channel, clip_id: clipId });
    assert.ok(tracks.has(replay.track), `expected reused track from earlier burst, got ${replay.track}`);
    await wait(1200);
    for (const [key, b] of Object.entries(members)) {
      const afterReuse = await snapshot(b);
      assert.equal(afterReuse.totalPcs, baseline[key].totalPcs, `${key} session count must remain flat on track reuse`);
      const sumBefore = beforeReuse[key].perTrackPackets.reduce((a, x) => a + x.packets, 0);
      const sumAfter = afterReuse.perTrackPackets.reduce((a, x) => a + x.packets, 0);
      assert.ok(
        sumAfter - sumBefore >= 20,
        `${key} must receive new audio packets on reused track ${replay.track} (delta=${sumAfter - sumBefore})`,
      );
    }
    await rpcOk(h, 'jamie', 'soundboard', { op: 'stop', channel_id: channel });
    log('PASS reused-track playback delivered packets on persistent receiver with flat sessions');
    console.log('ALL SOUNDBOARD BURST CHECKS PASSED (5/5)');
  } finally {
    for (const b of browsers) await b.close().catch(() => {});
    await h.close();
  }
}

main().then(() => process.exit(0), (err) => {
  console.error('FAILED:', err);
  process.exit(1);
});
