// Command palette, shortcut sheet and keybinds (UX work package 9), headless,
// on the dev-ui harness: Ctrl K opens the palette with real key events;
// fuzzy ranking and the pre-selected best match; two channels with one name
// show their server and section; an empty query shows unread channels and
// this profile's recent ones; > lists actions only; the footer names what
// Enter does for a text channel, a DM, a person, another room, the room you
// are in and an action; Enter opens a text channel, the join prompt for
// another room (saved choice focused, no microphone), the call for your
// room, and runs an action; → shows a row's actions; Tab completes; Esc
// returns focus to where it was. The ? sheet opens outside text fields
// only and shows the same keys as the palette. Settings › Keybinds records
// a key, refuses browser-reserved keys, warns about duplicates, persists a
// binding across a reload and the new key works at once (palette and
// mute). The Windows app's global keys (a stand-in bridge). Roles and
// labels for the combobox, listbox, options and dialogs, and the phone
// layout at 390 × 844.
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/palette.mjs [--binary path]
import assert from 'node:assert/strict';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, click, retryingApi, wait } from './util.mjs';

const binaryArg = process.argv.indexOf('--binary');

const { until, waitFor } = poller(100);
const size = (b, width, height, mobile = false) => b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });

// A real key press through the browser's input pipeline (not a synthetic
// event), so default actions and focus behave as they do for a person.
const NAMED = {
  Escape: ['Escape', 27], Enter: ['Enter', 13], Tab: ['Tab', 9], Backspace: ['Backspace', 8],
  ArrowDown: ['ArrowDown', 40], ArrowUp: ['ArrowUp', 38], ArrowLeft: ['ArrowLeft', 37], ArrowRight: ['ArrowRight', 39],
};
async function press(b, key, { ctrl = false, shift = false, alt = false } = {}) {
  let code, vk, value = key;
  if (NAMED[key]) [code, vk] = NAMED[key];
  else if (/^[a-z]$/i.test(key)) { code = 'Key' + key.toUpperCase(); vk = key.toUpperCase().charCodeAt(0); value = shift ? key.toUpperCase() : key.toLowerCase(); }
  else if (key === '?') { code = 'Slash'; vk = 191; shift = true; }
  else if (key === '>') { code = 'Period'; vk = 190; shift = true; }
  else if (key === ',') { code = 'Comma'; vk = 188; }
  else throw Error('no key ' + key);
  const modifiers = (alt ? 1 : 0) | (ctrl ? 2 : 0) | (shift ? 8 : 0);
  // Printable keys and Enter carry text (Enter's carriage return is what activates a
  // focused button, as a real key does).
  const text = !ctrl && !alt ? (value.length === 1 ? value : key === 'Enter' ? '\r' : '') : '';
  const base = { modifiers, key: value, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk };
  await b.send('Input.dispatchKeyEvent', { ...base, type: text ? 'keyDown' : 'rawKeyDown', ...(text ? { text, unmodifiedText: text } : {}) });
  await b.send('Input.dispatchKeyEvent', { ...base, type: 'keyUp' });
  await wait(40);
}
const type = async (b, text) => { await b.send('Input.insertText', { text }); await wait(60); };
const paletteOpen = (b) => b.evaluate(q('#palette') + '.open');
const enterText = (b) => b.evaluate(q('#palette-enter .pal-does') + '.textContent');
const selected = (b) => b.evaluate(`(() => { const r = document.querySelector('#palette [role=option][aria-selected=true]'); return r && { type: r.dataset.type, name: r.querySelector('.pal-name').textContent, meta: r.querySelector('.r').textContent, group: r.closest('[role=group]').getAttribute('aria-label'), marks: [...r.querySelectorAll('mark')].map((m) => m.textContent) }; })()`);
const rows = (b) => b.evaluate(`[...document.querySelectorAll('#palette [role=option]')].map((r) => ({ type: r.dataset.type, name: r.querySelector('.pal-name').textContent, meta: r.querySelector('.r').textContent, group: r.closest('[role=group]').getAttribute('aria-label'), kbd: r.querySelector('.r .kbd')?.textContent || null, kid: r.querySelector('.r .kbd')?.dataset.shortcutId || null, slash: r.querySelector('.r .mono')?.textContent || null }))`);
async function search(b, text) {
  await b.evaluate(`(() => { const i = ${q('#palette-input')}; i.value = ''; i.dispatchEvent(new Event('input')); })()`);
  if (text) await type(b, text);
}
async function openPalette(b) {
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette open', q('#palette') + '.open && document.activeElement?.id === "palette-input"', 5000);
}
async function closePalette(b) {
  await press(b, 'Escape');
  await waitFor(b, 'palette closed', '!' + q('#palette') + '.open', 5000);
}

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, binary: binaryArg > 0 ? process.argv[binaryArg + 1] : undefined, log: () => {} });
const browsers = [];
const hostApi = retryingApi(h);
let checks = 0;
const ok = (label) => { checks++; console.log('ok', checks, label); };
try {
  // A text channel with the voice room's name: the palette must tell them apart.
  const { sections } = await hostApi('jamie', 'account', { op: 'list_channels' });
  const textSection = sections.find((s) => s.name === 'Text channels').section_id;
  const dup = await hostApi('jamie', 'account', { op: 'create_channel', name: 'lounge', kind: 'text', private: false, section_id: textSection });

  const b = await launchBrowser({ label: 'palette', disableGpu: true });
  browsers.push(b);
  await size(b, 1440, 900);
  // Nothing is read just by drawing (as in ui-shots): the seeded unread rows stay.
  await b.send('Page.addScriptToEvaluateOnNewDocument', { source: 'document.hasFocus = () => false;' });
  const signIn = async () => {
    await b.navigate(h.signInUrl('jamie'));
    await waitFor(b, 'signed in', "!document.querySelector('#panes').hidden && document.querySelector('#feed').textContent.includes('joining after Mara') && !!document.querySelector('#channels .channel-badge')", 30000);
  };
  await signIn();
  const profile = await b.evaluate("Object.keys(localStorage).find((k) => k.startsWith('noise.palette.recent.v1:'))");
  assert.ok(profile && profile.length > 'noise.palette.recent.v1:'.length, 'recents are kept under the profile id');
  ok('recents keyed per profile: ' + profile);

  // ---------------------------------------------------------------- open
  assert.equal(await b.evaluate(q('#jump .kbd') + '.textContent'), 'Ctrl K', 'the Jump box hint comes from the registry');
  await b.evaluate(q('#message') + '.focus()');
  await openPalette(b);
  ok('Ctrl K opens the palette from the composer');
  // ARIA: combobox → listbox of options, the selection as the active descendant.
  const aria = await b.evaluate(`(() => {
    const i = ${q('#palette-input')}, l = ${q('#palette-list')}, d = ${q('#palette')};
    const sel = document.getElementById(i.getAttribute('aria-activedescendant'));
    const ids = [...document.querySelectorAll('[id]')].map((e) => e.id);
    return { role: i.getAttribute('role'), controls: i.getAttribute('aria-controls'), expanded: i.getAttribute('aria-expanded'), auto: i.getAttribute('aria-autocomplete'),
      label: i.getAttribute('aria-label'), described: document.getElementById(i.getAttribute('aria-describedby'))?.textContent,
      list: l.getAttribute('role'), listLabel: l.getAttribute('aria-label'), dialog: d.getAttribute('aria-label'), modal: d.matches(':modal'),
      sel: sel?.getAttribute('role'), selSel: sel?.getAttribute('aria-selected'),
      options: [...l.querySelectorAll('[role=option]')].every((o) => o.id && o.closest('[role=group]')?.getAttribute('aria-label')),
      groups: [...l.children].every((g) => g.getAttribute('role') === 'group' && g.getAttribute('aria-label')),
      oneSelected: l.querySelectorAll('[aria-selected=true]').length === 1,
      dupIds: ids.filter((x, n) => ids.indexOf(x) !== n),
      unnamedButtons: [...d.querySelectorAll('button')].filter((x) => !x.hidden && !(x.getAttribute('aria-label') || x.textContent.trim())).length };
  })()`);
  assert.deepEqual(aria, {
    role: 'combobox', controls: 'palette-list', expanded: 'true', auto: 'list', label: 'Search or jump to', described: aria.described,
    list: 'listbox', listLabel: 'Results', dialog: 'Command palette', modal: true, sel: 'option', selSel: 'true',
    options: true, groups: true, oneSelected: true, dupIds: [], unnamedButtons: 0,
  });
  assert.match(aria.described, /^Enter open #/);
  ok('combobox / listbox / option roles, names and the active descendant');

  // ---------------------------------------------------------- empty query
  let list = await rows(b);
  const unread = list.filter((r) => r.group === 'Unread').map((r) => r.name);
  assert.equal(unread[0], 'dev-builds', 'mentions first');
  assert.ok(unread.includes('clips') && unread.includes('Mara'), 'unread channels and the unread DM: ' + unread);
  assert.ok(!unread.includes('announcements'), 'a muted channel without mentions is not suggested');
  assert.ok(!unread.includes('general'), 'the channel you are in is not suggested');
  assert.match(list.find((r) => r.name === 'dev-builds').meta, /^After Hours · 2 mentions$/);
  assert.equal((await selected(b)).name, 'dev-builds', 'the first suggestion is selected');
  ok('empty query: labelled Unread group (mentions first, muted and current left out)');

  // ------------------------------------------------------------ ranking
  await search(b, 'gen');
  let s = await selected(b);
  assert.deepEqual([s.group, s.type, s.name, s.marks], ['Best match', 'text', 'general', ['gen']]);
  assert.equal(await enterText(b), 'open #general');
  await search(b, 'bld');
  s = await selected(b);
  assert.deepEqual([s.group, s.name, s.marks], ['Best match', 'dev-builds', ['b', 'ld']]);
  await search(b, 'de');
  list = await rows(b);
  assert.equal(list[0].name, 'dev-builds', 'a channel prefix beats an action prefix (Deafen)');
  assert.ok(list.some((r) => r.type === 'action' && r.name === 'Deafen' && r.group === 'Actions'), 'actions are matched apart');
  await search(b, 'xqzv');
  assert.equal(await b.evaluate(q('#palette-empty') + '.textContent'), 'Nothing matches “xqzv” on this server.');
  assert.equal(await b.evaluate("document.querySelector('#palette-enter') === null"), true, 'no Enter action when nothing matches');
  await press(b, 'Enter');
  assert.equal(await b.evaluate("document.querySelector('#palette').open"), true, 'empty Enter leaves search open');
  ok('fuzzy ranking: prefix, subsequence, channels before actions, no match');

  // ------------------------------------------------ duplicate names
  await search(b, 'lounge');
  list = (await rows(b)).filter((r) => r.name.toLowerCase() === 'lounge');
  assert.equal(list.length, 2);
  const textRow = list.find((r) => r.type === 'text'), voiceRow = list.find((r) => r.type === 'voice');
  assert.equal(textRow.meta, 'After Hours · Text channels');
  assert.equal(voiceRow.meta, 'After Hours · Voice channels · empty');
  for (const r of await rows(b)) if (r.type !== 'action') assert.ok(r.meta.startsWith('After Hours'), 'every place shows its server: ' + r.meta);
  ok('same-named channels show their server and section');

  // ------------------------------------------------------- > actions
  await search(b, '>');
  list = await rows(b);
  assert.ok(list.length >= 8 && list.every((r) => r.type === 'action' && r.group === 'All actions'), 'actions only');
  for (const r of list) assert.ok(r.kbd || r.slash || r.meta, 'every action shows its shortcut or command: ' + r.name);
  assert.equal(list.find((r) => r.name === 'Mute your microphone').kbd, 'Ctrl Shift M');
  assert.equal(list.find((r) => r.name === 'Open settings').kbd, 'Ctrl ,');
  const paletteKeys = Object.fromEntries(list.filter((r) => r.kid).map((r) => [r.kid, r.kbd]));
  await search(b, '>mute');
  s = await selected(b);
  assert.deepEqual([s.group, s.name], ['Actions', 'Mute your microphone']);
  assert.equal(await enterText(b), 'mute your microphone');
  assert.equal(await b.evaluate("!!document.querySelector('#palette-foot .pal-only')"), false, 'no "> actions only" hint inside > mode');
  ok('> shows actions only, each with its shortcut');

  // --------------------------------------------------- footer per row
  await search(b, 'mara');
  list = await rows(b);
  assert.equal(list[0].type, 'dm');
  assert.equal(await enterText(b), 'open your messages with Mara');
  await press(b, 'ArrowDown');
  assert.equal((await selected(b)).type, 'person');
  assert.equal(await enterText(b), 'message Mara');
  assert.match((await selected(b)).meta, /^After Hours · (online|offline)$/);
  await search(b, 'squad');
  assert.equal(await enterText(b), 'choose how to join Squad up · Join with mic preselected');
  assert.ok(await b.evaluate("!!document.querySelector('#palette-foot .pal-more')"), '→ actions for the room');
  ok('footer: text, DM, person, another room (saved choice named)');

  // ------------------------------------------------ → and Tab, ← back
  await press(b, 'ArrowRight');
  // The chip names the row and is the Back control (touch has no ←).
  assert.deepEqual(await b.evaluate(`[${q('#palette-scope')}.tagName, ${q('#palette-scope')}.textContent, ${q('#palette-scope')}.getAttribute('aria-label')]`), ['BUTTON', 'Squad up', 'Back to results from the actions for Squad up']);
  list = await rows(b);
  assert.deepEqual(list.map((r) => r.name).slice(0, 2), ['Show Squad up without joining', 'Join Squad up…']);
  assert.equal(list[0].group, 'Actions for Squad up');
  await press(b, 'ArrowLeft');
  assert.equal(await b.evaluate(q('#palette-scope') + '.hidden'), true);
  assert.equal((await selected(b)).name, 'Squad up', '← goes back to the row');
  await search(b, 'anno');
  await press(b, 'Tab');
  assert.equal(await b.evaluate(q('#palette-input') + '.value'), 'announcements', 'Tab completes the name');
  assert.equal(await b.evaluate('document.activeElement.id'), 'palette-input', 'focus stays in the box');
  assert.match((await selected(b)).meta, /muted/);
  ok('→ actions for a row, ← back, Tab completes');

  // ------------------------------------------------ Esc returns focus
  await closePalette(b);
  assert.equal(await b.evaluate('document.activeElement.id'), 'message', 'Esc returns to the composer');
  await b.evaluate(q('#jump') + '.focus()');
  await press(b, 'Enter');
  await waitFor(b, 'palette from the Jump box', q('#palette') + '.open');
  await closePalette(b);
  assert.equal(await b.evaluate('document.activeElement.id'), 'jump', 'Esc returns to the Jump box');
  ok('Esc closes and returns focus');

  // ---------------------------------------------- Enter: text channel
  await openPalette(b);
  await type(b, 'lfg');
  await press(b, 'Enter');
  await waitFor(b, '#lfg open', "!document.querySelector('#palette').open && document.querySelector('#channel-name').textContent === 'lfg'");
  assert.equal(await b.evaluate('document.activeElement.id'), 'message', 'Enter on a text channel lands in its composer');
  await openPalette(b);
  await type(b, 'announ');
  await press(b, 'Enter');
  await waitFor(b, '#announcements open', "!document.querySelector('#palette').open && document.querySelector('#channel-name').textContent === 'announcements'");
  await openPalette(b);
  list = await rows(b);
  const recents = list.filter((r) => r.group === 'Recent channels').map((r) => r.name);
  assert.equal(recents[0], 'lfg', 'the channel you were in last is recent first: ' + recents);
  assert.ok(!list.some((r) => r.name === 'announcements'), 'not the one you are in');
  assert.ok(!recents.includes('general') || !list.some((r) => r.group === 'Unread' && r.name === 'general'), 'a channel shows in one group only');
  const recent = JSON.parse(await b.evaluate(`localStorage.getItem(${JSON.stringify(profile)})`));
  assert.deepEqual(recent.slice(0, 2), [h.channels.announcements, h.channels.lfg]);
  ok('Enter opens a text channel; recents follow (per profile)');

  // ---------------------------------------------- Enter: action
  await search(b, '>deafen');
  await press(b, 'Enter');
  await waitFor(b, 'deafened', q('#me-deafen') + ".getAttribute('aria-pressed') === 'true'");
  assert.equal(await paletteOpen(b), false);
  await click(b, '#me-deafen');
  ok('Enter runs an action');

  // ------------------------------- Enter: another room (join prompt)
  await openPalette(b);
  await type(b, 'squad');
  await press(b, 'Enter');
  await waitFor(b, 'join prompt', "!!document.querySelector('.join-prompt')");
  assert.equal(await b.evaluate("document.activeElement?.dataset.action"), 'confirm-voice', 'saved choice (mic) preselected');
  assert.equal(await b.evaluate("document.querySelector('.media-call')?.textContent.includes('Voice connected') || false"), false, 'the microphone is not opened by Enter');
  await b.evaluate("[...document.querySelectorAll('.join-prompt button')].find((x) => x.textContent.startsWith('Cancel')).click()");
  await waitFor(b, 'prompt cancelled', "!document.querySelector('.join-prompt')");
  // Saved choice: listen only.
  await click(b, '#open-settings');
  await click(b, '[data-page=media]');
  await click(b, '#join-mode input[value="listen"]');
  await click(b, '#settings-close');
  await openPalette(b);
  await type(b, 'squad');
  assert.equal(await enterText(b), 'choose how to join Squad up · Listen only preselected');
  await press(b, 'Enter');
  await waitFor(b, 'join prompt (listen)', "!!document.querySelector('.join-prompt') && document.activeElement?.dataset.action === 'listen-only'");
  await b.evaluate("[...document.querySelectorAll('.join-prompt button')].find((x) => x.textContent.startsWith('Cancel')).click()");
  await waitFor(b, 'prompt cancelled', "!document.querySelector('.join-prompt')");
  await click(b, '#open-settings');
  await click(b, '[data-page=media]');
  await click(b, '#join-mode input[value="mic"]');
  await click(b, '#settings-close');
  ok('Enter on another room opens the join prompt with the saved choice focused');

  // ---------------------------------------- Enter: the room you are in
  await click(b, `#voice-room-${h.channels.lounge} [data-action=join-voice]`);
  await click(b, '.join-actions button:last-child');
  await waitFor(b, 'in voice', "document.querySelector('.media-call')?.textContent.includes('Voice connected')", 30000);
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  await waitFor(b, '#general', q('#channel-name') + ".textContent === 'general'");
  await openPalette(b);
  list = await rows(b);
  assert.ok(list.some((r) => r.group === 'Suggested · you are in Lounge' && r.name === 'Open the Lounge call'), 'suggested while in a call');
  await type(b, 'lo');
  s = await selected(b);
  assert.deepEqual([s.group, s.type, s.name, s.marks], ['Best match', 'voice', 'Lounge', ['Lo']], 'the room you are in wins the tie');
  assert.match(s.meta, /^After Hours · Voice channels · you’re here/);
  assert.equal(await enterText(b), 'open Lounge call');
  list = await rows(b);
  const sugg = list.filter((r) => r.group === 'Suggested · you are in Lounge').map((r) => r.name);
  // As the mockup: Open the Lounge call repeats the best match's Enter, so
  // only Go live and connection details are suggested here.
  assert.ok(sugg.includes('Show connection details') && !list.some((r) => r.name === 'Open the Lounge call'), 'suggestions for the room, labelled: ' + sugg);
  assert.ok(!list.some((r) => r.group === 'Actions' && sugg.includes(r.name)), 'a suggestion is never repeated as a match');
  await search(b, 'squad');
  assert.equal(await enterText(b), 'show Squad up · you stay in Lounge');
  await search(b, 'lo');
  await press(b, 'Enter');
  await waitFor(b, 'call open', "!document.querySelector('#palette').open && document.querySelector('#channel-name').textContent === 'Lounge' && document.querySelector('.media-call')?.textContent.includes('Voice connected')");
  assert.equal(await b.evaluate("document.querySelectorAll('.join-prompt').length"), 0, 'no second join');
  ok('Enter on the room you are in opens its call');

  // ------------------------------------------------ the ? sheet
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  await b.evaluate(q('#feed') + '.focus(); document.activeElement.blur()');
  await press(b, '?');
  await waitFor(b, 'sheet open', q('#shortcut-sheet') + '.open');
  const sheet = await b.evaluate(`(() => {
    const d = ${q('#shortcut-sheet')};
    return { name: document.getElementById(d.getAttribute('aria-labelledby'))?.textContent,
      groups: [...d.querySelectorAll('.keys .keys-g')].map((x) => x.textContent),
      rows: [...d.querySelectorAll('dd')].map((x) => x.querySelector('.keys-label').textContent),
      keys: Object.fromEntries([...d.querySelectorAll('.kbd[data-shortcut-id]')].map((k) => [k.dataset.shortcutId, k.textContent])),
      scope: Object.fromEntries([...d.querySelectorAll('dd')].map((x) => [x.dataset.id, x.querySelector('.keys-where')?.textContent || ''])),
      lists: [...d.querySelectorAll('dl')].every((l) => document.getElementById(l.getAttribute('aria-labelledby'))) };
  })()`);
  assert.equal(sheet.name, 'Keyboard shortcuts');
  // The mockup's card: its rows in its order (S W after Mark channel read,
  // WP17), no group labels (the S and W stream keys come with WP7).
  assert.deepEqual(sheet.groups, []);
  assert.deepEqual(sheet.rows, ['Jump to anything', 'Previous / next channel', 'Next unread channel', 'Close the open panel or popup', 'Mark channel read', 'Stream stats / stop watching', 'Mute', 'Deafen', 'Push to talk', 'Pop out / Theater / Fullscreen']);
  assert.deepEqual([sheet.keys.palette, sheet.keys['channel-prev'], sheet.keys['channel-next'], sheet.keys['unread-next'], sheet.keys.close, sheet.keys['mark-read'], sheet.keys.mute, sheet.keys.ptt],
    ['Ctrl K', 'Alt ↑', 'Alt ↓', 'Alt Shift ↓', 'Esc', 'Shift Esc', 'Ctrl Shift M', 'V']);
  assert.equal(sheet.scope.mute, '(global in the Windows app)');
  assert.equal(sheet.scope.ptt, '(web; Right Alt in the app)');
  assert.equal(sheet.scope.palette, '', 'plain "in the app" says nothing');
  assert.ok(sheet.lists);
  // One registry: every key the palette shows is the sheet's.
  const shared = Object.keys(paletteKeys).filter((id) => id in sheet.keys);
  assert.ok(shared.length >= 6, 'palette and sheet share keys: ' + shared);
  for (const id of shared) assert.equal(paletteKeys[id], sheet.keys[id], 'same key for ' + id);
  await press(b, 'Escape');
  await waitFor(b, 'sheet closed', '!' + q('#shortcut-sheet') + '.open');
  // Opened with nothing focused: focus is never left on the page body (work
  // package 5's focus manager), so it goes to the order's end, the composer,
  // where ? types. From nothing focused again, ? opens the sheet again.
  await waitFor(b, 'focus on the composer', "document.activeElement?.id === 'message'");
  await b.evaluate('document.activeElement.blur()');
  await press(b, '?');
  await waitFor(b, 'sheet again', q('#shortcut-sheet') + '.open');
  await press(b, '?');
  await waitFor(b, '? closes it', '!' + q('#shortcut-sheet') + '.open');
  await b.evaluate(q('#message') + ".focus(); document.querySelector('#message').value = ''");
  await press(b, '?');
  await wait(200);
  assert.equal(await b.evaluate(q('#shortcut-sheet') + '.open'), false, '? types inside the composer');
  assert.equal(await b.evaluate(q('#message') + '.value'), '?');
  await b.evaluate(`(() => { const m = ${q('#message')}; m.value = ''; m.dispatchEvent(new Event('input')); })()`);
  ok('? sheet: the mockup’s rows, scoped, same keys as the palette, not from a text field');

  // ------------------------------------------------ Alt ↑ ↓, Alt Shift ↓
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  await press(b, 'ArrowDown', { alt: true });
  await waitFor(b, 'next channel', q('#channel-name') + ".textContent === 'clips'");
  await press(b, 'ArrowUp', { alt: true });
  await waitFor(b, 'previous channel', q('#channel-name') + ".textContent === 'general'");
  await press(b, 'ArrowDown', { alt: true, shift: true });
  await waitFor(b, 'next unread', q('#channel-name') + ".textContent === 'clips'");
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  ok('Alt ↑ / ↓ and Alt Shift ↓ move through the sidebar');

  // ------------------------------------------------------- keybinds
  await press(b, ',', { ctrl: true });
  await waitFor(b, 'settings', q('#settings-editor') + '.open');
  await click(b, '[data-page=keybinds]');
  await waitFor(b, 'keybinds page', q('[data-settings=keybinds]') + '.checkVisibility() && !!document.querySelector(\'[data-record="palette"]\')');
  const kb = await b.evaluate(`[...document.querySelectorAll('.kbrow-wrap')].map((w) => ({ id: w.dataset.id, name: w.querySelector('.kb-name').textContent, key: w.querySelector('.kb-key')?.textContent, where: w.querySelector('.scope')?.textContent, label: w.querySelector('.kb-key')?.getAttribute('aria-label') }))`);
  assert.deepEqual(kb.find((r) => r.id === 'mute'), { id: 'mute', name: 'Mute', key: 'Ctrl Shift M', where: 'in app', label: 'Mute: Ctrl Shift M. Change' });
  assert.ok(kb.every((r) => r.label && r.where), 'every row names its key and where it works');
  const recordKey = async (id) => {
    await b.evaluate(`document.querySelector('[data-record="${id}"]').focus()`);
    await press(b, 'Enter');
    await waitFor(b, 'recording ' + id, `document.querySelector('[data-record="${id}"] .rec')?.textContent === 'Press a key…' && document.activeElement?.dataset.record === '${id}'`);
  };
  const synth = (init) => b.evaluate(`document.activeElement.dispatchEvent(new KeyboardEvent('keydown', ${JSON.stringify({ bubbles: true, cancelable: true, ...init })}))`);
  // Esc cancels recording and leaves Settings open.
  await recordKey('palette');
  await press(b, 'Escape');
  await waitFor(b, 'cancelled', `!document.querySelector('[data-record="palette"] .rec')`);
  assert.equal(await b.evaluate(q('#settings-editor') + '.open'), true, 'Esc while recording does not close Settings');
  // Browser-reserved keys (a page never receives these, so they are sent as events).
  for (const [init, title] of [
    [{ key: 'w', code: 'KeyW', ctrlKey: true }, 'Ctrl W closes the browser tab'],
    [{ key: 'Tab', code: 'Tab', ctrlKey: true }, 'Ctrl Tab switches browser tabs'],
    [{ key: 'F5', code: 'F5' }, 'F5 reloads the page'],
    [{ key: 'I', code: 'KeyI', ctrlKey: true, shiftKey: true }, 'Ctrl Shift I opens the browser’s developer tools'],
  ]) {
    await recordKey('palette');
    await synth(init);
    await waitFor(b, 'reserved warning', "!!document.querySelector('.kb-warn[role=alert]')");
    assert.equal(await b.evaluate("document.querySelector('.kb-warn b').textContent"), title);
    assert.match(await b.evaluate("document.querySelector('.kb-warn .t').textContent"), /Pick another combination\.$/);
    // As drawn: the row keeps recording under its warning; Esc ends both.
    assert.equal(await b.evaluate(`document.querySelector('[data-record="palette"]').textContent`), 'Press a key…', 'still recording');
    await press(b, 'Escape');
    await waitFor(b, 'cancelled', "!document.querySelector('.kb-warn')");
    assert.equal(await b.evaluate(`document.querySelector('[data-record="palette"]').textContent`), 'Ctrl K', 'the old key stays');
  }
  ok('reserved browser keys are refused with a reason');
  // A duplicate: offered, not forced.
  await recordKey('palette');
  await press(b, 'm', { ctrl: true, shift: true });
  await waitFor(b, 'duplicate warning', "document.querySelector('.kb-warn b')?.textContent === 'Ctrl Shift M is already mute'");
  await b.evaluate("[...document.querySelectorAll('.kb-warn button')].find((x) => x.textContent === 'Keep both as they were').click()");
  assert.equal(await b.evaluate(`document.querySelector('[data-record="palette"]').textContent`), 'Ctrl K');
  assert.equal(await b.evaluate(`document.querySelector('[data-record="mute"]').textContent`), 'Ctrl Shift M');
  // Push to talk takes one plain key.
  await recordKey('ptt');
  await press(b, 'b', { ctrl: true });
  await waitFor(b, 'single-key warning', "document.querySelector('.kb-warn b')?.textContent === 'Push to talk takes one key'");
  // A fixed key.
  await recordKey('mark-read');
  await press(b, 'Enter');
  await waitFor(b, 'fixed warning', "document.querySelector('.kb-warn b')?.textContent === 'Enter is already send'");
  ok('duplicates, a fixed key and push to talk’s single key are warned about');
  // A real rebind: Alt J opens the palette, Alt M mutes.
  await recordKey('palette');
  await press(b, 'j', { alt: true });
  await waitFor(b, 'palette rebound', `document.querySelector('[data-record="palette"]').textContent === 'Alt J'`);
  assert.equal(await b.evaluate('document.activeElement?.dataset.record'), 'palette', 'focus stays on the row');
  await waitFor(b, 'announced', q('#keybinds-status') + ".textContent === 'Jump to anything is now Alt J.'");
  assert.equal(await b.evaluate(q('#jump .kbd') + '.textContent'), 'Alt J', 'hints follow at once');
  await recordKey('mute');
  await press(b, 'm', { alt: true });
  await waitFor(b, 'mute rebound', `document.querySelector('[data-record="mute"]').textContent === 'Alt M'`);
  assert.equal(await b.evaluate(`!!document.querySelector('.kbrow-wrap[data-id="mute"] .kb-default')`), true, 'a reset button appears');
  // A duplicate taken over.
  await recordKey('deafen');
  await press(b, 'm', { alt: true });
  await waitFor(b, 'duplicate of the new key', "document.querySelector('.kb-warn b')?.textContent === 'Alt M is already mute'");
  await b.evaluate("document.querySelector('.kb-warn [data-action=replace]').click()");
  await waitFor(b, 'replaced', `document.querySelector('[data-record="deafen"]').textContent === 'Alt M' && document.querySelector('[data-record="mute"]').textContent === 'No key'`);
  await recordKey('mute');
  await press(b, 'm', { alt: true, shift: true });
  await waitFor(b, 'mute on Alt Shift M', `document.querySelector('[data-record="mute"]').textContent === 'Alt Shift M'`);
  await click(b, '#settings-close');
  await waitFor(b, 'settings closed', '!' + q('#settings-editor') + '.open');
  await press(b, 'k', { ctrl: true });
  await wait(200);
  assert.equal(await paletteOpen(b), false, 'Ctrl K no longer opens it');
  await press(b, 'j', { alt: true });
  await waitFor(b, 'Alt J opens the palette', q('#palette') + '.open');
  await search(b, '>mute');
  assert.equal((await rows(b)).find((r) => r.kid === 'mute')?.kbd, 'Alt Shift M', 'the palette shows the new key');
  await closePalette(b);
  const muted = () => b.evaluate(q('#me-mute') + ".getAttribute('aria-pressed')");
  const before = await muted();
  await press(b, 'm', { alt: true, shift: true });
  await waitFor(b, 'Alt Shift M toggles mute', `${q('#me-mute')}.getAttribute('aria-pressed') !== ${JSON.stringify(before)}`);
  await press(b, 'm', { alt: true, shift: true });
  await waitFor(b, 'and back', `${q('#me-mute')}.getAttribute('aria-pressed') === ${JSON.stringify(before)}`);
  ok('a rebound key works at once (palette and mute)');

  // ------------------------------------------------ across a reload
  await signIn();
  assert.equal(await b.evaluate(q('#jump .kbd') + '.textContent'), 'Alt J');
  assert.equal(await b.evaluate(q('#me-mute') + '.title'), 'Mute');
  assert.equal(await b.evaluate(q('#jump .kbd') + '.checkVisibility()'), false);
  await click(b, '#open-settings');
  await click(b, '[data-page=accessibility]');
  await click(b, '#shortcut-hints');
  assert.equal(await b.evaluate(q('#me-mute') + '.title'), 'Mute (Alt Shift M)');
  await click(b, '#shortcut-hints');
  assert.equal(await b.evaluate(q('#me-mute') + '.title'), 'Mute');
  await click(b, '#settings-close');
  await press(b, 'j', { alt: true });
  await waitFor(b, 'Alt J after a reload', q('#palette') + '.open');
  await closePalette(b);
  // Focus went to the composer (opened with nothing focused, see the ? sheet).
  await b.evaluate('document.activeElement.blur()');
  await press(b, '?');
  await waitFor(b, 'sheet', q('#shortcut-sheet') + '.open');
  assert.equal(await b.evaluate(`document.querySelector('#shortcut-sheet .kbd[data-shortcut-id="palette"]').textContent`), 'Alt J', 'the sheet follows');
  await click(b, '#shortcut-sheet-edit');
  await waitFor(b, 'keybinds from the sheet', q('[data-settings=keybinds]') + '.checkVisibility()');
  assert.equal(await b.evaluate(`document.querySelector('[data-record="palette"]').textContent`), 'Alt J');
  await click(b, '.kb-reset-all');
  await waitFor(b, 'defaults', `document.querySelector('[data-record="palette"]').textContent === 'Ctrl K' && document.querySelector('[data-record="mute"]').textContent === 'Ctrl Shift M'`);
  await click(b, '#settings-close');
  assert.equal(await b.evaluate(q('#jump .kbd') + '.textContent'), 'Ctrl K');
  ok('bindings persist across a reload; Reset all restores the defaults');

  // ------------------------------------------------ phone, 390 × 844
  await size(b, 390, 844);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await waitFor(b, 'phone layout', "document.body.dataset.layout === 'phone'");
  await click(b, '#nav-toggle');
  await waitFor(b, 'drawer', "document.body.dataset.navOpen === 'true'");
  await b.evaluate(q('#jump') + '.focus()');
  await click(b, '#jump');
  await waitFor(b, 'palette on the phone', q('#palette') + '.open');
  const phone = await b.evaluate(`(() => {
    // Layout sizes (offset*): the opening animation scales the box briefly.
    const d = ${q('#palette')}, c = ${q('#palette .pal-close')};
    const rows = [...document.querySelectorAll('#palette [role=option]')].map((r) => r.offsetHeight);
    // The Esc chip's tap target reaches 22 px each way from its middle.
    const r = c.getBoundingClientRect(), x = r.left + r.width / 2, y = r.top + r.height / 2;
    const hit = [[x - 20, y], [x + 20, y], [x, y - 20], [x, y + 20]].every(([px, py]) => document.elementFromPoint(px, py) === c);
    return { w: d.offsetWidth, h: d.offsetHeight, top: d.offsetTop, hit, minRow: Math.min(...rows), rows: rows.length };
  })()`);
  // The mockup's phone card spans the screen (0–390) at 110 px.
  assert.ok(phone.w === 390 && phone.h < 844 - 110 && Math.abs(phone.top - 110) <= 2, 'the mockup’s card at 110 px: ' + JSON.stringify(phone));
  assert.ok(phone.hit, 'the Esc chip is a 44 px target');
  assert.ok(phone.rows > 0 && phone.minRow >= 44, 'rows are 44 px targets: ' + phone.minRow);
  await click(b, '#palette .pal-close');
  await waitFor(b, 'closed on the phone', '!' + q('#palette') + '.open');
  assert.equal(await b.evaluate('document.activeElement.id'), 'jump', 'focus back on the Jump box in the drawer');
  await click(b, '#jump');
  await waitFor(b, 'palette again', q('#palette') + '.open');
  await type(b, 'lfg');
  await press(b, 'Enter');
  await waitFor(b, 'phone: #lfg, drawer closed', "document.querySelector('#channel-name').textContent === 'lfg' && document.body.dataset.navOpen === 'false'");
  ok('phone: the palette card, 44 px rows and Esc chip, Enter closes the drawer');
  await size(b, 1440, 900);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: false });

  // ------------------------------------- Windows app (stand-in bridge)
  const win = await launchBrowser({ label: 'palette-desktop', disableGpu: true });
  browsers.push(win);
  await size(win, 1240, 800);
  await win.send('Page.addScriptToEvaluateOnNewDocument', {
    source: `window.desktopCalls = [];
      window.HOOK_REASON = "Windows did not install Noise's keyboard hook, so global keys cannot work";
      window.desktopPrefs = { minimizeToTray: true, launchOnStartup: false, globalHotkeys: true, pttEnabled: true, pttVk: 165, pttLabel: 'Right Alt', muteVk: 77, muteMods: 3, muteLabel: 'Ctrl Shift M', deafenVk: 68, deafenMods: 3, deafenLabel: 'Ctrl Shift D' };
      window.pickedHotkey = { vk: 75, mods: 4, label: 'Alt K' };
      window.__noiseDesktop = { platform: 'windows',
        getState: async () => ({ version: 'test', servers: [], nativeShareAvailable: false, prefs: { ...window.desktopPrefs } }),
        setPrefs: async (p) => { window.desktopCalls.push(['setPrefs', p]); if (window.refuseHotkey && ('muteVk' in p || 'deafenVk' in p)) throw Error(window.HOOK_REASON); for (const id of ['mute', 'deafen']) if (p[id + 'Vk'] === 27) throw Error('Esc cannot be the global ' + id + ' key'); Object.assign(window.desktopPrefs, p); for (const id of ['mute', 'deafen']) if (id + 'Vk' in p) window.desktopPrefs[id + 'Label'] = p[id + 'Vk'] === 75 ? 'Alt K' : p[id + 'Vk'] === 76 ? 'Alt L' : 'Ctrl Shift ' + (id === 'mute' ? 'M' : 'D'); return { ...window.desktopPrefs }; },
        captureHotkey: async (opts) => { window.desktopCalls.push(['captureHotkey', opts]); if (window.captureError) throw Error(window.captureError); if (window.deferCapture) return new Promise((resolve, reject) => { window.resolveCapture = resolve; window.rejectCapture = reject; }); return window.pickedHotkey; },
        cancelCaptureHotkey: async () => { window.desktopCalls.push(['cancelCaptureHotkey']); },
        capturePttKey: async () => { window.desktopCalls.push(['capturePttKey']); return { vk: 5, label: 'Mouse 4' }; },
        invoke: async (cmd) => (cmd === 'captionStyle' ? { custom: true } : true) };`,
  });
  await win.navigate(h.signInUrl('jamie'));
  await waitFor(win, 'desktop signed in', "!document.querySelector('#panes').hidden && document.querySelector('#feed').textContent.includes('joining after Mara')", 30000);
  // The global mute key while Noise has focus: the WebView2 keeps the key
  // from the app's hook, so the page toggles mute itself, once per press
  // (rc.3 F-02; the dedupe against the hook is in test-desktop-keys.mjs).
  const winMuted = await win.evaluate(q('#me-mute') + ".getAttribute('aria-pressed')");
  await press(win, 'm', { ctrl: true, shift: true });
  await wait(200);
  assert.notEqual(await win.evaluate(q('#me-mute') + ".getAttribute('aria-pressed')"), winMuted, 'Ctrl Shift M toggles mute in Noise for Windows');
  await wait(600);
  await press(win, 'm', { ctrl: true, shift: true });
  await wait(200);
  assert.equal(await win.evaluate(q('#me-mute') + ".getAttribute('aria-pressed')"), winMuted, 'a second press toggles it back');
  await win.evaluate(q('#feed') + '.focus(); document.activeElement.blur()');
  await press(win, '?');
  await waitFor(win, 'desktop sheet', q('#shortcut-sheet') + '.open');
  const wsheet = await win.evaluate(`Object.fromEntries([...document.querySelectorAll('#shortcut-sheet dd')].map((x) => [x.dataset.id, x.querySelector('.keys-where')?.textContent || '']))`);
  assert.equal(wsheet.mute, '(global)');
  assert.equal(wsheet.deafen, '(global)');
  assert.equal(wsheet.ptt, '(web; Right Alt in the app)', 'the mockup’s words');
  await press(win, 'Escape');
  await press(win, ',', { ctrl: true });
  await waitFor(win, 'desktop settings', q('#settings-editor') + '.open');
  await click(win, '[data-page=keybinds]');
  await waitFor(win, 'desktop keybinds', "!!document.querySelector('#kb-ptt-global')");
  const wkb = await win.evaluate(`(() => {
    const row = (id) => document.querySelector('.kbrow-wrap[data-id="' + id + '"]');
    return { muteKey: row('mute').querySelector('.k .kbd').textContent, muteButton: !!row('mute').querySelector('.kb-key'), muteScope: row('mute').querySelector('.scope').textContent,
      muteNote: row('mute').querySelector('.kb-note')?.textContent, ptt: document.querySelector('#kb-ptt-global').textContent };
  })()`);
  assert.deepEqual(wkb, { muteKey: 'Ctrl Shift M', muteButton: true, muteScope: 'global', ptt: 'Right Alt' });
  await click(win, '#kb-ptt-global');
  await waitFor(win, 'global PTT recorded', `document.querySelector('#kb-ptt-global')?.textContent === 'Mouse 4'`);
  assert.equal(await win.evaluate(q('#desktop-ptt-key') + '.textContent'), 'Mouse 4', 'Settings › Windows app shows the same key');
  assert.deepEqual(await win.evaluate('window.desktopCalls.map((c) => c[0])'), ['capturePttKey', 'setPrefs']);
  assert.deepEqual(await win.evaluate('window.desktopCalls[1][1]'), { pttVk: 5, pttLabel: 'Mouse 4' });
  await win.evaluate('window.captureError = window.HOOK_REASON');
  await click(win, '#binding-mute');
  await waitFor(win, 'capture rejection', `document.querySelector('.kbrow-wrap[data-id="mute"] [role=alert]')?.textContent.includes('keyboard hook')`);
  assert.equal(await win.evaluate(`document.querySelector('#binding-mute').textContent`), 'Ctrl Shift M');
  assert.equal(await win.evaluate(`window.desktopCalls.at(-1)[0]`), 'captureHotkey');
  await win.evaluate('window.captureError = null');
  await click(win, '#binding-mute');
  await waitFor(win, 'global mute saved', `document.querySelector('#binding-mute')?.textContent === 'Alt K'`);
  assert.deepEqual(await win.evaluate('window.desktopCalls.slice(-2)'), [['captureHotkey', { allowModifiers: true }], ['setPrefs', { muteVk: 75, muteMods: 4 }]]);
  await win.evaluate('window.refuseHotkey = true; window.pickedHotkey = { vk: 76, mods: 4, label: "Alt L" }');
  await click(win, '#binding-mute');
  await waitFor(win, 'global mute refusal', `document.querySelector('.kbrow-wrap[data-id="mute"]')?.textContent.includes('keyboard hook')`);
  assert.equal(await win.evaluate(`document.querySelector('#binding-mute').textContent`), 'Alt K');
  await win.evaluate('window.refuseHotkey = false; window.pickedHotkey = { vk: 75, mods: 4, label: "Alt K" }');
  await click(win, '.kbrow-wrap[data-id="mute"] [data-ctl="reset:mute"]');
  await waitFor(win, 'global mute reset', `document.querySelector('#binding-mute')?.textContent === 'Ctrl Shift M'`);
  assert.deepEqual(await win.evaluate('window.desktopCalls.at(-1)[1]'), { muteVk: 77, muteMods: 3 });
  await click(win, '#binding-mute');
  await waitFor(win, 'global mute rebound', `document.querySelector('#binding-mute')?.textContent === 'Alt K'`);
  await win.evaluate('window.pickedHotkey = { vk: 76, mods: 4, label: "Alt L" }');
  await click(win, '#binding-deafen');
  await waitFor(win, 'deafen captured', `document.querySelector('#binding-deafen')?.textContent === 'Alt L'`);
  assert.deepEqual(await win.evaluate('window.desktopCalls.at(-1)[1]'), { deafenVk: 76, deafenMods: 4 });
  await win.evaluate('window.refuseHotkey = true');
  await click(win, '#binding-deafen');
  await waitFor(win, 'deafen refused', `document.querySelector('.kbrow-wrap[data-id="deafen"] [role=alert]')?.textContent.includes('keyboard hook')`);
  assert.equal(await win.evaluate(`document.querySelector('#binding-deafen').textContent`), 'Alt L');
  await win.evaluate('window.refuseHotkey = false');
  await click(win, '.kbrow-wrap[data-id="deafen"] [data-ctl="reset:deafen"]');
  await waitFor(win, 'deafen reset', `document.querySelector('#binding-deafen')?.textContent === 'Ctrl Shift D'`);
  assert.deepEqual(await win.evaluate('window.desktopCalls.at(-1)[1]'), { deafenVk: 68, deafenMods: 3 });
  await win.evaluate('window.deferCapture = true');
  await click(win, '#binding-mute');
  await waitFor(win, 'capture pending', `!!window.resolveCapture`);
  await win.evaluate(`window.dispatchEvent(new Event('noise:keyboard-layout'))`);
  assert.match(await win.evaluate(`document.querySelector('#binding-mute').textContent`), /Press a key/);
  await win.evaluate(`document.querySelector('#binding-mute').focus()`);
  await press(win, 'Enter');
  assert.equal(await win.evaluate(`window.desktopCalls.filter(c => c[0] === 'captureHotkey').length`), 7, 'redraw cannot start another capture');
  await click(win, '[data-page=media]');
  await win.evaluate(`window.resolveCapture({ vk: 76, mods: 4, label: 'Alt L' }); window.deferCapture = false`);
  await wait(100);
  assert.equal(await win.evaluate(`window.desktopCalls.at(-1)[0]`), 'cancelCaptureHotkey');
  await click(win, '[data-page=keybinds]');
  await win.evaluate('window.deferCapture = true; window.resolveCapture = null');
  await click(win, '#binding-mute');
  await waitFor(win, 'capture pending before close', `!!window.resolveCapture`);
  await click(win, '#settings-close');
  await win.evaluate(`window.resolveCapture({ vk: 76, mods: 4, label: 'Alt L' }); window.deferCapture = false`);
  await wait(100);
  assert.equal(await win.evaluate(`window.desktopCalls.at(-1)[0]`), 'cancelCaptureHotkey', 'closing cancels and prevents a save');
  await press(win, ',', { ctrl: true });
  await waitFor(win, 'settings reopened', q('#settings-editor') + '.open');
  await click(win, '[data-page=keybinds]');
  await win.evaluate('window.deferCapture = true; window.resolveCapture = null; window.rejectCapture = null');
  await click(win, '#binding-mute');
  await waitFor(win, 'capture pending again', `!!window.rejectCapture`);
  await win.evaluate(`window.rejectCapture(Error('Cancelled')); window.deferCapture = false`);
  await press(win, 'Escape');
  assert.equal(await win.evaluate(q('#settings-editor') + '.open'), true, 'capture Escape does not close Settings');
  // A modified Esc is not a cancel: the app records Shift Esc and refuses it with its reason.
  await win.evaluate('window.deferCapture = true; window.resolveCapture = null');
  await click(win, '#binding-mute');
  await waitFor(win, 'capture pending for Shift Esc', `!!window.resolveCapture`);
  const callsBeforeShiftEsc = await win.evaluate('window.desktopCalls.length');
  await press(win, 'Escape', { shift: true });
  assert.match(await win.evaluate(`document.querySelector('#binding-mute').textContent`), /Press a key/, 'Shift Esc keeps recording');
  assert.equal(await win.evaluate('window.desktopCalls.length'), callsBeforeShiftEsc, 'Shift Esc does not cancel the capture');
  await win.evaluate(`window.resolveCapture({ vk: 27, mods: 2, label: 'Shift Esc' }); window.deferCapture = false`);
  await waitFor(win, 'Shift Esc refused', `document.querySelector('.kbrow-wrap[data-id="mute"] [role=alert]')?.textContent.includes('Esc cannot be the global mute key')`);
  assert.equal(await win.evaluate(`document.querySelector('#binding-mute').textContent`), 'Alt K');
  assert.equal(await win.evaluate(q('#settings-editor') + '.open'), true, 'Shift Esc does not close Settings');
  await press(win, 'Escape');
  await waitFor(win, 'desktop settings closed', `!document.querySelector('#settings-editor').open`);
  await win.evaluate(q('#feed') + '.focus(); document.activeElement.blur()');
  await press(win, '?');
  await waitFor(win, 'sheet after rebind', q('#shortcut-sheet') + '.open');
  assert.match(await win.evaluate(`document.querySelector('#shortcut-sheet dt[data-id="mute"]').textContent`), /Alt K/);
  await press(win, 'Escape');
  const muteBefore = await win.evaluate(q('#me-mute') + ".getAttribute('aria-pressed')");
  await win.evaluate(`import(new URL('shortcuts.mjs', document.querySelector('script[src*=app]').src).href).then(k => k.setBinding('palette', 'Alt+K'))`);
  await press(win, 'k', { alt: true });
  assert.equal(await win.evaluate(q('#palette') + '.open'), false, 'new global key is not taken by an in-app action that uses it');
  // With Noise in front the page acts on the new global key itself (rc.3 F-02).
  await waitFor(win, 'new global mute key works in the app', q('#me-mute') + ".getAttribute('aria-pressed') !== " + JSON.stringify(muteBefore));
  await press(win, 'm', { ctrl: true, shift: true });
  await waitFor(win, 'old in-app mute works', q('#me-mute') + ".getAttribute('aria-pressed') === " + JSON.stringify(muteBefore));
  await press(win, ',', { ctrl: true });
  await waitFor(win, 'desktop settings again', q('#settings-editor') + '.open');
  await click(win, '[data-page=keybinds]');
  // Duplicating the app's global key is refused.
  await win.evaluate(`document.querySelector('[data-record="palette"]').focus()`);
  await press(win, 'Enter');
  await press(win, 'd', { ctrl: true, shift: true });
  await waitFor(win, 'global key conflict', "document.querySelector('.kb-warn b')?.textContent === 'Ctrl Shift D is the Windows app’s global deafen key'");
  ok('Windows app: global mute, deafen and push to talk shown and recorded through the bridge; global rebinding supported');

  const startup = await launchBrowser({ label: 'palette-startup', disableGpu: true });
  browsers.push(startup);
  await startup.send('Page.addScriptToEvaluateOnNewDocument', { source: `
    try { localStorage.setItem('noise.desktop.globalKeys.v1', JSON.stringify({ globalHotkeys: true, muteVk: 75, muteMods: 4, deafenVk: 68, deafenMods: 3 })); } catch {}
    window.__noiseDesktop = { platform: 'windows',
      getState: () => new Promise(resolve => { window.releasePrefs = () => resolve({ prefs: { globalHotkeys: true, muteVk: 75, muteMods: 4, muteLabel: 'Alt K', deafenVk: 68, deafenMods: 3, deafenLabel: 'Ctrl Shift D' } }); }),
      invoke: async () => true };
  ` });
  await startup.navigate(h.signInUrl('jamie'));
  await waitFor(startup, 'startup signed in', `!document.querySelector('#panes').hidden && !!window.releasePrefs`, 30000);
  const startupMute = await startup.evaluate(q('#me-mute') + `.getAttribute('aria-pressed')`);
  await press(startup, 'm', { ctrl: true, shift: true });
  await waitFor(startup, 'old mute while prefs pending', q('#me-mute') + `.getAttribute('aria-pressed') !== ` + JSON.stringify(startupMute));
  // The saved global Alt K is the hook's before getState answers: an in-app action on Alt K must not also fire.
  await startup.evaluate(`import(new URL('shortcuts.mjs', document.querySelector('script[src*=app]').src).href).then(k => k.setBinding('palette', 'Alt+K'))`);
  await press(startup, 'k', { alt: true });
  await wait(150);
  assert.equal(await startup.evaluate(q('#palette') + '.open'), false, 'the saved global key is skipped while prefs are pending');
  await startup.evaluate('window.releasePrefs()');
  await wait(200);
  await startup.evaluate(`import(new URL('shortcuts.mjs', document.querySelector('script[src*=app]').src).href).then(k => k.setBinding('palette', 'Alt+K'))`);
  await press(startup, 'k', { alt: true });
  assert.equal(await startup.evaluate(q('#palette') + '.open'), false, 'saved global binding is skipped after prefs load');
  const errors = [...b.pageErrors, ...win.pageErrors, ...startup.pageErrors];
  assert.deepEqual(errors, [], 'no page errors');
  console.log(`palette: ${checks} groups of checks passed`);
} finally {
  for (const b of browsers) await b.close().catch(() => {});
  await h.close();
}
