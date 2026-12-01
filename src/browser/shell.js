(() => {
  const $ = (id) => document.getElementById(id);
  const panes = $('panes'), handle = $('split-left'), menu = $('server-menu');
  const read = key => { try { return JSON.parse(localStorage.getItem(key)); } catch { return null; } };
  const save = (key, value) => { try { localStorage.setItem(key, JSON.stringify(value)); } catch {} };
  const widthKey = 'noise.channelWidth.v1';
  let width = Number(read(widthKey)) || 228;
  function size(target) {
    width = Math.max(184, Math.min(380, target));
    panes.style.setProperty('--left', width + 'px');
    handle.setAttribute('aria-valuemin', '184');
    handle.setAttribute('aria-valuemax', '380');
    handle.setAttribute('aria-valuenow', String(Math.round(width)));
  }
  size(width);
  handle.onpointerdown = e => {
    if (e.button !== 0) return;
    handle.setPointerCapture(e.pointerId);
    e.preventDefault();
  };
  handle.onpointermove = e => {
    if (handle.hasPointerCapture(e.pointerId)) size(e.clientX - $('navigation').getBoundingClientRect().left);
  };
  handle.onlostpointercapture = () => save(widthKey, width);
  handle.onkeydown = e => {
    if (!['ArrowLeft', 'ArrowRight','Home','End'].includes(e.key)) return;
    e.preventDefault();
    size(e.key === 'Home' ? 184 : e.key === 'End' ? 380 : width + (e.key === 'ArrowLeft' ? -12 : 12));
    save(widthKey, width);
  };

  function destination(value) {
    const url = new URL(value);
    const loopback = ['localhost','127.0.0.1','[::1]'].includes(url.hostname);
    if ((url.protocol !== 'https:' && !(loopback && url.protocol === 'http:')) ||
        url.username || url.password || url.search || !['/', '/client/', '/client'].includes(url.pathname) ||
        (url.hash && !/^#[a-f0-9]{64}\.[A-Za-z0-9_-]{43,128}$/i.test(url.hash))) throw Error('Enter an HTTPS server address or a Noise web invite.');
    url.pathname = '/client/';
    return url;
  }
  const key = 'noise.serverShortcuts.v1', stored = read(key);
  const origins = new Set([location.origin]);
  for (const entry of (Array.isArray(stored) ? stored : []).slice(0,40)) {
    try { origins.add(destination(entry).origin); } catch {}
  }
  let target = location.origin;
  const aliasKey = 'noise.serverAlias.v1';
  const localName = $('connection-alias');
  const defaultName = location.host;
  localName.placeholder = defaultName;
  const savedName = read(aliasKey);
  localName.value = typeof savedName === 'string' ? savedName.slice(0,40) : '';
  const name = origin => origin === location.origin && localName.value.trim() ? localName.value.trim() : new URL(origin).host;
  localName.oninput = () => { save(aliasKey,localName.value.trim()); draw(); };
  function actions(origin, x, y) {
    target = origin;
    $('menu-server-name').textContent = name(origin);
    $('server-settings').hidden = origin !== location.origin;
    $('server-disconnect').textContent = origin === location.origin ? 'Sign out of this server' : 'Remove shortcut';
    $('invite-friend').style.display = origin === location.origin ? '' : 'none';
    menu.style.left = Math.max(4, Math.min(x, innerWidth-232)) + 'px';
    menu.style.top = Math.max(4, Math.min(y, innerHeight-188)) + 'px';
    menu.showPopover();
  }
  function draw() {
    $('server-list').replaceChildren(...Array.from(origins, origin => {
      const current = origin === location.origin;
      const tile = document.createElement(current ? 'button' : 'a');
      tile.className = 'server-mark';
      const host = new URL(origin);
      const parts = host.hostname.split('.');
      const label = parts.length > 2 && ['noise','app','www'].includes(parts[0]) ? parts[1] : parts[0];
      const words = current && localName.value.trim() ? localName.value.trim().split(/\s+/) : [];
      tile.textContent = (words.length>1 ? words[0][0]+words[1][0] : (words[0] || label).slice(0,2)).toUpperCase();
      let hash = 0;
      for (const ch of host.host) hash = (Math.imul(hash, 31) + ch.charCodeAt(0)) >>> 0;
      tile.style.setProperty('--tile-hue',String(hash % 360));
      tile.setAttribute('aria-label', name(origin));
      tile.title = name(origin);
      if (current) {
        tile.setAttribute('aria-current', 'true');
        tile.onclick = () => { const r = tile.getBoundingClientRect(); actions(origin,r.right+5,r.top); };
      } else {
        tile.href = origin + '/client/'; tile.target = '_blank'; tile.rel = 'noopener noreferrer';
      }
      tile.oncontextmenu = e => { e.preventDefault(); const r = tile.getBoundingClientRect(); actions(origin,e.clientX || r.right,e.clientY || r.top); };
      return tile;
    }));
    const currentName = name(location.origin);
    $('server-heading').textContent = currentName;
    if ($('host-name')) $('host-name').textContent = currentName;
    window.dispatchEvent(new CustomEvent('noise:server-name', { detail: currentName }));
  }
  $('server-actions').onclick = () => { const r = $('server-actions').getBoundingClientRect(); actions(location.origin,r.left,r.bottom+4); };
  $('invite-friend').addEventListener('click', () => menu.hidePopover());
  $('server-settings').onclick = () => {
    menu.hidePopover();
    $('open-settings').click();
    document.querySelector('[data-page=connection]').click();
  };
  $('server-disconnect').onclick = () => {
    menu.hidePopover();
    if (target === location.origin) $('logout').click();
    else { origins.delete(target); save(key,[...origins]); draw(); }
  };
  const picker = $('server-picker');
  $('add-server').onclick = () => { $('server-address').value = $('picker-error').textContent = ''; picker.showModal(); };
  $('close-picker').onclick = () => picker.close();
  $('open-server-form').onsubmit = e => {
    e.preventDefault();
    try {
      const url = destination($('server-address').value.trim());
      if (!origins.has(url.origin) && origins.size >= 40) throw Error('Remove a server shortcut before adding another.');
      origins.add(url.origin); save(key,[...origins]); draw(); picker.close(); $('server-address').value='';
      window.open(url.href, '_blank', 'noopener,noreferrer');
    } catch (error) { $('picker-error').textContent = error instanceof TypeError ? 'Enter a valid HTTPS server address or Noise web invite.' : error.message; }
  };
  draw();
})();
