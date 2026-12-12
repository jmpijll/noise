// Room preview helpers (UX work package 7). Pure functions shared by the
// browser client and the development fixture (scripts/dev-fixture-voice.mjs),
// plus the publisher's still capture. Nothing here talks to the host itself.

// Host contract v3 limits (docs/ux-hillclimb/IMPLEMENTATION.md, WP7).
export const STILL = Object.freeze({
  width: 320,
  height: 180,
  bytes: 49152,
  encoded: 65536,
  everyMs: 20000,
  lifeMs: 40000,
});

// The frame size of a baseline or progressive JPEG, or null when `bytes` is
// not one complete JPEG: SOI first, one frame header (SOF) before the first
// scan, at least one scan (SOS and its entropy-coded data, where FF00 and the
// restart markers belong), and EOI as the last marker, with nothing after it.
// This is a structural check, not a decoder: the browser decodes the image
// itself, and an undecodable image simply stays blank.
export function jpegSize(bytes) {
  const n = bytes?.length ?? 0;
  if (n < 4 || bytes[0] !== 0xff || bytes[1] !== 0xd8) return null;
  let i = 2, size = null, scans = 0;
  while (i < n) {
    if (bytes[i] !== 0xff) return null;
    while (i + 1 < n && bytes[i + 1] === 0xff) i++;           // fill bytes
    if (i + 1 >= n) return null;
    const marker = bytes[i + 1];
    if (marker === 0xd9) return i + 2 === n && size && scans ? size : null;
    if (marker === 0x01) { i += 2; continue; }                 // TEM, standalone
    // A second SOI, a stray restart marker or a stuffed zero between segments.
    if (marker === 0xd8 || marker === 0x00 || (marker >= 0xd0 && marker <= 0xd7)) return null;
    if (i + 4 > n) return null;
    const length = (bytes[i + 2] << 8) | bytes[i + 3];
    if (length < 2 || i + 2 + length > n) return null;
    if (marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc) {
      // One frame header, baseline (SOF0) or progressive (SOF2) only.
      if (size || (marker !== 0xc0 && marker !== 0xc2) || length < 8) return null;
      const height = (bytes[i + 5] << 8) | bytes[i + 6];
      const width = (bytes[i + 7] << 8) | bytes[i + 8];
      if (!width || !height) return null;
      size = { width, height };
    }
    i += 2 + length;
    if (marker !== 0xda) continue;
    if (!size) return null;                                    // a scan before the frame header
    scans++;
    // Entropy-coded data runs to the next marker that is not FF00 or RSTn;
    // a scan has at least one byte of it. A stuffed FF00 is a data byte;
    // fill bytes and restart markers are not.
    let data = 0;
    while (i < n) {
      if (bytes[i] !== 0xff) { data++; i++; continue; }
      const next = bytes[i + 1];
      if (next === 0x00) { data++; i += 2; continue; }
      if (next >= 0xd0 && next <= 0xd7) { i += 2; continue; }
      if (next === 0xff) { i++; continue; }
      break;
    }
    if (!data) return null;
  }
  return null;
}

export function decodeBase64(text) {
  if (typeof text !== 'string' || !text.length || text.length > STILL.encoded || text.length % 4 ||
      !/^[A-Za-z0-9+/]+={0,2}$/.test(text)) return null;
  try {
    if (typeof atob === 'function') return Uint8Array.from(atob(text), (c) => c.charCodeAt(0));
    return new Uint8Array(globalThis.Buffer.from(text, 'base64'));
  } catch { return null; }
}

// A still the host may serve and the browser may show: one JPEG within the
// size limits. Returns the decoded bytes, or null.
export function validStill(jpeg) {
  const bytes = decodeBase64(jpeg);
  if (!bytes || bytes.length > STILL.bytes) return null;
  const size = jpegSize(bytes);
  if (!size || size.width > STILL.width || size.height > STILL.height) return null;
  return bytes;
}

// "42 s", "42 min", "1 h 12 min".
export function formatDuration(ms) {
  if (!Number.isFinite(ms) || ms < 0) return '';
  const seconds = Math.floor(ms / 1000);
  if (seconds < 60) return seconds + ' s';
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return minutes + ' min';
  const hours = Math.floor(minutes / 60), rest = minutes % 60;
  return hours + ' h' + (rest ? ' ' + rest + ' min' : '');
}

// The publisher's side of stills: with the member's consent for the room,
// one JPEG of the local capture every 20 s, letterboxed into 320 × 180 and
// re-encoded at lower quality until it fits the byte limit. `send(jpeg)`
// uploads it. Returns stop().
export function publishStills(track, send, { everyMs = STILL.everyMs } = {}) {
  let stopped = false, timer = 0, video = null;
  const canvas = document.createElement('canvas');
  canvas.width = STILL.width;
  canvas.height = STILL.height;
  const release = () => {
    if (!video) return;
    video.onloadeddata = null;
    video.pause();
    video.srcObject = null;
    video = null;
  };
  const grab = async () => {
    if (stopped || track.readyState !== 'live') return;
    let wait;
    try {
      // This separate, opt-in room thumbnail needs only a single frame.
      // Release its video sink before the upload and between snapshots.
      video = document.createElement('video');
      video.muted = video.playsInline = video.disableRemotePlayback = true;
      video.srcObject = new MediaStream([track]);
      const loaded = new Promise(resolve => { video.onloadeddata = resolve; });
      await Promise.race([
        Promise.all([video.play(), loaded]),
        new Promise(resolve => { wait = setTimeout(resolve, 2000); }),
      ]);
      if (stopped || !video?.videoWidth) return;
      const g = canvas.getContext('2d');
      const scale = Math.min(STILL.width / video.videoWidth, STILL.height / video.videoHeight);
      const w = Math.round(video.videoWidth * scale), h = Math.round(video.videoHeight * scale);
      g.fillStyle = '#000';
      g.fillRect(0, 0, STILL.width, STILL.height);
      g.drawImage(video, (STILL.width - w) / 2, (STILL.height - h) / 2, w, h);
      release();
      for (const quality of [0.72, 0.55, 0.4, 0.25]) {
        const jpeg = canvas.toDataURL('image/jpeg', quality).split(',')[1];
        if (validStill(jpeg)) { if (!stopped) await send(jpeg); break; }
      }
    } catch { /* The next interval tries again; a missing still only leaves the avatar. */ }
    finally { clearTimeout(wait); release(); }
  };
  const loop = async () => {
    await grab();
    if (!stopped && track.readyState === 'live') timer = setTimeout(loop, everyMs);
  };
  loop();
  return () => {
    stopped = true;
    clearTimeout(timer);
    release();
  };
}
