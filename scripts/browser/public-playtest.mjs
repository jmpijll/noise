import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';

function config() {
  const raw = process.env.NOISE_SMOKE_INVITE;
  delete process.env.NOISE_SMOKE_INVITE; // Never pass the invite to child processes.
  const origin = new URL(process.env.NOISE_SMOKE_ORIGIN);
  const link = new URL(raw);
  assert.ok(origin.protocol === 'https:' && origin.href === origin.origin + '/');
  assert.ok(
    link.origin === origin.origin &&
      !link.username &&
      !link.password &&
      link.pathname === '/client/' &&
      !link.search,
  );
  const match = /^#([a-f0-9]{64})\.([A-Za-z0-9_-]{43,128})$/.exec(link.hash);
  assert.ok(match);
  const suffix = process.env.NOISE_SMOKE_SUFFIX;
  assert.ok(/^[A-Za-z0-9-]{1,21}$/.test(suffix || ''));
  const nativeHost = process.env.NOISE_SMOKE_NATIVE_HOST || origin.hostname;
  assert.ok(/^[a-zA-Z0-9.-]+$/.test(nativeHost) || /^\[[0-9a-fA-F:]+\]$/.test(nativeHost));
  const probe = process.env.NOISE_SMOKE_PROBE;
  assert.ok(probe && path.isAbsolute(probe));
  return {
    origin: origin.origin,
    link: link.href,
    pin: match[1],
    invite: match[2],
    probe,
    native: nativeHost + ':47990',
    room: process.env.NOISE_SMOKE_ROOM || 'voice',
    names: ['Red', 'Blue', 'View'].map((role) => 'Smoke-' + role + '-' + suffix),
  };
}

async function preview(c, token = c.invite, pin = c.pin) {
  return fetch(c.origin + '/api/v1/request', {
    method: 'POST',
    redirect: 'error',
    signal: AbortSignal.timeout(12000),
    headers: { 'Content-Type': 'application/json', Origin: c.origin, 'X-Noise-Server-Pin': pin },
    body: JSON.stringify({
      request: { area: 'account', command: { op: 'preview_invite', invite: token } },
    }),
  });
}

async function checkNative(c) {
  const folder = await mkdtemp(path.join(tmpdir(), 'noise-wan-'));
  try {
    const file = path.join(folder, 'unknown-member.json');
    await writeFile(
      file,
      JSON.stringify({
        address: c.native,
        pin: c.pin,
        session: randomBytes(32).toString('base64url'),
        invite_hash: '',
        transport: 'udp',
      }),
      { flag: 'wx', mode: 0o600 },
    );
    const result = spawnSync(c.probe, ['call', file], {
      windowsHide: true,
      timeout: 25000,
      encoding: 'utf8',
      env: { ...process.env, NOISE_NATIVE_TRANSPORT: 'udp' },
      input: JSON.stringify({ area: 'account', command: { op: 'whoami' } }),
    });
    assert.ok(
      !result.error && result.status === 1 && /^Error: unauthenticated\s*$/.test(result.stderr),
    );
  } finally {
    await rm(folder, { recursive: true, force: true });
  }
}

// Runs inside a guest's page. The bearer never crosses the CDP return boundary.
async function roomIdentity(roomName) {
  const saved = JSON.parse(sessionStorage.getItem('noise.web.session.v1'));
  const call = async (area, command) => {
    const r = await fetch('/api/v1/request', {
      method: 'POST',
      credentials: 'omit',
      cache: 'no-store',
      redirect: 'error',
      headers: { 'Content-Type': 'application/json', 'X-Noise-Server-Pin': saved.pin },
      body: JSON.stringify({ session: saved.token, request: { area, command } }),
    });
    const result = await r.json();
    if (!r.ok || !result.ok) throw Error('room lookup failed');
    return result.result;
  };
  const me = await call('account', { op: 'whoami' });
  const { channels } = await call('account', { op: 'list_channels' });
  const rooms = channels.filter((x) => x.name === roomName && x.kind === 'voice' && x.accessible);
  if (rooms.length !== 1 || me.username || me.rank === 'owner')
    throw Error('expected a guest room');
  window.noiseSmokeRoom = () =>
    [...document.querySelectorAll('.live-room')].find(
      (el) => el.dataset.roomName === roomName,
    );
  return { id: me.member_id, name: me.display_name, channel: rooms[0].channel_id };
}

// Guard the public test against collecting another member's broadcast if they
// enter the room during the smoke. The unmodified UI still picks and signals.
function guardRoom(channel, ids) {
  const original = window.fetch.bind(window);
  window.fetch = async (url, opts) => {
    if (url !== '/api/v1/request' || !opts?.body) return original(url, opts);
    const req = JSON.parse(opts.body);
    if (req.request?.area !== 'rtc') return original(url, opts);
    const offer = req.request.command;
    if (offer.channel !== channel) throw Error('unexpected room');
    const pre = await original(url, {
      ...opts,
      body: JSON.stringify({
        session: req.session,
        request: { area: 'presence', command: { channel } },
      }),
    });
    const { ok, result } = await pre.json();
    if (
      !ok ||
      result.members.some((id) => !ids.includes(id)) ||
      result.tracks.some((t) => !ids.includes(t.member_id))
    )
      throw Error('room is in use');
    for (const track of offer.tracks.filter((track) => track.direction === 'watch')) {
      if (
        !Number.isSafeInteger(track.generation) ||
        !result.tracks.some(
          (t) =>
            ids.includes(t.member_id) &&
            t.track === track.track &&
            t.generation === track.generation,
        )
      )
        throw Error('unrecognized source');
    }
    return original(url, opts);
  };
}

// Measure decoded PCM frequencies, frames and the successful ICE transport
// while the streams are active together. No media or network addresses leave the page.
async function liveEvidence() {
  const audios = [...document.querySelectorAll('#room-media audio')].filter((el) => el.srcObject);
  const videos = [...document.querySelectorAll('.media-tile video')];
  const before = videos.map((v) => v.getVideoPlaybackQuality().totalVideoFrames);
  const ctx = new AudioContext();
  try {
    await ctx.resume();
    const nodes = audios.map((el) => {
      const source = ctx.createMediaStreamSource(el.srcObject);
      const analyser = ctx.createAnalyser();
      analyser.fftSize = 4096;
      source.connect(analyser);
      return { source, analyser };
    });
    await new Promise((resolve) => setTimeout(resolve, 450));
    const tones = nodes.map(({ analyser }) => {
      const bins = new Float32Array(analyser.frequencyBinCount);
      analyser.getFloatFrequencyData(bins);
      const peak = Math.max(...bins);
      return peak > -58 ? (bins.indexOf(peak) * ctx.sampleRate) / analyser.fftSize : 0;
    });
    const connected = window.noiseSmokePeers.filter((pc) => pc.connectionState === 'connected');
    const udp = await Promise.all(
      connected.map(async (pc) => {
        const report = await pc.getStats();
        const transport = [...report.values()].find(
          (x) => x.type === 'transport' && x.selectedCandidatePairId,
        );
        const pair = transport && report.get(transport.selectedCandidatePairId);
        return (
          pair?.state === 'succeeded' && report.get(pair.remoteCandidateId)?.protocol === 'udp'
        );
      }),
    );
    return {
      tones,
      bothVideos:
        before.length === 2 &&
        videos.every((v, i) => v.getVideoPlaybackQuality().totalVideoFrames >= before[i] + 3),
      allUdp: udp.length > 0 && udp.every(Boolean),
    };
  } finally {
    await ctx.close();
  }
}

export async function checkSimultaneousMedia(source, viewer, { click, until }) {
  await source.evaluate("window.dispatchEvent(new Event('noise:refresh'))"); // The other microphone joined after this publisher.
  const near = (tones, hz) => tones.some((x) => Math.abs(x - hz) < 30);
  await until('simultaneous WAN media', async () => {
    const [left, right] = await Promise.all(
      [source, viewer].map((b) => b.evaluate('(' + liveEvidence + ')()')),
    );
    return (
      left.allUdp &&
      right.allUdp &&
      right.bothVideos &&
      near(left.tones, 370) &&
      near(right.tones, 370) &&
      near(right.tones, 720)
    );
  });
}

export async function runPublic({ openGuest, exerciseMedia, waitFor, click, until, browsers }) {
  console.log('Checking test configuration');
  const c = config();
  console.log('Synthetic members for cleanup:', c.names.join(', '));
  console.log('Checking HTTPS, host identity and remaining invite uses');
  const health = await fetch(c.origin + '/health', {
    redirect: 'error',
    signal: AbortSignal.timeout(12000),
  });
  assert.ok(health.ok);
  const wrong = await preview(
    c,
    randomBytes(32).toString('base64url'),
    (c.pin[0] === 'a' ? 'b' : 'a') + c.pin.slice(1),
  );
  assert.ok(wrong.status === 409);
  const check = await preview(c);
  const { ok, result } = await check.json();
  const ttl = result?.expires_at - Date.now() / 1000;
  assert.ok(
    check.ok &&
      ok &&
      result.status === 'valid' &&
      result.remaining_uses === 3 &&
      ttl > 0 &&
      ttl <= 3600,
  );
  console.log('Checking released Windows native probe over pinned UDP');
  await checkNative(c);
  try {
    const people = [];
    for (const name of c.names) {
      console.log('Joining synthetic guest', name);
      const b = await openGuest(name, c.link, false, c.origin);
      const person = await b.evaluate('(' + roomIdentity + ')(' + JSON.stringify(c.room) + ')');
      assert.ok(
        person.name === name &&
          Number.isSafeInteger(person.id) &&
          Number.isSafeInteger(person.channel),
      );
      people.push(person);
    }
    assert.ok(
      new Set(people.map((p) => p.id)).size === 3 &&
        people.every((p) => p.channel === people[0].channel),
    );
    for (const b of browsers)
      await b.evaluate(
        '(' +
          guardRoom +
          ')(' +
          people[0].channel +
          ',' +
          JSON.stringify(people.map((p) => p.id)) +
          ')',
      );
    const last = await preview(c);
    const remaining = await last.json();
    assert.ok(last.ok && remaining.ok && remaining.result.status === 'exhausted');
    console.log('Checking simultaneous synthetic video, voice and game audio over WebRTC');
    await exerciseMedia(...browsers);
  } finally {
    // A public job never logs page content, media, guest credentials or invite URLs.
    let failed = false;
    for (const b of browsers) {
      try {
        if (await b.evaluate("document.querySelector('#panes')?.hidden === false")) {
          await click(b, '#open-settings');
          await click(b, '[data-page=connection]');
          await click(b, '#logout');
          await waitFor(
            b,
            'sign-out',
            "document.querySelector('#entry')?.hidden===false && localStorage.getItem('noise.web.guest.v1')===null && !document.querySelector('#login-status')?.textContent?.includes('could not confirm')",
          );
        }
      } catch {
        failed = true;
      }
    }
    if (failed) throw Error('One or more guest sessions need operator cleanup');
  }
  console.log(
    'Passed HTTPS and native UDP pin checks, two moving video streams, two-way voice, selected game audio and sign-out.',
  );
}
