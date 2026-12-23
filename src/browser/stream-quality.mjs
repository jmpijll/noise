// One best-effort report per active video leg every five seconds. Never
// forward raw WebRTC stats, titles, DOM values, device ids or encoder names.
const SEND_STATES = ['cpu', 'bandwidth', 'none', 'other'];
const WATCH_STATES = ['active', 'hidden', 'paused', 'stalled', 'waiting', 'startup', 'static'];
const FALLBACKS = ['pending','helper_missing','probe_failed','bridge_outdated','check_failed','compatibility','disabled','native_retry','unsupported_codec'];

export function qualitySample(m, sender) {
  const metrics = {};
  // Match telemetry.rs. A bad counter must not invalidate an entire report.
  function add(name, value, multiplier = 1, max = 100_000_000) {
    if (Number.isFinite(value) && value >= 0 && value * multiplier <= max)
      metrics[name] = Math.round(value * multiplier);
  }
  if (m.width > 0) add('width',m.width,1,16384);
  if (m.height > 0) add('height',m.height,1,16384);
  add('fps',m.fps,1,1000);
  add('kbps',m.mbps,1000);
  add('keyframes',m.keyFrames);
  const sample = {path: sender ? sender.nativeReady ? 'nvenc' : 'browser' : 'viewer', metrics};
  if (typeof m.hw === 'boolean') sample.hardware = m.hw;
  if (sender) {
    if (!sender.nativeReady && FALLBACKS.includes(sender.browserReason)) sample.browser_reason = sender.browserReason;
    const reason = m.reason ?? sender.limit;
    if (SEND_STATES.includes(reason)) sample.state = reason;
    add('plis',m.plis);
    add('nacks',m.nacks);
    add('rtx_packets',m.rtxPackets);
    add('packet_delay_ms',m.packetDelayMs);
    add('requested_fps',sender.options?.fps,1,1000);
    add('requested_kbps',m.requested_kbps ?? sender.options?.bitrate * 1000);
    add('grant_kbps',m.host_grant_kbps ?? sender.allocation?.effective_kbps);
    add('viewer_kbps',m.viewer_ceiling_kbps);
    add('uplink_kbps',m.uplink_ceiling_kbps);
    add('target_kbps',m.effective_kbps ?? m.targetKbps);
    add('capture_fps',m.captureFps,1,1000);
    if (m.captureWidth > 0) add('capture_width',m.captureWidth,1,16384);
    if (m.captureHeight > 0) add('capture_height',m.captureHeight,1,16384);
    add('available_kbps',m.availableKbps);
    add('scale_pct',m.scale,100);
    add('encode_us',m.encodeMs,1000);
    add('rtt_ms',m.rttMs);
    add('loss_bp',m.lossPct,100,10000);
  } else {
    if (WATCH_STATES.includes(m.playbackState)) sample.state = m.playbackState;
    add('rtt_ms',m.rtt);
    add('loss_bp',m.recentLoss === undefined ? m.loss : m.recentLoss,100,10000);
    add('decode_us',m.recentDecodeMs,1000);
    add('buffer_ms',m.buffer);
    add('buffer_target_ms',m.bufferTarget);
    add('buffer_min_ms',m.bufferMinimum);
    add('jitter_ms',m.jitterMs);
    add('dropped',m.dropped);
    add('freezes',m.freezes);
    add('freeze_ms',m.freezesDur,1000);
    add('frame_age_ms',m.msSinceDecoded);
    add('presentation_age_ms',m.msSincePresented);
    add('compositor_fps',m.compositorFps,1,1000);
    add('playout_ms',m.playoutMs);
  }
  return sample;
}

// Only the separate game receiver for the selected picture is eligible.
// Read it once per due video report. Never inspect a voice connection or
// retain the raw report, track labels, levels or implementation strings.
const gameReads = new WeakSet();
async function gameCounters(pc) {
  if (gameReads.has(pc)) return null;
  let timer;
  try {
    // getStats itself cannot be cancelled. A deadline must not leave
    // another request accumulating every five seconds on a hung peer.
    const reading = Promise.resolve(pc.getStats());
    gameReads.add(pc);
    const report = await Promise.race([
      reading.finally(() => gameReads.delete(pc)),
      new Promise(resolve => { timer = setTimeout(resolve, 150); }),
    ]);
    if (!report) return null;
    const rows = [...report.values()].filter(r => r.type === 'inbound-rtp' && r.kind === 'audio');
    if (rows.length !== 1) return null;
    const r = rows[0];
    if (!Number.isSafeInteger(r.ssrc) || !Number.isFinite(r.timestamp)) return null;
    return {ssrc:r.ssrc, timestamp:r.timestamp, lost:r.packetsLost, jitter:r.jitter,
      concealed:r.concealedSamples, delay:r.jitterBufferDelay, count:r.jitterBufferEmittedCount};
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

function addGameMetrics(m, before, now) {
  const add = (name, value) => {
    if (Number.isFinite(value) && value >= 0 && value <= 10000) m[name] = Math.round(value);
  };
  if (Number.isFinite(now.jitter)) add('game_jitter_ms', now.jitter * 1000);
  if (!before || before.ssrc !== now.ssrc) return;
  const interval = now.timestamp - before.timestamp;
  if (interval < 4000 || interval > 8000) return;
  const delta = k => Number.isFinite(now[k]) && Number.isFinite(before[k]) ? now[k] - before[k] : NaN;
  const count = delta('count');
  if (count < 0 || delta('concealed') < 0 || delta('delay') < 0) return;
  // Noise streams game audio as 48 kHz Opus. Concealment is measured
  // per channel, including on stereo tracks.
  add('game_concealed_ms', delta('concealed') / 48);
  add('game_lost', delta('lost'));
  if (count > 0) add('game_buffer_ms', delta('delay') * 1000 / count);
}

// Sum disjoint helper intervals. Retain one actual slow frame, never
// combine stage peaks from different pictures or forward raw helper data.
const pipelineSums = ['span_ms','fresh','repeats','skipped','expired','short','failed','late','delivered',
  'sent_packets','lost_packets','queue_cuts','miss_cuts','rollbacks','drains'];
const pipelineMax = ['max_queue_us','max_ack_us','rtt_ms'];
const stages = ['rate_us','input_us','submit_us','output_us'];
function mergePipeline(prev, p) {
  const valid = value => Number.isInteger(value) && value >= 0 && value <= 0xffffffff;
  if (!p || ![...pipelineSums,...pipelineMax].every(k => valid(p[k])) ||
      !p.span_ms || !valid(p.capture_age_ms) || p.late > p.delivered) return null;
  const next = {capture_age_ms:p.capture_age_ms};
  if (typeof p.minimized === 'boolean') next.minimized = p.minimized;
  for (const k of pipelineSums) next[k] = Math.min(0xffffffff, (prev?.[k] ?? 0) + p[k]);
  for (const k of pipelineMax) next[k] = Math.max(prev?.[k] ?? 0, p[k]);
  const frame = p.peak;
  if (frame && valid(frame.total_us) && stages.every(k => valid(frame[k])) &&
      stages.reduce((sum,k) => sum + frame[k], 0) <= frame.total_us &&
      frame.total_us > (prev?.peak?.total_us ?? -1)) {
    next.peak = {total_us:frame.total_us};
    for (const k of stages) next.peak[k] = frame[k];
  } else if (prev?.peak) next.peak = prev.peak;
  return next;
}

export function qualityReporter(store, enabled, clock = () => performance.now(), online = () => true,
    gamePeer = () => null) {
  let legs = new WeakMap();
  let frameEpoch = 0;
  const seen = new WeakMap();
  const pending = new Set();
  const report = (room, leg, publication, sending) => {
    // The host currently accepts only NVENC and browser sender paths.
    if (!leg || (sending && leg.mac)) return;
    const measurement = sending ? leg.metrics : leg.stats;
    const fresh = measurement && seen.get(leg) !== measurement;
    if (measurement) seen.set(leg, measurement);
    let history = legs.get(leg);
    // The host accepts a viewer only after the receiving connection is live.
    if (!room?.qualityReports || !publication || (!sending && !leg.connected) ||
        !enabled() || store.cancel.signal.aborted) {
      report.stop(leg);
      return;
    }
    const {track, generation} = publication;
    const channel = room.channel;
    const watchId = leg.nativeWatchId ?? leg.peer?.watchId;
    const watch = !sending && Number.isSafeInteger(watchId) ? watchId : null;
    if (history && (history.generation !== generation || history.track !== track ||
        history.channel !== channel || history.watch !== watch)) {
      history.pending?.abort();
      legs.delete(leg);
      history = null;
    }
    if (!Number.isSafeInteger(generation) || !Number.isInteger(track) || !online()) return;
    if (!history) {
      history = {channel, generation, track, watch, next:0};
      legs.set(leg, history);
    }
    const now = clock();
    if (now < history.next - 5000) return; // still in transport backoff
    // Arm the existing callback at connection time. The first stall can
    // begin before a second getStats tick makes the rate measurable.
    if (!sending && room.gapReports && leg.vfcSupported &&
        !['paused','hidden'].includes(measurement?.playbackState)) {
      if (history.gaps?.epoch !== frameEpoch) history.gaps = {epoch:frameEpoch};
    } else history.gaps = null;
    // A replacement may be sending before the matching settings are
    // committed. Mark that reading seen, but never mix the two generations.
    if (!room.pipelineReports || !sending || !leg.nativeReady || leg.switching) history.pipeline = null;
    if (!fresh || (sending && leg.switching)) return;
    // Keep the cadence, but never mix pressure across counter resets,
    // deliberate switches, long pauses or an expired reporting window.
    // Visible frame callbacks have an independent clock across RTP resets.
    const dt = measurement.intervalMs;
    if ((dt === 0 && history.last != null) || dt >= 4000 || now - history.last > 5000) {
      history.pipeline = null;
      history.min = history.max = history.peakDelay = history.peakLoss = null;
    }
    if (dt != null && (dt < 500 || dt >= 4000) && !measurement.sustainedFreeze) return;
    // At startup Edge reported 74 fps on a 60 fps native publication,
    // without a byte delta. Wait for comparable counters before spending
    // the first reporting interval. A stalled startup still needs visibility.
    if (!sending && leg.sampleWindow && !measurement.sustainedFreeze &&
        (leg.sampleWindow.at(-1)?.dtMs ?? 0) < 500) return;
    history.last = now;
    const sample = qualitySample(measurement, sending ? leg : null);
    if (room.pipelineReports && sample.path === 'nvenc')
      history.pipeline = mergePipeline(history.pipeline, measurement.pipeline);
    if (watch != null) sample.watch_id = watch;
    const m = sample.metrics;
    // A one-second send queue spike can disappear before the next report.
    // Retain only the largest interval mean. An older host rejects extra keys.
    const pressure = room.pressureReports && sample.path === 'browser';
    if (!pressure) history.peakDelay = null;
    else if (m.packet_delay_ms != null)
      history.peakDelay = Math.max(history.peakDelay ?? 0, m.packet_delay_ms);
    // A receiver report can return to zero before the next POST. This is
    // the highest fresh RTCP fraction observed, not a count of lost packets.
    if (!room.lossPeakReports || sample.path !== 'browser') history.peakLoss = null;
    else if (m.loss_bp != null) history.peakLoss = Math.max(history.peakLoss ?? 0, m.loss_bp);
    if (m.fps != null) history.min = Math.min(history.min ?? Infinity, m.fps);
    if (m.frame_age_ms != null) history.max = Math.max(history.max ?? 0, m.frame_age_ms);
    if (now < history.next || history.pending || !Object.keys(m).length) return;
    // WebRTC can decode every picture while the video element drops some
    // before presentation. These cumulative counters overlap WebRTC drops.
    // Only read them on an enabled, due report to a host accepting both.
    if (!sending && room.playbackReports) {
      try {
        const q = leg.video?.getVideoPlaybackQuality?.();
        const total = q?.totalVideoFrames, dropped = q?.droppedVideoFrames;
        if (Number.isSafeInteger(total) && total > 0 && total <= 100_000_000 &&
            Number.isSafeInteger(dropped) && dropped >= 0 && dropped <= total) {
          m.playback_total = total;
          m.playback_dropped = dropped;
        }
      } catch { /* Playback statistics are optional. */ }
    }
    if (history.min != null) m.min_fps = history.min;
    if (pressure && history.peakDelay != null) m.max_packet_delay_ms = history.peakDelay;
    if (history.peakLoss != null) m.max_loss_bp = history.peakLoss;
    if (pressure && measurement.codec === 'h264' && Number.isFinite(measurement.qp) &&
        measurement.qp >= 0 && measurement.qp <= 51) m.h264_qp = Math.round(measurement.qp);
    if (history.max != null) m.max_frame_age_ms = history.max;
    const gaps = history.gaps;
    if (gaps?.peak > 0) {
      m.max_callback_gap_ms = Math.round(gaps.peak);
      gaps.peak = 0;
    }
    history.min = history.max = history.peakDelay = history.peakLoss = null;
    if (history.pipeline) sample.pipeline = history.pipeline;
    history.pipeline = null;
    history.next = now + 5000;
    // Neither a timeout nor a refused report should interfere with playback.
    const abort = new AbortController();
    history.pending = abort;
    pending.add(abort);
    const backoff = () => {
      history.gaps = null;
      history.next = clock() + 30000;
    };
    const timeout = setTimeout(() => {
      backoff();
      abort.abort();
    }, 3000);
    abort.signal.addEventListener('abort', () => {
      if (history.pending === abort) history.pending = null;
      pending.delete(abort);
      clearTimeout(timeout);
    }, {once:true});
    const current = () => enabled() && online() && !abort.signal.aborted &&
      !store.cancel.signal.aborted && legs.get(leg) === history;
    Promise.resolve().then(async () => {
      if (!current()) return;
      const pc = !sending && room.gameReports ? gamePeer(leg) : null;
      if (pc) {
        const counters = await gameCounters(pc);
        if (!current()) return;
        if (room.gameReports && gamePeer(leg) === pc && counters) {
          const last = history.game;
          const before = last?.pc === pc && last.epoch === frameEpoch ? last.counters : null;
          // A late snapshot must not rewind the baseline and make a
          // subsequent duplicate look like a new measurement.
          if (before?.ssrc !== counters.ssrc || counters.timestamp > before.timestamp) {
            addGameMetrics(m, before, counters);
            history.game = {pc, epoch:frameEpoch, counters};
          }
        } else history.game = null;
      } else history.game = null;
      return store.host('streaming', {op:'report_quality',channel,track,generation,sample},
        {purge:false,signal:abort.signal});
    }).catch(() => {
      if (history.pending === abort) backoff();
    }).finally(() => {
      clearTimeout(timeout);
      pending.delete(abort);
      if (history.pending === abort) history.pending = null;
    });
  };
  // Completed callback intervals can catch sub-second interruptions that
  // fall entirely between two stats polls. They include main-thread delays
  // and static content, so they are not a count of lost frames or freezes.
  report.frame = (leg, at) => {
    const gaps = legs.get(leg)?.gaps;
    if (!gaps || gaps.epoch !== frameEpoch) return;
    if (at == null || leg.video?.paused || leg.figure?.hidden || globalThis.document?.hidden) {
      gaps.last = null;
      return;
    }
    if (gaps.last != null && at > gaps.last && at - gaps.last <= 100_000_000)
      gaps.peak = Math.max(gaps.peak ?? 0, at - gaps.last);
    gaps.last = at;
  };
  report.stop = leg => {
    legs.get(leg)?.pending?.abort();
    legs.delete(leg);
  };
  // An offline event can race a response. Keep each leg's next send time
  // so a brief outage does not bypass the host throttle.
  report.pause = () => {
    frameEpoch++;
    for (const request of pending) request.abort();
  };
  // Cancel the whole session on opt-out, including work queued in a microtask.
  // Keep the weak identity check so a redraw cannot resend pre-opt-in stats.
  report.reset = () => {
    legs = new WeakMap();
    report.pause();
  };
  return report;
}
