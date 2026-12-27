import { cssPx, el, followViewport, visibleView } from './dom.mjs';
import { nativeCodecs } from './native-watch.mjs';
import { toast } from './streaming.mjs';

// Keep the source identity even when the viewer chose a smaller rendition.
function current(media, channel, track) {
  const room = media.rooms.get(channel);
  if (!room || room.unavailable || media.networkOffline || media.life.signal.aborted) return null;
  return room.tracks.find(t => t.kind === 'video' && t.member_id === track.member_id &&
    t.track === track.track && t.generation === track.generation && t.codec === track.codec &&
    t.rendition_of === track.rendition_of);
}

// Probe only renditions of this publication. A decoder query can outlive the
// source or the room, so look up both generations again after each await.
export async function smoothRendition(media, channel, track) {
  if (!(track.format?.height >= 2160) || !current(media, channel, track)) return null;
  const candidates = media.rooms.get(channel).tracks.filter(t => t.kind === 'video' &&
    t.member_id === track.member_id && t.rendition_of === track.track &&
    t.format?.height > 0 && t.format.height < track.format.height)
    .sort((a,b) => b.format.height - a.format.height);
  for (const candidate of candidates) {
    const problem = await media.decodeState(candidate);
    if (current(media, channel, track)?.format?.height !== track.format.height) return null;
    const live = current(media, channel, candidate);
    if (!problem && live?.format?.height === candidate.format.height && live.format.width === candidate.format.width) return live;
  }
  return null;
}

// A deliberate upgrade reuses replacement recovery and leaves any other
// watch untouched. Keep muted game audio muted across both connection legs.
export async function watchOriginal(media, view) {
  const { channel, key, track, publication, name, origin } = view;
  if (media.watching.get(key) !== view || view.stopping || !view.connected ||
      publication.track === track.track || !(current(media, channel, track)?.format?.height >= 2160)) return;
  const autoSound = media.game?.view === view;
  const previous = { channel, key, track, publication, name, origin, autoSound };
  const attempt = { previous, publication: track, autoSound };
  await media.stopWatch(key);
  if (media.networkOffline || media.life.signal.aborted || media.watching.has(key) || media.watching.size >= 2) return;
  const live = current(media, channel, track);
  if (live?.format?.height !== track.format.height) {
    attempt.failure = 'ended';
    return finishReplacement(media, { name, track, replacement: attempt }, true);
  }
  media.watch(channel, live, attempt);
  const next = media.watching.get(key);
  if (next) { next.origin = origin; next.figure.focus({ preventScroll: true }); }
}

function reason(name, track) {
  const codec = ({h265:'HEVC', h264:'H.264'})[track.codec] || track.codec.toUpperCase();
  return 'This device can’t play ' + name + '’s stream. No ' + codec + ' decoder.';
}

function feedback(title, detail) {
  const box = toast('replacement', title, detail, 'Dismiss', () => {});
  box.setAttribute('role', 'status');
}

// Only genuine failures reach recovery. Called after the failed peer and tile
// have been released, so no connecting leg can temporarily be a third watch.
export async function finishReplacement(media, view, focused) {
  const { previous, cancelled, failure } = view.replacement;
  if (media.life.signal.aborted || media.networkOffline || (!failure && !cancelled)) return;
  const other = [...media.watching.values()].find(v => !v.stopping);
  const focus = target => {
    if (!focused || !target) return;
    if (media.selectedRoom !== target.channel) media.openRoom?.(target.channel);
    media.focusFirst([target.figure]);
  };
  if (cancelled) {
    focus(other);
    feedback('Stopped connecting to ' + view.name + '’s stream.',
      other ? 'You’re still watching ' + other.name + '.' : 'You can choose another stream.');
    return;
  }
  // A retry gets no previous stream of its own.
  if (!previous) { focus(other); return; }
  const title = failure === 'unsupported' ? reason(view.name, view.track)
    : 'Couldn’t connect to ' + view.name + '’s stream.';
  const {channel, track, publication, name, key, origin} = previous;
  const source = current(media, channel, track);
  const version = current(media, channel, publication);
  if (!source || !Number.isSafeInteger(track.generation) || !version ||
      media.watching.size >= 2 || media.watching.has(key)) {
    focus(other);
    feedback(title, !source || !version ? name + '’s previous stream is no longer available.'
      : 'Couldn’t restart ' + name + '’s stream.');
    return;
  }
  const retry = { publication: version, autoSound: previous.autoSound };
  const ready = media.watch(channel, source, retry);
  const restored = media.watching.get(key);
  if (restored) restored.origin = origin;
  focus(restored || other);
  const ok = await ready;
  if (media.life.signal.aborted || media.networkOffline || retry.cancelled || (!ok && !retry.failure)) return;
  feedback(title, ok ? 'You’re watching ' + name + ' again.' : 'Couldn’t reconnect to ' + name + '’s stream.');
}

export function chooseReplacement(media, channel, track, from) {
  // W200: a menu row, the palette or a hidden row has no button to stand by.
  const shown = n => n?.isConnected && n !== document.body && n.getClientRects().length > 0;
  const tag = '[data-ctl="room:' + channel + ':member:' + track.member_id + ':live"]';
  let anchor = [from, document.querySelector(tag), document.activeElement, document.getElementById('channel-name')].find(shown);
  if (!anchor) return;
  const open = media.replacementChooser;
  open?.close();
  if (open?.anchor === anchor || !current(media, channel, track) || track.member_id === media.memberId) return;
  const watched = [...media.watching.values()];
  const unchanged = () => watched.length === 2 && watched.every(v =>
    !v.stopping && media.watching.get(v.key) === v && current(media, v.channel, v.track));
  if (!unchanged() || watched.some(v => v.channel === channel && v.track.track === track.track)) return;

  const name = media.rooms.get(channel).members.get(track.member_id) || 'Member';
  const panel = el('div', 'stream-replacement');
  panel.popover = 'manual';
  panel.setAttribute('role', 'dialog');
  const title = el('b', '', 'Watch ' + name + ' instead?');
  const copy = el('p', '', 'Choose which stream to stop watching.');
  title.id = 'stream-replacement-title';
  copy.id = 'stream-replacement-copy';
  panel.setAttribute('aria-labelledby', title.id);
  panel.setAttribute('aria-describedby', copy.id);
  const choices = el('div');
  const status = el('span', 'sr-only');
  status.setAttribute('role', 'status');
  const button = (text, click) => {
    const b = el('button', 'btn', text);
    b.type = 'button';
    b.onclick = click;
    return b;
  };
  const cancel = button('Cancel', () => close());
  panel.append(title, copy, choices, cancel, status);
  const life = new AbortController();
  const { signal } = life;
  const focusCancel = () => cancel.focus({ preventScroll:true });
  let low, high, busy = false;
  function close(restore = true) {
    if (signal.aborted) return;
    life.abort();
    media.replacementChooser = null;
    anchor.removeAttribute('aria-expanded');
    panel.remove();
    if (restore) media.focusFirst([anchor, media.rooms.get(channel)?.channelButton]);
  }

  function place() {
    if (signal.aborted || !anchor.isConnected) return;
    const edge = cssPx('--pop-edge', 8);
    const rect = anchor.getBoundingClientRect(), viewport = visibleView();
    const w = panel.offsetWidth, h = panel.offsetHeight;
    const right = viewport.left + viewport.width - edge;
    const left = rect.right + edge + w <= right ? rect.right + edge : rect.right - w;
    // Reserve room above a 4K-only warning for one late quality choice.
    const reserve = high && !low ? high.offsetHeight + cssPx('--action-gap', 8) : 0;
    const bottom = Math.min(viewport.top + viewport.height - edge,
      Math.max(viewport.top + edge + h + reserve, rect.bottom));
    panel.style.left = Math.max(viewport.left + edge, Math.min(left, right - w)) + 'px';
    panel.style.top = Math.max(viewport.top + edge, bottom - h) + 'px';
  }

  function dismiss(message) {
    high = null;
    title.textContent = message;
    copy.textContent = 'No streams were replaced.';
    choices.replaceChildren();
    cancel.textContent = 'Dismiss';
    status.textContent = message;
    place();
    focusCancel();
  }

  const source = () => current(media, channel, track);
  const sameVersion = version => {
    const live = current(media, channel, version);
    return live && live.format?.height === version.format?.height && live.format?.width === version.format?.width;
  };
  async function switchTo(view, version) {
    if (busy || signal.aborted) return;
    if (!unchanged()) return dismiss('The streams you’re watching changed.');
    if (!sameVersion(track)) return dismiss(high ? '4K is no longer available.' : name + '’s stream changed.');
    if (!sameVersion(version)) {
      const message = version.format.height + 'p is no longer available.';
      const text = el('p', 'quality-reason', message);
      if (!low) return dismiss(message);
      low.replaceWith(text);
      status.textContent = message + ' Both original streams are still playing.';
      focusCancel();
      return;
    }
    const previous = { channel:view.channel, key:view.key, name:view.name, track:view.track,
      publication:view.publication || view.track, origin:view.origin };
    close(false);
    await media.stopWatch(view.key);
    if (media.life.signal.aborted || media.networkOffline || media.watching.size >= 2) return;
    const attempt = { previous, publication: version, allowOriginal: selected === view };
    if (sameVersion(track) && sameVersion(version)) {
      media.startWatching(channel, source(), attempt);
    } else {
      attempt.failure = 'ended';
      finishReplacement(media, { name, track, replacement:attempt }, true);
    }
  }

  let selected, probing;
  async function offerLower() {
    if (!high || low || signal.aborted) return;
    const candidates = media.rooms.get(channel)?.tracks.filter(t => t.kind === 'video' &&
      t.member_id === track.member_id && t.rendition_of === track.track &&
      t.format?.height > 0 && t.format.height < track.format.height) || [];
    candidates.sort((a,b) => b.format.height - a.format.height);
    if (candidates.length === probing?.length && candidates.every((t,i) => t === probing[i])) return;
    probing = candidates;
    for (const version of candidates) {
      const problem = await media.decodeState(version);
      if (signal.aborted || !high || low || !sameVersion(track)) return;
      if (problem || !sameVersion(version)) continue;
      const label = version.format.height + 'p';
      low = button('Watch at ' + label, () => switchTo(selected, version));
      low.classList.add('btn-accent');
      choices.prepend(low);
      place();
      status.textContent = label + ' is available.';
      return;
    }
  }

  async function select(view) {
    if (busy || signal.aborted) return;
    busy = true;
    panel.setAttribute('aria-busy', 'true');
    const native = Number.isSafeInteger(track.generation) ? await nativeCodecs(media) : null;
    if (signal.aborted) return;
    const problem = native?.has(track.codec) && media.nativePlayback !== false ? null : await media.decodeState(track);
    if (signal.aborted) return;
    const smooth = problem ? await smoothRendition(media, channel, track) : null;
    if (signal.aborted) return;
    panel.removeAttribute('aria-busy');
    busy = false;
    if (!unchanged()) return dismiss('The streams you’re watching changed.');
    if (!sameVersion(track)) return dismiss(name + '’s stream changed.');
    if (smooth) {
      if (problem === 'heavy') selected = view;
      return switchTo(view, smooth);
    }
    if (problem === 'unsupported') return dismiss(reason(name, track));
    if (problem !== 'heavy') return switchTo(view, track);
    selected = view;
    title.textContent = name + '’s 4K video may stutter';
    copy.textContent = 'Keep watching ' + view.name + ' or switch to ' + name + '.';
    high = button('Watch in 4K', () => switchTo(view, track));
    choices.replaceChildren(high);
    place();
    focusCancel();
    offerLower();
  }
  for (const view of watched) choices.append(button('Replace ' + view.name, () => select(view)));
  media.replacementChooser = {
    get anchor() { return anchor; },
    close,
    refresh() {
      // The room catalog is refreshed before the new sidebar DOM is attached.
      queueMicrotask(() => {
        if (signal.aborted) return;
        if (!anchor.isConnected) {
          const next = document.querySelector(tag);
          if (next) { anchor = next; anchor.setAttribute('aria-expanded', 'true'); place(); }
        }
        offerLower();
      });
    },
  };
  anchor.setAttribute('aria-expanded', 'true');
  document.body.append(panel);
  panel.addEventListener('beforetoggle', e => {
    if (e.newState === 'closed') close(false);
  }, {signal});
  panel.showPopover({source:anchor});
  place();
  focusCancel();
  document.addEventListener('keydown', e => {
    if (e.key !== 'Escape') return;
    e.preventDefault();
    e.stopPropagation();
    close();
  }, {capture:true, signal});
  document.addEventListener('pointerdown', e => {
    if (!panel.contains(e.target) && !anchor.contains(e.target)) close(false);
  }, {capture:true, signal});
  document.addEventListener('scroll', place, {capture:true, signal});
  followViewport(place, signal);
}
