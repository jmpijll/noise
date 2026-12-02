// Browser extras for Noise v1.3.0:
// - Synthesized Web Audio chimes
// - Standard & custom server emojis + safe message link/media/mention formatting
// - GIF library (favorites, server-shared GIFs, URL paste, file upload)
// - WebCodecs Opus soundboard encoder (no duration limit) & soundboard popover

const GIF_FAVORITES_KEY = 'noise.web.gifs.v1';

// --- Synthesized UI chimes ---
let chimeCtx = null;

export function playChime(kind, enabled = true) {
  if (!enabled) return;
  const Ctx = globalThis.AudioContext || globalThis.webkitAudioContext;
  if (!Ctx) return;
  try {
    if (!chimeCtx || chimeCtx.state === 'closed') chimeCtx = new Ctx();
    if (chimeCtx.state === 'suspended') chimeCtx.resume().catch(() => {});
    const now = chimeCtx.currentTime;
    const tones = {
      join: [
        { f: 523.25, t: 0, d: 0.08, g: 0.07 },
        { f: 659.25, t: 0.07, d: 0.11, g: 0.07 },
      ],
      leave: [
        { f: 523.25, t: 0, d: 0.07, g: 0.06 },
        { f: 392.0, t: 0.06, d: 0.11, g: 0.06 },
      ],
      mute: [{ f: 340, t: 0, d: 0.06, g: 0.05 }],
      unmute: [{ f: 480, t: 0, d: 0.06, g: 0.05 }],
      deafen: [
        { f: 380, t: 0, d: 0.06, g: 0.05 },
        { f: 280, t: 0.055, d: 0.08, g: 0.05 },
      ],
      undeafen: [
        { f: 340, t: 0, d: 0.06, g: 0.05 },
        { f: 520, t: 0.055, d: 0.08, g: 0.05 },
      ],
    }[kind];
    if (!tones) return;
    for (const tone of tones) {
      const osc = chimeCtx.createOscillator();
      const gain = chimeCtx.createGain();
      osc.type = 'sine';
      osc.frequency.setValueAtTime(tone.f, now + tone.t);
      gain.gain.setValueAtTime(0.0001, now + tone.t);
      gain.gain.exponentialRampToValueAtTime(tone.g, now + tone.t + 0.012);
      gain.gain.exponentialRampToValueAtTime(0.0001, now + tone.t + tone.d);
      osc.connect(gain).connect(chimeCtx.destination);
      osc.start(now + tone.t);
      osc.stop(now + tone.t + tone.d + 0.02);
    }
  } catch {}
}

// --- Standard Emoji Catalog & Shortcodes ---
export const QUICK_REACTIONS = ['👍', '❤️', '😂', '🔥', '🎉', '👀'];

export const EMOJI_CATEGORIES = [
  {
    name: 'Smileys',
    items: [
      ['😀', 'grin'], ['😂', 'joy'], ['🤣', 'rofl'], ['😊', 'blush'], ['😍', 'heart_eyes'],
      ['🥰', 'smiling_hearts'], ['😎', 'sunglasses'], ['🤔', 'thinking'], ['😮', 'open_mouth'],
      ['😭', 'sob'], ['😤', 'triumph'], ['😡', 'rage'], ['🤯', 'mind_blown'], ['🥳', 'party'],
      ['😴', 'sleeping'], ['🫠', 'melting'], ['🫡', 'salute'], ['🤡', 'clown'], ['💀', 'skull'], ['👻', 'ghost'],
    ],
  },
  {
    name: 'Gestures',
    items: [
      ['👍', 'thumbsup'], ['👎', 'thumbsdown'], ['👏', 'clap'], ['🙌', 'raised_hands'],
      ['🙏', 'pray'], ['🤝', 'handshake'], ['👌', 'ok_hand'], ['✌️', 'peace'],
      ['🤞', 'crossed_fingers'], ['💪', 'muscle'], ['🫶', 'heart_hands'], ['👀', 'eyes'],
    ],
  },
  {
    name: 'Reactions',
    items: [
      ['❤️', 'heart'], ['🧡', 'orange_heart'], ['💛', 'yellow_heart'], ['💚', 'green_heart'],
      ['💙', 'blue_heart'], ['💜', 'purple_heart'], ['🔥', 'fire'], ['✨', 'sparkles'],
      ['💯', '100'], ['⚡', 'zap'], ['💥', 'boom'], ['🎉', 'tada'], ['🏆', 'trophy'],
      ['🚀', 'rocket'], ['✅', 'white_check_mark'], ['❌', 'x'], ['⚠️', 'warning'], ['💡', 'bulb'],
    ],
  },
  {
    name: 'Gaming & Audio',
    items: [
      ['🎮', 'video_game'], ['🕹️', 'joystick'], ['🎧', 'headphones'], ['🎤', 'mic'],
      ['🔊', 'loud_sound'], ['📯', 'airhorn'], ['🎵', 'musical_note'], ['🥁', 'drum'],
      ['🎸', 'guitar'], ['🎬', 'clapper'], ['📺', 'tv'], ['💻', 'laptop'],
      ['🍕', 'pizza'], ['☕', 'coffee'], ['🍺', 'beer'], ['🍿', 'popcorn'],
    ],
  },
];

export const SHORTCODE_TO_UNICODE = new Map();
for (const cat of EMOJI_CATEGORIES) {
  for (const [glyph, code] of cat.items) {
    SHORTCODE_TO_UNICODE.set(code, glyph);
  }
}

// --- Custom Emoji Cache ---
export class CustomEmojiCache {
  constructor(store) {
    this.store = store;
    this.list = [];
    this.byName = new Map();
    this.urls = new Map(); // hash -> blob URL
    this.loading = new Map();
  }

  async refresh() {
    if (!this.store || this.store.closed) return this.list;
    try {
      const { emojis = [] } = await this.store.host('account', { op: 'list_emojis' });
      this.list = Array.isArray(emojis) ? emojis : [];
      this.byName.clear();
      for (const e of this.list) {
        this.byName.set(String(e.name).toLowerCase(), e);
      }
      // Preload small emoji blobs lazily in background
      for (const e of this.list) {
        if (!this.urls.has(e.hash)) this.ensureUrl(e).catch(() => {});
      }
    } catch {}
    return this.list;
  }

  async ensureUrl(emoji) {
    if (this.urls.has(emoji.hash)) return this.urls.get(emoji.hash);
    if (this.loading.has(emoji.hash)) return this.loading.get(emoji.hash);
    const task = (async () => {
      try {
        const res = await this.store.host('account', { op: 'get_emoji', emoji_id: emoji.emoji_id });
        const raw = atob(res.data_b64);
        const bytes = new Uint8Array(raw.length);
        for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
        const blob = new Blob([bytes], { type: res.content_type || 'image/png' });
        const url = URL.createObjectURL(blob);
        this.urls.set(emoji.hash, url);
        return url;
      } finally {
        this.loading.delete(emoji.hash);
      }
    })();
    this.loading.set(emoji.hash, task);
    return task;
  }

  dispose() {
    for (const url of this.urls.values()) URL.revokeObjectURL(url);
    this.urls.clear();
    this.loading.clear();
    this.list = [];
    this.byName.clear();
  }
}

// --- Rich Message Body Renderer ---
const URL_RE = /https:\/\/[^\s<>()]+/gi;
const SHORTCODE_RE = /:([a-zA-Z0-9_]{2,32}):/g;
const IMAGE_URL_RE = /\.(gif|webp|png|jpe?g)(\?[^#\s]*)?(#.*)?$/i;
const YOUTUBE_RE = /^https:\/\/(?:www\.|m\.)?(?:youtube\.com\/watch\?[^\s]*v=([A-Za-z0-9_-]{11})|youtu\.be\/([A-Za-z0-9_-]{11}))/i;

export function renderRichBody(text, { emojiCache, myName, onFavoriteGif, onPreviewImage } = {}) {
  const fragment = document.createDocumentFragment();
  const previews = [];
  const p = document.createElement('p');
  p.className = 'post-text';

  const appendTextWithEmojisAndMentions = (segment) => {
    if (!segment) return;
    // First split by :shortcode:
    let last = 0;
    SHORTCODE_RE.lastIndex = 0;
    let match;
    const appendPlainWithMentions = (plain) => {
      if (!plain) return;
      if (!myName) {
        p.append(document.createTextNode(plain));
        return;
      }
      const escaped = myName.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
      const mentionRe = new RegExp(`(@${escaped})(?![\\w-])`, 'gi');
      let mLast = 0;
      let m;
      while ((m = mentionRe.exec(plain)) !== null) {
        if (m.index > mLast) p.append(document.createTextNode(plain.slice(mLast, m.index)));
        const span = document.createElement('span');
        span.className = 'mention-pill';
        span.textContent = m[1];
        p.append(span);
        mLast = m.index + m[0].length;
      }
      if (mLast < plain.length) p.append(document.createTextNode(plain.slice(mLast)));
    };

    while ((match = SHORTCODE_RE.exec(segment)) !== null) {
      if (match.index > last) appendPlainWithMentions(segment.slice(last, match.index));
      const code = match[1].toLowerCase();
      const custom = emojiCache?.byName.get(code);
      if (custom) {
        const img = document.createElement('img');
        img.className = 'custom-emoji';
        img.alt = `:${custom.name}:`;
        img.title = `:${custom.name}:`;
        const cachedUrl = emojiCache.urls.get(custom.hash);
        if (cachedUrl) img.src = cachedUrl;
        else {
          emojiCache.ensureUrl(custom).then((u) => { if (u) img.src = u; }).catch(() => {});
        }
        p.append(img);
      } else if (SHORTCODE_TO_UNICODE.has(code)) {
        p.append(document.createTextNode(SHORTCODE_TO_UNICODE.get(code)));
      } else {
        appendPlainWithMentions(match[0]);
      }
      last = match.index + match[0].length;
    }
    if (last < segment.length) appendPlainWithMentions(segment.slice(last));
  };

  let cursor = 0;
  URL_RE.lastIndex = 0;
  let uMatch;
  const seenPreviewUrls = new Set();
  while ((uMatch = URL_RE.exec(text)) !== null) {
    let rawUrl = uMatch[0];
    while (/[.,!?;:]$/.test(rawUrl)) rawUrl = rawUrl.slice(0, -1);
    if (uMatch.index > cursor) appendTextWithEmojisAndMentions(text.slice(cursor, uMatch.index));
    const a = document.createElement('a');
    a.href = rawUrl;
    a.target = '_blank';
    a.rel = 'noopener noreferrer';
    a.className = 'chat-link';
    a.textContent = rawUrl;
    p.append(a);

    if (!seenPreviewUrls.has(rawUrl) && previews.length < 3) {
      seenPreviewUrls.add(rawUrl);
      if (IMAGE_URL_RE.test(rawUrl)) {
        const wrap = document.createElement('div');
        wrap.className = 'inline-media-wrap';
        const img = document.createElement('img');
        img.src = rawUrl;
        img.alt = 'Embedded media';
        img.loading = 'lazy';
        img.referrerPolicy = 'no-referrer';
        img.className = 'inline-media-preview' + (onPreviewImage ? ' is-zoomable' : '');
        img.onerror = () => {
          const fallback = document.createElement('a');
          fallback.href = rawUrl;
          fallback.target = '_blank';
          fallback.rel = 'noopener noreferrer';
          fallback.className = 'chat-link';
          fallback.textContent = rawUrl;
          wrap.replaceWith(fallback);
        };
        if (onPreviewImage) {
          const title = rawUrl.split('/').pop()?.split('?')[0] || 'Image';
          img.tabIndex = 0;
          img.setAttribute('role', 'button');
          img.setAttribute('aria-label', 'View ' + title + ' full size');
          const open = () => onPreviewImage({ src: rawUrl, title, downloadUrl: rawUrl, external: true });
          img.onclick = open;
          img.onkeydown = (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); open(); } };
        }
        wrap.append(img);
        if (/\.gif(\?|$)/i.test(rawUrl) && onFavoriteGif) {
          const fav = document.createElement('button');
          fav.type = 'button';
          fav.className = 'gif-fav-btn';
          fav.textContent = '★ Save GIF';
          fav.onclick = () => {
            onFavoriteGif(rawUrl);
            fav.textContent = '★ Saved';
            fav.disabled = true;
          };
          wrap.append(fav);
        }
        previews.push(wrap);
      } else {
        const yt = YOUTUBE_RE.exec(rawUrl);
        if (yt) {
          const vid = yt[1] || yt[2];
          const card = document.createElement('a');
          card.href = rawUrl;
          card.target = '_blank';
          card.rel = 'noopener noreferrer';
          card.className = 'link-embed-card';
          const thumb = document.createElement('img');
          thumb.src = `https://i.ytimg.com/vi/${vid}/hqdefault.jpg`;
          thumb.alt = 'YouTube preview';
          thumb.loading = 'lazy';
          thumb.referrerPolicy = 'no-referrer';
          thumb.onerror = () => thumb.remove();
          const meta = document.createElement('div');
          meta.className = 'link-embed-meta';
          const title = document.createElement('strong');
          title.textContent = 'YouTube Video';
          const sub = document.createElement('small');
          sub.textContent = rawUrl;
          meta.append(title, sub);
          card.append(thumb, meta);
          previews.push(card);
        }
      }
    }
    cursor = uMatch.index + rawUrl.length;
  }
  if (cursor < text.length) appendTextWithEmojisAndMentions(text.slice(cursor));

  const trimmed = text.trim();
  const isPureSingleImageUrl = previews.length === 1 && seenPreviewUrls.has(trimmed);
  if (trimmed && !isPureSingleImageUrl) fragment.append(p);
  for (const prev of previews) fragment.append(prev);
  return { fragment, hasMention: !!myName && new RegExp(`@${myName.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}(?![\\w-])`, 'i').test(text) };
}

// --- GIF Favorites ---
export function loadFavoriteGifs() {
  try {
    const arr = JSON.parse(localStorage.getItem(GIF_FAVORITES_KEY));
    if (Array.isArray(arr)) return arr.filter((x) => x && typeof x.url === 'string');
  } catch {}
  return [];
}

export function saveFavoriteGif(url, label = '') {
  const clean = String(url || '').trim();
  if (!/^https:\/\/.+/.test(clean)) return loadFavoriteGifs();
  const list = loadFavoriteGifs();
  if (!list.some((x) => x.url === clean)) {
    const inferred = label.trim() || clean.split('/').pop()?.split('?')[0]?.replace(/\.gif$/i, '') || 'GIF';
    list.unshift({ url: clean, label: inferred.slice(0, 48) });
    if (list.length > 80) list.length = 80;
    try { localStorage.setItem(GIF_FAVORITES_KEY, JSON.stringify(list)); } catch {}
  }
  return list;
}

export function removeFavoriteGif(url) {
  const list = loadFavoriteGifs().filter((x) => x.url !== url);
  try { localStorage.setItem(GIF_FAVORITES_KEY, JSON.stringify(list)); } catch {}
  return list;
}

// --- Soundboard Opus Encoder (WebCodecs, no duration limit!) ---
function bytesToBase64(bytes) {
  let out = '';
  for (let i = 0; i < bytes.length; i += 0x8000) {
    out += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(out);
}

export async function encodeAudioFileToOpus(file, onProgress = () => {}) {
  if (typeof globalThis.AudioEncoder !== 'function' || typeof globalThis.AudioData !== 'function') {
    throw Error('WebCodecs AudioEncoder is required to upload soundboard clips in this browser. Try Chrome, Edge, or the Windows desktop app.');
  }
  const Ctx = globalThis.AudioContext || globalThis.webkitAudioContext;
  if (!Ctx) throw Error('Web Audio API is unavailable.');
  onProgress('Decoding audio…');
  const arrayBuf = await file.arrayBuffer();
  const decodeCtx = new Ctx();
  let decoded;
  try {
    decoded = await decodeCtx.decodeAudioData(arrayBuf.slice(0));
  } finally {
    decodeCtx.close().catch(() => {});
  }

  const targetRate = 48000;
  const channels = 2;
  const totalSamples = Math.max(960, Math.ceil(decoded.duration * targetRate));
  // Resample to 48 kHz stereo using OfflineAudioContext
  onProgress('Resampling to 48 kHz stereo…');
  const offline = new OfflineAudioContext(channels, totalSamples, targetRate);
  const src = offline.createBufferSource();
  src.buffer = decoded;
  src.connect(offline.destination);
  src.start(0);
  const rendered = await offline.startRendering();
  const left = rendered.getChannelData(0);
  const right = rendered.numberOfChannels > 1 ? rendered.getChannelData(1) : left;

  onProgress('Encoding Opus frames…');
  const packets = [];
  let encodeError = null;
  const encoder = new AudioEncoder({
    output: (chunk) => {
      const buf = new Uint8Array(chunk.byteLength);
      chunk.copyTo(buf);
      if (buf.length > 0 && buf.length <= 1275) packets.push(buf);
    },
    error: (err) => { encodeError = err; },
  });
  encoder.configure({
    codec: 'opus',
    sampleRate: targetRate,
    numberOfChannels: channels,
    bitrate: 128_000,
    opus: { frameDuration: 20_000 },
  });

  const frameSize = 960; // 20ms @ 48 kHz
  const planar = new Float32Array(frameSize * channels);
  for (let offset = 0; offset < rendered.length; offset += frameSize) {
    if (encodeError) break;
    planar.fill(0);
    const count = Math.min(frameSize, rendered.length - offset);
    planar.set(left.subarray(offset, offset + count), 0);
    planar.set(right.subarray(offset, offset + count), frameSize);
    const audioData = new AudioData({
      format: 'f32-planar',
      sampleRate: targetRate,
      numberOfFrames: frameSize,
      numberOfChannels: channels,
      timestamp: Math.round((offset / targetRate) * 1_000_000),
      data: planar,
    });
    encoder.encode(audioData);
    audioData.close();
  }
  await encoder.flush();
  encoder.close();
  if (encodeError) throw encodeError;
  if (!packets.length) throw Error('Audio file produced no Opus frames.');

  // Pack length-prefixed frames into <= 48 KiB binary chunks for safe JSON upload
  const MAX_CHUNK = 48 * 1024;
  const chunks = [];
  let current = [];
  let currentBytes = 0;
  const flushChunk = () => {
    if (!current.length) return;
    const buf = new Uint8Array(currentBytes);
    let pos = 0;
    for (const pkt of current) {
      buf[pos] = pkt.length & 0xff;
      buf[pos + 1] = (pkt.length >> 8) & 0xff;
      buf.set(pkt, pos + 2);
      pos += 2 + pkt.length;
    }
    chunks.push(bytesToBase64(buf));
    current = [];
    currentBytes = 0;
  };
  for (const pkt of packets) {
    if (currentBytes + 2 + pkt.length > MAX_CHUNK) flushChunk();
    current.push(pkt);
    currentBytes += 2 + pkt.length;
  }
  flushChunk();

  return {
    chunks,
    frameCount: packets.length,
    durationMs: packets.length * 20,
  };
}

export async function uploadSoundboardClip(store, file, name, emoji = '🔊', onProgress = () => {}) {
  const encoded = await encodeAudioFileToOpus(file, onProgress);
  onProgress('Uploading clip…');
  const begun = await store.host('account', {
    op: 'begin_soundboard_upload',
    name: name.trim() || file.name.replace(/\.[^.]+$/, '').slice(0, 48) || 'Sound',
    emoji: (emoji || '🔊').trim().slice(0, 8),
    volume: 100,
    duration_ms: encoded.durationMs,
  });
  for (let i = 0; i < encoded.chunks.length; i++) {
    onProgress(`Uploading chunk ${i + 1}/${encoded.chunks.length}…`);
    await store.host('account', {
      op: 'upload_soundboard_chunk',
      clip_id: begun.clip_id,
      chunk_index: i,
      data_b64: encoded.chunks[i],
    });
  }
  const committed = await store.host('account', {
    op: 'commit_soundboard_upload',
    clip_id: begun.clip_id,
    frame_count: encoded.frameCount,
    duration_ms: encoded.durationMs,
  });
  return committed;
}

export function formatDuration(ms) {
  const totalSec = Math.max(0, Math.round((ms || 0) / 1000));
  const m = Math.floor(totalSec / 60);
  const s = totalSec % 60;
  return m > 0 ? `${m}:${String(s).padStart(2, '0')}` : `${s}s`;
}
