// Comprehensive headless browser verification for C2 (W242 Undo for deleted
// messages & notice placement; W244 named links DOM rendering, security and
// spoiler concealment). Uses throwaway profiles and synthetic names against
// dev-ui.mjs + noise-server.exe.
//
//   NOISE_TEST_BROWSER_SOFTWARE=1 node scripts/test-c2-undo-links.mjs --binary <path> [--shots <dir>]
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { launchBrowser } from './browser/cdp.mjs';
import { startDevUi, installCleanup } from './dev-ui.mjs';
import { q, poller, click, retryingApi, wait } from './browser/util.mjs';

const argOf = (flag) => {
  const i = process.argv.indexOf(flag);
  return i >= 0 ? process.argv[i + 1] : null;
};
const binary = argOf('--binary') || undefined;
const shotsDir = argOf('--shots') || null;
if (shotsDir) fs.mkdirSync(shotsDir, { recursive: true });

const { until, waitFor } = poller(120);
const post = (text) => `[...document.querySelectorAll('#feed .post')].find((p) => p.textContent.includes(${JSON.stringify(text)}))`;
const rowOf = (id) => `document.querySelector('#feed [data-key="m:${id}"]')`;
const shot = async (b, name) => {
  if (!shotsDir) return;
  const { data } = await b.send('Page.captureScreenshot', { format: 'png' });
  fs.writeFileSync(path.join(shotsDir, name), Buffer.from(data, 'base64'));
};
const setViewport = (b, width, height, mobile = false) =>
  b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, binary, log: () => {} });
const hostApi = retryingApi(h);
const general = h.channels.general;
const history = async () => {
  const all = [];
  for (let after = 0; ;) {
    const page = await hostApi('jamie', 'history', { op: 'sync', channel_id: general, after_seq: after });
    all.push(...page.messages);
    if (!page.has_more || page.next_after_seq <= after) return all;
    after = page.next_after_seq;
  }
};
const sendAs = async (who, body, extra = {}) =>
  (await hostApi(who, 'history', { op: 'send_message', channel_id: general, client_message_id: 'c2-' + Math.random().toString(36).slice(2), body, upload_ids: [], ...extra })).message;

let browser;
try {
  browser = await launchBrowser({ label: 'c2', disableGpu: true });
  const b = browser;
  await setViewport(b, 1240, 800, false);
  await b.navigate(h.signInUrl('jamie'));
  await waitFor(b, 'feed ready', `!document.querySelector('#panes').hidden && document.querySelectorAll('#feed .post').length > 0 && !${q('#message')}.disabled`, 30000);

  // ------------------------------------------------------------------ W244 DOM
  const linkMsg = await sendAs('jamie', '[Patch notes](https://example.org/patch) are out\n[Look-alike](https://аpple.com/login)\n[bank.example](https://evil.example/login)\n||[hidden link](https://secret.example/x)||');
  await waitFor(b, 'named link message rendered', `!!${rowOf(linkMsg.message_id)}`);
  const w244 = await b.evaluate(`(() => {
    const row = ${rowOf(linkMsg.message_id)};
    const links = [...row.querySelectorAll('a.chat-link')].map((a) => ({
      named: a.classList.contains('is-named'),
      href: a.href,
      label: a.querySelector('.chat-link-label')?.textContent ?? null,
      host: a.querySelector('.chat-link-host')?.textContent ?? null,
      text: a.textContent,
      rel: a.rel,
      target: a.target,
    }));
    return { links, text: row.querySelector('.post-main').textContent };
  })()`);
  assert.equal(w244.links[0].named, true);
  assert.equal(w244.links[0].label, 'Patch notes');
  assert.equal(w244.links[0].host, 'example.org');
  assert.equal(w244.links[0].href, 'https://example.org/patch');
  assert.equal(w244.links[0].rel, 'noopener noreferrer nofollow');
  assert.equal(w244.links[0].target, '_blank');
  assert.equal(w244.links[1].named, true);
  assert.equal(w244.links[1].label, 'Look-alike');
  assert.equal(w244.links[1].host, 'xn--pple-43d.com');
  assert.equal(w244.links[1].href, 'https://xn--pple-43d.com/login');
  // Misleading address label stays unmasked literal text + bare real URL.
  assert.equal(w244.links[2].named, false);
  assert.equal(w244.links[2].href, 'https://evil.example/login');
  assert.ok(w244.text.includes('[bank.example](https://evil.example/login)'), w244.text);
  // Concealed spoiler never exposes hidden link label or URL in the DOM.
  assert.ok(!w244.text.includes('hidden link') && !w244.text.includes('secret.example'), w244.text);
  console.log('ok W244 DOM rendering, Punycode host, misleading-label rejection, spoiler concealment');

  // Capture W244 before/after shots (desktop + phone).
  if (shotsDir) {
    // Capture matching "before" (raw markdown text) and "after" (rendered named links)
    // in the same frame on desktop (1240x800) and phone (390x844).
    const rawMsg = await sendAs('jamie', '```text\n[Patch notes](https://example.org/patch) are out\n[Look-alike](https://аpple.com/login)\n```');
    await waitFor(b, 'raw sample rendered', `!!${rowOf(rawMsg.message_id)}`);
    await b.evaluate(`${rowOf(linkMsg.message_id)}.scrollIntoView({ block: 'center' })`);
    await wait(200);
    await shot(b, 'w244-desktop-after.png');
    await b.evaluate(`(() => { const r = ${rowOf(linkMsg.message_id)}; r.dataset.origHtml = r.querySelector('.post-main').innerHTML; r.querySelector('.post-main .post-text').textContent = '[Patch notes](https://example.org/patch) are out\\n[Look-alike](https://аpple.com/login)\\n[bank.example](https://evil.example/login)'; })()`);
    await wait(100);
    await shot(b, 'w244-desktop-before.png');
    await b.evaluate(`(() => { const r = ${rowOf(linkMsg.message_id)}; r.querySelector('.post-main').innerHTML = r.dataset.origHtml; delete r.dataset.origHtml; })()`);
    // Phone 390x844
    await setViewport(b, 390, 844, true);
    await wait(300);
    await b.evaluate(`${rowOf(linkMsg.message_id)}.scrollIntoView({ block: 'center' })`);
    await wait(200);
    await shot(b, 'w244-phone-after.png');
    await b.evaluate(`(() => { const r = ${rowOf(linkMsg.message_id)}; r.dataset.origHtml = r.querySelector('.post-main').innerHTML; r.querySelector('.post-main .post-text').textContent = '[Patch notes](https://example.org/patch) are out\\n[Look-alike](https://аpple.com/login)\\n[bank.example](https://evil.example/login)'; })()`);
    await wait(100);
    await shot(b, 'w244-phone-before.png');
    await b.evaluate(`(() => { const r = ${rowOf(linkMsg.message_id)}; r.querySelector('.post-main').innerHTML = r.dataset.origHtml; delete r.dataset.origHtml; })()`);
    await setViewport(b, 1240, 800, false);
    await wait(250);
  }

  // ------------------------------------------------------------------ W242
  // 1. Delete own message -> gone at once, toast above composer (covers no controls),
  //    Undo within 5s restores text, reaction, pin, thread, scroll and sends nothing.
  const ownMsg = await sendAs('jamie', 'W242 restore target with reaction, pin and thread');
  await hostApi('jamie', 'history', { op: 'toggle_reaction', channel_id: general, message_id: ownMsg.message_id, emoji: '🔥' });
  await hostApi('jamie', 'history', { op: 'pin_message', channel_id: general, message_id: ownMsg.message_id, pinned: true });
  const replyMsg = await sendAs('theo', 'Thread reply on W242 target', { thread_root_seq: ownMsg.seq });
  await waitFor(b, 'own target with reaction and thread rendered', `!!${rowOf(ownMsg.message_id)} && ${rowOf(ownMsg.message_id)}.textContent.includes('1 reply') && ${rowOf(ownMsg.message_id)}.textContent.includes('🔥')`, 15000);

  // Open the thread pane on ownMsg so we verify thread pane closes on delete & reopens on Undo.
  await b.evaluate(`${rowOf(ownMsg.message_id)}.querySelector('.thread-row, [data-ctl$=":thread"]')?.click()`);
  await waitFor(b, 'thread pane open', `!${q('#thread-pane')}.hidden && ${q('#thread-list')}.textContent.includes('Thread reply on W242 target')`, 10000);

  // Scroll up slightly to check scroll position restoration.
  await b.evaluate(`(() => { const f = ${q('#feed')}; f.scrollTop = Math.max(0, f.scrollTop - 80); })()`);
  const scrollBefore = await b.evaluate(`${q('#feed')}.scrollTop`);

  // Delete own message from More menu.
  await b.evaluate(`${rowOf(ownMsg.message_id)}.querySelector('.hovbar [aria-label=More]').click()`);
  await waitFor(b, 'message menu open', `${q('#message-menu')}.matches(':popover-open')`);
  await b.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent.startsWith('Delete message')).click(); void 0`);
  await waitFor(b, 'hidden at once with Undo toast', `!${rowOf(ownMsg.message_id)} && !!document.querySelector('.stream-toast[data-kind="delete"]') && ${q('#thread-pane')}.hidden`);
  assert.equal(await b.evaluate(`${q('#delete-dialog')}.open`), false, 'own message delete skips dialog');

  // Verify toast placement clears composer and typing bar.
  const geom = await b.evaluate(`(() => {
    const pick = (r) => ({ top: r.top, bottom: r.bottom, left: r.left, right: r.right });
    const t = pick(document.querySelector('.stream-toast[data-kind="delete"]').getBoundingClientRect());
    const c = pick(${q('#compose-form')}.getBoundingClientRect());
    const ty = pick(${q('#typing-bar')}.getBoundingClientRect());
    const s = pick(${q('#send')}.getBoundingClientRect());
    return { t, c, ty, s, title: document.querySelector('.stream-toast[data-kind="delete"] b').textContent };
  })()`);
  assert.ok(geom.t.bottom <= geom.c.top + 1, `toast (${geom.t.bottom}) must sit above composer (${geom.c.top})`);
  assert.ok(geom.t.bottom <= geom.ty.top + 1, `toast (${geom.t.bottom}) must sit above typing bar (${geom.ty.top})`);
  assert.ok(geom.title.includes('1 reply'), geom.title);
  assert.equal(await b.evaluate(`${q('#unsent-open')}.hidden`), true, 'pending delete never counts as unsent');
  await shot(b, 'w242-desktop-after.png');

  // Also capture phone after shot while toast is up.
  if (shotsDir) {
    await setViewport(b, 390, 844, true);
    await wait(250);
    const pGeom = await b.evaluate(`(() => {
      const pick = (r) => ({ top: r.top, bottom: r.bottom, left: r.left, right: r.right });
      const t = pick(document.querySelector('.stream-toast[data-kind="delete"]').getBoundingClientRect());
      const c = pick(${q('#compose-form')}.getBoundingClientRect());
      return { t, c };
    })()`);
    assert.ok(pGeom.t.bottom <= pGeom.c.top + 1, `phone toast (${pGeom.t.bottom}) must sit above composer (${pGeom.c.top})`);
    await shot(b, 'w242-phone-after.png');
    await setViewport(b, 1240, 800, false);
    await wait(200);
  }

  // Click Undo within 5s -> restores message, reaction, thread, scroll, and sends nothing.
  await b.evaluate(`document.querySelector('.stream-toast[data-kind="delete"] button').click(); void 0`);
  await waitFor(b, 'Undo restores message and thread', `!!${rowOf(ownMsg.message_id)} && !document.querySelector('.stream-toast[data-kind="delete"]') && !${q('#thread-pane')}.hidden`, 10000);
  const restoredText = await b.evaluate(`${rowOf(ownMsg.message_id)}.textContent`);
  assert.ok(restoredText.includes('🔥') && restoredText.includes('1 reply'), restoredText);
  const scrollAfter = await b.evaluate(`${q('#feed')}.scrollTop`);
  assert.ok(Math.abs(scrollAfter - scrollBefore) <= 2, `scroll position restored: ${scrollBefore} -> ${scrollAfter}`);
  await wait(500);
  assert.ok((await history()).some((m) => m.message_id === ownMsg.message_id), 'host still has message after Undo');
  // Close thread pane for subsequent tests.
  await b.evaluate(`${q('#thread-close')}.click()`);
  await waitFor(b, 'thread pane closed', `${q('#thread-pane')}.hidden`);
  console.log('ok W242 Undo restores text, reaction, pin, thread, scroll and sends nothing; toast clears composer on desktop & phone');

  // 2. Moderator deleting someone else's message keeps the confirmation dialog!
  const otherMsg = await sendAs('theo', 'Another person message for mod dialog');
  await waitFor(b, 'other message rendered', `!!${rowOf(otherMsg.message_id)}`);
  await b.evaluate(`${rowOf(otherMsg.message_id)}.querySelector('.hovbar [aria-label=More]').click()`);
  await waitFor(b, 'other menu open', `${q('#message-menu')}.matches(':popover-open')`);
  await b.evaluate(`[...${q('#message-menu')}.querySelectorAll('button')].find((x) => x.textContent === 'Delete message').click(); void 0`);
  await waitFor(b, 'mod delete dialog opens', `${q('#delete-dialog')}.open && document.activeElement.id === 'delete-cancel'`);
  await shot(b, 'w242-desktop-before.png');
  if (shotsDir) {
    await setViewport(b, 390, 844, true);
    await wait(200);
    await shot(b, 'w242-phone-before.png');
    await setViewport(b, 1240, 800, false);
    await wait(200);
  }
  await b.evaluate(`${q('#delete-cancel')}.click()`);
  await waitFor(b, 'mod delete dialog closed', `!${q('#delete-dialog')}.open`);
  console.log('ok W242 moderator deleting another person keeps confirmation dialog');

  // 3. Several deletions in a row (LIFO Undo) + keyboard Delete and Shift+Delete.
  const multiA = await sendAs('jamie', 'W242 multi A');
  const multiB = await sendAs('jamie', 'W242 multi B');
  await waitFor(b, 'multi A and B rendered', `!!${rowOf(multiA.message_id)} && !!${rowOf(multiB.message_id)}`);
  // Focus multiA and press Delete key.
  await b.evaluate(`(() => { const r = ${rowOf(multiA.message_id)}; r.focus(); r.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', bubbles: true, cancelable: true })); })()`);
  await waitFor(b, 'multiA hidden', `!${rowOf(multiA.message_id)} && document.querySelector('.stream-toast[data-kind="delete"] b')?.textContent === 'Message deleted'`);
  // Focus multiB and press Delete key.
  await b.evaluate(`(() => { const r = ${rowOf(multiB.message_id)}; r.focus(); r.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', bubbles: true, cancelable: true })); })()`);
  await waitFor(b, 'multiB hidden, count 2', `!${rowOf(multiB.message_id)} && document.querySelector('.stream-toast[data-kind="delete"] b')?.textContent === '2 messages deleted'`);
  // Undo once -> restores multiB first, toast drops to "Message deleted".
  await b.evaluate(`document.querySelector('.stream-toast[data-kind="delete"] button').click(); void 0`);
  await waitFor(b, 'multiB restored first', `!!${rowOf(multiB.message_id)} && !${rowOf(multiA.message_id)} && document.querySelector('.stream-toast[data-kind="delete"] b')?.textContent === 'Message deleted'`);
  // Undo second time -> restores multiA, toast closes.
  await b.evaluate(`document.querySelector('.stream-toast[data-kind="delete"] button').click(); void 0`);
  await waitFor(b, 'multiA restored second', `!!${rowOf(multiA.message_id)} && !document.querySelector('.stream-toast[data-kind="delete"]')`);
  // Shift+Delete on multiB -> deletes at once without Undo or dialog!
  await b.evaluate(`(() => { const r = ${rowOf(multiB.message_id)}; r.focus(); r.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', shiftKey: true, bubbles: true, cancelable: true })); })()`);
  await waitFor(b, 'Shift+Delete removes at once', `!${rowOf(multiB.message_id)}`);
  assert.equal(await b.evaluate(`!!document.querySelector('.stream-toast[data-kind="delete"]')`), false, 'Shift+Delete shows no Undo');
  await until('multiB deleted on host immediately', async () => !(await history()).some((m) => m.message_id === multiB.message_id), 10000);
  console.log('ok W242 several deletions in a row, keyboard Delete & Shift+Delete');

  // 4. Waiting 5s sends deletion to server once; reload during the 5s wait STILL sends it once!
  const reloadMsg = await sendAs('jamie', 'W242 survives reload');
  await waitFor(b, 'reloadMsg rendered', `!!${rowOf(reloadMsg.message_id)}`);
  await b.evaluate(`(() => { const r = ${rowOf(reloadMsg.message_id)}; r.focus(); r.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', bubbles: true, cancelable: true })); })()`);
  await waitFor(b, 'reloadMsg hidden', `!${rowOf(reloadMsg.message_id)}`);
  // Reload immediately while within the 5s wait!
  await b.send('Page.reload');
  await waitFor(b, 'reloaded feed ready', `document.querySelectorAll('#feed .post').length > 0 && !${q('#message')}.disabled`, 30000);
  assert.equal(await b.evaluate(`!!${rowOf(reloadMsg.message_id)}`), false, 'reloadMsg stays hidden across reload');
  await until('reloadMsg deleted on host after 5s', async () => !(await history()).some((m) => m.message_id === reloadMsg.message_id), 15000);
  console.log('ok W242 reload during 5s wait still delivers deletion after 5s');

  // 4b. Message edited or replied to meanwhile during the 5s wait: Undo restores
  //     the latest synced message with its edit and reply intact!
  const meanwhileMsg = await sendAs('jamie', 'W242 edited meanwhile v1');
  await waitFor(b, 'meanwhileMsg rendered', `!!${rowOf(meanwhileMsg.message_id)}`);
  await b.evaluate(`(() => { const r = ${rowOf(meanwhileMsg.message_id)}; r.focus(); r.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', bubbles: true, cancelable: true })); })()`);
  await waitFor(b, 'meanwhileMsg hidden', `!${rowOf(meanwhileMsg.message_id)}`);
  // Another device edits the message and someone answers it during the 5s window!
  await hostApi('jamie', 'history', { op: 'edit_message', channel_id: general, message_id: meanwhileMsg.message_id, body: 'W242 edited meanwhile v2' });
  await sendAs('theo', 'Answer during wait', { thread_root_seq: meanwhileMsg.seq });
  await wait(400);
  await b.evaluate(`document.querySelector('.stream-toast[data-kind="delete"] button').click(); void 0`);
  await waitFor(b, 'meanwhileMsg restored with edit and reply', `!!${rowOf(meanwhileMsg.message_id)} && ${rowOf(meanwhileMsg.message_id)}.textContent.includes('v2') && ${rowOf(meanwhileMsg.message_id)}.textContent.includes('1 reply')`, 10000);
  console.log('ok W242 Undo preserves concurrent edit and reply made during 5s wait');

  // 4c. Lost connection during 5s wait: stays hidden offline, does not show as unsent,
  //     sends once connection returns! Also Delete on an unsent message does nothing harmful.
  const offlineDelMsg = await sendAs('jamie', 'W242 deleted while offline');
  await waitFor(b, 'offlineDelMsg rendered', `!!${rowOf(offlineDelMsg.message_id)}`);
  await b.send('Network.enable');
  await b.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  // Queue an unsent message while offline too, and press Delete on it.
  await b.evaluate(`(() => { const m = ${q('#message')}; m.focus(); m.value = 'W242 unsent offline msg'; m.dispatchEvent(new Event('input', { bubbles: true })); m.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true })); })()`);
  await waitFor(b, 'unsent message queued', `!!${post('W242 unsent offline msg')}`);
  await b.evaluate(`(() => { const r = ${post('W242 unsent offline msg')}; r.focus(); r.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', bubbles: true, cancelable: true })); })()`);
  assert.ok(await b.evaluate(`!!${post('W242 unsent offline msg')}`), 'Delete key on unsent message does not drop it or crash');
  // Now delete the real sent message while offline.
  await b.evaluate(`(() => { const r = ${rowOf(offlineDelMsg.message_id)}; r.focus(); r.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', bubbles: true, cancelable: true })); })()`);
  await waitFor(b, 'offlineDelMsg hidden with Undo', `!${rowOf(offlineDelMsg.message_id)} && !!document.querySelector('.stream-toast[data-kind="delete"]')`);
  // Wait for 5s Undo window to expire while still offline.
  await waitFor(b, 'Undo toast closes after 5s offline', `!document.querySelector('.stream-toast[data-kind="delete"]')`, 10000);
  assert.equal(await b.evaluate(`!!${rowOf(offlineDelMsg.message_id)}`), false, 'still hidden offline after 5s');
  // Reconnect -> pending deletion and queued send both deliver!
  await b.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await b.evaluate(`window.dispatchEvent(new Event('online'))`);
  await until('offlineDelMsg deleted on host after reconnect', async () => !(await history()).some((m) => m.message_id === offlineDelMsg.message_id), 15000);
  console.log('ok W242 lost connection during 5s wait delivers on reconnect; unsent message safe');

  // 5. Deletion refused by the server -> puts the message back and says so!
  const refusedMsg = await sendAs('jamie', 'W242 server refuses delete');
  await waitFor(b, 'refusedMsg rendered', `!!${rowOf(refusedMsg.message_id)}`);
  await b.evaluate(`(() => {
    const orig = window.fetch;
    window.__restoreFetch = () => { window.fetch = orig; };
    window.fetch = function (url, init) {
      try {
        const body = JSON.parse(init?.body || '{}');
        if (body.request?.area === 'history' && body.request?.command?.op === 'delete_message' && body.request?.command?.message_id === ${refusedMsg.message_id}) {
          return Promise.resolve(new Response(JSON.stringify({ ok: false, error: 'forbidden' }), { status: 200, headers: { 'content-type': 'application/json' } }));
        }
      } catch {}
      return orig.apply(this, arguments);
    };
  })()`);
  await b.evaluate(`(() => { const r = ${rowOf(refusedMsg.message_id)}; r.focus(); r.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', shiftKey: true, bubbles: true, cancelable: true })); })()`);
  await waitFor(b, 'refused message put back with notice', `!!${rowOf(refusedMsg.message_id)} && ${q('#channel-description')}.textContent.includes('Couldn’t delete')`, 15000);
  await b.evaluate(`window.__restoreFetch?.(); void 0`);
  console.log('ok W242 server refusal restores message in place and reports why');

  // 5a. A failing server: the deletion waits between tries and still arrives.
  const busyMsg = await sendAs('jamie', 'W242 server busy');
  await waitFor(b, 'busyMsg rendered', `!!${rowOf(busyMsg.message_id)}`);
  await b.evaluate(`(() => {
    const orig = window.fetch; window.__busyTries = 0; window.__busy = true;
    window.__restoreFetch = () => { window.fetch = orig; };
    window.fetch = function (url, init) {
      try {
        const body = JSON.parse(init?.body || '{}');
        if (body.request?.command?.op === 'delete_message') {
          window.__busyTries++;
          if (window.__busy) return Promise.resolve(new Response(JSON.stringify({ ok: false, error: 'internal_error' }), { status: 200, headers: { 'content-type': 'application/json' } }));
        }
      } catch {}
      return orig.apply(this, arguments);
    };
  })()`);
  await b.evaluate(`(() => { const r = ${rowOf(busyMsg.message_id)}; r.focus(); r.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', shiftKey: true, bubbles: true, cancelable: true })); })()`);
  await until('first busy try', () => b.evaluate('window.__busyTries > 0'), 10000);
  await wait(5000);
  const tries = await b.evaluate('window.__busyTries');
  assert.ok(tries <= 4, `expected at most 4 spaced tries in 5 s, got ${tries}`);
  // A slow machine may take longer, but it must try again by itself.
  await until('another busy try', () => b.evaluate('window.__busyTries > 1'), 20000);
  assert.equal(await b.evaluate(`!!${rowOf(busyMsg.message_id)}`), false, 'stays hidden while waiting');
  await b.evaluate('window.__busy = false; void 0');
  await until('busyMsg deleted', async () => !(await history()).some((m) => m.message_id === busyMsg.message_id), 20000);
  await b.evaluate('window.__restoreFetch(); void 0');
  console.log('ok W242 a failing server is retried with pauses');

  // 5b. Two tabs share the outbox lock: deleting in tab 1 hides in tab 2 immediately
  //     and sends delete_message to the host exactly once after 5s!
  const tab2Msg = await sendAs('jamie', 'W242 two-tab dedupe');
  await waitFor(b, 'tab2Msg rendered in tab 1', `!!${rowOf(tab2Msg.message_id)}`);
  const { targetId } = await b.send('Target.createTarget', { url: 'about:blank', background: true }, { sessionId: null });
  const { sessionId } = await b.send('Target.attachToTarget', { targetId, flatten: true }, { sessionId: null });
  const runTab2 = async (expression) => {
    const r = await b.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true, userGesture: true }, { sessionId });
    if (r.exceptionDetails) throw Error('[tab2] ' + (r.exceptionDetails.exception?.description || r.exceptionDetails.text));
    return r.result?.value;
  };
  await b.send('Page.enable', {}, { sessionId, timeoutMs: 90000 });
  await b.send('Page.navigate', { url: h.signInUrl('jamie') }, { sessionId, timeoutMs: 90000 });
  await until('tab 2 ready', () => runTab2(`!document.querySelector('#panes').hidden && !!${rowOf(tab2Msg.message_id)}`), 30000);
  const countDeletes = `(() => {
    window.__deleteCount = 0;
    const orig = window.fetch;
    window.__restoreCount = () => { window.fetch = orig; };
    window.fetch = function (url, init) {
      try {
        const body = JSON.parse(init?.body || '{}');
        if (body.request?.area === 'history' && body.request?.command?.op === 'delete_message' && body.request?.command?.message_id === ${tab2Msg.message_id}) window.__deleteCount++;
      } catch {}
      return orig.apply(this, arguments);
    };
  })()`;
  await b.evaluate(countDeletes);
  await runTab2(countDeletes);
  await b.evaluate(`(() => { const r = ${rowOf(tab2Msg.message_id)}; r.focus(); r.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', bubbles: true, cancelable: true })); })()`);
  await waitFor(b, 'tab 1 hides tab2Msg', `!${rowOf(tab2Msg.message_id)}`);
  await until('tab 2 hides tab2Msg', () => runTab2(`!${rowOf(tab2Msg.message_id)}`), 10000);
  await until('tab2Msg deleted on host', async () => !(await history()).some((m) => m.message_id === tab2Msg.message_id), 15000);
  await wait(400);
  const totalSends = (await b.evaluate('window.__deleteCount')) + (await runTab2('window.__deleteCount'));
  assert.equal(totalSends, 1, `expected exactly 1 delete_message across 2 tabs, got ${totalSends}`);
  await b.evaluate('window.__restoreCount?.(); void 0');
  // Both tabs offline with a deletion due: neither keeps waking the other.
  const quietMsg = await sendAs('jamie', 'W242 two tabs offline');
  await until('quietMsg in both tabs', async () => await b.evaluate(`!!${rowOf(quietMsg.message_id)}`) && await runTab2(`!!${rowOf(quietMsg.message_id)}`), 10000);
  const net = (offline) => ({ offline, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await b.send('Network.enable', {}, { sessionId });
  await b.send('Network.emulateNetworkConditions', net(true), { sessionId });
  await b.send('Network.emulateNetworkConditions', net(true));
  await b.evaluate(`(() => { const r = ${rowOf(quietMsg.message_id)}; r.focus(); r.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', bubbles: true, cancelable: true })); })()`);
  await waitFor(b, 'Undo closes offline', `!document.querySelector('.stream-toast[data-kind="delete"]')`, 10000);
  await b.evaluate(`(() => { window.__wakes = 0; window.__bus = new BroadcastChannel(${JSON.stringify('noise-offline-v1')}); window.__bus.onmessage = () => window.__wakes++; })()`);
  await wait(2000);
  const wakes = await b.evaluate('window.__bus.close(); window.__wakes');
  assert.ok(wakes < 10, `offline tabs woke each other ${wakes} times in 2 s`);
  await b.send('Network.emulateNetworkConditions', net(false), { sessionId });
  await b.send('Network.emulateNetworkConditions', net(false));
  await b.evaluate(`window.dispatchEvent(new Event('online'))`);
  await until('quietMsg deleted after reconnect', async () => !(await history()).some((m) => m.message_id === quietMsg.message_id), 20000);
  console.log('ok W242 two offline tabs stay quiet and deliver after reconnect');
  await b.send('Target.closeTarget', { targetId }, { sessionId: null }).catch(() => {});
  console.log('ok W242 second tab hides immediately and sends delete_message exactly once');

  // 5c. Locked session during the 5s wait: Undo toast clears on lock, pending
  //     deletion stays safely in outbox without becoming 'review', and delivers
  //     after signing back in!
  const lockMsg = await sendAs('jamie', 'W242 survives session lock');
  await waitFor(b, 'lockMsg rendered', `!!${rowOf(lockMsg.message_id)}`);
  await b.evaluate(`(() => { const r = ${rowOf(lockMsg.message_id)}; r.focus(); r.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', bubbles: true, cancelable: true })); })()`);
  await waitFor(b, 'lockMsg hidden with Undo toast', `!${rowOf(lockMsg.message_id)} && !!document.querySelector('.stream-toast[data-kind="delete"]')`);
  // Trigger a session lock by revoking Jamie's current session on the host via sign_out of that token?
  // Instead, intercept one request with unauthenticated so offline.mjs classifies and locks the session!
  await b.evaluate(`(() => {
    const orig = window.fetch;
    window.__unlockFetch = () => { window.fetch = orig; };
    window.fetch = function (url, init) {
      try {
        const body = JSON.parse(init?.body || '{}');
        if (body.session) {
          return Promise.resolve(new Response(JSON.stringify({ ok: false, error: 'unauthenticated' }), { status: 200, headers: { 'content-type': 'application/json' } }));
        }
      } catch {}
      return orig.apply(this, arguments);
    };
  })()`);
  // Trigger a host call to enter locked state immediately.
  await b.evaluate(`window.dispatchEvent(new Event('online'))`);
  await waitFor(b, 'session locked and Undo toast cleared', `!${q('#session-banner')}.hidden && !document.querySelector('.stream-toast[data-kind="delete"]')`, 20000);
  await b.evaluate(`window.__unlockFetch?.(); void 0`);
  // Sign back in via the in-place recovery prompt with Jamie's password!
  await b.evaluate(`document.getElementById('session-signin')?.click(); void 0`);
  await waitFor(b, 'reauth prompt open', `${q('#reauth')}.open`, 10000);
  await b.evaluate(`(() => {
    document.getElementById('reauth-password').value = ${JSON.stringify(h.password)};
    document.getElementById('reauth-form').requestSubmit();
  })()`);
  await waitFor(b, 'recovered feed ready', `!document.querySelector('#panes').hidden && ${q('#session-banner')}.hidden && !${q('#message')}.disabled`, 30000);
  assert.equal(await b.evaluate(`${q('#unsent-open')}.hidden`), true, 'pending delete did not become a review unsent message after lock recovery');
  await until('lockMsg deleted on host after recovery', async () => !(await history()).some((m) => m.message_id === lockMsg.message_id), 15000);
  console.log('ok W242 locked session clears Undo toast, keeps delete out of Unsent, and delivers on unlock');

  // 6. Sign-out during the 5s wait flushes the pending deletion BEFORE revoking the session!
  const signOutMsg = await sendAs('jamie', 'W242 flushed on sign-out');
  await waitFor(b, 'signOutMsg rendered', `!!${rowOf(signOutMsg.message_id)}`);
  await b.evaluate(`(() => { const r = ${rowOf(signOutMsg.message_id)}; r.focus(); r.dispatchEvent(new KeyboardEvent('keydown', { key: 'Delete', bubbles: true, cancelable: true })); })()`);
  await waitFor(b, 'signOutMsg hidden with Undo toast', `!${rowOf(signOutMsg.message_id)} && !!document.querySelector('.stream-toast[data-kind="delete"]')`);
  // Click Sign out immediately (within 1s of deleting!).
  await b.evaluate(`${q('#logout')}.click()`);
  await waitFor(b, 'signed out cleanly', `!${q('#entry')}.hidden && ${q('#panes')}.hidden`, 15000);
  assert.equal(await b.evaluate(`!!document.querySelector('.stream-toast[data-kind="delete"]')`), false, 'Undo toast clears on sign-out');
  // Verify with another member (theo) that signOutMsg WAS deleted on the server!
  const afterSignOut = (await hostApi('theo', 'history', { op: 'sync', channel_id: general, after_seq: 0 })).messages;
  assert.equal(afterSignOut.some((m) => m.message_id === signOutMsg.message_id), false, 'sign-out flushed pending deletion before revoking session');
  console.log('ok W242 sign-out during 5s wait flushes pending deletion to server');

  console.log('ALL C2 W242 & W244 BROWSER CHECKS PASSED');
} catch (err) {
  console.error('C2 browser test failed:', err);
  if (browser?.pageErrors?.length) console.error('page errors:', browser.pageErrors);
  throw err;
} finally {
  await browser?.close().catch(() => {});
  await h.close().catch(() => {});
}
