import { videoType } from './chat-video.mjs';

const images = new Set(['image/png', 'image/jpeg', 'image/webp', 'image/avif', 'image/gif']);

// Like a native paste, take one file per item before considering text.
// Chromium often provides the same screenshot as PNG, HTML and a URL.
export async function readChatClipboard(clipboard) {
  const files = [];
  let text = '';
  try {
    for (const item of await clipboard.read()) {
      const type = item.types.find(t => images.has(t) || videoType({ type: t }));
      if (type) {
        const blob = await item.getType(type);
        const ext = type.split('/')[1].replace('quicktime', 'mov').replace('x-matroska', 'mkv');
        files.push(blob instanceof File ? blob : new File([blob], 'clipboard-' + (files.length + 1) + '.' + ext, { type }));
      } else {
        // Preserve actual Files when a browser exposes them. Never invent
        // attachments from the HTML/RTF alternatives of a text selection.
        for (const t of item.types) {
          if (t.startsWith('text/')) continue;
          const file = await item.getType(t);
          if (file instanceof File) { files.push(file); break; }
        }
        if (!files.length && item.types.includes('text/plain'))
          text += await (await item.getType('text/plain')).text();
      }
    }
  } catch {
    if (files.length) throw new Error('incomplete clipboard');
  }
  if (files.length) return { files };
  return { text: text || await clipboard.readText() };
}
// A file that is not an image downloads by itself once on screen only up to
// this size (rc.3 PERF-04; offline.mjs FILE_AUTO_BYTES is the same limit for
// the backfill); a bigger one waits for its Download button.
export const AUTO_FILE_BYTES = 1024 * 1024;
// An inline image loads by itself up to this size (offline.mjs
// IMAGE_AUTO_BYTES, the backfill's limit); a bigger one waits for its button.
export const AUTO_IMAGE_BYTES = 16 * 1024 * 1024;
export function fileSize(bytes) {
  return bytes >= 1048576
    ? (bytes / 1048576).toLocaleString(undefined, { maximumFractionDigits: 1 }) + ' MiB'
    : bytes >= 1024
      ? (bytes / 1024).toLocaleString(undefined, { maximumFractionDigits: 1 }) + ' KiB'
      : bytes + ' B';
}
// The box an inline image is drawn in: its own size scaled to fit
// MEDIA_MAX_W × MEDIA_MAX_H (never larger), so a placeholder takes the
// image's exact place before its bytes arrive. Unknown sizes get a 4:3 box.
export const MEDIA_MAX_W = 400, MEDIA_MAX_H = 300;
export function mediaBox(width, height) {
  const w = Number(width), h = Number(height);
  if (!(w > 0 && h > 0)) return { width: 280, height: 210, known: false };
  const scale = Math.min(1, MEDIA_MAX_W / w, MEDIA_MAX_H / h);
  return { width: Math.max(1, Math.round(w * scale)), height: Math.max(1, Math.round(h * scale)), known: true };
}
// A file's bytes, asked for once it is on screen (feeds and the thread pane
// scroll inside themselves, so the viewport is the root that matters).
const seen = typeof IntersectionObserver === 'function'
  ? new IntersectionObserver((entries) => {
    for (const e of entries) {
      if (!e.isIntersecting) continue;
      seen.unobserve(e.target);
      e.target.onSeen?.();
    }
  }, { rootMargin: '200px 0px' })
  : null;
// Keep object URLs alive only as long as their rendered list (history or draft).
// A keyed file (history attachment id + hash) keeps one URL across feed
// updates, so a patched feed never reloads or breaks an image it kept.
// Bytes fetched for a file on screen (`fetch`) are held here under the same
// key until it leaves the list, whether or not the offline store kept them.
export class AttachmentList {
  urls = [];
  keyed = new Map();
  fetched = new Map();
  // Moves on with every clear() (a channel left, the session ended): a file
  // asked for before is not saved after.
  generation = 0;
  clear() {
    this.generation++;
    for (const url of this.urls) URL.revokeObjectURL(url);
    this.urls.length = 0;
    for (const url of this.keyed.values()) URL.revokeObjectURL(url);
    this.keyed.clear();
    this.fetched.clear();
  }
  // Revoke keyed URLs whose file is no longer rendered.
  retain(keys) {
    for (const [key, url] of this.keyed) {
      if (keys.has(key.slice(key.indexOf('|') + 1))) continue;
      URL.revokeObjectURL(url);
      this.keyed.delete(key);
    }
    for (const key of this.fetched.keys()) if (!keys.has(key)) this.fetched.delete(key);
  }
  // The bytes this list holds for a key (fetched while on screen).
  held(key) {
    return key == null ? null : this.fetched.get(key) ?? null;
  }
  // The browser saves `blob` as `name` (a file asked for with Download).
  save(blob, name) {
    const a = document.createElement('a');
    a.download = name;
    a.href = URL.createObjectURL(blob.slice(0, blob.size, 'application/octet-stream'));
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 60_000);
  }
  url(blob, key = null) {
    if (key != null && this.keyed.has(key)) return this.keyed.get(key);
    const result = URL.createObjectURL(blob);
    if (key != null) this.keyed.set(key, result);
    else this.urls.push(result);
    return result;
  }
  /**
   * One attachment. A draft (`remove`) is a card with its name, size and
   * Remove. In a message an image is drawn borderless at its own shape (its
   * name in the tooltip, alt text and lightbox), any other file as a card
   * with a download link. Without its bytes yet, `fetch()` (resolving to the
   * Blob, or rejecting) is asked for once the file is on screen: an image
   * shows a placeholder of its size meanwhile, a file card says Loading;
   * a failed fetch shows why, with Retry.
   */
  row(file, { remove, pending = false, onPreview = null, key = null, fetch = null } = {}) {
    const row = document.createElement('div');
    row.className = 'attachment';
    const name = file.filename ?? file.name;
    const blob = file.blob ?? (file instanceof Blob ? file : null) ?? this.held(key);
    const type = file.content_type ?? file.type,
      size = file.size_bytes ?? blob?.size ?? 0;
    const inlineImage = images.has(type) && (file.inline || pending);
    if (!remove && inlineImage) {
      row.classList.add('attachment-media');
      row.title = name;
      const box = mediaBox(file.width, file.height);
      if (blob) row.append(this.image(file, name, blob, key, onPreview, box));
      else this.placeholder(row, file, name, key, onPreview, box, fetch);
      return row;
    }
    const videoMime = !remove && videoType(file);
    if (videoMime) row.videoKey = key;
    if (videoMime && blob) {
      row.classList.add('attachment-video');
      const player = document.createElement('video');
      player.controls = true;
      player.playsInline = true;
      player.preload = 'metadata';
      player.setAttribute('aria-label', name);
      player.onerror = () => {
        const hint = document.createElement('span');
        hint.className = 'video-unavailable';
        hint.textContent = 'Can’t play here. Download the file below.';
        player.replaceWith(hint);
      };
      player.src = this.url(blob.slice(0, blob.size, videoMime), key == null ? null : 'video|' + key);
      row.append(player);
    }
    const isImage = !!(blob && inlineImage);
    const downloadUrl = !remove && blob ? this.url(blob.slice(0, blob.size, 'application/octet-stream'), key == null ? null : 'dl|' + key) : null;
    if (isImage) {
      row.classList.add('attachment-image-card');
      const image = document.createElement('img');
      image.className = 'post-image';
      image.alt = name;
      image.src = this.url(blob, key == null ? null : 'img|' + key);
      row.append(image);
    }
    const meta = document.createElement('div');
    meta.className = 'attachment-meta';
    const sizeSpan = document.createElement('span');
    sizeSpan.className = 'attachment-size tabular';
    sizeSpan.textContent = fileSize(size);
    if (downloadUrl) {
      const a = document.createElement('a');
      a.textContent = name;
      a.download = name;
      a.href = downloadUrl;
      meta.append(a, sizeSpan);
    } else {
      const text = document.createElement('span');
      text.className = 'attachment-name';
      text.textContent = name;
      meta.append(text, sizeSpan);
      if (!remove && !blob) {
        row.classList.add('is-loading');
        const state = document.createElement('span');
        state.className = 'attachment-state';
        state.setAttribute('role', 'status');
        meta.append(state);
        this.follow(row, state, file, name, key, fetch, (got, save, play) => {
          const fresh = this.row({ ...file, blob: got }, { pending, onPreview, key });
          row.replaceWith(fresh);
          // Asked for with Download: saved as well.
          if (save) fresh.querySelector('a[download]')?.click();
          if (play) fresh.querySelector('video')?.play().catch(() => {});
        }, { auto: !(size > AUTO_FILE_BYTES), save: true, video: !!videoMime });
      }
    }
    if (remove) {
      const button = document.createElement('button');
      button.type = 'button';
      button.textContent = 'Remove';
      button.setAttribute('aria-label', 'Remove ' + name);
      button.onclick = remove;
      meta.append(button);
    }
    row.append(meta);
    return row;
  }
  image(file, name, blob, key, onPreview, box) {
    const image = document.createElement('img');
    image.className = 'post-image';
    image.alt = name;
    image.title = name;
    // The known shape reserves its place (no jump when it decodes).
    if (box.known) {
      image.width = box.width;
      image.height = box.height;
    }
    const previewUrl = this.url(blob, key == null ? null : 'img|' + key);
    image.src = previewUrl;
    if (onPreview) {
      const downloadUrl = this.url(blob.slice(0, blob.size, 'application/octet-stream'), key == null ? null : 'dl|' + key);
      image.classList.add('is-zoomable');
      image.tabIndex = 0;
      image.setAttribute('role', 'button');
      image.setAttribute('aria-label', 'View ' + name + ' full size');
      image.setAttribute('aria-haspopup', 'dialog');
      image.setAttribute('aria-expanded', 'false');
      image.dataset.ctl = 'attachment:' + (file.attachment_id ?? file.id ?? name);
      // What the image's context menu offers (open, save, copy link).
      image.media = { src: previewUrl, downloadUrl, name };
      const open = () => onPreview({ src: previewUrl, title: name, downloadUrl, downloadName: name });
      image.onclick = open;
      image.onkeydown = (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); open(); } };
    }
    return image;
  }
  placeholder(row, file, name, key, onPreview, box, fetch) {
    const ph = document.createElement('div');
    ph.className = 'media-placeholder';
    ph.style.width = box.width + 'px';
    ph.style.aspectRatio = box.width + ' / ' + box.height;
    const state = document.createElement('span');
    state.className = 'attachment-state';
    state.setAttribute('role', 'status');
    ph.append(state);
    // In its row first: follow() finds the row through the placeholder.
    row.append(ph);
    row.classList.add('is-loading');
    this.follow(ph, state, file, name, key, fetch, (got) => {
      row.classList.remove('is-loading', 'is-failed');
      ph.replaceWith(this.image(file, name, got, key, onPreview, box));
    }, { auto: !(file.size_bytes > AUTO_IMAGE_BYTES), label: 'Show' });
    return ph;
  }
  // The loading, failed and Retry states of a file without its bytes.
  // `auto` false (a big file): nothing is fetched until the reader asks with
  // its button (`label`). `save`: that button saves the file too, also when
  // its row was drawn again meanwhile (an edit, a reaction, the feed's
  // window moving on), unless the list was cleared since.
  follow(el, state, file, name, key, fetch, landed, { auto = true, save = false, label = 'Download', video = false } = {}) {
    const row = el.closest?.('.attachment') ?? el;
    const loading = () => {
      // The shimmer says "coming"; a file waiting for its button, or for the
      // network, shows its state instead (live.css .is-waiting).
      el.classList?.toggle('is-waiting', !fetch);
      (row.isConnected ? row : el.parentElement ?? row).classList?.add('is-loading');
      el.classList.remove('is-failed');
      (el.closest('.attachment') ?? row).classList.remove('is-failed');
      state.replaceChildren();
      state.textContent = fetch ? 'Loading…' : 'Not downloaded yet';
      state.setAttribute('aria-label', (fetch ? 'Loading ' : 'Not downloaded yet: ') + name);
    };
    if (!auto && fetch) {
      const ask = () => {
        el.classList.add('is-waiting');
        (el.closest('.attachment') ?? row).classList.remove('is-loading');
        state.replaceChildren();
        const get = document.createElement('button');
        get.type = 'button';
        get.className = 'attachment-retry attachment-fetch';
        get.textContent = label;
        get.setAttribute('aria-label', label + ' ' + name);
        get.onclick = (e) => { e.stopPropagation(); run(save); };
        if (video) {
          const play = get.cloneNode();
          play.textContent = 'Play';
          play.setAttribute('aria-label', 'Play ' + name);
          play.onclick = (e) => { e.stopPropagation(); run(false); };
          state.append(play);
        }
        state.append(get);
        state.removeAttribute('aria-label');
      };
      const run = (download) => {
        const generation = this.generation;
        const orphan = download ? (got) => { if (generation === this.generation) this.save(got, name); } : null;
        this.fetchInto(el, state, name, key, fetch, loading, (got) => landed(got, download, video && !download), orphan);
      };
      ask();
      return;
    }
    loading();
    if (!fetch) return;
    const run = () => this.fetchInto(el, state, name, key, fetch, loading, landed);
    if (seen) {
      el.onSeen = run;
      seen.observe(el);
    } else run();
  }
  // `orphan(got)`: what to do with the bytes when `el` is no longer drawn.
  fetchInto(el, state, name, key, fetch, loading, landed, orphan = null) {
    const row = el.closest?.('.attachment') ?? el;
    const generation = this.generation;
    const run = () => {
      loading();
      Promise.resolve().then(fetch).then((got) => {
        if (!got) throw new Error('unavailable');
        // The list was cleared meanwhile (channel left, signed out): the
        // bytes belong to nobody now.
        if (generation !== this.generation) return;
        if (key != null) this.fetched.set(key, got);
        if (el.isConnected) landed(got);
        else orphan?.(got);
      }).catch((error) => {
        if (generation !== this.generation || !el.isConnected) return;
        const box = el.closest('.attachment') ?? row;
        box.classList.remove('is-loading');
        box.classList.add('is-failed');
        el.classList.add('is-failed');
        const gone = ['forbidden', 'not_found', 'expired'].includes(error?.message);
        const why = gone ? 'No longer available' : 'Couldn’t load';
        state.textContent = '';
        state.append(why);
        state.setAttribute('aria-label', why + ': ' + name);
        if (!gone) {
          const retry = document.createElement('button');
          retry.type = 'button';
          retry.className = 'attachment-retry';
          retry.textContent = 'Retry';
          retry.setAttribute('aria-label', 'Retry loading ' + name);
          retry.onclick = (e) => { e.stopPropagation(); run(); };
          state.append(retry);
        }
      });
    };
    run();
  }
}
