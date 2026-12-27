// App frame (UX work package 2): breakpoints, the server rail, the server
// menu, the sidebar width, the palette and sheet entry points (the keys
// themselves live in shortcuts.mjs, work package 9) and, in Noise for
// Windows, the caption buttons in the pane header. app.mjs owns the
// signed-in state and talks to this file through window events:
//   noise:server-profile {name, iconUrl}  the owner-set name and icon
//   noise:unread {dms, mentions}          rail badges
// Noise for Windows keeps every server opened online in its own page and
// tells each page about the others (noise-desktop-servers): their unread
// counts and which one is in voice, for the rail.
//   noise:palette / noise:shortcuts       cancelable hooks for the command
//                                         palette and shortcut sheet (WP9)
//
// Safari 17.0-17.3 (macOS 14.0-14.3, iOS 17.0-17.3) lacks two calls the
// client uses throughout. Filled in here, before any module runs (D01).
AbortSignal.any ??= (signals) => {
  const list = [...signals], all = new AbortController(), done = new AbortController();
  const abort = (from) => { if (!all.signal.aborted) all.abort(from.reason); done.abort(); };
  const aborted = list.find((s) => s.aborted);
  if (aborted) abort(aborted);
  else for (const s of list) s.addEventListener('abort', () => abort(s), { once: true, signal: done.signal });
  return all.signal;
};
Element.prototype.checkVisibility ??= function (options = {}) {
  if (!this.isConnected || !this.getClientRects().length) return false;
  if ((options.visibilityProperty || options.checkVisibilityCSS) && getComputedStyle(this).visibility !== 'visible') return false;
  if (options.opacityProperty || options.checkOpacity) {
    for (let el = this; el; el = el.parentElement) if (getComputedStyle(el).opacity === '0') return false;
  }
  return true;
};
(() => {
  const $ = (id) => document.getElementById(id);
  const body = document.body;
  const panes = $('panes'), handle = $('split-left'), menu = $('server-menu');
  const read = key => { try { return JSON.parse(localStorage.getItem(key)); } catch { return null; } };
  const save = (key, value) => { try { localStorage.setItem(key, JSON.stringify(value)); } catch {} };
  const desktop = window.noiseMac ? null : window.__noiseDesktop || null;
  // The Mac app names the other saved servers to the page (its own title bar
  // holds the server list, so the rail still shows this one only).
  const mac = window.noiseMac?.features?.includes?.('servers') ? window.noiseMac : null;
  if (window.noiseMac) body.dataset.platform = 'mac';
  else if (desktop) body.dataset.platform = 'windows';

  // ---------------------------------------------------------- breakpoints
  // The numbers live in tokens.css (--bp-*); everything else keys on
  // body[data-layout].
  const LAYOUTS = [['wide', '--bp-wide'], ['regular', '--bp-regular'], ['compact', '--bp-compact'], ['narrow', '--bp-phone']];
  let breakpoints = null, phoneShort = 0, searchDockMin = 0, regularMin = 0, compactSide = 0;
  // A phone turned sideways (a touch screen whose short side is below
  // --bp-phone-short) keeps the phone layout however wide it turns: its
  // targets stay 44 px and its call screen stays the phone's. The screen,
  // not the window, so a keyboard shortening a tablet's window changes
  // nothing.
  const touch = matchMedia('(pointer: coarse)');
  function layoutFor(width) {
    if (!breakpoints) {
      const style = getComputedStyle(document.documentElement);
      breakpoints = LAYOUTS.map(([name, token]) => [name, parseFloat(style.getPropertyValue(token)) || 0]);
      phoneShort = parseFloat(style.getPropertyValue('--bp-phone-short')) || 0;
      regularMin = parseFloat(style.getPropertyValue('--bp-regular'));
      compactSide = parseFloat(style.getPropertyValue('--side-w-compact'));
      // W10: rail + channels + divider + chat + results (997 CSS px).
      searchDockMin = parseFloat(style.getPropertyValue('--rail-w')) + compactSide + 1 + 360
        + parseFloat(style.getPropertyValue('--search-pane-min'));
    }
    if (touch.matches && Math.min(screen.width, screen.height) < phoneShort) return 'phone';
    for (const [name, min] of breakpoints) if (width >= min) return name;
    return 'phone';
  }
  function syncLayout() {
    const next = layoutFor(window.innerWidth);
    const previous = body.dataset.layout;
    const drawer = next === 'compact' && innerWidth < searchDockMin;
    const changed = drawer !== body.hasAttribute('data-search-drawer');
    body.toggleAttribute('data-search-drawer', drawer);
    if (previous === next) {
      if (changed) window.dispatchEvent(new Event('noise:search-drawer'));
      return;
    }
    body.dataset.layout = next;
    window.dispatchEvent(new CustomEvent('noise:layout', { detail: { layout: next, previous } }));
  }
  syncLayout();
  window.addEventListener('resize', syncLayout);
  touch.addEventListener?.('change', syncLayout);
  // app.mjs asks before acting on a click, so a click that lands before the
  // resize event still sees the current width.
  // One way to show a popover from its trigger, for every popover in the
  // page: the browser's Tab goes from the trigger into it and past its end
  // on to what follows the trigger, and the trigger is recorded
  // (`shownFrom`), so the page's surface manager shows it again from the
  // trigger as drawn after a redraw (app.mjs reanchor).
  const showFrom = (pop, from) => {
    const source = from instanceof HTMLElement && from.isConnected ? from : null;
    pop.showPopover(source ? { source } : undefined);
    pop.shownFrom = source;
  };
  window.NoiseShell = { layout: () => { syncLayout(); return body.dataset.layout; }, showFrom };
  // The channel list keeps a stable, thin scrollbar gutter; its width comes
  // out of the list's right padding (--side-sb) so rows keep their width.
  const measureGutter = () => {
    const list = $('channels');
    if (!list || !list.offsetWidth) return;
    const style = getComputedStyle(list);
    const gutter = list.offsetWidth - list.clientWidth - parseFloat(style.borderLeftWidth) - parseFloat(style.borderRightWidth);
    document.documentElement.style.setProperty('--side-sb', Math.max(0, gutter) + 'px');
  };
  window.addEventListener('noise:layout', measureGutter);
  if (window.ResizeObserver && $('channels')) new ResizeObserver(measureGutter).observe($('channels'));

  // --------------------------------------------------------- sidebar width
  const widthKey = 'noise.channelWidth.v2';
  const defaultWidth = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--side-w')) || 264;
  let width = Number(read(widthKey)) || defaultWidth;
  // W14: a temporary cap must not overwrite the preferred width.
  const leftLimit = () => body.dataset.search === 'open' && innerWidth >= regularMin
    ? Math.min(380, compactSide + innerWidth - regularMin + 1) : 380;
  function size(target, limit = 380) {
    width = Math.max(200, Math.min(limit, target));
    panes.style.setProperty('--left', width + 'px');
    handle.setAttribute('aria-valuemin', '200');
    handle.setAttribute('aria-valuemax', String(leftLimit()));
    handle.setAttribute('aria-valuenow', String(Math.round(Math.min(width, leftLimit()))));
  }
  size(width);
  const syncLeft = () => size(width);
  window.addEventListener('resize', syncLeft);
  new MutationObserver(syncLeft).observe(body, {attributes: true, attributeFilter: ['data-search']});
  handle.onpointerdown = e => {
    if (e.button !== 0) return;
    handle.setPointerCapture(e.pointerId);
    e.preventDefault();
  };
  handle.onpointermove = e => {
    if (handle.hasPointerCapture(e.pointerId)) size(e.clientX - $('navigation').getBoundingClientRect().left, leftLimit());
  };
  handle.onlostpointercapture = () => save(widthKey, width);
  handle.ondblclick = () => { size(defaultWidth); save(widthKey, width); };
  handle.onkeydown = e => {
    if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(e.key)) return;
    e.preventDefault();
    const max = leftLimit(), now = Math.min(width, max);
    const next = e.key === 'Home' ? 200 : e.key === 'End' ? max : now + (e.key === 'ArrowLeft' ? -12 : 12);
    if (now === max && next >= max) return;
    size(next, max);
    save(widthKey, width);
  };

  // ------------------------------------------- right-hand panes' widths
  // Room chat beside the stage and the thread pane beside the channel (owner
  // feedback 1): a handle on each one's left edge, by pointer or (focused)
  // the arrow keys, Home and End; double-click resets. Each width is kept
  // per device; the stage or channel beside it reflows as it moves and keeps
  // at least `room` px. Only where the pane sits beside the content (wide
  // and regular); below that both are drawers and the handles are hidden.
  function paneSplitter(id, pane, varName, key, min, max, room) {
    const grip = $(id), el = $(pane);
    if (!grip || !el) return;
    const fallback = () => parseFloat(getComputedStyle(el).width) || min;
    let width = Number(read(key)) || null;
    const limit = () => {
      const box = el.parentElement?.getBoundingClientRect();
      return Math.max(min, Math.min(max, (box?.width || innerWidth) - room));
    };
    let preferred = width;
    function remember() {
      preferred = width;
      save(key, preferred);
    }
    function size(target, keep = true) {
      const hi = limit();
      width = target == null ? null : Math.round(Math.max(min, Math.min(hi, target)));
      if (width == null) document.documentElement.style.removeProperty(varName);
      else document.documentElement.style.setProperty(varName, width + 'px');
      grip.setAttribute('aria-valuemin', String(min));
      grip.setAttribute('aria-valuemax', String(Math.round(hi)));
      grip.setAttribute('aria-valuenow', String(Math.round(width ?? fallback())));
      if (keep) remember();
      window.dispatchEvent(new CustomEvent('noise:pane-resize', { detail: { pane, width } }));
    }
    if (width != null) size(width, false);
    // The width moves with the pointer from where it took hold.
    let grab = null;
    grip.onpointerdown = e => {
      if (e.button !== 0) return;
      grab = { x: e.clientX, w: el.getBoundingClientRect().width };
      grip.setPointerCapture(e.pointerId);
      grip.classList.add('dragging');
      e.preventDefault();
    };
    grip.onpointermove = e => {
      if (grab && grip.hasPointerCapture(e.pointerId)) size(grab.w + grab.x - e.clientX, false);
    };
    grip.onlostpointercapture = () => {
      if (grab && el.getBoundingClientRect().width !== grab.w) remember();
      grab = null;
      grip.classList.remove('dragging');
    };
    grip.ondblclick = () => size(null);
    grip.onkeydown = e => {
      if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(e.key)) return;
      e.preventDefault();
      const now = width ?? fallback();
      size(e.key === 'Home' ? min : e.key === 'End' ? limit() : now + (e.key === 'ArrowLeft' ? 16 : -16));
    };
    // Restore the user's width when the window or the other pane gives room back.
    const watch = new ResizeObserver(() => {
      if (grab || !el.offsetWidth) return;
      const hi = limit();
      grip.setAttribute('aria-valuemax', String(Math.round(hi)));
      if (preferred != null && width !== Math.round(Math.max(min, Math.min(hi, preferred)))) size(preferred, false);
    });
    watch.observe(el.parentElement);
    watch.observe(el);
    grip.addEventListener('focus', () => grip.setAttribute('aria-valuenow', String(Math.round(width ?? fallback()))));
  }
  paneSplitter('split-chat', 'chat-panel', '--chat-panel-w', 'noise.chatPaneWidth.v1', 280, 720, 360);
  paneSplitter('split-thread', 'thread-pane', '--thread-w', 'noise.threadPaneWidth.v1', 240, 640, 360);
  // The Members pane too, remembered like the others.
  paneSplitter('split-people', 'people', '--people-w', 'noise.peoplePaneWidth.v1', 200, 480, 360);

  // ------------------------------------------------------ servers and rail
  // The app supplies the invite parser once its modules have loaded.
  // Stored shortcuts are origins only and never need an invite fragment.
  function destination(value) {
    if (window.NoiseShell.serverDestination) return window.NoiseShell.serverDestination(value);
    const url = new URL(value);
    if (url.href !== url.origin + '/' || (url.protocol !== 'https:' && !(url.protocol === 'http:' &&
        ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname)))) throw Error('Enter an HTTPS server address.');
    return url;
  }
  const key = 'noise.serverShortcuts.v1', stored = window.noiseMac ? [] : read(key);
  // origin → saved name (desktop launcher list) or '' (browser shortcuts).
  const origins = new Map([[location.origin, '']]);
  for (const entry of (Array.isArray(stored) ? stored : []).slice(0,40)) {
    try { origins.set(destination(entry).origin, ''); } catch {}
  }
  // origin → { voice, unread } of the servers open in the Windows app.
  const open = new Map();
  function openStatus(list) {
    open.clear();
    for (const server of Array.isArray(list) ? list.slice(0, 40) : []) {
      try { open.set(new URL(server.origin || server.url).origin, { voice: server.voice === true, sharing: server.sharing === true, dms: Number(server.dms) || 0, unread: (Number(server.dms) || 0) + (Number(server.mentions) || 0) }); } catch {}
    }
    // The voice keys pressed here go to that server (room-media, app.mjs).
    const elsewhere = [...open].some(([origin, s]) => s.voice && origin !== location.origin);
    if (elsewhere) body.dataset.voiceElsewhere = 'true';
    else delete body.dataset.voiceElsewhere;
  }
  if (desktop) {
    // The Windows app keeps its own server list (the launcher); the rail shows it.
    Promise.resolve(desktop.getState?.()).then((state) => {
      for (const server of Array.isArray(state?.servers) ? state.servers.slice(0, 40) : []) {
        try { origins.set(new URL(server.url).origin, typeof server.name === 'string' ? server.name.slice(0, 40) : ''); } catch {}
      }
      openStatus(state?.openServers);
      draw();
    }).catch(() => {});
    window.addEventListener('noise-desktop-servers', (e) => { openStatus(e.detail?.openServers); draw(); });
  }
  if (mac) {
    const servers = (list) => {
      if (!Array.isArray(list)) return;
      for (const origin of origins.keys()) if (origin !== location.origin) origins.delete(origin);
      for (const server of list.slice(0, 40)) {
        try { origins.set(destination(server.origin).origin, typeof server.name === 'string' ? server.name.slice(0, 40) : ''); } catch {}
      }
      openStatus(list);
      draw();
    };
    let told = false;
    window.addEventListener('noise-mac', ({ detail }) => { if (detail?.type === 'servers') { told = true; servers(detail.servers); } });
    mac.request('servers').then((list) => { if (!told) servers(list); }).catch(() => {});
  }
  let target = location.origin;
  let profile = { name: '', iconUrl: '' };
  let unread = { dms: 0, mentions: 0, unread: false };
  const aliasKey = 'noise.serverAlias.v1';
  const localName = $('connection-alias');
  localName.placeholder = location.host;
  const savedName = read(aliasKey);
  localName.value = typeof savedName === 'string' ? savedName.slice(0,40) : '';
  // The per-device alias overrides the owner-set name, which overrides the host.
  const currentName = () => localName.value.trim() || profile.name || location.host;
  const name = origin => origin === location.origin ? currentName() : (origins.get(origin) || new URL(origin).host);
  localName.oninput = () => { save(aliasKey,localName.value.trim()); draw(); };
  function initials(label) {
    const words = label.trim().split(/[\s._-]+/).filter(Boolean);
    return (words.length > 1 ? words[0][0] + words[1][0] : (words[0] || '?').slice(0, 2)).toUpperCase();
  }
  function placeMenu(x, y) {
    // From its trigger: the browser's Tab goes on past it to what follows.
    window.NoiseShell.showFrom(menu, menu.surfaceSource);
    const w = menu.offsetWidth || 232, h = menu.offsetHeight || 220;
    const edge = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--pop-edge')) || 8;
    menu.style.left = Math.max(edge, Math.min(x, innerWidth - w - edge)) + 'px';
    menu.style.top = Math.max(edge, Math.min(y, innerHeight - h - edge)) + 'px';
  }
  // `from`: the control it opens from (the server title, or a rail tile by
  // click or its context menu), which says it is expanded while it is open
  // and gets focus back (the page's surface manager).
  function actions(origin, x, y, from) {
    target = origin;
    if (menu.matches(':popover-open')) menu.hidePopover();
    menu.surfaceSource = from;
    const current = origin === location.origin;
    $('menu-server-name').textContent = name(origin);
    // The menu is named for its server; the visible name inside it is not a
    // menu item, so assistive technology reads it once, as the menu's name.
    menu.setAttribute('aria-label', name(origin));
    $('menu-server-name').setAttribute('aria-hidden', 'true');
    $('server-notifications').hidden = !current;
    $('unsent-open').style.display = current ? '' : 'none';
    $('menu-refresh').hidden = !current || !$('menu-refresh').dataset.partial || !$('offline-banner').hidden;
    // Name & icon: whoever may open it in Settings (manage_server, rc.4).
    const profileLinks = [...document.querySelectorAll('#settings-editor [data-page="health"]')];
    $('server-profile-settings').hidden = !current || (profileLinks.length ? profileLinks.every((l) => l.hidden) : body.dataset.rank !== 'owner');
    $('server-disconnect').textContent = current ? 'Sign out of this server' : 'Remove shortcut';
    $('invite-friend').style.display = current ? '' : 'none';
    placeMenu(x, y);
    menu.querySelector('button:not([hidden]):not([style*="none"])')?.focus();
  }
  function tileFor(origin) {
    const current = origin === location.origin;
    const tile = document.createElement(current || desktop ? 'button' : 'a');
    tile.className = 'server-mark' + (current ? ' current' : '');
    const label = name(origin);
    if (current && profile.iconUrl) {
      const img = document.createElement('img');
      img.src = profile.iconUrl;
      img.alt = '';
      tile.classList.add('has-icon');
      tile.append(img);
    } else {
      const host = new URL(origin);
      const parts = host.hostname.split('.');
      const fallback = parts.length > 2 && ['noise','app','www'].includes(parts[0]) ? parts[1] : parts[0];
      tile.append(initials(current || origins.get(origin) ? label : fallback));
    }
    // This server's mentions (its DMs have their own button); another open
    // server's mentions and DMs together.
    const status = open.get(origin);
    const count = current ? unread.mentions : (status?.unread || 0);
    if (count) {
      const badge = document.createElement('span');
      badge.className = 'badge';
      badge.textContent = count > 99 ? '99+' : String(count);
      tile.append(badge);
      if (!current) tile.classList.add('unread');
    }
    if (status?.voice || status?.sharing) {
      const mark = document.createElement('span');
      mark.className = 'in-voice';
      const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
      svg.setAttribute('class', 'i');
      svg.setAttribute('aria-hidden', 'true');
      const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
      use.setAttribute('href', status.sharing ? '#i-monitor' : '#i-vol');
      svg.append(use);
      mark.append(svg);
      tile.append(mark);
    }
    tile.dataset.label = label + (count ? ', ' + count + (current ? ' mentions' : ' unread') : '') + (status?.voice ? ', in voice' : '') + (status?.sharing ? ', sharing screen' : '');
    tile.setAttribute('aria-label', tile.dataset.label);
    tile.title = status?.sharing ? label + ' · Sharing screen · Stop from the Noise tray menu' : status?.voice ? label + ' · In voice' : label;
    // Every tile opens the server menu (this server's by click too, any by
    // its context menu).
    tile.dataset.ctl = 'server:' + origin;
    tile.setAttribute('aria-haspopup', 'menu');
    tile.setAttribute('aria-expanded', 'false');
    if (current) {
      tile.type = 'button';
      tile.dataset.localServer = '';
      if (body.dataset.inbox !== 'open') tile.setAttribute('aria-current', 'page');
      // With the direct messages inbox open, this server's tile goes back
      // to its channels (app.mjs); otherwise it opens the server menu.
      tile.onclick = () => {
        if (body.dataset.inbox === 'open') { window.dispatchEvent(new Event('noise:inbox-close')); return; }
        const r = tile.getBoundingClientRect(); actions(origin, r.right + 8, r.top, tile);
      };
      syncLocalTile(tile);
    } else if (desktop) {
      tile.type = 'button';
      tile.onclick = () => { Promise.resolve(desktop.openServer?.(origin + '/', origins.get(origin) || undefined)).catch(() => {}); };
    } else {
      tile.href = origin + '/client/'; tile.target = '_blank'; tile.rel = 'noopener noreferrer';
    }
    tile.oncontextmenu = e => { e.preventDefault(); const r = tile.getBoundingClientRect(); actions(origin, e.clientX || r.right, e.clientY || r.top, tile); };
    return tile;
  }
  // This server's tile says what a click does: with the inbox open it goes
  // back to the channels and opens no menu (its context menu still does).
  function syncLocalTile(tile = $('server-list').querySelector('[data-local-server]')) {
    if (!tile) return;
    const inbox = body.dataset.inbox === 'open';
    if (inbox) {
      if (!menu.matches(':popover-open') || menu.surfaceSource !== tile) { tile.removeAttribute('aria-haspopup'); tile.removeAttribute('aria-expanded'); }
      tile.setAttribute('aria-label', tile.dataset.label + ', back to channels');
    } else {
      tile.setAttribute('aria-haspopup', 'menu');
      if (!tile.hasAttribute('aria-expanded')) tile.setAttribute('aria-expanded', 'false');
      tile.setAttribute('aria-label', tile.dataset.label);
    }
  }
  new MutationObserver(() => syncLocalTile()).observe(body, { attributes: true, attributeFilter: ['data-inbox'] });
  // A browser has no Dock or tray: what waits here shows in the tab's title
  // and on the installed app's icon, as the same numbers as the badges.
  function drawCount(label) {
    const count = window.noiseMac || desktop ? 0 : unread.dms + unread.mentions;
    document.title = (count ? '(' + (count > 99 ? '99+' : count) + ') ' : '') + (label === location.host ? 'Noise' : label + ' · Noise');
    if (count === appBadge) return;
    appBadge = count;
    navigator[count ? 'setAppBadge' : 'clearAppBadge']?.(...(count ? [count] : [])).catch(() => {});
  }
  let appBadge = 0;
  function draw() {
    $('server-list').replaceChildren(...Array.from(window.noiseMac ? [location.origin] : origins.keys(), tileFor));
    const label = currentName();
    $('server-heading').textContent = label;
    const mini = $('server-heading-icon');
    if (mini) {
      mini.hidden = !profile.iconUrl;
      mini.replaceChildren(...(profile.iconUrl ? [Object.assign(document.createElement('img'), { src: profile.iconUrl, alt: '' })] : []));
    }
    const dmBadge = $('rail-dm-badge');
    dmBadge.hidden = !unread.dms;
    dmBadge.textContent = unread.dms > 99 ? '99+' : String(unread.dms);
    $('rail-dms').classList.toggle('unread', unread.dms > 0);
    $('rail-dms').setAttribute('aria-label', 'Direct messages' + (unread.dms ? ', ' + unread.dms + ' unread' : ''));
    drawCount(label);
    window.dispatchEvent(new CustomEvent('noise:server-name', { detail: label }));
    window.dispatchEvent(new Event('noise:servers'));
  }
  // The other servers on the rail, for the direct messages inbox (app.mjs):
  // names and, in the apps, each open server's unread DM count.
  // Nothing of this server's own conversations goes to them.
  function otherServers() {
    return [...origins.keys()].filter((origin) => origin !== location.origin)
      .map((origin) => ({ origin, name: name(origin), dms: open.has(origin) ? open.get(origin).dms : null }));
  }
  // Opens another server on its own inbox (#dms, app.mjs): in Noise for
  // Windows and for Mac its page, shown and moved to #dms in place when it
  // is already open (a same-document fragment change: its call keeps
  // running); on the web a new tab.
  // `at`: #dms, or #dm-home=<pin>.<channel>.<agreement> from an earlier linked
  // conversation (cross-dm.mjs), which that page checks before showing.
  function openServerInbox(origin, at = '#dms') {
    if (!origins.has(origin) || origin === location.origin) return;
    if (at !== '#dms' && !/^#dm-home=[0-9a-f]{64}\.\d{1,15}\.[0-9a-f]{64}$/.test(at)) return;
    if (desktop) Promise.resolve(desktop.openServer?.(origin + '/client/' + at, origins.get(origin) || undefined)).catch(() => {});
    else if (mac) mac.request('openServer', { url: origin + '/client/' + at }).catch(() => {});
    else window.open(origin + '/client/' + at, '_blank', 'noopener,noreferrer');
  }
  Object.assign(window.NoiseShell, { otherServers, openServerInbox });
  window.addEventListener('noise:server-profile', (e) => {
    const next = { name: typeof e.detail?.name === 'string' ? e.detail.name : '', iconUrl: e.detail?.iconUrl || '' };
    if (next.name === profile.name && next.iconUrl === profile.iconUrl) return;
    profile = next;
    draw();
  });
  // Kicked or banned from this server (app.mjs): it leaves the saved
  // shortcuts and the Windows app's launcher. Its tile stays while this
  // page shows it.
  window.addEventListener('noise:server-removed', () => {
    const here = location.origin;
    if (desktop) Promise.resolve(desktop.removeServer?.(here + '/')).catch(() => {});
    if (mac) mac.request('removeServer', { origin: here }).catch(() => {});
    const saved = read(key);
    save(key, (Array.isArray(saved) ? saved : []).filter((entry) => { try { return destination(entry).origin !== here; } catch { return false; } }));
  });
  window.addEventListener('noise:unread', (e) => {
    const next = { dms: Number(e.detail?.dms) || 0, mentions: Number(e.detail?.mentions) || 0, unread: !!e.detail?.unread };
    if (next.dms === unread.dms && next.mentions === unread.mentions && next.unread === unread.unread) return;
    unread = next;
    // The other open servers' rails show it too.
    if (desktop) { try { desktop.reportUnread?.(next); } catch {} }
    if (mac) mac.request('reportUnread', next).catch(() => {});
    draw();
  });
  $('server-actions').onclick = () => {
    if (menu.matches(':popover-open')) { menu.hidePopover(); return; }
    const r = $('server-actions').getBoundingClientRect();
    actions(location.origin, r.left, r.bottom + 6, $('server-actions'));
  };
  menu.addEventListener('keydown', (e) => {
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;
    const items = [...menu.querySelectorAll('button')].filter((b) => !b.hidden && b.style.display !== 'none');
    const at = items.indexOf(document.activeElement);
    const next = e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 : (at + (e.key === 'ArrowDown' ? 1 : -1) + items.length) % items.length;
    items[next]?.focus();
    e.preventDefault();
  });
  const closeMenu = () => { try { menu.hidePopover(); } catch {} };
  $('invite-friend').addEventListener('click', closeMenu);
  $('side-invite').onclick = () => $('invite-friend').click();
  const openSettingsPage = (page) => {
    closeMenu();
    $('open-settings').click();
    document.querySelector('[data-page=' + page + ']')?.click();
  };
  $('server-profile-settings').onclick = () => {
    openSettingsPage('health');
    $('server-name-input').focus();
  };
  $('menu-refresh').onclick = () => { closeMenu(); window.dispatchEvent(new Event('noise:refresh')); };
  $('server-notifications').onclick = () => openSettingsPage('notif');
  $('server-disconnect').onclick = () => {
    closeMenu();
    if (target === location.origin) $('logout').click();
    else if (desktop) {
      const removing = target;
      Promise.resolve(desktop.removeServer?.(removing + '/')).then((ok) => {
        if (ok) { origins.delete(removing); draw(); }
      }).catch(() => {});
    } else {
      origins.delete(target);
      save(key, [...origins.keys()]);
      draw();
    }
  };
  const picker = $('server-picker');
  $('entry-server').onclick = $('add-server').onclick = async () => {
    if (window.noiseMac || desktop?.openLauncher) {
      try {
        if (window.noiseMac) await window.noiseMac.request('openLauncher');
        else await desktop.openLauncher();
        return;
      }
      catch { $('login-status').textContent = 'Couldn’t open the server list. Try again.'; return; }
    }
    const saved = $('entry-saved');
    saved.replaceChildren();
    for (const origin of origins.keys()) {
      if (origin === location.origin) continue;
      const link = document.createElement('a');
      link.href = origin + '/client/';
      link.textContent = new URL(origin).host;
      link.target = '_blank';
      link.rel = 'noopener noreferrer';
      saved.append(link);
    }
    saved.hidden = !saved.childElementCount;
    $('add-server-title').textContent = panes.hidden ? 'Switch server' : 'Add a server';
    $('server-address').value = $('picker-error').textContent = '';
    picker.showModal();
  };
  $('close-picker').onclick = () => picker.close();
  $('open-server-form').onsubmit = e => {
    e.preventDefault();
    try {
      const url = destination($('server-address').value.trim());
      if (!origins.has(url.origin) && origins.size >= 40) throw Error('Remove a server shortcut before adding another.');
      origins.set(url.origin, ''); save(key, [...origins.keys()]); draw(); picker.close(); $('server-address').value='';
      if (panes.hidden && url.origin === location.origin && url.hash) window.NoiseShell.showInvite(url.href);
      else window.open(url.href, '_blank', 'noopener,noreferrer');
    } catch (error) { $('picker-error').textContent = error instanceof TypeError ? 'Enter a valid HTTPS server address or Noise web invite.' : error.message; }
  };

  // ------------------------------------------------------- keyboard hooks
  // The Jump box and the statusline open the command palette and the
  // shortcut sheet through cancelable events (app.mjs handles both once
  // signed in, work package 9; its keys come from shortcuts.mjs). Unhandled,
  // the Jump box shows the sidebar's channel list and focuses the current
  // channel.
  function openPalette(source) {
    const unhandled = window.dispatchEvent(new CustomEvent('noise:palette', { cancelable: true, detail: { source } }));
    if (!unhandled || panes.hidden) return;
    if (['narrow', 'phone'].includes(body.dataset.layout) && body.dataset.navOpen !== 'true') $('nav-toggle').click();
    const list = $('channels');
    (list.querySelector('[aria-current="page"]') || list.querySelector('button'))?.focus();
  }
  $('jump').onclick = () => openPalette('jump');
  $('sl-palette').onclick = () => openPalette('statusline');
  $('sl-shortcuts').onclick = () => window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }));
  // Ctrl F stays a hook for message search (work package 5); unhandled, the
  // browser's find bar opens.
  // Like every key handler, it asks the one in-app key rule first
  // (shortcuts.mjs inAppKey, published as window.noiseInAppKey).
  document.addEventListener('keydown', (e) => {
    const gate = window.noiseInAppKey;
    if (panes.hidden || (gate ? !gate(e) : e.isComposing || document.querySelector('dialog[open]'))) return;
    const mod = e.ctrlKey || e.metaKey;
    if (mod && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'f') {
      if (!window.dispatchEvent(new CustomEvent('noise:search', { cancelable: true }))) e.preventDefault();
    }
  });

  // ---------------------------------------- Noise for Windows: caption chrome
  // The app draws Minimise / Maximise / Close natively over the top right of
  // the header and resizes from the top edge natively; the page keeps that
  // corner clear (--caption-reserve, live.css) and sends presentation data
  // only: the header height in CSS px and theme colours as #rrggbb. Moving
  // the window is native too: empty header, sidebar-header and rail space is
  // `app-region: drag` (live.css), which WebView2 turns into the window's
  // caption (drag, Aero Snap, double-click to maximise or restore). Alt+Space
  // and stream fullscreen are handled natively too (WebView2 controller).
  if (desktop?.invoke) {
    const titlebar = $('win-titlebar'), head = $('channel-head');
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 1;
    const ink = canvas.getContext('2d', { willReadFrequently: true });
    const probe = document.createElement('span');
    probe.hidden = true;
    // A CSS colour as #rrggbb, translucent ones composited over `under`.
    const hex = (color, under = '#000') => {
      ink.globalCompositeOperation = 'copy';
      ink.fillStyle = under; ink.fillRect(0, 0, 1, 1);
      ink.globalCompositeOperation = 'source-over';
      ink.fillStyle = color; ink.fillRect(0, 0, 1, 1);
      const [r, g, b] = ink.getImageData(0, 0, 1, 1).data;
      return '#' + [r, g, b].map((v) => v.toString(16).padStart(2, '0')).join('');
    };
    const token = (name) => { probe.style.color = `var(${name})`; return getComputedStyle(probe).color; };
    const surface = (el) => {
      for (; el; el = el.parentElement) {
        const bg = getComputedStyle(el).backgroundColor;
        if (hex(bg, '#fff') === hex(bg, '#000')) return bg;
      }
      return token('--bg1');
    };
    const style = () => {
      const strip = panes.hidden ? titlebar : [...panes.querySelectorAll('.ctx-h, .thr-h, .res-h')]
        .find(el => el.offsetWidth && el.getBoundingClientRect().top === head.getBoundingClientRect().top) || head;
      body.append(probe);
      const bg = hex(surface(strip));
      const colors = {
        bg, fg: hex(token('--fg3'), bg), fgHover: hex(token('--fg'), bg), fgInactive: hex(token('--fg4'), bg),
        hoverBg: hex(token('--bg4'), bg), pressedBg: hex(token('--bg5'), bg),
        closeBg: hex(token('--live'), bg), closeFg: hex(token('--live-ink'), bg), focus: hex(token('--focus'), bg),
      };
      probe.remove();
      return { enabled: true, zoomAware: true, height: strip.clientHeight, colors };
    };
    // The native buttons keep their size when the page is zoomed (W198): the
    // app says how many of the page's pixels they cover now.
    const reserve = (px) => {
      if (px > 0) document.documentElement.style.setProperty('--caption-reserve', px + 'px');
    };
    window.addEventListener('noise-desktop-zoom', (e) => reserve(e.detail?.captionReserve));
    const showChrome = (custom) => {
      if (custom) body.dataset.chrome = 'custom';
      else delete body.dataset.chrome;
      titlebar.hidden = !custom;
    };
    let sent = '', queued = 0, refused = false;
    const send = (force) => {
      cancelAnimationFrame(queued);
      queued = requestAnimationFrame(() => {
        if (refused) return;
        showChrome(true); // reserve the corner before the buttons appear
        const next = style();
        // How tall the native buttons are, for surfaces above the header
        // (Settings' Esc, settings.css; rc.3 F-14).
        if (next.height > 0) document.documentElement.style.setProperty('--caption-h', next.height + 'px');
        const key = JSON.stringify(next);
        if (!force && key === sent) return;
        sent = key;
        desktop.invoke('captionStyle', next).then((state) => {
          if (!state?.custom) throw new Error('refused');
          reserve(state.captionReserve);
        }).catch(() => {
          // An older Noise for Windows (or another server's page) keeps the
          // native titlebar.
          refused = true; sent = '';
          showChrome(false);
        });
      });
    };
    new ResizeObserver(() => send(false)).observe(head);
    new ResizeObserver(() => send(false)).observe(titlebar);
    new MutationObserver(() => send(false)).observe(panes, { attributes: true, attributeFilter: ['hidden'] });
    new MutationObserver(() => send(false)).observe(body, { attributes: true, attributeFilter: ['data-theme', 'style'] });
    // After a navigation that never replaced this page (a download, say) the
    // app restored its titlebar: send the style again.
    window.addEventListener('noise-desktop-chrome', () => { refused = false; send(true); });
    send(true);
  }
  draw();
})();
