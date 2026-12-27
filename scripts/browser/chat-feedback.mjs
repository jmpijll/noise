// The owner's first test of 2.0.0-rc.1, chat side (feedback-1), headless on
// the host itself (dev-ui forwards every request unchanged):
//   1. the GIF and emoji pickers open inside the visible view at every size
//      (phone included) and never scroll the page;
//   2. images in messages are borderless (no frame, no name row), named on
//      hover and in a borderless lightbox; other files keep their card;
//   3. an image not yet on this device shows a placeholder at its shape while
//      it loads (no "File is not cached"), each file downloads once, and only
//      a real failure shows an error with Retry;
//   4. a thread under a GIF or a link has a real title (pane, Threads list)
//      and its replies render embeds as the channel does;
//   5. the thread chip sits under the message, aligned with its body, for
//      text, image, GIF and file messages;
//   6. the emoji picker keeps its size while searching, has the full Unicode
//      set with names, groups and skin tones;
//   7. context menus: messages (at the pointer, with Copy link, which opens
//      the message here), images, people, channels; text fields and selected
//      text keep the browser's menu; Shift F10 and a long press open them;
//   8. voice slash commands say why they cannot run outside a call;
//   9. the thread pane and a voice room's chat resize from their left edge
//      (pointer, arrow keys, double-click resets), kept across a reload.
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/chat-feedback.mjs [--binary path]
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, wait } from './util.mjs';

const binaryArg = process.argv.indexOf('--binary');
const binary = binaryArg > 0 ? process.argv[binaryArg + 1] : undefined;
const { until, waitFor } = poller(50);
const settles = (b, js, ms = 5000) => waitFor(b, 'settle', js, ms).then(() => true, () => false);
const KEYS = { Enter: [13, 'Enter', '\r'], Escape: [27, 'Escape'], ArrowLeft: [37, 'ArrowLeft'], ArrowRight: [39, 'ArrowRight'], F10: [121, 'F10'], Tab: [9, 'Tab'] };
async function press(b, key, modifiers = 0) {
  const [vk, code, text] = KEYS[key];
  await b.send('Input.dispatchKeyEvent', { type: text ? 'keyDown' : 'rawKeyDown', key, code, modifiers, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, ...(text ? { text, unmodifiedText: text } : {}) });
  await b.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, modifiers, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
}
const typeText = (b, text) => b.send('Input.insertText', { text });
const mouse = (b, type, x, y, extra = {}) => b.send('Input.dispatchMouseEvent', { type, x, y, button: 'left', clickCount: 1, ...extra });
async function rightClick(b, x, y) {
  await mouse(b, 'mouseMoved', x, y, { button: 'none' });
  await mouse(b, 'mousePressed', x, y, { button: 'right' });
  await mouse(b, 'mouseReleased', x, y, { button: 'right' });
}
// Measured once the scroll has settled (the feed may draw rows above it and
// shift it).
const center = (b, js) => b.evaluate(`(async () => { const find = () => ${js}; find().scrollIntoView({ block: 'center', behavior: 'instant' });
  const frame = () => new Promise((r) => requestAnimationFrame(() => r()));
  let last = '';
  for (let i = 0; i < 20; i++) { await frame(); const r = find().getBoundingClientRect(); const now = r.left + ',' + r.top; if (now === last) break; last = now; }
  const target = find();
  await target.decode?.().catch(() => {});
  target.scrollIntoView({ block: 'center', behavior: 'instant' });
  await frame();
  const r = find().getBoundingClientRect(); return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) }; })()`);
const post = (text, where = '#feed') => `[...document.querySelectorAll(${JSON.stringify(where + ' .post')})].find((p) => p.textContent.includes(${JSON.stringify(text)}))`;
const isOpen = (id) => `${q('#' + id)}.matches(':popover-open')`;
const isOpenJs = (id) => isOpen(id);
const menuItems = (id) => `[...${q('#' + id)}.querySelectorAll('button')].map((x) => x.textContent)`;
const size = (b, width, height, mobile = false) => b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
const results = [];
const check = (name, ok, detail = '') => { results.push([name, !!ok]); console.log((ok ? 'ok   ' : 'FAIL ') + name + (ok ? '' : ' ' + detail)); };

// A 4×3 GIF, answered for every https://x.test/*.gif (no outside requests).
const GIF = 'R0lGODlhBAADAPAAAP8AAP///yH5BAAAAAAALAAAAAAEAAMAAAIDhI9WADs=';
// Every request to the host passes through here: a file's downloads (its one
// GET, or download_chunk from an older path) counted per file, and held back
// or failed while a check asks for it.
function intercept(b) {
  const state = { chunks: new Map(), previews: [], mode: 'pass', held: [] };
  b.ws.addEventListener('message', (event) => {
    let m;
    try { m = JSON.parse(typeof event.data === 'string' ? event.data : Buffer.from(event.data).toString('utf8')); } catch { return; }
    if (m.method !== 'Fetch.requestPaused') return;
    const { requestId, request } = m.params;
    if (request.url.startsWith('https://x.test/') || request.url.startsWith('https://i.ytimg.com/')) {
      state.previews.push({ url: request.url, referer: request.headers.Referer });
      b.send('Fetch.fulfillRequest', { requestId, responseCode: 200, responseHeaders: [{ name: 'Content-Type', value: 'image/gif' }], body: GIF }).catch(() => {});
      return;
    }
    let cmd = null;
    try { cmd = JSON.parse(request.postData || 'null')?.request?.command; } catch {}
    const file = /\/api\/v1\/attachments\/[^/]+\/([^/?]+)/.exec(request.url);
    if (file) cmd = { op: 'download_file', attachment_id: decodeURIComponent(file[1]) };
    if (cmd?.op !== 'download_chunk' && cmd?.op !== 'download_file') { b.send('Fetch.continueRequest', { requestId }).catch(() => {}); return; }
    state.chunks.set(cmd.attachment_id, (state.chunks.get(cmd.attachment_id) || 0) + 1);
    if (state.mode === 'fail') {
      b.send('Fetch.fulfillRequest', { requestId, responseCode: 503, responseHeaders: [{ name: 'Content-Type', value: 'text/plain' }], body: Buffer.from('busy').toString('base64') }).catch(() => {});
    } else if (state.mode === 'hold') state.held.push(requestId);
    else b.send('Fetch.continueRequest', { requestId }).catch(() => {});
  });
  return b.send('Fetch.enable', { patterns: [{ urlPattern: 'https://x.test/*', requestStage: 'Request' }, { urlPattern: 'https://i.ytimg.com/*', requestStage: 'Request' }, { urlPattern: '*/api/v1/request*', requestStage: 'Request' }, { urlPattern: '*/api/v1/attachments/*', requestStage: 'Request' }] }).then(() => state);
}
async function open(h, label, before = null) {
  const b = await launchBrowser({ label, disableGpu: true });
  await size(b, 1440, 900);
  await b.send('Emulation.setFocusEmulationEnabled', { enabled: true });
  const net = await intercept(b);
  await before?.(net, b);
  // Clipboard writes land here (no permission prompt headless).
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: 'window.copied = null; try { Object.defineProperty(navigator, "clipboard", { value: { writeText: async (t) => { window.copied = t; } } }); } catch {}' });
  await b.navigate(h.signInUrl('jamie'));
  await waitFor(b, 'signed in', "!document.querySelector('#panes').hidden && !!document.querySelector('#channels button[data-id]')", 30000);
  return { b, net };
}

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, binary, log: () => {} });
const ch = h.channels;
let n = 0;
const send = (who, body, extra = {}) => h.api(who, 'history', { op: 'send_message', channel_id: ch.general, client_message_id: 'fb-chat-' + n++, body, upload_ids: [], ...extra }).then((r) => r.message);
const feedRows = async () => (await h.api('jamie', 'history', { op: 'sync', channel_id: ch.general, limit: 100 })).messages;
// A file sent from the host's API (start, chunks, finish).
async function upload(who, filename, type, bytes) {
  const up = await h.api(who, 'history', { op: 'start_upload', channel_id: ch.general, client_upload_id: 'fb-up-' + n++, filename, content_type: type, size_bytes: bytes.length, inline: false });
  await h.api(who, 'history', { op: 'upload_chunk', channel_id: ch.general, upload_id: up.upload_id, offset: 0, data_b64: bytes.toString('base64') });
  return up.upload_id;
}
const browsers = [];
try {
  // Seeds: a GIF, a link and a file, each with a thread; the seed's image too.
  const gifRoot = await send('mara', 'https://x.test/party.gif');
  const linkRoot = await send('theo', 'https://x.test/notes/patch-day');
  const textRoot = await send('rik', 'plain words with a thread under them');
  const fileUp = await upload('rik', 'build-log.txt', 'text/plain', Buffer.from('build ok\n'.repeat(50)));
  const fileRoot = await send('rik', 'the log', { upload_ids: [fileUp] });
  const image = (await feedRows()).find((m) => m.body?.startsWith("here's the frame-time graph"));
  for (const root of [gifRoot, linkRoot, textRoot, fileRoot, image])
    await send('jules', root === gifRoot ? 'https://x.test/reply.gif' : 'replying here', { thread_root_seq: root.seq });
  const imageFile = image.attachments[0];

  // ---- 3. Loading: a fresh device, the file's chunks held back.
  // Windows runners can start with reduced motion. Select the initial
  // preference before startup and hold downloads until both states are read.
  const motion = (page, value) => page.send('Emulation.setEmulatedMedia', {
    features: value ? [{ name: 'prefers-reduced-motion', value }] : [],
  });
  const A = await open(h, 'fb-chat-a', (net, page) => {
    net.mode = 'hold';
    return motion(page, 'no-preference');
  });
  const b = A.b;
  browsers.push(b);
  await b.evaluate(`${q('#channels')}.querySelector('button[data-id="${ch.general}"]').click()`);
  const media = `${post("here's the frame-time graph")}?.querySelector('.attachment-media')`;
  await waitFor(b, 'placeholder', `!!${media}?.querySelector('.media-placeholder')`);
  const placeholder = () => b.evaluate(`(() => { const p = ${media}.querySelector('.media-placeholder'), r = p.getBoundingClientRect();
    return { ratio: Math.round(r.width / r.height * 100) / 100, w: Math.round(r.width), text: ${media}.textContent, shimmer: getComputedStyle(p, '::after').animationName,
      failed: ${media}.classList.contains('is-failed'), old: document.body.textContent.includes('File is not cached') }; })()`);
  const valid = ph => Math.abs(ph.ratio - 3) < 0.05 && ph.w === 400 && !ph.failed && !ph.old && !ph.text.includes('Retry');
  const ph = await placeholder();
  check('3. the 3:1 image placeholder shimmers while loading with motion enabled',
    valid(ph) && ph.shimmer === 'media-shimmer', JSON.stringify(ph));
  await motion(b, 'reduce');
  const still = await placeholder();
  check('3. reduced motion keeps the loading placeholder at the same size without shimmer',
    valid(still) && still.ratio === ph.ratio && still.shimmer === 'none', JSON.stringify(still));
  await motion(b, null);
  A.net.mode = 'pass';
  await Promise.all(A.net.held.splice(0).map(requestId => b.send('Fetch.continueRequest', { requestId })));
  await waitFor(b, 'image landed', `!!${media}?.querySelector('img.post-image') && ${media}.querySelector('img.post-image').complete`, 30000);
  await wait(1500);
  const chunks = A.net.chunks.get(imageFile.attachment_id);
  check('3. the file downloads once (one GET, backfill included)', chunks === 1, JSON.stringify({ chunks, size: imageFile.size_bytes }));

  // ---- 2. Borderless images, the lightbox, the file card.
  const look = await b.evaluate(`(() => { const box = ${media}, img = box.querySelector('img.post-image'), s = getComputedStyle(box), i = getComputedStyle(img);
    return { border: s.borderTopWidth, bg: s.backgroundColor, pad: s.paddingTop, meta: !!box.querySelector('.attachment-meta, a[download]'), radius: parseFloat(i.borderTopLeftRadius), title: img.title, alt: img.alt,
      text: box.textContent.trim() }; })()`);
  check('2. an image is borderless with rounded corners, no name or size row; its name is its title and alt',
    look.border === '0px' && look.bg === 'rgba(0, 0, 0, 0)' && look.pad === '0px' && !look.meta && look.radius > 0 && look.title === imageFile.filename && look.alt === imageFile.filename && look.text === '', JSON.stringify(look));
  // Opened with the mouse, as the owner does.
  const opener = await center(b, `${media}.querySelector('img.post-image')`);
  await mouse(b, 'mouseMoved', opener.x, opener.y, { button: 'none' });
  await mouse(b, 'mousePressed', opener.x, opener.y);
  await mouse(b, 'mouseReleased', opener.x, opener.y);
  await waitFor(b, 'lightbox', `${q('#image-lightbox')}.open`);
  const lb = await b.evaluate(`(() => { const d = getComputedStyle(${q('#image-lightbox')}), i = getComputedStyle(${q('#lightbox-img')});
    return { border: d.borderTopWidth, bg: d.backgroundColor, shadow: d.boxShadow, imgBorder: i.borderTopWidth, title: ${q('#lightbox-title')}.textContent, named: ${q('#image-lightbox')}.getAttribute('aria-labelledby') }; })()`);
  check('2. the lightbox is borderless and names the image', lb.border === '0px' && lb.bg === 'rgba(0, 0, 0, 0)' && lb.shadow === 'none' && lb.imgBorder === '0px' && lb.title === imageFile.filename && lb.named === 'lightbox-title', JSON.stringify(lb));
  // rc.4: no bar; Download, Share and Close float over the picture's corner,
  // shown only while the pointer is over the picture (or focus is on them).
  const overlay = () => b.evaluate(`(() => { const o = ${q('#lightbox-overlay')}, r = o.getBoundingClientRect(), i = ${q('#lightbox-img')}.getBoundingClientRect();
    return { opacity: Number(getComputedStyle(o).opacity), inside: r.right <= i.right + 1 && r.top >= i.top - 1 && r.left >= i.left - 1, near: i.right - r.right <= 12 && r.top - i.top <= 12,
      buttons: [...o.querySelectorAll('a, button')].filter((x) => !x.hidden).map((x) => x.getAttribute('aria-label') + '|' + (x.title || '')), bar: !!document.querySelector('.lightbox-bar, #lightbox-zoom-in, #lightbox-zoom-reset') }; })()`);
  await mouse(b, 'mouseMoved', 3, 3, { button: 'none' });
  await wait(300);
  const away = await overlay();
  const pic = await b.evaluate(`(() => { const r = ${q('#lightbox-img')}.getBoundingClientRect(); return { x: Math.round(r.left + r.width / 2), y: Math.round(r.top + r.height / 2) }; })()`);
  await mouse(b, 'mouseMoved', pic.x, pic.y, { button: 'none' });
  await wait(300);
  const over = await overlay();
  check('2. the lightbox has no top bar; its controls are hidden until the pointer is over the picture, then show in its top right corner',
    !away.bar && away.opacity === 0 && over.opacity === 1 && over.inside && over.near, JSON.stringify({ away, over }));
  check('2. the controls are Download, Share and Close, each named with a tooltip',
    JSON.stringify(over.buttons) === JSON.stringify(['Download|Download', 'Share|Share', 'Close viewer|Close']), JSON.stringify(over.buttons));
  // A share sheet that takes no pictures: the message's link is copied, said by a toast.
  await b.evaluate(`Object.defineProperty(navigator, 'share', { value: async () => {}, configurable: true }); Object.defineProperty(navigator, 'canShare', { value: () => false, configurable: true }); ${q('#lightbox-share')}.click()`);
  const shared = await settles(b, `!${q('#lightbox-toast')}.hidden && ${q('#lightbox-toast')}.textContent === 'Link copied' && (window.copied || '').includes('#m=')`);
  check('2. Share falls back to copying the link, with a toast', shared, await b.evaluate(`({ toast: ${q('#lightbox-toast')}.textContent, copied: window.copied })`));
  // The wheel still zooms (no visible zoom controls).
  await b.send('Input.dispatchMouseEvent', { type: 'mouseWheel', x: pic.x, y: pic.y, deltaX: 0, deltaY: -120 });
  check('2. the wheel still zooms the picture', await settles(b, `${q('#lightbox-stage')}.classList.contains('is-zoomed')`));
  // Keyboard: Tab reaches each control, and focus shows them.
  await mouse(b, 'mouseMoved', 3, 3, { button: 'none' });
  await b.evaluate(`${q('#lightbox-close')}.focus()`);
  const reached = [];
  // (Tab past the last control leaves the page in a headless browser, so
  // the round takes a stop more.)
  for (let i = 0; i < 4; i++) {
    await press(b, 'Tab');
    await wait(150);
    reached.push(await b.evaluate(`(document.activeElement.id || document.activeElement.tagName) + ':' + getComputedStyle(${q('#lightbox-overlay')}).opacity`));
  }
  const controls = reached.filter((r) => r.startsWith('lightbox-'));
  check('2. Tab reaches Download, Share and Close, and the controls show while focused', ['lightbox-download', 'lightbox-share', 'lightbox-close'].every((id) => controls.some((r) => r.startsWith(id + ':'))) && controls.every((r) => r.endsWith(':1')), JSON.stringify(reached));
  await press(b, 'Escape');
  await waitFor(b, 'lightbox closed', `!${q('#image-lightbox')}.open`);
  await waitFor(b, 'file card', `!!${post('the log')}?.querySelector('.attachment a[download]')`, 30000);
  const card = await b.evaluate(`(() => { const a = ${post('the log')}.querySelector('.attachment'), s = getComputedStyle(a); return { media: a.classList.contains('attachment-media'), border: s.borderTopWidth, name: a.textContent }; })()`);
  check('2. a non-image file keeps its card (border, name)', !card.media && card.border !== '0px' && card.name.includes('build-log.txt'), JSON.stringify(card));

  // ---- 5. Thread chips under the content, aligned with the body.
  for (const [label, root, content] of [['text', textRoot, '.post-text'], ['image', image, '.attachment'], ['GIF', gifRoot, '.inline-media-wrap'], ['file', fileRoot, '.attachment']]) {
    await waitFor(b, label + ' chip', `!!${q('#feed')}.querySelector('.thr[data-root="${root.seq}"]')`, 20000);
    const at = await b.evaluate(`(() => { const t = ${q('#feed')}.querySelector('.thr[data-root="${root.seq}"]'), row = t.closest('.post'), main = row.querySelector('.post-main'), c = [...row.querySelectorAll(${JSON.stringify(content)})].at(-1);
      const tr = t.getBoundingClientRect(), cr = c.getBoundingClientRect(), mr = main.getBoundingClientRect();
      return { under: Math.round(tr.top - cr.bottom), left: Math.round(tr.left - mr.left), full: Math.round(tr.width), main: Math.round(mr.width), display: getComputedStyle(t).display, clipped: t.scrollWidth > t.clientWidth + 1 }; })()`);
    // rc.3 (W22): as wide as what it says (at least 220 px, at most 520),
    // not stretched across the body under an image.
    check(`5. ${label}: the thread chip is under the content, at the body's left edge, sized to what it says`,
      at.under >= 0 && at.left === 0 && at.display === 'flex' && at.full >= Math.min(at.main, 220) - 1 && at.full <= Math.min(at.main, 520) + 1 && at.full < at.main - 40 && !at.clipped, JSON.stringify(at));
  }

  // ---- 4. Thread titles and embeds in the pane.
  await b.evaluate(`${q('#feed')}.querySelector('.thr[data-root="${gifRoot.seq}"]').click()`);
  await waitFor(b, 'GIF thread pane', `!${q('#thread-pane')}.hidden && ${q('#thread-list')}.querySelectorAll('.post').length === 1`);
  await waitFor(b, 'reply embed', `!!${q('#thread-list')}.querySelector('.post img.inline-media-preview')`);
  const gifPane = await b.evaluate(`({ title: ${q('#thread-title')}.textContent, thumb: !!${q('#thread-title')}.querySelector('img.title-thumb'), raw: ${q('#thread-pane')}.textContent.includes('https://x.test/reply.gif') })`);
  const previews = q('#chat-external-previews');
  check('W119. previews start on without a prompt', await b.evaluate(`${previews}.checked && !!document.querySelector('#feed img.inline-media-preview')`));
  await b.evaluate(`${previews}.click()`);
  await waitFor(b, 'links in place of external images', `!!document.querySelector('#thread-list a[href="https://x.test/reply.gif"]') && !!document.querySelector('#feed a[href="https://x.test/party.gif"]')`);
  check('W119. disabling previews preserves uploads and removes external thumbnails', await b.evaluate(`
    !document.querySelector('#thread-title img.title-thumb, #thread-pane img.inline-media-preview, #feed img.inline-media-preview') &&
    !!${media}?.querySelector('img.post-image') && localStorage.getItem('noise.chat.external-previews.v1') === 'off'`));
  const probeLinks = 'https://x.test/opt-out.png https://youtu.be/abcd1234XYZ';
  await send('theo', probeLinks);
  const linked = post('opt-out.png');
  await waitFor(b, 'new links while off', `${linked}?.querySelectorAll('a[href]').length === 2`);
  await b.evaluate(`${linked}.scrollIntoView({ block: 'center', behavior: 'instant' })`);
  await wait(250);
  const probes = () => A.net.previews.filter(({ url }) => /opt-out\.png|abcd1234XYZ/.test(url));
  check('W119. new external links cause no preview requests while disabled', !probes().length && await b.evaluate(`!${linked}.querySelector('img.inline-media-preview, .link-embed-card')`));
  await b.evaluate(`${previews}.click()`);
  await waitFor(b, 'automatic previews restored', `!!document.querySelector('#thread-title img.title-thumb') && !!document.querySelector('#thread-list img.inline-media-preview') && !!${linked}?.querySelector('.link-embed-card img')`);
  await b.evaluate(`${linked}.scrollIntoView({ block: 'center', behavior: 'instant' })`);
  await waitFor(b, 'both previews loaded', `[...${linked}.querySelectorAll('img.inline-media-preview, .link-embed-card img')].filter(i => i.naturalWidth).length === 2`);
  check('W119. automatic image and video previews send no referrer', new Set(probes().map(p => p.url)).size === 2 && probes().every(p => !p.referer));
  check('4. a GIF thread: the pane says "GIF" with a thumbnail; the GIF reply shows as an image, not a link', gifPane.title === 'GIF' && gifPane.thumb && !gifPane.raw, JSON.stringify(gifPane));
  await b.evaluate(`${q('#feed')}.querySelector('.thr[data-root="${linkRoot.seq}"]').click()`);
  await waitFor(b, 'link thread pane', `${q('#thread-title')}.textContent === 'Link to x.test'`).then(() => check('4. a link thread: "Link to x.test"', true), (e) => check('4. a link thread: "Link to x.test"', false, e.message));
  await b.evaluate(`${q('#head-threads')}.click()`);
  await waitFor(b, 'threads list', `${isOpen('threads-menu')} && document.querySelectorAll('#threads-menu .list-title').length >= 5`);
  const titles = await b.evaluate(`[...document.querySelectorAll('#threads-menu .list-title')].map((t) => t.textContent)`);
  check('4. the Threads list titles: GIF, Link to x.test, the file\'s name, the text, no raw links',
    titles.includes('GIF') && titles.includes('Link to x.test') && titles.some((t) => t.includes('plain words')) && !titles.some((t) => t.includes('https://')), JSON.stringify(titles));
  await press(b, 'Escape');
  await b.evaluate(`${q('#thread-close')}.click()`);

  // ---- 7. Context menus.
  const rowAt = await center(b, `${post('plain words with a thread')}.querySelector('.post-text')`);
  await rightClick(b, rowAt.x, rowAt.y);
  await waitFor(b, 'message menu at the pointer', isOpen('message-menu'));
  const mm = await b.evaluate(`({ items: ${menuItems('message-menu')}, left: parseFloat(${q('#message-menu')}.style.left), top: parseFloat(${q('#message-menu')}.style.top), focus: document.activeElement?.closest('#message-menu') != null })`);
  check('7. right-click on a message: its actions at the pointer (reaction, reply, thread, copy text, copy link), focus in the menu',
    ['Add reaction', 'Reply', 'Open thread', 'Copy text', 'Copy link'].every((x) => mm.items.includes(x)) && Math.abs(mm.left - rowAt.x) <= 1 && Math.abs(mm.top - rowAt.y) <= 1 && mm.focus, JSON.stringify({ mm, rowAt }));
  await b.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Copy link').click()`);
  const link = await b.evaluate('window.copied');
  check('7. Copy link gives this client\'s address for the message', link === `${h.origin}/client/#m=${ch.general}.${textRoot.seq}`, link);
  // The link followed from another channel.
  await b.evaluate(`${q('#channels')}.querySelector('button[data-id="${ch.clips}"]').click()`);
  await waitFor(b, 'in clips', `${q('#channels')}.querySelector('button[data-id="${ch.clips}"]').getAttribute('aria-current') === 'page'`);
  await b.evaluate(`location.hash = ${JSON.stringify(new URL(link).hash)}`);
  check('7. the copied link opens the message here (channel and message)', await settles(b, `${q('#channels')}.querySelector('button[data-id="${ch.general}"]').getAttribute('aria-current') === 'page' && !!${post('plain words with a thread')} && location.hash === ''`, 15000));
  // Image.
  const imgAt = await center(b, `${media}.querySelector('img.post-image')`);
  await rightClick(b, imgAt.x, imgAt.y);
  await waitFor(b, 'image menu', isOpen('context-menu'));
  const im = await b.evaluate(menuItems('context-menu'));
  check('7. right-click on an image: Open, Download, Copy image, Copy message link', JSON.stringify(im) === JSON.stringify(['Open', 'Download', 'Copy image', 'Copy message link']), JSON.stringify(im));
  await press(b, 'Escape');
  // Author.
  const whoAt = await center(b, `${post('plain words with a thread')}.querySelector('.post-who')`);
  await rightClick(b, whoAt.x, whoAt.y);
  await waitFor(b, 'person menu', isOpen('context-menu'));
  const pm = await b.evaluate(`({ items: ${menuItems('context-menu')}, label: ${q('#context-menu')}.getAttribute('aria-label') })`);
  // rc.4: the owner's moderation entries (roles, kick, ban) replace Manage member.
  // W210: Message, Profile and Mention together; the owner's actions under Moderate.
  check('7. right-click on an author: Message, Profile, Mention, then Moderate', pm.label === 'Rik' && JSON.stringify(pm.items) === JSON.stringify(['Message', 'Profile', 'Mention', 'Moderate']), JSON.stringify(pm));
  await b.evaluate(`[...${q('#context-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Moderate').click()`);
  await settles(b, `${q('#context-menu')}.getAttribute('aria-label') === 'Moderate Rik'`);
  const mod = await b.evaluate(menuItems('context-menu'));
  check('7. Moderate holds the owner\'s Roles, Kick and Ban', ['Roles…', 'Kick…', 'Ban…'].every((x) => mod.includes(x)), JSON.stringify(mod));
  await press(b, 'Escape');
  await rightClick(b, whoAt.x, whoAt.y);
  await waitFor(b, 'person menu again', `${isOpen('context-menu')} && ${q('#context-menu')}.getAttribute('aria-label') === 'Rik'`);
  await b.evaluate(`[...${q('#context-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Mention').click()`);
  check('7. Mention puts @Rik in the composer', await settles(b, `${q('#message')}.value === '@Rik ' && document.activeElement === ${q('#message')}`), await b.evaluate(`${q('#message')}.value`));
  await b.evaluate(`${q('#message')}.value = ''; ${q('#message')}.dispatchEvent(new Event('input', { bubbles: true }))`);
  // Member list by keyboard (Shift F10 on a focused row).
  await b.evaluate(`(() => { const r = [...document.querySelectorAll('#online-members .member')].find((m) => m.textContent.includes('Theo')); r.focus(); })()`);
  await press(b, 'F10', 8);
  await waitFor(b, 'member menu by keyboard', `${isOpen('context-menu')} && document.activeElement?.closest('#context-menu') != null`);
  // W210: Message leads the contact group, so it takes focus.
  check('7. Shift F10 on a member row opens their menu with focus on its first item, Message', await b.evaluate(`document.activeElement.textContent === 'Message' && ${q('#context-menu')}.getAttribute('aria-label') === 'Theo'`));
  await b.evaluate(`[...${q('#context-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Profile').click()`);
  check('7. Profile opens their card', await settles(b, `${isOpen('member-card')}`));
  await press(b, 'Escape');
  // Channel row: the notification menu with the channel's actions.
  await send('theo', 'something new in general');
  await b.evaluate(`${q('#channels')}.querySelector('button[data-id="${ch.clips}"]').click()`);
  await waitFor(b, 'general unread', `${q('#channels')}.querySelector('button[data-id="${ch.general}"]').classList.contains('has-unread')`, 20000);
  const chanAt = await center(b, `${q('#channels')}.querySelector('button[data-id="${ch.general}"]')`);
  await rightClick(b, chanAt.x, chanAt.y);
  await waitFor(b, 'channel menu', isOpen('notify-menu'));
  const cm = await b.evaluate(menuItems('notify-menu'));
  // W207: the usual actions first; mute durations, levels and Move one level
  // down; Edit channel leads to name, topic, icon and permissions.
  check('7. right-click on a channel: Mark as read, Mute, Notifications, Copy link, Edit channel, Move, Delete',
    JSON.stringify(cm) === JSON.stringify(['Mark as read', 'Mute', 'Notifications', 'Copy link', 'Edit channel…', 'Move', 'Delete channel']), JSON.stringify(cm));
  const inMenu = (id, text) => b.evaluate(`[...${q('#' + id)}.querySelectorAll('button')].find((x) => x.textContent === ${JSON.stringify(text)}).click()`);
  await inMenu('notify-menu', 'Notifications');
  const levels = await b.evaluate(menuItems('notify-menu'));
  check('7. the channel\'s notification levels, the default marked', JSON.stringify(levels) === JSON.stringify(['Back', 'All messages (default)', 'Only @mentions', 'Nothing']), JSON.stringify(levels));
  await inMenu('notify-menu', 'Back');
  await inMenu('notify-menu', 'Mute');
  const durations = await b.evaluate(menuItems('notify-menu'));
  check('7. the channel\'s mute durations', JSON.stringify(durations) === JSON.stringify(['Back', 'For 15 minutes', 'For 1 hour', 'For 8 hours', 'For 24 hours', 'Until I turn it back on']), JSON.stringify(durations));
  await inMenu('notify-menu', 'Back');
  await b.evaluate(`[...${q('#notify-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Mark as read').click()`);
  check('7. Mark as read clears the channel\'s unread', await settles(b, `!${q('#channels')}.querySelector('button[data-id="${ch.general}"]').classList.contains('has-unread')`, 10000));
  const channelMenu = async () => {
    const at = await center(b, `${q('#channels')}.querySelector('button[data-id="${ch.general}"]')`);
    await rightClick(b, at.x, at.y);
    await waitFor(b, 'channel menu', isOpen('notify-menu'));
  };
  await channelMenu();
  await inMenu('notify-menu', 'Move');
  await settles(b, isOpenJs('context-menu'));
  const moves = await b.evaluate(menuItems('context-menu'));
  check('7. Move holds Move to section, up and down', JSON.stringify(moves) === JSON.stringify(['Move to section', 'Move up', 'Move down']), JSON.stringify(moves));
  await press(b, 'Escape');
  await channelMenu();
  await inMenu('notify-menu', 'Edit channel…');
  await settles(b, `!!document.querySelector('dialog[open] textarea')`);
  const editor = await b.evaluate(`(() => { const d = [...document.querySelectorAll('dialog[open]')].at(-1); return d && { name: !!d.querySelector('input:not([type=file])'), topic: !!d.querySelector('textarea'), icon: !!d.querySelector('input[type=file]'), permissions: [...d.querySelectorAll('button')].some((x) => x.textContent === 'Permissions…') }; })()`);
  check('7. Edit channel has name, topic, icon and Permissions', editor && editor.name && editor.topic && editor.icon && editor.permissions, JSON.stringify(editor));
  await b.evaluate(`[...document.querySelectorAll('dialog[open] button')].find((x) => x.textContent === 'Cancel').click()`);
  await settles(b, `!document.querySelector('dialog[open]')`);
  await b.evaluate(`${q('#channels')}.querySelector('button[data-id="${ch.general}"]').click()`);
  await waitFor(b, 'back in general', `!!${post('plain words with a thread')} && !!${media}?.querySelector('img.post-image')`);
  // W199: a text field has the system's own menu (here: the browser's), and
  // Noise opens nothing over it. An older Windows app has no such menu, so it
  // gets Cut, Copy, Paste and Select all (as fit): its bridge stands for the
  // length of one right-click while `__olderApp` is set.
  const own = await b.evaluate(`(() => {
    const m = ${q('#message')}; m.value = 'hello there'; m.focus(); m.setSelectionRange(0, 5);
    const shown = m.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 40, clientY: 600 }));
    return { shown, open: ${isOpen('context-menu')} };
  })()`);
  check('7. right-click in the composer of a browser tab: the system\'s menu, none of Noise\'s', own.shown && !own.open, JSON.stringify(own));
  await b.evaluate(`window.addEventListener('contextmenu', () => { if (!window.__olderApp) return; window.__noiseDesktop = {}; setTimeout(() => delete window.__noiseDesktop); }, true)`);
  const olderApp = (on) => b.evaluate(`window.__olderApp = ${on}; void 0`);
  await olderApp(true);
  const field = await b.evaluate(`(() => {
    const m = ${q('#message')}; m.value = 'hello there'; m.focus(); m.setSelectionRange(0, 5);
    const shown = m.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 40, clientY: 600 }));
    const hints = [...document.querySelectorAll('#context-menu .menu-meta')].filter(k => k.checkVisibility()).length;
    return { shown, hints, open: ${isOpen('context-menu')}, items: ${menuItems('context-menu')}, label: ${q('#context-menu')}.getAttribute('aria-label') };
  })()`);
  check('7. right-click in the composer of an older Windows app: Cut, Copy, Paste, Select all, never the page menu', !field.shown && field.open && field.label === 'Edit' &&
    field.hints === 0 && JSON.stringify(field.items) === JSON.stringify(['CutCtrl X', 'CopyCtrl C', 'PasteCtrl V', 'Select allCtrl A']), JSON.stringify(field));
  await b.evaluate(`[...${q('#context-menu')}.querySelectorAll('button')].find((x) => x.dataset.key === 'copy').click()`);
  await settles(b, `window.copied === 'hello'`);
  const copiedSel = await b.evaluate(`({ copied: window.copied, active: document.activeElement === ${q('#message')}, sel: [${q('#message')}.selectionStart, ${q('#message')}.selectionEnd], value: ${q('#message')}.value })`);
  check('7. Copy copies the selection and leaves focus and the selection in the field', copiedSel.copied === 'hello' && copiedSel.active && copiedSel.sel[0] === 0 && copiedSel.sel[1] === 5 && copiedSel.value === 'hello there', JSON.stringify(copiedSel));
  await b.evaluate(`(() => { const m = ${q('#message')}; m.setSelectionRange(0, 6); m.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 40, clientY: 600 })); })()`);
  await waitFor(b, 'edit menu', isOpen('context-menu'));
  await b.evaluate(`[...${q('#context-menu')}.querySelectorAll('button')].find((x) => x.dataset.key === 'cut').click()`);
  check('7. Cut copies the selection and takes it out of the field', await settles(b, `window.copied === 'hello ' && ${q('#message')}.value === 'there'`), await b.evaluate(`[window.copied, ${q('#message')}.value]`));
  await b.evaluate(`${q('#message')}.value = 'hello there'`);
  await b.evaluate(`(() => { const m = ${q('#message')}; m.setSelectionRange(0, 0); m.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 40, clientY: 600 })); })()`);
  await waitFor(b, 'edit menu', isOpen('context-menu'));
  await b.evaluate(`[...${q('#context-menu')}.querySelectorAll('button')].find((x) => x.dataset.key === 'select-all').click()`);
  check('7. Select all selects the field\'s text', await settles(b, `${q('#message')}.selectionStart === 0 && ${q('#message')}.selectionEnd === 11`));
  await b.evaluate(`${q('#message')}.value = ''; ${q('#message')}.dispatchEvent(new Event('input', { bubbles: true }))`);
  await olderApp(false);
  const selected = await b.evaluate(`(() => {
    const text = ${post('plain words with a thread')}.querySelector('.post-text');
    const range = document.createRange(); range.selectNodeContents(text);
    getSelection().removeAllRanges(); getSelection().addRange(range);
    const shown = (text.firstChild.nodeType === 3 ? text : text.firstElementChild).dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 10, clientY: 10 }));
    return { shown, open: ${isOpen('context-menu')}, items: ${menuItems('context-menu')}, message: ${isOpen('message-menu')} };
  })()`);
  check('7. right-click on selected text: the app\'s Copy', !selected.shown && selected.open && !selected.message && JSON.stringify(selected.items) === JSON.stringify(['CopyCtrl C']), JSON.stringify(selected));
  await b.evaluate(`[...${q('#context-menu')}.querySelectorAll('button')].find((x) => x.dataset.key === 'copy').click()`);
  check('7. its Copy copies the selected text', await settles(b, `window.copied === 'plain words with a thread under them'`), await b.evaluate('window.copied'));
  await b.evaluate('getSelection().removeAllRanges()');
  // A long press on touch: the image's menu, not the lightbox.
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 1 });
  const touchAt = await center(b, `${media}.querySelector('img.post-image')`);
  await b.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: touchAt.x, y: touchAt.y }] });
  await wait(750);
  await b.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  await wait(700);
  const lp = await b.evaluate(`({ menu: ${isOpen('context-menu')}, items: ${menuItems('context-menu')}, lightbox: ${q('#image-lightbox')}.open })`);
  check('7. a long press opens the image\'s menu (and the tap does not open the lightbox)', lp.menu && lp.items[0] === 'Open' && !lp.lightbox, JSON.stringify(lp));
  await press(b, 'Escape');
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: false });

  // ---- 7b. rc.4: every surface's right-click opens an app menu or does
  // nothing; the browser's own menu never shows (a listener on the window,
  // last on the event's path, sees whether the page took it).
  await b.evaluate(`window.addEventListener('contextmenu', (e) => { window.__ctx = { prevented: e.defaultPrevented, target: e.target.id || e.target.className || e.target.tagName }; })`);
  const menus = `[...document.querySelectorAll('#context-menu, #message-menu, #notify-menu, #member-card')].filter((m) => m.matches(':popover-open')).map((m) => m.id + ':' + (m.getAttribute('aria-label') || ''))`;
  const shut = () => b.evaluate(`document.querySelectorAll('#context-menu:popover-open, #message-menu:popover-open, #notify-menu:popover-open, #member-card:popover-open').forEach((p) => p.hidePopover())`);
  const surfaces = [];
  const probe = async (name, js, expect = null) => {
    // A text field: the system's menu in a browser, Noise's in an older app.
    if (expect === 'context-menu:Edit') {
      await probe(name + ' (browser)', js, 'system');
      await olderApp(true);
      await probe(name + ' (older app)', js, 'context-menu:Edi');
      await olderApp(false);
      return;
    }
    try {
      await shut();
      await b.evaluate(`window.__ctx = null`);
      const at = await center(b, js);
      await rightClick(b, at.x, at.y);
      await settles(b, 'window.__ctx !== null', 2000);
      const got = await b.evaluate(`({ ctx: window.__ctx, menus: ${menus} })`);
      const ok = expect === 'system' ? got.ctx?.prevented === false && !got.menus.some((m) => m.startsWith('context-menu'))
        : got.ctx?.prevented === true && (!expect || got.menus.some((m) => m.startsWith(expect)));
      surfaces.push([name, ok, got]);
    } catch (e) { surfaces.push([name, false, e.message]); }
    await shut();
  };
  await b.evaluate(`${q('#channels')}.querySelector('button[data-id="${ch.general}"]').click()`);
  await waitFor(b, 'general', `!!${post('plain words with a thread')}`);
  await probe('message row', `${post('plain words with a thread')}.querySelector('.post-text')`, 'message-menu');
  await probe('image', `${media}.querySelector('img.post-image')`, 'context-menu');
  await probe('GIF', `${post('party.gif')}?.querySelector('img.inline-media-preview') ?? document.querySelector('#feed img.inline-media-preview')`, 'context-menu');
  await probe('link', `document.querySelector('#feed .post-text a[href]')`, 'context-menu:Link');
  await probe('composer', q('#message'), 'context-menu:Edit');
  await probe('channel row', `${q('#channels')}.querySelector('button[data-id="${ch.general}"]')`, 'notify-menu');
  await probe('sidebar background', q('#channels'), null);
  await probe('member row', `[...document.querySelectorAll('#online-members .member')].find((m) => m.textContent.includes('Theo'))`, 'context-menu:Theo');
  await probe('member list header', q('#people-heading'));
  await probe('channel header title', q('#channel-name'));
  await probe('channel topic', q('#channel-topic'));
  // The status line is opt-in. Exercise the visible target, not (0,0).
  const enableStatus = await b.evaluate("!document.querySelector('#statusline-on').checked");
  if (enableStatus) await b.evaluate("document.querySelector('#statusline-on').click()");
  await probe('statusline', q('#statusline'), 'context-menu');
  if (enableStatus) await b.evaluate("document.querySelector('#statusline-on').click()");
  await probe('server rail', q('.server-rail'));
  await probe('user bar', q('#user-name'));
  await probe('typing area (empty)', q('#typing-bar'));
  // A thread: its replies and its reply box.
  await b.evaluate(`${q('#feed')}.querySelector('.thr[data-root="${textRoot.seq}"]').click()`);
  await waitFor(b, 'thread', `!${q('#thread-pane')}.hidden && !!${q('#thread-list')}.querySelector('.post')`);
  await probe('thread reply', `${q('#thread-list')}.querySelector('.post .post-text') ?? ${q('#thread-list')}.querySelector('.post')`, 'message-menu');
  await probe('thread reply box', q('#thread-message'), 'context-menu:Edit');
  await probe('thread header', q('#thread-heading'));
  // A popover: the emoji picker's grid and its search field.
  await b.evaluate(`${q('#thread-emoji')}.click()`);
  await waitFor(b, 'emoji picker', `${q('#emoji-popover')}.matches(':popover-open')`);
  await probe('emoji picker grid', `${q('#emoji-popover')}.querySelector('.emoji-cell')`);
  await b.evaluate(`${q('#emoji-popover')}.matches(':popover-open') || ${q('#thread-emoji')}.click()`);
  await waitFor(b, 'emoji picker', `${q('#emoji-popover')}.matches(':popover-open')`);
  await probe('emoji picker search', `${q('#emoji-popover')}.querySelector('input')`, 'context-menu:Edit');
  await b.evaluate(`document.querySelectorAll('#emoji-popover:popover-open').forEach((p) => p.hidePopover()); ${q('#thread-close')}.click()`);
  // Search: its field and its results.
  await b.evaluate(`${q('#head-search')}.click()`);
  await waitFor(b, 'search', `!!${q('#search-input')} && ${q('#search-input')}.checkVisibility()`);
  await b.evaluate(`${q('#search-input')}.focus()`);
  await typeText(b, 'plain');
  await press(b, 'Enter');
  await settles(b, `!!${q('#search-results')}?.querySelector('[id^=search-r-]')`, 8000);
  await probe('search field', q('#search-input'), 'context-menu:Edit');
  if (await b.evaluate(`!!${q('#search-results')}?.querySelector('[id^=search-r-]')`)) await probe('search result', `${q('#search-results')}.querySelector('[id^=search-r-]')`);
  await press(b, 'Escape');
  await b.evaluate(`document.activeElement?.blur()`);
  // A dialog: the lightbox picture.
  await b.evaluate(`${media}.querySelector('img.post-image').click()`);
  await waitFor(b, 'lightbox', `${q('#image-lightbox')}.open`);
  await probe('lightbox picture', q('#lightbox-img'), 'context-menu');
  // The menu works over the modal dialog: focus enters it, its items take
  // real clicks, and Share leaves the lightbox open.
  {
    await b.evaluate(`window.copied = null; ${q('#lightbox-toast')}.hidden = true; Object.defineProperty(navigator, 'share', { value: async () => {}, configurable: true }); Object.defineProperty(navigator, 'canShare', { value: () => false, configurable: true })`);
    const at = await center(b, q('#lightbox-img'));
    await rightClick(b, at.x, at.y);
    await settles(b, isOpenJs('context-menu'), 2000);
    const o = await b.evaluate(`({ open: ${isOpen('context-menu')}, focused: ${q('#context-menu')}.contains(document.activeElement), inDialog: ${q('#context-menu')}.parentElement === ${q('#image-lightbox')} })`);
    const share = await center(b, `${q('#context-menu')}.querySelector('button[data-key="share"]')`);
    await mouse(b, 'mousePressed', share.x, share.y);
    await mouse(b, 'mouseReleased', share.x, share.y);
    const shared = await settles(b, `!${q('#lightbox-toast')}.hidden && (window.copied || '').includes('#m=')`, 3000);
    const after = await b.evaluate(`({ lightbox: ${q('#image-lightbox')}.open, menu: ${isOpen('context-menu')}, home: ${q('#context-menu')}.parentElement === document.body })`);
    check('7. the menu over the lightbox takes focus and clicks; Share runs and the lightbox stays open', o.open && o.focused && o.inDialog && shared && after.lightbox && !after.menu, JSON.stringify({ o, shared, after }));
    await settles(b, `${q('#context-menu')}.parentElement === document.body`, 2000);
    check('7. and the menu goes back to the page when it closes', await b.evaluate(`${q('#context-menu')}.parentElement === document.body`));
  }
  await b.evaluate(`${q('#image-lightbox')}.close()`);
  // Settings: its nav, its page and a field.
  await b.evaluate(`${q('#open-settings')}.click()`);
  await waitFor(b, 'settings', `${q('#settings-editor')}.open`);
  await b.evaluate(`${q('.settings-pages [data-page=profile]')}.click()`);
  await waitFor(b, 'connection page', `!${q('[data-settings=profile]')}.hidden`);
  await probe('settings nav', q('.settings-pages [data-page=media]'));
  await probe('settings page', q('#set-t-profile'));
  await b.evaluate(`${q('#account-advanced')}.open = true`);
  await probe('settings field', q('#connection-alias'), 'context-menu:Edit');
  {
    // Over the settings dialog: Copy takes the selection; Paste of nothing keeps it.
    await b.evaluate(`(() => { window.copied = null; const f = ${q('#connection-alias')}; f.focus(); f.value = 'keep this'; f.dispatchEvent(new Event('input', { bubbles: true })); f.setSelectionRange(0, 4); })()`);
    // (A real right-click would collapse the selection: the event is sent as the browser would, the menu's items take real clicks.)
    await olderApp(true);
    const openEdit = () => b.evaluate(`(() => { const f = ${q('#connection-alias')}, r = f.getBoundingClientRect(); f.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: r.left + 20, clientY: r.top + r.height / 2 })); })()`);
    await openEdit();
    await settles(b, isOpenJs('context-menu'), 2000);
    const focused = await b.evaluate(`${q('#context-menu')}.contains(document.activeElement)`);
    const click = async (key) => { const c = await center(b, `${q('#context-menu')}.querySelector('button[data-key="${key}"]')`); await mouse(b, 'mousePressed', c.x, c.y); await mouse(b, 'mouseReleased', c.x, c.y); };
    await click('copy');
    const copied = await settles(b, `window.copied === 'keep'`, 3000);
    check('7. the Edit menu over Settings takes focus and a real click on Copy copies the selection', focused && copied, JSON.stringify({ focused, copied: await b.evaluate('window.copied') }));
    // Paste with an empty clipboard keeps the selected text.
    await b.evaluate(`(() => { navigator.clipboard.readText = async () => ''; const f = ${q('#connection-alias')}; f.focus(); f.setSelectionRange(0, 4); })()`);
    await openEdit();
    await settles(b, isOpenJs('context-menu'), 2000);
    await click('paste');
    await wait(300);
    check('7. Paste with nothing on the clipboard leaves the selection and the text alone', await b.evaluate(`${q('#connection-alias')}.value === 'keep this'`), await b.evaluate(`${q('#connection-alias')}.value`));
    await b.evaluate(`${q('#context-menu')}.matches(':popover-open') && ${q('#context-menu')}.hidePopover()`);
    await olderApp(false);
  }
  await b.evaluate(`${q('#settings-close')}.click()`);
  await waitFor(b, 'settings closed', `!${q('#settings-editor')}.open`);
  // A voice room's stage (no call).
  await b.evaluate(`location.hash = '#c=${ch.squad}'`);
  await waitFor(b, 'in the room', `${q('#channels')}.querySelector('button[data-id="${ch.squad}"]').getAttribute('aria-current') === 'page'`);
  await probe('voice stage', q('#room-media'));
  await b.evaluate(`${q('#channels')}.querySelector('button[data-id="${ch.general}"]').click()`);
  await waitFor(b, 'back in general', `!!${post('plain words with a thread')}`);
  const missed = surfaces.filter(([, ok]) => !ok);
  check('7b. right-click on every surface (' + surfaces.length + ') opens an app menu or nothing; only a text field has the system\'s', surfaces.length >= 25 && !missed.length, JSON.stringify(missed));

  // ---- 8. Voice commands outside a call say why.
  await b.evaluate(`${q('#message')}.focus()`);
  await typeText(b, '/');
  await waitFor(b, 'slash list', `!${q('#slash-pop')}.hidden`);
  const slash = await b.evaluate(`Object.fromEntries(['stream', 'leave', 'mute', 'deafen', 'sound', 'watch', 'join', 'stats'].map((n) => { const o = document.getElementById('slash-opt-' + n); return [n, o ? [o.getAttribute('aria-disabled'), o.querySelector('.slash-desc').textContent] : null]; }))`);
  const off = (n, why) => slash[n]?.[0] === 'true' && slash[n][1].includes(why);
  // W222: /stream uses the last voice room (Squad up, opened above) without joining.
  check('8. outside a call: /mute, /deafen, /sound need a voice room, /leave says you are not in one, /watch that no one is live; /stream and /join work',
    slash.stream?.[0] !== 'true' && off('mute', 'Join a voice room first') && off('deafen', 'Join a voice room first') && off('sound', 'Join a voice room') &&
    off('leave', 'You are not in a call') && off('watch', 'No one is live') && slash.join?.[0] !== 'true' && slash.stats?.[0] === 'true', JSON.stringify(slash));
  await press(b, 'Escape');
  await b.evaluate(`${q('#message')}.value = ''; ${q('#message')}.dispatchEvent(new Event('input', { bubbles: true }))`);

  // In a call, from #general (fake devices; no real audio): the voice
  // commands act on the call.
  const slashRun = async (text) => {
    await b.evaluate(`(() => { const m = ${q('#message')}; m.focus(); m.value = ${JSON.stringify(text)}; m.dispatchEvent(new Event('input', { bubbles: true })); ${q('#compose-form')}.requestSubmit(); })()`);
  };
  const said = () => b.evaluate(`${q('#channel-description')}.textContent`);
  const inGeneral = `${q('#channels')}.querySelector('button[data-id="${ch.general}"]').getAttribute('aria-current') === 'page'`;
  const connected = "document.querySelector('#voice-dock')?.textContent.includes('Voice connected')";
  await slashRun('/join Squad up');
  await waitFor(b, 'join choice', "!!document.querySelector('.join-prompt [data-action=confirm-voice]')");
  await b.evaluate("document.querySelector('.join-prompt [data-action=confirm-voice]').click()");
  const joined = await settles(b, connected, 30000);
  check('8. /join from a text channel joins the room', joined, await said());
  if (joined) {
    await b.evaluate(`${q('#channels')}.querySelector('button[data-id="${ch.general}"]').click()`);
    await waitFor(b, 'back in general', inGeneral);
    await b.evaluate(`${q('#message')}.focus()`);
    await typeText(b, '/');
    await waitFor(b, 'slash list', `!${q('#slash-pop')}.hidden`);
    const live = await b.evaluate(`['mute', 'deafen', 'leave', 'stats'].map((n) => document.getElementById('slash-opt-' + n)?.getAttribute('aria-disabled'))`);
    await press(b, 'Escape');
    check('8. in a call, from a text channel: /mute, /deafen, /leave and /stats are offered', live.every((x) => x !== 'true'), JSON.stringify(live));
    const steps = [];
    for (const cmd of ['/mute', '/mute', '/deafen', '/mute', '/deafen', '/deafen']) {
      await slashRun(cmd);
      await wait(300);
      steps.push([cmd, await said()]);
    }
    // W206: /mute while deafened clears deafen and unmutes, so the next
    // /deafen deafens again.
    check('8. /mute and /deafen act on the call from #general (and /mute while deafened brings back sound and mic)',
      JSON.stringify(steps.map((s) => s[1])) === JSON.stringify(['Mic muted.', 'Mic on.', 'Deafened.', 'Mic on.', 'Deafened.', 'Undeafened.']) && await b.evaluate(inGeneral), JSON.stringify(steps));
    await slashRun('/stats');
    check('8. /stats opens the connection details', await settles(b, "!!document.querySelector('.connection-pop')?.matches(':popover-open, [open]') || !!document.querySelector('.connection-pop:not([hidden])')", 5000), await said());
    await press(b, 'Escape');
    await slashRun('/leave');
    check('8. /leave ends the call from #general', await settles(b, `!(${connected}) && ${inGeneral}`, 15000), await said());
  }
  await b.evaluate(`${q('#message')}.value = ''; ${q('#message')}.dispatchEvent(new Event('input', { bubbles: true }))`);

  // ---- 6. The emoji picker: fixed size, search inside, full set, tones.
  await b.evaluate(`${q('#emoji-btn')}.click()`);
  await waitFor(b, 'emoji picker', `${isOpen('emoji-popover')} && document.querySelectorAll('#emoji-popover .emoji-cell').length > 1500`, 15000);
  const box = (js = '#emoji-popover') => b.evaluate(`(() => { const r = ${q(js)}.getBoundingClientRect(); return [Math.round(r.left), Math.round(r.top), Math.round(r.width), Math.round(r.height)]; })()`);
  const before = await box();
  // A cell's emoji is its token; its glyph is drawn once it comes near the
  // view (rc.3 PERF-02).
  const set = await b.evaluate(`(() => { const cells = [...document.querySelectorAll('#emoji-popover .emoji-cell')]; const names = new Set(cells.map((c) => c.title));
    return { count: cells.length, groups: document.querySelectorAll('#emoji-popover .emoji-group').length, newest: names.has('face with bags under eyes'), flag: cells.some((c) => (c.token || c.textContent) === '🇳🇱'), family: cells.some((c) => (c.token || c.textContent) === '🧑‍🧑‍🧒') }; })()`);
  check('6. the full emoji set (Unicode 16+ included) in groups', set.count > 1800 && set.groups >= 9 && set.newest && set.flag && set.family, JSON.stringify(set));
  await typeText(b, 'thumbs');
  await waitFor(b, 'results', `[...document.querySelectorAll('#emoji-popover .emoji-cell')].some((c) => c.textContent.startsWith('👍'))`);
  const after = await box();
  check('6. searching keeps the picker\'s size and place', JSON.stringify(before) === JSON.stringify(after), JSON.stringify({ before, after }));
  await b.evaluate(`${q('#emoji-popover .emoji-tone')}.click()`);
  check('6. the skin tone applies to the results', await settles(b, `[...document.querySelectorAll('#emoji-popover .emoji-cell')].some((c) => c.textContent === '👍🏻')`));
  await b.evaluate(`localStorage.removeItem('noise.emojiTone.v1')`);
  await press(b, 'Escape');

  // ---- 1. Pickers at every size: inside the visible view, the page unscrolled.
  for (const [w, hgt, mobile] of [[1440, 900, false], [1024, 560, false], [390, 844, true]]) {
    await size(b, w, hgt, mobile);
    await wait(400);
    for (const [btn, pop] of [['#gif-btn', 'gif-popover'], ['#emoji-btn', 'emoji-popover']]) {
      if (!await b.evaluate(`!!${q(btn)}?.checkVisibility()`)) { check(`1. ${w}×${hgt}: ${btn} is shown`, false); continue; }
      await b.evaluate(`${q(btn)}.click()`);
      await waitFor(b, pop, isOpen(pop));
      await wait(1200);
      const fit = await b.evaluate(`(() => { const r = ${q('#' + pop)}.getBoundingClientRect(), v = visualViewport;
        return { inside: r.top >= v.offsetTop - 0.5 && r.left >= v.offsetLeft - 0.5 && r.bottom <= v.offsetTop + v.height + 0.5 && r.right <= v.offsetLeft + v.width + 0.5,
          scrolled: scrollY + document.scrollingElement.scrollTop + document.body.scrollTop, r: [r.left, r.top, r.right, r.bottom].map(Math.round), v: [v.width, v.height] }; })()`);
      check(`1. ${w}×${hgt}: ${pop} stays inside the visible view and the page does not scroll`, fit.inside && fit.scrolled === 0, JSON.stringify(fit));
      await press(b, 'Escape');
      await waitFor(b, pop + ' closed', '!' + isOpen(pop));
    }
  }
  await size(b, 1440, 900);
  await wait(400);

  // ---- 9. Resizable thread pane.
  await b.evaluate(`${q('#feed')}.querySelector('.thr[data-root="${textRoot.seq}"]').click()`);
  await waitFor(b, 'pane', `!${q('#thread-pane')}.hidden && ${q('#split-thread')}.checkVisibility()`);
  const widths = () => b.evaluate(`({ pane: Math.round(${q('#thread-pane')}.getBoundingClientRect().width), feed: Math.round(${q('#feed')}.getBoundingClientRect().width) })`);
  const w0 = await widths();
  const grip = await center(b, q('#split-thread'));
  await mouse(b, 'mouseMoved', grip.x, grip.y, { button: 'none' });
  await mouse(b, 'mousePressed', grip.x, grip.y);
  await mouse(b, 'mouseMoved', grip.x - 120, grip.y, { buttons: 1 });
  await mouse(b, 'mouseReleased', grip.x - 120, grip.y);
  const w1 = await widths();
  check('9. dragging the thread pane\'s edge widens it and the feed reflows', Math.abs(w1.pane - w0.pane - 120) <= 2 && w1.feed < w0.feed, JSON.stringify({ w0, w1 }));
  await b.evaluate(`${q('#split-thread')}.focus()`);
  await press(b, 'ArrowLeft');
  const w2 = await widths();
  const aria = await b.evaluate(`[${q('#split-thread')}.getAttribute('aria-valuenow'), ${q('#split-thread')}.getAttribute('role')]`);
  check('9. ArrowLeft on the focused handle widens it by a step; the handle is a separator with its value', w2.pane === w1.pane + 16 && aria[1] === 'separator' && Number(aria[0]) === w2.pane, JSON.stringify({ w1, w2, aria }));
  await b.navigate(h.signInUrl('jamie'));
  await waitFor(b, 'signed in again', "!document.querySelector('#panes').hidden && !!document.querySelector('#channels button[data-id]')", 30000);
  await b.evaluate(`${q('#channels')}.querySelector('button[data-id="${ch.general}"]').click()`);
  await waitFor(b, 'chip', `!!${q('#feed')}.querySelector('.thr[data-root="${textRoot.seq}"]')`);
  await b.evaluate(`${q('#feed')}.querySelector('.thr[data-root="${textRoot.seq}"]').click()`);
  await waitFor(b, 'pane again', `!${q('#thread-pane')}.hidden`);
  const w3 = await widths();
  check('9. the width is kept on this device across a reload', w3.pane === w2.pane, JSON.stringify({ w2, w3 }));
  const grip2 = await center(b, q('#split-thread'));
  await mouse(b, 'mousePressed', grip2.x, grip2.y, { clickCount: 1 });
  await mouse(b, 'mouseReleased', grip2.x, grip2.y, { clickCount: 1 });
  await mouse(b, 'mousePressed', grip2.x, grip2.y, { clickCount: 2 });
  await mouse(b, 'mouseReleased', grip2.x, grip2.y, { clickCount: 2 });
  const w4 = await widths();
  check('9. a double-click resets it', w4.pane === w0.pane, JSON.stringify({ w0, w4 }));
  await b.evaluate(`${q('#thread-close')}.click()`);
  // A voice room's chat, opened beside its stage (no call joined).
  await b.evaluate(`location.hash = '#c=${ch.squad}'`);
  await waitFor(b, 'in the room', `${q('#channels')}.querySelector('button[data-id="${ch.squad}"]').getAttribute('aria-current') === 'page'`);
  if (await b.evaluate(`${q('#chat-panel')}.hidden || !${q('#split-chat')}.checkVisibility()`)) await b.evaluate(`${q('#voice-chat-toggle')}.click()`);
  const panelOk = await settles(b, `${q('#split-chat')}.checkVisibility()`);
  if (!panelOk) check('9. the room chat\'s handle shows', false, await b.evaluate(`({ panel: ${q('#chat-panel')}.hidden, cls: ${q('#chat-panel')}.parentElement.className })`));
  else {
    const pw = () => b.evaluate(`Math.round(${q('#chat-panel')}.getBoundingClientRect().width)`);
    const p0 = await pw();
    // Opening the chat puts focus in its composer once the feed is drawn.
    await settles(b, `document.activeElement === ${q('#message')}`, 3000);
    await b.evaluate(`${q('#split-chat')}.focus()`);
    await press(b, 'ArrowLeft');
    await press(b, 'ArrowLeft');
    const p1 = await pw();
    await press(b, 'ArrowRight');
    const p2 = await pw();
    check('9. the room chat panel resizes from its handle (arrow keys both ways)', p1 === p0 + 32 && p2 === p0 + 16, JSON.stringify({ p0, p1, p2 }) + JSON.stringify(await b.evaluate(`({ max: ${q('#split-chat')}.getAttribute('aria-valuemax'), now: ${q('#split-chat')}.getAttribute('aria-valuenow'), v: document.documentElement.style.getPropertyValue('--chat-panel-w'), flex: getComputedStyle(${q('#chat-panel')}).flex, w: getComputedStyle(${q('#chat-panel')}).width, maxw: getComputedStyle(${q('#chat-panel')}).maxWidth, parent: ${q('#chat-panel')}.parentElement.className + ' ' + Math.round(${q('#chat-panel')}.parentElement.getBoundingClientRect().width), active: document.activeElement.id })`)));
    await b.evaluate(`${q('#split-chat')}.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }))`);
    check('9. a double-click resets the room chat', await settles(b, `Math.round(${q('#chat-panel')}.getBoundingClientRect().width) === ${p0}`));
    // Owner feedback rc.4: an open picker follows its button when the room
    // chat is resized (and when the members pane comes and goes).
    // Followed means: where a fresh open would put it.
    const lefts = () => b.evaluate(`({ pop: Math.round(${q('#gif-popover')}.getBoundingClientRect().left), btn: Math.round(${q('#gif-btn')}.getBoundingClientRect().left), open: ${q('#gif-popover')}.matches(':popover-open') })`);
    const fresh = async () => {
      await b.evaluate(`${q('#gif-popover')}.hidePopover()`);
      await b.evaluate(`${q('#gif-btn')}.click()`);
      await waitFor(b, 'GIF picker again', `${q('#gif-popover')}.matches(':popover-open')`);
      await wait(100);
      return (await lefts()).pop;
    };
    await b.evaluate(`${q('#gif-btn')}.click()`);
    await waitFor(b, 'GIF picker', `${q('#gif-popover')}.matches(':popover-open')`);
    const g0 = await lefts();
    await b.evaluate(`${q('#split-chat')}.focus()`);
    for (let i = 0; i < 16; i++) await press(b, 'ArrowLeft');
    await wait(200);
    const g1 = await lefts();
    g1.fresh = await fresh();
    check('9. the open GIF picker moves with its button as the room chat widens', g1.open && g1.btn < g0.btn - 100 && g1.pop < g0.pop - 50 && Math.abs(g1.pop - g1.fresh) <= 1, JSON.stringify({ g0, g1 }));
    await b.evaluate(`${q('#people-toggle')}.click()`);
    await wait(250);
    const g2 = await lefts();
    g2.fresh = await fresh();
    await b.evaluate(`${q('#people-toggle')}.click()`);
    await wait(250);
    const g3 = await lefts();
    g3.fresh = await fresh();
    check('9. and as the members pane hides and shows again', g2.open && g3.open && Math.abs(g2.pop - g2.fresh) <= 1 && Math.abs(g3.pop - g3.fresh) <= 1, JSON.stringify({ g2, g3 }));
    await b.evaluate(`${q('#gif-popover')}.hidePopover(); ${q('#split-chat')}.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }))`);
  }

  // ---- 3. A real failure: an error with Retry, and Retry loads it.
  const B = await open(h, 'fb-chat-b', (net) => { net.mode = 'fail'; });
  browsers.push(B.b);
  await B.b.evaluate(`${q('#channels')}.querySelector('button[data-id="${ch.general}"]').click()`);
  // Fetched once on screen.
  await waitFor(B.b, 'image row', `!!${media}`, 30000);
  await B.b.evaluate(`${media}.scrollIntoView({ block: 'center' })`);
  // (Kept on screen: the feed may settle at its end as it loads.)
  await waitFor(B.b, 'failed', `(${media}?.scrollIntoView({ block: 'center' }), !!${media}?.querySelector('.attachment-retry'))`, 30000).catch(async (e) => { console.log(await B.b.evaluate(`(${post("here's the frame-time graph")})?.outerHTML?.slice(0, 1500) ?? 'no row'`), JSON.stringify([...B.net.chunks])); throw e; });
  const failed = await B.b.evaluate(`({ text: ${media}.textContent, failed: ${media}.classList.contains('is-failed'), img: !!${media}.querySelector('img.post-image') })`);
  check('3. a failed download says so, with Retry', failed.failed && failed.text.includes('Couldn’t load') && !failed.img, JSON.stringify(failed));
  B.net.mode = 'pass';
  await B.b.evaluate(`${media}.querySelector('.attachment-retry').click()`);
  check('3. Retry loads the image', await settles(B.b, `!!${media}?.querySelector('img.post-image')`, 20000));

  for (const x of browsers) check('no page errors (' + browsers.indexOf(x) + ')', x.pageErrors.length === 0, JSON.stringify(x.pageErrors));
} finally {
  for (const x of browsers) await x.close().catch(() => {});
  await h.close();
}

const failedChecks = results.filter(([, ok]) => !ok);
console.log(`\n${results.length - failedChecks.length}/${results.length} checks passed`);
if (failedChecks.length) process.exit(1);
