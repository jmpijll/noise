// Browser extras for Noise v1.3.0:
// - Synthesized Web Audio chimes
// - Standard & custom server emojis + safe message link/media/mention formatting
// - GIF library (favorites, server-shared GIFs, URL paste, file upload)
// - WebCodecs Opus soundboard encoder (no duration limit) & soundboard popover

import { isMacApp } from './mac-settings.mjs';
import { parseMarkdown, renderBlocks, visibleLinks, mentions } from './chat.mjs';

const GIF_FAVORITES_KEY = 'noise.web.gifs.v1';

// --- Synthesized UI chimes ---
let chimeCtx = null, chimeSink = '';

// A surface (a popover or a dialog), or what holds one, leaves the page
// closed: every open surface in `els` is closed first, so the page's surface
// manager hears it (its trigger's aria-expanded is cleared and focus that was
// in it goes on), with `els` inert meanwhile so focus never goes back into
// what is leaving; then `els` are removed.
export function removeSurface(...els) {
  els = els.filter((el) => el?.isConnected);
  for (const el of els) el.inert = true;
  for (const el of els) {
    for (const box of [el, ...el.querySelectorAll('[popover], dialog')]) {
      try {
        if (box.tagName === 'DIALOG') { if (box.open) box.close(); }
        else if (box.hasAttribute('popover') && box.matches(':popover-open')) box.hidePopover();
      } catch {}
    }
  }
  for (const el of els) el.remove();
}

// A yes-or-no question that does not block the page. `window.confirm`
// stops the page's script while it is open, and with it the Windows app's
// liveness check (rc.3 F-04), so Noise asks in a modal <dialog> instead (the
// delete question's look). `title` is the question. Resolves true when the person picks `action`,
// false on Cancel or Esc; focus returns to where it was.
export function askConfirm({ title, lead = '', action, danger = false } = {}) {
  return new Promise((resolve) => {
    const opener = document.activeElement;
    const id = 'ask-' + Math.random().toString(36).slice(2);
    const dialog = document.createElement('dialog');
    dialog.className = 'delete-dialog ask-dialog';
    const heading = document.createElement('h2');
    heading.id = id + '-title';
    heading.textContent = title;
    const text = document.createElement('p');
    text.id = id + '-lead';
    text.className = 'delete-lead';
    text.textContent = lead;
    dialog.setAttribute('aria-labelledby', heading.id);
    dialog.setAttribute('aria-describedby', text.id);
    const actions = document.createElement('div');
    actions.className = 'dialog-actions';
    const cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.textContent = 'Cancel';
    const ok = document.createElement('button');
    ok.type = 'button';
    ok.className = 'ask-ok ' + (danger ? 'is-danger' : 'btn-accent');
    ok.textContent = action;
    actions.append(cancel, ok);
    dialog.append(heading, text, actions);
    // Settled by the buttons themselves: a hidden page (a background tab,
    // Noise in the tray) may run the dialog's close event late.
    let settled = false;
    const finish = (answer) => {
      if (settled) return;
      settled = true;
      if (dialog.open) dialog.close();
      dialog.remove();
      if (opener?.isConnected) opener.focus?.({ preventScroll: true });
      resolve(answer);
    };
    cancel.onclick = () => finish(false);
    ok.onclick = () => finish(true);
    // Esc.
    dialog.addEventListener('close', () => finish(false), { once: true });
    document.body.append(dialog);
    dialog.showModal();
    cancel.focus(); // design: confirm
  });
}
// themes.js is a classic script: it asks through this.
if (globalThis.window) globalThis.window.noiseAsk = askConfirm;

// Group switches stay compatible with existing preferences. A preview ignores
// disabled switches, but still uses the selected output and volume.
export const cueGroups = {
  chimes: {
    memberJoin: 'Someone joins your channel', memberLeave: 'Someone leaves your channel',
    join: 'You join voice', leave: 'You leave voice', move: 'You are moved',
    lost: 'Connection lost', restored: 'Reconnected',
    mute: 'Mute', unmute: 'Unmute', deafen: 'Deafen', undeafen: 'Undeafen',
    press: 'Push-to-talk on', release: 'Push-to-talk off',
  },
  interactionSounds: {
    live: 'Someone starts streaming', ended: 'Someone stops streaming',
    share: 'You start streaming', stop: 'You stop streaming',
    viewerJoin: 'A viewer joins your stream', viewerLeave: 'A viewer leaves your stream',
    invite: 'Voice invite received', sent: 'Voice invite sent',
    message: 'New message', mention: 'Mention', copy: 'Link copied',
  },
};
export function cueEnabled(prefs, kind) {
  const group = Object.hasOwn(cueGroups.chimes, kind) ? 'chimes' : 'interactionSounds';
  return Object.hasOwn(cueGroups[group], kind) && prefs?.sounds !== false && prefs?.[group] !== false &&
    (prefs?.cueChoices?.[kind] ?? !['press', 'release'].includes(kind));
}

// Respond to identities in the active call, never to microphone publications.
// Switching tracks, replacing a window and republishing don't change the people.
export function roomCues(call, presence, self, share) {
  const people = presence.voice_members ?? presence.members;
  if (!Array.isArray(people) || !people.includes(self)) {
    call.cueRoster = null;
    return [];
  }
  const videos = (presence.tracks || []).filter(t => t.kind === 'video');
  const own = share?.live && share.channel === call.channel &&
    videos.find(t => t.member_id === self && t.track === share.track &&
      (share.generation == null || t.generation === share.generation));
  const next = {
    members: new Set(people.filter(id => id !== self)),
    live: new Set(videos.filter(t => t.member_id !== self).map(t => t.member_id)),
    share: own ? share : null, viewers: own?.viewers,
  };
  const last = call.cueRoster;
  call.cueRoster = next;
  if (!last) return [];
  const events = [];
  if ([...next.members].some(id => !last.members.has(id))) events.push('memberJoin');
  if ([...last.members].some(id => !next.members.has(id))) events.push('memberLeave');
  if ([...next.live].some(id => !last.live.has(id))) events.push('live');
  if ([...last.live].some(id => !next.live.has(id) && next.members.has(id))) events.push('ended');
  if (next.share && Number.isSafeInteger(next.viewers)) {
    const before = next.share === last.share ? last.viewers : 0;
    if (Number.isSafeInteger(before) && next.viewers !== before)
      events.push(next.viewers > before ? 'viewerJoin' : 'viewerLeave');
  }
  return events;
}

// How cues sound (Settings › Notifications › Sound style). Every style is
// synthesised here from sine and triangle oscillators; no recorded audio.
// Clear (the default) holds each note about twice as long, a little louder,
// with a quiet octave for presence over voices; Bell rings out longer with
// inharmonic partials; Classic is the short tone Noise played before rc.11.
// Push to talk edges stay short in every style.
export const cueStyles = { clear: 'Clear', bell: 'Bell', classic: 'Classic' };
export const cueStyleHelp = {
  clear: 'Longer, fuller tones that stand out over voices.',
  bell: 'Ringing bell tones with a longer fade.',
  classic: 'The short, quiet tones of earlier versions.',
};
export const cueStyleOf = (prefs) => Object.hasOwn(cueStyles, prefs?.cueStyle) ? prefs.cueStyle : 'clear';
// A voice invite rings: its phrase plays twice in the longer styles.
const INVITE_RING = [523.25, 659.25, 783.99];
// One note: its pitch, start, length and peak gain; `hold` is how much of
// the peak remains at 38% of its length; `partials` are [ratio, gain share,
// length share] overtones. `type` is the oscillator shape.
export function cueTones(kind, style = 'clear') {
  const notes = (...pitches) => pitches.map((f, i) => ({ f, t:i * .067, d:.125, g:.049 }));
  const base = {
    memberJoin: notes(440, 659.25), memberLeave: notes(659.25, 440),
    move: notes(493.88, 392, 587.33), lost: notes(440, 329.63, 220),
    restored: notes(329.63, 440, 659.25),
    press: [{f: 740, t: 0, d: .044, g: .024}],
    release: [{f: 494, t: 0, d: .048, g: .024}],
    live: notes(329.63, 493.88, 659.25), ended: notes(493.88, 392, 329.63),
    viewerJoin: notes(698.46, 880), viewerLeave: notes(880, 698.46),
    sent: notes(392, 523.25, 392), message: notes(587.33), mention: notes(587.33, 783.99),

    share: [{ f: 392, t: 0, d: .115, g: .052 }, { f: 587.33, t: .06, d: .13, g: .046 }],
    stop: [{ f: 587.33, t: 0, d: .095, g: .04 }, { f: 392, t: .055, d: .12, g: .047 }],
    invite: [{ f: 523.25, t: 0, d: .14, g: .052 }, { f: 783.99, t: .075, d: .15, g: .042 }],
    copy: [{ f: 659.25, t: 0, d: .077, g: .034 }],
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
  if (!base) return null;
  if (style === 'classic' || !Object.hasOwn(cueStyles, style)) return base;
  const edge = kind === 'press' || kind === 'release';
  const bell = style === 'bell';
  let tones = base;
  if (kind === 'invite') {
    const phrase = INVITE_RING.map((f, i) => ({ f, t: i * .1, d: .16, g: .05 }));
    tones = [...phrase, ...phrase.map((n) => ({ ...n, t: n.t + .62 }))];
  }
  return tones.map((n) => edge
    ? { ...n, d: n.d * 1.4, g: Math.min(.05, n.g * 1.6) }
    : bell
      ? { ...n, t: n.t * 1.7, d: Math.max(.5, n.d * 3.4), g: Math.min(.1, n.g * 1.6), hold: .35,
        partials: [[2.76, .32, .45], [5.4, .1, .22]] }
      : { ...n, t: n.t * 1.5, d: Math.max(.24, n.d * 2), g: Math.min(.11, n.g * 1.7), type: 'triangle', hold: .7,
        partials: [[2, .22, .8]] });
}

// Firefox, Safari and the Mac app route only an audio element, not an audio
// context: there a sound for a chosen output goes through one. It plays only
// while the sound does.
let chimeOut = null;
async function chimeDestination(outputId, seconds) {
  if (!outputId || chimeCtx.setSinkId || !globalThis.HTMLMediaElement?.prototype.setSinkId) return chimeCtx.destination;
  try {
    if (chimeOut?.ctx !== chimeCtx) {
      const node = chimeCtx.createMediaStreamDestination(), audio = new Audio();
      audio.srcObject = node.stream;
      chimeOut = { ctx: chimeCtx, node, audio, id: '' };
    }
    const { audio, node } = chimeOut;
    if (chimeOut.id !== outputId) { await audio.setSinkId(outputId); chimeOut.id = outputId; }
    if (audio.paused) await audio.play();
    clearTimeout(chimeOut.timer);
    chimeOut.timer = setTimeout(() => audio.pause(), seconds * 1000 + 500);
    return node;
  } catch { return chimeCtx.destination; }
}

// `outputId`: the speaker the call uses (an empty one is the default).
let cueGeneration = 0;
export async function playChime(kind, enabled = true, outputId = '', volume = 100, style = 'clear') {
  if (!enabled || !Number.isFinite(volume) || volume <= 0) return;
  const Ctx = globalThis.AudioContext || globalThis.webkitAudioContext;
  if (!Ctx) return;
  try {
    if (!chimeCtx || chimeCtx.state === 'closed') { chimeCtx = new Ctx(); chimeSink = ''; }
    if (chimeCtx.setSinkId && chimeSink !== outputId) {
      chimeSink = outputId;
      // A device that is gone leaves the chime on the default one.
      chimeCtx.setSinkId(outputId).catch(() => { chimeSink = ''; });
    }
    const generation = ++cueGeneration;
    if (chimeCtx.state === 'suspended') {
      // Autoplay may keep resume pending until a much later user gesture.
      const requested = performance.now();
      await chimeCtx.resume();
      if (generation !== cueGeneration || performance.now() - requested > 250) return;
    }
    const tones = cueTones(kind, style);
    if (!tones) return;
    const out = await chimeDestination(outputId, Math.max(...tones.map((n) => n.t + n.d)));
    const now = chimeCtx.currentTime;
    const level = Math.min(1, volume / 100);
    // One oscillator per note, and one per overtone. Overtones set their
    // pitch as a value: only a note's own pitch is scheduled.
    const voice = (f, t, d, g, hold, type, scheduled) => {
      const osc = chimeCtx.createOscillator();
      const gain = chimeCtx.createGain();
      osc.type = type;
      if (scheduled) osc.frequency.setValueAtTime(f, now + t);
      else osc.frequency.value = f;
      gain.gain.setValueAtTime(0.0001, now + t);
      gain.gain.linearRampToValueAtTime(g, now + t + 0.008);
      gain.gain.exponentialRampToValueAtTime(g * hold, now + t + d * .38);
      gain.gain.exponentialRampToValueAtTime(0.0001, now + t + d);
      osc.connect(gain).connect(out);
      osc.start(now + t);
      osc.stop(now + t + d + 0.02);
    };
    for (const tone of tones) {
      const g = tone.g * level, hold = tone.hold ?? .62;
      voice(tone.f, tone.t, tone.d, g, hold, tone.type || 'sine', true);
      for (const [ratio, share, length] of tone.partials || [])
        voice(tone.f * ratio, tone.t, tone.d * length, g * share, hold, 'sine', false);
    }
  } catch {}
}

// --- Standard Emoji Catalog & Shortcodes ---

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
      // A deleted or replaced emoji lets go of its bytes. The rest are read
      // when a message, reaction or the picker first draws them (ensureUrl),
      // not all at once at sign-in.
      const kept = new Set(this.list.map((e) => e.hash));
      for (const [hash, url] of this.urls) {
        if (kept.has(hash)) continue;
        URL.revokeObjectURL(url);
        this.urls.delete(hash);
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
        // Disposed (signed out) while it downloaded: nobody wants it.
        if (this.store?.closed || this.disposed) return '';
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
    this.disposed = true;
    for (const url of this.urls.values()) URL.revokeObjectURL(url);
    this.urls.clear();
    this.loading.clear();
    this.list = [];
    this.byName.clear();
  }
}

// --- Rich Message Body Renderer ---
// Markdown comes from chat.mjs (parsed to blocks, rendered as DOM nodes; no
// user text ever goes through innerHTML). Link previews follow the text.
const IMAGE_URL_RE = /\.(gif|webp|png|jpe?g)(\?[^#\s]*)?(#.*)?$/i;
const YOUTUBE_RE = /^https:\/\/(?:www\.|m\.)?(?:youtube\.com\/watch\?[^\s]*v=([A-Za-z0-9_-]{11})|youtu\.be\/([A-Za-z0-9_-]{11}))/i;

/**
 * A message body as a fragment: markdown blocks, then up to three previews
 * (images, GIFs, YouTube). `names` are the display names @ can mention;
 * `hasMention` is true when the body mentions `myName` outside code. `links`
 * are the links outside spoilers, the only ones anything may index.
 * `revealed` ({ has(g), add(g) }) remembers which spoilers were revealed.
 */
export function renderRichBody(text, { emojiCache, myName, names = [], onFavoriteGif, onPreviewImage, onCopy, icon, revealed = null, previewsEnabled = true } = {}) {
  const fragment = document.createDocumentFragment();
  const blocks = parseMarkdown(text, { names: myName && !names.includes(myName) ? [...names, myName] : names });
  const me = (myName || '').toLowerCase();
  const emoji = (code) => {
    const custom = emojiCache?.byName.get(code.toLowerCase());
    if (custom) {
      const img = document.createElement('img');
      img.className = 'custom-emoji';
      img.alt = img.title = `:${custom.name}:`;
      const cachedUrl = emojiCache.urls.get(custom.hash);
      if (cachedUrl) img.src = cachedUrl;
      else emojiCache.ensureUrl(custom).then((u) => { if (u) img.src = u; }).catch(() => {});
      return img;
    }
    const glyph = SHORTCODE_TO_UNICODE.get(code.toLowerCase());
    return glyph ? document.createTextNode(glyph) : null;
  };

  const previews = [];
  const seen = new Set();
  const shown = visibleLinks(blocks);
  for (const url of previewsEnabled ? shown : []) {
    if (previews.length >= 3 || seen.has(url) || !url.startsWith('https://')) continue;
    seen.add(url);
    if (IMAGE_URL_RE.test(new URL(url).pathname)) previews.push(imagePreview(url, { onFavoriteGif, onPreviewImage }));
    else {
      const yt = YOUTUBE_RE.exec(url);
      if (yt) previews.push(youtubeCard(url, yt[1] || yt[2]));
    }
  }
  // A message that is only one image URL shows just the image.
  const trimmed = text.trim();
  const pureImage = previews.length === 1 && seen.has(trimmed) && IMAGE_URL_RE.test(trimmed);
  const body = () => renderBlocks(blocks, { emoji, isMe: (n) => !!me && n.toLowerCase() === me, onCopy, icon, revealed });
  if (trimmed && !pureImage) fragment.append(body());
  // An image that fails to load falls back to its link, so a message
  // that was only the image never ends up empty.
  else if (pureImage) previews[0].fallback = body;
  for (const prev of previews) fragment.append(prev);
  return { fragment, hasMention: mentions(blocks, myName, revealed), links: shown };
}

function imagePreview(url, { onFavoriteGif, onPreviewImage }) {
  const wrap = document.createElement('div');
  wrap.className = 'inline-media-wrap';
  const img = document.createElement('img');
  img.alt = 'Embedded media';
  img.loading = 'lazy';
  img.referrerPolicy = 'no-referrer';
  img.src = url;
  img.className = 'inline-media-preview' + (onPreviewImage ? ' is-zoomable' : '');
  img.onerror = () => (wrap.fallback ? wrap.replaceWith(wrap.fallback()) : wrap.remove());
  if (onPreviewImage) {
    const title = url.split('/').pop()?.split('?')[0] || 'Image';
    img.tabIndex = 0;
    img.setAttribute('role', 'button');
    img.setAttribute('aria-label', 'View ' + title + ' full size');
    img.setAttribute('aria-haspopup', 'dialog');
    img.setAttribute('aria-expanded', 'false');
    img.dataset.ctl = 'image:' + url;
    const open = () => onPreviewImage({ src: url, title, downloadUrl: url, external: true });
    img.onclick = open;
    img.onkeydown = (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); open(); } };
  }
  wrap.append(img);
  if (/\.gif(\?|$)/i.test(url) && onFavoriteGif) {
    const fav = document.createElement('button');
    fav.type = 'button';
    fav.className = 'gif-fav-btn';
    fav.textContent = '★ Save GIF';
    fav.onclick = () => {
      onFavoriteGif(url);
      fav.textContent = '★ Saved';
      fav.disabled = true;
    };
    wrap.append(fav);
  }
  return wrap;
}

function youtubeCard(url, vid) {
  const card = document.createElement('a');
  card.href = url;
  card.target = '_blank';
  card.rel = 'noopener noreferrer nofollow';
  card.className = 'link-embed-card';
  const thumb = document.createElement('img');
  thumb.alt = 'YouTube preview';
  thumb.loading = 'lazy';
  thumb.referrerPolicy = 'no-referrer';
  thumb.src = `https://i.ytimg.com/vi/${vid}/hqdefault.jpg`;
  thumb.onerror = () => thumb.remove();
  const meta = document.createElement('div');
  meta.className = 'link-embed-meta';
  const title = document.createElement('strong');
  title.textContent = 'YouTube Video';
  const sub = document.createElement('small');
  sub.textContent = url;
  meta.append(title, sub);
  card.append(thumb, meta);
  return card;
}

// --- GIF Favorites ---
// Saved per profile (server and membership: the offline store's profile
// id), like downloads: once saved they no longer follow the message they
// came from. Signed out there are none. Favorites saved before they were
// per profile (one list for the browser) move to the first profile that
// loads, and the shared list is removed.
let favoritesKey = null;
const readFavorites = (key) => {
  try {
    const arr = JSON.parse(localStorage.getItem(key));
    if (Array.isArray(arr)) return arr.filter((x) => x && typeof x.url === 'string');
  } catch {}
  return [];
};
// True once stored (a full quota refuses the write).
const writeFavorites = (list) => {
  if (!favoritesKey) return false;
  try {
    localStorage.setItem(favoritesKey, JSON.stringify(list));
    return true;
  } catch {
    return false;
  }
};
export function scopeFavorites(profile) {
  favoritesKey = profile ? GIF_FAVORITES_KEY + ':' + profile : null;
  if (!favoritesKey) return;
  try {
    if (localStorage.getItem(GIF_FAVORITES_KEY) == null) return;
    const own = readFavorites(favoritesKey);
    const moved = readFavorites(GIF_FAVORITES_KEY).filter((x) => !own.some((o) => o.url === x.url));
    // The shared list goes only once the profile's copy is stored; a failed
    // write leaves it for the next load.
    if (writeFavorites([...own, ...moved].slice(0, 80))) localStorage.removeItem(GIF_FAVORITES_KEY);
  } catch {}
}

export function loadFavoriteGifs() {
  return favoritesKey ? readFavorites(favoritesKey) : [];
}

export function saveFavoriteGif(url, label = '') {
  const clean = String(url || '').trim();
  if (!favoritesKey || !/^https:\/\/.+/.test(clean)) return loadFavoriteGifs();
  const list = loadFavoriteGifs();
  if (!list.some((x) => x.url === clean)) {
    const inferred = label.trim() || clean.split('/').pop()?.split('?')[0]?.replace(/\.gif$/i, '') || 'GIF';
    list.unshift({ url: clean, label: inferred.slice(0, 48) });
    if (list.length > 80) list.length = 80;
    writeFavorites(list);
  }
  return list;
}

export function removeFavoriteGif(url) {
  const list = loadFavoriteGifs().filter((x) => x.url !== url);
  writeFavorites(list);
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

// Why this device cannot prepare a clip, or '' when it can.
export const clipUploadBlock = () => typeof globalThis.AudioEncoder === 'function' && typeof globalThis.AudioData === 'function' ? ''
  : isMacApp() ? 'Adding sounds needs macOS 26 or later on this Mac.'
    : 'This browser can’t add sounds. Use a current version of Chrome, Edge, Firefox or Safari on a computer.';

export async function encodeAudioFileToOpus(file, onProgress = () => {}) {
  if (clipUploadBlock()) throw Error(clipUploadBlock());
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

// Fetch, body parsing and the transport envelope can fail after a host write commits.
export function unconfirmedWrite(error) {
  return error instanceof TypeError || error instanceof SyntaxError || error.name === 'TimeoutError' ||
    /^(HTTP |invalid Noise response)/.test(error.message);
}
const pendingClipCommits = new WeakMap();
async function commitClip(file, pending) {
  try {
    const result = await pending.store.host('account', pending.command);
    pendingClipCommits.delete(file);
    return result;
  } catch (error) {
    if (unconfirmedWrite(error)) pendingClipCommits.set(file, pending);
    else pendingClipCommits.delete(file);
    throw error;
  }
}
export async function uploadSoundboardClip(store, file, name, emoji = '🔊', onProgress = () => {}) {
  const pending = pendingClipCommits.get(file);
  if (pending?.store === store && pending.name === name && pending.emoji === emoji) {
    const {clips} = await store.host('account', {op:'list_soundboard'});
    const saved = clips.find(clip => clip.clip_id === pending.command.clip_id);
    if (!saved) return commitClip(file, pending);
    pendingClipCommits.delete(file);
    return saved;
  }
  const encoded = await encodeAudioFileToOpus(file, onProgress);
  const encodedBytes = encoded.chunks.reduce((sum, b64) => sum + Math.floor(b64.length * 3 / 4), 0);
  if (encodedBytes > 4 * 1024 * 1024) throw Error('Encoded clip exceeds the 4 MB limit.');
  if (encoded.durationMs > 5 * 60 * 1000) throw Error('Clip exceeds the 5 minute limit.');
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
  const command = {
    op: 'commit_soundboard_upload',
    clip_id: begun.clip_id,
    frame_count: encoded.frameCount,
    duration_ms: encoded.durationMs,
  };
  return commitClip(file, {store, name, emoji, command});
}

export function formatDuration(ms) {
  const totalSec = Math.max(0, Math.round((ms || 0) / 1000));
  const m = Math.floor(totalSec / 60);
  const s = totalSec % 60;
  return m > 0 ? `${m}:${String(s).padStart(2, '0')}` : `${s}s`;
}
