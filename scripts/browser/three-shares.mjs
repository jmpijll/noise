// Three synthetic publishers. A separate headless browser per
// watch keeps one peer per video and two subscriptions per test member.
import { makeTestDownlink, makeTestUplink } from './test-downlink.mjs';
import { launchBrowser } from './cdp.mjs';
import { spawn } from 'node:child_process';
import { writeFileSync } from 'node:fs';
import path from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';

// Date.now() rounds down. Using the value directly can backdate an
// observation by almost 1 ms relative to Rust's microsecond epoch. Use
// the upper edge of the wall-clock bin and the earlier monotonic read.
export function replayOrigin(monotonic = () => performance.now(), wall = Date.now) {
  const before = monotonic();
  return wall() + 1 - before;
}

// The Rust replay uses a single wall-clock epoch plus an Instant schedule.
// Date.now() can slew by tens of milliseconds during a long run. Anchor
// once near publisher start and map renderer monotonic time through the
// narrowest local round trip. Use its upper bound so IPC cannot earn credit.
export async function rendererClock(client, now) {
  let best;
  for (let i = 0; i < 6; i++) {
    const before = now();
    const local = await client.evaluate('performance.now()');
    const after = now();
    if (!Number.isFinite(local) || after < before) throw Error('Invalid renderer clock');
    if (!best || after - before < best.rttMs) {
      best = { offsetMs: after - local, rttMs: after - before };
    }
  }
  if (best.rttMs > 4) throw Error('Cannot align local renderer clock within 4 ms');
  return best;
}

// The game packet experiment changes the expected datagram count only.
// Keep the full sample, cadence and zero-damage checks independent.
export function audioPacketCadence(packets,seconds,packetMs) {
  if (![10,20].includes(packetMs)) throw Error('Unsupported Opus duration');
  const expected=seconds*1000/packetMs;
  return packets>=0.95*expected && packets<=1.05*expected;
}

// A continuous tone can be synthesized by packet-loss concealment. In
// addition to the waveform and percentage gates, bound absolute damage.
export function audioContinuity(stats, impaired, burstMs) {
  const budgetMs = impaired ? (burstMs || 100) + 50 : 0;
  const concealedMs = Number.isFinite(stats.concealed) ? stats.concealed / 48 : null;
  const pass = concealedMs != null && concealedMs >= 0 && concealedMs <= budgetMs &&
    stats.unreadable === 0 && stats.foreign === 0 && (impaired || stats.lost === 0);
  return { pass, concealedMs, budgetMs };
}

export function cycleAudio(before, after, impaired) {
  const delta = {};
  for (const key of ['lost', 'concealed', 'unreadable', 'foreign', 'intervalMs']) {
    if (!Number.isFinite(before[key]) || !Number.isFinite(after[key])) throw Error('Missing audio counter ' + key);
    delta[key] = after[key] - before[key];
  }
  if (delta.intervalMs <= 0) throw Error('Missing audio interval');
  return {...delta, ...audioContinuity(delta, impaired, 0)};
}

// Per-window diagnostics use deltas of the cumulative delays and sample
// counts. Jitter itself is an instantaneous observation at the right edge.
export function audioWindow(before, after, impaired) {
  const delta = key => {
    const a = before?.[key], b = after[key];
    if (!Number.isFinite(b) || (before && !Number.isFinite(a))) return null;
    return b - (a ?? 0);
  };
  const count = delta('jitterBufferEmittedCount');
  const mean = name => {
    const s = delta(name);
    return count > 0 && s != null && s >= 0 ? 1000 * s / count : null;
  };
  const origin = before ?? {lost:0, concealed:0, unreadable:0, foreign:0, intervalMs:0};
  return {...cycleAudio(origin, after, impaired), jitterMs:after.jitterMs ?? null,
    packets:delta('packets'), discarded:delta('discarded'), events:delta('concealmentEvents'),
    inserted:delta('insertedSamplesForDeceleration'), removed:delta('removedSamplesForAcceleration'),
    bufferMs:mean('jitterBufferDelay'), targetMs:mean('jitterBufferTargetDelay'),
    minimumMs:mean('jitterBufferMinimumDelay')};
}

// An encoder can substantially exceed a steady CBR request while every
// callback still arrives on time on loopback. Check full, constant-rate
// seconds separately. A short cold start or a mid-second cut is excluded.
export function steadyPayload(payload = []) {
  const windows = payload.filter(row => row.stable && row.second >= 7 && row.pictures === 60 && row.targetKbps >= 6000);
  const peakRatio = windows.length ? Math.max(...windows.map(row => row.payloadKbps / row.targetKbps)) : null;
  return { pass: windows.length > 0 && peakRatio < 2, seconds: windows.length, peakRatio };
}

export function replayGameLane(rows, track) {
  const video = rows.find(row => row.track === track && row.kind === 'video');
  const game = rows.find(row => row.track === track + 100 && row.kind === 'audio');
  if (!game || !video || video.game_audio_track !== game.track || game.audio_kind !== 'game' ||
      game.member_id == null || game.member_id !== video.member_id || game.codec !== 'opus' ||
      !Number.isSafeInteger(game.generation) || game.generation < 1) return null;
  return { track: game.track, generation: game.generation, codec: game.codec };
}

// Keep the same peers and all controller history between cap changes.
// Each cycle includes the original twelve post-lift observation rounds.
export function replayCycles(rounds, limitRounds, count, impaired, burstMs) {
  if (!Number.isInteger(count) || count < 1 || count > 15 || (count > 1 && (!impaired || burstMs))) {
    throw Error('Use 1–15 cycles for a sustained cap');
  }
  if (!impaired) return [];
  const length = burstMs ? 10 : limitRounds + 12;
  if (rounds + length * count > 341) throw Error('Reduce the round count to fit a 720 s publisher lifetime');
  return Array.from({length:count}, (_, index) => {
    const start = rounds + index * length;
    return {start, lift:start + (burstMs ? 1 : limitRounds), end:start + length};
  });
}

export function replayRecovery(samples, cycle, baselineKbps) {
  const recovery = samples.slice(cycle.lift, cycle.end);
  const requiredKbps = Math.ceil(0.85 * baselineKbps);
  const healthy = s => s.kbps >= requiredKbps && s.intervalGapMs != null && s.intervalGapMs <= 250;
  const last = recovery.slice(-3);
  const first = recovery.findIndex((_, i) => i + 3 <= recovery.length && recovery.slice(i, i + 3).every(healthy));
  return {pass:recovery.length === cycle.end - cycle.lift && last.length === 3 && last.every(healthy),
    baselineKbps, requiredKbps, lastKbps:last.map(s => s.kbps), firstThreeStartRound:first < 0 ? null : first};
}

export function verifiedDownlink(measures, cycles, burstMs) {
  return measures.length === 2 * cycles.length + 1 && measures.every((phase, index) => {
    if (index % 2 === 0) return phase.capKbps === 0 && phase.meanKbps > 6000;
    return burstMs ? phase.droppedPackets > 0 && phase.lastDrop - phase.firstDrop <= burstMs + 1
      : phase.capKbps === 6000 && phase.meanKbps > 0 && phase.meanKbps <= 6100;
  });
}

// Owner health is a rolling ring. Seeing six IDs at the end doesn't prove
// the samples from the early caps survived. Check each one-second series
// against both ends of the measured window as well as interior gaps.
export function replayQueues(rows, legs, startMs, endMs) {
  const series = new Map();
  for (const row of rows) {
    if (!Number.isFinite(row.at_ms) || row.at_ms < startMs || row.at_ms >= endMs) continue;
    if (!series.has(row.leg)) series.set(row.leg, []);
    series.get(row.leg).push(row);
  }
  const summary = [];
  for (const [leg, samples] of series) {
    samples.sort((a, b) => a.at_ms - b.at_ms);
    const track = samples[0].track;
    let last = startMs, gapMs = 0, peakMs = 0, peakFrames = 0;
    for (const row of samples) {
      gapMs = Math.max(gapMs, row.at_ms - last);
      peakMs = Math.max(peakMs, row.peak_queue_ms ?? row.queue_ms);
      peakFrames = Math.max(peakFrames, row.queued_frames);
      last = row.at_ms;
    }
    summary.push({leg, track, count:samples.length, peakMs, peakFrames,
      gapMs:Math.max(gapMs, endMs - last)});
  }
  const tracks = list => list.map(s => s.track).sort().join('/');
  const pass = tracks(summary) === tracks(legs) && summary.every(s =>
    Number.isSafeInteger(s.leg) && s.gapMs <= 1500 && series.get(s.leg).every(row =>
      row.track === s.track && Number.isFinite(row.queue_ms) && Number.isFinite(row.queued_frames) &&
      (row.peak_queue_ms === undefined || (Number.isFinite(row.peak_queue_ms) && row.peak_queue_ms >= row.queue_ms))));
  return {pass, summary};
}

export async function runThreeShares({ recorder, localRtc, workDir, channel, sessions, address, pin,
  probe, first, browser, spkiPins, budgetKbps, origin, disableMdnsObfuscation, presence, videoHealth }) {
  const tracks = [21, 22, 23];
  const clients = [...first], sources = [];
  const desktop = process.env.NOISE_TEST_SELECTED_PUBLISHER;
  // A test-only replay isolates encoder-independent transport behavior if the
  // interactive WGC/D3D11 session is unavailable. Never switch implicitly.
  const replay = process.env.NOISE_TEST_REPLAY_PUBLISHER;
  const liveEncoder = !!replay && process.env.NOISE_TEST_REPLAY_NVENC === '1';
  const codec = replay ? process.env.NOISE_TEST_REPLAY_CODEC || 'av1' : 'av1';
  if (!['av1', 'h264', 'h265'].includes(codec)) throw Error('Unsupported replay codec');
  // Hardware-only control when D3D11 is unavailable. The release probe's
  // share-live uses a CPU scene and NVENC, with an eight-frame GOP at 60 Hz.
  // It has no capture or scheduled-frame trace. Never silently substitute it.
  const nativeScene = process.env.NOISE_TEST_NVENC_SCENE === '1';
  if ([desktop, replay, nativeScene].filter(Boolean).length > 1) {
    throw new Error('Choose a single test publisher backend');
  }
  const pixels = process.env.NOISE_TEST_TRACE_PIXELS === '1';
  if (pixels && !desktop) throw new Error('Pixel timing requires the desktop test publisher');
  const adaptive = process.env.NOISE_TEST_VIDEO_DELAY_MS === 'adaptive';
  const delayMs = adaptive ? 50 : process.env.NOISE_TEST_VIDEO_DELAY_MS == null ? null : Number(process.env.NOISE_TEST_VIDEO_DELAY_MS);
  if (delayMs != null && (!Number.isInteger(delayMs) || delayMs < 0 || delayMs > 200)) {
    throw new Error('Expected a video jitter target between 0 and 200 ms');
  }
  const voice = process.env.NOISE_TEST_VOICE === '1';
  const traceVoice = voice && process.env.NOISE_TEST_TRACE_VOICE === '1';
  const gameAudio = process.env.NOISE_TEST_GAME_AUDIO === '1';
  const gameDelayMs = Number(process.env.NOISE_TEST_GAME_DELAY_MS ?? 15);
  const gamePacketMs = Number(process.env.NOISE_TEST_GAME_PACKET_MS ?? 10);
  if (![10,20].includes(gamePacketMs)) throw Error('Invalid game audio packet duration');
  if (![15,20,25,30].includes(gameDelayMs)) throw Error('Invalid game audio delay');
  if (gameAudio && !(voice && replay)) throw Error('Game audio requires replay with voice');
  const audioKinds = gameAudio ? ['Voice', 'Game'] : voice ? ['Voice'] : [];
  const manual = process.env.NOISE_TEST_MANUAL === '1';
  const rounds = Number(process.env.NOISE_TEST_WATCH_ROUNDS ?? 6);
  if (!Number.isInteger(rounds) || rounds < 6 || rounds > 90) throw new Error('Expected 6–90 two-second rounds');
  const release = process.env.NOISE_TEST_RELEASE_BUDGET === '1';
  if (voice && release) throw new Error('Voice timing requires six continuous watches');
  const traceRtp = !!replay && !release;
  const traceDecoded = process.env.NOISE_TEST_DECODE_TRACE === '1';
  if (traceDecoded && !traceRtp) throw new Error('Decode tracing requires a continuous replay');
  const direct = process.env.NOISE_TEST_DIRECT_WATCHER;
  if (direct && (manual || release)) throw new Error('Mixed viewer test requires continuous Auto shares');
  const impaired = Number(process.env.NOISE_TEST_LIMIT_WATCHES ?? 0);
  if (![0, 1, 2].includes(impaired) || (impaired && release)) throw new Error('Choose a budget release or one/two constrained watches');
  const burstMs = Number(process.env.NOISE_TEST_BURST_MS ?? 0);
  if (!Number.isInteger(burstMs) || burstMs < 0 || burstMs > 500 || (burstMs && !impaired)) {
    throw new Error('Use 1–500 ms bursts with one or two impaired watches');
  }
  if (pixels && release) throw new Error('Use pixel timing only with all six watches active');
  const hitKey = process.env.NOISE_TEST_HIT_KEYFRAME === '1';
  if (hitKey && (!traceRtp || burstMs !== 100)) throw new Error('Keyframe alignment requires a 100 ms replay burst');
  // Six active subscriptions are charged against the same host cap.
  // Never derive the target from an already depressed measured payload.
  const baselineKbps = budgetKbps == null ? 12000 : Math.min(12000, Math.floor(budgetKbps / 6));
  if (impaired && (direct || baselineKbps <= 6000)) throw new Error('Impairment needs six continuous legs above 6 Mbps');
  const links = new Map(), phases = new Map(), voiceLinks = [];
  const limitRounds = Number(process.env.NOISE_TEST_LIMIT_ROUNDS ?? 10);
  if (!Number.isInteger(limitRounds) || limitRounds < 10 || limitRounds > 30 ||
      (limitRounds !== 10 && (!impaired || burstMs))) throw new Error('Use 10–30 rounds for a sustained cap');
  const cycles = replayCycles(rounds, limitRounds, Number(process.env.NOISE_TEST_LIMIT_CYCLES ?? 1), impaired, burstMs);
  const after = release ? 15 : impaired ? cycles.at(-1).end - rounds : direct ? 10 : 0;
  let observer;
  const duration = String(38 + (rounds + after) * 2);
  const maxDuration = replay && !liveEncoder ? 720 : 300;
  if (Number(duration) > maxDuration) throw new Error('Reduce rounds to fit a ' + maxDuration + ' s publisher lifetime');
  const legs = sessions.flatMap((session, member) => tracks
    .filter(track => track !== tracks[member]).map(track => ({ session, member, track })));
  try {
    while (clients.length < legs.length) {
      const client = await launchBrowser({ label: 'watch-' + clients.length, browser, spkiPins,
        headless: true, disableMdnsObfuscation });
      clients.push(client);
      await client.navigate(origin);
    }
    const originMs = replayOrigin();
    const now = () => performance.now() + originMs;
    const timestamp = traceRtp ? () => Math.floor(now()) : Date.now;
    const clocks = traceRtp ? await Promise.all(legs.map((_, i) => rendererClock(clients[i], now))) : [];
    for (const [i, track] of tracks.entries()) {
      const file = path.join(workDir, 'generated-' + i + '.json');
      writeFileSync(file, JSON.stringify({ address, pin, invite_hash: '', session: sessions[i],
        transport: process.env.NOISE_NATIVE_TRANSPORT || 'udp' }), { mode: 0o600 });
      const command = desktop || replay || probe;
      const args = replay ? ['--ignored', '--nocapture', '--exact', 'share_live::replay::publish'] : desktop ? ['--ignored', '--nocapture', '--exact',
        'window_capture::share::browser_fixture::publish_generated_to_browser'] :
        [nativeScene ? 'share-live' : 'share-window', file, String(channel), String(track),
          '2560', '1440', '60', '12000', duration, ...(manual ? [] : ['--auto-uplink'])];
      const child = spawn(command, args, { windowsHide: true, stdio: [replay ? 'pipe' : 'ignore', 'ignore', 'pipe'],
        env: { ...process.env, NOISE_TEST_TRACE_GRANTS: '1',
          NOISE_TEST_REPLAY_STDIN: replay ? '1' : '0',
          ...(desktop || replay ? { NOISE_TEST_FIXTURE: JSON.stringify({ file, channel, track, duration: Number(duration), manual, pixels }) } : {}) } });
      const closed = new Promise(resolve => child.once('close', resolve));
      const source = { child, track, repairs: [], requests: [], keys: [], feedback: [], presents: [], captures: [], lines: '', closed };
      sources.push(source);
      child.on('error', () => { source.failed = true; });
      child.stdin?.on('error', () => { source.failed = true; });
      child.stderr.setEncoding('utf8').on('data', text => {
        const lines = (source.lines + text).split(/\r?\n/);
        source.lines = lines.pop();
        // stderr may split anywhere in a batched Present ledger. Never
        // discard its prefix silently and remove pictures from the score.
        if (source.lines.length > 65536) {
          source.failed = true;
          source.lines = '';
        }
        for (const line of lines) {
          const hr = line.match(/0x[0-9A-Fa-f]{8}\b/);
          if (hr) source.hresult = hr[0];
          if (pixels && line.startsWith('capture_totals=')) {
            try { source.captures.push(JSON.parse(line.slice(15))); }
            catch { source.failed = true; }
          }
          if (pixels && line.startsWith('source_presents=')) {
            try { source.presents.push(...JSON.parse(line.slice(16))); }
            catch { source.failed = true; }
          }
          if (line.startsWith('Error: ')) {
            source.error = line.startsWith('Error: D3D11CreateDevice(hardware)')
              ? 'D3D11CreateDevice(hardware)' : 'publisher error';
          }
          if (traceRtp && /^replay_epoch_us=\d+$/.test(line)) source.epochUs = Number(line.slice('replay_epoch_us='.length));
          if (replay && /^replay_sizing=(restart|continuous)$/.test(line)) source.sizing = line.slice(14);
          if (replay && line === 'replay_encoder=nvenc') source.nvenc = true;
          if (replay && /^replay_stage=(device|opening|opened|ready|closed)$/.test(line)) source.stage = line.slice(13);
          if (liveEncoder && /^encoder_stage=(cuda|nvenc)_[a-z]{3,10}$/.test(line)) source.stage = line.slice(14);
          if (replay && line.startsWith('replay_payload=')) {
            try { (source.payload ??= []).push(JSON.parse(line.slice('replay_payload='.length))); }
            catch { source.failed = true; }
          }
          if (replay && line.startsWith('replay_audio=')) {
            try { (source.audioGaps ??= []).push(JSON.parse(line.slice('replay_audio='.length))); }
            catch { source.failed = true; }
          }
          if (replay && /^replay_repair=\d+$/.test(line)) source.repairs.push(Number(line.slice('replay_repair='.length)));
          if (replay && /^replay_request=\d+$/.test(line)) source.requests.push(Number(line.slice('replay_request='.length)));
          if (replay && /^replay_key=\d+$/.test(line)) source.keys.push(Number(line.slice('replay_key='.length)));
          if (!line.startsWith('viewer_feedback=')) continue;
          try {
            const row = JSON.parse(line.slice(16));
            if (traceRtp && Number.isFinite(row.elapsed_ms) && Number.isFinite(row.at_ms)) {
              source.feedbackOrigin ??= row.at_ms - row.elapsed_ms;
              row.monotonic_ms = source.feedbackOrigin + row.elapsed_ms;
            }
            source.feedback.push(row);
          }
          catch { source.failed = true; }
        }
      });
      // Avoid simultaneous initialization of three driver contexts on
      // this PC. All sources still run together for the entire sample.
      if (liveEncoder) {
        const deadline = performance.now() + 4000;
        while (!source.nvenc && !source.failed && child.exitCode == null && performance.now() < deadline) await sleep(20);
        if (!source.nvenc) throw Error('NVENC startup ' + JSON.stringify([track, child.exitCode, source.stage]));
      }
    }
    const until = Date.now() + 15000;
    let gameLanes;
    for (;;) {
      const current = await presence();
      if (gameAudio) gameLanes = tracks.map(t => replayGameLane(current, t));
      if (tracks.every(t => current.some(row => row.track === t && row.kind === 'video')) &&
          (!gameAudio || gameLanes.every(Boolean))) {
        if (replay && tracks.some(t => !current.some(row => row.track === t && row.codec === codec)))
          throw Error('Generated publisher did not register the replay codec ' + codec);
        break;
      }
      if (Date.now() > until || sources.some(s => s.failed || s.child.exitCode != null || s.child.signalCode != null)) {
        const status = sources.map(s => [s.track, s.child.exitCode, s.child.signalCode, s.failed, s.error, s.hresult, s.stage]);
        throw new Error('Generated publishers did not register all three tracks ' + JSON.stringify(status));
      }
      await sleep(250);
    }
    // Member B and C both watch member A on track 21. Give each
    // selected leg a separate 6 Mbps FIFO, keeping their uplinks clear.
    for (const i of [2, 4].slice(0, impaired)) {
      links.set(i, await makeTestDownlink(localRtc, timestamp, Number(process.env.NOISE_TEST_WATCH_LEG_MS ?? 0)));
      phases.set(i, []);
    }
    // Inject only the same stat selection and playout functions used by
    // the client into the disposable, loopback-only browser fixture.
    if (adaptive) {
      const { selectVideoRtp, videoCandidatePair, recordReceiverSample, updateVideoPlayout } = await import('../../src/browser/streaming.mjs');
      const code = [selectVideoRtp, videoCandidatePair, recordReceiverSample, updateVideoPlayout].join('\n');
      await Promise.all(clients.map(client => client.evaluate(code)));
    }
    const withRtx = process.env.NOISE_TEST_WATCH_RTX === '1';
    await Promise.all(legs.map(async ({ session, track }, i) => {
      const call = clients[i].callHarness.bind(clients[i]);
      const init = await call('initSession', { profile: 'watch-' + i, tracePixels: pixels, traceRtp, traceDecoded, traceOffset: clocks[i]?.offsetMs, delayMs, publish: [], watch: [{ kind: 'video', track, codec, withRtx }] });
      if (!init.codecPrefs?.some(p => p.kind === 'video' && p.applied))
        throw Error('No matching receiver capability for ' + codec + ' on watch ' + i);
      const offer = await call('createCompleteOffer', { iceGatherTimeoutMs: 5000 });
      if (!offer.summary.mediaSections.some(m => m.kind === 'video' &&
          m.codecs.some(c => c.toLowerCase() === codec + '/90000')))
        throw Error('No ' + codec + ' payload in watch offer ' + i);
      const answer = await call('signalNoise', { testLink: links.get(i)?.link, endpoint: '/api/v1/request', session, channel,
        sdp: offer.sdp, tracks: offer.tracks });
      if (!answer.ok) {
        const reason = /^[a-z_]{1,48}$/.test(answer.error) ? answer.error : 'signaling';
        throw new Error('Rejected watch ' + i + ' (' + codec + ', HTTP ' + answer.httpStatus + ', ' + reason + ')');
      }
      if (!(await call('waitForConnected', 12000)).connected) throw new Error('Failed watch ' + i);
      if (withRtx) {
        const hasRtx = summary => summary.mediaSections.some(m => m.kind === 'video' &&
          m.codecs.some(c => /^rtx\/90000$/i.test(c)));
        const offered = hasRtx(offer.summary);
        const answered = hasRtx(answer.answerSummary);
        recorder.record(codec.toUpperCase() + ' retransmission negotiated ' + i, offered && answered, { offered, answered });
      }
    }));
    if (voice) {
      if (traceVoice) {
        for (const _ of sessions) voiceLinks.push(await makeTestUplink(localRtc, timestamp));
      }
      // Three send-only and six receive-only connections. For a limited watch,
      // audio and video from that member share the exact same FIFO.
      await Promise.all(sessions.map((session, source) =>
        clients[source * 2].callHarness('attachVoice', {
          session, channel, source, publish: true, testLink: voiceLinks[source]?.link,
        })));
      if (traceVoice) await Promise.all(sessions.map((_, source) =>
        clients[source * 2].callHarness('traceVoiceSender')));
      await Promise.all(legs.map(({ session, track }, i) =>
        clients[i].callHarness('attachVoice', { session, channel, source: tracks.indexOf(track), publish: false, testLink: links.get(i)?.link })));
      if (gameAudio) await Promise.all(legs.map(({ session, track }, i) => {
        const source = tracks.indexOf(track);
        return clients[i].callHarness('attachVoice', {
          session, channel, source, publish: false, testLink: links.get(i)?.link, game: gameLanes[source], gameDelayMs,
        });
      }));
    }
    await sleep(1800);
    for (const link of voiceLinks) link.measureAndSet(0);
    await Promise.all(audioKinds.flatMap(kind => legs.map(({ track }, i) =>
      clients[i].callHarness('start' + kind + 'Trace', tracks.indexOf(track)))));
    const startMs = timestamp();
    const samples = legs.map(() => []);
    const audioRounds = [];
    // Keep the clean control's normal workload unchanged. Opt in when
    // correlating a concealment with the local sender's handoff log.
    const traceAudioRounds = audioKinds.length > 0 &&
      (cycles.length > 1 || process.env.NOISE_TEST_TRACE_AUDIO_ROUNDS === '1');
    const readAudio = () => Promise.all(audioKinds.map(kind =>
      Promise.all(clients.map(client => client.callHarness('snapshot' + kind + 'Trace')))));
    // The local host retains just 256 one-second watch samples. Read the
    // numeric series in parallel with media sampling, including after the
    // separate stderr diagnostics have reached their per-session bound.
    const history = new Map(), checkpoints = [];
    async function readQueues() {
      const {watch_samples: rows, metrics} = await videoHealth();
      for (const {at_ms, leg, track, queue_ms, peak_queue_ms, queued_frames, viewer_kbps, discarded,
        keyframe_requests, write_failures, shedding} of rows) {
        history.set([at_ms,leg,track].join('/'), {at_ms,leg,track,queue_ms,peak_queue_ms,queued_frames,
          viewer_kbps,discarded,keyframe_requests,write_failures,shedding});
      }
      const {max_queue_delay_ms, shed_events, shed_frames, watch_order_gaps,
        relay_read_drops, relay_delivery_drops, relay_full_drops, watch_queue_drops} = metrics;
      checkpoints.push({at:timestamp(),max_queue_delay_ms,shed_events,shed_frames,
        watch_order_gaps,relay_read_drops,relay_delivery_drops,relay_full_drops,watch_queue_drops});
    }
    // Keep one watch per sender and one per member after the split. At a
    // 45 Mbps shared cap each remaining grant must rise from 7.5 to 12 Mbps.
    const leaving = new Set([1, 2, 5]);
    const split = new Map();
    for (let round = 0; round < rounds + after; round++) {
      if (hitKey && round === rounds) {
        // Center the blackout on the next one-second replay GOP boundary.
        // The rVFC trace runs across the wait. Verify the actual key below.
        const { epochUs, keys } = sources[0];
        const lastKey = epochUs / 1000 + keys.at(-1);
        if (!Number.isFinite(lastKey)) throw new Error('Missing replay keyframe clock');
        const delay = (lastKey + 950 - timestamp()) % 1000;
        await sleep(delay < 0 ? delay + 1000 : delay);
      }
      const applying = cycles.some(c => round === c.start);
      if (applying && traceAudioRounds) {
        audioRounds[round] = await readAudio();
      }
      if (applying || cycles.some(c => round === c.lift)) {
        for (const [i, link] of links) {
          phases.get(i).push(link.measureAndSet(applying && !burstMs ? 6000 : 0, applying ? burstMs : 0));
        }
      }
      if (direct && round === rounds) {
        // Member C also receives A via the native frame path for eight
        // seconds. Existing browser watchers remain subscribed throughout.
        const file = path.join(workDir, 'generated-2.json');
        const fixture = { file, channel, track: 21, duration: 8, manual: false };
        const child = spawn(direct, ['--ignored', '--nocapture', '--exact', 'share_live::replay::watch'], {
          windowsHide: true, stdio: ['ignore', 'ignore', 'pipe'],
          env: { ...process.env, NOISE_TEST_FIXTURE: JSON.stringify(fixture) },
        });
        observer = { child, start: sources[0].feedback.length, log: '' };
        child.on('error', () => { observer.failed = true; });
        child.stderr.setEncoding('utf8').on('data', chunk => {
          observer.log = (observer.log + chunk).slice(-4096);
        });
        observer.closed = new Promise(resolve => child.once('close', code => {
          observer.end = sources[0].feedback.length;
          observer.exit = code;
          resolve();
        }));
      }
      if (release && round === rounds) {
        for (const source of sources) split.set(source.track, source.feedback.length);
        await Promise.all([...leaving].map(i => clients[i].callHarness('closePeer', {})));
      }
      const reuseBaseline = round > 0 && !(hitKey && round === rounds) && !(release && round === rounds);
      const sampling = clients.map(async (client, i) => {
        if (release && round >= rounds && leaving.has(i)) return;
        const result = await client.callHarness('sampleMedia', { durationMs: 2000, pollMs: 200, analyzePixels: false, reuseBaseline });
        // A stalled decoder ties idle inbound records at zero frames. Keep
        // the active receiver's byte/loss counters visible during the gap.
        const receivers = result.inbound.filter(r => r.kind === 'video');
        const v = receivers.sort((a,b) => b.framesDecodedDelta - a.framesDecodedDelta ||
          b.bytesReceivedDelta - a.bytesReceivedDelta)[0];
        const video = result.videoAnalysis[0];
        samples[i].push({ round, receivers: receivers.length,
          inboundBytes: receivers.reduce((sum, r) => sum + r.bytesReceivedDelta, 0),
          frames: v?.framesDecodedDelta, callbacks: video?.rvfcCountDelta,
          playoutMs: video?.playoutMs, playoutError: video?.playoutError,
          playoutSample: video?.playoutSample,
          totalVideoFrames: video?.totalVideoFrames, droppedVideoFrames: video?.droppedVideoFrames,
          fps: v?.intervalMs ? Math.round(10000 * v.framesDecodedDelta / v.intervalMs) / 10 : null,
          minWidth: video?.minWidth, minHeight: video?.minHeight, firstFrameMs: video?.signalingToFirstFrameMs,
          keyframes: v?.keyframes, dropped: v?.dropped, plis: v?.plis, nacks: v?.nacks,
          maxGapMs: video?.maxCallbackGapMs, intervalGapMs: video?.windowGapMs, kbps: v?.deliveredKbps, height: v?.frameHeight,
          decoder: v?.decoderImplementation, efficient: v?.powerEfficientDecoder, codec: v?.codecMimeType });
      });
      // Sample in parallel for timing diagnostics, except immediately before
      // a cap where the baseline must precede the first impaired packet.
      if (traceAudioRounds && !applying) {
        sampling.push(readAudio().then(rows => { audioRounds[round] = rows; }));
      }
      if (cycles.length > 1 && round % 10 === 0) sampling.push(readQueues());
      await Promise.all(sampling);
    }
    const endMs = timestamp();
    // Close the final measurement on the same boundary as the video
    // samples, before audio collection or serializing large CDP traces.
    for (const [i, link] of links) phases.get(i).push(link.measureAndSet(0));
    const finished = await Promise.all(audioKinds.map(kind =>
      Promise.all(legs.map((_, i) => clients[i].callHarness('finish' + kind + 'Trace')))));
    if (cycles.length > 1) {
      await readQueues();
      const rows = [...history.values()];
      const {pass, summary} = replayQueues(rows, legs, startMs, endMs);
      recorder.record('relay queue history', pass && checkpoints.every(c => Object.values(c).every(Number.isFinite)),
        {rows, checkpoints, summary});
    }
    if (traceVoice) {
      for (let source = 0; source < sessions.length; source++) {
        const rows = await clients[source * 2].callHarness('finishVoiceSender');
        const { maxInputGapMs, offeredPackets, droppedPackets } = voiceLinks[source].measureAndSet(0);
        recorder.record('voice publisher clock ' + (source + 1),
          rows.length > 0 && offeredPackets > 0 && droppedPackets === 0, { rows, maxInputGapMs, offeredPackets });
      }
    }
    for (const [k, kind] of audioKinds.entries()) {
      const game = kind === 'Game';
      const voices = finished[k];
      for (const [i, { member, track }] of legs.entries()) {
        const { matched, ...stats } = voices[i];
        const times = matched.filter(t => t >= startMs && t <= endMs);
        const boundaries = [startMs, ...times, endMs];
        const maxToneGapMs = Math.max(...boundaries.slice(1).map((t, j) => t - boundaries[j]));
        const seconds = Math.max(endMs - startMs, stats.intervalMs) / 1000;
        const id = game ? track + 100 : tracks.indexOf(track) + 1;
        const packetMs = game ? gamePacketMs : 20;
        recorder.record((game ? 'simultaneous game Opus ' : 'simultaneous Opus ') + member + '/' + id,
          stats.foreign === 0 && maxToneGapMs <= 250 && stats.maxRms >= 0.01 &&
          times.length >= 0.95 * stats.polls &&
          stats.polls >= 0.90 * 40 * seconds && audioPacketCadence(stats.packets,seconds,packetMs) &&
          Number.isFinite(stats.lost) && stats.lost <= 0.05 * (stats.packets + stats.lost) &&
          Number.isFinite(stats.concealed) && stats.concealed <= 0.05 * stats.samples &&
          stats.samples - stats.concealed >= 0.95 * 48000 * seconds,
          { ...stats, packetMs, sharedDownlink: links.has(i), matched: times.length, maxToneGapMs, startMs, endMs });
        const continuity = audioContinuity(stats, links.has(i), burstMs);
        const windows = audioRounds.map((rows, round) => {
          // The first getStats snapshot can already contain damage.
          const before = round === 0 ? null : rows[k][i];
          const after = (audioRounds[round + 1] ?? finished)[k][i];
          return {round, fromMs:before?.atMs ?? stats.startedAtMs, toMs:after.atMs,
            ...audioWindow(before, after, links.has(i))};
        });
        const damage = windows.filter(d => d.concealed || d.lost || d.foreign || d.unreadable);
        recorder.record(kind + ' continuity ' + member + '/' + id, continuity.pass, {...continuity, damage, windows});
        if (!audioRounds.length) continue;
        for (const [j, {start, end}] of cycles.entries()) {
          const next = audioRounds[end] ?? finished;
          const cycle = cycleAudio(audioRounds[start][k][i], next[k][i], links.has(i));
          recorder.record('cycle ' + (j + 1) + ' ' + kind + ' ' + member + '/' + id, cycle.pass, cycle);
        }
      }
    }
    if (observer) {
      const match = observer.log.match(/^direct_watch=(.+)$/m);
      const stats = match && JSON.parse(match[1]);
      const feedback = sources[0].feedback;
      const hints = feedback.map(s => desktop ? s.ceiling : s.hint);
      const before = hints.slice(0, observer.start).slice(-4);
      const during = hints.slice(observer.start + 4, observer.end - 4);
      const after = hints.slice(observer.end).slice(-4);
      const live = samples => samples.length === 4 && samples.every(k => k > 0);
      recorder.record('direct subscriber suppresses advisory hint only while joined',
        !!stats && !observer.failed && observer.exit === 0 && live(before) &&
        during.length >= 12 && during.every(k => k === null) && live(after),
        { stats, before, during, after, start: observer.start, end: observer.end });
    }
    if (traceRtp) {
      for (const [i, { member, track }] of legs.entries()) {
        const [trace] = await clients[i].callHarness('readRtpTrace');
        const { epochUs } = sources.find(s => s.track === track);
        const score = scoreReplay(track, epochUs, trace, startMs, endMs);
        const scoreCycles = (stage, rows) => {
          if (cycles.length < 2) return;
          const measures = phases.get(i) ?? phases.values().next().value;
          cycles.forEach((_, j) => {
            const [begin, lift, finish] = measures.slice(j * 2, j * 2 + 3).map(m => m.boundaryMs);
            const stop = Math.min(endMs, finish);
            const part = scoreReplay(track, epochUs, rows, begin, stop);
            recorder.record('cycle ' + (j + 1) + ' ' + stage + ' ' + member + '/' + track, part.pass,
              {...part, startMs:begin, liftMs:lift, endMs:stop, restricted:links.has(i)});
          });
        };
        scoreCycles('callback', trace);
        recorder.record('scheduled replay to video callback ' + member + '/' + track,
          score.pass, { ...score, startMs, endMs, epochUs, trace, clock: clocks[i],
            endWallOffsetMs: Date.now() - timestamp() });
        if (traceDecoded) {
          // A frame delivered by the track processor is never credited as
          // presented. Score the two stages separately on the same clock.
          const [decoded] = await clients[i].callHarness('readDecodeTrace');
          const frames = decoded?.frames ?? [];
          const diagnostic = scoreReplay(track, epochUs, frames, startMs, endMs);
          scoreCycles('decoded', frames);
          recorder.record('decoded track observation ' + member + '/' + track,
            decoded?.error === null && diagnostic.pass, { ...diagnostic, error: decoded?.error,
              startMs, endMs, epochUs, trace: frames, clock: clocks[i] });
        }
      }
    }
    if (pixels) {
      // Flush the publishers' 250 ms ledger batches without extending scoring.
      await sleep(550);
      for (const [i, { member, track }] of legs.entries()) {
        const [trace] = await clients[i].callHarness('readPixelTrace');
        const { presents } = sources.find(s => s.track === track);
        const score = scorePixels(track, presents, trace, startMs, endMs);
        recorder.record('source Present to browser pixels ' + member + '/' + track,
          score.pass, { ...score, startMs, endMs, delayMs, trace });
      }
    }
    for (const [i, { member, track }] of legs.entries()) {
      recorder.record('simultaneous ' + codec.toUpperCase() + ' watch ' + member + '/' + track,
        (!adaptive || samples[i].some(s => s.playoutMs === 25)) &&
        samples[i].every(s => !s.playoutError && s.frames > 0 && s.callbacks > 0 && s.codec?.toLowerCase() === 'video/' + codec &&
          s.height === 1440 && s.minHeight === 1440 && s.minWidth === 2560 && s.maxGapMs != null && s.maxGapMs <= 250), { delayMs, samples: samples[i] });
      if (links.has(i)) {
        const measures = phases.get(i);
        if (hitKey) {
          const start = measures[0].boundaryMs;
          const source = sources[0];
          const offsets = source.keys.map(ms => source.epochUs / 1000 + ms - start)
            .filter(ms => ms >= 0 && ms < burstMs);
          recorder.record('keyframe sent during outage ' + member + '/' + track,
            offsets.length > 0, { offsets });
        }
        recorder.record('downlink verified ' + member + '/' + track,
          verifiedDownlink(measures, cycles, burstMs), { measures, burstMs });
      }
      if (impaired) {
        const recoveries = cycles.map(c => replayRecovery(samples[i], c, baselineKbps));
        if (adaptive && cycles.length > 1) {
          cycles.forEach(({lift, end}, j) => {
            const delays = samples[i].slice(lift, end).map(s => s.playoutMs);
            recorder.record('cycle ' + (j + 1) + ' playout ' + member + '/' + track,
              delays.includes(25), { delays });
          });
        }
        recorder.record('uncapped recovery ' + member + '/' + track,
          recoveries.every(r => r.pass), { baselineKbps, requiredKbps: recoveries[0].requiredKbps,
            lastKbps: recoveries.at(-1).lastKbps, recoveries });
      }
      if (release && !leaving.has(i)) {
        const last = samples[i].slice(-3);
        recorder.record('delivered recovery ' + member + '/' + track,
          last.every(s => s.kbps >= 10200), { lastKbps: last.map(s => s.kbps) });
      }
    }
    for (const { track, feedback, child, failed, presents, captures, repairs, requests, keys, nvenc, payload, audioGaps, sizing } of sources) {
      if (replay) recorder.record('replay encoder ' + track, !!nvenc === (process.env.NOISE_TEST_REPLAY_NVENC === '1') &&
        (sizing ?? '') === (process.env.NOISE_TEST_H264_SIZING || ''),
        { encoder: nvenc ? 'nvenc' : ({ av1: 'libaom-ivf', h264: 'libx264-annexb', h265: 'libx265-annexb' })[codec],
          codec, sizing, payload, audioGaps, traceAudioRounds, gameDelayMs, gamePacketMs,
          injectedAudioJitter: track === 23 && process.env.NOISE_TEST_AUDIO_JITTER === '1' });
      if (nvenc && baselineKbps >= 6000) {
        const score = steadyPayload(payload);
        recorder.record('steady encoder output ' + track, score.pass, score);
      }
      recorder.record('generated publisher ' + track, !failed && child.exitCode == null && child.signalCode == null &&
        feedback.filter(s => s.grant > 0 && (manual ? s.effective === s.grant :
          (desktop ? s.ceiling : s.hint) > 0)).length >= 2,
        { manual, desktopPublisher: !!desktop, replay: !!replay, nativeScene, ...(replay ? { repairMs: repairs, requestMs: requests, keyMs: keys } : {}), feedback, ...(pixels ? { presents, captures } : {}) });
      if (release) {
        const boundary = split.get(track);
        const initial = feedback.slice(0, boundary).slice(-3);
        const end = feedback.slice(boundary).slice(-3);
        recorder.record('shared budget released ' + track,
          initial.length === 3 && initial.every(s => s.grant === 7500) &&
          end.length === 3 && end.every(s => s.grant === 12000 && s.effective >= 10200),
          { boundary, before: initial.map(s => s.grant), after: end.map(s => s.grant) });
      }
    }
  } finally {
    if (observer) {
      if (observer.child.exitCode == null) observer.child.kill();
      await observer.closed;
    }
    for (const link of links.values()) link.close();
    for (const link of voiceLinks) link.close();
    if (replay) {
      for (const { child } of sources) child.stdin?.end();
      await Promise.race([Promise.all(sources.map(s => s.closed)), sleep(3000, undefined, { ref: false })]);
      for (const s of sources) recorder.record('replay teardown ' + s.track, s.stage === 'closed' && s.child.exitCode === 0,
        { stage: s.stage, exit: s.child.exitCode });
    }
    for (const { child } of sources) if (child.exitCode == null) child.kill();
    await Promise.all(sources.map(s => s.closed));
    await Promise.allSettled(clients.slice(first.length).map(client => client.close()));
  }
}

// Same Windows host only. Present is the Instant immediately before S_OK.
// Date.now() is sampled after the canvas read. Charge its final millisecond
// to the observation. This is a readback measurement, not physical scanout.
export function scorePixels(track, presents, trace, start, end) {
  return scoreFrames(presents, trace, start, end, code =>
    (code >>> 16) === 0xa0 + track - 20 ? code & 0xffff : -1);
}

// rVFC timestamp identity measures browser presentation callbacks only.
// Includes encoding only with the explicit NVENC source. No pixel readback.
export function scoreReplay(track, epochUs, trace, start, end) {
  if (!Number.isSafeInteger(epochUs) || epochUs > start * 1000 ||
      end * 1000 - epochUs > 720_000_000) throw new Error('Invalid local replay clock');
  const ticks = Math.ceil((end * 1000 - epochUs) * 60 / 1e6) + 1;
  const schedule = Array.from({ length: ticks }, (_, id) => [id, epochUs + Math.floor(id * 1e6 / 60)]);
  return scoreFrames(schedule, trace, start, end, stamp =>
    Number.isInteger(stamp) && stamp % 1500 === track ? (stamp - track) / 1500 : -1);
}

function scoreFrames(presents, trace, start, end, decodeId) {
  const eligible = presents.filter(([, us]) => us >= start * 1000 && us < (end - 75) * 1000);
  const sent = new Map(presents);
  const observed = new Map();
  let unreadable = 0, foreign = 0, reversed = 0, duplicates = 0, lastId = -1;
  let last = start, gapMs = 0;
  for (const [code, at] of trace) {
    if (at < start || at >= end) continue;
    if (code === -1) { unreadable++; continue; }
    const id = decodeId(code);
    if (!sent.has(id)) { foreign++; continue; }
    if (id < lastId || at < last || (at + 1) * 1000 < sent.get(id)) { reversed++; continue; }
    if (id === lastId) { duplicates++; continue; }
    lastId = id;
    gapMs = Math.max(gapMs, at - last);
    last = at;
    observed.set(id, at);
  }
  gapMs = Math.max(gapMs, end - last);
  const latency = eligible.filter(([id]) => observed.has(id))
    .map(([id, us]) => (observed.get(id) + 1) * 1000 - us).sort((a,b) => a - b);
  const rank = Math.ceil(eligible.length * 0.95);
  const onTime = latency.filter(us => us <= 75000).length;
  // A missed source tick is possible. Only successful Presents belong
  // in the denominator, and their IDs and timestamps must increase.
  const complete = presents[0]?.[1] <= start * 1000 && presents.at(-1)?.[1] >= end * 1000 &&
    presents.every(([id, us], i) => Number.isInteger(id) && id >= 0 && id <= 0xffff &&
      Number.isSafeInteger(us) && (!i || (id > presents[i-1][0] && us > presents[i-1][1])));
  const pass = complete && rank > 0 && onTime >= rank && gapMs <= 250 &&
    !unreadable && !foreign && !reversed && sent.size === presents.length;
  return { pass, complete, eligible: eligible.length, matched: latency.length, onTime,
    missing: eligible.length - latency.length, p95Us: latency[rank-1] ?? null,
    matchedP95Us: latency[Math.ceil(latency.length * .95)-1] ?? null,
    gapMs, unreadable, foreign, reversed, duplicates };
}
