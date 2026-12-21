// Direct messages inbox review fixes (v2 review, medium DM findings and
// lower-priority follow-up), headless on the dev-ui harness:
//  - an inbox row's accessible name carries its unread, mention and muted
//    state, as channel rows do, and shows the muted label;
//  - the inbox's find box narrows its rows, not the palette or next unread;
//    going to a hidden conversation clears the box so its row shows;
//  - the server menu is named for its server, and this server's tile only
//    says it opens a menu when a click opens one.
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/dm-inbox.mjs [--binary path]
import assert from 'node:assert/strict';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, click, retryingApi, wait } from './util.mjs';

const binaryArg = process.argv.indexOf('--binary');
const { waitFor } = poller(150);
// A real key press through the browser's input pipeline.
async function press(b, key, code, vk, modifiers) {
  const base = { modifiers, key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk };
  await b.send('Input.dispatchKeyEvent', { ...base, type: 'rawKeyDown' });
  await b.send('Input.dispatchKeyEvent', { ...base, type: 'keyUp' });
  await wait(60);
}

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, binary: binaryArg > 0 ? process.argv[binaryArg + 1] : undefined, log: () => {} });
const hostApi = retryingApi(h);
let b;
try {
  // Mara's DM waits for Jamie (seeded); Rik's is muted and has a message.
  const mara = (await hostApi('mara', 'account', { op: 'open_dm', member_id: h.members.jamie.member_id })).channel_id;
  const rik = (await hostApi('rik', 'account', { op: 'open_dm', member_id: h.members.jamie.member_id })).channel_id;
  await hostApi('rik', 'history', { op: 'send_message', channel_id: rik, client_message_id: 'dm-inbox-' + process.pid, body: 'are you in tonight?', upload_ids: [] });
  await hostApi('jamie', 'history', { op: 'set_notifications', channel_id: rik, mute: 'forever' });

  b = await launchBrowser({ label: 'dm-inbox', disableGpu: true });
  await b.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  await b.navigate(h.signInUrl('jamie'));
  await waitFor(b, 'signed in', "!document.querySelector('#panes').hidden && document.querySelector('#feed').textContent.includes('joining after Mara')");
  await click(b, `#channels button[data-id="${h.channels.general}"]`);

  // 1. Unread and muted state in the rows' accessible names.
  await click(b, '#rail-dms');
  await waitFor(b, 'inbox open', q('#inbox') + '.checkVisibility()');
  const row = (id) => b.evaluate(`(() => { const r = document.querySelector('#inbox-list button[data-id="${id}"]'); return r && { said: r.querySelector('.channel-name .channel-state')?.textContent ?? '', label: r.querySelector(':scope > .channel-muted')?.textContent ?? null, muted: r.classList.contains('is-muted'), name: r.textContent }; })()`);
  await waitFor(b, 'Mara unread', `document.querySelector('#inbox-list button[data-id="${mara}"] .channel-state')?.textContent === ', unread'`);
  await waitFor(b, 'Rik muted', `document.querySelector('#inbox-list button[data-id="${rik}"]')?.classList.contains('is-muted')`);
  const r = await row(rik);
  assert.equal(r.label, 'muted', 'the muted label follows the row text');
  assert.match(r.said, /^, muted/, 'muted in the accessible name');
  assert.ok((await row(mara)).name.includes(', unread'), 'unread in the accessible name');

  // 2. A filtered inbox: the palette and next unread still reach Mara.
  await b.evaluate(`(() => { const f = ${q('#inbox-find')}; f.value = 'rik'; f.dispatchEvent(new Event('input')); })()`);
  assert.equal(await b.evaluate(q(`#inbox-list button[data-id="${mara}"]`)), null, 'Mara’s row is filtered out');
  await press(b, 'k', 'KeyK', 75, 2);
  await waitFor(b, 'palette open', q('#palette') + '.open');
  await b.send('Input.insertText', { text: 'Mara' });
  await waitFor(b, 'Mara’s DM in the palette', `[...document.querySelectorAll('#palette [role=option]')].some((o) => o.dataset.type === 'dm' && o.textContent.includes('Mara'))`);
  await press(b, 'Escape', 'Escape', 27, 0);
  await waitFor(b, 'palette closed', '!' + q('#palette') + '.open');
  // From Rik's conversation (the newest), the next unread is Mara's, hidden by the box.
  await click(b, `#inbox-list button[data-id="${rik}"]`);
  await waitFor(b, 'Rik open', `document.querySelector('#inbox-list button[data-id="${rik}"]')?.getAttribute('aria-current') === 'page'`);
  await press(b, 'ArrowDown', 'ArrowDown', 40, 1 | 8);
  await waitFor(b, 'next unread reached Mara', `document.querySelector('#inbox-list button[data-id="${mara}"]')?.getAttribute('aria-current') === 'page'`);
  assert.equal(await b.evaluate(q('#inbox-find') + '.value'), '', 'the find box cleared to show the current row');

  // 3. Server menu semantics.
  const tile = '#server-list [data-local-server]';
  assert.equal(await b.evaluate(q(tile) + ".getAttribute('aria-haspopup')"), null, 'with the inbox open the tile goes back, it opens no menu');
  assert.match(await b.evaluate(q(tile) + ".getAttribute('aria-label')"), /, back to channels$/);
  await click(b, tile);
  await waitFor(b, 'back to the channels', q('#inbox') + '.hidden');
  assert.equal(await b.evaluate(q(tile) + ".getAttribute('aria-haspopup')"), 'menu');
  assert.doesNotMatch(await b.evaluate(q(tile) + ".getAttribute('aria-label')"), /back to channels/);
  await click(b, tile);
  await waitFor(b, 'server menu', q('#server-menu') + ".matches(':popover-open')");
  assert.equal(await b.evaluate(q('#server-menu') + ".getAttribute('aria-label')"), 'After Hours', 'named for its server');
  assert.equal(await b.evaluate(q('#menu-server-name') + ".getAttribute('aria-hidden')"), 'true');
  assert.equal(await b.evaluate(q(tile) + ".getAttribute('aria-expanded')"), 'true');
  console.log('dm-inbox: ok');
} finally {
  await b?.close().catch(() => {});
  await h.close();
}
