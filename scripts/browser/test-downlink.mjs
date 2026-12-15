// One private test relay and one browser on this machine. Shape the media
// direction only. Feedback sees the same propagation time, independently
// of the bounded FIFO used for serialization, loss and tail drop.
import dgram from 'node:dgram';
import { once } from 'node:events';
import { networkInterfaces } from 'node:os';

export function makeTestDownlink(endpoint, timestamp = Date.now, legMs = 0) {
  return makeLink(endpoint, timestamp, legMs, false);
}

export function makeTestUplink(endpoint, timestamp = Date.now, legMs = 0) {
  return makeLink(endpoint, timestamp, legMs, true);
}

async function makeLink({ ip, port }, timestamp, legMs, uplink) {
  if (!Number.isInteger(legMs) || legMs < 0 || legMs > 100) throw new Error('Invalid one-way test delay');
  const allowed = new Set(Object.values(networkInterfaces()).flat().map(x => x.address));
  if (!allowed.has(ip)) throw new Error('The test relay must be local');
  const front = dgram.createSocket('udp4');
  const peers = new Map();
  // The host's blackout heuristic uses gaps in returning traffic. Measure
  // those separately per flow, across the phase boundary. A busy voice peer
  // must not mask a quiet video peer. Never report addresses or payloads.
  const flows = new Map();
  const queue = [];
  const returning = [];
  // Distinguish the requested link model from late Node timer wakeups.
  const timerMs = new Uint32Array(101);
  let dispatches = 0, maxLate = 0;
  function recordDispatch(now, due) {
    const late = Math.ceil(now - due);
    timerMs[Math.min(late, 100)]++;
    dispatches++;
    maxLate = Math.max(maxLate, late);
  }
  function send(data, socket, peer) {
    if (socket === front) front.send(data, peer.port, peer.address);
    else socket.send(data, port, ip);
  }
  let returnTimer;
  function flushReturn() {
    const now = performance.now();
    while (returning.length && returning[0].due <= now) {
      const { socket, data, peer, due } = returning.shift();
      recordDispatch(now, due);
      send(data, socket, peer);
    }
    returnTimer = returning.length ? setTimeout(flushReturn, Math.ceil(returning[0].due - now)) : undefined;
  }
  let timer, failure, closed = false, rate = 0;
  let sent = 0, dropped = 0, backlog = 0, maxInputGapMs = 0;
  const queueMs = new Uint32Array(66);
  let lossBp = 0, accumulator = 0, injected = 0, offered = 0, admitted = 0;
  let dropUntil = 0, firstDrop, lastDrop, firstSecondDrops = 0;
  let phaseStarted;
  function drop() {
    // Separate loss before the sender could react from continuing overflow.
    // Keep only timestamps and counts, never packets.
    lastDrop = timestamp();
    firstDrop ??= lastDrop;
    if (lastDrop - phaseStarted < 1000) firstSecondDrops++;
    dropped++;
  }
  const fail = err => { failure ??= err; };
  function flush() {
    const now = performance.now();
    while (queue.length && queue[0].due <= now) {
      const { data, peer, socket, due } = queue.shift();
      recordDispatch(now, due);
      send(data, socket, peer);
      sent += data.length;
    }
    timer = queue.length ? setTimeout(flush, Math.ceil(queue[0].due - now)) : undefined;
  }
  function forward(data, socket, peer, flow) {
    if (closed) return;
    if ((socket === front) === uplink) {
      const at = timestamp();
      if (at - phaseStarted <= 500 && flow.last != null && at - flow.last > flow.maxGapMs) {
        flow.maxGapMs = at - flow.last;
        flow.gapEndMs = at - phaseStarted;
      }
      flow.last = at;
      if (!legMs) return send(data, socket, peer);
      if (returning.length >= 512) return fail(new Error('Test feedback delay queue overflow'));
      returning.push({ socket, data, peer, due: performance.now() + legMs });
      if (!returnTimer) flushReturn();
      return;
    }
    flow.bytes += data.length;
    if (uplink) {
      const at = performance.now();
      if (flow.inputAt != null) maxInputGapMs = Math.max(maxInputGapMs, at - flow.inputAt);
      flow.inputAt = at;
    }
    offered++;
    // Deterministic isolated loss in basis points. A separate blackout
    // test covers consecutive losses without relying on random timing.
    accumulator += lossBp;
    if (accumulator >= 10000 || (dropUntil && performance.now() < dropUntil)) {
      if (accumulator >= 10000) accumulator -= 10000;
      injected++;
      drop();
      return;
    }
    if (!rate && !legMs && !queue.length) {
      send(data, socket, peer);
      admitted++;
      queueMs[0]++;
      sent += data.length;
      return;
    }
    const now = performance.now();
    // Propagation adds a fixed delay without consuming the FIFO budget.
    const arrival = now + legMs;
    const due = Math.max(queue.at(-1)?.due ?? arrival, arrival) + (rate ? data.length * 8 / rate : 0);
    if (queue.length >= 512) return fail(new Error('Test media delay queue overflow'));
    if (due - arrival > 65) {
      drop();
      return;
    }
    backlog = Math.max(backlog, due - arrival);
    admitted++;
    queueMs[Math.ceil(due - arrival)]++;
    queue.push({ data, socket, peer, due });
    if (!timer) flush();
  }
  front.on('message', (data, peer) => {
    if (closed || !allowed.has(peer.address)) return;
    const key = peer.address + ':' + peer.port;
    if (!peers.has(key)) {
      if (peers.size >= 16) return;
      const socket = dgram.createSocket('udp4');
      const flow = { bytes: 0, maxGapMs: 0, gapEndMs: null, last: null };
      flows.set(socket, flow);
      socket.on('error', fail);
      socket.on('message', (reply, from) => {
        if (from.port !== port || from.address !== ip) return;
        forward(reply, front, peer, flow);
      });
      socket.bind(0, ip);
      peers.set(key, socket);
    }
    const socket = peers.get(key);
    forward(data, socket, peer, flows.get(socket));
  });
  front.bind(0, ip);
  await once(front, 'listening');
  front.on('error', fail);
  let since = performance.now();
  phaseStarted = timestamp();
  return {
    link: { ip, port, proxyPort: front.address().port },
    measureAndSet(kbps, burstMs = 0, nextLossBp = 0) {
      if (failure) throw failure;
      if (![kbps, burstMs, nextLossBp].every(n=>Number.isSafeInteger(n) && n>=0) || nextLossBp>10000)
        throw Error('Invalid test impairment');
      const now = performance.now();
      let total = 0;
      const p95QueueMs = admitted ? queueMs.findIndex(n => (total += n) >= admitted * 0.95) : null;
      total = 0;
      const p95TimerMs = dispatches ? timerMs.findIndex(n => (total += n) >= dispatches * 0.95) : null;
      const result = { boundaryMs: timestamp(), legMs, capKbps: rate, deliveredBytes: sent, droppedPackets: dropped,
        offeredPackets: offered, lossBp, injectedDrops: injected, overflowDrops: dropped - injected, p95QueueMs,
        p95TimerMs, maxTimerMs: maxLate,
        meanKbps: Math.round(sent * 8 / (now - since)), maxQueueMs: Math.ceil(backlog) };
      if (dropped) Object.assign(result, { firstDrop, lastDrop, firstSecondDrops });
      if (uplink) {
        result.maxInputGapMs = Math.round(maxInputGapMs);
        maxInputGapMs = 0;
      }
      result.returnGapsFirst500Ms = Array.from(flows.values(), ({ bytes, maxGapMs, gapEndMs }) =>
        ({ offeredBytes: bytes, maxGapMs, gapEndMs })).sort((a, b) => b.offeredBytes - a.offeredBytes);
      for (const flow of flows.values()) {
        flow.bytes = flow.maxGapMs = 0;
        flow.gapEndMs = null;
      }
      phaseStarted = result.boundaryMs;
      firstSecondDrops = 0;
      firstDrop = lastDrop = undefined;
      dropUntil = burstMs ? now + burstMs : 0;
      since = now;
      rate = kbps;
      lossBp = nextLossBp;
      offered = admitted = injected = accumulator = 0;
      queueMs.fill(0);
      timerMs.fill(0);
      dispatches = maxLate = 0;
      sent = dropped = backlog = 0;
      return result;
    },
    close() {
      closed = true;
      clearTimeout(timer);
      clearTimeout(returnTimer);
      returning.length = queue.length = 0;
      for (const socket of peers.values()) socket.close();
      front.close();
    },
  };
}
