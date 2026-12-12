// One private test relay and one browser on this machine. Only server-to-
// browser datagrams are rate limited. A bounded FIFO models serialization
// and tail drop. All paths use the same local interface as the fixture.
import dgram from 'node:dgram';
import { once } from 'node:events';
import { networkInterfaces } from 'node:os';

export async function makeTestDownlink({ ip, port }, timestamp = Date.now, legMs = 0) {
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
  let returnTimer;
  function flushReturn() {
    const now = performance.now();
    while (returning.length && returning[0].due <= now) {
      const { socket, data } = returning.shift();
      socket.send(data, port, ip);
    }
    returnTimer = returning.length ? setTimeout(flushReturn, Math.ceil(returning[0].due - now)) : undefined;
  }
  let timer, failure, closed = false, rate = 0;
  let sent = 0, dropped = 0, backlog = 0;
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
      const { data, peer } = queue.shift();
      front.send(data, peer.port, peer.address);
      sent += data.length;
    }
    timer = queue.length ? setTimeout(flush, Math.ceil(queue[0].due - now)) : undefined;
  }
  function enqueue(data, peer) {
    if (closed) return;
    if (dropUntil && performance.now() < dropUntil) {
      drop();
      return;
    }
    if (!rate && !legMs && !queue.length) {
      front.send(data, peer.port, peer.address);
      sent += data.length;
      return;
    }
    const now = performance.now();
    // Propagation adds a fixed delay without consuming the FIFO budget.
    const arrival = now + legMs;
    const due = Math.max(queue.at(-1)?.due ?? arrival, arrival) + (rate ? data.length * 8 / rate : 0);
    if (due - arrival > 65 || queue.length >= 512) {
      drop();
      return;
    }
    backlog = Math.max(backlog, due - arrival);
    queue.push({ data, peer, due });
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
        flow.bytes += reply.length;
        enqueue(reply, peer);
      });
      socket.bind(0, ip);
      peers.set(key, socket);
    }
    const socket = peers.get(key);
    const flow = flows.get(socket);
    const at = timestamp();
    if (at - phaseStarted <= 500 && flow.last != null && at - flow.last > flow.maxGapMs) {
      flow.maxGapMs = at - flow.last;
      flow.gapEndMs = at - phaseStarted;
    }
    flow.last = at;
    if (!legMs) return socket.send(data, port, ip);
    if (returning.length >= 512) return fail(new Error('Test feedback delay queue overflow'));
    returning.push({ socket, data, due: performance.now() + legMs });
    if (!returnTimer) flushReturn();
  });
  front.bind(0, ip);
  await once(front, 'listening');
  front.on('error', fail);
  let since = performance.now();
  phaseStarted = timestamp();
  return {
    link: { ip, port, proxyPort: front.address().port },
    measureAndSet(kbps, burstMs = 0) {
      if (failure) throw failure;
      const now = performance.now();
      const result = { boundaryMs: timestamp(), legMs, capKbps: rate, deliveredBytes: sent, droppedPackets: dropped,
        meanKbps: Math.round(sent * 8 / (now - since)), maxQueueMs: Math.ceil(backlog) };
      if (dropped) Object.assign(result, { firstDrop, lastDrop, firstSecondDrops });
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
