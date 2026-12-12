// Three synthetic publishers. A separate headless browser per
// watch keeps one peer per video and two subscriptions per test member.
import { makeTestDownlink } from './test-downlink.mjs';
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

export async function runThreeShares({ recorder, localRtc, workDir, channel, sessions, address, pin,
  probe, first, browser, spkiPins, budgetKbps, origin, disableMdnsObfuscation, presence }) {
  const tracks = [21, 22, 23];
  const clients = [...first], sources = [];
  const desktop = process.env.NOISE_TEST_SELECTED_PUBLISHER;
  // A test-only AV1 replay isolates encoder-independent transport behavior if the
  // interactive WGC/D3D11 session is unavailable. Never switch implicitly.
  const replay = process.env.NOISE_TEST_REPLAY_PUBLISHER;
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
  const links = new Map(), phases = new Map();
  const limitRounds = Number(process.env.NOISE_TEST_LIMIT_ROUNDS ?? 10);
  if (!Number.isInteger(limitRounds) || limitRounds < 10 || limitRounds > 30 ||
      (limitRounds !== 10 && (!impaired || burstMs))) throw new Error('Use 10–30 rounds for a sustained cap');
  const after = release ? 15 : burstMs ? 10 : impaired ? limitRounds + 12 : direct ? 10 : 0;
  let observer;
  const duration = String(38 + (rounds + after) * 2);
  if (Number(duration) > 300) throw new Error('Reduce the round count to fit a 300 s publisher lifetime');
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
      const child = spawn(command, args, { windowsHide: true, stdio: ['ignore', 'ignore', 'pipe'],
        env: { ...process.env, NOISE_TEST_TRACE_GRANTS: '1',
          ...(desktop || replay ? { NOISE_TEST_FIXTURE: JSON.stringify({ file, channel, track, duration: Number(duration), manual, pixels }) } : {}) } });
      const closed = new Promise(resolve => child.once('close', resolve));
      const source = { child, track, repairs: [], requests: [], keys: [], feedback: [], presents: [], captures: [], lines: '', closed };
      sources.push(source);
      child.on('error', () => { source.failed = true; });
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
    }
    const until = Date.now() + 15000;
    for (;;) {
      const current = await presence();
      if (tracks.every(t => current.some(row => row.track === t && row.kind === 'video'))) break;
      if (Date.now() > until || sources.some(s => s.failed || s.child.exitCode != null || s.child.signalCode != null)) {
        const status = sources.map(s => [s.track, s.child.exitCode, s.child.signalCode, s.failed, s.error, s.hresult]);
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
      const { selectVideoRtp, recordReceiverSample, updateVideoPlayout } = await import('../../src/browser/streaming.mjs');
      const code = [selectVideoRtp, recordReceiverSample, updateVideoPlayout].join('\n');
      await Promise.all(clients.map(client => client.evaluate(code)));
    }
    const withRtx = process.env.NOISE_TEST_WATCH_RTX === '1';
    await Promise.all(legs.map(async ({ session, track }, i) => {
      const call = clients[i].callHarness.bind(clients[i]);
      await call('initSession', { profile: 'watch-' + i, tracePixels: pixels, traceRtp, traceDecoded, traceOffset: clocks[i]?.offsetMs, delayMs, publish: [], watch: [{ kind: 'video', track, codec: 'av1', withRtx }] });
      const offer = await call('createCompleteOffer', { iceGatherTimeoutMs: 5000 });
      const answer = await call('signalNoise', { testLink: links.get(i)?.link, endpoint: '/api/v1/request', session, channel,
        sdp: offer.sdp, tracks: offer.tracks });
      if (!answer.ok || !(await call('waitForConnected', 12000)).connected) throw new Error('Failed watch ' + i);
      if (withRtx) {
        const hasRtx = summary => summary.mediaSections.some(m => m.kind === 'video' &&
          m.codecs.some(c => /^rtx\/90000$/i.test(c)));
        const offered = hasRtx(offer.summary);
        const answered = hasRtx(answer.answerSummary);
        recorder.record('AV1 retransmission negotiated ' + i, offered && answered, { offered, answered });
      }
    }));
    if (voice) {
      // Three send-only and six receive-only connections. For a limited watch,
      // audio and video from that member share the exact same FIFO.
      await Promise.all(sessions.map((session, source) =>
        clients[source * 2].callHarness('attachVoice', { session, channel, source, publish: true })));
      await Promise.all(legs.map(({ session, track }, i) =>
        clients[i].callHarness('attachVoice', { session, channel, source: tracks.indexOf(track), publish: false, testLink: links.get(i)?.link })));
    }
    await sleep(1800);
    if (voice) await Promise.all(legs.map(({ track }, i) =>
      clients[i].callHarness('startVoiceTrace', tracks.indexOf(track))));
    const startMs = timestamp();
    const samples = legs.map(() => []);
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
      if (impaired && (round === rounds || round === rounds + (burstMs ? 1 : limitRounds))) {
        for (const [i, link] of links) {
          phases.get(i).push(link.measureAndSet(round === rounds && !burstMs ? 6000 : 0, round === rounds ? burstMs : 0));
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
      await Promise.all(clients.map(async (client, i) => {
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
      }));
    }
    const endMs = timestamp();
    if (voice) {
      const voices = await Promise.all(legs.map((_, i) => clients[i].callHarness('finishVoiceTrace')));
      for (const [i, { member, track }] of legs.entries()) {
        const { matched, ...stats } = voices[i];
        const times = matched.filter(t => t >= startMs && t <= endMs);
        const boundaries = [startMs, ...times, endMs];
        const maxToneGapMs = Math.max(...boundaries.slice(1).map((t, j) => t - boundaries[j]));
        const seconds = (endMs - startMs) / 1000;
        recorder.record('simultaneous Opus ' + member + '/' + (tracks.indexOf(track) + 1),
          stats.foreign === 0 && maxToneGapMs <= 250 && stats.maxRms >= 0.01 &&
          times.length >= 0.95 * stats.polls &&
          stats.polls >= 0.90 * 40 * seconds && stats.packets >= 0.95 * 50 * seconds &&
          Number.isFinite(stats.lost) && stats.lost <= 0.05 * (stats.packets + stats.lost) &&
          Number.isFinite(stats.concealed) && stats.concealed <= 0.05 * stats.samples &&
          stats.samples - stats.concealed >= 0.95 * 48000 * seconds,
          { ...stats, sharedDownlink: links.has(i), matched: times.length, maxToneGapMs, startMs, endMs });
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
        recorder.record('scheduled replay to video callback ' + member + '/' + track,
          score.pass, { ...score, startMs, endMs, epochUs, trace, clock: clocks[i],
            endWallOffsetMs: Date.now() - timestamp() });
        if (traceDecoded) {
          // A frame delivered by the track processor is never credited as
          // presented. Score the two stages separately on the same clock.
          const [decoded] = await clients[i].callHarness('readDecodeTrace');
          const frames = decoded?.frames ?? [];
          const diagnostic = scoreReplay(track, epochUs, frames, startMs, endMs);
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
      recorder.record('simultaneous AV1 watch ' + member + '/' + track,
        (!adaptive || samples[i].some(s => s.playoutMs === 25)) &&
        samples[i].every(s => !s.playoutError && s.frames > 0 && s.callbacks > 0 && /av1/i.test(s.codec) &&
          s.height === 1440 && s.minHeight === 1440 && s.minWidth === 2560 && s.maxGapMs != null && s.maxGapMs <= 250), { delayMs, samples: samples[i] });
      if (links.has(i)) {
        const measures = phases.get(i);
        measures.push(links.get(i).measureAndSet(0));
        if (hitKey) {
          const start = measures[0].boundaryMs;
          const source = sources[0];
          const offsets = source.keys.map(ms => source.epochUs / 1000 + ms - start)
            .filter(ms => ms >= 0 && ms < burstMs);
          recorder.record('keyframe sent during outage ' + member + '/' + track,
            offsets.length > 0, { offsets });
        }
        const injected = burstMs
          ? measures[1].droppedPackets > 0 && measures[1].lastDrop - measures[1].firstDrop <= burstMs + 1
          : measures[1].meanKbps > 0 && measures[1].meanKbps <= 6100;
        recorder.record('downlink verified ' + member + '/' + track,
          measures[0].meanKbps > 6000 && injected && measures[2].meanKbps > 6000, { measures, burstMs });
      }
      if (impaired) {
        const last = samples[i].slice(-3);
        const requiredKbps = Math.ceil(0.85 * baselineKbps);
        recorder.record('uncapped recovery ' + member + '/' + track,
          last.length === 3 && last.every(s => s.kbps >= requiredKbps && s.intervalGapMs != null && s.intervalGapMs <= 250),
          { baselineKbps, requiredKbps, lastKbps: last.map(s => s.kbps) });
      }
      if (release && !leaving.has(i)) {
        const last = samples[i].slice(-3);
        recorder.record('delivered recovery ' + member + '/' + track,
          last.every(s => s.kbps >= 10200), { lastKbps: last.map(s => s.kbps) });
      }
    }
    for (const { track, feedback, child, failed, presents, captures, repairs, requests, keys } of sources) {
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
// It cannot verify captured pixels or account for a live encoder's cost.
export function scoreReplay(track, epochUs, trace, start, end) {
  if (!Number.isSafeInteger(epochUs) || epochUs > start * 1000 ||
      end * 1000 - epochUs > 300_000_000) throw new Error('Invalid local replay clock');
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
