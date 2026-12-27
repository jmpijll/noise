// The Windows app's bundled source picker (WP8), served by the app on its own
// origin and shown as a frame in the host page's Go live sheet. Only this
// document sees source titles and thumbnails: it talks to the app through
// its own frame channel (chrome.webview), never to the host page. The app
// checks this frame's exact origin, that it is a direct child of the current
// host page and its document on every message. The user confirms here (Go
// live / Apply, a double click or Enter: trusted input only, which the host
// page cannot script into this cross-origin document); only then does the
// host page get an opaque single-use handle with the kind and title.
'use strict';
(() => {
  const webview = window.chrome && window.chrome.webview;
  const params = new URLSearchParams(location.hash.slice(1));
  // Initial layout hint only; `bound.purpose` from the trusted desktop shell
  // is authoritative before any sources are listed or any confirmation counts.
  let audioOnly = params.get('purpose') === 'audio';
  const AUDIO_KINDS = { all: 'All', game: 'Games', window: 'Windows' };
  const VIDEO_KINDS = { all: 'All', game: 'Games', window: 'Windows', screen: 'Screens' };
  let kinds = audioOnly ? AUDIO_KINDS : VIDEO_KINDS;
  // A fullscreen window is listed under Windows too: whether it is a game is
  // a guess (rc.3 F-09).
  const inTab = (s, k) => k === 'all' || s.kind === k || (k === 'window' && s.kind === 'game');
  const symbols = {
    game: '<line x1="6" x2="10" y1="12" y2="12"/><line x1="8" x2="8" y1="10" y2="14"/><line x1="15" x2="15.01" y1="13" y2="13"/><line x1="18" x2="18.01" y1="11" y2="11"/><rect width="20" height="12" x="2" y="6" rx="2"/>',
    window: '<rect x="2" y="4" width="20" height="16" rx="2"/><path d="M2 9h20"/><path d="M6 6.5h.01M9 6.5h.01"/>',
    screen: '<rect width="20" height="14" x="2" y="3" rx="2"/><path d="M8 21h8M12 17v4"/>',
  };
  const $ = (s) => document.querySelector(s);
  const tabs = $('.source-tabs'), strip = $('.source-list');
  const status = $('.source-actions span'), more = $('.sources-next'), back = $('.sources-prev');
  const actions = $('.source-actions');
  // The host names the sheet's action (Go live or Apply) in the fragment.
  const go = el('button', params.get('action') === 'apply' || audioOnly ? 'Apply' : 'Go live', 'confirm');
  go.type = 'button';
  // Audio (W91): this frame owns Cancel then Apply on its bottom edge; only
  // a trusted press of Apply here authorizes an app. The host page arms
  // the pair (`armed=1` in the fragment) only while Another app is chosen;
  // disarmed, they keep their place but cannot be used.
  const cancel = el('button', 'Cancel', 'cancel');
  cancel.type = 'button';
  cancel.onclick = () => post({ op: 'cancel' });
  let confirmStep = !audioOnly && params.get('confirm') === '1';
  let armed = !audioOnly || params.get('armed') === '1';
  actions.append(go);
  function arm() {
    const hash = new URLSearchParams(location.hash.slice(1));
    if (!audioOnly) {
      armed = true;
      confirmStep = hash.get('confirm') === '1';
      go.hidden = !confirmStep;
      go.style.visibility = '';
      go.disabled = !bound || !selected;
      return;
    }
    confirmStep = true;
    go.hidden = false;
    armed = hash.get('armed') === '1';
    for (const b of [cancel, go]) b.style.visibility = armed ? '' : 'hidden';
    go.disabled = !armed || !bound || !selected;
  }
  addEventListener('hashchange', arm);
  let list = [], kind = 'all', selected = null, visible = false, bound = false, closed = false, timer = 0, hellos = 0;
  // Keyed by source id so 3s refreshes diff cards in place and reuse decoded
  // thumbnail blob URLs when `s.jpeg` is unchanged.
  const cards = new Map();

  function post(message) { if (webview) webview.postMessage(message); }
  function el(tag, text, cls) {
    const e = document.createElement(tag);
    if (text) e.textContent = text;
    if (cls) e.className = cls;
    return e;
  }
  function icon(name) {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('class', 'i');
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('aria-hidden', 'true');
    // Fixed markup from this file, never from a message.
    svg.innerHTML = symbols[name] || '';
    return svg;
  }

  // ---- Theme: the host page may pass its colours in the URL fragment. ----
  // Only these tokens, only plain colours, and only with readable text and
  // a visible selection: a host cannot make the list unreadable.
  const TOKENS = ['bg0', 'bg1', 'bg2', 'bg4', 'line', 'line2', 'line3', 'fg', 'fg2', 'fg3', 'amber', 'amber-ink', 'amber-soft'];
  const COLOUR = /^(#[0-9a-f]{3}|#[0-9a-f]{6}|#[0-9a-f]{8}|rgba?\(\s*\d{1,3}\s*,\s*\d{1,3}\s*,\s*\d{1,3}\s*(,\s*(0|1|0?\.\d+)\s*)?\))$/i;
  // Paint exactly as the frame will, including alpha in hex and rgba().
  const pixel = document.createElement('canvas').getContext('2d', {willReadFrequently:true});
  function paint(...layers) {
    pixel.clearRect(0, 0, 1, 1);
    for (const layer of layers) {
      pixel.fillStyle = layer;
      pixel.fillRect(0, 0, 1, 1);
    }
    return pixel.getImageData(0, 0, 1, 1).data.slice(0, 3);
  }
  function luminance(c) {
    const [r, g, b] = Array.from(c).map((v) => { v /= 255; return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  }
  function contrast(a, b) {
    const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p);
    return (x + 0.05) / (y + 0.05);
  }
  function applyTheme() {
    const params = new URLSearchParams(location.hash.slice(1));
    const tokens = {};
    for (const key of TOKENS) {
      const value = (params.get(key) || '').trim();
      if (!value) continue;
      if (!COLOUR.test(value)) return;
      tokens[key] = value;
    }
    const need = ['fg', 'fg3', 'bg1', 'bg2', 'amber'];
    if (!need.every(k => tokens[k])) return;
    const defaults = getComputedStyle(document.documentElement);
    const color = key => tokens[key] || defaults.getPropertyValue('--' + key).trim();
    const canvas = defaults.getPropertyValue('--bg2').trim();
    const surface = [canvas, color('bg2')];
    const card = [...surface, color('bg1')];
    const readable = (ink, background, minimum) =>
      contrast(paint(...background, color(ink)), paint(...background)) >= minimum;
    if (![surface, card].every(bg => readable('fg', bg, 4.5) && readable('fg3', bg, 4.5) && readable('amber', bg, 3))
        || !readable('amber-ink', [...surface, color('amber')], 4.5)
        || !readable('fg', [...surface, color('bg4')], 4.5)) return;
    document.documentElement.style.backgroundColor = canvas;
    for (const [key, value] of Object.entries(tokens)) document.documentElement.style.setProperty('--' + key, value);
    document.documentElement.style.colorScheme = luminance(paint(...surface)) > 0.4 ? 'light' : 'dark';
  }
  applyTheme();

  // ---- Visibility: IntersectionObserver v2 ----
  // The app accepts a confirmation only after this frame has been fully
  // visible and unobscured (no overlay, opacity, filter or transform from
  // the host page), at a usable size, for a moment. The observed sentinel
  // covers the whole frame above its own content, so only the host page can
  // hide it.
  function report() { post({ op: 'state', selected, visible }); }
  // A confirmation is the user's own input in this frame: a trusted event
  // with this frame's user activation, for the selection on show. The app
  // also requires the list fully visible for a moment.
  function confirm(e) {
    if (!e.isTrusted || !(navigator.userActivation && navigator.userActivation.isActive) || !selected || !bound || !armed) return;
    // Audio: Apply only, never a card's double click or Enter.
    if (audioOnly && e.currentTarget !== go) return;
    e.preventDefault();
    report();
    post({ op: 'confirm', selected, purpose: audioOnly ? 'audio' : 'video' });
  }
  go.onclick = confirm;
  const sentinel = el('div', '', 'sentinel');
  sentinel.setAttribute('aria-hidden', 'true');
  document.body.append(sentinel);
  let seen = false;
  const decide = () => {
    const next = seen && innerWidth >= 320 && innerHeight >= 200;
    if (next !== visible) { visible = next; report(); }
  };
  try {
    const observer = new IntersectionObserver((entries) => {
      const entry = entries[entries.length - 1];
      seen = entry.isVisible === true && entry.intersectionRatio >= 0.98;
      decide();
    }, { threshold: [0, 0.98, 1], trackVisibility: true, delay: 100 });
    observer.observe(sentinel);
    addEventListener('resize', decide);
  } catch { visible = false; }

  // ---- Catalogue ----
  let tabButtons = [];
  const link = el('span', 'Not listed? ', 'picker-link');
  const system = el('button', 'Use the Windows picker', 'system-picker');
  system.type = 'button';
  system.onclick = () => post({ op: 'system' });
  link.append(system);
  function applyPurpose(isAudio) {
    audioOnly = isAudio;
    kinds = audioOnly ? AUDIO_KINDS : VIDEO_KINDS;
    if (!kinds[kind]) kind = 'all';
    tabs.replaceChildren();
    tabButtons = Object.keys(kinds).map((k) => {
      const b = el('button');
      b.type = 'button';
      b.onclick = () => { kind = k; render(true); };
      tabs.append(b);
      return b;
    });
    if (!audioOnly) tabs.append(link);
    if (audioOnly) {
      if (cancel.parentElement !== actions) actions.insertBefore(cancel, go);
    } else if (cancel.parentElement === actions) {
      cancel.remove();
    }
    const action = new URLSearchParams(location.hash.slice(1)).get('action');
    go.textContent = audioOnly || action === 'apply' ? 'Apply' : 'Go live';
    selected = null;
    arm();
  }
  applyPurpose(audioOnly);
  function page(direction) {
    strip.scrollBy({ left: direction * strip.clientWidth,
      behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'instant' : 'smooth' });
  }
  back.onclick = () => page(-1);
  more.onclick = () => page(1);
  function updatePager() {
    const active = document.activeElement;
    back.hidden = strip.scrollLeft <= 2;
    more.hidden = strip.scrollLeft + strip.clientWidth >= strip.scrollWidth - 2;
    if (active === more && more.hidden && !back.hidden) back.focus({ preventScroll:true });
    if (active === back && back.hidden && !more.hidden) more.focus({ preventScroll:true });
  }
  strip.onscroll = updatePager;
  new ResizeObserver(updatePager).observe(strip);
  function selectCard(id, b) {
    selected = id;
    go.disabled = !bound || !armed;
    for (const other of strip.children) other.setAttribute('aria-pressed', String(other === b));
    b.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    report();
  }
  strip.onkeydown = (e) => {
    const names = ['ArrowLeft', 'ArrowRight', 'Home', 'End'];
    if (!names.includes(e.key)) return;
    const buttons = [...strip.querySelectorAll('button')], i = buttons.indexOf(e.target);
    if (i < 0) return;
    e.preventDefault();
    const next = e.key === 'Home' ? 0 : e.key === 'End' ? buttons.length - 1 : Math.max(0, Math.min(buttons.length - 1, i + (e.key === 'ArrowLeft' ? -1 : 1)));
    buttons[next].focus();
    selectCard(buttons[next].dataset.id, buttons[next]);
  };
  document.addEventListener('keydown', (e) => {
    // Esc closes the host's sheet, as it does outside this frame.
    if (e.key === 'Escape') { e.preventDefault(); post({ op: 'cancel' }); return; }
    // W239: in one-choice video mode Enter on any focused card goes live at once;
    // when wide sound asks for confirmation (confirm=1), Enter selects a newly
    // tabbed-to card first and confirms on the selected card.
    if (e.key === 'Enter' && !e.isComposing && e.target.matches('.capture-source')) {
      if (!audioOnly && !confirmStep) {
        e.preventDefault();
        if (!e.repeat) { selectCard(e.target.dataset.id, e.target); confirm(e); }
      } else if (e.target.dataset.id === selected) {
        e.preventDefault();
        if (!e.repeat) confirm(e);
      }
    }
  });

  function jpegUrl(base64) {
    if (typeof base64 !== 'string' || base64.length > 180000 || !base64.startsWith('/9j/')) return '';
    try { return URL.createObjectURL(new Blob([Uint8Array.from(atob(base64), (c) => c.charCodeAt(0))], { type: 'image/jpeg' })); } catch { return ''; }
  }
  function dropCard(id) {
    const entry = cards.get(id);
    if (!entry) return;
    if (entry.url) URL.revokeObjectURL(entry.url);
    entry.button.remove();
    cards.delete(id);
  }
  function clearCards() {
    for (const id of [...cards.keys()]) dropCard(id);
  }
  function createCard(s) {
    const b = el('button', '', 'capture-source');
    b.type = 'button';
    b.dataset.id = s.id;
    b.onclick = (e) => {
      selectCard(s.id, b);
      if (!audioOnly && !confirmStep && e.isTrusted) confirm(e);
    };
    b.ondblclick = confirm;
    const image = el('img');
    image.alt = '';
    const iconEl = icon(s.kind);
    const titleEl = el('b', s.title);
    const metaEl = el('small');
    const label = el('span');
    label.append(iconEl, titleEl, metaEl);
    b.append(image, label);
    const entry = { button: b, image, label, iconEl, titleEl, metaEl, kind: s.kind, jpeg: '', url: '' };
    cards.set(s.id, entry);
    return entry;
  }

  function render(resetScroll = false) {
    const focused = strip.contains(document.activeElement) && document.activeElement.dataset.id;
    const focusAt = focused ? [...strip.children].findIndex((b) => b.dataset.id === focused) : -1;
    const goFocused = document.activeElement === go;
    const left = resetScroll ? 0 : strip.scrollLeft;
    const matches = list.filter((s) => inTab(s, kind));
    const previous = selected;
    // An app's sound is only ever the person's own choice: never the first
    // app, and never another app in place of one that went away.
    const kept = matches.find((s) => s.id === previous);
    selected = (kept || (audioOnly ? null : matches[0]) || {}).id || null;
    tabButtons.forEach((b, i) => {
      const k = Object.keys(kinds)[i];
      b.replaceChildren(...(symbols[k] ? [icon(k)] : []), kinds[k], el('small', String(list.filter((s) => inTab(s, k)).length)));
      b.setAttribute('aria-pressed', String(kind === k));
    });
    const nextIds = new Set(matches.map((s) => s.id));
    for (const id of [...cards.keys()]) {
      if (!nextIds.has(id)) dropCard(id);
    }
    matches.forEach((s, idx) => {
      const entry = cards.get(s.id) || createCard(s);
      entry.button.setAttribute('aria-pressed', String(s.id === selected));
      if (entry.kind !== s.kind) {
        const nextIcon = icon(s.kind);
        entry.iconEl.replaceWith(nextIcon);
        entry.iconEl = nextIcon;
        entry.kind = s.kind;
      }
      if (entry.titleEl.textContent !== s.title) entry.titleEl.textContent = s.title;
      const meta = s.width + '×' + s.height + (s.fps ? ' · ' + s.fps + ' fps' : '');
      if (entry.metaEl.textContent !== meta) entry.metaEl.textContent = meta;
      const nextJpeg = typeof s.jpeg === 'string' ? s.jpeg : '';
      if (nextJpeg !== entry.jpeg) {
        const prevUrl = entry.url;
        const nextUrl = jpegUrl(nextJpeg);
        entry.jpeg = nextJpeg;
        entry.url = nextUrl;
        if (nextUrl) entry.image.src = nextUrl;
        else entry.image.removeAttribute('src');
        if (prevUrl) URL.revokeObjectURL(prevUrl);
      }
      const atIdx = strip.children[idx] || null;
      if (atIdx !== entry.button) strip.insertBefore(entry.button, atIdx);
    });
    status.textContent = closed
      ? (audioOnly ? 'Audio apps unavailable' : 'Sources unavailable · use the Windows picker')
      : !bound ? (audioOnly ? 'Loading audio apps…' : 'Loading sources…')
      : matches.length ? '' : (audioOnly ? 'No audio apps in this category' : 'No sources in this category');
    go.disabled = !bound || !selected || !armed;
    if (resetScroll) {
      strip.scrollLeft = 0;
      cards.get(selected)?.button.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    }
    else if (strip.scrollLeft !== left) strip.scrollLeft = left;
    updatePager();
    if (focused && document.activeElement?.dataset?.id !== focused) {
      const card = cards.get(focused);
      if (card) card.button.focus({ preventScroll: true });
      // The focused app went away: focus (not select) its neighbour, else the tab.
      else if (audioOnly) refocus(focusAt);
    } else if (audioOnly && goFocused && go.disabled) refocus(0);
    if (previous !== selected) report();
  }
  function refocus(at) {
    const target = strip.children[Math.min(Math.max(at, 0), strip.children.length - 1)] || tabButtons[Object.keys(kinds).indexOf(kind)];
    target?.focus({ preventScroll: true });
  }

  function schedule(delay) { clearTimeout(timer); timer = setTimeout(() => post({ op: 'list' }), delay); }
  function hello() {
    hellos += 1;
    post({ op: 'hello' });
    // The host opens the picker before it shows this frame; a late answer
    // is retried a few times.
    timer = setTimeout(() => {
      if (bound) return;
      if (hellos < 5) hello();
      else { closed = true; render(); }
    }, 1000);
  }
  if (webview) {
    webview.addEventListener('message', (event) => {
      const m = event.data;
      if (!m || typeof m !== 'object') return;
      if (m.op === 'bound') {
        bound = true;
        // Trust only the desktop shell's authoritative picker purpose.
        applyPurpose(m.purpose === 'audio');
        render();
        schedule(0);
      }
      else if (m.op === 'sources' && Array.isArray(m.sources)) {
        list = m.sources.filter((s) => s && typeof s.id === 'string' && typeof s.title === 'string' && kinds[s.kind] && kinds[s.kind] !== 'All').slice(0, 64);
        render();
        schedule(3000);
      } else if (m.op === 'unconfirmed') {
        status.textContent = 'Show the whole list to ' + go.textContent.toLowerCase();
      } else if (m.op === 'closed') {
        if (bound) { bound = false; closed = true; clearTimeout(timer); list = []; clearCards(); render(); }
      }
    });
    hello();
  }
  addEventListener('pagehide', clearCards);
  // Focus stays with the host sheet (Go live); Tab moves into this frame.
  render();
  arm();
})();
