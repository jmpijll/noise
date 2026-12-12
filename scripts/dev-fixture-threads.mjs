// Browser-test transport for threads and pins (UX work package 6).
//
//   node scripts/dev-ui.mjs --fixture threads
//
// The host implements threads and pins (Host contract v3.7, in
// docs/ux-hillclimb/IMPLEMENTATION.md); its contract is tested on the host
// itself (tests/history.rs, tests/product/wp6.rs). This is no longer a host
// emulator: the dev-ui proxy hands every POST /api/v1/request to request()
// below, which passes it to the real host unchanged, except for what a
// browser check asks of it:
//
// - `settings.fail[op] = n`: the next n requests of that op are refused
//   (`request_failed`) without reaching the host;
// - `log`: every command that came through, for counting requests;
// - `request` may be wrapped by a check to hold or delay a request.
//
// seed() posts the mockup's thread (Theo, Mara, Theo under Jules's config
// message, Jamie read up to Mara's reply) and a pin in #announcements, all
// through the host's own API. Fixture only: never part of the product.

export function threadsFixture(h) {
  // Every command that reached the transport, for checks ({ area, op, ... }).
  const log = [];
  const settings = { fail: {} };

  async function host(session, area, command, pin = null) {
    const resp = await fetch(h.hostBase + '/api/v1/request', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', ...(pin ? { 'X-Noise-Server-Pin': pin } : {}) },
      body: JSON.stringify({ session, request: { area, command } }),
    });
    const text = await resp.text();
    let data = null;
    try { data = JSON.parse(text); } catch {}
    return { status: resp.status, data, text };
  }

  // One POST /api/v1/request: { status, data } (data: the JSON reply).
  async function request(body, headers = {}) {
    const session = body?.session ?? null;
    const area = body?.request?.area, command = body?.request?.command || {};
    const pin = headers['x-noise-server-pin'] || null;
    log.push({ area, ...JSON.parse(JSON.stringify(command)) });
    if (settings.fail?.[command.op] > 0) {
      settings.fail[command.op]--;
      return { status: 200, data: { ok: false, error: 'request_failed' } };
    }
    return host(session, area, command, pin);
  }

  // For checks: a request as a member through the transport. `as` throws on
  // a refusal; `try` returns { ok, result | error }.
  const attempt = (key, area, command) => request({ session: h.members[key].token, request: { area, command } })
    .then((r) => r.data?.ok ? { ok: true, result: r.data.result } : { ok: false, error: r.data?.error || r.text });
  const as = (key, area, command) => attempt(key, area, command).then((r) => {
    if (!r.ok) throw Error(area + '.' + command.op + ': ' + r.error);
    return r.result;
  });

  // A seeded message, wherever it falls: with room previews on (the host's
  // default) join and go-live rows can fill the first sync page, so follow
  // the host's cursor through every page.
  async function findMessage(channel, test) {
    for (let after = 0; ;) {
      const page = await as('jamie', 'history', { op: 'sync', channel_id: channel, after_seq: after });
      const hit = page.messages.find(test);
      if (hit) return hit;
      if (!page.has_more || !(page.next_after_seq > after)) return null;
      after = page.next_after_seq;
    }
  }

  // The mockup's thread and pin, posted through the host.
  async function seed() {
    const general = h.channels.general;
    const root = await findMessage(general, (m) => m.body.startsWith('config that fixed my stutter'));
    if (!root) throw Error('fixture seed: the config message is missing');
    h.threadRoot = { channel: general, seq: root.seq, message_id: root.message_id };
    let n = 0;
    const say = (key, body) => as(key, 'history', {
      op: 'send_message', channel_id: general, client_message_id: 'fixture-thread-' + n++, body, upload_ids: [], thread_root_seq: root.seq,
    }).then((r) => r.message);
    await say('theo', 'worked for me too');
    const mara = await say('mara', 'adding this to the FAQ');
    await say('theo', 'same on the laptop');
    await as('jamie', 'history', { op: 'mark_thread_read', channel_id: general, root_seq: root.seq, seq: mara.seq });
    const ann = await as('jamie', 'history', { op: 'sync', channel_id: h.channels.announcements, after_seq: 0 });
    await as('jamie', 'history', { op: 'pin_message', channel_id: h.channels.announcements, message_id: ann.messages[0].message_id, pinned: true });
    // Jamie has read #announcements (the pin row is Jamie's own).
    await as('jamie', 'history', { op: 'mark_read', channel_id: h.channels.announcements, seq: Number.MAX_SAFE_INTEGER });
  }

  return {
    request, seed, as, try: attempt, settings, log,
    // The harness's own calls go straight to the host, unlogged.
    host,
    rawCommand: (fn) => fn(),
  };
}
