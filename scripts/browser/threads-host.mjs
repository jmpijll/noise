// Threads and pins (UX work package 6) on the WP6 host itself, headless,
// without the fixture: dev-ui forwards every request to the host unchanged.
// scripts/browser/threads.mjs checks the client in depth on the fixture; this
// checks the same client end to end on the host that now stores threads and
// pins: the features in whoami, replies with thread_root_seq (the API's and
// the client's), the thread row and its unread dot, the pane, mark_thread_read
// kept across a reload, a live reply into the open pane, pinning from More
// (the host's "pinned a message" row), the Pinned list and Unpin, and a root
// deleted under its open pane (the cascade). It also counts the WP6 requests
// the page sends and checks that the host answered each one with ok.
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/threads-host.mjs [--binary path]
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, wait } from './util.mjs';

const binaryArg = process.argv.indexOf('--binary');
const binary = binaryArg > 0 ? process.argv[binaryArg + 1] : undefined;

const { until, waitFor } = poller(50);
const settles = (b, js, ms = 5000) => waitFor(b, 'settle', js, ms).then(() => true, () => false);
const KEYS = { Enter: [13, 'Enter', '\r'], Escape: [27, 'Escape'], ArrowDown: [40, 'ArrowDown'], ArrowRight: [39, 'ArrowRight'] };
async function press(b, key) {
  const [vk, code, text] = KEYS[key];
  await b.send('Input.dispatchKeyEvent', { type: text ? 'keyDown' : 'rawKeyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, ...(text ? { text, unmodifiedText: text } : {}) });
  await b.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
}
const typeText = (b, text) => b.send('Input.insertText', { text });
const focus = (b, js) => b.evaluate(`(() => { const el = ${js}; if (!el) throw Error('nothing to focus'); el.focus(); if (document.activeElement !== el) throw Error('not focusable'); })()`);
const tool = (b, row, sel) => b.evaluate(`(() => { const r = ${row}; r.focus(); const el = r.querySelector(${JSON.stringify(sel)}); el.focus(); if (document.activeElement !== el) throw Error('not focusable'); })()`);
const post = (text, where = '#feed') => `[...document.querySelectorAll(${JSON.stringify(where + ' .post')})].find((p) => p.textContent.includes(${JSON.stringify(text)}))`;
const thr = (seq) => `${q('#feed')}.querySelector('.thr[data-root="${seq}"]')`;
const paneOpen = `!${q('#thread-pane')}.hidden`;
const listOpen = (id) => `${q('#' + id)}.matches(':popover-open')`;
const results = [];
const check = (name, ok, detail = '') => { results.push([name, !!ok]); console.log((ok ? 'ok   ' : 'FAIL ') + name + (ok ? '' : ' ' + detail)); };
const WP6_OPS = ['pin_message', 'list_pins', 'mark_thread_read', 'thread_state', 'message_context'];

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, binary, log: () => {} });
const general = h.channels.general;
let n = 0;
const reply = (who, rootSeq, body) => h.api(who, 'history', { op: 'send_message', channel_id: general, client_message_id: 'threads-host-' + n++, body, upload_ids: [], thread_root_seq: rootSeq });
const feedRows = async () => (await h.api('jamie', 'history', { op: 'sync', channel_id: general, limit: 100 })).messages;
let b;
try {
  const who = await h.api('jamie', 'account', { op: 'whoami' });
  check('whoami advertises threads and pins (the host, no fixture)', who.features?.includes('threads') && who.features?.includes('pins'), JSON.stringify(who.features));
  const root = (await feedRows()).find((m) => m.body?.startsWith('config that fixed my stutter'));

  b = await launchBrowser({ label: 'threads-host', disableGpu: true });
  await b.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  await b.send('Emulation.setFocusEmulationEnabled', { enabled: true });
  await b.send('Network.enable');
  // Every API request the page sends, with the host's answer.
  const sent = new Map();
  b.ws.addEventListener('message', (event) => {
    try {
      const msg = JSON.parse(typeof event.data === 'string' ? event.data : Buffer.from(event.data).toString('utf8'));
      if (msg.method === 'Network.requestWillBeSent' && msg.params?.request?.url?.includes('/api/v1/request')) {
        const body = JSON.parse(msg.params.request.postData || 'null');
        if (body?.request?.command) sent.set(msg.params.requestId, { command: body.request.command, ok: null });
      } else if (msg.method === 'Network.loadingFinished' && sent.has(msg.params.requestId)) {
        const id = msg.params.requestId;
        b.send('Network.getResponseBody', { requestId: id }).then(({ body }) => { sent.get(id).ok = JSON.parse(body).ok; }, () => {});
      }
    } catch {}
  });
  await b.navigate(h.signInUrl('jamie'));
  await waitFor(b, 'signed in', "!document.querySelector('#panes').hidden && !!document.querySelector('#channels button[data-id]')", 30000);
  await b.evaluate(`${q('#channels')}.querySelector('button[data-id="${general}"]').click()`);
  await waitFor(b, 'feed', `!!${post('config that fixed my stutter')}`);
  const head = await b.evaluate(`({ threads: ${q('#head-threads')}.getAttribute('aria-disabled'), pins: ${q('#head-pins')}.getAttribute('aria-disabled'), title: ${q('#head-threads')}.title })`);
  check('header Threads and Pinned are live', head.threads === null && head.pins === null && head.title === 'Threads', JSON.stringify(head));

  // 1. Replies from others (the API, thread_root_seq): the row and its dot.
  const theo = await reply('theo', root.seq, 'worked for me too');
  await reply('mara', root.seq, 'adding this to the FAQ');
  check('the host keeps thread_root_seq on a reply', theo.message.thread_root_seq === root.seq, JSON.stringify(theo.message));
  await waitFor(b, 'thread row', `!!${thr(root.seq)} && ${thr(root.seq)}.querySelector('.thr-count').textContent === '2 replies'`);
  const row = await b.evaluate(`({ dot: !${thr(root.seq)}.querySelector('.thr-u').hidden, meta: ${thr(root.seq)}.querySelector('.thr-meta').textContent,
    feed: !!${post('adding this to the FAQ')}, unread: ${q('#channels')}.querySelector('button[data-id="${general}"]').classList.contains('has-unread') })`);
  check('thread row: "2 replies", Mara last, unread dot; replies stay out of the feed and the channel stays read', row.dot && row.meta.startsWith('Mara') && !row.feed && !row.unread, JSON.stringify(row));

  // 2. Opening reads it on the host (mark_thread_read).
  await b.evaluate(`${thr(root.seq)}.click()`);
  await waitFor(b, 'pane', paneOpen + ` && ${q('#thread-list')}.querySelectorAll('.post').length === 2`);
  const lines = await b.evaluate(`[...document.querySelectorAll('#thread-list .post')].map((l) => [l.querySelector('.post-who').textContent, l.querySelector('.post-text').textContent])`);
  check('pane: Theo, Mara', JSON.stringify(lines) === JSON.stringify([['Theo', 'worked for me too'], ['Mara', 'adding this to the FAQ']]), JSON.stringify(lines));
  await until('thread read on the host', async () => {
    const s = await h.api('jamie', 'history', { op: 'thread_state', channel_id: general, root_seq: root.seq });
    return s.unread === 0 && s.last_read_seq === s.latest_seq;
  });
  check('the host holds the thread read (thread_state: unread 0, last_read_seq = latest_seq)', true);
  check('the unread dot goes', await settles(b, `${thr(root.seq)}.querySelector('.thr-u').hidden`));

  // 3. A reply from the pane, then one arriving live.
  await focus(b, q('#thread-message'));
  await typeText(b, 'thanks, works here too');
  await press(b, 'Enter');
  await waitFor(b, 'own reply', `${post('works here too', '#thread-list')} && !${post('works here too', '#thread-list')}.classList.contains('is-pending')`);
  const own = (await feedRows()).find((m) => m.body === 'thanks, works here too');
  check('the client\'s reply is stored as a reply (thread_root_seq), counted, out of the feed', own?.thread_root_seq === root.seq &&
    await settles(b, `${thr(root.seq)}.querySelector('.thr-count').textContent === '3 replies' && !${post('works here too')}`), JSON.stringify(own));
  await reply('theo', root.seq, 'same on the laptop');
  check('a reply arrives live in the open pane', await settles(b, `!!${post('same on the laptop', '#thread-list')}`, 10000));
  await press(b, 'Escape');
  await waitFor(b, 'pane closed', '!' + paneOpen);

  // 4. Pin from More: the host's "pinned a message" row and list_pins.
  await tool(b, post('config that fixed my stutter'), '.hovbar [aria-haspopup="menu"]');
  await press(b, 'Enter');
  await waitFor(b, 'menu', `${q('#message-menu')}.matches(':popover-open')`);
  const menu = await b.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].map((x) => x.textContent)`);
  check('More: Open thread, Pin message, "Delete message and 4 replies"', menu.includes('Open thread') && menu.includes('Pin message') && menu.includes('Delete message and 4 replies'), JSON.stringify(menu));
  await b.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Pin message').click()`);
  await waitFor(b, 'pin row', `[...document.querySelectorAll('#feed .ev-pin')].some((r) => r.textContent.includes('Jamie pinned a message'))`);
  const pins = await h.api('jamie', 'history', { op: 'list_pins', channel_id: general });
  const pinRow = (await feedRows()).find((m) => m.kind === 'pin');
  check('the host stores the pin and posts its row (kind "pin", event names the message)', pins.pins.length === 1 && pins.pins[0].message_id === root.message_id &&
    pinRow?.event?.message_id === root.message_id && pinRow.event.seq === root.seq, JSON.stringify({ pins, pinRow }));
  await b.evaluate(`${q('#head-pins')}.click()`);
  await waitFor(b, 'pins list', listOpen('pins-menu') + ` && !!${q('#pins-menu .pin-row')}`);
  const pl = await b.evaluate(`[...document.querySelectorAll('#pins-menu .pin-row')].map((r) => r.textContent)`);
  check('Pinned list: Jules\'s message', pl.length === 1 && pl[0].includes('Jules') && pl[0].includes('config that fixed my stutter'), JSON.stringify(pl));
  await b.evaluate(`${q('#pins-menu .pin-row')}.querySelector('button[aria-label^="Unpin"]').click()`);
  await waitFor(b, 'unpinned', `!!${q('#pins-menu .list-empty')}`);
  check('Unpin empties the list and the host\'s pins', (await h.api('jamie', 'history', { op: 'list_pins', channel_id: general })).pins.length === 0);
  await press(b, 'Escape');

  // 5. A reload: the read state comes back from the host.
  await b.navigate(h.signInUrl('jamie'));
  await waitFor(b, 'signed in again', "!document.querySelector('#panes').hidden && !!document.querySelector('#channels button[data-id]')", 30000);
  await b.evaluate(`${q('#channels')}.querySelector('button[data-id="${general}"]').click()`);
  await waitFor(b, 'thread row after reload', `!!${thr(root.seq)} && ${thr(root.seq)}.querySelector('.thr-count').textContent === '4 replies'`);
  const reread = await b.evaluate(`({ dot: !${thr(root.seq)}.querySelector('.thr-u').hidden, meta: ${thr(root.seq)}.querySelector('.thr-meta').textContent })`);
  // Theo's live reply arrived while the pane was open: it was read there too.
  check('after a reload: 4 replies, Theo last, read (no dot)', !reread.dot && reread.meta.startsWith('Theo'), JSON.stringify(reread));

  // 6. The root deleted on the host under its open pane: the cascade.
  await b.evaluate(`${thr(root.seq)}.click()`);
  await waitFor(b, 'pane before delete', paneOpen + ` && ${q('#thread-list')}.querySelectorAll('.post').length === 4`);
  await h.api('jules', 'history', { op: 'delete_message', channel_id: general, message_id: root.message_id });
  await waitFor(b, 'pane closed by the delete', '!' + paneOpen);
  const gone = await b.evaluate(`({ row: !!${thr(root.seq)}, root: !!${post('config that fixed my stutter')}, said: ${q('#channel-description')}.textContent })`);
  check('a deleted root closes its pane, its thread row goes, and the client says so', !gone.row && !gone.root && gone.said.includes('first message was deleted'), JSON.stringify(gone));
  const left = (await feedRows()).filter((m) => m.thread_root_seq === root.seq);
  const state = await h.api('jamie', 'history', { op: 'thread_state', channel_id: general, root_seq: root.seq }).then(() => 'ok', (e) => e.message);
  check('the host took the replies with the root (thread_state: not_found)', left.length === 0 && state.endsWith('not_found'), JSON.stringify({ left: left.length, state }));

  // 7. What the page asked the host.
  await wait(500);
  const all = [...sent.values()];
  const wp6 = all.filter(({ command }) => WP6_OPS.includes(command.op) || command.thread_root_seq != null);
  const ops = new Set(wp6.map(({ command }) => command.thread_root_seq != null ? 'reply' : command.op));
  const refused = wp6.filter(({ ok }) => ok === false);
  check('the page used the host\'s WP6 requests (reply, mark_thread_read, pin_message, list_pins), each answered ok',
    ['reply', 'mark_thread_read', 'pin_message', 'list_pins'].every((op) => ops.has(op)) && refused.length === 0, JSON.stringify({ ops: [...ops], refused }));
  check('no page errors', b.pageErrors.length === 0, JSON.stringify(b.pageErrors));
} finally {
  await b?.close().catch(() => {});
  await h.close();
}

const failed = results.filter(([, ok]) => !ok);
console.log(`\n${results.length - failed.length}/${results.length} checks passed`);
if (failed.length) process.exit(1);
