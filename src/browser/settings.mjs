import { renderInviteManagement } from './invite-management.mjs';
import { canShareScreen, isMacApp, isMacBrowser, isMobileDevice, isWindowsApp, isWindowsBrowser, macDownloadURL, setMacNotifications } from './mac-settings.mjs';
import { icon } from './icons.mjs';
import { settingInfo } from './dom.mjs';
import { bluetoothHint } from './device-profiles.mjs';
import { createPrivateMicTester, playOutputTest, syncRangeFill, NoiseFloor } from './room-media.mjs';
import { searchSettings, settingsIndex, diagnosticId } from './settings-search.mjs';
import { PERM_INFO } from './management.mjs';
import { phonePush, supportsPhonePush } from './push.mjs';
import { label as shortcutLabel, hasVoiceHotkeys, watchMacKeys } from './shortcuts.mjs';
import { clipUploadBlock, cueGroups, cueStyleHelp, cueStyleOf, playChime, uploadSoundboardClip, formatDuration, unconfirmedWrite } from './extras.mjs';
import { mountKeybinds } from './keybinds.mjs';
import { mountHealth, initReachability } from './health.mjs';
import { safeHref } from './chat.mjs';
import { hasStreamingBridge } from './streaming.mjs';
const $ = (id) => document.getElementById(id);
const defaults = { voiceVolume: 100, gameVolume: 100, soundboardVolume: 100, chimes: true, interactionSounds: true, fps: 60, bitrate: 0, audio: true, streamReports: true, resolution: 2160, codec: 'auto', nativeGpu: true, hdr: false, nativePlayback: true };
const prefsKey = 'noise.web.media.v1';
// An older tab can rewrite the whole media preferences object on any
// volume change. Keep an explicit reporting choice independent of that blob.
const reportsKey = 'noise.web.stream-reports.v1';
// A save's message once the page has tried to refresh: the write succeeded
// either way, but a busy host may have delayed the refresh or answered only
// part of it (the roster or a room kept its last state).
function afterRefresh(message, outcome) {
  if (outcome === 'ok' || outcome === undefined) return message;
  if (outcome === 'partial') return message + ' Part of the page couldn’t refresh while the server is busy; it catches up shortly.';
  return message + ' Couldn’t refresh the page. It will update shortly.';
}
// W240. Routes persist across versions. A route can point to a permission-
// gated group inside a page, so resolving its page alone never grants access.
const PAGE_PERMS = {
  health: ['manage_server'], server: ['manage_channels'],
  members: ['manage_roles', 'kick_members', 'ban_members', 'move_members', 'mute_members', 'manage_invites'],
};
const PEOPLE_PERMS = { access: 'manage_roles', invites: 'manage_invites', bans: 'ban_members' };
const ROUTES = new Map([
  ['connection', ['profile', 'account-refresh']], ['stream', ['media', 'share-resolution']],
  ['developer', ['desktop', 'statusline-on']], ['diag', ['desktop', 'diag-copy']],
  ['install', ['desktop', 'install-title']], ['overview', ['health', 'server-name-input']],
  ['access', ['members', 'people-access']], ['invites', ['members', 'people-invites']],
  ['bans', ['members', 'people-bans']], ['sections', ['server', 'section-name']],
  ['soundboard', ['emojis', 'soundboard-card']],
  ['account', ['profile']], ['people', ['members']], ['channels', ['server']],
  ['notifications', ['notif']], ['app', ['desktop']], ['voice', ['media']],
]);
const pageFor = route => ROUTES.get(route)?.[0] ?? route;
const NOTIFY_KEY = 'noise.notify.desktop.v1';
const PHONE_OFFERED = 'noise.notify.phone.offered.v1';
// The Windows app's global mute and deafen keys, remembered so the next launch
// leaves them to the app's hook before getState answers (app.mjs desktopKeys).
export const DESKTOP_KEYS_STORE = 'noise.desktop.globalKeys.v1';
// A browser sends at most 30 Mbps, and 4K at up to 60 fps (screen-share.mjs):
// Settings offers it no more than that.
const nativeShares = () => isMacApp() || isWindowsApp();

// The Windows installer: this server's own copy when it serves one
// (`/download/manifest.json`, NOISE_DOWNLOADS_DIR), else the matching GitHub
// release. Looked up once per page.
export const WINDOWS_SETUP_RELEASE = 'https://github.com/jmpijll/noise/releases/download/v2.4.0-rc.1/Noise-Setup.exe';
let windowsSetup = null;
export function windowsDownload() {
  windowsSetup ??= fetch('/download/manifest.json', { cache: 'no-cache' })
    .then((r) => r.ok ? r.json() : null)
    .then((m) => {
      const f = m?.files?.find?.((x) => x?.kind === 'setup' && /^[A-Za-z0-9._-]+$/.test(x.name || ''));
      return f ? { href: '/download/' + f.name, version: String(m.version || ''), sha256: String(f.sha256 || ''), local: true } : null;
    })
    .catch(() => null)
    .then((d) => d ?? { href: WINDOWS_SETUP_RELEASE, version: '', sha256: '', local: false });
  return windowsSetup;
}
const QUALITY_HELP = {
  saver: 'Data saver: Opus 24 kbps.',
  high: 'High: Opus 64 kbps.',
  studio: 'Studio: Opus 128 kbps.',
};
// Server forms: which field holds the text a failed save keeps (a refusal
// reads "you can't change this"; see saveState).
const SAVE_FIELD = { 'move-form': 'manage-section', 'icon-form': 'manage-image', 'emoji-upload-form': 'emoji-upload-name', 'soundboard-upload-form': 'sb-upload-name',
  'profile-form': 'profile-name', 'section-form': 'section-name', 'channel-form': 'channel-create-name', 'topic-form': 'manage-topic', 'server-profile-form': 'server-name-input' };
const dB = (n) => (n < 0 ? '−' : '') + Math.abs(Math.round(n));
const pct = (db) => Math.max(0, Math.min(100, ((db + 60) / 60) * 100));

function loadPrefs() {
  let prefs;
  try { prefs = JSON.parse(localStorage.getItem(prefsKey)); } catch {}
  const result = { ...defaults };
  for (const key of ['voiceVolume', 'gameVolume']) {
    if (Number.isInteger(prefs?.[key]) && prefs[key] >= 0 && prefs[key] <= 100) result[key] = prefs[key];
  }
  if (Number.isInteger(prefs?.soundboardVolume) && prefs.soundboardVolume >= 0 && prefs.soundboardVolume <= 200) {
    result.soundboardVolume = prefs.soundboardVolume;
  }
  if (typeof prefs?.chimes === 'boolean') result.chimes = prefs.chimes;
  result.sounds = prefs?.sounds !== false;
  result.cueVolume = Number.isInteger(prefs?.cueVolume) && prefs.cueVolume >= 0 && prefs.cueVolume <= 100 ? prefs.cueVolume : 100;
  result.cueStyle = cueStyleOf(prefs);
  result.cueChoices = {};
  for (const group of Object.values(cueGroups)) for (const kind of Object.keys(group)) {
    const choice = prefs?.cueChoices?.[kind];
    result.cueChoices[kind] = typeof choice === 'boolean' ? choice : !['press', 'release'].includes(kind);
  }
  // Honour an existing choice to silence Noise when adding new cues.
  result.interactionSounds = typeof prefs?.interactionSounds === 'boolean' ? prefs.interactionSounds : result.chimes;
  if ([30, 60, 120].includes(prefs?.fps)) result.fps = prefs.fps;
  if ((nativeShares() ? [0, 5, 10, 25, 50, 100] : [0, 5, 10, 25]).includes(prefs?.bitrate)) result.bitrate = prefs.bitrate;
  if ([720, 1080, 1440, 2160].includes(prefs?.resolution)) result.resolution = prefs.resolution;
  if (['auto', 'av1', 'h265', 'h264', 'vp9', 'vp8'].includes(prefs?.codec)) result.codec = prefs.codec;
  if (typeof prefs?.nativePlayback === 'boolean') result.nativePlayback = prefs.nativePlayback;
  if (typeof prefs?.nativeGpu === 'boolean') result.nativeGpu = prefs.nativeGpu;
  if (typeof prefs?.hdr === 'boolean') result.hdr = prefs.hdr;
  try {
    const choice = localStorage.getItem(reportsKey);
    result.streamReports = choice == null ? prefs?.streamReports !== false : choice === 'on';
    if (choice == null && !result.streamReports) localStorage.setItem(reportsKey, 'off');
  } catch { result.streamReports = false; }
  if (typeof prefs?.audio === 'boolean') result.audio = prefs.audio;
  result.joinMode = ['mic','listen','setup'].includes(prefs?.joinMode) ? prefs.joinMode : 'mic';
  result.inputId = typeof prefs?.inputId === 'string' ? prefs.inputId : '';
  result.outputId = typeof prefs?.outputId === 'string' ? prefs.outputId : '';
  // Input mode is Voice activity or Push to talk. A stored "open mic"
  // becomes voice activity with the gate held open (threshold -60 dB).
  const legacyOpen = prefs?.transmit === 'open' && prefs?.sens === undefined;
  result.transmit = prefs?.transmit === 'ptt' ? 'ptt' : 'vad';
  result.sens = prefs?.sens === 'manual' || legacyOpen ? 'manual' : 'auto';
  result.threshold = Number.isInteger(prefs?.threshold) && prefs.threshold >= -60 && prefs.threshold <= 0 ? prefs.threshold : legacyOpen ? -60 : -40;
  result.ns = ['off', 'standard', 'strong'].includes(prefs?.ns) ? prefs.ns : 'standard';
  result.agc = prefs?.agc !== false;
  result.quality = ['saver', 'high', 'studio'].includes(prefs?.quality) ? prefs.quality : 'high';
  result.duck = [0, 20, 50].includes(prefs?.duck) ? prefs.duck : 0;
  // Lower stream audio while people talk (rc.8): Off unless chosen.
  result.streamDuck = [0, 40, 75].includes(prefs?.streamDuck) ? prefs.streamDuck : 0;
  result.micGain = Number.isInteger(prefs?.micGain) && prefs.micGain >= 0 && prefs.micGain <= 200 ? prefs.micGain : 100;
  result.echo = prefs?.echo === true;
  return result;
}

async function pictureBitmap(file) {
  if (!['image/png', 'image/jpeg', 'image/webp'].includes(file.type))
    throw Error('Choose a PNG, JPEG or WebP image.');
  if (file.size > 8 * 1024 * 1024) throw Error('Choose an image smaller than 8 MB.');
  return createImageBitmap(file).catch(() => { throw Error('This image couldn’t be read.'); });
}
// The centred square of a picture, scaled to size × size.
function squareCanvas(bitmap, size) {
  const canvas = document.createElement('canvas');
  canvas.width = canvas.height = size;
  const context = canvas.getContext('2d');
  const side = Math.min(bitmap.width, bitmap.height);
  context.imageSmoothingQuality = 'high';
  context.drawImage(bitmap, (bitmap.width - side) / 2, (bitmap.height - side) / 2, side, side, 0, 0, size, size);
  return canvas;
}
const rgba32 = (bitmap) => btoa(String.fromCharCode(...squareCanvas(bitmap, 32).getContext('2d').getImageData(0, 0, 32, 32).data));
async function blobBase64(blob) {
  const bytes = new Uint8Array(await blob.arrayBuffer());
  let binary = '';
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(binary);
}

// The host's 32 × 32 RGBA picture (channel icons, and avatars for hosts
// without full-size images).
export async function encodePicture(file) {
  if (!file) return undefined;
  const bitmap = await pictureBitmap(file);
  try { return rgba32(bitmap); } finally { bitmap.close(); }
}

// Check the canvas and every frame rectangle before even previewing a GIF.
// Skip palettes, extensions and compressed data by length (any may contain
// marker bytes). The host also fully decodes every frame before committing.
const AVATAR_IMAGE_MAX_BYTES = 256 * 1024;
function checkAvatarGif(bytes, stripMetadata = false) {
  const invalid = () => { throw Error('This GIF couldn’t be read.'); };
  if (bytes.length > AVATAR_IMAGE_MAX_BYTES) throw Error('Choose a GIF of 256 KiB or less.');
  if (!['GIF87a', 'GIF89a'].includes(String.fromCharCode(...bytes.subarray(0, 6)))) invalid();
  const word = i => bytes[i] | (bytes[i + 1] << 8);
  const palette = flags => flags & 0x80 ? 6 << (flags & 7) : 0;
  const side = word(6);
  if (side !== word(8) || side < 64 || side > 512) throw Error('Choose a square GIF between 64 and 512 pixels wide.');
  const limit = Math.min(100, Math.floor(4 * 1024 * 1024 / (side * side)));
  let frames = 0;
  let at = 13 + palette(bytes[10]);
  // Compact the upload buffer in place. Keep only the image, graphic
  // controls (timing, disposal, transparency) and standard loop controls.
  let written = at;
  while (at < bytes.length) {
    const start = at;
    const marker = bytes[at++];
    if (marker === 0x3b && at === bytes.length && frames) {
      if (!stripMetadata) return;
      bytes[written] = marker;
      return new Blob([bytes.subarray(0, written + 1)], { type: 'image/gif' });
    }
    if (marker === 0x21) {
      at++; // extension label
    } else if (marker === 0x2c) {
      if (++frames > limit) throw Error(`Choose a shorter GIF. At ${side} pixels, the limit is ${limit} frames.`);
      const width = word(at + 4), height = word(at + 6);
      if (!width || !height || word(at) + width > side || word(at + 2) + height > side) invalid();
      at += 9 + palette(bytes[at + 8]);
      const codeSize = bytes[at++];
      if (codeSize < 2 || codeSize > 8 || !bytes[at]) invalid();
    } else invalid();
    while (bytes[at]) at += 1 + bytes[at];
    at++;
    if (!stripMetadata) continue;
    const control = bytes[start + 1] === 0xf9 && at - start === 8 && bytes[start + 2] === 4;
    const loop = bytes[start + 1] === 0xff && at - start === 19 && bytes[start + 2] === 11
      && bytes[start + 14] === 3 && bytes[start + 15] === 1
      && ['NETSCAPE2.0', 'ANIMEXTS1.0'].includes(String.fromCharCode(...bytes.subarray(start + 3, start + 14)));
    if (marker === 0x2c || control || loop) {
      bytes.copyWithin(written, start, at);
      written += at - start;
    }
  }
  invalid();
}

// A still avatar: the centred square at 256 × 256 as WebP (PNG where the browser
// cannot write WebP) for the host's full-size avatar (square, 64–512 px, at
// most 256 KiB), plus the 32 × 32 RGBA older clients and hosts use.
// { rgba, image: { content_type, data_b64 } | null, url } (url: an object URL
// of the image for the preview; the caller revokes it). The picture is kept
// to 88 KiB so the whole request, in base64 with the RGBA, stays inside the
// 128 KiB a host takes (MAX_REQUEST in 2.0.0-rc.1); a 256 px WebP is far
// smaller, and a larger one steps down in quality, then in size.
export const AVATAR_SIZE = 256;
const AVATAR_MAX = 88 * 1024;
export async function encodeAvatar(file) {
  if (!file) return undefined;
  if (file.type === 'image/gif') {
    if (file.size > AVATAR_IMAGE_MAX_BYTES) throw Error('Choose a GIF of 256 KiB or less.');
    const gif = checkAvatarGif(new Uint8Array(await file.arrayBuffer()), true);
    // createImageBitmap captures the first frame for the legacy poster.
    const bitmap = await createImageBitmap(gif).catch(() => { throw Error('This GIF couldn’t be read.'); });
    try {
      const image = { content_type: gif.type, data_b64: await blobBase64(gif) };
      return { rgba: rgba32(bitmap), image, url: URL.createObjectURL(gif), animated: true };
    } finally { bitmap.close(); }
  }
  if (!['image/png', 'image/jpeg', 'image/webp'].includes(file.type))
    throw Error('Choose a PNG, JPEG, WebP or GIF image.');
  const bitmap = await pictureBitmap(file);
  try {
    const rgba = rgba32(bitmap);
    for (const size of [AVATAR_SIZE, 192, 128]) {
      const canvas = squareCanvas(bitmap, size);
      for (const [type, quality] of [['image/webp', 0.9], ['image/webp', 0.75], ['image/png']]) {
        const blob = await new Promise((resolve) => canvas.toBlob(resolve, type, quality));
        if (!blob || blob.type !== type || blob.size > AVATAR_MAX) continue;
        return { rgba, image: { content_type: type, data_b64: await blobBase64(blob) }, url: URL.createObjectURL(blob) };
      }
    }
    return { rgba, image: null, url: null };
  } finally { bitmap.close(); }
}

// set_profile with an avatar: the full-size image and the 32 × 32 RGBA
// together; a host without full-size avatars (2.0.0-rc.1 refuses the unknown
// field as invalid_request) or one that refuses the request's size gets the
// RGBA alone.
export async function saveProfile(send, fields, picture) {
  const patch = { ...fields };
  if (picture === '') patch.avatar_rgba = '';
  else if (typeof picture === 'string') patch.avatar_rgba = picture;
  else if (picture?.rgba) {
    patch.avatar_rgba = picture.rgba;
    if (picture.image) patch.avatar_image = picture.image;
  }
  try { return await send(patch); }
  catch (e) {
    const stillOnly = patch.avatar_image?.content_type === 'image/gif' && e?.message === 'invalid_input:avatar_image';
    if (!patch.avatar_image || (!stillOnly && !['invalid_request', 'request_too_large', 'HTTP 413'].includes(e?.message))) throw e;
    delete patch.avatar_image;
    return send(patch);
  }
}

// Server icon: a centred square, re-encoded small (WebP, else PNG) so it
// fits the host's 64 KiB limit and carries no metadata.
const SERVER_ICON_MAX = 64 * 1024;
async function encodeServerIcon(file) {
  if (!/^image\//.test(file.type || 'image/')) throw Error('Choose a PNG, JPEG or WebP image.');
  const bitmap = await createImageBitmap(file).catch(() => { throw Error('This image couldn’t be read.'); });
  try {
    for (const size of [128, 96, 64]) {
      const canvas = document.createElement('canvas');
      canvas.width = canvas.height = size;
      const context = canvas.getContext('2d');
      const side = Math.min(bitmap.width, bitmap.height);
      context.imageSmoothingQuality = 'high';
      context.drawImage(bitmap, (bitmap.width - side) / 2, (bitmap.height - side) / 2, side, side, 0, 0, size, size);
      for (const [type, quality] of [['image/webp', 0.9], ['image/webp', 0.7], ['image/png']]) {
        const blob = await new Promise((resolve) => canvas.toBlob(resolve, type, quality));
        if (!blob || blob.type !== type || blob.size > SERVER_ICON_MAX) continue;
        const bytes = new Uint8Array(await blob.arrayBuffer());
        let binary = '';
        for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
        return { content_type: type, data_b64: btoa(binary), url: URL.createObjectURL(blob) };
      }
    }
  } finally { bitmap.close(); }
  throw Error('This image is too large to use as a server icon.');
}

// A full-size avatar from the host ({content_type, data_b64}) as an object
// URL, or null when it is not a picture this client draws.
export function imageUrl(image) {
  if (!image || !['image/png', 'image/jpeg', 'image/webp', 'image/gif'].includes(image.content_type) || typeof image.data_b64 !== 'string') return null;
  if (image.data_b64.length > Math.ceil(AVATAR_IMAGE_MAX_BYTES / 3) * 4) return null;
  try {
    const bytes = Uint8Array.from(atob(image.data_b64), (c) => c.charCodeAt(0));
    if (image.content_type === 'image/gif') checkAvatarGif(bytes);
    return bytes.length ? URL.createObjectURL(new Blob([bytes], { type: image.content_type })) : null;
  } catch { return null; }
}

// CSS cannot stop an animated GIF. Swap the actual image for its poster,
// and keep only weak references so discarded badges need no cleanup.
const gifAvatars = new WeakMap();
let reducedMotion;
function updateGifAvatars() {
  for (const child of document.querySelectorAll('[data-gif-avatar]')) {
    const picture = gifAvatars.get(child);
    if (picture && child.parentElement) showImage(child.parentElement, picture.url, picture.rgba, true);
  }
}
function avatarMotionOff() {
  if (!reducedMotion) {
    reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)');
    reducedMotion.addEventListener('change', updateGifAvatars);
    window.addEventListener('noise-motion-change', updateGifAvatars);
  }
  return reducedMotion.matches || document.documentElement.dataset.motion === 'off';
}

// The picture as an <img>: the browser draws it at the device's pixel ratio.
// If it cannot load, the 32 × 32 version (when given) stands in.
export function showImage(node, url, rgba, animated = false) {
  if (animated && avatarMotionOff()) {
    if (!rgba) return;
    paint(node, rgba);
  } else {
    const img = document.createElement('img');
    img.alt = '';
    img.className = 'avatar-image';
    img.decoding = 'async';
    img.draggable = false;
    if (animated) img.loading = 'lazy';
    img.onerror = () => { if (rgba && img.parentElement === node) paint(node, rgba); };
    img.src = url;
    node.replaceChildren(img);
  }
  if (animated && node.firstElementChild) {
    node.firstElementChild.dataset.gifAvatar = '';
    gifAvatars.set(node.firstElementChild, { url, rgba });
  }
}

export function paint(node, rgba) {
  const bytes = Uint8ClampedArray.from(atob(rgba), (c) => c.charCodeAt(0));
  if (bytes.length !== 4096) return;
  const canvas = document.createElement('canvas');
  canvas.width = canvas.height = 32;
  canvas.getContext('2d').putImageData(new ImageData(bytes, 32, 32), 0, 0);
  node.replaceChildren(canvas);
}

export class Settings {
  constructor(store, me, sync, media) {
    this.store = store;
    this.me = me;
    this.sync = sync;
    this.sections = [];
    this.channels = [];
    this.pictures = new Map();
    this.prefs = loadPrefs();
    this.life = new AbortController();
    this.life.signal.addEventListener('abort', () => {
      for (const key of [...this.pictures.keys()]) this.dropPicture(key);
      this.pickAvatar(undefined);
    });
    this.opener = null;
    const on = (id, event, fn) => $(id).addEventListener(event, fn, { signal: this.life.signal });
    this.refreshScope();
    on('open-settings', 'click', () => this.open(null, $('open-settings')));
    on('settings-back', 'click', () => this.showPageList());
    on('settings-close', 'click', () => { this.keybinds?.cancelCapture(); $('settings-editor').close(); });
    on('settings-editor', 'close', () => {
      if ($('settings-editor').open) return;
      this.keybinds?.cancelCapture();
      $('profile-image').value = '';
      $('channel-image').value = '';
      $('manage-image').value = '';
      this.createIcon = undefined;
      this.createIconName = '';
      this.pictureVersion++;
      this.serverIconVersion++;
      this.createIconVersion++;
      this.micTester?.stop();
      this.stopMeter();
      this.clearSearch();
      clearTimeout(this.toastTimer);
      $('settings-toast').hidden = true;
      $('settings-undo').onclick = null;
      this.closeHealth();
      const opener = this.opener;
      this.opener = null;
      if (opener?.isConnected) opener.focus({ preventScroll: true });
    });
    for (const link of document.querySelectorAll('#settings-editor button[data-page]'))
      link.addEventListener('click', () => this.page(link.dataset.page), { signal: this.life.signal });
    this.pictureVersion = 0;
    // Each server-icon pick or Remove is a new edit; an encode still running
    // for an older one is dropped, so it cannot overwrite a later Remove.
    this.serverIconVersion = 0;
    this.createIconVersion = 0;
    this.createIcon = undefined;
    this.createIconName = '';
    this.avatarName = '';
    this.roleRequest = 0;
    this.bindServerProfile(on);
    on('profile-choose', 'click', () => $('profile-image').click());
    on('profile-image', 'change', async () => {
      const version = ++this.pictureVersion;
      const file = $('profile-image').files[0];
      if (!file) return;
      this.pickAvatar(undefined);
      this.avatarName = '';
      try {
        const picture = await encodeAvatar(file);
        if (this.pictureVersion !== version || this.life.signal.aborted) { if (picture?.url) URL.revokeObjectURL(picture.url); return; }
        this.pickAvatar(picture);
        this.avatarName = file.name || 'image';
        this.preview();
      } catch (e) {
        if (this.pictureVersion !== version || this.life.signal.aborted) return;
        $('profile-image').value = '';
        this.preview(e.message);
      }
    });
    on('profile-default', 'click', () => {
      this.pictureVersion++;
      $('profile-image').value = '';
      this.pickAvatar('');
      this.avatarName = '';
      this.preview();
    });
    on('profile-name', 'input', () => this.preview());
    on('profile-bio', 'input', () => this.preview());
    on('channel-choose', 'click', () => $('channel-image').click());
    on('channel-kind', 'change', () => this.createChannelPreview());
    on('channel-image', 'change', async () => {
      const version = ++this.createIconVersion;
      const file = $('channel-image').files[0];
      if (!file) return;
      this.createIcon = undefined;
      this.createIconName = '';
      try {
        const rgba = await encodePicture(file);
        if (this.createIconVersion !== version || this.life.signal.aborted) return;
        this.createIcon = rgba;
        this.createIconName = file.name || 'image';
        this.createChannelPreview();
      } catch (e) {
        if (this.createIconVersion !== version || this.life.signal.aborted) return;
        $('channel-image').value = '';
        this.createChannelPreview(e.message);
      }
    });
    on('channel-image-default', 'click', () => {
      this.createIconVersion++;
      $('channel-image').value = '';
      this.createIcon = undefined;
      this.createIconName = '';
      this.createChannelPreview();
    });
    const api = (op, fields) => store.host('account', { op, ...fields });
    const pendingCreates = new Map();
    const creating = new Map();
    const unconfirmed = () => Object.assign(Error('No confirmation from the server. Retry checks for the item.'), {name:'UnconfirmedCreate'});
    // After an unconfirmed create, the host can still commit it for a bounded
    // time: body read (web.rs BODY_TIMEOUT, 10 s) plus the writer queue
    // (product.rs DB_BUSY_WAIT, 3 s). Until then Retry only reads the list.
    // Once the window has passed, a missing row means the write never landed,
    // and Retry sends it again.
    const CREATE_SETTLE_MS = 15000;
    const attempt = async (op, fields, list, collection, id, key) => {
      const read = async () => (await api(list, {}))[collection];
      const before = pendingCreates.get(key);
      if (before) {
        const matches = (await read()).filter(row => !before.known.has(row[id]) && row.name === fields.name &&
          (op !== 'create_channel' || (row.kind === fields.kind && row.private === fields.private && row.section_id === fields.section_id)));
        if (matches.length > 1) throw Error('More than one matching item appeared. Check the list before creating another.');
        if (matches.length) { pendingCreates.delete(key); return matches[0]; }
        if (Date.now() - before.settled < CREATE_SETTLE_MS) throw unconfirmed();
        pendingCreates.delete(key);
      }
      const known = new Set((await read()).map(row => row[id]));
      try {
        const row = await api(op, fields);
        pendingCreates.delete(key);
        return row;
      } catch (error) {
        if (unconfirmedWrite(error)) {
          pendingCreates.set(key, {known, settled: Date.now()});
          throw unconfirmed();
        }
        pendingCreates.delete(key);
        throw error;
      }
    };
    // One attempt per item at a time, so two quick Retries never both write.
    const create = (op, fields, list, collection, id) => {
      const key = JSON.stringify([op, fields]);
      if (creating.has(key)) return creating.get(key);
      const run = attempt(op, fields, list, collection, id, key).finally(() => creating.delete(key));
      creating.set(key, run);
      return run;
    };
    const save = (id, write, message) => {
      on(id, 'submit', event => {
        event.preventDefault();
        this.saveField($(id), write, message);
      });
    };
    save('profile-form', async () => {
      const name = $('profile-name').value.trim();
      if (!name) throw Error('Enter a nickname.');
      const bio = $('profile-bio').value.trim();
      const file = $('profile-image').files[0];
      const picture = this.avatar !== undefined ? this.avatar : file ? await encodeAvatar(file) : undefined;
      const patch = { display_name: name };
      if (bio !== (this.me.bio || '')) patch.bio = bio;
      try {
        const saved = await saveProfile((fields) => api('set_profile', fields), patch, picture);
        this.savedPosterHash = picture?.animated && !saved?.avatar_image ? saved?.avatar_hash : null;
      } finally {
        // Saving during a pending preview may create a separate object URL.
        if (picture?.url && picture !== this.avatar) URL.revokeObjectURL(picture.url);
      }
      return () => this.profileFields();
    }, 'Profile saved.');
    save('section-form', async () => {
      const row = await create('create_section', { name: $('section-name').value.trim() }, 'list_channels', 'sections', 'section_id');
      return () => { $('section-name').value = ''; $('channel-section').value = row.section_id; };
    }, 'Section created.');
    save('channel-form', async () => {
      const file = $('channel-image').files[0];
      const icon = file ? await encodePicture(file) : this.createIcon;
      const row = await create('create_channel', {
        name: $('channel-create-name').value.trim(), kind: $('channel-kind').value,
        private: $('channel-private').checked, section_id: Number($('channel-section').value) || null,
        ...(icon && { icon_rgba: icon }),
      }, 'list_channels', 'channels', 'channel_id');
      return () => {
        this.createIconVersion++;
        this.createIcon = undefined;
        this.createIconName = '';
        $('channel-form').reset();
        this.createChannelPreview();
        $('manage-channel').value = row.channel_id;
        this.manageFields();
      };
    }, 'Channel created.');
    on('manage-channel', 'change', () => {
      this.topicDirty = false;
      this.moveDraft = null;
      this.iconDraft = null;
      $('manage-image').value = '';
      for (const id of ['move-form', 'topic-form', 'icon-form']) this.saveState($(id), 'clear');
      this.manageFields();
    });
    // Edits made while a save is pending bump the revision, so the save
    // clears only the text it sent and a newer draft survives.
    // Channel topic: the typed text stays until a save succeeds, through
    // refreshes and a refused save alike.
    this.topicRev = 0;
    on('manage-topic', 'input', () => { this.topicDirty = true; this.topicRev++; });
    save('topic-form', async () => {
      const channelId = Number($('manage-channel').value);
      if (!this.channels.some((c) => c.channel_id === channelId)) throw Error('Choose a channel.');
      const rev = this.topicRev;
      await api('set_channel_topic', { channel_id: channelId, topic: $('manage-topic').value.trim() });
      return () => {
        if (this.topicRev !== rev) return;
        this.topicDirty = false;
        this.manageFields();
      };
    }, 'Topic saved.');
    on('manage-section', 'change', () => {
      this.moveDraft = $('manage-section').value;
      $('move-form').requestSubmit();
    });
    save('move-form', async () => {
      const section = $('manage-section').value;
      await api('set_channel_section', { channel_id: Number($('manage-channel').value), section_id: Number(section) || null });
      this.moveDraft = null;
    }, 'Channel moved. Existing channel access was kept.');
    on('manage-choose', 'click', () => $('manage-image').click());
    on('manage-image', 'change', () => {
      this.iconDraft = $('manage-image').files[0];
      if (this.iconDraft) this.setPickerState('manage-image-state', this.iconDraft.name);
      if (this.iconDraft) $('icon-form').requestSubmit();
    });
    on('channel-default', 'click', () => {
      this.iconDraft = 'default';
      $('icon-form').requestSubmit();
    });
    save('icon-form', async () => {
      const file = this.iconDraft;
      if (!file) throw Error('Choose an icon.');
      const channelId = Number($('manage-channel').value);
      const rgba = file === 'default' ? '' : await encodePicture(file);
      if (this.life.signal.aborted) return;
      await api('set_channel_icon', { channel_id: channelId, rgba });
      this.iconDraft = null;
      $('manage-image').value = '';
    }, () => this.iconDraft === 'default' ? 'Default icon restored.' : 'Channel icon saved.');
    // Channel permissions from the Channels page (rc.4; management.mjs).
    on('manage-permissions', 'click', (e) => {
      const id = Number($('manage-channel').value);
      if (id) this.management?.openOverrides({ kind: 'channel', id, opener: e.currentTarget });
    });
    this.media = media;
    media.preferences = this.prefs;
    this.initDesktop();
    // Server health (health.mjs): a member's Windows app answers the owner's
    // reachability requests; nothing happens in a browser.
    initReachability({ store, signal: this.life.signal });
    media.outputId = this.prefs.outputId;
    this.bindVoice(on, media);
    this.bindPrefs(on, media);
    media.openVoiceSettings = output => {
      this.open('media');
      $(output ? 'audio-output' : 'prefs-input').focus();
    };
    on('settings-editor', 'close', () => media.placeDeviceNotices?.());
    this.life.signal.addEventListener('abort', () => { media.openVoiceSettings = null; }, { once: true });
    media.initDeviceProfiles?.();
    this.bindProfiles(on, media);
    this.bindSettingHelp();
    this.bindFolds();
    this.bindChrome(on);
    // design: field. A file is chosen with the shared button; its name shows beside it.
    for (const button of document.querySelectorAll('#settings-editor [data-pick]')) {
      const input = $(button.dataset.pick);
      const show = () => { $(button.getAttribute('aria-describedby')).textContent = input.files[0]?.name || ''; };
      button.addEventListener('click', () => input.click(), { signal: this.life.signal });
      input.addEventListener('change', show, { signal: this.life.signal });
      input.form.addEventListener('reset', () => setTimeout(show), { signal: this.life.signal });
    }
    save('emoji-upload-form', async () => {
      const name = $('emoji-upload-name').value.trim();
      const file = $('emoji-upload-file').files[0];
      if (!file) throw Error('Choose an image first.');
      if (file.size > 128 * 1024) throw Error('Emoji file must be 128 KB or smaller.');
      const bytes = new Uint8Array(await file.arrayBuffer());
      let data = '';
      for (let i = 0; i < bytes.length; i += 0x8000) data += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
      await create('create_emoji', { name, content_type: file.type || 'image/png', data_b64: btoa(data) }, 'list_emojis', 'emojis', 'emoji_id');
      return async () => {
        $('emoji-upload-form').reset();
        await this.onExtrasChanged?.();
        await this.renderEmojiManager();
      };
    }, 'Emoji added.');
    save('soundboard-upload-form', async () => {
      const name = $('sb-upload-name').value.trim();
      const emoji = $('sb-upload-emoji').value.trim() || '🔊';
      const file = $('sb-upload-file').files[0];
      if (!file) throw Error('Choose an audio file first.');
      await uploadSoundboardClip(this.store, file, name, emoji, msg => this.note(msg));
      return async () => {
        $('soundboard-upload-form').reset();
        await this.onExtrasChanged?.();
        await this.renderSoundboardManager();
      };
    }, 'Soundboard clip uploaded.');
    save('change-password-form', async () => {
      const current = $('pw-current').value;
      const next = $('pw-new').value;
      const confirm = $('pw-confirm').value;
      if (next.length < 8) throw Error('New password must be at least 8 characters.');
      if (next !== confirm) throw Error('New passwords do not match.');
      await api('change_password', { current_password: current, new_password: next });
      return () => {
        $('change-password-form').reset();
        this.readPhone?.();
      };
    }, 'Password changed. Other devices were signed out; your recovery code didn’t change.', { sync: false });
  }

  async saveField(form, write, message, { draft, retry, sync = true, receipt = form } = {}) {
    if (form.getAttribute('aria-busy') === 'true') return;
    const controls = [...form.querySelectorAll('input, button, select, textarea')];
    const locked = controls.filter(control => !control.disabled);
    const success = typeof message === 'function' ? message() : message;
    if (receipt !== form) this.saveState(receipt, 'clear');
    form.setAttribute('aria-busy', 'true');
    this.syncManagePickerButtons();
    for (const control of locked) control.disabled = true;
    this.saveState(form, 'saving');
    this.note('Saving…');
    try {
      let refresh;
      try {
        refresh = await write();
      } catch (error) {
        if (!this.life.signal.aborted) {
          this.note(error.message.replaceAll('_', ' '));
          this.saveState(form, 'failed', error, { draft, retry });
        }
        return;
      }
      if (this.life.signal.aborted) return;
      let text = success;
      try {
        if (sync) {
          const outcome = await this.sync();
          if (this.life.signal.aborted) return;
          this.options();
          text = afterRefresh(success, outcome);
        }
        await refresh?.();
      } catch (error) {
        text = success + ' Couldn’t refresh: ' + error.message.replaceAll('_', ' ') + '.';
      }
      if (!this.life.signal.aborted) {
        this.note(text);
        // "Profile saved." needs no "Saved." in front of it.
        this.saveState(receipt, 'saved', /\bsaved\b/i.test(text) ? text : 'Saved. ' + text);
      }
    } finally {
      form.removeAttribute('aria-busy');
      for (const control of locked) control.disabled = false;
      if (form.id === 'profile-form') this.preview();
      if (form.id === 'channel-form') this.createChannelPreview();
      this.syncManagePickerButtons();
    }
  }

  update(channels, sections, members) {
    this.channels = channels;
    this.sections = sections;
    this.members = members;
    const own = members.find((m) => m.member_id === this.me.member_id);
    const avatarChanged = !!own && own.avatar_hash !== this.me.avatar_hash;
    if (own) Object.assign(this.me, own);
    this.refreshScope();
    this.renderMembers();
    $('user-name').textContent = this.me.display_name;
    $('my-avatar').replaceChildren(this.badge('member', this.me));
    // A later refresh may be the first to see a saved avatar (the save's own
    // sync can hit server_busy), so keep the profile picker in step.
    if (avatarChanged) this.preview();
  }

  picture(kind, id, hash) {
    const member = kind === 'member';
    // Fetched once per picture (kind, id, hash): the host's full-size
    // avatar when it has one (its `image`), else the 32 × 32 RGBA. A new
    // hash for the same member or channel releases the old picture.
    const key = [kind, id, hash].join('/');
    if (!this.pictures.has(key)) {
      const prefix = kind + '/' + id + '/';
      for (const old of [...this.pictures.keys()]) if (old.startsWith(prefix)) this.dropPicture(old);
      if (this.pictures.size >= 256) this.dropPicture(this.pictures.keys().next().value);
      const fetchPicture = this.store.host('account', member
        ? { op: 'get_member_avatar', member_id: id }
        : { op: 'get_channel_icon', channel_id: id })
        .then((r) => {
          if (r?.hash !== hash) return null;
          const url = member ? imageUrl(r.image) : null;
          if (!url && !r.rgba) return null;
          if (url && this.pictures.get(key) !== fetchPicture) { URL.revokeObjectURL(url); return null; }
          return { rgba: r.rgba || null, url, animated: r.image?.content_type === 'image/gif' };
        })
        .catch(() => { if (this.pictures.get(key) === fetchPicture) this.pictures.delete(key); return null; });
      this.pictures.set(key, fetchPicture);
    }
    return this.pictures.get(key);
  }

  // Reuse the same avatar cache and default portrait crop as the voice dock.
  async overlayAvatar(id, hash) {
    if (hash) {
      const picture = await this.picture('member', id, hash);
      if (picture?.rgba) return picture.rgba;
      if (picture?.url) {
        const image = new Image();
        image.src = picture.url;
        await image.decode();
        return rgba32(image);
      }
    }
    const sheet = this.overlayPortraits ||= new Image();
    if (!sheet.src) sheet.src = new URL('portraits.svg', import.meta.url).href;
    await sheet.decode();
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 32;
    const ctx = canvas.getContext('2d');
    ctx.drawImage(sheet, ((id - 1) % 4) * 64, 0, 64, 64, 0, 0, 32, 32);
    return btoa(String.fromCharCode(...ctx.getImageData(0, 0, 32, 32).data));
  }

  badge(kind, row, name = row?.display_name || 'Member') {
    const member = kind === 'member';
    const node = document.createElement('span');
    node.className = member ? 'avatar' : 'channel-icon';
    node.setAttribute('aria-hidden', 'true');
    const id = member ? row?.member_id : row?.channel_id;
    const hash = member ? row?.avatar_hash : row?.icon_hash;
    if (member) {
      const portrait = document.createElement('img');
      portrait.alt = '';
      portrait.src = new URL('portraits.svg', import.meta.url).href;
      portrait.className = 'default-portrait';
      portrait.style.objectPosition = ((Math.max(1, id || 1) - 1) % 4) * 100 / 3 + '% center';
      node.append(portrait);
    } else {
      node.append(icon(row.private ? 'lock' : row.kind === 'voice' ? 'vol' : 'hash'));
    }
    if (hash && id) {
      this.picture(kind, id, hash).then((picture) => {
        if (!picture || this.life.signal.aborted) return;
        if (picture.url) showImage(node, picture.url, picture.rgba, picture.animated);
        else paint(node, picture.rgba);
      });
    }
    return node;
  }

  // A cached picture leaves: its object URL is released once it has settled.
  dropPicture(key) {
    const entry = this.pictures.get(key);
    this.pictures.delete(key);
    entry?.then((picture) => { if (picture?.url) URL.revokeObjectURL(picture.url); });
  }

  // The avatar picked in Profile (encodeAvatar's result, '' for the default,
  // undefined for none); the previous pick's preview URL is released.
  pickAvatar(picture) {
    if (this.avatar?.url && this.avatar !== picture) URL.revokeObjectURL(this.avatar.url);
    this.avatar = picture;
  }

  note(text) { $('settings-status').textContent = text; }

  // A page may have two buttons (Name & icon: the Server group for those who
  // may open it, and Overview & health for the owner).
  link(page) {
    return [...document.querySelectorAll('.settings-pages [data-page]')].find(link => link.dataset.page === pageFor(page));
  }
  pageVisible(page) {
    const link = this.link(page);
    if (!link || link.hidden) return false;
    if (Object.hasOwn(PEOPLE_PERMS, page)) return !$('people-' + page).hidden;
    if (page === 'install') return !$('install-card').hidden;
    if (page === 'developer') return !document.querySelector('[data-row=statusline]').hidden || canShareScreen();
    return true;
  }

  // ------------------------------------------------------------ toast
  // A device setting saves the moment it changes; the toast says so
  // ("Noise suppression: Standard"). Errors appear next to their field and
  // the toast only echoes them.
  toast(text, tone = '', undo = null) {
    const box = $('settings-toast');
    const action = $('settings-undo');
    action.hidden = !undo;
    action.onclick = undo;
    $('settings-toast-text').textContent = text;
    if (tone) box.dataset.tone = tone; else delete box.dataset.tone;
    box.querySelector('use')?.setAttribute('href', tone === 'err' ? '#i-alert' : '#i-check');
    box.hidden = false;
    clearTimeout(this.toastTimer);
    const hide = () => {
      if (undo && (box.matches(':focus-within') || box.matches(':hover'))) {
        this.toastTimer = setTimeout(hide, 1000);
        return;
      }
      box.hidden = true;
      action.onclick = null;
    };
    this.toastTimer = setTimeout(hide, undo ? 12000 : tone === 'err' ? 8000 : 3600);
  }

  // ------------------------------------------------------------ server save states (mockup: states › ssave)
  // Server and account saves show saving, saved or failed next to the field.
  // A failed save keeps the typed text, says why in the field's own place and
  // offers one clear action: Retry when the network or a busy host was the
  // cause; Copy text and Ask an owner when permission was.
  sstParts(form) {
    if (form.id === 'server-profile-form') {
      // The name field's own status line, with the actions right under it (the mockup's place for them).
      const line = $('server-profile-status');
      const actions = $('server-name-group').querySelector('.sst-actions');
      return { line, actions };
    }
    let box = form.querySelector(':scope > .sst-box');
    if (!box) {
      box = document.createElement('div');
      box.className = 'sst-box';
      if (form.id) box.id = form.id + '-sst';
      box.setAttribute('role', 'status');
      box.append(Object.assign(document.createElement('div'), { className: 'sst' }), Object.assign(document.createElement('div'), { className: 'sst-actions' }));
      form.append(box);
    }
    return { line: box.firstElementChild, actions: box.lastElementChild };
  }

  failure(error) {
    const code = String(error?.message || '');
    if (['forbidden', 'unauthenticated'].includes(code)) return { kind: 'permission', reason: 'you can’t change this' };
    const hostCode = /^[a-z_]+$/.test(code);
    if (!hostCode && !(error instanceof TypeError) && !/fetch|network|offline/i.test(code)) return { kind: 'other', reason: code };
    if (!hostCode || ['server_busy', 'offline', 'request_failed', 'rate_limited'].includes(code))
      return { kind: 'network', reason: code === 'server_busy' ? 'the server is busy' : code === 'rate_limited' ? 'too many requests just now' : 'can’t reach the server' };
    return { kind: 'other', reason: code.replaceAll('_', ' ') };
  }

  saveState(form, state, detail, { texts = {}, draft, retry } = {}) {
    const { line, actions } = this.sstParts(form);
    const field = $(SAVE_FIELD[form.id] || '') || form.querySelector('select, input:not([type=hidden])');
    if (form.id === 'server-profile-form') $('server-name-group').querySelector('h4').hidden = state !== 'failed';
    clearTimeout(line.sstTimer);
    actions.replaceChildren();
    line.className = 'sst';
    delete line.dataset.state;
    field?.removeAttribute('aria-invalid');
    if (state === 'clear') { line.replaceChildren(); return; }
    const say = (name, text) => line.replaceChildren(icon(name, 14), document.createTextNode(text));
    if (state === 'saving') { say('refresh', detail || 'Saving…'); line.dataset.state = 'saving'; return; }
    if (state === 'saved') {
      line.classList.add('ok');
      line.dataset.state = 'ok';
      say('check', detail || 'Saved');
      if (form.id !== 'server-profile-form') line.sstTimer = setTimeout(() => { if (line.dataset.state === 'ok') line.replaceChildren(); }, 6000);
      return;
    }
    const f = this.failure(detail);
    const custom = texts[detail?.message];
    line.classList.add('err');
    line.dataset.state = 'error';
    say('x', detail?.name === 'UnconfirmedCreate' ? detail.message : 'Not saved: ' + (custom || f.reason) + '. Your text is kept.');
    if (field) { field.setAttribute('aria-invalid', 'true'); field.setAttribute('aria-describedby', [...new Set([...(field.getAttribute('aria-describedby') || '').split(' ').filter(Boolean), line.id || (line.id = (form.id || field.id) + '-sst-line')])].join(' ')); }
    const button = (text, run, ghost) => {
      const b = document.createElement('button');
      b.type = 'button';
      b.className = 'btn' + (ghost ? ' ghost' : '');
      b.textContent = text;
      b.addEventListener('click', run);
      return b;
    };
    const kept = () => {
      if (draft) return draft();
      if (field?.type === 'file') return this.iconDraft?.name || 'Default icon';
      const selection = field?.selectedOptions?.[0]?.textContent;
      return selection ?? field?.value ?? '';
    };
    if (f.kind !== 'permission') {
      actions.append(button('Retry', retry || (() => form.requestSubmit())));
    } else if (f.kind === 'permission') {
      actions.append(
        button('Copy text', async () => { const ok = await this.copy(kept()); this.toast(ok ? 'Text copied' : 'Couldn’t copy. Select the text and copy it yourself.', ok ? '' : 'err'); }),
        button('Ask an owner', async () => {
          const owners = (this.members || []).filter((m) => m.rank === 'owner' && m.member_id !== this.me.member_id).map((m) => m.display_name);
          const label = field?.closest('label')?.firstChild?.textContent?.trim() || 'this setting';
          const request = 'Could you set ' + label.toLowerCase() + ' to “' + kept() + '” on ' + (this.server?.name || location.host) + '?';
          const ok = await this.copy(request);
          this.toast(ok ? 'Request copied. Send it to ' + (owners.length ? owners.join(' or ') : 'an owner') + '.' : 'Couldn’t copy the request.', ok ? '' : 'err');
        }, true),
      );
    }
  }

  async copy(text) {
    try { await navigator.clipboard.writeText(text); return true; } catch { return false; }
  }

  // ------------------------------------------------------------ voice & video (device settings)
  // Radios inside a `.seg2` are the segmented control: arrow keys, focus and
  // the accessible name come from the browser.
  bindSeg(id, get, set) {
    const group = $(id);
    const radios = [...group.querySelectorAll('input[type="radio"]')];
    const sync = () => { const v = String(get()); for (const r of radios) r.checked = r.value === v; };
    for (const r of radios)
      r.addEventListener('change', () => { if (r.checked) set(r.value, r.nextElementSibling?.textContent.trim() || r.value); }, { signal: this.life.signal });
    sync();
    return sync;
  }

  // Count settings that the current platform and account can actually use.
  // Never count the collapsed state of the group or its page as a restriction.
  bindFolds() {
    const { signal } = this.life;
    for (const fold of $('settings-editor').querySelectorAll('.settings-fold, [data-disclosure]')) {
      const count = fold.querySelector('.fold-count') || (fold.id === 'prefs-more' && $('advanced-count'));
      if (!count) continue;
      const update = () => {
        let n = 0;
        for (const row of fold.querySelectorAll('[data-row], [data-setting]')) {
          const hidden = row.closest('[hidden]');
          if (!hidden || hidden === fold || !fold.contains(hidden)) n++;
        }
        if (fold.id === 'desktop-advanced' && fold.hidden !== !n) fold.hidden = !n;
        const label = n + (n === 1 ? ' setting' : ' settings');
        if (count.textContent !== label) count.textContent = label;
      };
      const observer = new MutationObserver(update);
      observer.observe(fold, {subtree:true, attributes:true, attributeFilter:['hidden'], childList:true});
      signal.addEventListener('abort', () => observer.disconnect(), { once:true });
      update();
    }
  }

  reveal(el) {
    for (let parent = el; parent; parent = parent.parentElement) {
      if (parent.matches('details')) parent.open = true;
      if (parent.hidden && parent.hasAttribute('data-disclosure')) {
        $('settings-editor').querySelector('[aria-controls="' + parent.id + '"]')?.click();
      }
    }
  }

  // Only explicitly marked routine advice collapses. Status, permissions,
  // warnings and recovery links remain visible when the page loads.
  bindSettingHelp() {
    const { signal } = this.life;
    for (const help of $('settings-editor').querySelectorAll('[data-setting-help]')) {
      const title = help.dataset.settingHelp ? document.querySelector(help.dataset.settingHelp) : help.previousElementSibling;
      const name = document.createElement('span');
      name.className = 'setting-name';
      const { button, expand } = settingInfo(title, help);
      title.before(name);
      name.append(title, button);
      button.addEventListener('click', () => expand(help.hidden), { signal });
      signal.addEventListener('abort', () => name.replaceWith(title), { once: true });
    }
  }

  bindProfiles(on, media) {
    const profiles = media.profiles;
    if (!profiles) return;
    const { signal } = this.life;
    const output = $('audio-output'), restore = $('restore-output');
    const manage = $('manage-setups'), saved = $('saved-setups');
    const separate = $('separate-output'), link = $('link-output');
    const error = (e) => {
      const storage = ['QuotaExceededError', 'SecurityError'].includes(e?.name);
      if (!signal.aborted) this.toast(storage ? 'Couldn’t save this setup. Check local storage and try again.' : e?.message || 'Couldn’t save this setup. Try again.', 'err');
    };
    const offerUndo = (text, undo, opener) => {
      this.toast(text, '', async () => {
        const action = $('settings-undo');
        action.onclick = null;
        if (document.activeElement === action) opener?.focus();
        try {
          await undo();
          if (!signal.aborted) this.toast('Change undone');
        } catch (e) { error(e); }
      });
    };
    media.onProfileSaved = (label, undo) => {
      if (signal.aborted || !$('settings-editor').open) return false;
      this.lastProfileSave = undo;
      offerUndo('Saved to ' + label, undo, document.activeElement);
      return true;
    };

    // Key rows by device ID so a refresh keeps the user's focus and a tap
    // can't forget the next headset when a disconnected device comes back.
    const rows = new Map();
    const makeRow = ({id, label}) => {
      const row = document.createElement('div');
      row.className = 'row';
      const name = document.createElement('b');
      name.textContent = label;
      const forget = document.createElement('button');
      forget.type = 'button';
      forget.className = 'btn';
      forget.textContent = 'Forget';
      forget.setAttribute('aria-label', 'Forget ' + label);
      forget.onclick = () => {
        if (!profiles.list().some(p => p.id === id && !p.connected && p.label === label)) return;
        try {
          const undo = profiles.forget(id);
          manage.focus({ preventScroll: true });
          offerUndo('Forgot ' + label, undo, manage);
        } catch (e) { error(e); }
      };
      row.append(name, forget);
      return row;
    };
    let match, pending = false;
    const render = this.renderProfiles = () => {
      if (signal.aborted) return;
      const all = profiles.list();
      const offline = all.filter(p => !p.connected && !this.outputNames?.has(p.id));
      const id = media.outputId, label = this.outputNames?.get(id);
      const active = all.find(p => p.id === id);
      const candidates = label && !active && this.selectedOutput === id
        ? all.filter(p => p.label === label) : [];
      // Multiple identical names cannot identify which setup to move.
      match = candidates.length === 1 && offline.includes(candidates[0]) ? { id, label, oldId: candidates[0].id } : null;
      const focused = document.activeElement;
      $('restore-row').hidden = !label || !!match;
      $('restore-name').textContent = label || '';
      restore.checked = !!active?.enabled;
      $('match-output').hidden = !match;
      $('match-name').textContent = match ? 'Same ' + label + '?' : '';
      restore.disabled = separate.disabled = link.disabled = pending || output.disabled;
      if ((!match && (focused === link || focused === separate)) || (focused === restore && !label))
        output.focus({ preventScroll: true });

      for (const [key, row] of rows) {
        if (offline.some(p => p.id === key && p.label === row.firstChild.textContent)) continue;
        if (row.contains(focused)) manage.focus({ preventScroll: true });
        rows.delete(key);
        row.remove();
      }
      for (const p of offline) {
        if (rows.has(p.id)) continue;
        const row = makeRow(p);
        saved.append(row);
        rows.set(p.id, row);
      }
      $('prefs-setups').hidden = !offline.length && saved.hidden && document.activeElement !== manage;
      $('saved-count').textContent = offline.length ? offline.length + ' disconnected' : 'No disconnected headsets';
    };
    const update = async (choice) => {
      if (pending || output.disabled) return;
      const id = media.outputId, label = this.outputNames?.get(id);
      if (!label || output.value !== id) return;
      const current = match;
      const enable = restore.checked;
      if (choice !== 'restore') {
        render();
        if (!current || match?.oldId !== current.oldId || current.id !== id || current.label !== label) return;
      }
      pending = true;
      restore.disabled = separate.disabled = link.disabled = true;
      try {
        if (choice === 'link') {
          const undo = await profiles.relink(current.oldId, id, label);
          if (!signal.aborted) offerUndo('Moved the setup for ' + label, undo, output);
        } else {
          const enabled = choice === 'restore' && enable;
          await profiles.enable(id, label, enabled);
          if (!signal.aborted) this.note('Restore on reconnect for ' + label + (enabled ? ' on' : ' off'));
        }
      } catch (e) { error(e); }
      finally {
        pending = false;
        render();
        if (!signal.aborted && media.outputId === id && !output.disabled)
          (match ? separate : restore).focus({ preventScroll: true });
      }
    };
    on('restore-output', 'change', () => update('restore'));
    on('separate-output', 'click', () => update('separate'));
    on('link-output', 'click', () => update('link'));
    saved.hidden = true;
    manage.setAttribute('aria-expanded', 'false');
    on('manage-setups', 'click', () => {
      saved.hidden = !saved.hidden;
      manage.setAttribute('aria-expanded', String(!saved.hidden));
    });
    const dispose = profiles.subscribe(render);
    signal.addEventListener('abort', () => {
      dispose();
      saved.replaceChildren();
      media.onProfileSaved = null;
    }, { once: true });
    navigator.mediaDevices?.addEventListener?.('devicechange', () => {
      if ($('settings-editor').open && this.activePage === 'media') {
        this.listInputs();
        this.listOutputs();
      }
    }, { signal });
    render();
  }

  bindVoice(on, media) {
    const prefs = this.prefs;
    const signal = this.life.signal;
    const syncs = [];
    const seg = (id, get, set) => syncs.push(this.bindSeg(id, get, set));
    const onOff = (v) => (v ? 'On' : 'Off');
    this.nf = new NoiseFloor();
    this.testDb = null;
    this.testLast = 0;
    const reflectVoice = () => {
      for (const f of syncs) f();
      $('sd-mode').hidden = prefs.transmit !== 'ptt';
      $('prefs-gain').value = prefs.micGain;
      $('prefs-gain-label').textContent = 'Microphone volume · ' + prefs.micGain + '%';
      $('prefs-gain-value').textContent = prefs.micGain + '%';
      syncRangeFill($('prefs-gain'));
      $('prefs-echo').checked = prefs.echo;
      $('prefs-agc').checked = prefs.agc;
      $('prefs-input').value = prefs.inputId;
      $('sd-q').textContent = QUALITY_HELP[prefs.quality] || QUALITY_HELP.high;
      this.paintPttKey();
      this.paintMeter();
    };
    this.reflectVoice = reflectVoice;
    seg('prefs-transmit', () => prefs.transmit, (v, label) => { media.setTransmit(v); this.toast('Input mode: ' + label); });
    seg('prefs-sens', () => prefs.sens, (v, label) => { media.setSensitivity(v); this.toast('Sensitivity: ' + label); });
    seg('prefs-ns', () => prefs.ns, (v, label) => withMic([], () => media.setNoise(v), () => this.toast('Noise suppression: ' + label)));
    seg('prefs-quality', () => prefs.quality, (v, label) => { media.setQuality(v); this.toast('Voice quality: ' + label); });
    seg('prefs-stream-duck', () => prefs.streamDuck, (v, label) => { media.setStreamDuck(Number(v)); this.toast('Lower stream audio: ' + label); });
    seg('prefs-duck', () => prefs.duck, async (v, label) => {
      if (this.duckPending) return;
      this.duckPending = true;
      this.syncDuck();
      try {
        await this.saveDesktopPrefs({ duckPercent: Number(v) });
        this.toast('Lower other apps: ' + label);
      } catch (e) {
        if (!signal.aborted) this.toast(e.message || 'Couldn’t change this in Noise for Windows.', 'err');
      } finally {
        this.duckPending = false;
        this.syncDuck();
      }
    });
    media.onVoiceChange = () => {
      reflectVoice();
      if ($('audio-output').value !== media.outputId && !$('audio-output').disabled) {
        $('audio-output').value = media.outputId;
        if (this.activePage === 'media') this.describeOutput();
        this.renderProfiles?.();
      }
      try { localStorage.setItem(prefsKey, JSON.stringify(this.prefs)); return true; }
      catch { return false; }
    };
    reflectVoice();
    this.syncDuck();

    // Devices and the two switches that need the microphone reopened.
    const withMic = async (disable, change, done) => {
      this.micTester.stop();
      for (const id of disable) $(id).disabled = true;
      // A successful profile update already supplied a named Undo.
      const saved = this.lastProfileSave;
      try { await change(); if (!signal.aborted && saved === this.lastProfileSave) done?.(); }
      catch (e) { if (!signal.aborted) { reflectVoice(); this.toast(e.message || 'Couldn’t change the microphone setting.', 'err'); } }
      finally { if (!signal.aborted) for (const id of disable) $(id).disabled = false; }
    };
    const mic = ['prefs-input', 'prefs-echo', 'prefs-agc'];
    on('prefs-input', 'change', () => withMic(mic, () => media.setInput($('prefs-input').value), () => {
      this.paintBluetooth();
      this.toast('Microphone: ' + ($('prefs-input').selectedOptions[0]?.textContent || 'System default'));
    }));
    on('prefs-echo', 'change', () => withMic(mic, () => media.setEcho($('prefs-echo').checked), () => this.note('Echo cancellation: ' + onOff($('prefs-echo').checked))));
    on('prefs-agc', 'change', () => withMic(mic, () => media.setAgc($('prefs-agc').checked), () => this.note('Automatic gain control: ' + onOff($('prefs-agc').checked))));
    let gainSaved = true;
    on('prefs-gain', 'input', () => { gainSaved = media.setGain(Number($('prefs-gain').value)); });
    on('prefs-gain', 'change', () => this.toast('Microphone volume: ' + $('prefs-gain').value + '%' + (gainSaved ? '' : ' · This session only')));
    const savePreview = () => {
      const field = $('allow-previews');
      const room = media.rooms.get(media.selectedRoom ?? media.call?.channel);
      if (!room?.preview) return;
      const enabled = field.checked;
      const write = async () => {
        await media.store.host('voice_preview', { op: 'set_previews', channel: room.channel, enabled });
        room.preview.allow_stills = enabled;
        media.onRoomChange?.();
      };
      const submit = () => this.saveField($('preview-pref'), write, 'Still previews: ' + onOff(enabled),
        { sync: false, retry: submit, draft: () => onOff(enabled) });
      submit();
    };
    on('allow-previews', 'change', savePreview);
    const advanced = $('prefs-more');
    advanced.hidden = true;
    $('more-voice').setAttribute('aria-expanded', 'false');
    on('more-voice', 'click', () => {
      const panel = $('prefs-more');
      panel.hidden = !panel.hidden;
      $('more-voice').setAttribute('aria-expanded', String(!panel.hidden));
    });
    on('channel-notifications', 'click', () => {
      const bell = $('head-notifications');
      this.opener = null; // The menu owns focus and restores its visible anchor.
      $('settings-editor').close();
      bell.click();
    });
    on('mode-keybinds', 'click', () => this.page('keybinds'));

    // Keep the action aligned with Output. Give the private test the full
    // card width below it, including on phones and at higher text scales.
    this.micTester = media.settingsTester = createPrivateMicTester(media, {
      getDeviceId: () => this.media?.currentInputId?.() || '',
      compact: true,
      onLevel: (db) => {
        if (db === null) { this.testDb = null; this.testLast = 0; this.nf = new NoiseFloor(); return; }
        const now = performance.now();
        this.nf.push(db, this.testLast ? now - this.testLast : 20);
        this.testLast = now;
        this.testDb = db;
      },
      onStreamReady: () => this.listInputs(),
      signal,
    });
    this.micTester.toggle.classList.add('btn');
    $('settings-mic-test-btn').replaceChildren(this.micTester.toggle);
    $('settings-mic-test').replaceChildren(this.micTester.element);

    // Output.
    this.outputsSupported = !!HTMLMediaElement.prototype.setSinkId && !!navigator.mediaDevices?.enumerateDevices;
    $('audio-output').closest('.sel').hidden = !this.outputsSupported;
    $('choose-output').hidden = !this.outputsSupported || !navigator.mediaDevices?.selectAudioOutput;
    const chooseOutput = async (prompt) => {
      const field = $('audio-output'), choose = $('choose-output');
      field.disabled = choose.disabled = true;
      this.renderProfiles?.();
      try {
        const device = prompt ? await navigator.mediaDevices.selectAudioOutput() : null;
        const id = device?.deviceId ?? field.value;
        await media.setOutput(id);
        if (signal.aborted || media.outputId !== id) return;
        this.selectedOutput = id;
        await this.listOutputs(device);
        if (signal.aborted || media.outputId !== id) return;
        // A named selection creates a local setup, never a restore opt-in.
        // Leave familiar names for the explicit Same headset decision.
        const label = this.outputNames?.get(id);
        if (media.profiles && label && !/\bspeakers?\b/i.test(label)
          && !media.profiles.list().some(p => p.id === id || p.label === label)) {
          try { media.profiles.enable(id, label, false); }
          catch {
            this.toast('Using ' + label + '. Couldn’t save its setup. Check local storage and try again.', 'err');
            return;
          }
        }
        this.toast('Speaker: ' + (field.selectedOptions[0]?.textContent || 'System default'));
      } catch (e) {
        if (!signal.aborted) {
          field.value = media.outputId;
          if (!prompt || e.name !== 'NotAllowedError' && e.name !== 'AbortError') this.outputError(e, 'Couldn’t change the speaker.');
        }
      } finally {
        if (!signal.aborted) {
          field.disabled = choose.disabled = false;
          this.renderProfiles?.();
          if (prompt && choose.checkVisibility()) choose.focus({ preventScroll:true });
        }
      }
    };
    on('audio-output', 'change', () => chooseOutput(false));
    on('choose-output', 'click', () => chooseOutput(true));
    on('play-test-sound', 'click', () => this.playTestSound());
    this.bindMeter(on, media);
  }

  // Sensitivity: a live level, a threshold you drag (or move 1 dB with the
  // arrow keys), on one -60 to 0 dB scale. Touching it makes the setting Manual.
  bindMeter(on, media) {
    const meter = $('prefs-meter');
    let drag = false;
    let pending = 0;
    const set = (db) => {
      const v = Math.max(-60, Math.min(0, Math.round(db)));
      if (this.prefs.sens !== 'manual') media.setSensitivity('manual');
      media.setSensitivity(undefined, v);
      clearTimeout(pending);
      pending = setTimeout(() => this.toast('Threshold: ' + dB(v) + ' dB'), 450);
    };
    const fromPointer = (e) => {
      const r = meter.getBoundingClientRect();
      set(((e.clientX - r.left) / r.width) * 60 - 60);
    };
    on('prefs-meter', 'pointerdown', (e) => {
      if (e.button !== 0) return;
      drag = true;
      meter.setPointerCapture?.(e.pointerId);
      meter.focus({ preventScroll: true });
      fromPointer(e);
      e.preventDefault();
    });
    on('prefs-meter', 'pointermove', (e) => { if (drag) fromPointer(e); });
    for (const type of ['pointerup', 'pointercancel']) on('prefs-meter', type, () => { drag = false; });
    on('prefs-meter', 'keydown', (e) => {
      if (e.altKey || e.ctrlKey || e.metaKey) return;
      const now = this.shownThreshold ?? this.prefs.threshold;
      const next = { ArrowLeft: now - 1, ArrowDown: now - 1, ArrowRight: now + 1, ArrowUp: now + 1, PageDown: now - 5, PageUp: now + 5, Home: -60, End: 0 }[e.key];
      if (next === undefined) return;
      e.preventDefault();
      set(next);
    });
  }

  currentLevel() {
    if (this.testDb !== null && this.testDb !== undefined) return { db: this.testDb, threshold: this.nf.threshold() };
    const live = this.media?.micLevel?.();
    return live ? { db: live.db, threshold: live.threshold } : null;
  }

  paintMeter() {
    const meter = $('prefs-meter');
    if (!meter) return;
    const level = this.currentLevel();
    const manual = this.prefs.sens === 'manual';
    const threshold = Math.round(manual ? this.prefs.threshold : (level?.threshold ?? this.autoShown ?? -40));
    if (!manual && level?.threshold !== undefined) this.autoShown = level.threshold;
    this.shownThreshold = threshold;
    // Nothing moved (idle, or the same level): no style writes and no layout
    // reads. The line's width changing starts it over (startMeter's observer).
    const sig = threshold + '|' + manual + '|' + (level ? pct(level.db).toFixed(2) : '');
    if (sig === this.meterSig) return;
    this.meterSig = sig;
    meter.closest('.row').style.setProperty('--gate', pct(threshold).toFixed(2) + '%');
    meter.style.setProperty('--level', level ? pct(level.db).toFixed(2) + '%' : '0%');
    meter.setAttribute('aria-valuenow', String(threshold));
    meter.querySelector('.ml-thr').textContent = dB(threshold) + ' dB';
    meter.closest('.row').querySelector('.ml-you').textContent = 'Input ' + (level ? dB(Math.max(-60, level.db)) + ' dB' : '—');
    // Assistive technology hears the threshold at once and the level a few times a second.
    const now = performance.now();
    const text = 'Threshold ' + dB(threshold) + ' dB' + (manual ? '' : ', automatic') + (level ? ', your level ' + dB(level.db) + ' dB, ' + (level.db >= threshold ? 'above' : 'below') + ' the threshold' : '');
    if (text !== this.meterText && (!level || now - (this.meterAt || 0) > 700 || !this.meterText?.startsWith('Threshold ' + dB(threshold) + ' '))) {
      this.meterText = text;
      this.meterAt = now;
      meter.setAttribute('aria-valuetext', text);
    }
  }
  startMeter() {
    clearInterval(this.meterTimer);
    this.meterSig = null;
    this.meterSize?.disconnect();
    const scale = $('prefs-meter')?.closest('.row')?.querySelector('.ml-you')?.parentElement;
    if (scale && typeof ResizeObserver === 'function') {
      this.meterSize = new ResizeObserver(() => { this.meterSig = null; });
      this.meterSize.observe(scale);
    }
    this.paintMeter();
    this.meterTimer = setInterval(() => this.paintMeter(), 50);
  }
  stopMeter() {
    clearInterval(this.meterTimer);
    this.meterTimer = 0;
    this.meterSize?.disconnect();
  }

  paintPttKey() {
    const bridge = window.__noiseDesktop;
    const label = bridge && this.desktop?.pttEnabled && this.desktop.pttLabel ? this.desktop.pttLabel : shortcutLabel('ptt') || 'V';
    $('mode-ptt-key').textContent = label;
  }

  // Ducking belongs to Noise for Windows (desktop contract in IMPLEMENTATION.md).
  syncDuck() {
    const bridge = isWindowsApp() ? window.__noiseDesktop : null;
    // Never possible on another system: no row. In a Windows browser it says what the app adds.
    document.querySelector('[data-row="duck"]').hidden = !bridge && !isWindowsBrowser();
    const supported = !!bridge?.setPrefs && typeof bridge.setRemoteSpeech === 'function'
      && this.desktop?.duckingAvailable === true && [0, 20, 50].includes(this.desktop.duckPercent);
    this.media.duckingAvailable = supported;
    const group = $('prefs-duck');
    group.setAttribute('aria-disabled', String(!supported));
    for (const r of group.querySelectorAll('input')) r.disabled = !supported || !!this.duckPending;
    this.prefs.duck = supported ? this.desktop.duckPercent : 0;
    $('sd-duck').hidden = supported;
    $('sd-duck').textContent = bridge && !supported
      ? 'Windows app only. This version of Noise for Windows can’t lower other apps yet.'
      : 'Windows app only. Ducks game and music audio by the chosen amount.';
    for (const r of group.querySelectorAll('input')) r.checked = r.value === String(this.prefs.duck);
  }

  async describeOutput() {
    this.paintBluetooth();
    const id = this.media.outputId;
    let format = '';
    try {
      const Ctx = globalThis.AudioContext || globalThis.webkitAudioContext;
      if (Ctx && (!id || Ctx.prototype.setSinkId)) {
        const ctx = new Ctx();
        try {
          if (id) await ctx.setSinkId(id);
          format = Math.round(ctx.sampleRate / 1000) + ' kHz ' + (ctx.destination.maxChannelCount >= 2 ? 'stereo' : 'mono');
        } finally { await ctx.close(); }
      }
    } catch {}
    if (!this.life.signal.aborted && this.media.outputId === id)
      this.speakerNote(this.media.outputPaused ? 'Playback paused. Choose another speaker.' : format, !this.media.outputPaused);
  }

  speakerNote(text, technical = false) {
    $('sd-out').classList.toggle('sr-only', technical);
    $('sd-out').textContent = text;
  }

  outputError(error, fallback) {
    const missing = error.name === 'NotFoundError';
    const reason = missing ? 'That speaker is unavailable. Reconnect it or choose another speaker.' : error.message || fallback;
    if (missing && this.activePage === 'media') this.speakerNote(reason);
    else this.toast(reason, 'err');
  }

  // Two short notes through the chosen output device.
  async playTestSound() {
    const button = $('play-test-sound');
    if (button.disabled) return;
    button.disabled = true;
    try {
      const label = $('audio-output').selectedOptions[0]?.textContent || 'System default';
      await playOutputTest(this.media.outputId, this.life.signal);
      this.toast('Test sound played on ' + label);
    } catch (e) {
      if (!this.life.signal.aborted) {
        if (e.name === 'NotFoundError') this.outputError(e);
        else this.toast(e.name === 'NotAllowedError' ? 'The browser blocked the test sound.' : 'Couldn’t play the test sound.', 'err');
      }
    } finally {
      button.disabled = false;
    }
  }

  // ------------------------------------------------------------ other device settings: toasts and pages
  setEntranceClips(clips) {
    const menu = $('entrance-sound');
    if (!menu) return;
    menu.replaceChildren(new Option('Off', ''));
    for (const clip of clips) menu.add(new Option(clip.name, String(clip.clip_id)));
    if (this.entranceId && !clips.some(c => c.clip_id === this.entranceId))
      menu.add(new Option('Clip unavailable', String(this.entranceId)));
    menu.value = this.entranceId ? String(this.entranceId) : '';
  }

  bindSounds(on, media) {
    const key = ['noise.entrance', this.store.pin || location.host, this.me.member_id].join('.');
    try { this.entranceId = Number(localStorage.getItem(key)) || null; } catch {}
    this.setEntranceClips([]);
    on('entrance-sound', 'change', () => {
      this.entranceId = Number($('entrance-sound').value) || null;
      try {
        if (this.entranceId) localStorage.setItem(key, String(this.entranceId));
        else localStorage.removeItem(key);
      } catch { this.toast('Entrance sound changed for this session only.', 'err'); }
    });
    // Sound style: its line says what the chosen style is, and a change
    // plays someone joining in it (the saving is bindPrefs').
    const styleHelp = () => { if ($('sd-cs')) $('sd-cs').textContent = cueStyleHelp[cueStyleOf(this.prefs)]; };
    styleHelp();
    on('cue-style', 'change', () => {
      this.prefs.cueStyle = cueStyleOf({ cueStyle: $('cue-style').value });
      styleHelp();
    });
    on('cue-style-play', 'click', () =>
      playChime('memberJoin', true, media.outputId, this.prefs.cueVolume, cueStyleOf(this.prefs)));
    for (const [group, entries] of Object.entries(cueGroups)) {
      const list = $(group === 'chimes' ? 'voice-cues' : 'interaction-cues');
      if (!list) continue;
      list.replaceChildren();
      for (const [kind, text] of Object.entries(entries)) {
        const row = document.createElement('div');
        const label = document.createElement('label');
        const checkbox = document.createElement('input');
        const preview = document.createElement('button');
        label.textContent = text;
        checkbox.type = 'checkbox';
        checkbox.dataset.setting = '';
        checkbox.id = label.htmlFor = 'cue-' + kind;
        checkbox.setAttribute('aria-describedby', 'scope-notif');
        checkbox.setAttribute('role','switch');
        checkbox.className = 'sw';
        checkbox.checked = this.prefs.cueChoices[kind];
        checkbox.onchange = () => {
          this.prefs.cueChoices[kind] = checkbox.checked;
          try { localStorage.setItem(prefsKey, JSON.stringify(this.prefs)); } catch {}
        };
        preview.type = 'button';
        preview.className = 'chrome-btn';
        preview.textContent = 'Play';
        preview.setAttribute('aria-label', 'Preview ' + text.toLowerCase());
        preview.onclick = () => playChime(kind, true, media.outputId, this.prefs.cueVolume, cueStyleOf(this.prefs));
        row.append(label, preview, checkbox);
        list.append(row);
      }
    }
  }

  bindPrefs(on, media) {
    this.bindSounds(on, media);
    const signal = this.life.signal;
    const reflectReports = enabled => {
      this.prefs.streamReports = enabled;
      $('stream-reports').checked = enabled;
      if (!enabled) media.reportQuality?.reset?.();
    };
    window.addEventListener('storage', event => {
      if (event.key !== reportsKey && event.key !== prefsKey && event.key !== null) return;
      // Re-read the current value in case several events arrived together.
      // Clearing storage is not an explicit request to resume an active call.
      if (event.key === null || (event.key === reportsKey && event.newValue == null)) {
        reflectReports(false);
      } else {
        const enabled = loadPrefs().streamReports;
        if (!enabled || event.key === reportsKey) reflectReports(enabled);
      }
    }, {signal});
    const volumeReadouts = {
      'cue-volume': ['cue-volume-label', 'Sound volume'],
      'voice-volume': ['voice-volume-label', 'Voice volume'],
      'game-volume': ['game-volume-label', 'Stream volume'],
      'soundboard-volume': ['soundboard-volume-label', 'Soundboard volume'],
    };
    const toasts = {
      'cue-volume': 'Sound volume', 'cue-style': 'Sound style', 'prefs-sounds': 'Notification sounds',
      'voice-volume': 'Voice volume', 'game-volume': 'Stream volume', 'soundboard-volume': 'Soundboard volume', 'prefs-chimes': 'Voice sounds', 'interaction-sounds': 'Interaction sounds',
      'share-fps': 'Frame rate', 'share-bitrate': 'Maximum bitrate', 'share-resolution': 'Resolution', 'share-codec': 'Video codec', 'share-audio': 'Include source audio', 'stream-reports': 'Stream diagnostics', 'share-native-gpu': 'Native GPU capture', 'share-hdr': 'HDR for new shares', 'watch-native-gpu': 'Native GPU playback for new streams',
    };
    const describe = (el) => el.type === 'checkbox' ? (el.checked ? 'On' : 'Off') : el.tagName === 'SELECT' ? el.selectedOptions[0]?.textContent : el.value + '%';
    const updateVolumeReadout = (id, value) => {
      const entry = volumeReadouts[id];
      if (!entry) return;
      const labelEl = $(entry[0]);
      if (labelEl) labelEl.textContent = entry[1] + ' · ' + value + '%';
      const out = $(id + '-value');
      if (out) out.textContent = value + '%';
      syncRangeFill($(id));
    };
    for (const [id, key] of Object.entries({ 'prefs-sounds':'sounds', 'cue-volume':'cueVolume', 'cue-style':'cueStyle', 'voice-volume': 'voiceVolume', 'game-volume': 'gameVolume', 'soundboard-volume': 'soundboardVolume', 'prefs-chimes': 'chimes', 'interaction-sounds': 'interactionSounds', 'share-fps': 'fps', 'share-bitrate': 'bitrate', 'share-resolution': 'resolution', 'share-codec': 'codec', 'share-audio': 'audio', 'stream-reports': 'streamReports', 'share-native-gpu': 'nativeGpu', 'share-hdr': 'hdr', 'watch-native-gpu': 'nativePlayback' })) {
      const el = $(id);
      if (!el) continue;
      if (el.getAttribute('role') === 'radiogroup') {
        this.bindSeg(id, () => key === 'codec' && isMacApp() && !['h264', 'h265'].includes(this.prefs.codec)
          ? 'auto' : this.prefs[key], (value, label) => {
          this.prefs[key] = key === 'codec' ? value : Number(value);
          try { localStorage.setItem(prefsKey, JSON.stringify(this.prefs)); } catch {}
          media.setVolumes(this.prefs);
          this.toast(toasts[id] + ': ' + label);
        });
        continue;
      }
      if (el.type === 'checkbox') el.checked = !!this.prefs[key];
      else el.value = String(this.prefs[key]);
      updateVolumeReadout(id, el.value);
      const applyPref = () => {
        this.prefs[key] = (el.type === 'checkbox') ? el.checked : key === 'codec' || key === 'cueStyle' ? el.value : Number(el.value);
        if (key === 'nativePlayback') media.setNativePlayback?.(el.checked);
        if (key === 'streamReports') {
          reflectReports(el.checked);
          try { localStorage.setItem(reportsKey, el.checked ? 'on' : 'off'); }
          catch {
            reflectReports(false);
            this.toast('Diagnostics are off for this tab. The browser couldn’t save the setting.', 'err');
            return false;
          }
        }
        try { localStorage.setItem(prefsKey, JSON.stringify(this.prefs)); } catch {}
        updateVolumeReadout(id, el.value);
        media.setVolumes(this.prefs);
      };
      if (key !== 'streamReports') on(id, 'input', applyPref);
      on(id, 'change', () => {
        if (applyPref() === false || !toasts[id]) return;
        const text = toasts[id] + ': ' + describe(el);
        if (el.type === 'checkbox') this.note(text);
        else this.toast(text);
      });
    }
    // Appearance (themes.js owns the storage and the page; the toast confirms it).
    on('theme-library', 'change', (e) => this.toast('Theme: ' + e.target.getAttribute('aria-label')));
    on('theme-library', 'noise:theme-deleted', ({ detail }) => {
      this.toast(detail.name + ' deleted', '', () => {
        detail.restore();
        this.toast(detail.name + ' restored');
      });
    });
    for (const radio of document.querySelectorAll('input[name="noise-density"]'))
      radio.addEventListener('change', () => this.toast('Message density: ' + (radio.closest('label')?.textContent || radio.value).trim()), { signal });
    on('statusline-on', 'change', () => this.note('Connection stats: ' + ($('statusline-on').checked ? 'On' : 'Off')));
    // Notifications: the hook in app.mjs keeps the opt-in; this page is its screen.
    on('notif-desktop', 'change', async () => {
      const box = $('notif-desktop'), state = $('notif-desktop-state');
      const wanted = box.checked;
      state.className = 'sst';
      state.replaceChildren();
      if (isMacApp()) {
        box.disabled = true;
        try {
          await setMacNotifications(wanted);
          if (!signal.aborted) this.note(wanted ? 'Mac notifications on' : 'Mac notifications off');
        } catch (error) {
          if (signal.aborted) return;
          box.checked = !wanted;
          state.className = 'sst err';
          state.textContent = error.message || 'Couldn’t change Mac notifications. Try again.';
        } finally { if (!signal.aborted) box.disabled = false; }
        return;
      }
      if (typeof Notification !== 'function') {
        box.checked = false;
        state.className = 'sst err';
        state.append(icon('x', 14), document.createTextNode('This browser can’t show system notifications.'));
        return;
      }
      // Ask for the permission here, from the click, then tell app.mjs's hook the choice.
      if (wanted) {
        let permission = Notification.permission;
        if (permission === 'default') permission = await Notification.requestPermission().catch(() => 'denied');
        if (signal.aborted) return;
        if (permission !== 'granted') {
          box.checked = false;
          window.dispatchEvent(new CustomEvent('noise:desktop-notifications', { detail: { on: false } }));
          state.className = 'sst err';
          state.append(icon('x', 14), document.createTextNode('Not turned on: your browser blocked notifications for this site. Allow them in the site settings, then try again.'));
          return;
        }
      }
      window.dispatchEvent(new CustomEvent('noise:desktop-notifications', { detail: { on: wanted } }));
      this.note('Desktop notifications: ' + (wanted ? 'On' : 'Off'));
    });
    $('notif-desktop-state').setAttribute('role', 'status');
    // Diagnostics: the facts as plain text, for a bug report. Nothing is sent anywhere.
    on('diag-copy', 'click', async () => {
      const state = $('diag-state');
      const body = ['Noise diagnostics', ...(this.diagRows || []).map(([k, v]) => k + ': ' + v)].join(String.fromCharCode(10));
      const ok = await this.copy(body);
      if (signal.aborted) return;
      state.className = 'sst ' + (ok ? 'ok' : 'err');
      state.replaceChildren(icon(ok ? 'check' : 'x', 14), document.createTextNode(ok ? 'Copied' : 'Couldn’t copy. Select the facts and copy them yourself.'));
      if (!ok) this.reveal($('diag-list'));
    });
  }

  // W227, W237. Start only after the server verified the login. A desktop or
  // ordinary tab still needs its own activity lease, even with no push UI.
  startAlerts() {
    const current = this.store, { signal } = this.life;
    if (this.alerts || signal.aborted || current.view || current.offlineView || current.lockedNow || !current.pin || !navigator.onLine) return;
    const alerts = this.alerts = phonePush(current);
    if (!supportsPhonePush()) {
      alerts.renew().catch(() => {});
      return;
    }
    const box = $('notif-phone'), row = box.closest('.row');
    const status = $('notif-phone-state'), retry = $('notif-phone-retry');
    const denied = /Android/i.test(navigator.userAgent)
      ? 'Allow notifications in your browser’s site settings.'
      : 'Allow Noise in Settings › Notifications.';
    let snapshot, pending, offer, problem = '', unsupported = false, retryAction = 'renew';
    const render = () => {
      if (signal.aborted) return;
      row.hidden = unsupported || !(snapshot?.supported || (!snapshot && problem));
      const blocked = Notification.permission === 'denied';
      box.checked = !!snapshot?.enabled && !blocked;
      box.hidden = !snapshot?.supported;
      box.disabled = !!pending || blocked || !navigator.onLine;
      retry.hidden = !problem || blocked || !navigator.onLine;
      retry.disabled = !!pending;
      status.textContent = blocked ? denied : problem;
      if (offer?.box.isConnected && !offer.later.disabled) {
        if (blocked || row.hidden || snapshot?.enabled) offer.close();
        else offer.accept.disabled = box.disabled;
      }
      if ($('settings-search').value) this.search();
    };
    const update = method => {
      if (signal.aborted || pending) return pending;
      // The system gesture belongs to this stack. Never wait for state,
      // storage or the worker before calling on() from either Enable action.
      const request = method === 'on' ? alerts.on() : alerts[method]();
      pending = request.catch(error => {
        // Another window won the change. Read its committed state once.
        if (error.message === 'push_changed' && !signal.aborted) return alerts.state();
        throw error;
      }).then(next => {
        snapshot = next;
        problem = '';
      }, error => {
        retryAction = method === 'state' ? 'renew' : method;
        if (error.message === 'push_unsupported' || error.name === 'NotSupportedError') {
          unsupported = true;
          problem = 'This browser can’t receive phone notifications.';
        } else if (error.message === 'conflict:push_limit') {
          problem = 'Turn off notifications on another phone first.';
        } else {
          problem = 'Couldn’t check phone notifications.';
        }
      }).finally(() => {
        pending = null;
        render();
      });
      render();
      return pending;
    };
    const remember = () => {
      this.phoneOffered = true;
      try { localStorage.setItem(PHONE_OFFERED, '1'); } catch {}
    };
    const answered = () => {
      try { return this.phoneOffered || !!localStorage.getItem(PHONE_OFFERED); } catch { return this.phoneOffered; }
    };
    this.offerPhone = async (ask, allowed, notify) => {
      if (answered()) return;
      if (pending) await pending;
      if (signal.aborted || answered() || !allowed() || !navigator.onLine || document.hidden || !snapshot?.supported || snapshot.enabled ||
          unsupported || problem || Notification.permission === 'denied') return;
      remember();
      offer = ask('phone-notify', 'Show phone notifications?',
        'Names can appear on your lock screen for direct messages, mentions and voice invites.', async button => {
          offer.later.disabled = button.disabled = true;
          await update('on');
          if (signal.aborted || !offer.box.isConnected) return;
          offer.close();
          const note = Notification.permission === 'denied' ? denied : problem;
          if (note) notify(note);
        });
    };
    this.readPhone = () => update('state');
    box.addEventListener('change', async () => {
      if (signal.aborted || row.hidden || pending || box.disabled) return render();
      remember();
      offer?.close();
      const enabled = box.checked;
      await update(enabled ? 'on' : 'off');
      if (signal.aborted) return;
      if (unsupported) this.toast(problem, 'err');
      else if (!problem && snapshot?.enabled === enabled)
        this.note(enabled ? 'Phone notifications on' : 'Phone notifications off');
    }, { signal });
    retry.addEventListener('click', () => update(retryAction), { signal });
    const check = () => {
      const visible = offer?.box.isConnected || (this.activePage === 'notif' && $('settings-editor').open);
      if (visible && !document.hidden && navigator.onLine) this.readPhone();
      else render();
    };
    window.addEventListener('offline', render, { signal });
    window.addEventListener('online', check, { signal });
    window.addEventListener('focus', check, { signal });
    document.addEventListener('visibilitychange', check, { signal });
    signal.addEventListener('abort', () => {
      row.hidden = true;
      box.checked = false;
      status.textContent = '';
    }, { once:true });
    update('renew');
  }

  notifFields() {
    if (isMobileDevice() && !isWindowsApp() && !isMacApp()) {
      this.readPhone?.();
      return;
    }
    if (isMacApp()) {
      const box = $('notif-desktop'), state = $('notif-desktop-state');
      $('sd-dn').textContent = 'Background alerts for mentions, direct messages and voice invites. DMs show the sender and server only. Sharing a whole screen hides DM and voice invite alerts.';
      box.disabled = true;
      state.textContent = '';
      window.noiseMac.request('notificationState').then(result => {
        if (!this.life.signal.aborted) box.checked = !!result.enabled;
      }).catch(() => {
        if (!this.life.signal.aborted) state.textContent = 'Couldn’t read Mac notification settings. Open this page again to retry.';
      }).finally(() => { if (!this.life.signal.aborted) box.disabled = false; });
      return;
    }
    let on = false;
    try { on = localStorage.getItem(NOTIFY_KEY) === 'on'; } catch {}
    const supported = typeof Notification === 'function';
    $('notif-desktop').checked = supported && on && Notification.permission === 'granted';
    $('notif-desktop').disabled = !supported;
    const state = $('notif-desktop-state');
    state.className = 'sst';
    state.replaceChildren();
    if (!supported) { state.className = 'sst err'; state.append(icon('x', 14), document.createTextNode('This browser can’t show system notifications.')); }
    else if (Notification.permission === 'denied') { state.className = 'sst'; state.textContent = 'Blocked in your browser’s site settings.'; }
  }

  // ------------------------------------------------------------ diagnostics
  diagnosticTerms() {
    const terms = [
      ['App', 'client type native'], ['Browser', 'version agent'], ['Server', 'address host'],
      ['Connection', 'network state type online'], ['Secure context', 'https'],
      ['Microphone permission', 'mic access'], ['Microphones', 'inputs devices'], ['Speakers', 'outputs devices'],
      ['Choose a speaker', 'output device sink selection'], ['Screen sharing', 'share display capture'],
      ['Noise suppression', 'capabilities'], ['Echo cancellation', 'capabilities'], ['Video codecs', 'decoder encoder'],
      ['Processors', 'cpu cores'], ['Memory', 'ram'], ['IndexedDB API', 'offline storage database'],
    ];
    if (window.__noiseDesktop || isMacApp()) terms.push(['Offline app shell', 'storage']);
    else if (navigator.serviceWorker?.controller) terms.push(['Service worker', 'offline shell storage']);
    if (Array.from(this.media.watching?.values() || []).some(view => view.browserFallback)) terms.push(['Playback', 'decoder fallback']);
    return terms;
  }

  async diagFields() {
    $('diag-copy').disabled = true;
    const rows = [];
    const yes = (v) => (v ? 'Yes' : 'No');
    const bridge = window.__noiseDesktop;
    rows.push(['App', isMacApp() ? 'Noise for Mac' : bridge ? 'Noise for Windows' : 'Browser']);
    rows.push(['Browser', (navigator.userAgentData?.brands || []).filter((b) => !/not.?a.?brand/i.test(b.brand)).map((b) => b.brand + ' ' + b.version).join(', ') || navigator.userAgent]);
    rows.push(['Server', location.host]);
    rows.push(['Connection', (navigator.onLine ? 'Online' : 'Offline') + (navigator.connection?.effectiveType ? ' · ' + navigator.connection.effectiveType : '')]);
    rows.push(['Secure context', yes(window.isSecureContext)]);
    let perm = 'Unknown';
    try { perm = (await navigator.permissions.query({ name: 'microphone' })).state; } catch {}
    rows.push(['Microphone permission', perm]);
    let devices;
    try { devices = await navigator.mediaDevices.enumerateDevices(); } catch {}
    const count = kind => {
      const shown = devices?.filter(d => d.kind === kind);
      if (!shown || (perm !== 'granted' && (!shown.length || shown.some(d => !d.deviceId || !d.label)))) return 'Unknown';
      return String(shown.length);
    };
    rows.push(['Microphones', count('audioinput')]);
    rows.push(['Speakers', count('audiooutput')]);
    rows.push(['Choose a speaker', yes(this.outputsSupported)]);
    rows.push(['Screen sharing', yes(canShareScreen())]);
    const constraints = navigator.mediaDevices?.getSupportedConstraints?.();
    rows.push(['Noise suppression', constraints ? yes(constraints.noiseSuppression) : 'Unknown']);
    rows.push(['Echo cancellation', constraints ? yes(constraints.echoCancellation) : 'Unknown']);
    let codecs;
    try { codecs = [...new Set((RTCRtpReceiver.getCapabilities('video')?.codecs || []).map((c) => c.mimeType.replace('video/', '')).filter((c) => !/rtx|red|ulpfec|flexfec/i.test(c)))]; } catch {}
    if (Array.from(this.media.watching?.values() || []).some(view => view.browserFallback)) rows.push(['Playback', 'Browser decoder after native playback failed']);
    rows.push(['Video codecs', codecs ? codecs.join(', ') || 'None found' : 'Unknown']);
    rows.push(['Processors', String(navigator.hardwareConcurrency || 'Not reported')]);
    rows.push(['Memory', navigator.deviceMemory ? '≥ ' + navigator.deviceMemory + ' GB' : 'Not reported']);
    rows.push(['IndexedDB API', yes('indexedDB' in window)]);
    if (bridge || isMacApp()) rows.push(['Offline app shell', 'Unavailable in the desktop app']);
    else if (navigator.serviceWorker?.controller) rows.push(['Service worker', navigator.serviceWorker.controller.state]);
    if (this.life.signal.aborted) return;
    $('diag-copy').disabled = false;
    this.diagRows = rows;
    $('diag-list').replaceChildren(...rows.flatMap(([k, v]) => {
      const dt = document.createElement('dt'); dt.textContent = k; dt.id = diagnosticId(k);
      const dd = document.createElement('dd'); dd.textContent = v;
      if (v === 'No') dd.dataset.state = 'no';
      return [dt, dd];
    }));
  }

  // ------------------------------------------------------------ members
  renderMembers() {
    const members = this.members || [];
    $('members-count').textContent = members.length + (members.length === 1 ? ' member' : ' members');
    $('settings-members-count').textContent = String(members.length || '');
    if (this.activePage !== 'members') return;
    $('members-list').replaceChildren(...members.map((m) => {
      const li = document.createElement('li');
      const who = document.createElement('div');
      const name = document.createElement('b');
      name.textContent = m.display_name + (m.member_id === this.me.member_id ? ' (you)' : '');
      who.append(name);
      const roles = Array.isArray(m.roles) ? m.roles.filter(Boolean) : [];
      if (roles.length) { const small = document.createElement('small'); small.textContent = roles.join(', '); who.append(small); }
      const rank = document.createElement('span');
      rank.className = 'rank';
      rank.textContent = m.rank === 'owner' ? 'Owner' : m.rank === 'moderator' ? 'Moderator' : 'Member';
      if (m.server_muted) { const muted = document.createElement('small'); muted.textContent = 'Muted by a moderator'; who.append(muted); }
      li.append(this.badge('member', m), who, rank);
      // Roles, kick and ban, as this member's permissions allow (rc.4).
      const tools = this.management?.memberTools(m);
      if (tools) { li.append(tools); li.classList.add('has-tools'); }
      return li;
    }));
  }

  // The amber dot on Overview & health: how many checks failed, read once
  // when Settings opens (the page itself keeps its own, fresher copy).
  async refreshHealthDot() {
    const dot = $('settings-health-dot');
    if (this.me.rank !== 'owner') { dot.hidden = true; return; }
    try {
      const d = await this.store.host('health', { op: 'overview' });
      if (this.life.signal.aborted) return;
      const failed = (d?.checks || []).filter((c) => c.status === 'failed').length;
      dot.hidden = !failed;
      if (failed) { const label = failed + (failed === 1 ? ' check failed' : ' checks failed'); dot.title = label; dot.setAttribute('aria-label', label); }
    } catch { /* the dot is a hint; the page shows the detail */ }
  }

  // ------------------------------------------------------------ search, nav keys, Ctrl F, Esc
  bindChrome(on) {
    const input = $('settings-search');
    const results = $('settings-results');
    const dialog = $('settings-editor');
    on('settings-search', 'input', () => this.search());
    on('settings-search', 'keydown', (e) => {
      if (e.key === 'ArrowDown') { const first = results.querySelector('button') || document.querySelector('.settings-pages [data-page]:not([hidden])'); if (first) { e.preventDefault(); first.focus(); } }
      else if (e.key === 'Enter') { const first = results.querySelector('button'); if (first) { e.preventDefault(); first.click(); } }
      else if (e.key === 'Escape' && input.value) { e.preventDefault(); e.stopPropagation(); this.clearSearch(); }
    });
    on('settings-results', 'click', (e) => {
      const b = e.target.closest('button[data-goto]');
      if (b) this.goTo(b.dataset.goto, b.dataset.target);
    });
    const walk = (e, items) => {
      const at = items.indexOf(document.activeElement);
      const next = e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 : at + (e.key === 'ArrowDown' ? 1 : -1);
      if (e.key === 'ArrowUp' && at <= 0) { input.focus(); e.preventDefault(); return; }
      if (next < 0 || next >= items.length) return;
      items[next].focus();
      e.preventDefault();
    };
    on('settings-results', 'keydown', (e) => {
      if (['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) walk(e, [...results.querySelectorAll('button')]);
      else if (e.key === 'Escape' && input.value) { e.preventDefault(); e.stopPropagation(); this.clearSearch(); input.focus(); }
    });
    on('settings-groups', 'keydown', (e) => {
      if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key) || !(e.target instanceof HTMLButtonElement)) return;
      walk(e, [...document.querySelectorAll('.settings-pages [data-page]:not([hidden])')]);
    });
    // Ctrl F inside Settings finds a setting (outside, it still searches messages).
    document.addEventListener('keydown', (e) => {
      if (!dialog.open || e.defaultPrevented) return;
      if ((e.ctrlKey || e.metaKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'f') {
        e.preventDefault();
        e.stopPropagation();
        input.focus();
        input.select();
      }
    }, { signal: this.life.signal });
    // Esc clears a search first; the next Esc closes Settings.
    dialog.addEventListener('cancel', (e) => {
      if (input.value) { e.preventDefault(); this.clearSearch(); }
    }, { signal: this.life.signal });
  }

  search() {
    const input = $('settings-search');
    const results = $('settings-results');
    const query = input.value.trim();
    if (!query) { this.clearSearch(false); return; }
    const entries = settingsIndex({ cueGroups, permissions: PERM_INFO, diagnostics: this.diagnosticTerms(), owner: this.me.rank === 'owner' });
    const hits = searchSettings(query, { entries, visible: (page, target) => {
      if (!this.pageVisible(page)) return false;
      if (/^mac-(mute|deafen|ptt)-scope$/.test(target)) return hasVoiceHotkeys();
      if (target === 'kb-ptt-global') return isWindowsApp() && !!window.__noiseDesktop?.capturePttKey;
      if (page === 'keybinds' && target.startsWith('binding-')) return true; // Mounted when opened.
      // Roles, facts and health are mounted by page(). A disabled control
      // still has a useful location and often explains how to enable it.
      if (page === 'health') return this.me.rank === 'owner';
      if (page === 'access' || page === 'diag') return true;
      const el = $(target);
      if (!el) return false;
      if (target === 'mac-get-link') return isMacBrowser(); // Its page looks for the download.
      if (target === 'notif-desktop' && !isMacApp() && typeof Notification !== 'function') return false;
      for (let node = el; node && !node.hasAttribute('data-settings'); node = node.parentElement) {
        if (node.hidden && !node.hasAttribute('data-disclosure')) return false;
      }
      return true;
    } });
    $('settings-groups').hidden = true;
    results.hidden = false;
    const items = hits.map((h) => {
      const li = document.createElement('li');
      const b = document.createElement('button');
      b.type = 'button';
      b.dataset.goto = h.page;
      b.dataset.target = h.target;
      const name = document.createElement('b');
      name.textContent = h.label;
      const where = document.createElement('small');
      const link = this.link(h.page);
      const title = link.querySelector('.jl').textContent;
      const scope = link.closest('[data-group="server"]') ? 'Server' : pageFor(h.page) === 'profile' ? 'Your account' : 'This device';
      where.textContent = title + ' · ' + scope;
      b.append(name, where);
      li.append(b);
      return li;
    });
    if (!items.length) {
      const li = document.createElement('li');
      li.className = 'none';
      li.textContent = 'No settings match “' + query + '”.';
      items.push(li);
    }
    results.replaceChildren(...items);
    $('settings-search-status').textContent = hits.length ? hits.length + (hits.length === 1 ? ' setting matches ' : ' settings match ') + '“' + query + '”. Press Down to choose.' : 'No settings match “' + query + '”.';
  }

  clearSearch(clearInput = true) {
    const input = $('settings-search');
    if (clearInput && input) input.value = '';
    if (!input?.value) {
      $('settings-groups').hidden = false;
      $('settings-results').hidden = true;
      $('settings-results').replaceChildren();
      $('settings-search-status').textContent = '';
    }
  }

  goTo(page, target) {
    if (target === 'stream-advanced') target = 'more-voice';
    if (target === 'developer-advanced') target = 'desktop-advanced';
    if (['desktop-check-updates','mac-check-updates'].includes(target) && $('app-checks').hidden) target = 'app-update-review';
    if (target === 'app-update-review' && !$('app-checks').hidden) target = isMacApp() ? 'mac-check-updates' : 'desktop-check-updates';
    if (target === 'mac-mute-settings' && hasVoiceHotkeys()) { page = 'keybinds'; target = 'binding-mute'; }
    if (target === 'desktop-ptt-key') target = 'kb-ptt-global';
    if (['desktop-hotkeys', 'desktop-ptt', 'kb-ptt-global'].includes(target)) page = 'keybinds';
    if (target === 'motion-on') target = 'reduce-motion';
    if (target === 'install-title' && !$('install-phone').hidden) target = 'install-phone';
    this.clearSearch();
    if (!this.pageVisible(page)) return;
    page = pageFor(page);
    this.page(page);
    const panel = document.querySelector('[data-settings="' + page + '"]');
    const pending = this.pendingSearch = new AbortController();
    const { signal } = pending;
    const stop = () => pending.abort();
    const focus = () => {
      if (signal.aborted || this.life.signal.aborted || panel.hidden || !$('settings-editor').open) return stop();
      const field = $(target);
      if (!field || !panel.contains(field) || field.closest('[hidden]:not([data-disclosure])')) return;
      // Copy becomes available when the asynchronous device list is ready.
      if (target === 'diag-copy' && field.disabled) return;
      this.reveal(field);
      if (target === 'more-voice' && $('prefs-more').hidden) field.click();
      if (!field.checkVisibility()) return;
      stop();
      let el = field;
      if (field.matches('details')) el = field.querySelector('summary');
      else if (field.matches('[role=radiogroup]')) el = field.querySelector('input:checked:not(:disabled)') || field.querySelector('input:not(:disabled)') || field;
      else if (!field.matches('input, select, textarea, button, a[href], [tabindex], dt, h4')) {
        el = [...field.querySelectorAll('input:not(:disabled), select:not(:disabled), textarea:not(:disabled), button:not(:disabled), [tabindex]')].find(e => e.checkVisibility()) || field;
      }
      const row = el.closest('.row, .mgmt-switch, .kbrow, .cue-list > div > div, label') || el;
      if (el.matches(':disabled, [aria-disabled=true]')) {
        el = row !== el ? row : el.parentElement;
        const reason = field.title || row.title || field.getAttribute('aria-description');
        if (reason) this.note(reason);
      }
      if (!el.matches('input, select, textarea, button, summary, a[href], [tabindex]')) el.tabIndex = -1;
      row.scrollIntoView({ block: 'center' });
      el.focus({ preventScroll: true });
      row.dataset.found = 'true';
      setTimeout(() => { delete row.dataset.found; }, 1600);
    };
    // A user who changes page, types again or moves on owns focus even
    // when an earlier host request finishes late.
    const observer = new MutationObserver(focus);
    observer.observe(panel, {childList:true, subtree:true, attributes:true, attributeFilter:['hidden','disabled']});
    const timer = setTimeout(stop, 8000);
    signal.addEventListener('abort', () => { observer.disconnect(); clearTimeout(timer); }, {once:true});
    // Capture before the search field handles Enter. Its own keydown must
    // not bubble into a newly installed cancellation listener.
    for (const type of ['pointerdown', 'keydown', 'close']) $('settings-editor').addEventListener(type, stop, {capture:true, signal});
    requestAnimationFrame(focus);
  }

  // Owner-set server name and icon (Settings → Overview). The typed name and
  // a chosen icon stay in the form until a save succeeds.
  bindServerProfile(on) {
    this.server = { name: this.me.server?.name ?? null, icon_hash: this.me.server?.icon_hash ?? null, iconUrl: '' };
    this.serverDraft = null; // { content_type, data_b64, url } or 'remove'
    this.serverNameDirty = false;
    this.serverNameRev = 0;
    on('server-name-input', 'input', () => {
      this.serverNameDirty = true;
      this.serverNameRev++;
      this.saveState($('server-profile-form'), 'clear');
    });
    on('server-icon-choose', 'click', () => $('server-icon-file').click());
    on('server-icon-file', 'change', async () => {
      const file = $('server-icon-file').files[0];
      $('server-icon-file').value = '';
      if (!file) return;
      const version = ++this.serverIconVersion;
      try {
        const encoded = await encodeServerIcon(file);
        if (this.serverIconVersion !== version || this.life.signal.aborted) { URL.revokeObjectURL(encoded.url); return; }
        this.setServerDraft(encoded);
        this.setPickerState('server-icon-state', 'New icon · ' + (file.name || 'image') + ' · save to apply');
      } catch (e) {
        if (this.serverIconVersion !== version) return;
        this.setPickerState('server-icon-state', e.message, true);
      }
    });
    on('server-icon-remove', 'click', () => {
      this.serverIconVersion++;
      this.setServerDraft(this.server.icon_hash ? 'remove' : null);
      this.setPickerState('server-icon-state', this.server.icon_hash ? 'Icon removed · save to apply' : '');
    });
    on('server-profile-form', 'submit', async (e) => {
      e.preventDefault();
      if (this.me.rank !== 'owner' || $('server-profile-save').disabled) return;
      const name = $('server-name-input').value.trim();
      // What this save sends; edits made while it is pending stay drafts.
      const draft = this.serverDraft;
      const nameRev = this.serverNameRev;
      const form = $('server-profile-form');
      const save = $('server-profile-save');
      const revision = this.serverSaveRevision = (this.serverSaveRevision || 0) + 1;
      save.disabled = true;
      this.saveState(form, 'saving');
      // One op, one transaction: the name and icon are saved together or
      // not at all, so a refusal keeps both drafts in the form.
      const change = { op: 'set_server_profile' };
      if (name !== (this.server.name || '')) change.name = name;
      if (draft === 'remove') change.icon = null;
      else if (draft) change.icon = { content_type: draft.content_type, data_b64: draft.data_b64 };
      try {
        if (Object.keys(change).length > 1) {
          const result = await this.store.host('account', change);
          this.server.name = result.name ?? null;
          this.server.icon_hash = result.icon_hash ?? null;
          $('settings-server-name').textContent = this.server.name || location.host;
        }
        const newerName = this.serverNameRev !== nameRev;
        const newerIcon = this.serverDraft !== draft;
        if (!newerName) this.serverNameDirty = false;
        if (!newerIcon) {
          this.setServerDraft(null);
          this.setPickerState('server-icon-state', '');
        }
        save.disabled = false;
        this.saveState(form, 'saved', newerName || newerIcon
          ? 'Saved. Your newer changes are not saved yet.'
          : 'Saved. Everyone on this server sees the new name and icon.');
        const synced = await this.sync().catch(() => 'failed');
        if (!this.life.signal.aborted && this.serverSaveRevision === revision && this.serverNameRev === nameRev && !newerName && !newerIcon && synced !== 'ok' && synced !== undefined)
          this.saveState(form, 'saved', afterRefresh('Saved.', synced));
      } catch (error) {
        if (!this.life.signal.aborted) this.saveState(form, 'failed', error, { texts: { invalid_input: 'check the name and image' } });
      } finally {
        if (this.serverSaveRevision === revision) save.disabled = false;
      }
    });
  }

  setServerDraft(draft) {
    if (this.serverDraft && this.serverDraft !== 'remove') URL.revokeObjectURL(this.serverDraft.url);
    this.serverDraft = draft;
    this.serverIconPreview();
  }

  // app.mjs reports the current profile (from whoami and list_channels).
  setServerProfile(server, iconUrl) {
    this.server = { name: server?.name ?? null, icon_hash: server?.icon_hash ?? null, iconUrl: iconUrl || '' };
    $('settings-server-name').textContent = this.server.name || location.host;
    if (this.activePage === 'health' && this.pageVisible('health')) this.serverProfileFields();
  }

  serverProfileFields() {
    if (!this.serverNameDirty) $('server-name-input').value = this.server.name || '';
    $('server-name-input').placeholder = location.host;
    this.serverIconPreview();
  }

  serverIconPreview() {
    const preview = $('server-icon-preview');
    const url = this.serverDraft === 'remove' ? '' : this.serverDraft?.url || this.server.iconUrl;
    const label = ($('server-name-input').value.trim() || this.server.name || location.host);
    if (url) {
      const img = document.createElement('img');
      img.src = url;
      img.alt = '';
      preview.replaceChildren(img);
    } else {
      const words = label.split(/[\s._-]+/).filter(Boolean);
      preview.replaceChildren((words.length > 1 ? words[0][0] + words[1][0] : (words[0] || '?').slice(0, 2)).toUpperCase());
    }
    preview.classList.toggle('is-initials', !url);
    $('server-icon-remove').disabled = this.serverDraft === 'remove' || (!this.serverDraft && !this.server.icon_hash);
  }

  // Which server pages this member may open: their permissions (app.mjs
  // replaces this with the permission model's answer), the rank before.
  can(perm) {
    if (this.me.rank === 'owner') return true;
    const rank = { moderator: ['manage_messages', 'manage_invites', 'kick_members', 'ban_members', 'move_members', 'mute_members', 'manage_expressions', 'create_invites', 'create_expressions'] };
    return (rank[this.me.rank] || []).includes(perm);
  }
  refreshScope() {
    const owner = this.me.rank === 'owner';
    document.body.dataset.rank = this.me.rank || 'member';
    for (const [page, perms] of Object.entries(PAGE_PERMS)) {
      this.link(page).hidden = !perms.some(p => this.can(p));
    }
    for (const [group, permission] of Object.entries(PEOPLE_PERMS)) {
      const section = $('people-' + group);
      section.hidden = !this.can(permission);
      if (section.hidden) section.open = false;
    }
    $('health-content').hidden = !owner;
    $('set-t-overview').hidden = owner;
    if (!owner && this.health) this.closeHealth();
    // The server menu's Server settings opens Name & icon: shown as it is.
    if ($('server-profile-settings')) $('server-profile-settings').hidden = !this.pageVisible('overview');
    // The Server group heads the pages this member may open; members see only Emoji & sounds under it.
    $('settings-server-name').textContent = this.server?.name || location.host;
    if (!this.pageVisible('invites')) $('invite-management').replaceChildren();
    if ($('change-password-card')) $('change-password-card').hidden = !(this.me?.username || this.me?.account);
    if (!owner) $('settings-health-dot').hidden = true;
    if (this.activePage && PAGE_PERMS[this.activePage] !== undefined && !this.pageVisible(this.activePage)) this.page('profile');
    else if ($('settings-editor').open && this.activePage === 'members' && this.pageVisible('access')) this.management?.renderRoles($('roles-editor'), { fresh: false });
    if ($('settings-editor').open && this.activePage === 'emojis') { this.renderEmojiManager().catch(() => {}); this.renderSoundboardManager().catch(() => {}); }
  }

  setPickerState(id, text, isError = false) {
    const el = $(id);
    if (!el) return;
    el.textContent = text;
    if (isError) el.dataset.state = 'error';
    else delete el.dataset.state;
  }

  profileFields() {
    this.pictureVersion++;
    this.pickAvatar(undefined);
    this.avatarName = '';
    $('profile-image').value = '';
    $('profile-name').value = this.me.display_name;
    if ($('profile-bio')) $('profile-bio').value = this.me.bio || '';
    this.preview();
  }

  profileChanged() {
    const name = $('profile-name').value.trim();
    const bio = $('profile-bio') ? $('profile-bio').value.trim() : (this.me.bio || '');
    return !!name && (name !== this.me.display_name || bio !== (this.me.bio || '') || !!this.avatar || (this.avatar === '' && !!this.me.avatar_hash));
  }

  preview(errorText = '') {
    $('profile-form').querySelector('button[type="submit"]').disabled = $('profile-form').getAttribute('aria-busy') === 'true' || !this.profileChanged();
    const row = { ...this.me, ...(this.avatar !== undefined && { avatar_hash: null }) };
    const badge = this.badge('member', row, $('profile-name').value || this.me.display_name);
    if (this.avatar?.url) showImage(badge, this.avatar.url, this.avatar.rgba, this.avatar.animated);
    else if (this.avatar?.rgba) paint(badge, this.avatar.rgba);
    $('profile-preview').replaceChildren(badge);
    const hasCustom = !!this.avatar || (this.avatar === undefined && !!this.me.avatar_hash);
    $('profile-default').disabled = !hasCustom;
    if (errorText) {
      this.setPickerState('profile-image-state', errorText, true);
    } else if (this.avatar) {
      this.setPickerState('profile-image-state', 'Selected · ' + (this.avatarName || 'image') + ' (save to apply)');
    } else if (this.avatar === '' && this.me.avatar_hash) {
      this.setPickerState('profile-image-state', 'Default avatar (save to apply)');
    } else if (this.savedPosterHash && this.savedPosterHash === this.me.avatar_hash) {
      this.setPickerState('profile-image-state', 'This server saved only the first frame of your GIF.');
    } else if (this.me.avatar_hash) {
      this.setPickerState('profile-image-state', 'Custom avatar.');
    } else {
      this.setPickerState('profile-image-state', 'Using default avatar.');
    }
  }

  createChannelPreview(errorText = '') {
    const kind = $('channel-kind')?.value || 'text';
    const badge = this.badge('channel', { kind, icon_hash: null });
    if (this.createIcon) paint(badge, this.createIcon);
    $('channel-preview')?.replaceChildren(badge);
    const resetBtn = $('channel-image-default');
    if (resetBtn) resetBtn.disabled = !this.createIcon;
    if (errorText) {
      this.setPickerState('channel-image-state', errorText, true);
    } else if (this.createIcon) {
      this.setPickerState('channel-image-state', 'Selected · ' + (this.createIconName || 'image'));
    } else {
      this.setPickerState('channel-image-state', 'Using default icon');
    }
  }

  options() {
    const set = (id, options) => {
      const select = $(id), previous = select.value;
      select.replaceChildren(...options);
      if (options.some((o) => o.value === previous)) select.value = previous;
    };
    for (const id of ['channel-section', 'manage-section']) set(id, [
      new Option('No section', ''), ...this.sections.map((s) => new Option(s.name, s.section_id)),
    ]);
    set('manage-channel', this.channels.map((c) => new Option(c.name, c.channel_id)));
    this.manageFields();
  }

  syncManagePickerButtons() {
    const channel = this.channels.find((c) => c.channel_id === Number($('manage-channel').value));
    const busy = $('icon-form').getAttribute('aria-busy') === 'true';
    $('manage-channel').disabled = !!document.querySelector('#icon-form[aria-busy=true], #move-form[aria-busy=true], #topic-form[aria-busy=true]');
    $('manage-choose').disabled = !channel || busy;
    $('channel-default').disabled = !channel || !channel.icon_hash || busy;
  }

  manageFields(errorText = '') {
    const channel = this.channels.find((c) => c.channel_id === Number($('manage-channel').value));
    $('manage-section').value = this.moveDraft ?? (channel?.section_id || '');
    $('move-form').hidden = $('icon-form').hidden = $('topic-form').hidden = !channel;
    if (!this.topicDirty) $('manage-topic').value = channel?.topic || '';
    if (channel) {
      $('manage-preview').replaceChildren(this.badge('channel', channel));
      if (errorText) this.setPickerState('manage-image-state', errorText, true);
      else if (this.iconDraft) this.setPickerState('manage-image-state', this.iconDraft.name || 'Default icon');
      else this.setPickerState('manage-image-state', channel.icon_hash ? 'Custom icon' : 'Using default icon');
    } else {
      $('manage-preview').replaceChildren();
      this.setPickerState('manage-image-state', '');
    }
    this.syncManagePickerButtons();
  }

  async listInputs() {
    let devices = [];
    try { devices = await navigator.mediaDevices.enumerateDevices(); } catch {}
    if (this.life.signal.aborted) return;
    const options = new Map([['', 'System default']]);
    for (const d of devices) if (d.kind === 'audioinput' && d.deviceId && d.deviceId !== 'default')
      options.set(d.deviceId,d.label || 'Microphone '+options.size);
    const id = this.prefs.inputId;
    if (!options.has(id)) options.set(id,'Saved microphone (unavailable)');
    $('prefs-input').replaceChildren(...Array.from(options, ([value,label]) => new Option(label,value)));
    $('prefs-input').value = id;
    this.devices = devices;
    this.paintBluetooth();
  }
  // W182: beside the choice that causes it.
  paintBluetooth() {
    const hint = bluetoothHint(this.devices || [], this.prefs.inputId, this.media.outputId, this.media.macCall?.systemOutput());
    const note = $('sd-bluetooth');
    if (note.textContent !== hint) note.textContent = hint;
    note.hidden = !hint;
  }
  async listOutputs(chosen) {
    if (!this.outputsSupported) {
      this.speakerNote('Your system controls playback. Choose a speaker in system sound settings.');
      return;
    }
    const request = this.outputRequest = Symbol();
    let devices = [];
    try { devices = await navigator.mediaDevices.enumerateDevices(); } catch {}
    if (this.life.signal.aborted || this.outputRequest !== request) return;
    const options = new Map([['', 'System default']]);
    // Never use a placeholder, OS alias or unavailable device as an identity.
    this.outputNames = new Map();
    if (chosen) devices = [...devices, { kind: 'audiooutput', deviceId: chosen.deviceId, label: chosen.label }];
    for (const device of devices) {
      if (device.kind !== 'audiooutput' || !device.deviceId) continue;
      if (!['default', 'communications'].includes(device.deviceId) && device.label?.trim())
        this.outputNames.set(device.deviceId, device.label.trim());
      options.set(device.deviceId, device.label || 'Speaker ' + options.size);
    }
    if (!options.has(this.media.outputId)) options.set(this.media.outputId, 'Previous speaker');
    const select = $('audio-output');
    select.replaceChildren(...Array.from(options, ([value, label]) => new Option(label, value)));
    select.value = this.media.outputId;
    this.renderProfiles?.();
    this.describeOutput();
  }

  open(page, fallbackOpener = null) {
    const list = !page && document.body.dataset.layout === 'phone';
    if (!this.pageVisible(page)) page = 'profile';
    this.createIcon = undefined;
    this.createIconName = '';
    $('channel-image').value = '';
    if (!$('settings-editor').open) {
      this.closeHealth();
      const active = document.activeElement;
      this.opener = (active && active !== document.body && active instanceof HTMLElement ? active : null) || fallbackOpener;
    }
    this.options(); this.profileFields(); this.createChannelPreview();
    if (!$('settings-editor').open) { this.refreshHealthDot(); $('settings-editor').showModal(); }
    this.media?.placeDeviceNotices?.();
    if (list) return this.showPageList('profile');
    this.page(page);
    if (!ROUTES.get(page)?.[1] && (page !== 'health' || this.me.rank !== 'owner')) this.link(page)?.focus();
  }

  showPageList(previous = this.activePage) {
    this.pendingSearch?.abort();
    this.clearSearch();
    this.page('profile');
    $('settings-editor').classList.add('page-list');
    this.link('profile').setAttribute('aria-pressed', 'false');
    this.link(previous)?.focus();
  }

  keepSelectedTabInView() {
    const nav = document.querySelector('.settings-pages');
    const active = nav?.querySelector('[aria-pressed="true"]');
    if (!nav || !active) return;
    const nr = nav.getBoundingClientRect();
    const ar = active.getBoundingClientRect();
    if (nav.scrollWidth > nav.clientWidth) {
      const style = getComputedStyle(nav);
      const padL = parseFloat(style.paddingLeft) || 0;
      const padR = parseFloat(style.paddingRight) || 0;
      if (ar.left < nr.left + padL) nav.scrollLeft -= nr.left + padL - ar.left;
      else if (ar.right > nr.right - padR) nav.scrollLeft += ar.right - (nr.right - padR);
    }
    if (nav.scrollHeight > nav.clientHeight) {
      if (ar.top < nr.top) nav.scrollTop -= nr.top - ar.top;
      else if (ar.bottom > nr.bottom) nav.scrollTop += ar.bottom - nr.bottom;
    }
  }

  page(page) {
    this.pendingSearch?.abort();
    if (!this.pageVisible(page)) return;
    const target = ROUTES.get(page)?.[1];
    if (target) {
      if (page === 'stream' && !canShareScreen()) return this.goTo('media', 'game-volume');
      if (page === 'developer' && document.querySelector('[data-row=statusline]').hidden) return this.goTo('desktop', 'share-details-on');
      return this.goTo(pageFor(page), target);
    }
    page = pageFor(page);
    $('settings-editor').classList.remove('page-list');
    if (this.activePage === 'keybinds' && page !== 'keybinds') this.keybinds?.cancelCapture();
    if (this.activePage === 'media' && page !== 'media') { this.micTester?.stop(); this.stopMeter(); }
    if (page !== 'health') this.closeHealth();
    this.activePage = page;
    this.note('');
    for (const link of document.querySelectorAll('[data-page]')) {
      const on = link.dataset.page === page;
      link.setAttribute('aria-pressed', String(on));
    }
    for (const panel of document.querySelectorAll('[data-settings]')) {
      panel.hidden = panel.dataset.settings !== page;
      if (!panel.hidden) panel.scrollTop = 0;
    }
    if (page === 'health') this.serverProfileFields();
    if (page === 'health' && this.me.rank === 'owner' && !this.health) {
      this.health = mountHealth($('health-content'), {
        store: this.store, me: this.me, signal: this.life.signal, serverName: () => this.server?.name,
        onDraw: () => this.keepSelectedTabInView(),
      });
    }
    this.keepSelectedTabInView();
    if (page === 'members' && this.pageVisible('invites')) renderInviteManagement($('invite-management'), this.store, this.life.signal,
      (form, write, label, opts) => this.saveField(form, write, label, { ...opts, receipt: $('invite-revoke-status'), sync: false }), this.members);
    if (page === 'emojis') { this.renderEmojiManager().catch(() => {}); this.renderSoundboardManager().catch(() => {}); }
    if (page === 'profile') $('connection-host').textContent = location.host;
    // In a browser, the Windows app page offers this server's installer
    // (looked up when the page first opens, not at start).
    if (page === 'desktop' && isMacBrowser()) macDownloadURL().then(href => {
      if (this.life.signal.aborted || !href) return;
      $('mac-get').hidden = false;
      $('mac-get-link').href = href;
      $('desktop-note').textContent = 'Noise for Mac requires Apple Silicon.';
    });
    else if (page === 'desktop' && isWindowsBrowser() && !window.__noiseDesktop) windowsDownload().then((d) => {
      const link = $('windows-get-link');
      link.href = d.href;
      if (d.local) link.setAttribute('download', '');
      else link.removeAttribute('download');
      link.textContent = 'Download Noise for Windows' + (d.version ? ' ' + d.version : '');
      $('windows-get-sum').textContent = d.sha256 ? 'SHA-256 ' + d.sha256 : '';
    });
    if (page === 'members' && this.pageVisible('access')) this.management?.renderRoles($('roles-editor'));
    if (page === 'members' && this.pageVisible('bans')) this.management?.renderBans($('bans-editor'));
    if (page === 'media') { this.listInputs(); this.listOutputs(); this.reflectVoice?.(); this.syncDuck(); this.paintPttKey(); this.startMeter(); }
    if (page === 'notif') this.notifFields();
    if (page === 'desktop') this.diagFields();
    if (page === 'members') this.renderMembers();
    if (page === 'desktop') this.loadDesktopState().catch((e) => this.toast('Couldn’t read desktop settings' + (e?.message ? ': ' + e.message : '.'), 'err'));
    if (page === 'keybinds') this.keybindsPage();
  }

  // Settings › Keybinds (work package 9): a self-contained module mounted
  // here once per session; work package 10's settings mount it the same way.
  keybindsPage() {
    if (!this.keybinds) {
      const bridge = isMacApp() ? null : window.__noiseDesktop;
      this.keybinds = mountKeybinds($('keybinds-page'), {
        toast: (...args) => this.toast(...args),
        desktop: () => bridge ? { ...this.desktop, globalHotkeys: this.desktop?.globalHotkeys !== false, pttEnabled: !!this.desktop?.pttEnabled, pttLabel: this.desktop?.pttLabel || '' } : null,
        saveDesktopHotkey: bridge?.captureHotkey ? async (id, picked, active = () => true) => {
          picked ||= await bridge.captureHotkey({ allowModifiers: true });
          if (!active() || picked?.vk == null || picked?.mods == null) return;
          await this.saveDesktopPrefs({ [id + 'Vk']: picked.vk, [id + 'Mods']: picked.mods }, active);
          if (active()) await this.loadDesktopState();
        } : null,
        cancelDesktopCapture: () => bridge?.cancelCaptureHotkey?.(),
        captureDesktopPtt: bridge?.capturePttKey ? (active) => this.captureDesktopPttKey(active) : null,
        signal: this.life.signal,
      });
    } else this.keybinds.draw();
    if (window.__noiseDesktop) this.loadDesktopState().then(() => this.keybinds?.draw()).catch(() => {});
  }

  // The health page polls while it is open; it stops when the page or the
  // dialog closes.
  closeHealth() {
    this.health?.destroy();
    this.health = null;
    $('health-content').replaceChildren();
  }

  // One confirmed switch for both native hosts. Reads and state events
  // never register a login item. Only a change to this switch can write.
  bindStartup() {
    const { signal } = this.life;
    const input = $('desktop-startup'), row = $('desktop-startup-row'), help = $('desktop-startup-help');
    const mac = window.noiseMac, win = !mac && window.__noiseDesktop;
    let confirmed, revision = 0, pending = false, modern = false;
    const show = state => {
      if (signal.aborted || !['off', 'enabled', 'requiresApproval', 'unavailable'].includes(state)) return;
      revision++;
      confirmed = state;
      input.checked = state === 'enabled' || state === 'requiresApproval';
      help.hidden = state !== 'requiresApproval';
      input.setAttribute('aria-describedby', help.hidden ? 'scope-desktop' : help.id + ' scope-desktop');
      row.hidden = state === 'unavailable';
      if ($('settings-search').value) this.search();
    };
    row.hidden = true;
    if (mac?.features?.includes('startAtLogin')) {
      window.addEventListener('noise-mac', ({detail}) => {
        if (detail?.type === 'startAtLogin') show(detail.state);
      }, { signal });
      this.readLogin = async () => {
        const before = revision;
        const state = await mac.request('startAtLogin', {});
        if (!pending && before === revision) show(state);
      };
      this.readLogin().catch(() => {});
    } else if (win) {
      this.readWindowsLogin = prefs => {
        if (pending) return;
        modern = !!win.setStartAtLogin && typeof prefs.startAtLogin === 'boolean';
        const value = modern ? prefs.startAtLogin : win.setPrefs && prefs.launchOnStartup;
        if (typeof value === 'boolean') show(value ? 'enabled' : 'off');
      };
    } else return;
    input.addEventListener('change', async () => {
      if (pending || row.hidden || !confirmed) return;
      const enabled = input.checked, before = ++revision;
      pending = input.disabled = true;
      try {
        if (mac) {
          const state = await mac.request('startAtLogin', { enabled });
          if (before === revision) {
            show(state);
            if (before === revision) throw Error();
          }
        } else {
          if (!modern) await this.saveDesktopPrefs({ launchOnStartup:enabled });
          const value = modern ? await win.setStartAtLogin(enabled) : this.desktop.launchOnStartup;
          if (typeof value !== 'boolean') throw Error();
          if (signal.aborted) return;
          this.desktopRevision = (this.desktopRevision || 0) + 1;
          this.desktop[modern ? 'startAtLogin' : 'launchOnStartup'] = value;
          show(value ? 'enabled' : 'off');
        }
      } catch {
        if (!signal.aborted && before === revision) {
          show(confirmed);
          this.toast('Couldn’t change Start at login.', 'err');
        }
      } finally {
        pending = false;
        if (!signal.aborted) input.disabled = false;
      }
    }, { signal });
  }

  // Noise for Windows (WebView2) exposes `window.__noiseDesktop`; browsers
  // show the explanation when the native controls are unavailable.
  initDesktop() {
    const bridge = window.__noiseDesktop;
    const signal = this.life.signal;
    this.bindStartup();
    watchMacKeys(signal);
    const syncPages = () => {
      const phone = !bridge && !isMacApp() && isMobileDevice();
      $('install-card').hidden = !phone;
      for (const id of ['share-resolution', 'share-fps', 'share-codec', 'share-bitrate', 'share-audio']) {
        $(id).closest('.row').hidden = !canShareScreen();
      }
      // The bar it adds has no room on a phone.
      const noBar = document.body.dataset.layout === 'phone';
      document.querySelector('[data-row="statusline"]').hidden = noBar;
      document.querySelector('[data-row="share-details"]').hidden = !canShareScreen();
      document.querySelector('[data-row="desktop-notify"]').hidden = phone;
      if (document.body.dataset.layout !== 'phone' && $('settings-editor').classList.contains('page-list')) this.page('profile');
      if (this.activePage === 'keybinds' && !this.pageVisible('keybinds') && $('settings-editor').open) {
        this.page('accessibility');
        this.link(this.activePage).focus();
      }
      if ($('settings-search').value) this.search();
    };
    window.addEventListener('noise:layout', syncPages, { signal });
    window.addEventListener('noise:keybinds', syncPages, { signal });
    syncPages();
    if (isMacApp()) {
      // The Mac publisher accepts only Auto, H.264 and HEVC. An older
      // preference from another renderer stays intact until edited.
      for (const option of document.querySelectorAll('[name="share-codec"]')) {
        option.closest('label').hidden = option.disabled = !['auto', 'h264', 'h265'].includes(option.value);
      }
      $('sd-sa').textContent = 'Start with app audio for windows and games. Screens start without audio. You can change this before sharing.';
    }
    if (!nativeShares()) {
      for (const option of document.querySelectorAll('[name="share-bitrate"]')) option.closest('label').hidden = Number(option.value) > 30;
      $('sd-fps').textContent = 'Higher is smoother for games. In a browser, 4K goes up to 60 fps.';
    }
    if (isMacApp() || isMacBrowser()) {
      $('desktop-note').hidden = isMacApp();
      if (!isMacApp()) $('desktop-note').textContent = 'Checking for the Apple Silicon download…';
      $('windows-controls').hidden = $('windows-explanation').hidden = $('windows-get').hidden = true;
      $('mac-controls').hidden = !isMacApp();
      const mac = window.noiseMac;
      const row = $('desktop-overlay-row');
      row.hidden = true;
      if (mac?.features?.includes('gameOverlay')) {
        // Use the same row, help and search target on both desktops (W202).
        const overlay = $('desktop-overlay');
        let saved, revision = 0;
        const show = corner => {
          if (signal.aborted || !Array.from(overlay.options).some(o => o.value === corner)) return;
          revision++;
          overlay.value = saved = corner;
          row.hidden = false;
          this.media.setGameOverlay(corner !== 'off');
          if ($('settings-search').value) this.search();
        };
        window.addEventListener('noise-mac', ({ detail }) => {
          if (detail?.type === 'gameOverlay') show(detail.corner);
        }, { signal });
        overlay.addEventListener('change', async () => {
          const start = revision;
          overlay.disabled = true;
          try {
            const corner = await mac.request('gameOverlay', { corner: overlay.value });
            if (revision === start) show(corner);
          } catch {
            if (signal.aborted) return;
            overlay.value = saved;
            this.toast('Couldn’t save your overlay position.', 'err');
          } finally {
            if (!signal.aborted) overlay.disabled = false;
          }
        }, { signal });
        overlay.disabled = false;
        mac.request('gameOverlay', {}).then(corner => { if (!revision) show(corner); }).catch(() => {});
      }
      $('mac-mute-settings').hidden = !isMacApp() || hasVoiceHotkeys();
      $('mac-mute-settings').addEventListener('click', () => {
        this.page('keybinds');
        $('binding-mute')?.focus();
      }, { signal });
      return;
    }
    $('windows-controls').hidden = $('windows-options').hidden = $('windows-keys').hidden = !bridge;
    $('windows-explanation').hidden = $('windows-get').hidden = !!bridge || !isWindowsBrowser() || isMobileDevice();
    if (!bridge) return;
    for (const input of document.querySelectorAll('[data-desktop-pref]')) {
      input.addEventListener('change', async () => {
        const key = input.dataset.desktopPref;
        const value = input.checked;
        input.disabled = true;
        try {
          await this.saveDesktopPrefs({ [key]: value });
          if (!signal.aborted && input.closest('#windows-keys')) this.keybinds?.draw();
          if (!signal.aborted) this.note(input.closest('label').textContent.trim() + (value ? ' on' : ' off'));
        } catch (e) {
          if (signal.aborted) return;
          input.checked = !value;
          this.toast('Couldn’t save this desktop setting' + (e?.message ? ': ' + e.message : '.'), 'err');
        } finally {
          input.disabled = false;
        }
      }, { signal });
    }
    const overlay = $('desktop-overlay');
    if (overlay && typeof bridge.reportGameOverlay === 'function') {
      overlay.addEventListener('change', async () => {
        overlay.disabled = true;
        try {
          await this.saveDesktopPrefs({ gameOverlay: overlay.value });
          if (!signal.aborted) this.note('Overlay: ' + overlay.selectedOptions[0].textContent);
        } catch {
          overlay.value = this.desktop?.gameOverlay || 'off';
          if (!signal.aborted) this.toast('Couldn’t save your overlay position.', 'err');
        } finally {
          overlay.disabled = false;
        }
      }, { signal });
      window.addEventListener('noise-desktop-prefs', ({detail}) => {
        if (typeof detail?.gameOverlay === 'string') this.applyDesktopState({ gameOverlay: detail.gameOverlay });
      }, { signal });
    }
    if (typeof bridge.resetSitePermissions === 'function') {
      $('desktop-reset-row').hidden = false;
      const button = $('desktop-permissions');
      button.addEventListener('click', async () => {
        if (button.disabled) return;
        button.disabled = true;
        $('desktop-reset-status').textContent = 'Resetting permissions…';
        try {
          const reset = await bridge.resetSitePermissions();
          if (reset === false) throw Error();
          if (!signal.aborted) $('desktop-reset-status').textContent = 'Permissions reset.';
        } catch {
          if (!signal.aborted) $('desktop-reset-status').textContent = 'Couldn’t reset permissions. Try again.';
        } finally {
          if (!signal.aborted) button.disabled = false;
        }
      }, { signal });
    }
    $('desktop-check-updates').addEventListener('click', () => this.checkDesktopUpdates(), { signal });
    // Load the saved push-to-talk setup right away so the live call honours it.
    this.loadDesktopState().catch(() => {});
  }

  applyDesktopState(state) {
    const prefs = state?.prefs && typeof state.prefs === 'object' ? { ...state, ...state.prefs } : state;
    if (!prefs || typeof prefs !== 'object') return;
    this.desktop = { ...(this.desktop || {}), ...prefs };
    // Keep the flattened values only: a nested copy would win over newer
    // values the next time this.desktop is applied again.
    delete this.desktop.prefs;
    this.readWindowsLogin?.(this.desktop);
    if (typeof window.__noiseDesktop?.reportGameOverlay === 'function' && typeof this.desktop.gameOverlay === 'string') {
      $('desktop-overlay-row').hidden = false;
      $('desktop-overlay').value = this.desktop.gameOverlay;
      this.media?.setGameOverlay?.(this.desktop.gameOverlay !== 'off');
    }
    try {
      const d = this.desktop;
      localStorage.setItem(DESKTOP_KEYS_STORE, JSON.stringify({ globalHotkeys: d.globalHotkeys !== false, muteVk: d.muteVk, muteMods: d.muteMods, deafenVk: d.deafenVk, deafenMods: d.deafenMods }));
    } catch {}
    $('watch-native-gpu').parentElement.hidden = typeof window.__noiseDesktop?.nativeWatchCodecs !== 'function';
    $('share-native-gpu').parentElement.hidden = this.desktop.nativeShareAvailable !== true;
    $('share-hdr').parentElement.hidden = this.desktop.nativeShareAvailable !== true || this.desktop.streaming?.hdr !== true;
    const nativeStatus = $('share-native-status');
    const encoders = this.desktop.streaming?.codecs;
    // Keep availability in the accessible description. Only a problem needs a visible line.
    const capture = hasStreamingBridge(window.__noiseDesktop, this.desktop);
    nativeStatus.hidden = this.desktop.nativeShareAvailable !== true || !!(capture && encoders?.length);
    nativeStatus.title = encoders?.map(c => c.toUpperCase()).join(', ') || '';
    nativeStatus.textContent = !capture
      ? 'This Windows client needs an update for native capture.'
      : encoders?.length
      ? 'Hardware capture available'
      : 'No usable NVIDIA encoder detected at startup. Noise will use browser capture.';
    for (const input of document.querySelectorAll('[data-desktop-pref]')) {
      const value = this.desktop[input.dataset.desktopPref];
      if (typeof value === 'boolean') input.checked = value;
    }
    this.syncDuck();
    this.paintPttKey();
    this.media?.setDesktopPtt?.(!!this.desktop.pttEnabled, this.desktop.pttLabel || '', this.desktop.pttVk);
  }

  async loadDesktopState() {
    if (this.readLogin) return this.readLogin();
    const bridge = window.__noiseDesktop;
    if (!bridge?.getState) return;
    const revision = this.desktopRevision;
    const state = await bridge.getState();
    if (!this.life.signal.aborted && this.desktopRevision === revision) this.applyDesktopState(state);
  }

  async saveDesktopPrefs(changes, active = () => true) {
    const bridge = window.__noiseDesktop;
    if (!bridge?.setPrefs) throw Error('This version of Noise for Windows can’t change settings.');
    const write = async () => {
      if (this.life.signal.aborted || !active()) return;
      const result = await bridge.setPrefs(changes);
      if (this.life.signal.aborted) return;
      this.desktopRevision = (this.desktopRevision || 0) + 1;
      this.applyDesktopState(result && typeof result === 'object' ? { ...changes, ...result } : changes);
    };
    const pending = (this.desktopWrite || Promise.resolve()).then(write);
    this.desktopWrite = pending.catch(() => {});
    return pending;
  }

  async captureDesktopPttKey(active = () => true) {
    const bridge = window.__noiseDesktop;
    if (!bridge?.capturePttKey || this.capturingPtt) return;
    this.capturingPtt = true;
    try {
      const picked = await bridge.capturePttKey();
      if (this.life.signal.aborted || !active()) return;
      const pttVk = picked?.pttVk ?? picked?.vk;
      const pttLabel = picked?.pttLabel ?? picked?.label;
      if (pttVk == null || !pttLabel) {
        this.applyDesktopState(this.desktop || {});
        return;
      }
      await this.saveDesktopPrefs({ pttVk, pttLabel }, active);
      if (!active()) return;
      this.toast('Push-to-talk key set to ' + pttLabel + '.');
    } catch (e) {
      if (e?.message === 'Cancelled') return 'cancelled';
      if (active() && !this.life.signal.aborted) this.toast('Couldn’t set the push-to-talk key' + (e?.message ? ': ' + e.message : '.'), 'err');
    } finally {
      this.capturingPtt = false;
      if (!this.life.signal.aborted) this.applyDesktopState(this.desktop || {});
    }
  }

  async checkDesktopUpdates() {
    const bridge = window.__noiseDesktop;
    const status = $('desktop-update-status');
    const control = $('desktop-check-updates');
    if (!bridge?.checkUpdates) return;
    control.disabled = true;
    status.replaceChildren(document.createTextNode('Checking for updates…'));
    try {
      const info = (await bridge.checkUpdates()) || {};
      if (this.life.signal.aborted) return;
      const current = info.current ?? info.currentVersion ?? info.current_version ?? this.desktop?.version ?? '';
      const latest = info.latest ?? info.latestVersion ?? info.latest_version ?? '';
      const url = info.url ?? info.downloadUrl ?? info.download_url ?? '';
      const available = info.updateAvailable ?? info.update_available ?? info.available ?? (!!latest && !!current && latest !== current);
      if (info.error) {
        status.replaceChildren(document.createTextNode('Couldn’t check for updates: ' + info.error));
      } else if (available) {
        status.replaceChildren(document.createTextNode('Noise ' + (latest || 'update') + ' is available' + (current ? ' (you have ' + current + ')' : '') + '. '));
        // Only the native check knows which releases Setup can verify.
        // Host-only builds and UI tags still have a manual download path.
        const href = safeHref(url);
        const location = href && new URL(href);
        const fromHost = info.source === 'host';
        const manual = href && (fromHost
          ? info.host?.url === href && location.origin === info.host.origin && location.pathname.startsWith('/download/')
            && (location.protocol === 'https:' || /^(localhost|127(?:\.\d{1,3}){3}|\[::1\])$/i.test(location.hostname))
          : href === 'https://github.com/jmpijll/noise/releases' || href.startsWith('https://github.com/jmpijll/noise/releases/'));
        if (bridge.prepareUpdate && bridge.installUpdate && this.showWindowsUpdate?.(info)) {
          status.textContent = current ? 'Noise ' + current : 'Not checked yet';
          return;
        }
        if (manual && bridge.openExternal) {
          const link = document.createElement('a');
          link.href = href;
          link.textContent = fromHost ? 'Download from this server' : 'Open GitHub releases';
          link.rel = 'noopener noreferrer';
          const progress = document.createElement('span');
          link.addEventListener('click', async (e) => {
            e.preventDefault();
            try {
              await bridge.openExternal(href);
              progress.textContent = ' Opened in your browser.';
            } catch (error) {
              progress.textContent = ' ' + (error?.message || 'Couldn’t open the download. Try again.');
            }
          });
          status.append(link, progress);
        } else status.append('No verified download link is available. Check again later.');
      } else {
        status.replaceChildren(document.createTextNode('Noise is up to date' + (current ? ' (' + current + ')' : '') + '.'));
      }
      if (!info.error && info.note) status.append(document.createTextNode(' ' + info.note));
    } catch (e) {
      if (!this.life.signal.aborted) status.replaceChildren(document.createTextNode('Couldn’t check for updates' + (e?.message ? ': ' + e.message : '.')));
    } finally {
      control.disabled = false;
    }
  }

  // An upload form this member may not use: hidden, with the reason in its
  // place (rc.4 permissions).
  uploadGate(id, allowed, reason) {
    const form = $(id);
    form.hidden = !allowed;
    let note = form.nextElementSibling?.classList.contains('upload-gate') ? form.nextElementSibling : null;
    if (!allowed && !note) { note = document.createElement('p'); note.className = 'media-hint upload-gate'; form.after(note); }
    if (note) { note.textContent = reason; note.hidden = allowed; }
  }

  renderEmojiManager() {
    return this.renderExpressions({
      list: 'emoji-manager-list', form: 'emoji-upload-form', add: 'add emoji', op: 'list_emojis', key: 'emojis',
      empty: 'No custom emoji yet.', what: 'custom emoji', cache: true,
      label: (em) => ':' + em.name + ':', remove: (em) => ({ op: 'delete_emoji', emoji_id: em.emoji_id }),
      receipt: 'emoji-delete-status', redraw: () => this.renderEmojiManager(),
    });
  }

  renderSoundboardManager() {
    return this.renderExpressions({
      blocked: clipUploadBlock(), list: 'soundboard-manager-list', form: 'soundboard-upload-form', add: 'upload clips', op: 'list_soundboard', key: 'clips',
      empty: 'No soundboard clips yet.', what: 'soundboard', cache: false,
      label: (clip) => `${clip.emoji || '🔊'} ${clip.name} · ${formatDuration(clip.duration_ms)}`,
      own: (clip) => clip.uploaded_by === this.me.member_id,
      remove: (clip) => ({ op: 'delete_soundboard_clip', clip_id: clip.clip_id }),
      receipt: 'sound-delete-status', redraw: () => this.renderSoundboardManager(),
    });
  }

  // Settings' emoji or soundboard list: one card per item, with Delete for
  // those who manage expressions (and, `own`, an item's uploader). Emoji
  // (`cache`) keeps its cards between draws and drops a reply a newer draw
  // overtook.
  async renderExpressions(k) {
    const list = $(k.list);
    if (!list) return;
    const isMod = this.can('manage_expressions');
    const may = this.can('create_expressions');
    this.uploadGate(k.form, may && !k.blocked, may ? k.blocked : 'You need the Add emoji & sounds permission to ' + k.add + '.');
    const request = {};
    if (k.cache) this.emojiListRequest = request;
    const stale = () => this.life.signal.aborted || (k.cache && this.emojiListRequest !== request);
    try {
      const { [k.key]: items = [] } = await this.store.host('account', { op: k.op });
      if (stale()) return;
      if (!items.length) {
        if (k.cache) this.emojiCards = null;
        const empty = document.createElement('p');
        empty.className = 'empty';
        empty.textContent = k.empty;
        list.replaceChildren(empty);
        return;
      }
      const rows = items.map((item) => {
        const previous = k.cache && this.emojiCards?.get(String(item.emoji_id));
        if (previous && !!previous.querySelector('button') === isMod && previous.dataset.name === item.name) return previous;
        const card = document.createElement('div');
        card.className = 'manager-item';
        if (k.cache) {
          card.dataset.emojiId = String(item.emoji_id);
          card.dataset.name = item.name;
        }
        const label = document.createElement('span');
        label.textContent = k.label(item);
        card.append(label);
        if (isMod || k.own?.(item)) {
          const del = document.createElement('button');
          del.type = 'button';
          del.className = 'chrome-btn';
          del.textContent = 'Delete';
          const remove = () => this.saveField(card, async () => {
            await this.store.host('account', k.remove(item));
            return async () => {
              await this.onExtrasChanged?.();
              await k.redraw();
            };
          }, 'Deleted.', { draft: () => item.name, retry: remove, sync: false, receipt: $(k.receipt) });
          del.onclick = remove;
          card.append(del);
        }
        return card;
      });
      if (k.cache) this.emojiCards = new Map(rows.map(card => [card.dataset.emojiId, card]));
      list.replaceChildren(...rows);
    } catch (e) {
      if (k.cache) {
        if (stale()) return;
        if (this.failure(e).kind === 'permission') this.emojiCards = null;
      }
      list.textContent = 'Couldn’t refresh ' + k.what + ': ' + e.message;
      throw e;
    }
  }

  close() {
    this.micTester?.stop();
    this.stopMeter();
    clearTimeout(this.toastTimer);
    if (this.serverDraft && this.serverDraft !== 'remove') URL.revokeObjectURL(this.serverDraft.url);
    this.serverDraft = null;
    this.keybinds?.cancelCapture();
    this.keybinds?.stop();
    this.closeHealth();
    this.pendingSearch?.abort();
    this.life.abort();
    this.pictures.clear();
    if ($('settings-editor').open) $('settings-editor').close();
    for (const form of $('settings-editor').querySelectorAll('form')) {
      form.reset();
      const submit = form.querySelector('button[type="submit"]');
      if (submit) submit.disabled = false;
    }
  }
}
