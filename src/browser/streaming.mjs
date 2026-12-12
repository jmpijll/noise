import { icon } from './icons.mjs';
import { removeSurface } from './extras.mjs';
import { label as keyLabel } from './shortcuts.mjs';
import { textEl as el, placePopup, followViewport } from './dom.mjs';

export const presets = {
  Auto: [1440, 60, 15, 'fits the budget'],
  Smooth: [1440, 120, 20, '1440p120 · ~20 Mbps'],
  Sharp: [2160, 60, 30, '4K60 · ~30 Mbps'],
  Custom: [1440, 60, 15, 'codec · fps · bitrate'],
};
// Web capture defaults to 1440p60 ~18 Mbps; 4K60 is offered only when the
// browser reports hardware-efficient 4K60 encode (and proven path bandwidth).
export function webPresets(hw4k60 = false) {
  return {
    Auto: [1440, 60, 18, '1440p60 · ~18 Mbps'],
    Smooth: [1440, 120, 20, '1440p120 · ~20 Mbps'],
    Sharp: hw4k60
      ? [2160, 60, 30, '4K60 · needs ≥30 Mbps up']
      : [2160, 30, 18, '4K30 · ~18 Mbps'],
    Custom: [1440, 60, 18, 'codec · fps · bitrate'],
  };
}
const kinds = { all: 'All', game: 'Games', window: 'Windows', screen: 'Screens' };
const symbols = {game:'pad', window:'win', screen:'monitor'};
const rate = kbps => Number((kbps / 1000).toFixed(2));
const tier = height => height === 2160 ? '4K' : height + 'p';
function btn(text, fn, cls) {
  const b = el('button', text, cls);
  b.type = 'button';
  b.onclick = fn;
  return b;
}
export function sendMetrics(active, dimensions = false) {
  const m = active.metrics || {};
  return [m.codec?.toUpperCase(), m.height && (dimensions && m.width ? m.width + '×' + m.height : tier(m.height)),
    Number.isFinite(m.fps) && m.fps + ' fps', Number.isFinite(m.mbps) && m.mbps.toFixed(1) + ' Mbps up',
    dimensions && Number.isInteger(m.effective_kbps) && rate(m.effective_kbps) + ' Mbps target',
    dimensions && Number.isInteger(m.host_grant_kbps) && m.host_grant_kbps < m.requested_kbps && 'Host limit ' + rate(m.host_grant_kbps) + ' Mbps',
    dimensions && Number.isInteger(m.viewer_ceiling_kbps) && Number.isInteger(m.host_grant_kbps) && m.viewer_ceiling_kbps < m.host_grant_kbps && m.effective_kbps === m.viewer_ceiling_kbps && 'Viewer bandwidth',
    dimensions && Number.isInteger(m.uplink_ceiling_kbps) && Number.isInteger(m.host_grant_kbps) && m.uplink_ceiling_kbps < m.host_grant_kbps && m.effective_kbps === m.uplink_ceiling_kbps && 'Upload bandwidth',
    dimensions && (active.nativeReady ? 'Native capture' : active.stream && 'Browser capture'),
    dimensions && Number.isInteger(active.viewers) && active.viewers + ' watching'].filter(Boolean).join(' · ');
}
export function senderConstraintText(active) {
  if (!active) return '';
  const m = active.metrics || {};
  if (active.allocation?.limiting_reason === 'no_viewers' || m.host_grant_kbps === 0) return 'Waiting for viewers';
  if (active.limit === 'cpu') return "Sender's CPU is limiting the frame rate";
  if (Number.isInteger(m.viewer_ceiling_kbps) && Number.isInteger(m.host_grant_kbps) && m.viewer_ceiling_kbps < m.host_grant_kbps && m.effective_kbps === m.viewer_ceiling_kbps) {
    return 'Viewer bandwidth is limiting quality';
  }
  if (Number.isInteger(m.uplink_ceiling_kbps) && Number.isInteger(m.host_grant_kbps) && m.uplink_ceiling_kbps < m.host_grant_kbps && m.effective_kbps === m.uplink_ceiling_kbps) {
    return 'Upload bandwidth is limiting quality';
  }
  if (active.allocation?.limiting_reason === 'server_upload') return 'Server upload budget is limiting quality';
  if (Number.isInteger(m.host_grant_kbps) && Number.isInteger(m.requested_kbps) && m.host_grant_kbps < m.requested_kbps) {
    return 'Server upload budget is limiting quality (' + rate(m.host_grant_kbps) + ' Mbps)';
  }
  // WebRTC reports "bandwidth" for a receiver or relay cap too.
  if (active.limit === 'bandwidth') return active.stream ? 'Bandwidth is limiting quality' : 'Upload bandwidth is limiting quality';
  if (active.fpsWarning) return active.fpsWarning;
  if (active.negotiatedCapWarning) return active.negotiatedCapWarning;
  return '';
}
export function grantText(a) {
  if (!a) return 'Not reported';
  return rate(a.effective_kbps) + ' of ' + rate(a.requested_kbps) + ' Mbps' +
    ({server_upload:' · server video budget full', no_viewers:' · no viewers'}[a.limiting_reason] || '');
}
// The bridge supplies JPEG bytes, never a remote URL. Object URLs are released
// by the surface that owns the thumbnail (including when capture changes).
export function jpegUrl(base64) {
  if (typeof base64 !== 'string' || base64.length > 360000 || !base64.startsWith('/9j/')) return '';
  try { return URL.createObjectURL(new Blob([Uint8Array.from(atob(base64), c => c.charCodeAt(0))], {type:'image/jpeg'})); }
  catch { return ''; }
}
export function toast(kind, title, detail, action, invoke) {
  document.querySelector('.stream-toast[data-kind="' + kind + '"]')?.remove();
  const box = el('aside', '', 'stream-toast');
  box.dataset.kind = kind;
  const copy = el('div');
  copy.append(el('b', title), el('small', detail));
  const b = btn(action, () => { box.remove(); invoke(); });
  box.append(icon(kind === 'grant' ? 'alert' : 'micoff'), copy, b);
  let stack = document.querySelector('.stream-toast-stack');
  if (!stack) {
    stack = el('div', '', 'stream-toast-stack');
    document.body.append(stack);
  }
  if (kind === 'grant') stack.prepend(box);
  else stack.append(box);
  setTimeout(() => { if (!box.contains(document.activeElement)) box.remove(); }, 12000);
  return box;
}

export function sharingMenu(share, from, grantFocus = false) {
  const active = share.active;
  if (!active) return;
  removeSurface(share.menu);
  const menu = share.menu = el('div', '', 'sharing-menu');
  menu.popover = 'auto';
  menu.setAttribute('role','dialog');
  menu.setAttribute('aria-label','Sharing');
  const close = () => menu.hidePopover();
  const row = (symbol, text, value, fn) => {
    const item = fn ? btn('', fn) : el('div');
    item.className = 'share-row';
    item.append(icon(symbol,16), el('span',text), el('small',value));
    menu.append(item);
    return item;
  };
  menu.append(el('h3', 'Sharing ' + (active.title || 'screen') + (Number.isInteger(active.viewers) ? ' · ' + active.viewers + ' watching' : '')));
  const edit = mode => { close(); share.configure(active.channel, from, mode); };
  const supported = active.nativePending ? !!share.caps : !!active.peer?.pc;
  const change = row('win','Change source…','', () => edit('source'));
  change.disabled = !supported || !!active.switching;
  const options = active.options;
  const quality = row('chart','Quality', (options?.preset || 'Custom') + ' · ' + tier(options?.resolution || share.preferences.resolution) + (options?.fps || share.preferences.fps), () => edit('quality'));
  quality.querySelector('small').append(icon('right',14));
  quality.disabled = !supported || !!active.switching;
  const grant = row('zap','Server grant',grantText(active.allocation));
  grant.tabIndex = -1;
  grant.dataset.grant = '';
  const audio = row('vol','Audio', ({off:'Off',app:'This app only',system:'Whole system',source:'Selected source audio'}[options?.audioMode] || (active.stream?.getAudioTracks().length ? 'Source audio' : 'Off')), () => edit('audio'));
  const browserSound = !active.nativePending && !!active.stream?.getAudioTracks().length;
  audio.disabled = !supported || !!active.switching || (!active.nativePending && !browserSound);
  if (!active.nativePending && !browserSound) {
    audio.title = 'Choose Change source to select picture and sound together.';
    audio.querySelector('small').append(el('span',' · Change source to choose sound'));
  } else if (active.audioNotice) audio.querySelector('small').append(el('span',' · '+active.audioNotice));
  audio.querySelector('small').append(icon('right',14));
  if (!supported) change.title = quality.title = audio.title = 'This capture helper requires stopping and starting a new share';
  const preview = row('eye','Preview my stream','', () => {
    active.preview = active.preview === false;
    close(); share.draw();
  });
  preview.disabled = !(active.stream || active.previewFrame || active.previewUrl);
  preview.title = preview.disabled ? 'This capture helper does not provide a local preview'
    : 'Only on this device. Pauses when Noise loses focus.';
  preview.setAttribute('aria-pressed',String(active.preview !== false && !preview.disabled));
  if (!preview.disabled && active.preview !== false) preview.querySelector('small').append(icon('check',14));
  menu.append(el('hr'));
  const stop = row('x','Stop sharing','', () => { close(); share.stop(); });
  stop.classList.add('danger');
  const key = keyLabel('golive');
  if (key) stop.querySelector('small').append(el('kbd',key));
  document.body.append(menu);
  menu.surfaceSource = from;
  window.NoiseShell.showFrom(menu, from);
  // Above its trigger (below when there is no room), inside the visible
  // view, no taller than it (it scrolls); placed again on every resize.
  const place = (again = false) => {
    if (!menu.matches(':popover-open')) return;
    if (again === true && (!from.isConnected || !from.getClientRects().length)) { menu.hidePopover(); return; }
    placePopup(menu, { anchor: from.getBoundingClientRect(), side: 'above-left', capHeight: true });
  };
  place();
  const resizes = new AbortController();
  followViewport(() => place(true), resizes.signal);
  (grantFocus ? grant : menu.querySelector('button:not(:disabled)')).focus();
  menu.addEventListener('toggle', e => { if (e.newState === 'closed') { resizes.abort(); removeSurface(menu); } });
}

// The page's theme colours for the bundled picker frame (it accepts plain
// colours only, and falls back to its own when text would be unreadable).
function frameTheme() {
  const style = getComputedStyle(document.body), params = new URLSearchParams();
  for (const k of ['bg0','bg1','bg2','bg4','line','line2','line3','fg','fg2','fg3','amber','amber-ink','amber-soft']) {
    const v = style.getPropertyValue('--' + k).trim();
    if (v) params.set(k, v);
  }
  return params.toString();
}

export function picker(share, channel, from, mode, confirm) {
  removeSurface(share.sheet);
  const active = share.active;
  const room = share.room(channel);
  const native = !!share.caps && (!active || active.nativePending);
  const sourcesShown = native && ['start','source'].includes(mode);
  // The Windows app shows its catalogue in a frame it serves itself: this
  // page never sees source titles or thumbnails, only the choice the user
  // confirmed inside the frame (its own Go live / Apply button).
  const framed = sourcesShown && /^https:\/\/[^/]+\/picker\.html$/.test(share.caps?.pickerFrame || '');
  const live = !!active?.live;
  const fixedRate = live && !native && !room?.streaming;
  const presetTable = native ? presets : webPresets(active?.hw4k60 === true);
  const opts = {...{preset:'Auto', resolution:1440, fps:60, bitrate:native ? 15 : 18, codec:'auto', audioMode:'app', cursor:false, maintainFps:true, hdr:false}, ...active?.options};
  if (live) opts.codec = active.metrics?.codec || active.codec || opts.codec;
  // The audio default ("<window> only", as drawn) waits for the catalogue to
  // choose a window; only the user's own choice replaces it.
  const defaultAudio = opts.audioMode;
  let audioChosen = false;
  const sheet = share.sheet = el('dialog','','stream-sheet');
  sheet.channel = channel;
  sheet.setAttribute('aria-labelledby','stream-sheet-title');
  sheet.innerHTML = `<header><h3 id="stream-sheet-title"></h3><button type="button" class="dismiss" aria-label="Close (Esc)"></button></header>
    <iframe class="source-frame" title="Capture sources" hidden></iframe><p class="frame-status" role="status" hidden></p>
    <div class="source-tabs"></div><div class="source-wrap"><div class="source-list" role="group" aria-label="Capture sources"></div></div>
    <div class="source-filter"><label class="filter-field"><input type="search" aria-label="Filter sources"></label><span></span></div>
    <section class="share-quality"><h4>Quality</h4><div class="share-presets"></div><div class="share-custom"></div></section>
    <div class="share-estimate"></div><div class="share-opts"></div>
    <footer><small></small><button type="button" class="cancel">Cancel</button><button type="button" class="btn-accent submit"></button></footer>`;
  const q = s => sheet.querySelector(s);
  q('.dismiss').append(icon('x',16)); q('.filter-field').prepend(icon('search',14));
  const roomName = room?.name || 'this room';
  const remote = room?.tracks.find(t => t.kind === 'video' && t.rendition_of == null && t.member_id !== share.memberId());
  q('h3').textContent = ({start:'Go live in ' + roomName,source:'Change source',quality:'Stream quality',audio:'Stream audio'})[mode];
  q('h3').append(el('small', (native ? 'Windows app' : 'Browser capture') + (remote ? ' · ' + (room.members.get(remote.member_id) || 'Another member') + ' is live too · viewers can watch both side by side' : '')));
  q('footer small').append(icon('shield',16), 'People who can open ' + roomName + ' can watch, in voice or not. Change source, quality or audio later from Sharing.');
  if (room?.streaming && ['source','start'].includes(mode)) q('footer small').append(' The selected source name is visible to the room.');
  q('.submit').append(icon('radio',16), mode === 'start' ? 'Go live' : 'Apply', el('kbd','Enter'));
  let source = active?.source, list = [], kind = 'all', urls = [], revision = 0, closed = false, accepted = false, timer;
  const bridge = window.__noiseDesktop;
  const pickerSession = sourcesShown ? bridge.openSharePicker() : null;
  const clearUrls = () => { urls.forEach(URL.revokeObjectURL); urls = []; };
  const frameStatus = q('.frame-status');
  // Until the frame is there to offer it (a frame that never loads, a
  // blocked or missing bundle), this page offers the Windows picker itself.
  const frameFallback = text => {
    frameStatus.hidden = false;
    frameStatus.replaceChildren(text + ' · ', btn('Use the Windows picker', () => submit(true), 'system-picker'));
  };
  const onPicker = e => pickerSession?.then(id => {
    if (closed || e.detail?.pickerId !== id) return;
    if (e.detail.action === 'ready') frameStatus.hidden = true;
    else if (e.detail.action === 'system') submit(true);
    else if (e.detail.action === 'confirm') submit();
    else if (e.detail.action === 'cancel') sheet.close();
  }).catch(()=>{});
  if (framed) addEventListener('noise-desktop-picker', onPicker);
  sheet.onclose = () => { removeEventListener('noise-desktop-picker', onPicker); pickerSession?.then(id=>bridge.closeSharePicker(id)).catch(()=>{}); closed = true; clearTimeout(timer); clearUrls(); if (!accepted) confirm(null); removeSurface(sheet);
    if (!document.querySelector('dialog[open]') && from?.isConnected && from.checkVisibility()) from.focus({preventScroll:true}); };
  q('.dismiss').onclick = q('.cancel').onclick = () => sheet.close();
  async function submit(system = false) {
    if (!system && q('.submit').disabled) return;
    let sourceHandle;
    if (framed && !system) {
      // The frame holds the selection; the app returns the handle with the
      // chosen source's kind and title only.
      try {
        const chosen = await bridge.selectShareSource(await pickerSession);
        sourceHandle = chosen.handle; source = {kind:chosen.kind, title:chosen.title};
      } catch (e) {
        frameFallback((typeof e === 'string' ? e : e?.message) || 'Source unavailable · choose again');
        return;
      }
    } else if (sourcesShown && !system) {
      try { sourceHandle = await bridge.selectShareSource(await pickerSession,source.id); }
      catch { q('.source-filter span').textContent = 'Source unavailable · choose again'; return; }
    }
    if (closed || !sheet.open) return;
    // The frame's display: whole-system audio unless chosen (F-08).
    if (framed && source?.kind === 'screen' && !audioChosen && opts.audioMode === 'app') opts.audioMode = 'system';
    // App audio stays requested for the Windows picker too: the app answers
    // Off with "App audio unavailable for this source" when it cannot prove
    // the chosen window's process.
    accepted = true; sheet.close();
    confirm({...opts, source:system ? null : source, sourceHandle, systemPicker:system});
  }
  q('.submit').onclick = () => submit();
  sheet.onkeydown = e => {
    // Framed, only the frame's own Go live confirms a source.
    if (e.key === 'Enter' && !e.isComposing && !framed && !e.target.closest('button,select') && !q('.submit').disabled) {
      e.preventDefault(); submit();
    }
  };
  function field(parent, name, key, values) {
    const label = el('label',name + ' '), select = el('select');
    for (const [value,text] of values) select.add(new Option(text, value));
    select.value = String(opts[key]);
    select.onchange = () => { opts[key] = typeof opts[key] === 'number' ? Number(select.value) : select.value; update(); };
    label.append(select); parent.append(label);
    return select;
  }
  const presetsBox = q('.share-presets');
  for (const [name,[resolution,fps,bitrate,cost]] of Object.entries(presetTable)) {
    const b = btn('', () => { Object.assign(opts, {preset:name,resolution,fps,bitrate:fixedRate ? active.options.bitrate : bitrate}); update(); });
    if (fixedRate && name !== 'Custom' && bitrate !== active.options.bitrate) {
      b.disabled = true; b.title = 'Start a new share to change the host bitrate target';
    }
    b.append(el('b',name),el('small',cost)); presetsBox.append(b);
  }
  const custom = q('.share-custom');
  const codecs = native ? share.caps.codecs : active?.live ? [active.codec] : [...new Set((globalThis.RTCRtpSender?.getCapabilities('video')?.codecs || []).map(c=>c.mimeType.split('/')[1].toLowerCase()).filter(c=>['h264','h265','vp8','vp9','av1'].includes(c)))];
  const codec = field(custom,'Codec','codec',[...new Set(['auto',...codecs])].map(c => [c,c.toUpperCase()]));
  codec.disabled = live;
  if (live) codec.title = 'Start a new share to change codec';
  field(custom,'Resolution','resolution',[720,1080,1440,2160].map(v=>[v,tier(v)]));
  field(custom,'Frame rate','fps',[30,60,120].map(v=>[v,v+' fps']));
  const rateChoices = native ? [5,10,15,20,30,50] : [2,5,10,15,18,20,30];
  const rateField = field(custom,'Bitrate','bitrate',[...new Set([...rateChoices,opts.bitrate])].sort((a,b)=>a-b).map(v=>[v,v+' Mbps']));
  rateField.disabled = fixedRate;
  if (fixedRate) rateField.title = 'This host accepts bitrate at the start of a share';
  const optsBox = q('.share-opts');
  const audio = field(optsBox,'Audio','audioMode',native
    ? [['off','Off'],['app','This app only'],['system','Whole system']]
    : [['off','Off'],['source','Selected source audio']]);
  { const set = audio.onchange; audio.onchange = () => { audioChosen = true; set(); }; }
  if (!native) {
    audio.options[1].disabled = mode !== 'source' && !active?.stream?.getAudioTracks().length;
    if (audio.options[1].disabled) opts.audioMode = 'off';
  }
  function check(name,key) {
    const label = el('label'), box = el('input'); box.type = 'checkbox'; box.checked = opts[key];
    box.onchange = () => { opts[key] = box.checked; update(); };
    label.append(box,name); optsBox.append(label);
    return box;
  }
  const cursor = check('Show my cursor','cursor');
  if (!native && !navigator.mediaDevices?.getSupportedConstraints?.().cursor) { cursor.disabled = true; cursor.title = 'Cursor capture is controlled by this browser'; }
  check('Prioritize frame rate when bandwidth drops','maintainFps');
  const hdr = check('HDR','hdr');
  const tabs = q('.source-tabs'), strip = q('.source-list'), filter = q('input[type=search]');
  const tabButtons = Object.keys(kinds).map(k => {
    const b = btn('', () => { kind = k; renderSources(true); });
    tabs.append(b); return b;
  });
  const fallback = btn('Use the Windows picker', () => submit(true),'system-picker');
  const pickerLink = el('span','Not listed? ','picker-link'); pickerLink.append(fallback); tabs.append(pickerLink);
  const more = btn('›', () => strip.scrollBy({left:strip.clientWidth,behavior:'smooth'}),'sources-next');
  more.setAttribute('aria-label','More sources'); q('.source-wrap').append(more);
  filter.oninput = () => renderSources(true);
  strip.onkeydown = e => {
    const names = ['ArrowLeft','ArrowRight','Home','End'];
    if (!names.includes(e.key)) return;
    const buttons = [...strip.querySelectorAll('button')], i = buttons.indexOf(e.target);
    if (i < 0) return;
    e.preventDefault();
    const next = e.key === 'Home' ? 0 : e.key === 'End' ? buttons.length-1 : Math.max(0,Math.min(buttons.length-1,i+(e.key === 'ArrowLeft' ? -1 : 1)));
    buttons[next].focus(); buttons[next].click();
  };
  function renderSources(resetScroll = false) {
    const oldFocus = strip.contains(document.activeElement) && document.activeElement.dataset.id;
    const left = resetScroll ? 0 : strip.scrollLeft;
    const matches = list.filter(s => (kind === 'all' || s.kind === kind) && s.title.toLowerCase().includes(filter.value.toLowerCase()));
    const previousId = source?.id;
    source = matches.find(s => s.id === previousId) || matches[0];
    filter.placeholder = 'Filter ' + list.length + ' sources…';
    tabButtons.forEach((b,i) => {
      const k = Object.keys(kinds)[i];
      b.replaceChildren(...(symbols[k] ? [icon(symbols[k],14)] : []),kinds[k],el('small', String(k === 'all' ? list.length : list.filter(s=>s.kind===k).length)));
      b.setAttribute('aria-pressed', String(kind === k));
    });
    clearUrls(); strip.replaceChildren();
    for (const s of matches) {
      const b = btn('', () => {
        source = s;
        for (const other of strip.children) other.setAttribute('aria-pressed',String(other===b));
        update();
      },'capture-source');
      b.dataset.id = s.id; b.setAttribute('aria-pressed',String(s === source));
      const image = el('img'); image.alt = '';
      const url = jpegUrl(s.jpeg);
      if (url) { urls.push(url); image.src = url; }
      const label = el('span'); label.append(icon(symbols[s.kind],14),el('b',s.title),el('small',s.width+'×'+s.height+(s.fps ? ' · '+s.fps+' fps' : '')));
      b.append(image,label); strip.append(b);
    }
    const shown = Math.min(matches.length,innerWidth <= 600 ? 1 : 3);
    q('.source-filter span').textContent = matches.length ? shown + ' shown' + (matches.length > shown ? ' · the row scrolls' : '') : 'No matching sources';
    more.hidden = matches.length <= shown;
    strip.onscroll = () => {more.disabled = strip.scrollLeft + strip.clientWidth >= strip.scrollWidth - 2;};
    strip.scrollLeft = left;
    strip.onscroll();
    if (oldFocus) [...strip.children].find(b=>b.dataset.id === oldFocus)?.focus({preventScroll:true});
    if (previousId !== source?.id || !q('.share-estimate').childElementCount) update();
    q('.submit').disabled = sourcesShown && !source;
  }
  async function refresh() {
    try {
      const r = await window.__noiseDesktop.listShareSources(await pickerSession);
      if (closed || !sheet.open) return;
      list = r.sources.slice(0,64); renderSources();
    } catch { if (!closed) { list = []; renderSources(); q('.source-filter span').textContent = 'Sources unavailable · use the Windows picker'; } }
    if (!closed && sheet.open) timer = setTimeout(refresh,3000);
  }
  function update() {
    [...presetsBox.children].forEach(b=>b.setAttribute('aria-pressed',String(b.firstChild.textContent===opts.preset)));
    custom.hidden = opts.preset !== 'Custom';
    [...custom.querySelectorAll('select')].forEach((s,i)=>s.value = String(opts[['codec','resolution','fps','bitrate'][i]]));
    hdr.disabled = live || !native || !share.caps?.hdr || !['av1','auto'].includes(opts.codec);
    if (hdr.disabled && !live) opts.hdr = hdr.checked = false;
    hdr.title = live ? 'Start a new share to change HDR' : hdr.disabled ? 'HDR requires native 10-bit PQ AV1 capture' : '10-bit PQ AV1';
    if (framed) audio.options[1].text = 'Selected window only';
    else if (native) audio.options[1].text = source && source.kind !== 'screen' ? source.title + ' only' : 'This app only';
    if (native && !framed) audio.options[1].disabled = !source || source.kind === 'screen';
    // A display has no app of its own: unless chosen otherwise its audio
    // is the whole system (Noise's own sound left out), rc.3 F-08.
    if (audio.options[1].disabled && opts.audioMode === 'app') opts.audioMode = !audioChosen && source?.kind === 'screen' ? 'system' : 'off';
    else if (native && !audioChosen && defaultAudio === 'app' && !audio.options[1].disabled) opts.audioMode = 'app';
    audio.value = opts.audioMode;
    const estimate = q('.share-estimate');
    const pipeline = el('div','','pipeline');
    const path = el('strong',native ? 'Native GPU capture' : 'Browser capture'); if (native) path.prepend(icon('zap',14));
    pipeline.append(path,el('span',(source?.fps ? source.fps + ' → ' : '') + opts.fps + ' fps'),
      el('span',native ? share.caps.encoder + ' ' + (opts.codec === 'auto' ? (share.caps?.codecs[0] || 'h264') : opts.codec).toUpperCase() : (active?.codec || 'Auto').toUpperCase()),
      el('span',opts.preset + ': ' + tier(opts.resolution) + opts.fps + ' · target ' + opts.bitrate + ' Mbps'));
    const allocation = el('div','Allocator preview unavailable'), decoders = el('div','Decoder reports unavailable');
    const foot = el('div','','decode-estimate'); foot.append(decoders,el('small','estimates until you’re live'));
    estimate.replaceChildren(pipeline,allocation,foot);
    const rev = ++revision;
    if (!room?.streaming || mode !== 'start') return;
    share.store.host('streaming',{op:'preview',channel,requested_kbps:opts.bitrate*1000,codec:opts.codec === 'auto' ? (share.caps?.codecs[0] || 'h264') : opts.codec,width:Math.round(opts.resolution*16/9),height:opts.resolution,fps:opts.fps}).then(p => {
      if (closed || rev !== revision) return;
      // Long lists name two and count the rest (rc.3, W22): "Mara, Jules and 14 others".
      const names = ids => {
        const all = ids.map(id=>room.members.get(id)||'Member');
        if (all.length <= 3) return all.length > 1 ? all.slice(0,-1).join(', ')+' and '+all.at(-1) : all.join('');
        return all.slice(0,2).join(', ')+' and '+(all.length-2)+' others';
      };
      const budget = p.budget_kbps == null ? 'unlimited' : rate(p.budget_kbps);
      const current = (p.current_streams || []).map(s=>names([s.publisher])+' '+rate(s.grant_kbps)+' × '+s.copies).join(', ');
      allocation.replaceChildren(el('span','Grants now '+rate(p.current_kbps)+'/'+budget+' Mbps'+(current?' ('+current+')':'')),el('span','with '+names(p.assumed_viewers)+' watching you: '+rate(p.projected_kbps)+'/'+budget));
      allocation.append(el('span','Your grant '+rate(p.grant_kbps)+' Mbps per copy · '+rate(p.forwarded_kbps)+' Mbps forwarded'));
      if (p.budget_kbps > 0) {
        const meter = el('span','','grant-meter'); meter.title = 'Projected allocator grants';
        const now = el('i'), extra = el('i'); now.style.width = 100*p.current_kbps/p.budget_kbps+'%'; extra.style.width = 100*Math.max(0,p.projected_kbps-p.current_kbps)/p.budget_kbps+'%';
        meter.append(now,extra); allocation.append(meter);
      }
      if (p.consequence) {
        const c = p.consequence;
        allocation.append(el('span','If '+names([c.viewer])+' also watches: '+(p.grant_kbps===c.own_kbps?'you stay at ':'your grant drops '+rate(p.grant_kbps)+' → ')+rate(c.own_kbps)+', '+names([c.publisher])+'’s stream drops '+rate(c.before_kbps)+' → '+rate(c.after_kbps)+' Mbps','grant-warning'));
      }
      decoders.replaceChildren();
      for (const state of ['hardware','software','unsupported','unknown']) {
        const ids = p.decoders.filter(d=>d.state === state).map(d=>d.member_id);
        if (!ids.length) continue;
        const report = el('span',names(ids)+': '+({hardware:p.codec.toUpperCase()+' hw decode',software:'software decode',unsupported:'unsupported',unknown:'not reported'}[state]),state==='hardware'?'hw':'');
        if (state === 'hardware') report.prepend(icon('check',14));
        decoders.append(report);
      }
    }).catch(()=>{});
  }
  for (const s of ['.source-tabs','.source-wrap','.source-filter']) q(s).hidden = !sourcesShown || framed;
  q('.share-quality').hidden = mode === 'audio';
  q('.share-estimate').hidden = mode !== 'start';
  optsBox.hidden = mode === 'quality';
  if (mode === 'audio') [...optsBox.children].slice(1).forEach(e=>e.hidden=true);
  sheet.surfaceSource = from; document.body.append(sheet); sheet.showModal();
  q('.submit').disabled = sourcesShown && !framed;
  update();
  if (framed) {
    const frame = q('.source-frame');
    frame.hidden = false;
    // The frame carries the sheet's Go live / Apply.
    q('.submit').hidden = true;
    frameFallback('Loading sources');
    pickerSession.then(() => { if (!closed) frame.src = share.caps.pickerFrame + '#' + frameTheme() + '&action=' + (mode === 'start' ? 'golive' : 'apply'); }, () => {
      if (closed) return;
      frame.hidden = true;
      frameFallback('Sources unavailable');
    });
    frame.focus();
  } else if (sourcesShown) { filter.focus(); refresh(); } else q('.submit').focus();
}

// A peer may report several video records for the same MID. A frame on a
// replacement SSRC wins immediately. Padding alone must not replace a
// previously active stream or reset its stall timers.
export function selectVideoRtp(records, state, outbound = false) {
  const counters = new Map();
  let selected = null, best = -1;
  for (const s of records) {
    if (s.type !== (outbound ? 'outbound-rtp' : 'inbound-rtp') || s.kind !== 'video' || s.isRemote) continue;
    const last = state.counters?.get(s.id);
    const frames = (outbound ? s.framesEncoded : s.framesDecoded) ?? 0;
    const bytes = (outbound ? s.bytesSent : s.bytesReceived) ?? 0;
    counters.set(s.id, { frames, bytes });
    const retained = s.id === state.id;
    const rank = frames > (last?.frames ?? 0) ? 4 : retained && frames > 0 ? 3 :
      bytes > (last?.bytes ?? 0) ? 2 : frames > 0 ? 1 : 0;
    const score = rank * 2 + Number(retained);
    if (score > best) { selected = s; best = score; }
  }
  if (selected) {
    state.counters = counters;
    state.id = selected.id;
  }
  return selected;
}

// Fixed propagation delay doesn't require extra jitter buffering. On a
// longer path require sustained, low-jitter delivery before shortening it.
export function updateVideoPlayout(view) {
  const { videoReceiver, stats } = view;
  if (!videoReceiver || !stats) return;
  const previous = view.playoutMs ?? 50;
  const tight = previous === 25;
  const short = stats.rtt <= (tight ? 18 : 12) && stats.jitterMs <= (tight ? 12 : 7);
  const recent = view.sampleWindow?.slice(-2);
  const live = s => s.dtMs >= 750 && s.dtMs < 2500 &&
    s.received > 0 && s.decoded > 0 && s.freezes === 0;
  const active = recent?.length === 2 && recent.every(live);
  const clean = active && recent.every(s => s.lost === 0);
  const steady = active && stats.rtt <= (tight ? 70 : 60) && stats.jitterMs <= (tight ? 8 : 5);
  // Serialization of a large video frame on a narrow link raises RTP
  // packet jitter even when complete frames arrive at a steady cadence.
  // Keep at least twice the measured jitter and require no frame drops.
  const fullRate = s => s.dropped === 0 && s.decoded * 1000 >= 24 * s.dtMs;
  const flowing = active && Number.isFinite(stats.dropped) && recent.every(fullRate);
  // Avoid starting a steady stream with several seconds of excess delay.
  // A single interval is sufficient only with measured, uninterrupted video
  // and a small fraction of the short buffer consumed by packet jitter.
  const early = recent?.length === 1 && live(recent[0]) && fullRate(recent[0]) &&
    stats.dropped === 0 && recent[0].lost === 0 && stats.rtt <= 60 && stats.jitterMs <= 4;
  const smooth = flowing && stats.rtt <= (tight ? 45 : 35) && stats.jitterMs <= (tight ? 12 : 10);
  // An isolated loss can stay in the five-sample diagnostics window
  // for several seconds after repair. Return after one clean interval if
  // cadence held throughout, otherwise require two. Repeated loss always
  // keeps the extra margin.
  // An isolated loss report can arrive after RTX already repaired the picture.
  // Don't add another 25 ms on a stable short buffer if playback never broke.
  const continuous = tight && flowing && view.sampleWindow.length >= 3 &&
    recent[0].lost === 0 && stats.jitterMs <= 5 && stats.recentDropped === 0;
  const recovered = steady && stats.recentLoss > 0 &&
    (clean || (flowing && recent[1].lost === 0) || continuous) &&
    view.sampleWindow.filter(s => s.lost > 0).length === 1;
  const healthy = stats.playbackState === 'active' &&
    Number.isFinite(stats.rtt) && Number.isFinite(stats.jitterMs) &&
    (recovered || (stats.recentLoss === 0 && (short || early || (clean && (steady || smooth)))));
  const target = healthy ? 25 : 50;
  if (target === previous) return;
  try {
    if ('jitterBufferTarget' in videoReceiver) videoReceiver.jitterBufferTarget = target;
    if ('playoutDelayHint' in videoReceiver) videoReceiver.playoutDelayHint = target / 1000;
    view.playoutMs = target;
  } catch { /* Optional receiver hints on older browsers. */ }
}

// Compute one watch leg's measured rates and stall state independently of the room UI.
export function recordReceiverSample(view, report, { blocked, wallNow = Date.now() }) {
  const inbound = selectVideoRtp(report.values(), view.receiverSelection ||= {});
  let pair = null, transport = null;
  for (const s of report.values()) {
    if (s.type === 'candidate-pair' && (s.selected || s.nominated) && s.state !== 'failed') pair ||= s;
    else if (s.type === 'transport' && s.selectedCandidatePairId) transport ||= s;
  }
  if (transport) pair = report.get(transport.selectedCandidatePairId) || pair;
  const codec = inbound?.codecId && report.get(inbound.codecId);
  const publication = view.publication || view.track;
  const previous = view.prev;
  const sameStream = !!(inbound && previous?.id === inbound.id);
  // Ignore duplicate or out-of-order cached stats replies for the same stream
  // so zero-dt samples never wipe bitrate or flip stall state.
  if (sameStream && Number.isFinite(inbound.timestamp) && Number.isFinite(previous.at) && inbound.timestamp <= previous.at) {
    return;
  }
  const dtMs = sameStream && inbound.timestamp > previous.at ? inbound.timestamp - previous.at : 0;
  let mbps = null;
  let bytesDelta = 0, freezesDelta = 0, freezesDurDelta = 0, framesDecodedDelta = 0, decodeTimeDelta = 0, droppedDelta = 0, lostDelta = 0, receivedDelta = 0, keyFramesDelta = 0, pausesDelta = 0;
  const hasBytes = Number.isFinite(inbound?.bytesReceived);
  const bytesReceived = hasBytes ? Math.max(0, inbound.bytesReceived) : 0;
  const hasLost = Number.isFinite(inbound?.packetsLost);
  const hasReceived = Number.isFinite(inbound?.packetsReceived);
  const lost = hasLost ? Math.max(0, inbound.packetsLost) : 0;
  const received = hasReceived ? Math.max(0, inbound.packetsReceived) : 0;
  const totalFreezes = Number.isFinite(inbound?.freezeCount) ? inbound.freezeCount : 0;
  const totalFreezesDur = Number.isFinite(inbound?.totalFreezesDuration) ? inbound.totalFreezesDuration : 0;
  const hasDecodedCounter = Number.isFinite(inbound?.framesDecoded);
  const framesDecoded = hasDecodedCounter ? Math.max(0, inbound.framesDecoded) : 0;
  const totalDecodeTime = Number.isFinite(inbound?.totalDecodeTime) ? inbound.totalDecodeTime : 0;
  const framesDropped = Number.isFinite(inbound?.framesDropped) ? Math.max(0, inbound.framesDropped) : 0;
  const keyFramesDecoded = Number.isFinite(inbound?.keyFramesDecoded) ? Math.max(0, inbound.keyFramesDecoded) : null;
  const totalPauses = Number.isFinite(inbound?.pauseCount) ? Math.max(0, inbound.pauseCount) : 0;
  const firstSampleAt = sameStream && Number.isFinite(previous.firstSampleAt) ? previous.firstSampleAt : (inbound ? inbound.timestamp : wallNow);
  let lastDecodedAt = sameStream ? previous.lastDecodedAt : null;
  let lastBytesAt = sameStream ? previous.lastBytesAt : null;
  if (inbound && dtMs > 0) {
    bytesDelta = Math.max(0, bytesReceived - previous.bytes);
    mbps = (bytesDelta * 8) / (dtMs * 1000);
    freezesDelta = Math.max(0, totalFreezes - previous.freezes);
    freezesDurDelta = Math.max(0, totalFreezesDur - previous.freezesDur);
    framesDecodedDelta = Math.max(0, framesDecoded - previous.decoded);
    decodeTimeDelta = Math.max(0, totalDecodeTime - previous.decodeTime);
    droppedDelta = Math.max(0, framesDropped - previous.dropped);
    lostDelta = Math.max(0, lost - previous.lost);
    receivedDelta = Math.max(0, received - previous.received);
    keyFramesDelta = keyFramesDecoded != null && previous.keyFrames != null ? Math.max(0, keyFramesDecoded - previous.keyFrames) : 0;
    pausesDelta = Math.max(0, totalPauses - previous.pauses);
  }
  if (inbound) {
    if ((sameStream && framesDecodedDelta > 0) || (!sameStream && framesDecoded > 0)) lastDecodedAt = inbound.timestamp;
    if ((sameStream && bytesDelta > 0) || (!sameStream && bytesReceived > 0)) lastBytesAt = inbound.timestamp;
    view.prev = {
      id: inbound.id, bytes: bytesReceived, at: inbound.timestamp, wallAt: wallNow,
      freezes: totalFreezes, freezesDur: totalFreezesDur,
      decoded: framesDecoded, decodeTime: totalDecodeTime,
      dropped: framesDropped, lost, received, keyFrames: keyFramesDecoded, pauses: totalPauses,
      firstSampleAt, lastDecodedAt, lastBytesAt,
    };
  }
  view.sampleWindow ||= [];
  if (inbound && sameStream && dtMs > 0) {
    view.sampleWindow.push({
      dtMs,
      freezes: freezesDelta,
      freezesDur: freezesDurDelta,
      bytes: bytesDelta,
      decoded: framesDecodedDelta,
      decodeTime: decodeTimeDelta,
      dropped: droppedDelta,
      lost: lostDelta,
      received: receivedDelta,
      keyFrames: keyFramesDelta,
    });
    if (view.sampleWindow.length > 5) view.sampleWindow.shift();
  } else if (inbound && !sameStream) {
    view.sampleWindow = [];
  }
  let recentFreezeDur = 0, recentFreezes = 0, windowDtMs = 0, windowBytes = 0, windowDecoded = 0, windowDecodeTime = 0, windowDropped = 0, windowLost = 0, windowReceived = 0, windowKeyFrames = 0;
  for (const entry of view.sampleWindow) {
    recentFreezeDur += entry.freezesDur;
    recentFreezes += entry.freezes;
    windowDtMs += entry.dtMs;
    windowBytes += entry.bytes;
    windowDecoded += entry.decoded;
    windowDecodeTime += entry.decodeTime;
    windowDropped += entry.dropped;
    windowLost += entry.lost;
    windowReceived += entry.received;
    windowKeyFrames += entry.keyFrames;
  }
  const windowDecodeMs = windowDecoded > 0 ? (windowDecodeTime * 1000) / windowDecoded : null;
  const windowLossPct = (windowLost + windowReceived) > 0 ? (100 * windowLost) / (windowLost + windowReceived) : null;
  const windowMbps = windowDtMs > 0 ? (windowBytes * 8) / (windowDtMs * 1000) : mbps;
  const msSinceDecoded = inbound && lastDecodedAt != null ? Math.max(0, Math.round(inbound.timestamp - lastDecodedAt)) : null;
  const msSincePresented = view.vfcSupported && view.lastPresentedAt != null ? Math.max(0, Math.round(wallNow - view.lastPresentedAt)) : null;
  let fps = null;
  if (Number.isFinite(inbound?.framesPerSecond)) {
    fps = (hasDecodedCounter && msSinceDecoded != null && msSinceDecoded >= 2000 && framesDecodedDelta === 0)
      ? 0
      : Math.round(inbound.framesPerSecond);
  } else if (hasDecodedCounter && dtMs > 0) {
    fps = Math.round((framesDecodedDelta * 1000) / dtMs);
  }
  const sourceFps = Number.isFinite(publication?.format?.fps) ? publication.format.fps : null;
  const hw = typeof inbound?.powerEfficientDecoder === 'boolean' ? inbound.powerEfficientDecoder : null;
  const isHidden = globalThis.document?.hidden === true || view.figure?.hidden === true;
  const isPaused = (view.video?.paused === true && view.connected === true && !blocked) ||
    publication?.paused === true ||
    (pausesDelta > 0 && recentFreezes === 0 && msSinceDecoded != null && msSinceDecoded < 2000);
  const hasDecodedEver = lastDecodedAt != null || framesDecoded > 0;
  const startupElapsedMs = inbound ? Math.max(0, Math.round(inbound.timestamp - firstSampleAt)) : (view.started ? Math.max(0, wallNow - view.started) : 0);
  // Completed WebRTC freeze counters miss an ongoing stall whose counters stay
  // flat; combine completed freeze duration with elapsed time since the last
  // decoded / presented frame while visible and unpaused.
  const completedFreeze = recentFreezeDur >= 0.5 || (recentFreezes >= 2 && recentFreezeDur >= 0.4);
  const noDecode = hasDecodedEver && msSinceDecoded != null && msSinceDecoded >= 2000;
  const decodeStall = noDecode && (bytesDelta > 0 || receivedDelta > 0 || lostDelta > 0 || droppedDelta > 0);
  const prevMsSinceDecoded = sameStream && previous?.lastDecodedAt != null && Number.isFinite(previous.at)
    ? Math.max(0, Math.round(previous.at - previous.lastDecodedAt))
    : null;
  const streamClock = Number.isFinite(inbound?.timestamp) ? inbound.timestamp : wallNow;
  // Start the first-paint clock at the first decode. A static desktop may
  // produce neither packets nor callbacks until something changes.
  if (!sameStream || isHidden || isPaused || !hasDecodedEver) view.firstVisibleDecodeAt = null;
  if (hasDecodedEver && !isHidden && !isPaused) view.firstVisibleDecodeAt ??= wallNow;
  if (isHidden || isPaused) {
    view.wasInactiveForPresent = true;
    view.presentGraceAt = null;
    view.presentGraceWallAt = null;
  } else if (view.wasInactiveForPresent) {
    view.wasInactiveForPresent = false;
    view.presentGraceAt = streamClock;
    view.presentGraceWallAt = wallNow;
  } else if (!sameStream && view.lastPresentedAt != null) {
    view.presentGraceAt = streamClock;
    view.presentGraceWallAt = wallNow;
  } else if (view.lastPresentedAt != null && framesDecodedDelta > 0 && prevMsSinceDecoded != null && prevMsSinceDecoded >= 2000) {
    view.presentGraceAt = streamClock;
    view.presentGraceWallAt = wallNow;
  }
  if (view.presentGraceWallAt != null && view.lastPresentedAt != null && view.lastPresentedAt > view.presentGraceWallAt) {
    view.presentGraceAt = null;
    view.presentGraceWallAt = null;
  }
  const inPresentGrace = view.presentGraceAt != null && (streamClock - view.presentGraceAt) < 2000;
  const presentationAge = msSincePresented ?? (wallNow - (view.firstVisibleDecodeAt ?? wallNow));
  const presentStall = view.vfcSupported && framesDecodedDelta > 0 && presentationAge >= 2000 && !inPresentGrace;
  const startupStall = !hasDecodedEver && startupElapsedMs >= 3000;
  const sustainedFreeze = !isHidden && !isPaused && (completedFreeze || decodeStall || presentStall || startupStall);
  let playbackState = 'active';
  if (isHidden) playbackState = 'hidden';
  else if (isPaused) playbackState = 'paused';
  else if (sustainedFreeze) playbackState = 'stalled';
  else if (noDecode) playbackState = 'waiting';
  else if (!hasDecodedEver) playbackState = 'startup';
  else if (fps != null && fps > 0 && fps <= 5 && (sourceFps == null || sourceFps >= 15) &&
    (windowLossPct == null || windowLossPct < 1) && windowDropped === 0 && (windowDecodeMs == null || windowDecodeMs <= 16)) {
    playbackState = 'static';
  }
  let limitingReason = null;
  if (sustainedFreeze) {
    const budgetFps = Math.max(fps || 0, sourceFps || 0, 15);
    if (presentStall) {
      limitingReason = 'Waiting for video presentation';
    } else if (hw === false && ((windowDecodeMs != null && windowDecodeMs > 16) || windowDropped >= 3)) {
      limitingReason = 'Software decoder is falling behind';
    } else if ((windowDecodeMs != null && windowDecodeMs > (1000 / budgetFps) * 0.9) || (windowDropped >= 5 && windowDecoded > 0)) {
      limitingReason = 'Receiver decoder is limiting the frame rate';
    } else if (windowLossPct != null && windowLossPct >= 2) {
      limitingReason = 'Packet loss is causing freezes';
    } else if (completedFreeze && !decodeStall && !startupStall) {
      limitingReason = 'Stream is freezing';
    } else {
      limitingReason = 'Waiting for frames';
    }
  }
  const local = pair?.localCandidateId && report.get(pair.localCandidateId);
  const remote = pair?.remoteCandidateId && report.get(pair.remoteCandidateId);
  const width = view.video?.videoWidth || inbound?.frameWidth || 0;
  const height = view.video?.videoHeight || inbound?.frameHeight || 0;
  const buffer = inbound?.jitterBufferEmittedCount > 0 ? Math.round((inbound.jitterBufferDelay / inbound.jitterBufferEmittedCount) * 1000) : null;
  const cumulativeLoss = (hasLost || hasReceived) && (received + lost) > 0 ? (100 * lost) / (received + lost) : null;
  view.stats = {
    codec: codec?.mimeType?.split('/')[1]?.toUpperCase() || String(publication?.codec || '').toUpperCase(),
    hw,
    width,
    height,
    sourceWidth: Number.isFinite(publication?.format?.width) ? publication.format.width : null,
    sourceHeight: Number.isFinite(publication?.format?.height) ? publication.format.height : null,
    fps,
    sourceFps,
    mbps,
    recentMbps: windowMbps,
    buffer,
    dropped: inbound?.framesDropped ?? null,
    recentDropped: view.sampleWindow.length ? windowDropped : null,
    freezes: inbound?.freezeCount ?? null,
    freezesDur: Number.isFinite(inbound?.totalFreezesDuration) ? inbound.totalFreezesDuration : null,
    keyFrames: keyFramesDecoded,
    recentKeyFrames: view.sampleWindow.length ? windowKeyFrames : null,
    msSinceDecoded,
    msSincePresented,
    playbackState,
    sustainedFreeze,
    limitingReason,
    loss: cumulativeLoss,
    recentLoss: hasReceived && hasLost ? windowLossPct : null,
    jitterMs: Number.isFinite(inbound?.jitter) ? inbound.jitter * 1000 : null,
    recentDecodeMs: windowDecodeMs,
    path: local ? ([local, remote].some(c => c?.candidateType === 'relay') ? 'relay ' : 'direct ') + String(local.protocol || '').toUpperCase() : null,
    rtt: Number.isFinite(pair?.currentRoundTripTime) ? Math.round(pair.currentRoundTripTime * 1000) : null,
  };
  // Bounded anonymous per-leg trace: counters and timing only, no video,
  // chat, addresses, or account data.
  const trace = view.trace ||= [];
  trace.push({
    t: inbound ? Math.round(inbound.timestamp) : wallNow,
    dtMs,
    state: playbackState,
    fps,
    width,
    height,
    mbps: mbps != null ? Number(mbps.toFixed(2)) : null,
    queueMs: buffer,
    droppedDelta,
    droppedTotal: inbound?.framesDropped ?? null,
    freezesDelta,
    freezesDurDelta: Number(freezesDurDelta.toFixed(3)),
    sustainedFreeze,
    msSinceDecoded,
    msSincePresented,
    keyFramesDelta,
    keyFramesTotal: keyFramesDecoded,
    lossPct: windowLossPct != null ? Number(windowLossPct.toFixed(2)) : null,
    decodeMs: windowDecodeMs != null ? Number(windowDecodeMs.toFixed(2)) : null,
    reason: limitingReason,
  });
  if (trace.length > 120) trace.shift();
}
