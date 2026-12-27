// Server health for owners (UX work package 12): Settings › Server ›
// Overview. A self-contained view: mountHealth(root, options) draws
// into any element and asks the host for `health.overview`; nothing here
// knows about the settings dialog, so another shell can host it.
//
// Live data: the page asks again on every `health` event from the host
// (window 'noise:host-events', dispatched by app.mjs from the event loop)
// and every 10 s while the page is visible. The host sends `health` events
// to the owner only; members never receive them.
//
// initReachability() is the member side: in Noise for Windows only, a
// `reachability` event (sent to that member alone) opens a prompt, and the
// test runs only after the member accepts it.
import { dateTime, settingInfo } from './dom.mjs';
import { icon } from './icons.mjs';
import { safeHref } from './chat.mjs';

const POLL_MS = 10000;
const HOUR = 3600000;

// ------------------------------------------------------------ formatting
const nf = (value, digits = 0) => value.toLocaleString(undefined, { maximumFractionDigits: digits, minimumFractionDigits: digits });

// A rate as [number, unit]: kbps below 1 Mbps, one decimal below 10 Mbps.
export function rate(kbps) {
  if (kbps == null) return ['—', ''];
  if (kbps < 1000) return [nf(kbps), 'kbps'];
  const mbps = kbps / 1000;
  return [nf(mbps, mbps < 10 ? 1 : 0), 'Mbps'];
}
const rateText = (kbps) => rate(kbps).join(' ').trim();

// Decimal units, like the mockup's "212 MB" and "1.2 GB".
export function bytes(n) {
  if (n == null) return '—';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0;
  let v = n;
  while (v >= 1000 && i < units.length - 1) { v /= 1000; i++; }
  return nf(v, i >= 3 && v < 10 ? 1 : 0) + ' ' + units[i];
}

export function ago(ms, now) {
  const d = Math.max(0, now - ms);
  if (d < 60000) return 'just now';
  if (d < HOUR) return Math.round(d / 60000) + ' min';
  if (d < 48 * HOUR) return Math.round(d / HOUR) + ' h';
  return Math.round(d / (24 * HOUR)) + ' d';
}

function uptime(ms) {
  if (ms < HOUR) return 'up ' + Math.max(1, Math.round(ms / 60000)) + ' min';
  if (ms < 48 * HOUR) return 'up ' + Math.round(ms / HOUR) + ' h';
  return 'up ' + Math.round(ms / (24 * HOUR)) + ' days';
}

export const clock = (ms) => new Date(ms).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' });

function deploymentLabel(d) {
  if (d?.kind === 'compose') return 'Docker Compose';
  if (d?.kind === 'docker') return 'Docker';
  return d?.invalid ? 'NOISE_DEPLOYMENT not understood' : 'deployment not set';
}

// Clean axis ticks: the smallest 1/2/2.5/5 × 10^k step whose double covers max.
export function niceTop(max) {
  if (!(max > 0)) return { top: 1000, step: 500 };
  const raw = max / 2;
  const pow = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * pow).find((s) => s >= raw);
  return { top: step * 2, step };
}

// ------------------------------------------------------------ DOM helpers
function h(tag, attrs = {}, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v == null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'text') el.textContent = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const kid of kids.flat()) if (kid != null && kid !== false) el.append(kid);
  return el;
}
const SVG = 'http://www.w3.org/2000/svg';
function s(tag, attrs = {}) {
  const el = document.createElementNS(SVG, tag);
  for (const [k, v] of Object.entries(attrs)) if (v != null) el.setAttribute(k, v);
  return el;
}

const STATE = {
  ok: { icon: 'check', word: 'passed' },
  failed: { icon: 'x', word: 'failed' },
  warn: { icon: 'alert', word: 'notice' },
  stale: { icon: 'alert', word: 'over 24 h old' },
  untested: { icon: 'minus', word: 'not tested yet' },
  unknown: { icon: 'minus', word: 'unknown' },
};
function stateIcon(state) {
  const st = STATE[state] || STATE.unknown;
  return h('span', { class: 'hl-state', 'data-state': state, title: st.word }, icon(st.icon, 16), h('span', { class: 'sr-only', text: st.word + ': ' }));
}

// Copy text and say so on the button; when the browser refuses, show the
// text selected in place so it can still be copied by hand.
async function copy(text, button, fallbackHost) {
  const label = button.querySelector('.hl-copy-label') || button;
  const was = label.textContent;
  try {
    await navigator.clipboard.writeText(text);
    label.textContent = 'Copied';
    button.dataset.copied = '';
    setTimeout(() => { if (label.isConnected) { label.textContent = was; delete button.dataset.copied; } }, 1500);
  } catch {
    if (!fallbackHost) return;
    const area = h('textarea', { class: 'hl-copy-fallback', readonly: true, rows: Math.min(8, text.split('\n').length), 'aria-label': 'Text to copy' });
    area.value = text;
    fallbackHost.replaceChildren(h('p', { class: 'hl-note', text: 'Copy was blocked by the browser. Select the text and copy it:' }), area);
    area.focus();
    area.select();
  }
}
function copyButton(text, label = 'Copy', key) {
  const out = h('span', { class: 'hl-copy-out' });
  const button = h('button', { type: 'button', class: 'hl-btn', 'data-key': key, 'data-copy': key },
    icon('copy', 14), h('span', { class: 'hl-copy-label', text: label }));
  button.addEventListener('click', () => copy(text, button, out));
  return [button, out];
}
function cmd(text, key) {
  const [button, out] = copyButton(text, 'Copy', key);
  button.setAttribute('aria-label', 'Copy command');
  // The whole command, wrapped inside its block: nothing is cut off.
  return h('div', { class: 'hl-cmd-wrap' }, h('div', { class: 'hl-cmd' }, h('code', { text }), button), out);
}

// A chained command (`a \
//   && b \
//   && c`) as its separate commands, or null when it is not one.
function chainParts(command) {
  const lines = command.split(/[ \t]*\\\n[ \t]*/);
  if (lines.length < 2 || !lines.slice(1).every((l) => l.startsWith('&& '))) return null;
  return lines.map((l) => l.replace(/^&& /, ''));
}
// What one part of the recovery chain does, from the command itself.
function chainStep(part, version) {
  if (/ restore .* --check$/.test(part)) return ['check', 'Check the backup (the server keeps running)'];
  if (/ restore .* --if-schema-newer-than \d+$/.test(part)) return ['restore', 'Restore the backup only if the upgrade changed the data'];
  if (/ restore .* '\/backup\/[^']+'$/.test(part)) return ['restore', 'Restore it (the current data is set aside)'];
  if (/ stop /.test(part)) return ['stop', 'Stop the server'];
  if (/ up -d /.test(part)) return ['up', `Start ${version} and wait until it is healthy`];
  return [null, 'Then'];
}

// ------------------------------------------------------------ the chart
// 24 h of video payload out: one series, so no legend (the title names it);
// a 2 px line with a light wash, the budget dashed, the peak marked at its
// time. Pointer and arrow keys move a crosshair with the value; the same
// data is in a table below.
const VW = 960;
const VH = 120;
// Group snapshots by transport leg, keeping senders and viewers distinct
// even if a publisher restarts on the same track number.
function latestSamples(samples, now, key) {
  const latest = new Map();
  for (const s of samples || []) {
    if (!(s.at_ms <= now && now - s.at_ms < 300000)) continue;
    const id = key(s);
    if (id != null && (!latest.has(id) || latest.get(id).at_ms < s.at_ms)) latest.set(id, s);
  }
  return [...latest.values()].sort((a,b) => b.at_ms - a.at_ms).slice(0, 16);
}

export function relayQualitySamples(samples, now) {
  return latestSamples(samples, now, s => s.leg + '/' + s.track);
}

// Older hosts only have the instantaneous reading. Keep each track separate
// even when two tracks use the same receive connection.
export function relayQueuePeaks(samples, now) {
  const peaks = new Map();
  for (const s of samples || []) {
    if (!(s.at_ms <= now && now - s.at_ms <= 60000)) continue;
    const peak = s.peak_queue_ms ?? s.queue_ms;
    if (!Number.isFinite(peak)) continue;
    const key = s.leg + '/' + s.track;
    peaks.set(key, Math.max(peaks.get(key) ?? 0, peak));
  }
  return peaks;
}

export function clientQualityRows(samples, now) {
  return latestSamples(samples, now, s => s.metrics ? s.leg : null).map(s => {
    const m = s.metrics;
    const viewer = s.viewer_transport === 'native' ? 'Native viewer'
      : s.viewer_transport === 'webrtc' ? 'WebRTC viewer' : 'Viewer';
    const path = {browser:'Browser sender', nvenc:'NVENC sender', viewer}[s.path];
    const text = [];
    const add = (value, label, unit = '') => {
      if (value != null) text.push(label + value + unit);
    };
    if (s.browser_reason) text.push(s.browser_reason.replaceAll('_',' '));
    if (s.hardware != null) text.push(s.hardware ? 'hardware' : 'software');
    if (s.state && s.state !== 'none') text.push(s.state === 'cpu' ? 'CPU limited' : s.state);
    const output = m.width && m.height ? m.width + '×' + m.height : null;
    const source = m.capture_width && m.capture_height ? m.capture_width + '×' + m.capture_height : null;
    if (source && source !== output) {
      text.push('capture ' + source + (output ? ' → encoded ' + output : ''));
    } else if (output) text.push(output);
    add(m.requested_fps, 'requested ', ' fps');
    add(m.capture_fps, 'capture ', ' fps');
    add(m.fps, s.path === 'viewer' ? 'decoded ' : 'encoded ', ' fps');
    add(m.min_fps, 'low ', ' fps');
    add(m.compositor_fps, 'compositor ', ' fps');
    for (const [k, label] of [['kbps','payload'], ['requested_kbps','requested'], ['grant_kbps','grant'],
      ['target_kbps','target'], ['available_kbps','estimated upload'], ['viewer_kbps','viewer cap'], ['uplink_kbps','uplink cap']]) {
      if (m[k] != null) text.push(label + ' ' + rateText(m[k]));
    }
    // The browser can shrink a picture even when the sender requests 1×.
    if (m.scale_pct != null && (m.scale_pct !== 100 || (source && output && source !== output)))
      text.push('requested downscale ' + m.scale_pct / 100 + '×');
    for (const type of ['encode','decode']) {
      if (m[type + '_us'] != null) text.push(type + ' ' + nf(m[type + '_us'] / 1000, 1) + ' ms');
    }
    if (s.path === 'nvenc' && s.pipeline) {
      const p = s.pipeline, f = p.peak;
      const ms = us => nf(us / 1000, 1) + ' ms';
      text.push(p.fresh + ' fresh, ' + p.repeats + ' repeated');
      if (p.fresh || p.repeats) text.push('last capture ' + ms(p.capture_age_ms * 1000) + ' before sample');
      if (p.minimized) text.push('shared window minimized');
      if (p.queue_cuts) text.push(p.queue_cuts + ' cuts for rising or sustained delay');
      if (p.miss_cuts) text.push(p.miss_cuts + ' cuts for late or failed sends');
      if (p.rollbacks) text.push(p.rollbacks + ' rate probe rollbacks');
      if (p.drains) text.push(p.drains + ' temporary queue drains');
      if (f) text.push('slowest frame ' + ms(f.total_us) + ' (rate setup ' + ms(f.rate_us) +
        ', GPU input ' + ms(f.input_us) + ', NVENC submit ' + ms(f.submit_us) +
        ', output wait ' + ms(f.output_us) + ')');
      if (p.skipped) text.push(p.skipped + ' skipped slots');
      if (p.expired) text.push(p.expired + ' expired before send');
      if (p.short) text.push(p.short + ' missed with short budget');
      if (p.failed) text.push(p.failed + ' failed sends');
      if (p.late) text.push(p.late + ' late confirmations');
      text.push(p.delivered + ' confirmed in ' + nf(p.span_ms / 1000, 1) + ' s');
      text.push('peak send queue ' + ms(p.max_queue_us));
      if (p.delivered) text.push('slowest ACK ' + ms(p.max_ack_us));
      text.push('peak QUIC RTT ' + p.rtt_ms + ' ms');
      text.push('QUIC packets sent ' + p.sent_packets + ', declared lost ' + p.lost_packets);
    }
    add(m.rtt_ms, 'RTT ', ' ms');
    if (m.loss_bp != null) text.push((s.path === 'browser' ? 'uplink loss ' : 'loss ') + m.loss_bp / 100 + '%');
    if (m.max_loss_bp > 0) text.push('peak uplink loss ' + m.max_loss_bp / 100 + '%');
    add(m.jitter_ms, 'jitter ', ' ms');
    add(m.packet_delay_ms, 'send queue ', ' ms');
    add(m.max_packet_delay_ms, 'peak ', ' ms');
    add(m.h264_qp, 'H.264 QP ', '');
    add(m.buffer_ms, 'buffer ', ' ms');
    add(m.buffer_target_ms, 'buffer target ', ' ms');
    add(m.buffer_min_ms, 'buffer minimum ', ' ms');
    add(m.max_frame_age_ms, 'oldest frame ', ' ms');
    add(m.max_callback_gap_ms, 'longest callback gap ', ' ms');
    add(m.presentation_age_ms, 'presentation age ', ' ms');
    add(m.freezes, '', ' freezes');
    add(m.freeze_ms, 'total freeze time ', ' ms');
    add(m.dropped, '', ' WebRTC drops');
    if (m.playback_dropped != null && m.playback_total != null)
      text.push('player dropped ' + m.playback_dropped + ' of ' + m.playback_total);
    add(m.keyframes, '', ' keyframes');
    add(m.plis, '', ' PLIs');
    add(m.nacks, '', ' NACKs');
    add(m.rtx_packets, '', ' retransmitted packets');
    add(m.playout_ms, 'playout target ', ' ms');
    add(m.game_jitter_ms, 'game audio jitter ', ' ms');
    add(m.game_buffer_ms, 'game audio buffer ', ' ms');
    add(m.game_lost, 'game audio packets lost since last report ', '');
    add(m.game_concealed_ms, 'game audio concealed since last report ', ' ms');
    return [`${path} #${s.leg} · track ${s.track} · ${s.codec.toUpperCase()} · last report ${clock(s.at_ms)}`, text.join(' · ')];
  });
}

function chart(video, now) {
  // A bucket that began moments ago has no sample yet; it is not downtime.
  const points = (video.history || []).filter((p, i, all) => !(i === all.length - 1 && p.kbps == null && now - p.start_ms < 30000));
  const values = points.map((p) => p.kbps).filter((v) => v != null);
  const peak = video.peak;
  const budget = video.budget_kbps;
  const { top, step } = niceTop(Math.max(peak?.kbps ?? 0, budget ?? 0, ...values) * 1.05);
  const mbpsAxis = top >= 2000;
  const tick = (v) => (mbpsAxis ? nf(v / 1000, v % 1000 ? 1 : 0) : nf(v));
  const t0 = points[0]?.start_ms ?? now - 24 * HOUR;
  const t1 = points.at(-1)?.start_ms ?? now;
  const span = Math.max(1, t1 - t0);
  const x = (t) => ((t - t0) / span) * VW;
  const y = (v) => VH - (v / top) * VH;

  const svg = s('svg', { viewBox: `0 0 ${VW} ${VH}`, preserveAspectRatio: 'none', class: 'hl-plot-svg', 'aria-hidden': 'true', focusable: 'false' });
  for (const v of [0, step, top]) svg.append(s('path', { d: `M0 ${y(v)}H${VW}`, class: 'hl-grid', 'vector-effect': 'non-scaling-stroke' }));
  // Area and line, broken where the host was down (no sample).
  let line = '';
  let area = '';
  let run = [];
  const flush = () => {
    if (!run.length) return;
    const pts = run.map((p) => `${x(p.start_ms).toFixed(1)} ${y(p.kbps).toFixed(1)}`);
    line += 'M' + pts.join(' L');
    area += `M${x(run[0].start_ms).toFixed(1)} ${VH} L` + pts.join(' L') + ` L${x(run.at(-1).start_ms).toFixed(1)} ${VH}Z`;
    run = [];
  };
  for (const p of points) { if (p.kbps == null) flush(); else run.push(p); }
  flush();
  if (area) svg.append(s('path', { d: area, class: 'hl-area' }));
  if (budget != null && budget <= top) svg.append(s('path', { d: `M0 ${y(budget)}H${VW}`, class: 'hl-budget', 'vector-effect': 'non-scaling-stroke' }));
  if (line) svg.append(s('path', { d: line, class: 'hl-line', 'vector-effect': 'non-scaling-stroke' }));

  const pct = (t) => (x(t) / VW) * 100 + '%';
  const marks = [];
  if (peak && peak.kbps > 0) {
    marks.push(h('span', { class: 'hl-peak', style: `left:${pct(peak.start_ms)};top:${(y(peak.kbps) / VH) * 100}%`, title: 'Peak ' + rateText(peak.kbps) + ' at ' + clock(peak.start_ms) }));
  }
  const cross = h('span', { class: 'hl-cross', hidden: true });
  const dot = h('span', { class: 'hl-cross-dot', hidden: true });
  const tip = h('span', { class: 'hl-tip', hidden: true, role: 'status', 'aria-live': 'polite' });
  const plot = h('div', {
    class: 'hl-plot', tabindex: '0', role: 'group', 'data-key': 'chart', 'data-from': t0, 'data-to': t1,
    'aria-label': 'Video payload over 24 hours. Use the left and right arrow keys to read each 15 minute value.',
  }, svg, ...marks, cross, dot, tip);

  let at = -1;
  const show = (i) => {
    if (!points.length) return;
    at = Math.max(0, Math.min(points.length - 1, i));
    const p = points[at];
    const left = pct(p.start_ms);
    cross.hidden = false;
    cross.style.left = left;
    dot.hidden = p.kbps == null;
    if (p.kbps != null) { dot.style.left = left; dot.style.top = (y(p.kbps) / VH) * 100 + '%'; }
    const until = at === points.length - 1 ? 'now' : clock(p.start_ms + video.bucket_ms);
    tip.textContent = `${clock(p.start_ms)}–${until} · ` + (p.kbps == null ? 'no data (server down)' : rateText(p.kbps));
    tip.hidden = false;
    tip.dataset.side = x(p.start_ms) > VW * 0.6 ? 'left' : 'right';
    // Keep even the longer missing-data label inside a narrow phone plot.
    tip.style.left = left;
    const bounds = plot.getBoundingClientRect();
    const label = tip.getBoundingClientRect();
    const shift = Math.max(0, bounds.left - label.left) - Math.max(0, label.right - bounds.right);
    if (shift) tip.style.left = 'calc(' + left + ' + ' + shift + 'px)';
  };
  const hide = () => { cross.hidden = dot.hidden = tip.hidden = true; };
  const readPoint = (e) => {
    const r = plot.getBoundingClientRect();
    const t = t0 + ((e.clientX - r.left) / r.width) * span;
    let best = 0;
    for (let i = 1; i < points.length; i++) if (Math.abs(points[i].start_ms - t) < Math.abs(points[best].start_ms - t)) best = i;
    show(best);
  };
  plot.addEventListener('pointermove', readPoint);
  plot.addEventListener('click', (e) => {
    plot.focus({ preventScroll: true });
    readPoint(e);
  });
  plot.addEventListener('pointerleave', () => { if (document.activeElement !== plot) hide(); });
  plot.addEventListener('blur', hide);
  plot.addEventListener('keydown', (e) => {
    const moves = { ArrowLeft: -1, ArrowRight: 1, PageUp: -4, PageDown: 4 };
    if (e.key in moves) show((at < 0 ? points.length - 1 : at) + moves[e.key]);
    else if (e.key === 'Home') show(0);
    else if (e.key === 'End') show(points.length - 1);
    else if (e.key === 'Escape' && !tip.hidden) hide();
    else return;
    e.preventDefault();
    e.stopPropagation();
  });

  // Y labels at the gridlines; X labels at whole hours every 6 h, and now.
  const yLabels = h('div', { class: 'hl-yaxis', 'aria-hidden': 'true' },
    ...[top, step, 0].map((v) => h('span', { style: `top:${(y(v) / VH) * 100}%`, text: tick(v) })));
  const xLabels = h('div', { class: 'hl-xaxis', 'aria-hidden': 'true' });
  const first = new Date(t0);
  first.setMinutes(0, 0, 0);
  for (let t = first.getTime() + HOUR; t < t1; t += HOUR) {
    if (new Date(t).getHours() % 6 || t - t0 < 1.5 * HOUR || t1 - t < 3 * HOUR) continue;
    xLabels.append(h('span', { style: `left:${pct(t)}`, text: clock(t) }));
  }
  xLabels.append(h('span', { class: 'hl-now', style: 'left:100%', text: 'now' }));

  const rows = points.filter((p) => p.kbps != null).reverse();
  const table = h('details', { class: 'hl-table', id: 'health-history', 'data-open-key': 'chart-table' },
    h('summary', { 'data-key': 'chart-table', text: 'Show as table' }),
    rows.length
      ? h('div', { class: 'hl-table-scroll', 'data-keep-scroll': 'history' }, h('table', {},
        h('thead', {}, h('tr', {}, h('th', { scope: 'col', text: '15 minutes from' }), h('th', { scope: 'col', text: 'Upload' }))),
        h('tbody', {}, ...rows.map((p) => h('tr', {}, h('td', { text: new Date(p.start_ms).toLocaleString([], { weekday: 'short', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }) }), h('td', { text: rateText(p.kbps) }))))))
      : h('p', { class: 'hl-note', text: 'No samples in the last 24 hours.' }));

  const head = peak?.kbps > 0
    // As drawn: "peak 78 at 20:20", in the axis's whole Mbps (one decimal below 10); kbps only when the axis is in kbps.
    ? `peak ${mbpsAxis ? nf(peak.kbps / 1000, peak.kbps >= 10000 || !(peak.kbps % 1000) ? 0 : 1) : rateText(peak.kbps)} at ${clock(peak.start_ms)}` + (budget != null ? ' · dashed = budget' : '')
    : 'no video sent in the last 24 h';
  return h('section', { class: 'hl-card hl-chart', 'aria-labelledby': 'hl-chart-title', 'data-part': 'chart' },
    h('div', { class: 'hl-card-h' }, icon('chart', 16), h('h4', { id: 'hl-chart-title', text: 'Video payload, 24 h' + (mbpsAxis ? '' : ' (kbps)') }), h('small', { text: head })),
    h('div', { class: 'hl-plot-wrap' }, yLabels, plot),
    xLabels,
    table);
}

function diagnostics(video, now, admission, live) {
  const m = video.metrics;
  const transportRows = m ? [
    ['Sender REMB / host target', `${m.remb_kbps ? rateText(m.remb_kbps) : '—'} / ${m.host_target_kbps ? rateText(m.host_target_kbps) : '—'}`],
    ['Viewer-leg BWE (scaled / raw)', `${m.viewer_bwe_kbps ? rateText(m.viewer_bwe_kbps) : '—'} / ${m.viewer_bwe_raw_kbps ? rateText(m.viewer_bwe_raw_kbps) : '—'}`],
    ['Watch queue delay (last / peak since start)', `${m.queue_delay_ms} ms / ${m.max_queue_delay_ms} ms`],
    ['Watch frames shed (events)', `${m.shed_frames} (${m.shed_events})`],
    ['Drops (pub q / in-flight / relay read / full / deliv / watch q / gaps)',
      `${m.publish_queue_drops} / ${m.publish_in_flight_drops} / ${m.relay_read_drops} / ${m.relay_full_drops} / ${m.relay_delivery_drops} / ${m.watch_queue_drops} / ${m.watch_order_gaps}`],
    ['Deliveries without acknowledgement', `${m.relay_unconfirmed_deliveries ?? '—'}`],
    ['PLIs (sent / coalesced / watch req)', `${m.publish_plis_sent} / ${m.publish_plis_coalesced} / ${m.watch_keyframe_requests}`],
  ] : [];
  const peaks = relayQueuePeaks(video.watch_samples, now);
  if (peaks.size) {
    transportRows.push(['Peak sampled queue in retained last-minute data', Math.max(...peaks.values()) + ' ms']);
  }
  for (const kind of ['read', 'write']) {
    const stats = admission?.[kind];
    if (stats) transportRows.push(['Database ' + kind + ' since start',
      stats.queue_full + ' full, ' + stats.queue_timeouts + ' timed out, ' +
      (stats.peak_wait_us / 1000).toFixed(1) + ' ms peak wait, ' + (stats.peak_work_us / 1000).toFixed(1) + ' ms peak work']);
  }
  const legs = relayQualitySamples(video.watch_samples, now);
  for (const sample of legs) {
    const peak = peaks.get(sample.leg + '/' + sample.track);
    transportRows.push([
      'Viewer leg ' + sample.leg + ' · track ' + sample.track + ' · last sample ' + clock(sample.at_ms),
      [sample.viewer_kbps != null ? rateText(sample.viewer_kbps) + ' estimate' : 'No estimate',
        sample.queue_ms + ' ms queue', peak != null && peak > sample.queue_ms && peak + ' ms recent peak',
        sample.discarded + ' shed', sample.write_failures + ' write failures',
        sample.keyframe_requests + ' keyframe requests', sample.shedding && 'Waiting for recovery'].filter(Boolean).join(' · ')
    ]);
  }
  const clientRows = clientQualityRows(video.client_samples, now);
  const available = !!m || Array.isArray(video.watch_samples) || Array.isArray(video.client_samples);
  const recent = live > 0 || legs.length > 0 || clientRows.length > 0;
  const readings = (part, title, values) => h('section', { 'data-part': part },
    h('h5', { text: title }), h('dl', {}, ...values.map(([label, value]) =>
      h('div', {}, h('dt', { text: label }), h('dd', { text: value })))));
  return h('section', { class: 'hl-card hl-diagnostics' },
    h('details', { id: 'health-streams', 'data-open-key': 'diagnostics' },
      h('summary', { 'data-key': 'diagnostics', text: 'Stream diagnostics' }),
      h('div', { class: 'hl-readings' },
        !available ? h('p', { text: 'Stream diagnostics are unavailable on this server.' }) : [
          h('p', { text: 'Active streams · ' + (live ?? '—') }),
          !recent && h('p', { text: 'No recent streams in the last 5 minutes.' }),
          clientRows.length ? readings('stream-clients', 'Client reports · last 5 minutes', clientRows)
            : recent && h('p', { text: Array.isArray(video.client_samples) ? 'No client reports yet.' : 'Client reports are unavailable on this server.' }),
          h('p', { class: 'hl-note', text: 'Reporting is optional. Members can turn it off.' }),
        ],
        transportRows.length > 0 && readings('stream-metrics', 'Stream transport', transportRows))));
}

// ------------------------------------------------------------ the view
export function mountHealth(root, { store, me, signal, serverName = () => null, bridge = globalThis.__noiseDesktop, onDraw } = {}) {
  const life = new AbortController();
  const stop = () => life.abort();
  signal?.addEventListener('abort', stop, { once: true });
  const on = (target, type, fn) => target.addEventListener(type, fn, { signal: life.signal });
  const view = h('div', { class: 'health-view', 'data-health': 'loading' });
  root.replaceChildren(view);
  const ui = { open: new Map(), ask: false, askStatus: '', updating: false, saving: false, data: null, error: null, fetchedAt: 0 };
  let request = 0;
  let timer = 0;
  let needsFocus = true;
  const alive = () => !life.signal.aborted && view.isConnected;

  const host = (command) => store.host('health', command);

  // A refused, locked or forbidden session: the snapshot goes at once and
  // every refresh in flight is void, whatever the network does next. It
  // outranks offline and unreachable; only a new sign-in (a new mount)
  // shows health again.
  const shut = () => ['forbidden', 'locked'].includes(ui.error);
  function block(kind) {
    if (ui.error === 'locked') return;
    ui.error = kind;
    ui.data = null;
    ui.fetchedAt = 0;
    request++;
    clearTimeout(timer);
    draw();
  }

  // One handler for every owner request's failure: a forbidden answer or a
  // refused session clears the page at once, whichever request got it.
  // Returns whether it did.
  function denied(e) {
    const kind = classify(e);
    if (kind !== 'forbidden' && kind !== 'locked') return false;
    block(kind);
    return true;
  }

  async function refresh() {
    if (life.signal.aborted || shut()) return;
    clearTimeout(timer);
    const n = ++request;
    if (me?.rank !== 'owner') { block('forbidden'); return; }
    if (!navigator.onLine) { ui.error = 'offline'; draw(); schedule(); return; }
    try {
      let data;
      for (let attempt = 1; ; attempt++) {
        try {
          data = await host({ op: 'overview' });
          break;
        } catch (e) {
          if (n !== request || !alive() || shut()) return;
          if (e?.message !== 'server_busy' || attempt >= 5) throw e;
          await new Promise((resolve) => setTimeout(resolve, 250 * attempt));
          if (n !== request || !alive() || shut()) return;
        }
      }
      if (n !== request || !alive()) return;
      ui.data = data;
      ui.error = null;
      ui.fetchedAt = Date.now();
    } catch (e) {
      if (n !== request || !alive()) return;
      if (denied(e)) return;
      ui.error = classify(e);
    }
    draw();
    schedule();
  }
  function schedule() {
    clearTimeout(timer);
    if (life.signal.aborted || shut()) return;
    timer = setTimeout(() => { if (document.visibilityState === 'visible') refresh(); else schedule(); }, POLL_MS);
  }
  life.signal.addEventListener('abort', () => clearTimeout(timer));
  const classify = (e) => {
    const m = e?.message || '';
    if (m === 'forbidden') return 'forbidden';
    if (/unauthenticated|session refused|sign in again|session revoked|signed out|member_removed/.test(m)) return 'locked';
    if (!navigator.onLine) return 'offline';
    return 'unreachable';
  };

  on(window, 'noise:host-events', (e) => {
    if (e.detail?.store !== store) return;
    if (e.detail.events.some((ev) => ev?.kind === 'health')) refresh();
  });
  on(window, 'online', () => { if (!shut()) refresh(); });
  on(window, 'offline', () => { if (!shut()) { ui.error = 'offline'; draw(); } });
  on(document, 'visibilitychange', () => { if (!shut() && document.visibilityState === 'visible' && Date.now() - ui.fetchedAt > POLL_MS) refresh(); });
  // The store's gate (WP3): 'gated' is the first refusal, before it is
  // classified; 'locked' follows, here or from another tab.
  on(store, 'gated', () => block('locked'));
  on(store, 'locked', () => block('locked'));

  // Each part is redrawn only when what it shows changed; focus, the
  // disclosures a reader opened or closed and where they scrolled a panel
  // to survive a redraw (data-key, data-open-key, data-keep-scroll).
  const sigs = new Map();
  function part(parent, key, sig, build) {
    const old = parent.querySelector(`:scope > [data-slot="${key}"]`);
    if (old && sigs.get(key) === sig) return;
    const focusKey = old?.contains(document.activeElement) ? document.activeElement.closest('[data-key]')?.dataset.key : null;
    const scrolled = old ? [...old.querySelectorAll('[data-keep-scroll]')].map((e) => [e.dataset.keepScroll, e.scrollTop]) : [];
    const next = build();
    next.dataset.slot = key;
    for (const d of next.querySelectorAll('details[data-open-key]')) {
      const k = d.dataset.openKey;
      if (ui.open.has(k)) d.open = ui.open.get(k);
      d.addEventListener('toggle', () => ui.open.set(k, d.open));
    }
    if (old) old.replaceWith(next); else parent.append(next);
    sigs.set(key, sig);
    for (const [k, top] of scrolled) {
      const e = next.querySelector(`[data-keep-scroll="${CSS.escape(k)}"]`);
      if (e) e.scrollTop = top;
    }
    if (focusKey) next.querySelector(`[data-key="${CSS.escape(focusKey)}"]`)?.focus({ preventScroll: true });
  }

  function draw() {
    if (!alive()) return;
    const d = ui.data;
    const blocked = ui.error && (!d || ['forbidden', 'locked'].includes(ui.error));
    view.dataset.health = blocked ? ui.error : d ? 'ready' : 'loading';
    if (blocked || !d) {
      for (const el of [...view.children]) if (el.dataset.slot !== 'state') el.remove();
      sigs.clear();
      part(view, 'state', JSON.stringify([ui.error]), () => statePanel(ui.error));
      if (needsFocus && ui.error) {
        needsFocus = false;
        view.querySelector('#hl-state-title')?.focus({ preventScroll: true });
      }
      onDraw?.();
      return;
    }
    view.querySelector(':scope > [data-slot="state"]')?.remove();
    sigs.delete('state');
    const now = d.now_ms;
    const minute = Math.floor(now / 60000);
    const issues = problems(d);
    part(view, 'head', JSON.stringify([d.summary, issues.length, serverName(), ui.error, ui.error && ui.fetchedAt]), () => header(d, issues.length));
    // The title, readings, update action and fixes survive closing Details.
    // Keep the original IDs for search, and the details node across refreshes.
    part(view, 'kpis', JSON.stringify([d.presence, d.video.current_kbps, d.video.budget_kbps, d.video.budget_source, d.container]), () => kpis(d));
    part(view, 'update', JSON.stringify([d.update, d.version, ui.updating, ui.updateError]), () => updateCard(d));
    part(view, 'alerts', JSON.stringify(issues), () => h('div', { class: 'hl-card', role: 'status', hidden: !issues.length },
      ...issues.map(([state, name, fix]) => h('div', { class: 'hl-chk' }, stateIcon(state),
        h('span', { class: 'hl-chk-t' }, h('b', { text: name }), ' · ', fix)))));
    if (d.checkpoint?.worse?.length) {
      part(view, 'worse', JSON.stringify([d.checkpoint.worse, d.checkpoint.checks, d.checks]), () => worseBanner(d));
      const worse = view.querySelector(':scope > [data-slot="worse"]');
      const alerts = view.querySelector(':scope > [data-slot="alerts"]');
      if (worse.nextElementSibling !== alerts) alerts.before(worse);
    } else {
      view.querySelector(':scope > [data-slot="worse"]')?.remove();
      sigs.delete('worse');
    }
    let details = view.querySelector('#health-advanced');
    if (!details) {
      details = h('details', { id: 'health-advanced', class: 'settings-fold card' },
        h('summary', { class: 'card-h' }, 'Details', icon('down', 16)));
      view.append(details);
    }
    part(details, 'meta', JSON.stringify([d.image_ref, d.version, d.deployment, minute]), () =>
      h('p', { class: 'hl-meta', id: 'health-version' }, [d.image_ref || `Noise ${d.version} · image unknown`, deploymentLabel(d.deployment), uptime(now - d.started_at_ms)].join(' · ')));
    part(details, 'metrics-note', 'definitions', () =>
      h('p', { class: 'hl-note' }, h('span', {},
        h('span', { id: 'health-upload-meaning', text: 'Upload counts video data sent to each viewer. It excludes voice and packet overhead.' }), ' ',
        h('span', { id: 'health-server-meaning', text: 'Server shows CPU and memory use for the Noise container.' }))));
    part(details, 'steps', JSON.stringify([d.update, d.steps, d.recovery, d.checkpoint, d.version, d.image_ref, ui.saving]), () => updateSteps(d));
    part(details, 'checks', JSON.stringify([d.checks, d.reachability, minute, ui.ask, ui.askStatus, ui.members]), () => checksCard(d, now));
    let cols = details.querySelector(':scope > [data-slot="cols"]');
    if (!cols) details.append(cols = h('div', { class: 'hl-cols', 'data-slot': 'cols' }));
    part(cols, 'chart', JSON.stringify([d.video.history, d.video.peak, d.video.budget_kbps, minute]), () => chart(d.video, now));
    part(cols, 'diagnostics', JSON.stringify([d.presence.live_streams, d.video.metrics, d.video.watch_samples, d.video.client_samples, d.database_admission, minute]),
      () => diagnostics(d.video, now, d.database_admission, d.presence.live_streams));
    part(cols, 'backup', JSON.stringify([d.volume, d.storage, d.steps.stop, d.steps.backup, d.steps.run_from, minute, ui.backupHow]), () => backupCard(d, now));
    if (needsFocus) {
      needsFocus = false;
      const title = view.querySelector('#hl-title');
      if (title && !document.activeElement?.closest('#server-identity, #settings-search') && !view.contains(document.activeElement)) title.focus({ preventScroll: true });
    }
    onDraw?.();
  }

  function statePanel(kind) {
    const texts = {
      forbidden: ['shield', 'Only the server owner sees server health', 'Ask the owner if something about this server looks wrong.'],
      locked: ['shield', 'Sign in again to see server health', 'This device’s session for the server was refused or locked. Nothing here is shown until you sign in again.'],
      offline: ['radio', 'You’re offline', 'Server health needs a connection to the server. It loads again when you’re back online.'],
      unreachable: ['server', 'Can’t reach the server', 'The server didn’t answer. If it is restarting after an update, give it a minute; if it doesn’t come back, use the recovery steps you copied.'],
      null: ['pulse', 'Loading server health…', ''],
    };
    const [ic, title, body] = texts[kind] ?? texts.null;
    return h('div', { class: 'hl-state-panel', role: kind ? 'alert' : 'status', 'data-kind': kind || 'loading' },
      icon(ic, 22), h('div', {}, h('h3', { id: 'hl-state-title', tabindex: '-1', text: title }), body && h('p', { text: body }),
        ['offline', 'unreachable'].includes(kind) && h('button', { type: 'button', class: 'hl-btn', 'data-key': 'retry', text: 'Try again', onclick: () => refresh() })));
  }

  function header(d, issueCount) {
    const sum = d.summary;
    const good = !issueCount && (sum.state === 'ok' || sum.state === 'warn');
    const name = serverName() || 'This server';
    const stale = ui.error ? h('p', { class: 'hl-stale', role: 'status' }, icon('alert', 14),
      ui.error === 'offline' ? `You’re offline · showing what the server said at ${clock(ui.fetchedAt)}` : `Can’t reach the server · showing what it said at ${clock(ui.fetchedAt)}`) : null;
    return h('header', { class: 'hl-head' },
      h('h3', { class: 'hl-title', id: 'hl-title', tabindex: '-1' }, h('span', { class: 'hl-name', text: name }),
        h('span', { class: 'hl-pill', 'data-tone': good ? 'ok' : 'warn' }, h('span', { class: 'hl-dot', 'aria-hidden': 'true' }), 'Running · ' + (issueCount && sum.state === 'ok' ? 'needs attention' : sum.text))),
      stale);
  }

  function kpi(label, value, unit, sub, description) {
    return h('div', { class: 'hl-kpi', role: 'group', 'aria-label': label, 'aria-describedby': description },
      h('small', { text: label }), h('b', {}, value, unit && h('span', { text: ' ' + unit })), h('span', { class: 'hl-kpi-sub' }, sub));
  }
  function kpis(d) {
    const p = d.presence;
    const v = d.video;
    const c = d.container;
    const [num, unit] = rate(v.current_kbps);
    let budget;
    if (v.budget_kbps != null) {
      const over = v.current_kbps != null && v.current_kbps > v.budget_kbps;
      budget = h('span', {}, over && icon('alert', 12), (over ? 'over the ' : 'of ') + rateText(v.budget_kbps) + ' budget');
      if (v.budget_source === 'uplink') budget.title = 'Your upload minus 10 % for voice and packet overhead (NOISE_SERVER_UPLOAD_KBPS)';
    } else {
      budget = 'no budget set · ';
      const how = h('details', { class: 'hl-how', 'data-open-key': 'budget-how' },
        h('summary', { 'data-key': 'budget-how', text: 'how to set' }),
        h('p', {}, 'Set ', h('code', { text: 'NOISE_SERVER_UPLOAD_KBPS' }), ' to your server’s upload in kbps (Noise keeps 10 % for voice and overhead), or ',
          h('code', { text: 'NOISE_VIDEO_BUDGET_KBPS' }), ' to a video budget, in the env file, then restart the server.'));
      budget = h('span', {}, budget, how);
    }
    const cpu = c.cpu_percent;
    const container = c.source
      ? kpi('Server', cpu == null ? '—' : nf(cpu, cpu < 10 ? 1 : 0), cpu == null ? '' : '% CPU',
        c.memory_bytes == null ? 'RAM unknown' : bytes(c.memory_bytes) + ' RAM' + (c.memory_limit_bytes ? ' of ' + bytes(c.memory_limit_bytes) : ''), 'health-server-meaning')
      : kpi('Server', 'Unknown', '', 'no cgroup on this host', 'health-server-meaning');
    return h('div', { class: 'hl-kpis', id: 'health-metrics' },
      kpi('Online now', String(p.online), '/ ' + p.members, p.in_voice + ' in voice'),
      kpi('Live streams', String(p.live_streams), '', p.viewers + (p.viewers === 1 ? ' viewer' : ' viewers')),
      kpi('Upload', num, unit, v.current_kbps == null ? 'measuring…' : budget, 'health-upload-meaning'),
      container);
  }

  async function checkUpdate() {
    ui.updating = true;
    ui.updateError = null;
    draw();
    try {
      const update = await host({ op: 'check_update' });
      if (ui.data) ui.data.update = update;
    } catch (e) {
      ui.updating = false;
      if (denied(e)) return;
      ui.updateError = e.message || 'the check failed';
    }
    ui.updating = false;
    if (!alive() || shut()) return;
    draw();
    refresh();
  }
  async function saveCheckpoint() {
    ui.saving = true;
    draw();
    try {
      await host({ op: 'save_checkpoint' });
    } catch (e) {
      ui.saving = false;
      if (denied(e)) return;
      ui.updateError = e.message;
    }
    ui.saving = false;
    if (alive()) refresh();
  }

  function formatWorseCheck(id, checks, cpChecks) {
    const c = checks.find((x) => x.id === id);
    if (!c) {
      const saved = (cpChecks || []).find((x) => x.id === id);
      if (!saved) return id;
      const base = saved.endpoint && saved.endpoint !== '—' ? `${saved.label} (${saved.endpoint})` : saved.label;
      return `${base} — removed`;
    }
    // Several HTTPS origins share a label (including one removed from the checkpoint); name the one that got worse.
    const all = [...checks, ...(cpChecks || []).filter((o) => !checks.some((n) => n.id === o.id))];
    const shared = all.filter((o) => o.label === c.label).length > 1;
    return shared && c.endpoint && c.endpoint !== '—' ? `${c.label} (${c.endpoint})` : c.label;
  }

  function worseBanner(d) {
    const cp = d.checkpoint;
    const names = cp.worse.map((id) => formatWorseCheck(id, d.checks, cp.checks)).join(', ');
    return h('div', { class: 'hl-worse', role: 'status' },
      icon('alert', 16),
      h('div', { class: 'hl-worse-t' },
        h('b', { text: 'Worse than the checkpoint' }),
        h('span', { text: `${names}. Run the recovery steps.` })));
  }

  // Render a recovery step list once for both the step-1 pre-upgrade copy
  // (`copy_steps`) and the step-3 live recovery card (`steps`).
  function renderStepList(list, { keyPrefix, stepClass, subClass, targetVersion }) {
    return list.map((s) => {
      // Split chained recovery commands into individual copyable substeps; standalone scripts stay one block.
      const parts = s.id === 'recover' ? chainParts(s.command) : null;
      const label = h('p', {}, s.label, s.optional ? h('small', { text: ' · optional' }) : null);
      if (!parts) return h('div', { class: stepClass, 'data-step': s.id }, label, cmd(s.command, keyPrefix + s.id));
      const [all, allOut] = copyButton(s.command, `Copy all ${parts.length}`, keyPrefix + s.id);
      all.setAttribute('aria-label', `Copy all ${parts.length} commands, chained`);
      return h('div', { class: stepClass, 'data-step': s.id },
        h('div', { class: 'hl-rstep-h' }, label, all),
        h('small', { class: 'hl-rstep-sub', text: 'Run them in order, each only when the one before worked. Copy all runs them chained and stops at the first failure.' }),
        allOut,
        h('ol', { class: subClass }, ...parts.map((part, i) => {
          const [id, what] = chainStep(part, targetVersion);
          return h('li', { 'data-part': id || String(i + 1) },
            h('span', { class: 'hl-rsub-t' }, h('span', { class: 'hl-n', text: String.fromCharCode(97 + i) }), what),
            cmd(part, keyPrefix + s.id + '-' + (id || i + 1)));
        })));
    });
  }

  function copyStepsBox(rec) {
    const list = rec.copy_steps || rec.steps || [];
    if (!list.length) return null;
    const copyKind = rec.copy_kind || (rec.checkpoint_schema_version != null ? 'conditional' : 'restore');
    return h('section', { class: 'hl-copy-steps', 'data-key': 'copy-recovery-steps', 'data-copy-kind': copyKind, 'aria-label': 'Recovery steps to keep' },
      ...renderStepList(list, { keyPrefix: 'cs-', stepClass: 'hl-cstep', subClass: 'hl-csub', targetVersion: rec.target_version }));
  }

  // Recovery one step at a time: for `restart` it stops and starts the pinned
  // image without touching data; for `restore` it checks the backup first and
  // sets live data aside, never deleting it.
  function recoverySteps(rec, steps) {
    const list = rec.steps || [];
    if (!list.length) return null;
    const isRestart = rec.kind === 'restart';
    const targetParts = [rec.target_version, rec.target_image, !isRestart && rec.backup_file].filter(Boolean);
    const summary = isRestart
      ? `From ${steps.run_from}: stops the server and starts the pinned ${rec.target_version} image (${rec.pinned_tag}), keeping your data.`
      : `From ${steps.run_from}: checks ${rec.backup_file} before stopping anything, sets the current data aside (never deletes it), and starts ${rec.target_version} (${rec.pinned_tag}).`;
    return h('section', { class: 'hl-rsteps', 'data-key': 'recovery-steps', 'data-recovery-kind': rec.kind, 'aria-label': rec.label },
      h('div', { class: 'hl-rsteps-head' },
        h('h5', { class: 'hl-rsteps-title', text: rec.label }),
        targetParts.length ? h('span', { class: 'hl-rsteps-meta', text: targetParts.join(' · ') }) : null),
      rec.reason ? h('p', { class: 'hl-recovery-note' }, icon('alert', 13), h('span', { text: rec.reason })) : null,
      h('p', { class: 'hl-rsteps-t', text: summary }),
      ...renderStepList(list, { keyPrefix: 'rs-', stepClass: 'hl-rstep', subClass: 'hl-rsub', targetVersion: rec.target_version }));
  }

  function updateCard(d) {
    const u = d.update;
    const newer = u?.newer === true;
    let pill;
    let title;
    let small;
    let action;
    if (ui.updating) {
      [pill, title, small] = ['Updates', `You run Noise ${d.version}`, 'Checking the release feed…'];
      action = h('button', { type: 'button', class: 'hl-btn', 'data-key': 'update', disabled: true, text: 'Checking…' });
    } else if (!u) {
      [pill, title, small] = ['Updates', `You run Noise ${d.version}`, 'Noise looks for updates only when you ask. The check contacts GitHub.'];
      action = h('button', { type: 'button', class: 'hl-btn', 'data-key': 'update', 'data-action': 'check-update', text: 'Check for updates', onclick: checkUpdate });
    } else if (u.error) {
      [pill, title, small] = ['Updates', `You run Noise ${d.version}`, `Couldn’t check: ${u.error}.`];
      action = h('button', { type: 'button', class: 'hl-btn', 'data-key': 'update', 'data-action': 'check-update', text: 'Try again', onclick: checkUpdate });
    } else if (newer) {
      [pill, title, small] = ['Update', `Noise ${u.latest} is available · you run ${d.version}`, 'Calls drop during the restart. Read the release notes first: they say whether the older version can read the newer data.'];
      const notesUrl = safeHref(u.url);
      action = notesUrl && h('a', { class: 'hl-btn', href: notesUrl, target: '_blank', rel: 'noopener noreferrer', 'data-key': 'notes', text: 'Release notes',
        onclick: (e) => { if (bridge?.openExternal) { e.preventDefault(); bridge.openExternal(notesUrl); } } });
    } else {
      [pill, title, small] = ['Updates', `Noise ${d.version} is the latest release`, `Checked ${clock(u.checked_at_ms)}.`];
      action = h('button', { type: 'button', class: 'hl-btn', 'data-key': 'update', 'data-action': 'check-update', text: 'Check again', onclick: checkUpdate });
    }
    const heading = h('h4', { id: 'hl-update-title', text: title });
    const caption = h('div', { class: 'setting-name' }, heading);
    const detail = h('small', { role: ui.updating ? 'status' : null, text: small });
    if (!u && !ui.updating) {
      detail.id = 'health-update-info';
      const { button, expand } = settingInfo(heading, detail);
      button.dataset.key = 'update-info';
      button.setAttribute('aria-label', 'About server updates');
      expand(ui.open.get('update-info') === true);
      button.onclick = () => {
        ui.open.set('update-info', detail.hidden);
        expand(detail.hidden);
      };
      caption.append(button);
    }
    return h('section', { class: 'hl-card hl-update', 'aria-labelledby': 'hl-update-title' },
      h('div', { class: 'hl-upd' },
        h('span', { class: 'hl-pill', 'data-tone': newer ? 'warn' : 'plain', text: pill }),
        h('div', { class: 'hl-upd-t' }, caption, detail,
          ui.updateError && h('small', { class: 'hl-err', role: 'alert', text: ui.updateError })),
        action));
  }

  function updateSteps(d) {
    const u = d.update;
    const newer = u?.newer === true;
    const steps = d.steps;
    const rec = d.recovery || {
      kind: 'restore',
      label: 'Roll back and restore data',
      reason: '',
      target_version: d.version,
      target_image: d.image_ref,
      pinned_tag: 'noise:rollback',
      backup_file: `noise-data-${d.version}.tgz`,
      text: steps.recovery,
      steps: steps.recovery_steps || [],
      copy_kind: 'restore',
      copy_text: steps.recovery,
      copy_steps: steps.recovery_steps || [],
    };
    const cp = d.checkpoint;
    const savedHere = cp && cp.version === d.version && !cp.refreshable;
    const checkpointLine = savedHere
      ? h('span', { class: 'hl-ok' }, icon('check', 13), ` Checkpoint saved ${clock(cp.saved_at_ms)}`)
      : h('button', { type: 'button', class: 'hl-btn', 'data-key': 'checkpoint', 'data-action': 'save-checkpoint', disabled: ui.saving,
        text: ui.saving ? 'Saving…' : 'Save checkpoint', onclick: saveCheckpoint });
    const checkpointNote = savedHere
      ? '. '
      : cp
        ? h('span', { class: 'hl-stale-cp', 'data-key': 'checkpoint-stale', text: ` (${cp.stale_reason || 'Saved before schema tracking; save again'}). ` })
        : ' (keeps today’s check results to compare after the update). ';
    const copyKind = rec.copy_kind || (rec.checkpoint_schema_version != null ? 'conditional' : 'restore');
    const recoverHint = copyKind === 'conditional'
      ? 'Keep them outside Noise: if the new version doesn’t start, this page won’t load. They restore the backup only if the upgrade changed the data.'
      : 'Keep them outside Noise: if the new version doesn’t start, this page won’t load. They restore the backup from before the upgrade.';
    const [recover, recoverOut] = copyButton(rec.copy_text || rec.text, 'Copy recovery steps', 'recovery');
    recover.dataset.action = 'copy-recovery';
    const list = h('ol', { class: 'hl-steps' },
      h('li', {}, h('span', { class: 'hl-n', text: '1' }), h('div', {},
        h('p', {}, checkpointLine, checkpointNote,
          'Pin the running image, copy the recovery steps, stop the server, back up ', h('code', { text: '/data' }), ', then ', steps.set_image.replace(/^Set /, 'set ')),
        cmd(steps.pin, 'cmd-pin'),
        h('div', { class: 'hl-recover' }, recover, h('small', { text: recoverHint })),
        steps.template && h('p', { class: 'hl-note', 'data-key': 'recovery-template' }, icon('alert', 13),
          ' The recovery steps are a script: save it as ', h('code', { text: 'noise-recover.sh' }),
          ' and run it with the container’s name and the docker run options it was started with. Each option stays one argument.'),
        recoverOut,
        copyStepsBox(rec),
        cmd(steps.stop, 'cmd-stop'),
        h('div', { class: 'hl-backup-first' },
          h('small', { text: `Back up running ${d.version} data first (noise-data-${d.version}.tgz):` }),
          cmd(steps.backup, 'cmd-backup')))),
      h('li', {}, h('span', { class: 'hl-n', text: '2' }), h('div', {},
        h('p', { text: (newer ? `Pull and start ${u.latest}` : 'Pull and start the new version') + ` from ${steps.run_from}:` }),
        cmd(steps.update, 'cmd-update'))),
      h('li', {}, h('span', { class: 'hl-n', text: '3' }), h('div', {},
        h('p', { text: 'Rerun the checks and make a test call. Broken, or any check worse than the checkpoint? Run the recovery steps.' }),
        recoverySteps(rec, steps))));
    const generic = steps.generic ? h('p', { class: 'hl-note' }, icon('alert', 13),
      ' Generic Docker steps: fill in the parts in <angle brackets>. Set ', h('code', { text: 'NOISE_DEPLOYMENT' }), ' (for example ',
      h('code', { text: 'compose:server:../host.env' }), ') for exact commands.') : null;
    const placeholder = steps.state_placeholder ? h('p', { class: 'hl-note', 'data-key': 'state-placeholder' }, icon('alert', 13),
      h('span', {}, ' This server’s data folder isn’t a path inside a container: in the commands, replace ',
        h('code', { text: '<the state directory in the container>' }), ' with the one the container uses, such as ', h('code', { text: '/data/identity' }), '.')) : null;
    // The status and recovery banner carry urgency. Expand the commands on request.
    const body = h('details', { class: 'hl-steps-wrap', id: 'health-steps', 'data-open-key': 'steps' },
      h('summary', { 'data-key': 'steps-summary', text: 'Update and recovery steps' }),
      h('div', { class: 'hl-steps-body', 'data-key': 'steps-body', 'data-keep-scroll': 'steps', role: 'region', 'aria-label': 'Update and recovery steps', tabindex: '0' }, generic, placeholder, list));
    return h('section', { class: 'hl-card' }, body);
  }

  // Ask a member's Windows app to test from outside (they accept a prompt).
  async function openAsk() {
    ui.ask = !ui.ask;
    ui.askStatus = '';
    if (ui.ask && !ui.members) {
      try {
        const { members } = await store.host('account', { op: 'list_members' });
        ui.members = members.filter((m) => m.member_id !== me.member_id).map((m) => [m.member_id, m.display_name]);
      } catch (e) {
        if (denied(e)) return;
        ui.askStatus = 'Couldn’t load members: ' + e.message;
      }
    }
    if (shut()) return;
    draw();
    view.querySelector('#hl-ask-member')?.focus();
  }
  async function sendAsk(e) {
    e.preventDefault();
    const id = Number(view.querySelector('#hl-ask-member')?.value);
    if (!id) return;
    try {
      await host({ op: 'request_reachability', member_id: id });
      ui.askStatus = `Asked ${ui.members.find(([m]) => m === id)?.[1] || 'them'}. The request waits 10 minutes for an answer.`;
      ui.ask = false;
    } catch (err) {
      if (denied(err)) return;
      ui.askStatus = err.message === 'conflict' ? 'That member already has a request waiting.' : 'Couldn’t ask: ' + err.message;
    }
    draw();
    refresh();
  }

  // Detailed readings include optional features and old tests. Only list
  // current failures and actionable configuration notices in the overview.
  function problems(d) {
    const rows = [];
    for (const c of d.checks) {
      if (c.state !== 'failed' && (c.state !== 'warn' || c.id === 'gifs')) continue;
      const endpoint = c.endpoint && c.endpoint !== '—' ? ' (' + c.endpoint + ')' : '';
      let fix;
      if (c.id === 'https' || c.id.startsWith('https:')) {
        if (c.state === 'warn') fix = c.detail.includes('web client off')
          ? 'Set NOISE_WEB_HTTPS_ADDR or NOISE_WEB_HTTP_ADDR.'
          : 'Add an HTTPS address to NOISE_WEB_ORIGINS.';
        else fix = /certificat|TLS/i.test(c.detail) ? 'Check the HTTPS certificate.' : 'Check the web listener and proxy.';
      } else if (c.id === 'webrtc') {
        fix = c.state === 'failed' ? 'Check UDP forwarding to the server.'
          : c.detail.includes('NOISE_RTC_ADDR') ? 'Set NOISE_RTC_ADDR to enable calls.'
          : c.detail.includes('private address') ? 'Use a public IP for NOISE_RTC_PUBLIC_ADDR.'
          : 'Check DNS or set NOISE_RTC_PUBLIC_ADDR.';
      } else if (c.id === 'native') fix = 'Check the app port and firewall.';
      else if (c.id === 'forwarding') fix = 'If you use a proxy, check NOISE_WEB_TRUSTED_PROXIES.';
      else fix = c.detail || 'Check Reachability in Details.';
      rows.push([c.state, c.label + endpoint, fix]);
    }
    if (d.volume?.writable === false) rows.push(['failed', 'Data volume is read-only', 'Check write permissions on /data.']);
    if (lowSpace(d.volume)) rows.push(['warn', 'Low disk space', 'Free space on the data volume.']);
    if (d.storage?.warning) rows.push(['warn', 'History storage is nearly full', 'Review the storage limit.']);
    if (d.video.budget_kbps && d.video.current_kbps > d.video.budget_kbps)
      rows.push(['warn', 'Video is over budget', 'Lower stream quality or increase the video budget.']);
    return rows;
  }

  function checksCard(d, now) {
    const r = d.reachability;
    const last = r.last;
    const where = last
      ? `last run from ${last.by}’s Windows app, ${{ outside: 'outside your network', inside: 'inside your network' }[last.vantage] || 'network unknown'} · ${ago(last.at_ms, now)}`
      : 'not tested from outside yet';
    const rows = d.checks.map((c) => {
      const tested = c.tested_at_ms != null;
      const when = tested ? `${c.source} · ${ago(c.tested_at_ms, now)}` : c.source === 'server' ? 'server · now' : c.source;
      return h('div', { class: 'hl-chk', 'data-check': c.id, 'data-state': c.state, role: 'listitem' },
        stateIcon(c.state),
        h('span', { class: 'hl-chk-t' }, c.label, h('small', { text: c.detail })),
        h('span', { class: 'hl-mono', title: c.endpoint, text: c.endpoint }),
        h('span', { class: 'hl-mono', title: tested ? `tested by ${c.tested_by} at ${dateTime(c.tested_at_ms)}` : null, text: when }));
    });
    const insideNote = last?.vantage === 'inside'
      ? h('p', { class: 'hl-note hl-pad' }, icon('alert', 13), ' The last test ran inside your network, so it doesn’t show whether people outside can connect.') : null;
    const open = (r.open || []).filter((q) => q.state !== 'reported' || now - (q.answered_at_ms ?? q.requested_at_ms) < 10 * 60000);
    const states = { pending: 'waiting for an answer in Noise for Windows', accepted: 'testing…', declined: 'declined', expired: 'no answer', reported: 'results in' };
    const requests = open.length ? h('ul', { class: 'hl-requests', 'aria-label': 'Test requests' },
      ...open.slice(0, 3).map((q) => h('li', { 'data-request': q.state }, `${q.member} · ${states[q.state] || q.state} · asked ${clock(q.requested_at_ms)}`))) : null;
    const ask = ui.ask ? h('form', { class: 'hl-ask', onsubmit: sendAsk },
      h('label', { for: 'hl-ask-member', text: 'Member' }),
      h('select', { id: 'hl-ask-member', 'data-key': 'ask-member' }, ...(ui.members || []).map(([id, name]) => h('option', { value: String(id), text: name }))),
      h('button', { type: 'submit', class: 'hl-btn btn-accent hl-accent', 'data-key': 'ask-send', text: 'Send request' }),
      h('small', { text: 'They see a prompt in Noise for Windows and choose whether to run the test. Their app contacts this server’s public address; the result shows their name and the time, never their IP address.' })) : null;
    return h('section', { class: 'hl-card hl-checks', 'aria-labelledby': 'hl-checks-title' },
      h('div', { class: 'hl-card-h' }, icon('pulse', 16), h('h4', { id: 'hl-checks-title', text: 'Reachability' }),
        h('small', { text: where }),
        h('button', { type: 'button', class: 'hl-btn', 'data-key': 'ask', 'data-action': 'ask', 'aria-expanded': String(ui.ask), text: 'Ask a member to test', onclick: openAsk })),
      ask, ui.askStatus && h('p', { class: 'hl-note hl-pad', role: 'status', text: ui.askStatus }), requests, insideNote,
      h('div', { role: 'list', 'aria-label': 'Checks' }, ...rows));
  }

  function lowSpace(v) {
    return v?.free_bytes != null && v.total_bytes && v.free_bytes / v.total_bytes < 0.1;
  }
  function backupCard(d, now) {
    const v = d.volume || {};
    const low = lowSpace(v);
    const volState = v.writable === false ? 'failed' : low || d.storage?.warning ? 'warn' : v.writable ? 'ok' : 'unknown';
    const detail = [bytes(v.data_bytes), v.writable == null ? 'writability unknown' : v.writable ? 'writable' : 'not writable'];
    if (v.free_bytes != null) detail.push(`${bytes(v.free_bytes)} free of ${bytes(v.total_bytes)}`);
    if (d.storage?.warning) detail.push('history storage nearly full');
    const how = h('div', { class: 'hl-how-body', id: 'hl-backup-how', hidden: !ui.backupHow },
      h('p', { text: 'Noise can’t see backups made outside its container, so it can’t tell when the last one ran. Back up the /data volume while the server is stopped, from ' + d.steps.run_from + ':' }),
      cmd(d.steps.stop, 'bk-stop'), cmd(d.steps.backup, 'bk-backup'),
      h('p', { text: 'Then start the server again and keep the archive somewhere other than this machine.' }));
    const toggle = h('button', { type: 'button', class: 'hl-btn', 'data-key': 'backup-how', 'data-action': 'backup-how', 'aria-expanded': String(!!ui.backupHow), 'aria-controls': 'hl-backup-how', text: 'How to back up',
      onclick: () => { ui.backupHow = !ui.backupHow; draw(); } });
    return h('section', { class: 'hl-card hl-backup', 'aria-labelledby': 'hl-backup-title' },
      h('div', { class: 'hl-card-h' }, icon('box', 16), h('h4', { id: 'hl-backup-title', text: 'Data & backups' })),
      h('div', { role: 'list' },
        h('div', { class: 'hl-chk hl-chk-2', role: 'listitem', 'data-check': 'volume', 'data-state': volState }, stateIcon(volState),
          h('span', { class: 'hl-chk-t' }, '/data volume', h('small', { text: detail.join(' · ') })),
          h('span', { class: 'hl-mono', text: v.last_write_ms ? 'written ' + ago(v.last_write_ms, now) : volState })),
        h('div', { class: 'hl-chk hl-chk-2', role: 'listitem', 'data-check': 'backup', 'data-state': 'unknown' }, stateIcon('unknown'),
          h('span', { class: 'hl-chk-t' }, 'Last backup', h('small', { text: 'Not visible to Noise' })),
          toggle)),
      how);
  }

  draw();
  refresh();
  return { refresh, destroy: stop };
}

// ------------------------------------------------------------ member side
// How long the host keeps an accepted request open for its report
// (REPORT_TTL in health_api.rs); counted from when the member starts, so it
// never runs past the host's own deadline.
const REPORT_MS = 3 * 60000;
const isBusy = (e) => e?.message === 'server_busy' || e?.message === 'HTTP 503';
// Noise for Windows only: a browser cannot open the native transport, so
// members in a browser never see a prompt (the owner's request expires).
export function initReachability({ store, signal, bridge = globalThis.__noiseDesktop } = {}) {
  if (typeof bridge?.reachabilityProbe !== 'function') return null;
  const seen = new Set();
  let busy = false;
  let again = false;
  let retry = 0;
  // One check at a time; an event during a check (or an open prompt) runs
  // another after it, and a failed read (a busy host) is retried a few times.
  const check = async () => {
    if (signal?.aborted || !navigator.onLine) return;
    if (busy) { again = true; return; }
    busy = true;
    again = false;
    try {
      const { requests } = await store.host('health', { op: 'reachability_requests' });
      retry = 0;
      for (const r of requests) {
        if (seen.has(r.request_id) || signal?.aborted) continue;
        seen.add(r.request_id);
        await prompt(r);
      }
    } catch (e) {
      // A busy host or a dropped connection; never a refused (locked) session.
      if (/server_busy|fetch|network/i.test(e?.message || '') && retry++ < 5) again = true;
    }
    busy = false;
    if (again && !signal?.aborted) setTimeout(check, retry ? 1000 * retry : 0);
  };
  async function prompt(r) {
    const status = h('p', { class: 'hl-note', role: 'status' });
    const run = h('button', { type: 'button', class: 'hl-btn btn-accent hl-accent', 'data-action': 'run-test', text: 'Run the test' });
    const later = h('button', { type: 'button', class: 'hl-btn', 'data-action': 'decline-test', text: 'Not now' });
    const dialog = h('dialog', { class: 'reach-prompt', 'aria-labelledby': 'reach-title', 'data-request': String(r.request_id) },
      h('h2', { id: 'reach-title', text: `${r.requested_by} asked for a reachability test` }),
      h('p', { text: 'Noise for Windows will try to reach this server the way people outside its network do: the Windows app port, browser voice and video, and its HTTPS address. It contacts nothing else.' }),
      h('p', { text: `${r.requested_by} sees the results with your name and the time. Your IP address isn’t stored. The request expires at ${clock(r.expires_at_ms)}.` }),
      status, h('div', { class: 'reach-actions' }, later, run));
    document.body.append(dialog);
    const close = () => { dialog.close(); dialog.remove(); };
    await new Promise((resolve) => {
      dialog.addEventListener('close', () => { dialog.remove(); resolve(); });
      signal?.addEventListener('abort', close, { once: true });
      // Esc is "Not now" before the test starts; while it runs, it waits.
      dialog.addEventListener('cancel', (e) => {
        e.preventDefault();
        if (!later.disabled) later.click();
      });
      later.onclick = async () => {
        later.disabled = run.disabled = true;
        await store.host('health', { op: 'decline_reachability', request_id: r.request_id }).catch(() => {});
        close();
      };
      run.onclick = async () => {
        later.disabled = run.disabled = true;
        status.textContent = 'Testing… this takes up to half a minute.';
        const until = Date.now() + REPORT_MS;
        try {
          // The app accepts the request itself, at this server, with this
          // session, and probes only the endpoints the server answers with:
          // the page passes no address. The session goes out only through
          // the store's gate, as for the native sharer.
          const gate = store.gateError?.();
          if (gate) throw gate;
          const results = await bridge.reachabilityProbe({ request_id: r.request_id, session: store.token });
          // The finished result is kept here: a busy host gets it again,
          // through the gate each time, until it lands or the request
          // expires. The probes never run twice.
          let reply;
          for (let attempt = 1; ; attempt++) {
            const closed = store.gateError?.();
            if (closed) throw closed;
            try {
              reply = await store.host('health', { op: 'report_reachability', request_id: r.request_id, results });
              break;
            } catch (e) {
              const pause = Math.min(8000, 500 * 2 ** (attempt - 1));
              if (!isBusy(e) || signal?.aborted || Date.now() + pause > until) throw e;
              status.textContent = 'The server is busy; sending the result again…';
              await new Promise((resolve) => setTimeout(resolve, pause));
            }
          }
          const rows = Object.values(reply.results || {}).filter((x) => x && typeof x === 'object');
          const ok = rows.filter((x) => x.ok).length;
          status.textContent = `Sent to ${r.requested_by}: ${ok} of ${rows.length} reachable.`;
        } catch (e) {
          status.textContent = 'The test couldn’t finish: ' + (e?.message || 'unknown error') + '.';
        }
        later.textContent = 'Close';
        later.disabled = false;
        later.onclick = close;
        later.focus();
      };
      dialog.showModal();
    });
  }
  addEventListener('noise:host-events', (e) => {
    if (e.detail?.store === store && e.detail.events.some((ev) => ev?.kind === 'reachability')) check();
  }, { signal });
  check();
  return { check };
}
