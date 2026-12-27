// Edge cases of the command palette, shortcut sheet, keybinds and the one
// in-app key rule (UX work package 9, review rounds 2–8), headless, on the
// dev-ui harness. Each check starts from a fresh page and runs on its own,
// so one failure does not hide the others; the run lists every check as
// ok or FAIL and exits non-zero when any failed.
//
//   1. Push to talk follows the in-app key rule: not under Settings (a
//      modal dialog), not with Space on a button; it works outside both.
//   2. No two actions share a key: reset asks when the default is taken
//      (use it here, or cancel), and a stored duplicate is repaired on load.
//   3. Tab while recording cancels and moves focus on from the recorder;
//      editing keys (Ctrl A) are refused as bindings, and a stored one is
//      dropped, so Select all still works in the composer.
//   4. Esc from a palette opened inside a message's More menu returns focus
//      to the More button (the menu closed); Ctrl K inside the palette
//      selects the query.
//   5. A live unread change keeps the selected row.
//   6. Fuzzy matching: optimal subsequence, accents folded, highlights on
//      the original text; action labels rank before keyword aliases.
//   7. Tab completion keeps the row; an unavailable action is listed with
//      why and Enter does nothing.
//   8. aria-expanded follows the listbox, a polite live region speaks the
//      results; touch rows have a 44 px actions button; the recorder is at
//      least 44 px wide.
//   9. The shortcut sheet is the mockup's compact card.
//   minor: the search icon's colour, the "Open call" row's location.
//
// Round 3:
//  1b. Push to talk is the exact binding: Shift G is not G; the key
//      that started it holds it (another key's keyup does not release).
//  10. A select owns its arrows: Alt ↓ on the Microphone select does not
//      change the room.
//  11. Keys are named by what the layout types: Dvorak's Ctrl C (key c on
//      the physical I) is Copy, not a binding of Ctrl I; its Ctrl I opens it.
//  12. Fixed keys go through the gate: a composing Esc does not close the
//      phone drawer.
//  13. A plain-key palette binding types into the palette's query.
//  14. Unavailable actions follow the media state while the palette is
//      open; 14b. availability is decided again at Enter.
//  15. Another tab's change updates an open keybinds warning; 15b. Use it
//      here re-reads the holder and asks again if it moved.
//  16. Focus returns to a popover's opener (Microphone select in Voice
//      controls, Ctrl K, Esc); 16b. Esc while recording keeps the recorder.
//  17. On a phone the sheet is a rounded card; 17b. the palette is a card
//      (round 5: as drawn) and its Esc chip is in the Tab cycle.
//
// Round 4:
//  18. A key freed in another tab: the warning says so and Use it takes it
//      at once; 18b. the same when the other tab's event has not come yet.
//  19. The recorder ignores an input method's keys (composing Esc, 229,
//      Process) and keeps listening.
//  20. AltGr typing a character (German AltGr Q, "@") is refused by the
//      recorder; 20b. a stored Ctrl Alt @ never fires on it in the composer.
//  21. Ctrl Shift →, Shift →, Alt →, Ctrl Backspace and Shift ← edit the
//      query; only plain → and ← enter and leave a row's actions.
//  22. "s" highlights the s of every place it finds (a channel "news").
//  23. A change in another tab keeps focus on the same key button.
//  24. A 64-character channel name in the scope chip is cut short; the
//      query keeps its width and Close stays in the palette (1440, 820, 390).
//  25. A row's Actions button is a named button outside the listbox (round
//      5: the footer's), in the accessibility tree, out of the Tab order.
//  26. Every aria id reference in the palette, sheet and Keybinds resolves.
//  27. Tab while holding push to talk on its button keeps it held.
//
// Round 5:
//  28. A refused AltGr key stays refused when another tab changes the keys.
//  29. The palette query's Ctrl K goes through the gate: an IME's Ctrl
//      Process, 29b. AltGr's "@" under a stored Ctrl Alt @, 29c. Alt ↓
//      bound to the palette (the box owns its arrows) do not select it.
//  30. Composing keys (isComposing, 229, Process, Unidentified) replayed
//      through every handler: the page, the palette, the sheet, Keybinds
//      recording, a call; 30b. the sheet ignores a composing ?, Hold to
//      talk a composing Space (real CDP keys).
//  31. A macOS Option dead key fires no binding in the composer; the
//      recorder refuses it.
//  32. Focus on Keep both stays when another tab changes a key; 32b. Reset
//      all hands focus to the first key.
//  33. The listbox holds only groups and options (Chromium's tree); the
//      Actions for <row> button is outside it.
//  34. Touch: the scope chip is a Back button to the same query, row and
//      scroll.
//  35. A 64-character result keeps the footer inside the palette.
//  36. The mockup's palette: no focus rule; on a phone a rounded card at
//      110 px with four hints, an Esc chip and backdrop that close it;
//      36b. it fits above an on-screen keyboard and its results scroll.
//  37. The mockup's sheet: its rows, about 346 × 308, All keybinds, no
//      scroll at 820 × 560; 37b. a refused key's warning stands under the
//      row, which keeps recording.
//
// Round 6:
//  38. Esc that ends an IME composition (trusted Input.imeSetComposition)
//      leaves the palette open; the next Esc closes it.
//  39. AltGr Q "@" (trusted, no layout map) types into the composer under a
//      stored Ctrl Alt @ (dropped on load); 39b. AltGr 8 "[" with a German
//      map opens nothing outside a text field and types "[" in one, while
//      Ctrl Alt [ on its own key still works; 39c. the recorder takes
//      Firefox's Ctrl Alt ; with AltGraph and no map.
//  40. Focus on another option (CDP DOM.focus, as a screen reader moves
//      it) makes it the active result; the footer's Actions follow.
//  41. A live redraw keeps focus on every palette, sheet and Keybinds
//      control.
//  42. A conflict changed by another tab focuses the new Use it here, and
//      Enter confirms it.
//  43. Visual viewports of 175, 250 and 400 px keep the query, Esc and two
//      rows; the footer is whole or gone; 43b. a 2x pinch zoom too.
//  44. Phone, as drawn: the card spans 390, four hints on one row, LIVE
//      and the name whole (its own harness with voice members: Mara live).
//  45. Show connection details: a palette command (unavailable, why), a
//      Keybinds row, suggested in a call.
//
// Round 7:
//  46. German Alt # (map) records; Dvorak Ctrl Alt ' (no map) records with
//      the note, types in the composer and fires outside.
//  47. A 175 px visual viewport with focus on Actions: it stays focused and
//      named, drawn in the query row (round 8: by CSS, still in the footer).
//  48. One active result: hover does not move it off a focused option;
//      48b. a focused option takes → and Tab.
//  49. 1× and a 2× pinch, scoped or not: everything inside the card, no
//      overlap, no spill.
//  50. 44 px targets in the palette, the sheet and Keybinds at 390 × 844.
//  51. Long streamer names: the room name keeps its width; "+N live".
//  52. "lo" in a call shows exactly the mockup's rows (round 8).
//  53. Thin scrollbars in the palette and the sheet.
//
// Round 8:
//  38. (again) A composition is active (trusted imeSetComposition) when a
//      real Esc comes: the browser's cancel is ignored; after it ends, and
//      right after a commit, Esc closes.
//  54. Only a composing Esc (or 229 on the Escape key) marks the cancel it
//      brings, once; a composing letter never stops a close request.
//  55. No layout map: Ctrl Alt ; has the note, does nothing in the composer
//      and opens the palette outside (the note is the gate's rule).
//  56. Alt (Option on macOS emulation) ↑ ↓ and Alt Shift ↓ stay with the
//      composer while it has another line or a selection that way.
//  57. From a focused result (normal, short, 2×): Tab and the next node
//      after the listbox are its Actions button; Close is before the list.
//  58. Points across every control's own box and its hit area find that
//      control, never a neighbour (palette 1×, 2×, short, scoped; sheet;
//      Keybinds); 1 px inside the query's left edge is the query.
//  59. A burst of resizes at 195 × 238 places the card at one top.
//  60. Key hints off (the default): none drawn; the phone's Actions button
//      is for screen readers and shows when focused.
//
// Every other check runs with "Show keyboard shortcuts" on: the footer and
// rows as the mockup draws them.
//
//   cargo build --locked --bin noise-server
//   node scripts/browser/palette-edges.mjs [--binary path] [--only 1,4]
import assert from 'node:assert/strict';
import { launchBrowser } from './cdp.mjs';
import { startDevUi, installCleanup } from '../dev-ui.mjs';
import { q, poller, click, retryingApi, wait } from './util.mjs';

const arg = (name) => { const i = process.argv.indexOf(name); return i > 0 ? process.argv[i + 1] : undefined; };
const only = arg('--only')?.split(',');

const { until, waitFor } = poller(100, 15000);
const size = (b, width, height, mobile = false) => b.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });

// Real key events through the browser's input pipeline.
const NAMED = {
  Escape: ['Escape', 27], Enter: ['Enter', 13], Tab: ['Tab', 9], Space: [' ', 32, 'Space'],
  Backspace: ['Backspace', 8], ArrowDown: ['ArrowDown', 40], ArrowUp: ['ArrowUp', 38], ArrowLeft: ['ArrowLeft', 37], ArrowRight: ['ArrowRight', 39],
};
function keyInit(key, { ctrl = false, shift = false, alt = false } = {}) {
  let code, vk, value = key;
  if (NAMED[key]) { [value, vk] = NAMED[key]; code = NAMED[key][2] || key; }
  else if (/^[a-z]$/i.test(key)) { code = 'Key' + key.toUpperCase(); vk = key.toUpperCase().charCodeAt(0); value = shift ? key.toUpperCase() : key.toLowerCase(); }
  else throw Error('no key ' + key);
  const modifiers = (alt ? 1 : 0) | (ctrl ? 2 : 0) | (shift ? 8 : 0);
  const text = !ctrl && !alt ? (value.length === 1 ? value : key === 'Enter' ? '\r' : '') : '';
  return { base: { modifiers, key: value, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk }, text };
}
async function keyDown(b, key, mods) {
  const { base, text } = keyInit(key, mods);
  await b.send('Input.dispatchKeyEvent', { ...base, type: text ? 'keyDown' : 'rawKeyDown', ...(text ? { text, unmodifiedText: text } : {}) });
}
async function keyUp(b, key, mods) {
  await b.send('Input.dispatchKeyEvent', { ...keyInit(key, mods).base, type: 'keyUp' });
}
async function press(b, key, mods) { await keyDown(b, key, mods); await keyUp(b, key, mods); await wait(60); }
// A key as a given layout reports it: what it types (key) apart from where
// it is (code).
async function pressAs(b, { key, code, vk, ctrl = false, shift = false, alt = false }) {
  const base = { modifiers: (alt ? 1 : 0) | (ctrl ? 2 : 0) | (shift ? 8 : 0), key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk };
  await b.send('Input.dispatchKeyEvent', { ...base, type: 'rawKeyDown' });
  await b.send('Input.dispatchKeyEvent', { ...base, type: 'keyUp' });
  await wait(80);
}
async function joinLounge() {
  if (await b.evaluate("document.querySelector('.media-call')?.textContent.includes('Voice connected') || false")) return;
  await click(b, `#voice-room-${h.channels.lounge} [data-action=join-voice]`);
  await b.evaluate("document.querySelector('.join-prompt [data-action=confirm-voice]')?.click()");
  await waitFor(b, 'in voice', "document.querySelector('.media-call')?.textContent.includes('Voice connected')", 30000);
}
// Opens Voice controls the way a person does (focus its button, Enter) and
// focuses the Microphone select in it. On the stage that button is the dock's
// input caret (WP7); beside chat it is the panel's Voice controls.
async function micSelect() {
  await b.evaluate(`(() => { const t = [...document.querySelectorAll('[data-action=voice-controls], [data-action=input-device]')].find((x) => x.checkVisibility()); window.__vc = t; t.focus(); })()`);
  await press(b, 'Enter');
  await waitFor(b, 'voice controls', "!!document.querySelector('.voice-popover:popover-open select')", 3000);
  await b.evaluate(`(() => { const s = [...document.querySelectorAll('.voice-popover:popover-open label')].find((l) => l.textContent.startsWith('Microphone')).querySelector('select'); window.__mic = s; s.focus(); })()`);
  assert.equal(await b.evaluate('document.activeElement === window.__mic'), true, 'the Microphone select has focus');
}
const type = async (b, text) => { await b.send('Input.insertText', { text }); await wait(80); };
const selected = (b) => b.evaluate(`(() => { const r = document.querySelector('#palette [role=option][aria-selected=true]'); return r && { type: r.dataset.type, name: r.querySelector('.pal-name').textContent, disabled: r.getAttribute('aria-disabled') === 'true', marks: [...r.querySelectorAll('mark')].map((m) => m.textContent) }; })()`);
const rows = (b) => b.evaluate(`[...document.querySelectorAll('#palette [role=option]')].map((r) => ({ type: r.dataset.type, name: r.querySelector('.pal-name').textContent, meta: r.querySelector('.r').textContent, group: r.closest('[role=group]').getAttribute('aria-label') }))`);
const enterText = (b) => b.evaluate(q('#palette-enter') + '?.textContent || ""');
const record = (b, id) => b.evaluate(`document.querySelector('[data-record="${id}"]')?.textContent`);
// Every rebindable action's key on this device, from the page's own module.
const bindings = (b) => b.evaluate(`import(new URL('shortcuts.mjs', document.querySelector('script[src*=app]').src).href).then((K) => Object.fromEntries(K.SHORTCUTS.filter((s) => !s.fixed).map((s) => [s.id, K.binding(s.id)])))`);
const unique = (map) => {
  const used = Object.values(map).filter(Boolean);
  return used.length === new Set(used).size;
};

installCleanup();
const h = await startDevUi({ port: 0, seed: 'demo', voice: false, sessionFile: false, binary: arg('--binary'), log: () => {} });
const hostApi = retryingApi(h);
const b = await launchBrowser({ label: 'palette-edges', disableGpu: true });
await b.send('Page.addScriptToEvaluateOnNewDocument', { source: 'document.hasFocus = () => false;' });

// A fresh page: this device's keybinds as given (localStorage), signed in.
// The checks see the footer and the rows as the mockup draws them, with their
// key hints: "Show keyboard shortcuts" on (Settings; off by default).
async function fresh({ keybinds = null, hints = true } = {}) {
  await size(b, 1440, 900);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: false });
  await b.navigate(h.signInUrl('jamie'));
  await waitFor(b, 'signed in', "!document.querySelector('#panes').hidden && document.querySelector('#feed').textContent.includes('joining after Mara')", 30000);
  await b.evaluate(`localStorage.setItem('noise.mockup.appearance.v1', ${JSON.stringify(JSON.stringify({ shortcutHints: hints }))})`);
  await b.evaluate(`(() => { ${keybinds ? `localStorage.setItem('noise.keybinds.v1', ${JSON.stringify(JSON.stringify(keybinds))})` : "localStorage.removeItem('noise.keybinds.v1')"}; })()`);
  await b.navigate(h.signInUrl('jamie'));
  await waitFor(b, 'signed in again', "!document.querySelector('#panes').hidden && document.querySelector('#feed').textContent.includes('joining after Mara')", 30000);
  await waitFor(b, 'channel list', "!!document.querySelector('#channels button[data-id]') && !document.querySelector('#message').disabled");
}
async function openPalette() {
  await b.evaluate(q('#message') + '.focus()');
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette open', q('#palette') + '.open && document.activeElement?.id === "palette-input"', 5000);
}
async function search(text) {
  await b.evaluate(`(() => { const i = ${q('#palette-input')}; i.value = ''; i.dispatchEvent(new Event('input')); })()`);
  if (text) await type(b, text);
}
async function openKeybinds() {
  await click(b, '#open-settings');
  await click(b, '[data-page=keybinds]');
  await waitFor(b, 'keybinds page', "!!document.querySelector('[data-record=\"palette\"]')");
}
async function recordKey(id) {
  await b.evaluate(`document.querySelector('[data-record="${id}"]').focus()`);
  await press(b, 'Enter');
  await waitFor(b, 'recording ' + id, `!!document.querySelector('[data-record="${id}"] .rec') && document.activeElement?.dataset.record === '${id}'`);
}

async function pttG() {
  await fresh({ keybinds: { ptt: 'G' } });
  await joinLounge();
  await b.evaluate("(() => { const s = [...document.querySelectorAll('select')].find((x) => [...x.options].some((o) => o.value === 'ptt')); s.value = 'ptt'; s.dispatchEvent(new Event('change')); })()");
  await waitFor(b, 'hold control', q('[data-action=hold-to-talk]') + ' && !' + q('[data-action=hold-to-talk]') + '.hidden');
  await b.evaluate('document.activeElement?.blur()');
  await keyDown(b, 'g');
  await waitFor(b, 'G talks', q('[data-action=hold-to-talk]') + ".getAttribute('aria-pressed') === 'true'", 3000);
  await keyUp(b, 'g');
  await waitFor(b, 'released', q('[data-action=hold-to-talk]') + ".getAttribute('aria-pressed') === 'false'", 3000);
}
const talking = () => b.evaluate(q('[data-action=hold-to-talk]') + "?.getAttribute('aria-pressed')");

const checks = [];
const check = (n, label, fn) => checks.push({ n: String(n), label, fn });

// ------------------------------------------------------------------- 1
check(1, 'push to talk follows the in-app key rule (not under Settings, not Space on a button)', async () => {
  await fresh({ keybinds: { ptt: 'G' } });
  await click(b, `#voice-room-${h.channels.lounge} [data-action=join-voice]`);
  await b.evaluate("document.querySelector('.join-prompt [data-action=confirm-voice]')?.click()");
  await waitFor(b, 'in voice', "document.querySelector('.media-call')?.textContent.includes('Voice connected')", 30000);
  await b.evaluate("(() => { const s = [...document.querySelectorAll('select')].find((x) => [...x.options].some((o) => o.value === 'ptt')); s.value = 'ptt'; s.dispatchEvent(new Event('change')); })()");
  const pressed = () => b.evaluate(q('[data-action=hold-to-talk]') + "?.getAttribute('aria-pressed')");
  await waitFor(b, 'hold control', q('[data-action=hold-to-talk]') + ' && !' + q('[data-action=hold-to-talk]') + '.hidden');
  // Outside text fields and dialogs, G talks (so the checks below mean something).
  await b.evaluate('document.activeElement?.blur()');
  await keyDown(b, 'g');
  await waitFor(b, 'G talks', q('[data-action=hold-to-talk]') + ".getAttribute('aria-pressed') === 'true'", 3000);
  await keyUp(b, 'g');
  await waitFor(b, 'released', q('[data-action=hold-to-talk]') + ".getAttribute('aria-pressed') === 'false'", 3000);
  // In the composer it types (the text channel's composer, as a person would).
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  await waitFor(b, '#general', q('#channel-name') + ".textContent === 'general' && !" + q('#message') + '.disabled');
  await b.evaluate(q('#message') + '.focus()');
  assert.equal(await b.evaluate('document.activeElement.id'), 'message');
  await keyDown(b, 'g');
  await wait(200);
  assert.equal(await pressed(), 'false', 'G in the composer does not talk');
  await keyUp(b, 'g');
  await b.evaluate(`(() => { const m = ${q('#message')}; m.value = ''; m.dispatchEvent(new Event('input')); })()`);
  // Holding G on an ordinary Settings button (a modal dialog owns its keys).
  await click(b, '#open-settings');
  await waitFor(b, 'settings', q('#settings-editor') + '.open');
  await b.evaluate(q('[data-page=media]') + '.focus()');
  await keyDown(b, 'g');
  await wait(250);
  const inSettings = await pressed();
  await keyUp(b, 'g');
  await click(b, '#settings-close');
  await waitFor(b, 'settings closed', '!' + q('#settings-editor') + '.open');
  assert.equal(inSettings, 'false', 'G on a Settings button does not open the microphone');
  // Space bound to push to talk: Space on a button presses the button, not the microphone.
  await b.evaluate("import(new URL('shortcuts.mjs', document.querySelector('script[src*=app]').src).href).then((K) => K.setBinding('ptt', 'Space'))");
  await b.evaluate(q('#open-settings') + '.focus()');
  await keyDown(b, 'Space');
  await wait(250);
  const onButton = await pressed();
  await keyUp(b, 'Space');
  await wait(200);
  if (await b.evaluate(q('#settings-editor') + '.open')) await click(b, '#settings-close');
  assert.equal(onButton, 'false', 'Space on a focused button does not talk');
});

// ------------------------------------------------------------------ 1b
check('1b', 'push to talk is the exact binding, held by the key that started it', async () => {
  await pttG();
  // Shift G is not G.
  await keyDown(b, 'g', { shift: true });
  await wait(250);
  const shifted = await talking();
  await keyUp(b, 'g', { shift: true });
  await wait(100);
  if (shifted === 'true') { await keyUp(b, 'g'); await wait(100); }
  // Held G, a tap of another key: still talking until G comes up.
  await keyDown(b, 'g');
  await waitFor(b, 'G talks again', q('[data-action=hold-to-talk]') + ".getAttribute('aria-pressed') === 'true'", 3000);
  await keyDown(b, 'Space');
  await keyUp(b, 'Space');
  await wait(200);
  const held = await talking();
  await keyUp(b, 'g');
  await waitFor(b, 'released by G', q('[data-action=hold-to-talk]') + ".getAttribute('aria-pressed') === 'false'", 3000);
  assert.deepEqual({ shifted, held }, { shifted: 'false', held: 'true' }, 'Shift G does not talk; another key coming up does not release');
});

// minor, in the call from check 1
check('m1', 'minor: the suggested "Open call" row shows where it lives', async () => {
  if (!(await b.evaluate("document.querySelector('.media-call')?.textContent.includes('Voice connected') || false"))) {
    await fresh();
    await click(b, `#voice-room-${h.channels.lounge} [data-action=join-voice]`);
  await b.evaluate("document.querySelector('.join-prompt [data-action=confirm-voice]')?.click()");
    await waitFor(b, 'in voice', "document.querySelector('.media-call')?.textContent.includes('Voice connected')", 30000);
  }
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  await waitFor(b, '#general', q('#channel-name') + ".textContent === 'general'");
  await openPalette();
  const row = (await rows(b)).find((r) => r.name === 'Open the Lounge call');
  assert.ok(row, 'suggested while in a call');
  assert.equal(row.meta, 'Voice panel');
  await press(b, 'Escape');
});

// ------------------------------------------------------------------- 2
check(2, 'no two actions share a key: reset asks, stored duplicates are repaired', async () => {
  await fresh();
  await openKeybinds();
  await recordKey('palette');
  await press(b, 'm', { ctrl: true, shift: true });
  await waitFor(b, 'duplicate warning', "document.querySelector('.kb-warn b')?.textContent === 'Ctrl Shift M is already mute'");
  await click(b, '.kb-warn [data-action=replace]');
  await waitFor(b, 'taken over', `document.querySelector('[data-record="palette"]').textContent === 'Ctrl Shift M' && document.querySelector('[data-record="mute"]').textContent === 'No key'`);
  await click(b, '.kbrow-wrap[data-id="mute"] .kb-default');
  await wait(300);
  assert.ok(unique(await bindings(b)), 'reset never leaves two actions on one key: ' + JSON.stringify(await bindings(b)));
  assert.equal(await b.evaluate("document.querySelector('.kbrow-wrap[data-id=mute] .kb-warn b')?.textContent || ''"), 'Ctrl Shift M is already jump to anything', 'reset asks');
  await click(b, '.kbrow-wrap[data-id="mute"] .kb-warn [data-action=replace]');
  await waitFor(b, 'mute takes it back', `document.querySelector('[data-record="mute"]').textContent === 'Ctrl Shift M' && document.querySelector('[data-record="palette"]').textContent === 'No key'`);
  await click(b, '#settings-close');
  const before = await b.evaluate(q('#me-mute') + ".getAttribute('aria-pressed')");
  await b.evaluate('document.activeElement?.blur()');
  await press(b, 'm', { ctrl: true, shift: true });
  await waitFor(b, 'Ctrl Shift M mutes', `${q('#me-mute')}.getAttribute('aria-pressed') !== ${JSON.stringify(before)}`, 3000);
  assert.equal(await b.evaluate(q('#palette') + '.open'), false, 'and opens nothing else');
  await press(b, 'm', { ctrl: true, shift: true });
  // A duplicate stored by an older version or another tab is repaired on load.
  await fresh({ keybinds: { palette: 'Mod+Shift+M' } });
  const loaded = await bindings(b);
  assert.ok(unique(loaded), 'stored duplicate repaired: ' + JSON.stringify(loaded));
  assert.equal(loaded.palette, 'Mod+Shift+M', 'the key set by hand keeps it');
});

// ------------------------------------------------------------------- 3
check(3, 'Tab while recording moves on from the recorder; editing keys are refused', async () => {
  await fresh();
  await openKeybinds();
  await recordKey('unread-next');
  await press(b, 'Tab');
  await waitFor(b, 'recording stopped', `!document.querySelector('[data-record="unread-next"] .rec')`, 3000);
  assert.equal(await b.evaluate('document.activeElement?.dataset.record || document.activeElement?.className'), 'settings', 'Tab goes to the next row');
  await recordKey('unread-next');
  await press(b, 'Tab', { shift: true });
  await waitFor(b, 'recording stopped (Shift Tab)', `!document.querySelector('[data-record="unread-next"] .rec')`, 3000);
  assert.equal(await b.evaluate('document.activeElement?.dataset.record || document.activeElement?.className'), 'channel-next', 'Shift Tab goes to the previous row');
  await recordKey('palette');
  await press(b, 'a', { ctrl: true });
  await waitFor(b, 'a warning for Ctrl A', "!!document.querySelector('.kb-warn b')", 3000);
  assert.match(await b.evaluate("document.querySelector('.kb-warn b').textContent"), /^Ctrl A selects all text/);
  assert.equal((await bindings(b)).palette, 'Mod+K', 'Ctrl A is not taken');
  assert.equal(await record(b, 'palette'), 'Press a key…', 'the row is still recording under its warning');
  await click(b, '#settings-close');
  // A stored Ctrl A (round 1 accepted it) is dropped: Select all works in the composer.
  await fresh({ keybinds: { palette: 'Mod+A' } });
  await b.evaluate(`(() => { const m = ${q('#message')}; m.focus(); m.value = 'hello'; m.dispatchEvent(new Event('input')); m.setSelectionRange(5, 5); })()`);
  await press(b, 'a', { ctrl: true });
  await wait(200);
  const sel = await b.evaluate(`(() => { const m = ${q('#message')}; return [document.querySelector('#palette')?.open || false, m.selectionStart, m.selectionEnd]; })()`);
  await b.evaluate(`(() => { const m = ${q('#message')}; m.value = ''; m.dispatchEvent(new Event('input')); })()`);
  assert.deepEqual(sel, [false, 0, 5], 'Ctrl A selects the draft and opens nothing');
});

// ------------------------------------------------------------------- 4
check(4, 'Esc from a palette opened in a message menu returns to its More button; Ctrl K selects the query', async () => {
  await fresh();
  // The More button of Jules's message (the hover toolbar).
  await b.evaluate(`(() => {
    const post = [...document.querySelectorAll('#feed .post')].find((p) => p.textContent.includes('config that fixed'));
    post.scrollIntoView({ block: 'center' });
    const r = post.getBoundingClientRect();
    window.__post = post;
    window.__at = { x: r.left + r.width / 2, y: r.top + Math.min(r.height / 2, 20) };
  })()`);
  const at = await b.evaluate('window.__at');
  await b.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: at.x, y: at.y });
  await wait(200);
  await b.evaluate("(() => { const more = [...window.__post.querySelectorAll('button')].find((x) => x.getAttribute('aria-label') === 'More'); window.__more = more; more.click(); })()");
  await waitFor(b, 'message menu', "document.querySelector('#message-menu').matches(':popover-open') && document.querySelector('#message-menu').contains(document.activeElement)", 3000);
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette from the menu', q('#palette') + '.open', 3000);
  await press(b, 'Escape');
  await waitFor(b, 'closed', '!' + q('#palette') + '.open', 3000);
  await wait(100);
  const back = await b.evaluate("document.activeElement === window.__more ? 'more' : document.activeElement === document.body ? 'body' : window.__post.contains(document.activeElement) ? 'row' : document.activeElement?.id || document.activeElement?.className");
  assert.ok(back === 'more' || back === 'row', 'focus back on the More button (or its row), not ' + back);
  // A second Ctrl K inside the palette selects the query.
  await openPalette();
  await type(b, 'gen');
  await press(b, 'k', { ctrl: true });
  const range = await b.evaluate(`(() => { const i = ${q('#palette-input')}; return [document.querySelector('#palette').open, i.selectionStart, i.selectionEnd]; })()`);
  await press(b, 'Escape');
  assert.deepEqual(range, [true, 0, 3], 'Ctrl K in the palette selects all of the query');
});

// ------------------------------------------------------------------- 5
check(5, 'a live unread change keeps the selected row', async () => {
  await fresh();
  await openPalette();
  let list = await rows(b);
  assert.deepEqual(list.filter((r) => r.group === 'Unread').map((r) => r.name).slice(0, 2), ['dev-builds', 'clips']);
  await press(b, 'ArrowDown');
  assert.equal((await selected(b)).name, 'clips');
  const enterBefore = await enterText(b);
  // dev-builds is read on another device.
  const id = h.channels.devBuilds;
  const state = (await hostApi('jamie', 'history', { op: 'read_state', channel_ids: [id] })).read[0];
  await hostApi('jamie', 'history', { op: 'mark_read', channel_id: id, seq: state.latest_seq });
  await waitFor(b, 'dev-builds leaves Unread', `![...document.querySelectorAll('#palette [role=option]')].some((r) => r.querySelector('.pal-name').textContent === 'dev-builds')`, 15000);
  const now = await selected(b);
  const enterNow = await enterText(b);
  await press(b, 'Escape');
  assert.equal(now?.name, 'clips', 'still clips, not ' + now?.name);
  assert.equal(enterNow, enterBefore, 'Enter still does the same');
});

// ------------------------------------------------------------------- 6
check(6, 'fuzzy matching is optimal, folds accents, highlights the original; labels before aliases', async () => {
  await fresh();
  const r = await b.evaluate(`import(new URL('palette.mjs', document.querySelector('script[src*=app]').src).href).then(({ fuzzy }) => {
    const text = (t, m) => m ? m.marks.map(([s, e]) => t.slice(s, e)).join('|') : null;
    const ian = fuzzy('an', 'İan');
    return { abc: !!fuzzy('abc', 'xa-bc a'), cafe: !!fuzzy('café', 'Café'), cafe2: !!fuzzy('cafe', 'Café'), ian: text('İan', ian),
      accent: text('Ångström', fuzzy('angs', 'Ångström')) };
  })`);
  assert.deepEqual(r, { abc: true, cafe: true, cafe2: true, ian: 'an', accent: 'Ångs' });
  // With the mic muted, ">mute" is "Unmute your microphone", not a keyword alias.
  await click(b, '#me-mute');
  await waitFor(b, 'muted', q('#me-mute') + ".getAttribute('aria-pressed') === 'true'");
  await openPalette();
  await search('>mute');
  const s = await selected(b);
  await press(b, 'Escape');
  await click(b, '#me-mute');
  assert.equal(s?.name, 'Unmute your microphone');
});

// ------------------------------------------------------------------- 7
check(7, 'Tab completion keeps the row; an unavailable action says why and Enter does nothing', async () => {
  await fresh();
  await openPalette();
  await type(b, 'lfg');
  await press(b, 'ArrowRight');
  const scoped = (await selected(b))?.name;
  await press(b, 'Tab');
  const after = await rows(b);
  assert.ok(after.length > 0, 'the scoped list is not emptied by Tab: ' + JSON.stringify(await b.evaluate(q('#palette-input') + '.value')));
  assert.equal((await selected(b))?.name, scoped, 'the same row stays selected');
  await press(b, 'Escape');
  // Deafened: the microphone cannot be unmuted.
  await click(b, '#me-deafen');
  await waitFor(b, 'deafened', q('#me-deafen') + ".getAttribute('aria-pressed') === 'true' && " + q('#me-mute') + '.disabled');
  await openPalette();
  await search('>microphone');
  const s = await selected(b);
  await press(b, 'Enter');
  await wait(200);
  const open = await b.evaluate(q('#palette') + '.open');
  const foot = await enterText(b);
  if (open) await press(b, 'Escape');
  await click(b, '#me-deafen');
  assert.ok(s?.disabled, 'the row is shown disabled');
  assert.equal(open, true, 'Enter does not dismiss');
  assert.match(foot, /Undeafen first/, 'the footer says why: ' + foot);
});

// ------------------------------------------------------------------- 8
check(8, 'aria-expanded, a polite live region, touch row actions, 44 px recorder', async () => {
  await fresh();
  await openPalette();
  await search('>xyzxyzxyz');
  const st = await b.evaluate(`(() => ({ expanded: ${q('#palette-input')}.getAttribute('aria-expanded'), list: ${q('#palette-list')}.hidden }))()`);
  assert.deepEqual(st, { expanded: 'false', list: true }, 'aria-expanded follows the hidden listbox');
  const live = "[...document.querySelectorAll('#palette [aria-live=polite], #palette [role=status]')].map((x) => x.textContent).join(' ')";
  await waitFor(b, 'empty state spoken', `${live}.includes('No actions match.')`, 3000);
  await search('lfg');
  await waitFor(b, 'results and Enter spoken', `/1 result.*Enter: open #lfg/.test(${live})`, 3000);
  await press(b, 'Escape');
  // Phone, touch.
  await size(b, 390, 844, true);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await waitFor(b, 'phone layout', "document.body.dataset.layout === 'phone'");
  await b.evaluate('document.activeElement?.blur()');
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette on the phone', q('#palette') + '.open');
  await type(b, 'lfg');
  const acts = await b.evaluate(`(() => {
    const row = document.querySelector('#palette [role=option][data-type=text]');
    const btn = row?.querySelector('.pal-acts');
    return btn?.checkVisibility() ? [btn.offsetWidth, btn.offsetHeight] : null;
  })()`);
  assert.ok(acts && acts[0] >= 44 && acts[1] >= 44, 'a visible 44 px chevron on the row: ' + acts);
  await b.evaluate("document.querySelector('#palette [role=option][data-type=text] .pal-acts').click()");
  await waitFor(b, 'row actions', '!' + q('#palette-scope') + '.hidden', 3000);
  await click(b, '#palette .pal-close');
  await waitFor(b, 'closed', '!' + q('#palette') + '.open');
  await openKeybinds();
  const w = await b.evaluate(`document.querySelector('[data-record="ptt"]').offsetWidth`);
  await click(b, '#settings-close');
  assert.ok(w >= 44, 'the V recorder is 44 px wide: ' + w);
});

// ------------------------------------------------------------------- 9
check(9, 'the shortcut sheet is the mockup’s compact card', async () => {
  await fresh();
  await b.evaluate('document.activeElement?.blur()');
  await b.evaluate("window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }))");
  await waitFor(b, 'sheet open', q('#shortcut-sheet') + '.open');
  const sheet = await b.evaluate(`(() => {
    const d = ${q('#shortcut-sheet')}, t = document.getElementById(d.getAttribute('aria-labelledby'));
    return { w: d.offsetWidth, title: parseFloat(getComputedStyle(t).fontSize), grids: d.querySelectorAll('.keys').length,
      header: !!d.querySelector('.sheet-sub'), footer: !!d.querySelector('footer'),
      groupLabels: [...d.querySelectorAll('.keys .keys-g, .keys h3')].every((h) => parseFloat(getComputedStyle(h).fontSize) <= 12) };
  })()`);
  await press(b, 'Escape');
  assert.ok(sheet.w <= 400, 'compact width (mockup 346): ' + sheet.w);
  assert.ok(sheet.title <= 13, 'a small muted heading: ' + sheet.title + ' px');
  assert.deepEqual([sheet.grids, sheet.header, sheet.footer, sheet.groupLabels], [1, false, false, true], 'one tight grid, small group labels, no explanatory header or footer');
});

// ------------------------------------------------------------------ 10
check(10, 'Alt ↓ on the Microphone select stays with the select (the room does not change)', async () => {
  await fresh();
  await joinLounge();
  await micSelect();
  const where = "location.hash + ' ' + (document.querySelector('#channels [aria-current]')?.dataset.id || '') + ' ' + document.querySelector('#channel-name')?.textContent";
  const before = await b.evaluate(where);
  await press(b, 'ArrowDown', { alt: true });
  await wait(300);
  const down = await b.evaluate(where);
  if (await b.evaluate('document.activeElement === window.__mic')) {
    await press(b, 'ArrowUp', { alt: true });
    await wait(300);
  }
  const up = await b.evaluate(where);
  await b.evaluate("document.querySelector('.voice-popover:popover-open')?.hidePopover()");
  // Outside the select, Alt ↓ does go to the next channel.
  await b.evaluate('document.activeElement?.blur()');
  await press(b, 'ArrowDown', { alt: true });
  await wait(300);
  const moved = await b.evaluate(where);
  assert.notEqual(moved, before, 'Alt ↓ elsewhere moves (the check means something)');
  assert.equal(down, before, 'Alt ↓ on the select did not go to the next channel');
  assert.equal(up, before, 'nor Alt ↑ to the previous one');
});

// ------------------------------------------------------------------ 11
check(11, 'Dvorak: Ctrl C (key c on the physical I) is Copy, not a palette bound to Ctrl I', async () => {
  await fresh({ keybinds: { palette: 'Mod+I' } });
  await b.evaluate('document.activeElement?.blur()');
  await pressAs(b, { key: 'c', code: 'KeyI', vk: 67, ctrl: true });
  await wait(200);
  const copy = await b.evaluate(q('#palette') + '.open');
  await pressAs(b, { key: 'i', code: 'KeyC', vk: 73, ctrl: true });
  await wait(300);
  const open = await b.evaluate(q('#palette') + '.open');
  if (open) await press(b, 'Escape');
  assert.equal(copy, false, 'Dvorak Ctrl C does not open the palette');
  assert.equal(open, true, 'Dvorak Ctrl I (on the physical C) does');
  // The recorder names it the same way.
  await openKeybinds();
  await recordKey('palette');
  await pressAs(b, { key: 'u', code: 'KeyF', vk: 85, ctrl: true, shift: true });
  await waitFor(b, 'recorded', `!document.querySelector('[data-record="palette"] .rec')`, 3000);
  const got = await record(b, 'palette');
  await click(b, '#settings-close');
  assert.equal(got, 'Ctrl Shift U', 'recorded by what the layout types');
});

// ------------------------------------------------------------------ 12
check(12, 'a composing Esc does not close the phone drawer', async () => {
  await fresh();
  await size(b, 390, 844, true);
  await waitFor(b, 'phone layout', "document.body.dataset.layout === 'phone'");
  await click(b, '#nav-toggle');
  await waitFor(b, 'drawer open', "document.body.dataset.navOpen === 'true'", 3000);
  // An IME's Esc cancels its composition (keyCode 229 / isComposing).
  await b.evaluate(`(() => {
    const t = document.activeElement || document.body;
    t.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', isComposing: true, bubbles: true, cancelable: true }));
    t.dispatchEvent(new KeyboardEvent('keydown', { key: 'Process', code: 'Escape', keyCode: 229, bubbles: true, cancelable: true }));
  })()`);
  await wait(200);
  const composing = await b.evaluate('document.body.dataset.navOpen');
  await press(b, 'Escape');
  await wait(200);
  const after = await b.evaluate('document.body.dataset.navOpen');
  assert.equal(composing, 'true', 'the drawer stays open while composing');
  assert.equal(after, 'false', 'an ordinary Esc closes it');
});

// ------------------------------------------------------------------ 13
check(13, 'a plain-key palette binding types into the palette query', async () => {
  await fresh({ keybinds: { palette: 'G' } });
  await b.evaluate('document.activeElement?.blur()');
  await press(b, 'g');
  await waitFor(b, 'palette from G', q('#palette') + '.open && document.activeElement?.id === "palette-input"', 3000);
  await press(b, 'g');
  await press(b, 'e');
  const v = await b.evaluate(`(() => { const i = ${q('#palette-input')}; return [i.value, i.selectionStart, i.selectionEnd]; })()`);
  await press(b, 'Escape');
  assert.deepEqual(v, ['ge', 2, 2], 'G typed a g, it did not select the query');
});

// ------------------------------------------------------------------ 14
check(14, 'unavailable actions follow the media state while the palette is open', async () => {
  await fresh();
  await click(b, '#me-deafen');
  await waitFor(b, 'deafened', q('#me-deafen') + ".getAttribute('aria-pressed') === 'true' && " + q('#me-mute') + '.disabled');
  await openPalette();
  await search('>microphone');
  assert.equal((await selected(b))?.disabled, true, 'disabled while deafened');
  // Undeafened elsewhere (the me strip; the Windows app's tray sends the same signal).
  await b.evaluate(q('#me-deafen') + '.click()');
  await waitFor(b, 'undeafened', q('#me-deafen') + ".getAttribute('aria-pressed') === 'false'", 3000);
  await waitFor(b, 'the row is available again', "document.querySelector('#palette [role=option][aria-selected=true]')?.getAttribute('aria-disabled') !== 'true'", 3000);
  const muteBefore = await b.evaluate(q('#me-mute') + ".getAttribute('aria-pressed')");
  await press(b, 'Enter');
  await waitFor(b, 'Enter mutes', `${q('#me-mute')}.getAttribute('aria-pressed') !== ${JSON.stringify(muteBefore)} && !${q('#palette')}.open`, 3000);
  await click(b, '#me-mute');
});

// ------------------------------------------------------------------ 14b
check('14b', 'availability is decided again at Enter', async () => {
  await fresh();
  await openPalette();
  await search('>microphone');
  assert.equal((await selected(b))?.disabled, false);
  // Deafened between the last render and Enter (no refresh in between).
  await b.evaluate(`import(new URL('palette.mjs', document.querySelector('script[src*=app]').src).href).then((P) => { window.__refresh = P.Palette.prototype.refresh; P.Palette.prototype.refresh = () => {}; ${q('#me-deafen')}.click(); })`);
  await waitFor(b, 'deafened', q('#me-deafen') + ".getAttribute('aria-pressed') === 'true'", 3000);
  const mute = await b.evaluate(q('#me-mute') + ".getAttribute('aria-pressed')");
  await press(b, 'Enter');
  await wait(300);
  await b.evaluate("import(new URL('palette.mjs', document.querySelector('script[src*=app]').src).href).then((P) => { P.Palette.prototype.refresh = window.__refresh; })");
  const st = await b.evaluate(`[${q('#palette')}.open, ${q('#me-mute')}.getAttribute('aria-pressed'), ${q('#palette-enter')}?.textContent || '']`);
  if (st[0]) await press(b, 'Escape');
  await click(b, '#me-deafen');
  assert.equal(st[1], mute, 'Enter on a row that became unavailable does nothing');
  assert.equal(st[0], true, 'and keeps the palette open');
  assert.match(st[2], /Undeafen first/, 'saying why: ' + st[2]);
});

async function warnMute() {
  await fresh();
  await openKeybinds();
  await recordKey('palette');
  await press(b, 'm', { ctrl: true, shift: true });
  await waitFor(b, 'duplicate warning', "document.querySelector('.kb-warn b')?.textContent === 'Ctrl Shift M is already mute'");
}

// ------------------------------------------------------------------ 15
check(15, 'another tab\'s change updates an open keybinds warning', async () => {
  await warnMute();
  // Another tab moves Ctrl Shift M from mute to deafen and tells this one.
  await b.evaluate(`(() => {
    const v = JSON.stringify({ mute: '', deafen: 'Mod+Shift+M' });
    localStorage.setItem('noise.keybinds.v1', v);
    window.dispatchEvent(new StorageEvent('storage', { key: 'noise.keybinds.v1', newValue: v }));
  })()`);
  await waitFor(b, 'the warning names deafen', "document.querySelector('.kb-warn b')?.textContent === 'Ctrl Shift M is already deafen'", 3000);
  await click(b, '.kb-warn [data-action=replace]');
  await waitFor(b, 'taken', `document.querySelector('[data-record="palette"]').textContent === 'Ctrl Shift M'`, 3000);
  const keys = await bindings(b);
  await click(b, '#settings-close');
  assert.deepEqual([keys.palette, keys.mute, keys.deafen], ['Mod+Shift+M', '', ''], JSON.stringify(keys));
  assert.ok(unique(keys));
});

// ------------------------------------------------------------------ 15b
check('15b', 'Use it here re-reads the holder and asks again when it moved', async () => {
  await warnMute();
  // Another tab moved it but this tab has not heard yet.
  await b.evaluate(`localStorage.setItem('noise.keybinds.v1', JSON.stringify({ mute: '', golive: 'Mod+Shift+M' }))`);
  await click(b, '.kb-warn [data-action=replace]');
  await wait(300);
  const first = { warn: await b.evaluate("document.querySelector('.kb-warn b')?.textContent || ''"), keys: await bindings(b) };
  assert.match(first.warn, /^Ctrl Shift M is already go live/, 'the warning names the new holder');
  assert.equal(first.keys.palette, 'Mod+K', 'nothing changed yet');
  assert.equal(first.keys.golive, 'Mod+Shift+M', 'go live still has it');
  await click(b, '.kb-warn [data-action=replace]');
  await waitFor(b, 'taken', `document.querySelector('[data-record="palette"]').textContent === 'Ctrl Shift M'`, 3000);
  const keys = await bindings(b);
  await click(b, '#settings-close');
  assert.deepEqual([keys.palette, keys.golive, keys.mute, keys.deafen], ['Mod+Shift+M', '', '', 'Mod+Shift+D'], JSON.stringify(keys));
  assert.ok(unique(keys));
});

// ------------------------------------------------------------------ 16
check(16, 'focus returns to the opener of the popover (Microphone select, Ctrl K, Esc)', async () => {
  await fresh();
  await joinLounge();
  await micSelect();
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette from the select', q('#palette') + '.open', 3000);
  await press(b, 'Escape');
  await waitFor(b, 'closed', '!' + q('#palette') + '.open', 3000);
  await wait(100);
  const back = await b.evaluate("document.activeElement === window.__vc ? 'voice controls' : document.activeElement === window.__mic ? 'mic' : document.activeElement?.id || document.activeElement?.className || document.activeElement?.tagName");
  assert.equal(back, 'voice controls', 'focus is back on the Voice controls button');
});

// ------------------------------------------------------------------ 16b
check('16b', 'Esc while recording keeps focus on the recorder', async () => {
  await fresh();
  await openKeybinds();
  await recordKey('palette');
  await press(b, 'Escape');
  await waitFor(b, 'recording cancelled', `!document.querySelector('[data-record="palette"] .rec')`, 3000);
  const st = await b.evaluate(`[document.activeElement?.dataset.record || document.activeElement?.className || document.activeElement?.tagName, ${q('#settings-editor')}.open]`);
  if (st[1]) await click(b, '#settings-close');
  assert.deepEqual(st, ['palette', true], 'Esc cancels recording and stays on the recorder');
});

async function phone() {
  await fresh();
  await size(b, 390, 844, true);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await waitFor(b, 'phone layout', "document.body.dataset.layout === 'phone'");
  await b.evaluate('document.activeElement?.blur()');
}

// ------------------------------------------------------------------ 17
check(17, 'phone: the shortcut sheet is a rounded card', async () => {
  await phone();
  // A phone offers no keyboard tools until a real key has been pressed (W99).
  const openSheet = "window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }))";
  await b.evaluate(openSheet);
  assert.equal(await b.evaluate(q('#shortcut-sheet') + '.open'), false, 'no sheet before a physical key');
  await press(b, 'Escape');
  await b.evaluate(openSheet);
  await waitFor(b, 'sheet open', q('#shortcut-sheet') + '.open');
  const sheet = await b.evaluate(`(() => { const d = ${q('#shortcut-sheet')}, r = d.getBoundingClientRect(); return { w: r.width, h: r.height, left: r.left, radius: parseFloat(getComputedStyle(d).borderTopLeftRadius) }; })()`);
  await press(b, 'Escape');
  assert.ok(sheet.w < 390 - 16 && sheet.left >= 8, 'a card inset from the edges: ' + JSON.stringify(sheet));
  assert.ok(sheet.h < 844 - 16, 'not full height: ' + JSON.stringify(sheet));
  assert.ok(sheet.radius > 0, 'rounded: ' + sheet.radius);
});

// ------------------------------------------------------------------ 17b
check('17b', 'phone: the palette is a card (the screen’s width, not its height) and its Esc chip is in the Tab cycle', async () => {
  await phone();
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette on the phone', q('#palette') + '.open && document.activeElement?.id === "palette-input"', 3000);
  // Layout sizes: the opening animation scales the box for a moment.
  const full = await b.evaluate(`(() => { const d = ${q('#palette')}; return { ok: d.offsetWidth >= innerWidth - 1 && d.offsetHeight < innerHeight - 110, w: d.offsetWidth, h: d.offsetHeight, vw: innerWidth, vh: innerHeight }; })()`);
  const at = "document.activeElement?.classList.contains('pal-close') ? 'close' : document.activeElement?.id";
  await press(b, 'Tab');
  const tab1 = await b.evaluate(at);
  await press(b, 'Tab');
  const tab2 = await b.evaluate(at);
  await press(b, 'Tab', { shift: true });
  const tab3 = await b.evaluate(at);
  await press(b, 'Escape');
  assert.equal(full.ok, true, 'the palette is the mockup’s card: the screen’s width, its results’ height ' + JSON.stringify(full));
  assert.deepEqual([tab1, tab2, tab3], ['close', 'palette-input', 'close'], 'Tab cycles the query and Close');
});

// ------------------------------------------------------------------ 60
check(60, 'key hints off (the default): the palette draws none; on a phone its Actions button stays for screen readers and shows when focused', async () => {
  await fresh({ hints: false });
  const hinted = () => b.evaluate(`[...document.querySelectorAll('#palette :is(.kbd, kbd, .pal-kbd, .pal-keys, .pal-move, .pal-only)')].filter((x) => x.checkVisibility()).length`);
  const actions = () => b.evaluate(`(() => { const x = document.querySelector('#palette [data-action=row-actions]'); if (!x) return null; const r = x.getBoundingClientRect(), hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2); return { name: x.getAttribute('aria-label'), w: Math.round(r.width), h: Math.round(r.height), hit: !!hit && x.contains(hit) }; })()`);
  await openPalette();
  await type(b, 'general');
  const wide = { hints: await hinted(), actions: await actions() };
  await press(b, 'Escape');
  await size(b, 390, 844, true);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await waitFor(b, 'phone layout', "document.body.dataset.layout === 'phone'");
  await b.evaluate('document.activeElement?.blur()');
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette on the phone', q('#palette') + '.open');
  await type(b, 'general');
  const phone = { hints: await hinted(), actions: await actions() };
  await b.evaluate(q('#palette [data-action=row-actions]') + '.focus()');
  const focused = await actions();
  await press(b, 'Escape');
  assert.deepEqual([wide.hints, phone.hints], [0, 0], 'no key hint is drawn');
  assert.ok(wide.actions?.hit && wide.actions.w > 1, 'wide: the Actions button is drawn: ' + JSON.stringify(wide));
  assert.ok(phone.actions && phone.actions.w <= 1 && /^Actions for /.test(phone.actions.name), 'phone: kept for screen readers only: ' + JSON.stringify(phone));
  assert.ok(focused?.hit && focused.w > 1 && focused.h > 1, 'phone: shown when focused: ' + JSON.stringify(focused));
});

// ------------------------------------------------------------------ round 4
// Another tab of this browser: an about:blank frame shares this page's
// storage, so its write fires a real `storage` event here.
const otherTab = (keybinds) => b.evaluate(`(() => {
  let f = document.getElementById('other-tab');
  if (!f) { f = document.createElement('iframe'); f.id = 'other-tab'; f.hidden = true; document.body.append(f); }
  f.contentWindow.localStorage.setItem('noise.keybinds.v1', ${JSON.stringify(JSON.stringify(keybinds))});
})()`);
const focusedCtl = () => b.evaluate("document.activeElement?.dataset?.record ? 'record:' + document.activeElement.dataset.record : document.activeElement?.dataset?.action || document.activeElement?.id || document.activeElement?.tagName");
// Channels a check needs, made once through the host.
const made = {};
async function channel(name) {
  if (!made[name]) made[name] = (await hostApi('jamie', 'account', { op: 'create_channel', name, kind: 'text', private: false, section_id: null })).channel_id;
  return made[name];
}

check(18, 'a key freed in another tab is taken by Use it (at once, not asked again)', async () => {
  await warnMute();
  // The other tab gives mute another key: Ctrl Shift M is free.
  await otherTab({ mute: 'Mod+Shift+U' });
  await waitFor(b, 'the warning says free', "/^Ctrl Shift M is free now/.test(document.querySelector('.kb-warn b')?.textContent || '')", 3000);
  const label = await b.evaluate("document.querySelector('.kb-warn [data-action=replace]')?.textContent");
  await click(b, '.kb-warn [data-action=replace]');
  await waitFor(b, 'taken', `document.querySelector('[data-record="palette"]')?.textContent === 'Ctrl Shift M'`, 3000);
  const keys = await bindings(b);
  const warn = await b.evaluate("!!document.querySelector('.kb-warn')");
  await click(b, '#settings-close');
  assert.equal(label, 'Use it', 'a free key offers a plain Use it');
  assert.equal(warn, false, 'no warning is left');
  assert.deepEqual([keys.palette, keys.mute], ['Mod+Shift+M', 'Mod+Shift+U']);
});

check('18b', 'Use it here on a key freed meanwhile (no event yet) takes it at once', async () => {
  await warnMute();
  await b.evaluate("localStorage.setItem('noise.keybinds.v1', JSON.stringify({ mute: 'Mod+Shift+U' }))");
  await click(b, '.kb-warn [data-action=replace]');
  await waitFor(b, 'taken', `document.querySelector('[data-record="palette"]')?.textContent === 'Ctrl Shift M'`, 3000);
  const keys = await bindings(b);
  await click(b, '#settings-close');
  assert.deepEqual([keys.palette, keys.mute], ['Mod+Shift+M', 'Mod+Shift+U']);
});

check(19, 'the recorder ignores an input method’s keys and keeps listening', async () => {
  await fresh();
  await openKeybinds();
  await recordKey('palette');
  const recording = () => b.evaluate(`!!document.querySelector('[data-record="palette"] .rec') && document.activeElement?.dataset.record === 'palette'`);
  // A composing Esc (the IME cancels its composition).
  await b.evaluate(`document.querySelector('[data-record="palette"]').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', isComposing: true, bubbles: true, cancelable: true }))`);
  await wait(100);
  const afterComposingEsc = await recording();
  // Keys the IME takes: Process (keyCode 229), here on the physical G and Esc.
  await b.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Process', code: 'KeyG', windowsVirtualKeyCode: 229, nativeVirtualKeyCode: 229 });
  await b.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Process', code: 'KeyG', windowsVirtualKeyCode: 229, nativeVirtualKeyCode: 229 });
  await b.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 229, nativeVirtualKeyCode: 229 });
  await b.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 229, nativeVirtualKeyCode: 229 });
  await wait(150);
  const afterProcess = await recording();
  const key = (await bindings(b)).palette;
  await press(b, 'Escape');
  await click(b, '#settings-close');
  assert.deepEqual({ afterComposingEsc, afterProcess, key }, { afterComposingEsc: true, afterProcess: true, key: 'Mod+K' }, 'still recording, nothing saved');
});

// German AltGr Q types "@" (Windows reports Ctrl and Alt).
async function altGrQ(text) {
  const base = { modifiers: 3, key: '@', code: 'KeyQ', windowsVirtualKeyCode: 81, nativeVirtualKeyCode: 81 };
  await b.send('Input.dispatchKeyEvent', { ...base, type: text ? 'keyDown' : 'rawKeyDown', ...(text ? { text: '@', unmodifiedText: 'q' } : {}) });
  await b.send('Input.dispatchKeyEvent', { ...base, type: 'keyUp' });
  await wait(150);
}

check(20, 'AltGr typing a character is refused by the recorder', async () => {
  await fresh();
  await openKeybinds();
  await recordKey('palette');
  await altGrQ(false);
  await waitFor(b, 'a warning', "!!document.querySelector('.kb-warn b')", 3000);
  const warn = await b.evaluate("document.querySelector('.kb-warn b').textContent");
  const key = (await bindings(b)).palette;
  await click(b, '#settings-close');
  assert.match(warn, /AltGr.*types “@” on this layout/, warn);
  assert.equal(key, 'Mod+K', 'not recorded');
});

check('20b', 'a stored Ctrl Alt @ never takes AltGr’s @ from the composer', async () => {
  await fresh({ keybinds: { palette: 'Mod+Alt+@' } });
  await b.evaluate(`(() => { const m = ${q('#message')}; m.focus(); m.value = ''; m.dispatchEvent(new Event('input')); })()`);
  await b.evaluate("window.__altgr = null; window.addEventListener('keydown', (e) => { if (e.key === '@') setTimeout(() => { window.__altgr = e.defaultPrevented; }); }, { once: true })");
  await altGrQ(true);
  const st = await b.evaluate(`[${q('#palette')}.open, window.__altgr]`);
  if (st[0]) await press(b, 'Escape');
  await b.evaluate(`(() => { const m = ${q('#message')}; m.value = ''; m.dispatchEvent(new Event('input')); })()`);
  assert.deepEqual(st, [false, false], 'the palette stays closed and the key is not taken from the composer');
});

check(21, 'modified arrows and Backspace edit the query; they never enter or leave a row’s actions', async () => {
  await fresh();
  await openPalette();
  await type(b, 'lfg');
  const st = () => b.evaluate(`[${q('#palette-scope')}.hidden, ${q('#palette-input')}.value]`);
  await press(b, 'ArrowRight', { ctrl: true, shift: true });
  const a = await st();
  await press(b, 'ArrowRight', { shift: true });
  const b2 = await st();
  await press(b, 'ArrowRight', { alt: true });
  const c = await st();
  // Plain → at the end enters the actions; modified ← and Backspace there stay.
  await b.evaluate(`(() => { const i = ${q('#palette-input')}; i.setSelectionRange(i.value.length, i.value.length); })()`);
  await press(b, 'ArrowRight');
  const entered = await st();
  await press(b, 'Backspace', { ctrl: true });
  const d = await st();
  await press(b, 'ArrowLeft', { shift: true });
  const e = await st();
  await press(b, 'Escape');
  assert.deepEqual(a, [true, 'lfg'], 'Ctrl Shift → keeps the query and the list');
  assert.deepEqual(b2, [true, 'lfg'], 'Shift →');
  assert.deepEqual(c, [true, 'lfg'], 'Alt →');
  assert.deepEqual(entered, [false, ''], 'plain → enters the actions');
  assert.deepEqual([d[0], e[0]], [false, false], 'Ctrl Backspace and Shift ← stay in the actions');
});

check(22, 'every place found by "s" highlights its s (news included)', async () => {
  await fresh();
  await channel('news');
  await waitFor(b, '#news listed', `[...document.querySelectorAll('#channels button[data-id]')].some((x) => x.textContent.includes('news'))`, 10000);
  await openPalette();
  await search('s');
  const list = await b.evaluate(`[...document.querySelectorAll('#palette [role=option]')].filter((r) => r.dataset.type !== 'action').map((r) => ({ name: r.querySelector('.pal-name').textContent, marks: [...r.querySelectorAll('mark')].map((m) => m.textContent.toLowerCase()).join('') }))`);
  await press(b, 'Escape');
  assert.ok(list.some((r) => r.name === 'news'), 'news is listed: ' + JSON.stringify(list));
  const bad = list.filter((r) => r.marks !== 's');
  assert.deepEqual(bad, [], 'each row marks one s');
});

check(23, 'a change in another tab keeps keyboard focus on the same key button', async () => {
  await fresh();
  await openKeybinds();
  await b.evaluate(`document.querySelector('[data-record="mute"]').focus()`);
  await otherTab({ deafen: 'Mod+Shift+U' });
  await waitFor(b, 'redrawn', `document.querySelector('[data-record="deafen"]')?.textContent === 'Ctrl Shift U'`, 3000);
  const at = await focusedCtl();
  // A reset button that goes away hands focus to its row's key.
  await b.evaluate(`document.querySelector('.kbrow-wrap[data-id="deafen"] .kb-default').focus()`);
  await otherTab({});
  await waitFor(b, 'deafen back', `document.querySelector('[data-record="deafen"]')?.textContent === 'Ctrl Shift D'`, 3000);
  const at2 = await focusedCtl();
  await click(b, '#settings-close');
  assert.equal(at, 'record:mute', 'focus stays on mute’s key button');
  assert.equal(at2, 'record:deafen', 'focus goes to the row’s key when its reset is gone');
});

check(24, 'a 64-character channel name: the scope is cut short, the query and Close stay (1440, 820, 390)', async () => {
  const name = 'w'.repeat(64);
  await fresh();
  await channel(name);
  const out = [];
  for (const [w, hgt, mobile] of [[1440, 900, false], [820, 560, false], [390, 844, true]]) {
    await size(b, w, hgt, mobile);
    await b.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await wait(300);
    await b.evaluate('document.activeElement?.blur()');
    await press(b, 'k', { ctrl: true });
    await waitFor(b, 'palette', q('#palette') + '.open && document.activeElement?.id === "palette-input"', 3000);
    await type(b, 'wwwwwwww');
    await waitFor(b, 'the channel selected', `document.querySelector('#palette [role=option][aria-selected=true] .pal-name')?.textContent === ${JSON.stringify(name)}`, 3000);
    await press(b, 'ArrowRight');
    await waitFor(b, 'scoped', '!' + q('#palette-scope') + '.hidden', 3000);
    const m = await b.evaluate(`(() => {
      const d = ${q('#palette')}.getBoundingClientRect(), i = ${q('#palette-input')}, s = ${q('#palette-scope')}, c = ${q('#palette .pal-close')};
      const cr = c.getBoundingClientRect();
      return { input: i.getBoundingClientRect().width, closeIn: cr.width > 0 && cr.left >= d.left && cr.right <= d.right + 0.5, cut: (() => { const n = s.querySelector('.pal-scope-name'); return !!n && n.scrollWidth > n.clientWidth && getComputedStyle(n).textOverflow === 'ellipsis'; })(), title: s.title, label: i.getAttribute('aria-label') };
    })()`);
    await press(b, 'Escape');
    out.push({ w, ...m });
  }
  for (const m of out) {
    assert.ok(m.input >= 90, m.w + ': the query keeps its width: ' + JSON.stringify(m));
    assert.ok(m.closeIn, m.w + ': Close inside the palette: ' + JSON.stringify(m));
    assert.ok(m.cut, m.w + ': the name is cut with an ellipsis: ' + JSON.stringify(m));
    assert.ok(m.title.includes('#' + name), m.w + ': the whole name in the title');
    assert.ok(m.label.includes(name), m.w + ': and in the box’s name');
  }
});

check(25, 'touch screen readers reach a row’s Actions button', async () => {
  await fresh();
  await size(b, 390, 844, true);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await waitFor(b, 'phone layout', "document.body.dataset.layout === 'phone'");
  await b.evaluate('document.activeElement?.blur()');
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  await type(b, 'lfg');
  const dom = await b.evaluate(`(() => {
    const btn = document.querySelector('#palette [data-action=row-actions]');
    return btn && { hidden: btn.closest('[aria-hidden=true]') !== null, inOption: !!btn.closest('[role=option], [role=listbox]'), tab: btn.tabIndex, name: btn.getAttribute('aria-label'), shown: btn.checkVisibility() };
  })()`);
  const { nodes } = await b.send('Accessibility.getFullAXTree', {});
  const ax = nodes.find((n) => !n.ignored && n.role?.value === 'button' && n.name?.value === 'Actions for #lfg');
  // Activating it (a screen reader's double tap is a click) opens the actions.
  await b.evaluate("document.querySelector('#palette [data-action=row-actions]').click()");
  await waitFor(b, 'actions', '!' + q('#palette-scope') + '.hidden', 3000);
  await press(b, 'Escape');
  assert.deepEqual(dom, { hidden: false, inOption: false, tab: -1, name: 'Actions for #lfg', shown: true }, 'a named button, outside the listbox, out of the Tab order');
  assert.ok(ax, 'it is in the accessibility tree as a button named "Actions for #lfg"');
});

check(26, 'every aria id reference in the palette, the sheet and Keybinds resolves', async () => {
  await fresh();
  const dangling = (root) => `[...document.querySelectorAll('${root}, ${root} *')].flatMap((el) => ['aria-labelledby', 'aria-describedby', 'aria-controls', 'aria-activedescendant', 'aria-owns', 'aria-details', 'aria-errormessage']
    .flatMap((a) => (el.getAttribute(a) || '').split(/\\s+/).filter(Boolean).filter((id) => !document.getElementById(id)).map((id) => (el.id || el.className || el.tagName) + ' ' + a + '=' + id)))`;
  await openPalette();
  await type(b, 'lfg');
  const pal = await b.evaluate(dangling('#palette'));
  await press(b, 'ArrowRight');
  const scoped = await b.evaluate(dangling('#palette'));
  await press(b, 'Escape');
  await b.evaluate('document.activeElement?.blur()');
  await b.evaluate("window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }))");
  await waitFor(b, 'sheet', q('#shortcut-sheet') + '.open');
  const sheet = await b.evaluate(dangling('#shortcut-sheet'));
  const names = await b.evaluate(`[...document.querySelectorAll('#shortcut-sheet dl')].map((d) => d.getAttribute('aria-labelledby').split(/\\s+/).map((id) => document.getElementById(id)?.textContent).join(' '))`);
  await press(b, 'Escape');
  await openKeybinds();
  await recordKey('palette');
  await press(b, 'm', { ctrl: true, shift: true });
  await waitFor(b, 'warning', "!!document.querySelector('.kb-warn')", 3000);
  const kb = await b.evaluate(dangling('#keybinds-page'));
  await click(b, '#settings-close');
  assert.deepEqual({ pal, scoped, sheet, kb }, { pal: [], scoped: [], sheet: [], kb: [] });
  assert.deepEqual(names, ['Keyboard shortcuts'], 'the sheet’s one list is named by its title');
});

check(27, 'Shift Tab while holding push to talk on the Hold to talk button keeps talking until the key comes up', async () => {
  await pttG();
  await b.evaluate(q('[data-action=hold-to-talk]') + '.focus()');
  await keyDown(b, 'g');
  await waitFor(b, 'G talks', q('[data-action=hold-to-talk]') + ".getAttribute('aria-pressed') === 'true'", 3000);
  // Backwards: Hold to talk can be the page's last tab stop, and Tab out of
  // the page blurs it, which releases push to talk by design.
  await press(b, 'Tab', { shift: true });
  const moved = await b.evaluate("document.activeElement !== document.body && document.activeElement?.dataset.action !== 'hold-to-talk'");
  const held = await talking();
  await keyUp(b, 'g');
  await waitFor(b, 'released by G', q('[data-action=hold-to-talk]') + ".getAttribute('aria-pressed') === 'false'", 3000);
  assert.equal(moved, true, 'Tab moved focus off the button');
  assert.equal(held, 'true', 'and push to talk is still held');
});

// ------------------------------------------------------------------ round 5
const raw = async (init) => {
  await b.send('Input.dispatchKeyEvent', { ...init, type: 'rawKeyDown' });
  await b.send('Input.dispatchKeyEvent', { ...init, type: 'keyUp' });
  await wait(120);
};
const querySel = () => b.evaluate(`(() => { const i = ${q('#palette-input')}; return [${q('#palette')}.open, i.value, i.selectionStart, i.selectionEnd]; })()`);
async function paletteWith(keybinds, text) {
  await fresh({ keybinds });
  await b.evaluate('document.activeElement?.blur()');
  await b.evaluate("window.dispatchEvent(new CustomEvent('noise:palette', { cancelable: true }))");
  await waitFor(b, 'palette', q('#palette') + '.open && document.activeElement?.id === "palette-input"', 3000);
  await type(b, text);
}

check(28, 'a refused AltGr key stays refused when another tab changes the bindings', async () => {
  await fresh();
  await openKeybinds();
  await recordKey('palette');
  await altGrQ(false);
  await waitFor(b, 'AltGr refused', "/AltGr/.test(document.querySelector('.kb-warn b')?.textContent || '')", 3000);
  await otherTab({ deafen: 'Mod+Shift+U' });
  await waitFor(b, 'redrawn', `document.querySelector('[data-record="deafen"]')?.textContent.includes('Ctrl Shift U')`, 3000);
  await wait(200);
  const st = await b.evaluate("[document.querySelector('.kb-warn b')?.textContent || '', !!document.querySelector('.kb-warn [data-action=replace]')]");
  const key = (await bindings(b)).palette;
  await click(b, '#settings-close');
  assert.match(st[0], /AltGr/, 'still the AltGr refusal: ' + st[0]);
  assert.equal(st[1], false, 'nothing offers to use it');
  assert.equal(key, 'Mod+K');
});

check(29, 'the palette query ignores an input method’s Ctrl Process (keyCode 229)', async () => {
  await paletteWith(null, 'gen');
  await raw({ modifiers: 2, key: 'Process', code: 'KeyK', windowsVirtualKeyCode: 229, nativeVirtualKeyCode: 229 });
  const st = await querySel();
  await press(b, 'Escape');
  assert.deepEqual(st, [true, 'gen', 3, 3], 'the query is not selected');
});

check('29b', 'the palette query types AltGr’s "[" (trusted input) under a stored Ctrl Alt [ palette key', async () => {
  await paletteWith({ palette: 'Mod+Alt+[' }, 'gen');
  await trusted({ key: '[', code: 'Digit8', vk: 56, ctrl: true, alt: true, text: '[' });
  const st = await querySel();
  await press(b, 'Escape');
  assert.deepEqual(st, [true, 'gen[', 4, 4], 'the "[" is typed and the query is not selected');
});

check('29c', 'the palette query keeps Alt ↓ when the palette key is Alt ↓ (the box owns its arrows)', async () => {
  await paletteWith({ palette: 'Alt+ArrowDown', 'channel-next': '' }, 'gen');
  await press(b, 'ArrowDown', { alt: true });
  const st = await querySel();
  await press(b, 'Escape');
  assert.deepEqual([st[2], st[3]], [3, 3], 'the query is not selected');
});

// Every handler in the WP9 listener list, with an input method's keys:
// nothing is prevented, nothing opens or closes, focus stays.
// `root` is a selector; `page` takes everything outside the dialogs. Each
// keydown goes to every control and container (window and document
// handlers see it as it bubbles); keyup follows so nothing stays held.
const replay = (root, page = false) => b.evaluate(`(() => {
  const keys = ['Enter', ' ', 'Escape', 'ArrowDown', 'ArrowUp', 'ArrowLeft', 'ArrowRight', 'Home', 'End', 'PageUp', '?', '+', '-', '0', 'k', 'v', 'g', 'Tab', 'Backspace'];
  const code = (k) => k === ' ' ? 'Space' : /^[a-z]$/.test(k) ? 'Key' + k.toUpperCase() : /^[0-9]$/.test(k) ? 'Digit' + k : k;
  const variants = (key) => [{ key, code: code(key), isComposing: true }, { key, code: code(key), keyCode: 229 }, { key: 'Process', code: code(key), keyCode: 229 },
    { key: 'Unidentified', code: code(key) }, { key, code: code(key), isComposing: true, ctrlKey: true }, { key, code: code(key), keyCode: 229, altKey: true, shiftKey: true }];
  const m = document.querySelector('#message');
  const state = () => JSON.stringify([[...document.querySelectorAll('dialog[open], :popover-open')].map((d) => d.id || d.className), document.activeElement?.id || document.activeElement?.className,
    document.body.dataset.navOpen, location.hash, document.querySelector('#channel-name')?.textContent, m?.value, document.querySelector('[data-action=hold-to-talk]')?.getAttribute('aria-pressed'),
    document.querySelector('#me-mute')?.getAttribute('aria-pressed'), document.querySelector('#palette-input')?.value, document.querySelector('#palette [aria-selected=true]')?.id]);
  const before = state();
  const hits = [];
  const all = ${page} ? [...document.querySelectorAll('body, body *')].filter((el) => !el.closest('dialog')) : [...document.querySelectorAll('${root}, ${root} *')];
  const targets = all.filter((el) => el.matches('body, ${root}, button, input, textarea, select, a, [tabindex], [role], [contenteditable], dialog, ul, ol, section, main, nav, aside') && el.checkVisibility?.() !== false);
  const sane = new KeyboardEvent('keydown', { keyCode: 229 }).keyCode === 229;
  for (const el of targets) for (const key of keys) for (const init of variants(key)) {
    const e = new KeyboardEvent('keydown', { ...init, bubbles: true, cancelable: true, composed: true });
    el.dispatchEvent(e);
    el.dispatchEvent(new KeyboardEvent('keyup', { ...init, bubbles: true, cancelable: true, composed: true }));
    if (e.defaultPrevented && hits.length < 20) hits.push((el.id || el.className || el.tagName) + ' ' + JSON.stringify(init));
  }
  return { n: targets.length, sane, hits, same: state() === before, before, after: state() };
})()`);

check(30, 'an input method’s keys reach no handler: the page, the palette, the sheet, Keybinds, a call', async () => {
  // Each place is checked before the next is opened, so a failure names it.
  const clean = (where, r) => {
    assert.ok(r.n >= 3 && r.sane, where + ': handlers to try (' + r.n + ')');
    assert.deepEqual(r.hits, [], where + ': prevented');
    assert.ok(r.same, where + ': state changed ' + r.before + ' → ' + r.after);
  };
  await fresh();
  await joinLounge();
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  await waitFor(b, '#general', q('#channel-name') + ".textContent === 'general'");
  await b.evaluate(q('#message') + '.focus()');
  await b.evaluate(`(() => { const m = ${q('#message')}; m.value = 'draft'; m.dispatchEvent(new Event('input')); })()`);
  clean('page', await replay('#panes', true));
  await openPalette();
  await type(b, 'lfg');
  clean('palette', await replay('#palette'));
  await press(b, 'Escape');
  await b.evaluate('document.activeElement?.blur()');
  await b.evaluate("window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }))");
  await waitFor(b, 'sheet', q('#shortcut-sheet') + '.open');
  clean('sheet', await replay('#shortcut-sheet'));
  await press(b, 'Escape');
  await openKeybinds();
  await recordKey('palette');
  const kb = await replay('#keybinds-page');
  const still = await b.evaluate(`!!document.querySelector('[data-record="palette"] .rec')`);
  await press(b, 'Escape');
  await click(b, '#settings-close');
  clean('keybinds', kb);
  assert.equal(still, true, 'the recorder is still recording');
});

check('30b', 'the sheet ignores a composing ? (keyCode 229); Hold to talk ignores a composing Space', async () => {
  await fresh();
  await b.evaluate('document.activeElement?.blur()');
  await b.evaluate("window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }))");
  await waitFor(b, 'sheet', q('#shortcut-sheet') + '.open');
  await raw({ modifiers: 8, key: '?', code: 'Slash', windowsVirtualKeyCode: 229, nativeVirtualKeyCode: 229 });
  const sheetOpen = await b.evaluate(q('#shortcut-sheet') + '.open');
  if (sheetOpen) await press(b, 'Escape');
  await pttG();
  await b.evaluate(q('[data-action=hold-to-talk]') + '.focus()');
  await b.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Process', code: 'Space', windowsVirtualKeyCode: 229, nativeVirtualKeyCode: 229 });
  await wait(250);
  const talking1 = await talking();
  await b.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Process', code: 'Space', windowsVirtualKeyCode: 229, nativeVirtualKeyCode: 229 });
  await wait(100);
  assert.deepEqual({ sheetOpen, talking: talking1 }, { sheetOpen: true, talking: 'false' });
});

check(31, 'a macOS Option dead key (Option N for ã) never fires a binding in the composer', async () => {
  await fresh({ keybinds: { palette: 'Alt+N' } });
  await b.evaluate(`(() => { const m = ${q('#message')}; m.focus(); })()`);
  await raw({ modifiers: 1, key: 'Dead', code: 'KeyN', windowsVirtualKeyCode: 78, nativeVirtualKeyCode: 78 });
  const open = await b.evaluate(q('#palette') + '.open');
  if (open) await press(b, 'Escape');
  // And the recorder refuses it.
  await openKeybinds();
  await recordKey('mute');
  await raw({ modifiers: 1, key: 'Dead', code: 'KeyN', windowsVirtualKeyCode: 78, nativeVirtualKeyCode: 78 });
  const warn = await b.evaluate("document.querySelector('.kb-warn b')?.textContent || ''");
  const key = (await bindings(b)).mute;
  await press(b, 'Escape');
  await click(b, '#settings-close');
  assert.equal(open, false, 'the palette stays closed');
  assert.match(warn, /starts an accent/, 'refused: ' + warn);
  assert.equal(key, 'Mod+Shift+M');
});

check(32, 'focus on "Keep both" stays there when another tab changes an unrelated key', async () => {
  await warnMute();
  await b.evaluate("document.querySelector('.kb-warn [data-action=keep]').focus()");
  await otherTab({ golive: 'Mod+Shift+U' });
  await waitFor(b, 'redrawn', `document.querySelector('[data-record="golive"]')?.textContent.includes('Ctrl Shift U')`, 3000);
  const at = await b.evaluate("document.activeElement?.dataset.action || document.activeElement?.dataset.record || document.activeElement?.tagName");
  await click(b, '#settings-close');
  assert.equal(at, 'keep');
});

check('32b', 'Reset all keys hands focus to the first key', async () => {
  await fresh({ keybinds: { mute: 'Mod+Shift+U' } });
  await openKeybinds();
  await b.evaluate("document.querySelector('.kb-reset-all').focus()");
  await press(b, 'Enter');
  await waitFor(b, 'reset', "document.querySelector('.kb-reset-all').disabled", 3000);
  const at = await b.evaluate("document.activeElement?.dataset.record || document.activeElement?.tagName");
  await click(b, '#settings-close');
  assert.equal(at, 'palette', 'the first key button has focus');
});

check(33, 'the listbox holds only groups and options; the Actions button is outside it', async () => {
  await fresh();
  await size(b, 390, 844, true);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await waitFor(b, 'phone layout', "document.body.dataset.layout === 'phone'");
  await b.evaluate('document.activeElement?.blur()');
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  await type(b, 'lfg');
  const { nodes } = await b.send('Accessibility.getFullAXTree', {});
  const byId = new Map(nodes.map((n) => [n.nodeId, n]));
  const parent = new Map();
  for (const n of nodes) for (const c of n.childIds || []) parent.set(c, n.nodeId);
  const role = (n) => n?.role?.value;
  const listbox = nodes.find((n) => !n.ignored && role(n) === 'listbox' && n.name?.value === 'Results');
  // Every control under the listbox is an option or a group of options.
  const bad = [];
  const walk = (id, inOption) => {
    const n = byId.get(id);
    if (!n) return;
    const r = role(n);
    if (!n.ignored && !inOption && !['listbox', 'group', 'option', 'generic', 'none', 'StaticText', 'InlineTextBox'].includes(r)) bad.push(r + ' ' + (n.name?.value || ''));
    if (!n.ignored && inOption && ['button', 'link', 'checkbox', 'textbox'].includes(r)) bad.push(r + ' in an option: ' + (n.name?.value || ''));
    for (const c of n.childIds || []) walk(c, inOption || r === 'option');
  };
  if (listbox) walk(listbox.nodeId, false);
  const btn = nodes.find((n) => !n.ignored && role(n) === 'button' && n.name?.value === 'Actions for #lfg');
  const ancestry = [];
  for (let id = btn && parent.get(btn.nodeId); id; id = parent.get(id)) ancestry.push(role(byId.get(id)));
  const controls = await b.evaluate("document.querySelector('#palette [data-action=row-actions]')?.getAttribute('aria-controls')");
  await b.evaluate("document.querySelector('#palette [data-action=row-actions]')?.click()");
  const scoped = await b.evaluate('!' + q('#palette-scope') + '.hidden');
  await press(b, 'Escape');
  assert.ok(listbox, 'the listbox is in the tree');
  assert.deepEqual(bad, [], 'only groups and options in the listbox');
  assert.ok(btn, 'an "Actions for #lfg" button is in the tree');
  assert.ok(!ancestry.some((r) => ['listbox', 'option', 'group'].includes(r)), 'outside the listbox: ' + ancestry.join(' < '));
  assert.equal(controls, 'palette-list');
  assert.equal(scoped, true, 'it opens the actions');
});

check(34, 'touch: the scope chip is a Back button to the same results, query, selection and scroll', async () => {
  await fresh();
  await size(b, 390, 844, true);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await waitFor(b, 'phone layout', "document.body.dataset.layout === 'phone'");
  await b.evaluate('document.activeElement?.blur()');
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  await type(b, 'e');
  // A row further down, scrolled to.
  await b.evaluate(`(() => { const rows = [...document.querySelectorAll('#palette [role=option]')]; const r = rows.filter((x) => x.querySelector('.pal-acts')).at(-1); r.scrollIntoView({ block: 'center' }); window.__row = r.querySelector('.pal-name').textContent; window.__scroll = ${q('#palette-list')}.scrollTop; r.querySelector('.pal-acts').click(); })()`);
  await waitFor(b, 'actions', '!' + q('#palette-scope') + '.hidden', 3000);
  const chip = await b.evaluate(`(() => { const c = ${q('#palette-scope')}; return { tag: c.tagName, name: c.getAttribute('aria-label') || c.textContent }; })()`);
  await b.evaluate(q('#palette-scope') + '.click()');
  await wait(150);
  const back = await b.evaluate(`[${q('#palette-scope')}.hidden, ${q('#palette-input')}.value, document.querySelector('#palette [role=option][aria-selected=true] .pal-name')?.textContent, window.__row, ${q('#palette-list')}.scrollTop, window.__scroll]`);
  await press(b, 'Escape');
  assert.equal(chip.tag, 'BUTTON', 'the chip is a button');
  assert.match(chip.name, /Back to results/);
  assert.deepEqual(back.slice(0, 2), [true, 'e'], 'back to the results with the query');
  assert.equal(back[2], back[3], 'the same row selected');
  assert.ok(back[5] > 0 && Math.abs(back[4] - back[5]) <= 1, 'scrolled as it was: ' + back.slice(4));
});

check(35, 'a 64-character result keeps the footer inside the palette (1440, 820, 390)', async () => {
  const name = 'w'.repeat(64);
  await fresh();
  await channel(name);
  const out = [];
  for (const [w, hgt, mobile] of [[1440, 900, false], [820, 560, false], [390, 844, true]]) {
    await size(b, w, hgt, mobile);
    await b.send('Emulation.setTouchEmulationEnabled', { enabled: mobile, ...(mobile ? { maxTouchPoints: 5 } : {}) });
    await wait(300);
    await b.evaluate('document.activeElement?.blur()');
    await press(b, 'k', { ctrl: true });
    await waitFor(b, 'palette', q('#palette') + '.open');
    await type(b, 'wwwwwwww');
    await waitFor(b, 'selected', `document.querySelector('#palette [role=option][aria-selected=true] .pal-name')?.textContent === ${JSON.stringify(name)}`, 3000);
    out.push({ w, ...(await b.evaluate(`(() => {
      const d = ${q('#palette')}.getBoundingClientRect();
      const parts = [...document.querySelectorAll('#palette .pal-f > *')].map((x) => x.getBoundingClientRect());
      const does = document.querySelector('#palette .pal-enter .pal-does');
      return { inside: parts.every((r) => r.left >= d.left - 0.5 && r.right <= d.right + 0.5), title: does.title, text: does.textContent };
    })()`)) });
    await press(b, 'Escape');
  }
  for (const m of out) {
    assert.ok(m.inside, m.w + ': the footer stays inside: ' + JSON.stringify(m));
    assert.ok(m.title.includes(name) && m.text.includes(name), m.w + ': the whole name in its text and title');
  }
});

check(36, 'the palette as the mockup draws it: no focus rule; on a phone a rounded card at 110 px with four hints', async () => {
  await fresh();
  await openPalette();
  const rule = await b.evaluate(`getComputedStyle(document.querySelector('#palette .pal-in')).boxShadow`);
  await press(b, 'Escape');
  await size(b, 390, 844, true);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await waitFor(b, 'phone layout', "document.body.dataset.layout === 'phone'");
  await b.evaluate('document.activeElement?.blur()');
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  // The mockup's query. The card is as tall as its results (the mockup's
  // ~500 px holds cross-server rows and call suggestions this seed lacks).
  await type(b, 'lo');
  const card = await b.evaluate(`(() => {
    const d = ${q('#palette')}, r = d.getBoundingClientRect();
    return { top: Math.round(r.top), left: Math.round(r.left), w: Math.round(r.width), h: Math.round(r.height), radius: parseFloat(getComputedStyle(d).borderTopLeftRadius),
      hints: ['.pal-enter', '.pal-more', '.pal-move', '.pal-only'].filter((s) => d.querySelector('.pal-f ' + s)?.checkVisibility()).length };
  })()`);
  // The Esc chip is the close control (44 px to tap); a tap outside the card closes too.
  const chip = await b.evaluate(`(() => { const c = document.querySelector('#palette .pal-close'), r = c.getBoundingClientRect(); const x = r.left + r.width / 2, y = r.top + r.height / 2;
    return { text: c.textContent, hit: [document.elementFromPoint(x, y - 18), document.elementFromPoint(x, y + 18)].every((el) => el === c), x, y }; })()`);
  await b.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: chip.x, y: chip.y, button: 'left', clickCount: 1 });
  await b.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: chip.x, y: chip.y, button: 'left', clickCount: 1 });
  await wait(200);
  const closedByChip = !(await b.evaluate(q('#palette') + '.open'));
  await b.evaluate('document.activeElement?.blur()');
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette again', q('#palette') + '.open');
  await b.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: 195, y: 830, button: 'left', clickCount: 1 });
  await b.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: 195, y: 830, button: 'left', clickCount: 1 });
  await wait(200);
  const closedByBackdrop = !(await b.evaluate(q('#palette') + '.open'));
  assert.equal(rule, 'none', 'no focus rule under the query');
  assert.ok(Math.abs(card.top - 110) <= 2 && card.left === 0 && card.w === 390 && card.radius > 0, 'a rounded card at y 110, the screen’s width as drawn: ' + JSON.stringify(card));
  // Round 8: "lo" finds no action through a name in its label, so the card
  // has fewer rows than before.
  assert.ok(card.h >= 150 && card.top + card.h <= 844 - 40, 'a card sized to its results, clear of the bottom: ' + JSON.stringify(card));
  assert.equal(card.hints, 4, 'the four footer hints');
  assert.deepEqual([chip.text, chip.hit], ['Esc', true], 'an Esc chip with a 44 px target');
  assert.deepEqual([closedByChip, closedByBackdrop], [true, true], 'the chip and the backdrop close it');
});

check('36b', 'with an on-screen keyboard (the visual viewport 400 px of 844) the card fits it and its results scroll', async () => {
  await fresh();
  await size(b, 390, 844, true);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await waitFor(b, 'phone layout', "document.body.dataset.layout === 'phone'");
  await b.evaluate('document.activeElement?.blur()');
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  await type(b, 'e');
  // The keyboard opens: the layout viewport stays 844 tall, the visual
  // viewport shrinks to what is left above the keyboard.
  await b.evaluate("Object.defineProperty(visualViewport, 'height', { value: 400, configurable: true }); visualViewport.dispatchEvent(new Event('resize'))");
  await wait(400);
  const m = await b.evaluate(`(() => { const r = ${q('#palette')}.getBoundingClientRect(), l = ${q('#palette-list')}; return { top: r.top, bottom: r.bottom, inner: innerHeight, scrolls: l.scrollHeight > l.clientHeight && getComputedStyle(l).overflowY === 'auto' }; })()`);
  await press(b, 'Escape');
  await b.evaluate("delete visualViewport.height");
  assert.ok(m.bottom <= 400 && m.top >= 100, 'inside the part above the keyboard: ' + JSON.stringify(m));
  assert.ok(m.scrolls, 'the results scroll inside: ' + JSON.stringify(m));
});

check(37, 'the shortcut sheet is the mockup’s card: its rows and Formatting keys, about 346 wide, an All keybinds line, no scroll at 820 × 560', async () => {
  const out = {};
  for (const [w, hgt] of [[1440, 900], [820, 560]]) {
    await fresh();
    await size(b, w, hgt);
    await wait(200);
    await b.evaluate('document.activeElement?.blur()');
    await b.evaluate("window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }))");
    await waitFor(b, 'sheet', q('#shortcut-sheet') + '.open');
    out[w] = await b.evaluate(`(() => { const d = ${q('#shortcut-sheet')}, r = d.getBoundingClientRect();
      return { w: Math.round(r.width), h: Math.round(r.height), scroll: d.scrollHeight > d.clientHeight + 1,
        rows: [...d.querySelectorAll('.keys dd .keys-label')].map((x) => x.textContent), link: d.querySelector('.sheet-edit')?.textContent,
        formatting: [d.querySelector('.format-title')?.textContent, d.querySelectorAll('.keys > .keys-label').length] }; })()`);
    await press(b, 'Escape');
  }
  const s = out[1440];
  assert.deepEqual(s.rows, ['Jump to anything', 'Previous / next channel', 'Next unread channel', 'Close the open panel or popup', 'Mark channel read', 'Stream stats / stop watching', 'Mute', 'Deafen', 'Push-to-talk', 'Pop out / Theater / Fullscreen'], 'the mockup’s rows, plus the stream keys P, T and F (WP7)');
  // WP7 adds one row (Pop out / Theater / Fullscreen, Sol's WP7 review). At
  // the mockup's line height (13 px × 1.45) it wraps to two lines, as the
  // mockup's own Stream stats and Push to talk rows do: 2 × 19 + 6 px gap.
  // The composer's Formatting keys follow the list (one short group).
  assert.deepEqual(s.formatting, ['Formatting', 4], 'the Formatting group: ' + JSON.stringify(s));
  assert.ok(Math.abs(s.w - 346) <= 12 && s.h <= 340 + 44 + 140, 'about 346 × 510: ' + JSON.stringify(s));
  assert.equal(s.link, 'All keybinds');
  assert.equal(out[820].scroll, false, 'no scrolling at 820 × 560: ' + JSON.stringify(out[820]));
});

check('37b', 'Keybinds: a refused key’s warning stands under the row, which is still recording', async () => {
  await fresh();
  await openKeybinds();
  await recordKey('golive');
  // Ctrl Shift I never reaches a page (the browser keeps it), so it is sent as an event.
  await b.evaluate(`document.querySelector('[data-record="golive"]').dispatchEvent(new KeyboardEvent('keydown', { key: 'I', code: 'KeyI', ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true }))`);
  await waitFor(b, 'warning', "!!document.querySelector('.kb-warn')", 3000);
  const st = await b.evaluate(`(() => { const row = document.querySelector('.kbrow-wrap[data-id="golive"]');
    return { recording: !!row.querySelector('[data-record] .rec'), under: !!row.querySelector('.kbrow + .kb-warn, .kbrow ~ .kb-warn'), text: row.querySelector('.kb-warn b')?.textContent, focus: document.activeElement?.dataset.record }; })()`);
  // The next key is taken at once.
  await press(b, 'g', { ctrl: true, shift: true });
  await wait(200);
  const after = await b.evaluate(`[document.querySelector('[data-record="golive"]').textContent, !!document.querySelector('.kb-warn')]`);
  await click(b, '#settings-close');
  assert.deepEqual({ ...st, text: /developer tools/.test(st.text) }, { recording: true, under: true, text: true, focus: 'golive' }, JSON.stringify(st));
  assert.deepEqual(after, ['Ctrl Shift G', false], 'another key replaces it and the warning goes');
});

// ------------------------------------------------------------------ round 6
const setMap = (entries) => b.evaluate(`import(new URL('shortcuts.mjs', document.querySelector('script[src*=app]').src).href).then((K) => K.setLayoutMap(${entries ? 'new Map(' + JSON.stringify(entries) + ')' : 'null'}))`);
// A trusted key as the browser's input pipeline delivers it (CDP), with the
// text it types, so a key that is not taken inserts its character.
async function trusted({ key, code, vk, ctrl = false, alt = false, shift = false, text = '' }) {
  const base = { modifiers: (alt ? 1 : 0) | (ctrl ? 2 : 0) | (shift ? 8 : 0), key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk };
  await b.send('Input.dispatchKeyEvent', { ...base, type: text ? 'keyDown' : 'rawKeyDown', ...(text ? { text, unmodifiedText: text } : {}) });
  await b.send('Input.dispatchKeyEvent', { ...base, type: 'keyUp' });
  await wait(150);
}
const GERMAN = [['KeyQ', 'q'], ['KeyE', 'e'], ['KeyZ', 'y'], ['KeyY', 'z'], ['Digit8', '8'], ['Digit7', '7'], ['KeyK', 'k']];
const composerValue = () => b.evaluate(q('#message') + '.value');
const clearComposer = () => b.evaluate(`(() => { const m = ${q('#message')}; m.value = ''; m.dispatchEvent(new Event('input')); })()`);
// Close Settings and wait for its `close` event, where the dialog gives focus
// back to its opener: that is a task after `open` turns false, so a check
// that focuses the composer right after the click could lose it to the opener.
async function closeSettings() {
  await b.evaluate("window.__settingsClosed = new Promise((r) => document.querySelector('#settings-editor').addEventListener('close', r, { once: true })); void 0");
  await click(b, '#settings-close');
  await waitFor(b, 'settings closed', '!' + q('#settings-editor') + '.open');
  await b.evaluate('window.__settingsClosed.then(() => true)');
}

check(38, 'Esc while an input method composes (trusted, composition active) leaves the palette open; once it ends, and right after a commit, Esc closes', async () => {
  await fresh();
  await openPalette();
  const esc = async () => {
    await b.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 });
    await b.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 });
  };
  await b.evaluate(`(() => { window.__ime = { cancels: 0, ends: 0 };
    ${q('#palette')}.addEventListener('cancel', () => { window.__ime.cancels++; });
    document.addEventListener('compositionend', () => { window.__ime.ends++; }, true); })()`);
  // A composition is genuinely active (compositionstart, no end) when the
  // real Escape comes: Chromium sends it composing and fires the dialog's
  // native cancel, which the palette leaves alone. CDP's key does not reach
  // the input method, so the composition is still there afterwards (a real
  // IME ends it with that Esc); it is ended as the IME would, by an empty
  // composition, and the next Esc closes.
  await b.send('Input.imeSetComposition', { text: 'か', selectionStart: 1, selectionEnd: 1 });
  await wait(150);
  const before = await b.evaluate(`({ value: ${q('#palette-input')}.value, ends: window.__ime.ends })`);
  await esc();
  await wait(300);
  const during = await b.evaluate(`({ open: ${q('#palette')}.open, cancels: window.__ime.cancels, ends: window.__ime.ends })`);
  await b.send('Input.imeSetComposition', { text: '', selectionStart: 0, selectionEnd: 0 });
  await wait(150);
  const ended = await b.evaluate('window.__ime.ends');
  await esc();
  await wait(300);
  const afterEnd = !(await b.evaluate(q('#palette') + '.open'));
  // Compose again, commit, and Esc at once: no wait after compositionend.
  await openPalette();
  await b.evaluate(`(() => { window.__ime = {}; const d = document;
    d.addEventListener('compositionend', () => { window.__ime.end = performance.now(); }, { capture: true, once: true });
    addEventListener('keydown', (e) => { if (e.key === 'Escape' && window.__ime.down == null) window.__ime.down = performance.now(); }, true); })()`);
  await b.send('Input.imeSetComposition', { text: 'き', selectionStart: 1, selectionEnd: 1 });
  await b.send('Input.insertText', { text: 'き' });
  await esc();
  await wait(300);
  const closed = !(await b.evaluate(q('#palette') + '.open'));
  const gap = await b.evaluate('window.__ime.down - window.__ime.end');
  if (!closed) await press(b, 'Escape');
  console.log('     composing Esc: ' + JSON.stringify(during) + '; Esc ' + gap.toFixed(1) + ' ms after a commit');
  assert.deepEqual(before, { value: 'か', ends: 0 }, 'the composition is active in the query');
  assert.deepEqual(during, { open: true, cancels: 1, ends: 0 }, 'the composing Esc brought the browser’s cancel, mid-composition, and the palette stayed open');
  // A trusted character key during composition must leave a simultaneous
  // requestClose alone. The key's default action fires beforeinput after
  // the app's capture guard, within the same dispatch.
  await openPalette();
  await b.send('Input.imeSetComposition', { text: 'き', selectionStart: 1, selectionEnd: 1 });
  await b.evaluate(`${q('#palette-input')}.addEventListener('beforeinput', (e) => {
    window.__imeBeforeInput = e.isTrusted;
    document.querySelector('#palette').requestClose();
  }, { once: true })`);
  await trusted({ key: 'a', code: 'KeyA', vk: 65, text: 'a' });
  assert.equal(await b.evaluate('window.__imeBeforeInput'), true, 'the trusted character reached beforeinput');
  assert.equal(await b.evaluate(q('#palette') + '.open'), false, 'a close request during the composing character closes');
  assert.equal(ended, 1, 'the composition ended');
  assert.equal(afterEnd, true, 'then Esc closes it');
  assert.ok(gap >= 0 && gap < 250, 'the Esc came within 250 ms of the commit: ' + gap);
  assert.equal(closed, true, 'an Esc right after a commit closes it');
});

// Round 7: without a layout map Ctrl Alt @ may be AltGr typing "@" or a real
// chord: the stored key is kept, never fires in a text field, fires outside.
check(39, 'AltGr Q "@" (trusted, no layout map) types into the composer under a stored Ctrl Alt @', async () => {
  await fresh({ keybinds: { palette: 'Mod+Alt+@' } });
  await setMap(null);
  await b.evaluate(q('#message') + '.focus()');
  await clearComposer();
  await trusted({ key: '@', code: 'KeyQ', vk: 81, ctrl: true, alt: true, text: '@' });
  const st = [await b.evaluate(q('#palette') + '.open'), await composerValue(), (await bindings(b)).palette];
  if (st[0]) await press(b, 'Escape');
  await clearComposer();
  await b.evaluate('document.activeElement?.blur()');
  await trusted({ key: '@', code: 'KeyQ', vk: 81, ctrl: true, alt: true });
  const outside = await b.evaluate(q('#palette') + '.open');
  if (outside) await press(b, 'Escape');
  assert.deepEqual(st, [false, '@', 'Mod+Alt+@'], 'the palette stays closed, "@" is typed, and the stored key is kept');
  assert.equal(outside, true, 'outside a text field the stored Ctrl Alt @ opens it');
});

check('39b', 'AltGr 8 "[" (German layout map) opens nothing outside a text field, under a stored Ctrl Alt [', async () => {
  await fresh({ keybinds: { palette: 'Mod+Alt+[' } });
  await setMap(GERMAN);
  await b.evaluate('document.activeElement?.blur()');
  await trusted({ key: '[', code: 'Digit8', vk: 56, ctrl: true, alt: true });
  const open = await b.evaluate(q('#palette') + '.open');
  if (open) await press(b, 'Escape');
  // Without a map, in the composer: the "[" is typed.
  await setMap(null);
  await b.evaluate(q('#message') + '.focus()');
  await clearComposer();
  await trusted({ key: '[', code: 'Digit8', vk: 56, ctrl: true, alt: true, text: '[' });
  const st = [await b.evaluate(q('#palette') + '.open'), await composerValue()];
  if (st[0]) await press(b, 'Escape');
  await clearComposer();
  // The binding still works as a shortcut: Ctrl Alt [ on its own key.
  await setMap(null);
  await b.evaluate('document.activeElement?.blur()');
  await trusted({ key: '[', code: 'BracketLeft', vk: 219, ctrl: true, alt: true });
  const real = await b.evaluate(q('#palette') + '.open');
  if (real) await press(b, 'Escape');
  assert.equal((await bindings(b)).palette, 'Mod+Alt+[', 'the stored key is a real one and stays');
  assert.equal(open, false, 'AltGr 8 does not open the palette outside a text field');
  assert.deepEqual(st, [false, '['], 'nor in the composer, where it types "["');
  assert.equal(real, true, 'Ctrl Alt [ on the [ key still opens it');
});

check('39c', 'the recorder takes Firefox’s Ctrl Alt ; (AltGraph reported, no layout map)', async () => {
  await fresh();
  await openKeybinds();
  await setMap(null);
  await recordKey('palette');
  await b.evaluate(`document.querySelector('[data-record="palette"]').dispatchEvent(new KeyboardEvent('keydown', { key: ';', code: 'Semicolon', ctrlKey: true, altKey: true, modifierAltGraph: true, bubbles: true, cancelable: true }))`);
  await wait(200);
  const st = [await b.evaluate("document.querySelector('.kb-warn b')?.textContent || ''"), (await bindings(b)).palette, await b.evaluate(`new KeyboardEvent('keydown', { modifierAltGraph: true }).getModifierState('AltGraph')`)];
  await click(b, '#settings-close');
  assert.equal(st[2], true, 'the event reports AltGraph');
  assert.deepEqual(st.slice(0, 2), ['', 'Mod+Alt+;'], 'recorded, not refused as AltGr');
});

check(40, 'a screen reader’s focus on another option makes it the active result (the footer’s Actions follow)', async () => {
  await phone();
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  await type(b, 'e');
  const target = await b.evaluate(`(() => { const rows = [...document.querySelectorAll('#palette [role=option]')]; const r = rows.find((x) => x.getAttribute('aria-selected') !== 'true' && x.dataset.type !== 'action' && x.querySelector('.pal-acts')); return r && { id: r.id, name: r.querySelector('.pal-name').textContent, type: r.dataset.type }; })()`);
  // DOM focus, as VoiceOver and TalkBack move it (CDP DOM.focus).
  // The results may still be redrawn once after typing; a node id from
  // before that redraw is stale, so it is looked up again on each try.
  let focusError = null;
  for (let attempt = 0; attempt < 3; attempt++) {
    await wait(150);
    const { root } = await b.send('DOM.getDocument', { depth: 0 });
    const { nodeId } = await b.send('DOM.querySelector', { nodeId: root.nodeId, selector: '#' + target.id });
    try { await b.send('DOM.focus', { nodeId }); focusError = null; break; } catch (e) { focusError = e.message; }
  }
  await wait(200);
  const st = await b.evaluate(`(() => ({ focused: document.activeElement?.id, selected: document.querySelector('#palette [aria-selected=true]')?.id, active: ${q('#palette-input')}.getAttribute('aria-activedescendant'),
    actions: document.querySelector('#palette [data-action=row-actions]')?.getAttribute('aria-label') }))()`);
  const label = (target.type === 'text' ? '#' : '') + target.name;
  await press(b, 'Escape');
  assert.equal(focusError, null, 'the option takes focus');
  assert.deepEqual(st, { focused: target.id, selected: target.id, active: target.id, actions: 'Actions for ' + label });
});

check(41, 'a redraw keeps focus on every palette, sheet and Keybinds control', async () => {
  const lost = [];
  const where = () => b.evaluate(`(() => { const a = document.activeElement; return a?.id || a?.dataset?.ctl || a?.dataset?.action || (a?.getAttribute('role') === 'option' ? 'option:' + a.querySelector('.pal-name')?.textContent : '') || a?.className || a?.tagName; })()`);
  const redraw = () => b.evaluate("window.dispatchEvent(new CustomEvent('noise:unread', { detail: {} })); window.dispatchEvent(new CustomEvent('noise:keybinds'))");
  const keep = async (name, focus) => {
    await b.evaluate(focus);
    await wait(100);
    const before = await where();
    await redraw();
    await wait(200);
    const after = await where();
    if (before !== after || /^(BODY|)$/.test(after)) lost.push(name + ': ' + before + ' → ' + after);
  };
  await phone();
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  await type(b, 'lfg');
  await keep('query', q('#palette-input') + '.focus()');
  await keep('Esc chip', "document.querySelector('#palette .pal-close').focus()");
  await keep('footer Actions', "document.querySelector('#palette [data-action=row-actions]').focus()");
  await keep('an option', "document.querySelector('#palette [role=option]').focus()");
  await b.evaluate("document.querySelector('#palette [data-action=row-actions]').click()");
  await waitFor(b, 'scoped', '!' + q('#palette-scope') + '.hidden', 3000);
  await keep('Back chip', q('#palette-scope') + '.focus()');
  await keep('footer Back', "document.querySelector('#palette [data-action=back]').focus()");
  await b.evaluate(q('#palette') + '.close()');
  await fresh();
  await b.evaluate('document.activeElement?.blur()');
  await b.evaluate("window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }))");
  await waitFor(b, 'sheet', q('#shortcut-sheet') + '.open');
  await keep('sheet Close', "document.querySelector('#shortcut-sheet .sheet-close').focus()");
  await keep('sheet All keybinds', "document.querySelector('#shortcut-sheet .sheet-edit').focus()");
  await press(b, 'Escape');
  await fresh({ keybinds: { mute: 'Mod+Shift+U' } });
  await openKeybinds();
  await keep('a key button', `document.querySelector('[data-record="deafen"]').focus()`);
  await keep('a reset button', `document.querySelector('.kbrow-wrap[data-id="mute"] .kb-default').focus()`);
  await keep('Reset all', "document.querySelector('.kb-reset-all').focus()");
  await recordKey('palette');
  await press(b, 'd', { ctrl: true, shift: true });
  await waitFor(b, 'warning', "!!document.querySelector('.kb-warn [data-action=replace]')", 3000);
  await keep('Use it here', "document.querySelector('.kb-warn [data-action=replace]').focus()");
  await keep('Keep both', "document.querySelector('.kb-warn [data-action=keep]').focus()");
  await click(b, '#settings-close');
  assert.deepEqual(lost, [], 'focus stays on the same control');
});

check(42, 'a conflict changed by another tab: focus on the new Use it here, and Enter confirms', async () => {
  await warnMute();
  await b.evaluate("document.querySelector('.kb-warn [data-action=replace]').focus()");
  // Another tab moved Ctrl Shift M from Mute to Go live; no event here yet.
  await b.evaluate(`localStorage.setItem('noise.keybinds.v1', JSON.stringify({ mute: '', golive: 'Mod+Shift+M' }))`);
  await press(b, 'Enter');
  await waitFor(b, 'the warning names go live', "/go live/.test(document.querySelector('.kb-warn b')?.textContent || '')", 3000);
  const at = await focusedCtl();
  await press(b, 'Enter');
  await wait(300);
  const keys = await bindings(b);
  const recording = await b.evaluate(`!!document.querySelector('[data-record="palette"] .rec')`);
  await click(b, '#settings-close');
  assert.equal(at, 'replace', 'focus is on the new warning’s Use it here');
  assert.deepEqual([keys.palette, keys.golive, recording], ['Mod+Shift+M', '', false], 'a second Enter takes the key, not a new recording');
});

// The visual viewport as an on-screen keyboard leaves it (height) or a
// pinch zoom makes it (CDP page scale).
const fakeViewport = (h) => b.evaluate(h ? `Object.defineProperty(visualViewport, 'height', { value: ${h}, configurable: true }); visualViewport.dispatchEvent(new Event('resize'))` : "delete visualViewport.height; visualViewport.dispatchEvent(new Event('resize'))");
const cardIn = () => b.evaluate(`(() => {
  const vv = visualViewport, d = ${q('#palette')}.getBoundingClientRect(), i = document.querySelector('#palette .pal-in').getBoundingClientRect(), c = document.querySelector('#palette .pal-close').getBoundingClientRect();
  const list = ${q('#palette-list')}, foot = ${q('#palette-foot')};
  const box = { left: vv.offsetLeft, top: vv.offsetTop, right: vv.offsetLeft + vv.width, bottom: vv.offsetTop + vv.height };
  const inside = (r) => r.left >= box.left - 0.5 && r.right <= box.right + 0.5 && r.top >= box.top - 0.5 && r.bottom <= box.bottom + 0.5;
  const fr = foot.getBoundingClientRect();
  return { vv: [Math.round(vv.width), Math.round(vv.height)], card: inside(d), query: inside(i) && i.height > 30, close: inside(c) && c.width > 0, rows: list.clientHeight, scrolls: list.scrollHeight > list.clientHeight,
    foot: foot.checkVisibility() ? (inside(fr) && fr.bottom <= d.bottom + 0.5 ? 'shown' : 'clipped') : 'hidden', top: Math.round(d.top) };
})()`);

check(43, 'a short visual viewport (175, 250, 400 px) keeps the query, Esc and two rows; the footer goes first', async () => {
  await phone();
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  await type(b, 'e');
  const out = {};
  for (const h of [175, 250, 400]) {
    await fakeViewport(h);
    await wait(300);
    out[h] = await cardIn();
  }
  await fakeViewport(null);
  await press(b, 'Escape');
  for (const [h, m] of Object.entries(out)) {
    assert.ok(m.card && m.query && m.close, h + ': card, query and Esc inside the visible part: ' + JSON.stringify(m));
    assert.ok(m.rows >= 2 * 44 - 1, h + ': at least two rows of results: ' + JSON.stringify(m));
    assert.ok(m.foot !== 'clipped', h + ': the footer is shown whole or not at all: ' + JSON.stringify(m));
  }
  console.log('     measured: ' + JSON.stringify(Object.fromEntries(Object.entries(out).map(([k, v]) => [k, { top: v.top, rows: v.rows, foot: v.foot }]))));
  assert.equal(out[400].foot, 'shown', 'with room, the footer is shown');
  assert.equal(out[400].top, 110, 'with room, the card is 110 px down');
});

check('43b', 'a 2× pinch zoom keeps the card, the query and Esc inside the visible part', async () => {
  await phone();
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  await type(b, 'e');
  await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 2 });
  await wait(500);
  const m = await cardIn();
  await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 1 });
  await wait(200);
  await press(b, 'Escape');
  assert.ok(m.vv[0] <= 200, 'the visible part is about 195 px wide: ' + JSON.stringify(m));
  assert.ok(m.card && m.query && m.close, 'inside it: ' + JSON.stringify(m));
});

// The brief's repro: Lounge with Mara live. This harness has no voice members,
// so check 44 starts its own with them (Mara streams a test pattern).
check(44, 'phone, as drawn: a card the width of the screen, four hints on one row, LIVE never cut', async () => {
  const hv = await startDevUi({ port: 0, seed: 'demo', voice: true, sessionFile: false, binary: arg('--binary'), log: () => {} });
  const bv = await launchBrowser({ label: 'palette-edges-voice', disableGpu: true });
  try {
    await bv.send('Page.addScriptToEvaluateOnNewDocument', { source: 'document.hasFocus = () => false;' });
    // The drawn footer: key hints on (a phone shows them after a real key).
    await bv.send('Page.addScriptToEvaluateOnNewDocument', { source: `try { localStorage.setItem('noise.mockup.appearance.v1', '{"shortcutHints":true}'); } catch {}` });
    await size(bv, 390, 844, true);
    await bv.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await bv.navigate(hv.signInUrl('jamie'));
    await waitFor(bv, 'signed in', "!document.querySelector('#panes').hidden && !!document.querySelector('#channels button[data-id]')", 30000);
    await waitFor(bv, 'phone layout', "document.body.dataset.layout === 'phone'");
    await click(bv, `#voice-room-${hv.channels.lounge} [data-action=join-voice]`);
  await bv.evaluate("document.querySelector('.join-prompt [data-action=confirm-voice]')?.click()");
    await waitFor(bv, 'in voice', "document.querySelector('.media-call')?.textContent.includes('Voice connected')", 30000);
    await bv.evaluate('document.activeElement?.blur()');
    await press(bv, 'k', { ctrl: true });
    await waitFor(bv, 'palette', q('#palette') + '.open');
    await type(bv, 'lo');
    await waitFor(bv, 'Lounge with Mara LIVE', "!!document.querySelector('#palette [role=option][data-type=voice] .pal-live')", 15000);
    await wait(300);
    var m = await measure44(bv);
    await press(bv, 'Escape');
  } finally {
    await bv.close().catch(() => {});
    await hv.close();
  }
  console.log('     measured: ' + JSON.stringify(m));
  assert.deepEqual([m.left, m.width], [0, 390], 'the card spans the screen, as drawn');
  assert.ok(m.radius > 0, 'rounded');
  assert.deepEqual([m.hints, m.oneRow], [4, true], 'four hints on one row');
  assert.ok(m.live?.whole && m.live.text === 'LIVE', 'the LIVE badge is whole: ' + JSON.stringify(m.live));
  assert.equal(m.name?.cut, false, 'and the name is whole');
});
async function measure44(b) {
  return b.evaluate(`(() => {
    const d = ${q('#palette')}.getBoundingClientRect();
    const hints = [...document.querySelectorAll('#palette .pal-f > *')].map((x) => x.getBoundingClientRect());
    const row = document.querySelector('#palette [role=option][data-type=voice]');
    const live = row?.querySelector('.pal-live'), name = row?.querySelector('.pal-name');
    const lr = live?.getBoundingClientRect(), rr = row?.getBoundingClientRect(), ar = row?.querySelector('.pal-acts')?.getBoundingClientRect();
    return { left: Math.round(d.left), width: Math.round(d.width), radius: parseFloat(getComputedStyle(${q('#palette')}).borderTopLeftRadius), hints: hints.length,
      oneRow: hints.every((r) => Math.abs((r.top + r.bottom) / 2 - (hints[0].top + hints[0].bottom) / 2) < 12),
      live: live ? { text: live.textContent, whole: live.scrollWidth <= live.clientWidth + 0.5 && lr.right <= (ar ? ar.left : rr.right) + 0.5 && lr.left >= rr.left, w: Math.round(lr.width) } : null,
      name: name && { text: name.textContent, cut: name.scrollWidth > name.clientWidth } };
  })()`);
}

check(45, '"Show connection details": a palette command (unavailable with why) and a Keybinds row', async () => {
  await fresh();
  await openPalette();
  await search('>connection');
  const s = await selected(b);
  const why = await b.evaluate("document.querySelector('#palette [role=option][aria-selected=true] .pal-why')?.textContent || ''");
  await press(b, 'Escape');
  await openKeybinds();
  const row = await b.evaluate(`(() => { const w = document.querySelector('.kbrow-wrap[data-id="connection"]'); return w && { name: w.querySelector('.kb-name').textContent, key: w.querySelector('[data-record]')?.textContent }; })()`);
  await recordKey('connection');
  await press(b, 'l', { ctrl: true, alt: true });
  await waitFor(b, 'bound', `document.querySelector('[data-record="connection"]')?.textContent === 'Ctrl Alt L'`, 3000);
  await click(b, '#settings-close');
  await joinLounge();
  await b.evaluate('document.activeElement?.blur()');
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  const suggested = await rows(b);
  await press(b, 'Escape');
  assert.deepEqual(s && [s.name, s.disabled], ['Show connection details', true], 'listed, unavailable');
  assert.match(why, /Join a call/, 'saying why: ' + why);
  assert.deepEqual(row, { name: 'Show connection details', key: 'No key' }, 'a Keybinds row');
  const conn = suggested.find((r) => r.name === 'Show connection details');
  assert.ok(conn && /^Suggested/.test(conn.group), 'suggested while in a call: ' + JSON.stringify(conn));
  assert.ok(conn.meta.includes('Ctrl Alt L'.split(' ').join(' ')) || /Coming/.test(conn.meta), 'its key or why: ' + conn.meta);
});

// ----------------------------------------------------------------- minor
check('m2', 'minor: the search icon is as bright as the query', async () => {
  await fresh();
  await openPalette();
  const c = await b.evaluate(`[getComputedStyle(document.querySelector('#palette .pal-in > svg')).color, getComputedStyle(${q('#palette-input')}).color]`);
  await press(b, 'Escape');
  assert.equal(c[0], c[1]);
});

// ------------------------------------------------------------------ round 7
check(46, 'German Alt # (layout map) is recorded; Dvorak Ctrl Alt \' (no map) is recorded with a note, types in the composer and fires outside', async () => {
  await fresh();
  await openKeybinds();
  await setMap([...GERMAN, ['Backslash', '#']]);
  await recordKey('palette');
  await trusted({ key: '#', code: 'Backslash', vk: 220, alt: true });
  const german = [await b.evaluate("document.querySelector('.kb-warn b')?.textContent || ''"), (await bindings(b)).palette];
  await setMap(null);
  await recordKey('palette');
  await trusted({ key: "'", code: 'KeyQ', vk: 81, ctrl: true, alt: true });
  const dvorak = [await b.evaluate("document.querySelector('.kb-warn b')?.textContent || ''"), (await bindings(b)).palette,
    await b.evaluate("document.querySelector('.kbrow-wrap[data-id=\"palette\"] .kb-note')?.textContent || ''")];
  await closeSettings();
  await b.evaluate(q('#message') + '.focus()');
  await clearComposer();
  await trusted({ key: "'", code: 'KeyQ', vk: 81, ctrl: true, alt: true, text: "'" });
  const field = [await b.evaluate(q('#palette') + '.open'), await composerValue()];
  if (field[0]) await press(b, 'Escape');
  await clearComposer();
  await b.evaluate('document.activeElement?.blur()');
  await trusted({ key: "'", code: 'KeyQ', vk: 81, ctrl: true, alt: true });
  const outside = await b.evaluate(q('#palette') + '.open');
  if (outside) await press(b, 'Escape');
  assert.deepEqual(german, ['', 'Alt+#'], 'German Alt # is recorded, not refused as AltGr');
  assert.deepEqual(dvorak.slice(0, 2), ['', "Mod+Alt+'"], 'Ctrl Alt \' is recorded');
  assert.match(dvorak[2], /types a character; it won’t fire while you’re typing in a text field/, 'with the note');
  assert.deepEqual(field, [false, "'"], 'in the composer it types');
  assert.equal(outside, true, 'outside a text field it opens the palette');
});

check(47, 'a 175 px visual viewport with focus on the footer Actions: the button stays, named and focused, drawn in the query row', async () => {
  await phone();
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  await type(b, 'e');
  const label = await b.evaluate("(() => { const a = document.querySelector('#palette [data-action=row-actions]'); a.focus(); return a.getAttribute('aria-label'); })()");
  await fakeViewport(175);
  await wait(400);
  const st = await b.evaluate(`(() => { const a = document.activeElement, r = a?.getBoundingClientRect(), row = document.querySelector('#palette .pal-in').getBoundingClientRect();
    const drawn = r && r.top >= row.top - 0.5 && r.bottom <= row.bottom + 0.5 && r.left >= row.left - 0.5 && r.right <= row.right + 0.5;
    return { action: a?.dataset?.action || a?.tagName, inPalette: !!a?.closest('#palette'), label: a?.getAttribute('aria-label'), shown: !!a?.checkVisibility?.(), where: drawn ? 'query row' : '?' }; })()`);
  const { nodes } = await b.send('Accessibility.getFullAXTree', {});
  const ax = nodes.some((n) => !n.ignored && n.role?.value === 'button' && n.name?.value === label);
  await b.evaluate("document.activeElement?.click?.()");
  const scoped = await b.evaluate('!' + q('#palette-scope') + '.hidden');
  await fakeViewport(null);
  await wait(200);
  await press(b, 'Escape');
  assert.deepEqual(st, { action: 'row-actions', inPalette: true, label, shown: true, where: 'query row' }, 'focus stays on Actions');
  assert.ok(ax, 'a button named "' + label + '" in the accessibility tree');
  assert.equal(scoped, true, 'activating it opens the actions');
});

// A real pointer (1440 × 900): with an option focused, hovering another
// leaves the active result alone.
// (A live refresh can redraw the rows between the lookup and the focus:
// then it is looked up again.)
const optionFocus = async (name) => {
  for (let attempt = 1; ; attempt++) {
    try {
      const id = await b.evaluate(`[...document.querySelectorAll('#palette [role=option]')].find((r) => r.querySelector('.pal-name').textContent === ${JSON.stringify(name)})?.id`);
      const { root } = await b.send('DOM.getDocument', { depth: 0 });
      const { nodeId } = await b.send('DOM.querySelector', { nodeId: root.nodeId, selector: '#' + id });
      await b.send('DOM.focus', { nodeId });
      await wait(150);
      if (await b.evaluate(`document.activeElement?.id === ${JSON.stringify(id)}`)) return id;
    } catch (e) { if (attempt >= 5) throw e; }
    if (attempt >= 5) throw Error('could not focus ' + name);
    await wait(100);
  }
};
check(48, 'one active result: with #general focused, hovering #dev-builds changes nothing and Enter opens #general', async () => {
  await fresh();
  await openPalette();
  await type(b, 'e');
  await optionFocus('general');
  const r = await b.evaluate(`(() => { const x = [...document.querySelectorAll('#palette [role=option]')].find((r) => r.querySelector('.pal-name').textContent === 'dev-builds').getBoundingClientRect(); return { x: x.left + x.width / 2, y: x.top + x.height / 2 }; })()`);
  await b.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: r.x, y: r.y });
  await b.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: r.x + 4, y: r.y });
  await wait(200);
  const st = [(await selected(b))?.name, await enterText(b), await b.evaluate("document.activeElement?.querySelector?.('.pal-name')?.textContent")];
  await press(b, 'Enter');
  await wait(400);
  const opened = await b.evaluate(q('#channel-name') + '.textContent');
  if (await b.evaluate(q('#palette') + '.open')) await press(b, 'Escape');
  assert.deepEqual(st, ['general', 'Enter open #general', 'general'], 'the focused #general stays the active result');
  assert.equal(opened, 'general', 'Enter opens #general');
});
check('48b', 'a focused option takes → (its actions); Tab goes on to its Actions button (round 8) and Shift Tab to the query', async () => {
  await fresh();
  await openPalette();
  await type(b, 'e');
  await optionFocus('dev-builds');
  await press(b, 'ArrowRight');
  await wait(200);
  const right = await b.evaluate(`({ scoped: !${q('#palette-scope')}.hidden, name: ${q('#palette-scope')}.textContent, focus: document.activeElement?.id })`);
  await press(b, 'ArrowLeft');
  await wait(150);
  await optionFocus('dev-builds');
  await press(b, 'Tab');
  const tab = await b.evaluate("document.activeElement?.getAttribute('aria-label') || document.activeElement?.id || document.activeElement?.tagName");
  await optionFocus('dev-builds');
  await press(b, 'Tab', { shift: true });
  const back = await b.evaluate("document.activeElement?.id || document.activeElement?.tagName");
  await press(b, 'Escape');
  assert.deepEqual(right, { scoped: true, name: '#dev-builds', focus: 'palette-input' }, '→ opens the focused row’s actions');
  assert.deepEqual([tab, back], ['Actions for #dev-builds', 'palette-input'], 'Tab to the row’s Actions (the next control after the results), Shift Tab to the query');
});

// Every hint and control of the search row and the footer inside the card,
// none overlapping another, no text spilling out of its box.
const crowding = () => b.evaluate(`(() => {
  const d = document.querySelector('#palette'), card = d.getBoundingClientRect(), bad = [];
  const vis = (x) => x.getClientRects().length && x.checkVisibility();
  const nameOf = (x) => (x.className && typeof x.className === 'string' ? x.className : x.tagName).split(' ')[0];
  for (const box of [d.querySelector('.pal-in'), d.querySelector('.pal-f')]) {
    if (!vis(box)) continue;
    const kids = [...box.children].filter(vis);
    kids.forEach((k, i) => {
      const r = k.getBoundingClientRect();
      if (r.left < card.left - 0.5 || r.right > card.right + 0.5) bad.push(nameOf(k) + ' outside (' + Math.round(r.left) + '–' + Math.round(r.right) + ' in ' + Math.round(card.left) + '–' + Math.round(card.right) + ')');
      for (const o of kids.slice(i + 1)) {
        const p = o.getBoundingClientRect();
        if (p.left < r.right - 0.5 && p.right > r.left + 0.5 && p.top < r.bottom - 0.5 && p.bottom > r.top + 0.5) bad.push(nameOf(k) + ' overlaps ' + nameOf(o));
      }
      for (const t of [k, ...k.querySelectorAll('span')]) {
        if (t.matches('button, input')) continue;
        if (getComputedStyle(t).overflowX === 'visible' && t.scrollWidth > t.clientWidth + 1) bad.push(nameOf(t) + ' spills');
      }
    });
  }
  return bad;
})()`);
check(49, 'at 1× and a 2× pinch, scoped and not: every control and hint inside the card, nothing overlapping', async () => {
  await phone();
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  await type(b, 'e');
  const out = {};
  for (const scale of [1, 2]) {
    await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: scale });
    await wait(400);
    out[scale + '× results'] = await crowding();
    await press(b, 'ArrowRight');
    await wait(400);
    out[scale + '× actions'] = await crowding();
    await press(b, 'ArrowLeft');
    await wait(200);
  }
  await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 1 });
  await wait(200);
  await press(b, 'Escape');
  for (const [k, v] of Object.entries(out)) assert.deepEqual(v, [], k + ': ' + JSON.stringify(v));
});

// Every interactive element: a 44 × 44 hit area around its middle that is
// its own (elementFromPoint at ±21 px each way finds it or a part of it).
// Taken once the opening animation (a brief scale) is over.
const sweep = (sel) => b.evaluate(`(() => {
  const small = [];
  for (const el of document.querySelectorAll(${JSON.stringify(sel)})) {
    if (!el.checkVisibility() || el.closest('[hidden], [inert]')) continue;
    el.scrollIntoView({ block: 'center', inline: 'nearest' });
    const r = el.getBoundingClientRect(), x = r.left + r.width / 2, y = r.top + r.height / 2;
    const miss = [[x - 21, y], [x + 21, y], [x, y - 21], [x, y + 21]].filter(([px, py]) => { const hit = document.elementFromPoint(px, py); return !hit || !(hit === el || el.contains(hit)); });
    if (miss.length) small.push((el.getAttribute('aria-label') || el.dataset.ctl || el.dataset.action || el.textContent.trim().slice(0, 24) || el.className) + ' ' + Math.round(r.width) + '×' + Math.round(r.height));
  }
  return small;
})()`);
check(50, 'every control in the palette, the sheet and Keybinds is a 44 px target at 390 × 844', async () => {
  await fresh({ keybinds: { mute: 'Mod+Shift+U' } });
  await size(b, 390, 844, true);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await waitFor(b, 'phone layout', "document.body.dataset.layout === 'phone'");
  await b.evaluate('document.activeElement?.blur()');
  const out = {};
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  await type(b, 'e');
  await wait(400);
  out.palette = await sweep('#palette :is(button, input, a[href], [role=option])');
  await press(b, 'ArrowRight');
  await wait(300);
  out['palette, actions'] = await sweep('#palette :is(button, input, a[href], [role=option])');
  await press(b, 'Escape');
  await b.evaluate("window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }))");
  await waitFor(b, 'sheet', q('#shortcut-sheet') + '.open');
  await wait(400);
  out.sheet = await sweep('#shortcut-sheet :is(button, input, a[href])');
  await press(b, 'Escape');
  await openKeybinds();
  await recordKey('palette');
  await press(b, 'd', { ctrl: true, shift: true });
  await waitFor(b, 'warning', "!!document.querySelector('.kb-warn [data-action=replace]')", 3000);
  out.keybinds = await sweep('#keybinds-page :is(button, input, select, a[href])');
  await click(b, '#settings-close');
  for (const [k, v] of Object.entries(out)) assert.deepEqual(v, [], k + ': below 44 px: ' + JSON.stringify(v));
});

// Two streamers with long names in Lounge (the palette's own row data, as
// app.mjs gives it from the room's tracks).
const LONG_LIVE = ['Alexandria-Cassandra Wellington', 'Christopher-Jonathan Montgomery'];
const streamers = (names) => b.evaluate(`import(new URL('palette.mjs', document.querySelector('script[src*=app]').src).href).then(({ Palette }) => {
  window.__liveNames = ${JSON.stringify(names)};
  if (Palette.prototype.__compose) return;
  const compose = Palette.prototype.__compose = Palette.prototype.compose;
  Palette.prototype.compose = function (raw) {
    const groups = compose.call(this, raw);
    for (const g of groups) for (const it of g.items) {
      if (it.item.type === 'voice' && it.item.name === 'Lounge' && window.__liveNames) it.item = { ...it.item, room: { ...(it.item.room || {}), live: window.__liveNames } };
    }
    return groups;
  };
})`);
check(51, 'long streamer names (two in Lounge): the room name keeps its width, LIVE and the chevron stay in the row (1440, 820, 390)', async () => {
  const out = {};
  for (const [w, hgt, mobile] of [[1440, 900, false], [820, 560, false], [390, 844, true]]) {
    await fresh();
    await size(b, w, hgt, mobile);
    if (mobile) {
      await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
      await waitFor(b, 'phone layout', "document.body.dataset.layout === 'phone'");
    }
    await streamers(LONG_LIVE);
    await b.evaluate('document.activeElement?.blur()');
    await press(b, 'k', { ctrl: true });
    await waitFor(b, 'palette', q('#palette') + '.open');
    await type(b, 'lo');
    await wait(300);
    out[w] = await b.evaluate(`(() => {
      const row = [...document.querySelectorAll('#palette [role=option][data-type=voice]')].find((r) => r.querySelector('.pal-name').textContent === 'Lounge');
      const rr = row.getBoundingClientRect(), card = document.querySelector('#palette').getBoundingClientRect();
      const name = row.querySelector('.pal-name').getBoundingClientRect();
      const badges = [...row.querySelectorAll('.pal-live')].filter((x) => x.checkVisibility()).map((x) => x.getBoundingClientRect());
      const acts = row.querySelector('.pal-acts');
      const ar = acts?.checkVisibility() ? acts.getBoundingClientRect() : null;
      const text = row.textContent;
      return { nameW: Math.round(name.width), badges: badges.length, badgesIn: badges.every((b) => b.left >= rr.left && b.right <= (ar ? ar.left : rr.right) + 0.5),
        chevronIn: !ar || ar.right <= rr.right + 0.5, rowIn: rr.right <= card.right + 0.5, plus: /\\+1 live/.test(row.innerText), shown: row.innerText.replace(/\\s+/g, ' ') };
    })()`);
    await press(b, 'Escape');
    await streamers(null);
  }
  console.log('     measured: ' + JSON.stringify(out));
  for (const [w, m] of Object.entries(out)) {
    assert.ok(m.nameW >= 63, w + ': the room name keeps its width: ' + JSON.stringify(m));
    assert.ok(m.badges >= 1 && m.badgesIn && m.chevronIn && m.rowIn, w + ': LIVE and the chevron inside the row: ' + JSON.stringify(m));
    assert.ok(m.badges === 2 || m.plus, w + ': both streamers, or the first and "+1 live": ' + JSON.stringify(m));
  }
});

check(52, '"lo" in a call, from #general: exactly the mockup’s rows (Lounge, then the two labelled suggestions)', async () => {
  await fresh();
  await joinLounge();
  await click(b, `#channels button[data-id="${h.channels.general}"]`);
  await waitFor(b, '#general', q('#channel-name') + ".textContent === 'general'");
  await openPalette();
  await search('lo');
  await wait(200);
  const list = await rows(b);
  const enter = await enterText(b);
  // The hints as drawn (mockup.src.html:1169-1170): the key, and "/stats"
  // for the unavailable connection details (why is read, not drawn).
  const hints = await b.evaluate(`[...document.querySelectorAll('#palette [role=option]')].map((o) => {
    const r = o.querySelector('.r'); if (!r) return '';
    return [...r.childNodes].filter((n) => !(n.classList?.contains('sr-only'))).map((n) => n.textContent).join('').trim();
  })`);
  const why = await b.evaluate(`[...document.querySelectorAll('#palette [role=option]')].find((o) => o.textContent.includes('Show connection details'))?.querySelector('.pal-why.sr-only')?.textContent || ''`);
  await search('>/stats');
  await wait(150);
  const bySlash = (await rows(b)).map((r) => r.name);
  await search('>leave');
  await press(b, 'Tab');
  const completion = await b.evaluate(`[${q('#palette-input')}.value, document.querySelector('#palette [aria-selected=true] .pal-name')?.textContent]`);
  await press(b, 'Tab');
  const closeFocused = await b.evaluate("document.activeElement?.matches('#palette .pal-close')");
  await press(b, 'Escape');
  const best = list.find((r) => r.group === 'Best match');
  assert.equal(best?.name, 'Lounge', 'Lounge is the best match');
  assert.equal(enter, 'Enter open Lounge call', 'and Enter opens its call');
  // The mockup's other rows (close-calls and lounge on LAN Crew and Build
  // Club, Lotte) are other servers: deferred to WP7's cross-server search.
  assert.deepEqual(list.map((r) => r.group + ': ' + r.name), [
    'Best match: Lounge',
    'Suggested · you are in Lounge: Go live in Lounge',
    'Suggested · you are in Lounge: Show connection details',
  ], 'the rows as drawn, nothing found through a name in an action');
  assert.equal(hints.at(-1), '/stats', 'Show connection details shows /stats, as drawn');
  assert.equal(why, '', 'connection details are available in a call');
  assert.deepEqual(bySlash, ['Show connection details'], '>/stats finds it by its slash hint');
  assert.deepEqual(completion, ['>Leave', 'Leave Lounge'], 'Tab completes the command words and keeps its row');
  assert.ok(closeFocused, 'the following Tab can leave the completed query');
});

check(53, 'the palette and sheet scroll areas use the thin scrollbar', async () => {
  await fresh();
  await size(b, 820, 560);
  await openPalette();
  const list = await b.evaluate(`getComputedStyle(${q('#palette-list')}).scrollbarWidth`);
  await press(b, 'Escape');
  await b.evaluate("window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }))");
  await waitFor(b, 'sheet', q('#shortcut-sheet') + '.open');
  const sheet = await b.evaluate(`getComputedStyle(${q('#shortcut-sheet')}).scrollbarWidth`);
  await press(b, 'Escape');
  assert.deepEqual([list, sheet], ['thin', 'thin']);
});

// ------------------------------------------------------------------ round 8
// Only a composing Esc marks the cancel it brings (dialog.requestClose()
// fires the same cancel in the same task): a composing letter never
// suppresses a close, and the mark is used once.
check(54, 'the IME cancel mark has an identity: a composing KeyA never stops a close; a composing Esc stops one cancel only', async () => {
  await fresh();
  await openPalette();
  const run = (body) => b.evaluate(`(() => { const d = ${q('#palette')}, i = ${q('#palette-input')};
    const key = (init) => i.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, cancelable: true, isComposing: true, ...init }));
    ${body} })()`);
  const letter = await run(`key({ key: 'a', code: 'KeyA' }); d.requestClose(); return d.open;`);
  if (letter) await press(b, 'Escape');
  await openPalette();
  const process = await run(`key({ key: 'Process', code: 'KeyA', keyCode: 229 }); d.requestClose(); return d.open;`);
  if (process) await press(b, 'Escape');
  await openPalette();
  const mismatched = await run("key({ key: 'a', code: 'Escape' }); d.requestClose(); return d.open;");
  if (mismatched) await press(b, 'Escape');
  await openPalette();
  const escape = await run(`key({ key: 'Escape', code: 'Escape' }); d.requestClose(); const first = d.open; d.requestClose(); return [first, d.open];`);
  if (await b.evaluate(q('#palette') + '.open')) await press(b, 'Escape');
  await openPalette();
  const ime229 = await run(`key({ key: 'Process', code: 'Escape', keyCode: 229 }); d.requestClose(); return d.open;`);
  await wait(50);
  await b.evaluate(q('#palette') + '.requestClose()');
  const later = await b.evaluate(q('#palette') + '.open');
  if (later) await press(b, 'Escape');
  assert.equal(letter, false, 'a composing KeyA and a close request in the same task: it closes');
  assert.equal(process, false, 'a composing Process (229) key: it closes');
  assert.equal(mismatched, false, 'a composing letter on code Escape without 229 still closes');
  assert.deepEqual(escape, [true, false], 'a composing Esc stops the cancel it brings, and only that one');
  assert.equal(ime229, true, 'keyCode 229 on the Escape key is the same composing Esc');
  assert.equal(later, false, 'a request after that task closes');
});

// The Keybinds note and the key are one rule (shortcuts.mjs mayType):
// without a layout map Ctrl Alt ; carries the note, and on the physical
// Semicolon it does nothing in the composer and opens the palette outside.
check(55, 'no layout map: Jump to anything on Ctrl Alt ; has the note, does nothing in the composer and opens the palette outside', async () => {
  await fresh();
  await openKeybinds();
  await setMap(null);
  await recordKey('palette');
  await trusted({ key: ';', code: 'Semicolon', vk: 186, ctrl: true, alt: true });
  const rec = [await b.evaluate("document.querySelector('.kb-warn b')?.textContent || ''"), (await bindings(b)).palette,
    await b.evaluate("document.querySelector('.kbrow-wrap[data-id=\"palette\"] .kb-note')?.textContent || ''")];
  await closeSettings();
  await setMap(null);
  await b.evaluate(q('#message') + '.focus()');
  await clearComposer();
  await b.evaluate("window.__taken = null; addEventListener('keydown', (e) => { if (e.key === ';') window.__taken = e.defaultPrevented; }, { once: true })");
  await trusted({ key: ';', code: 'Semicolon', vk: 186, ctrl: true, alt: true, text: ';' });
  const field = [await b.evaluate(q('#palette') + '.open'), await b.evaluate('window.__taken'), await composerValue()];
  if (field[0]) await press(b, 'Escape');
  await clearComposer();
  await b.evaluate('document.activeElement?.blur()');
  await trusted({ key: ';', code: 'Semicolon', vk: 186, ctrl: true, alt: true });
  const outside = await b.evaluate(q('#palette') + '.open');
  if (outside) await press(b, 'Escape');
  assert.deepEqual(rec.slice(0, 2), ['', 'Mod+Alt+;'], 'recorded');
  assert.match(rec[2], /types a character; it won’t fire while you’re typing in a text field/, 'with the note');
  assert.deepEqual(field, [false, false, ';'], 'in the composer: the palette stays closed, the key is not taken, ";" is typed');
  assert.equal(outside, true, 'outside a text field it opens the palette');
});

// Option (Alt) ↑ ↓ in a text field: the field's while it has another line
// that way or text selected (macOS and Windows alike).
const MAC = "Object.defineProperty(Navigator.prototype, 'platform', { get: () => 'MacIntel', configurable: true }); if (globalThis.NavigatorUAData) Object.defineProperty(NavigatorUAData.prototype, 'platform', { get: () => 'macOS', configurable: true });";
check(56, 'Alt (Option on macOS) ↑ ↓ in the composer move between lines; only on the first or last line, nothing selected, do they change channel', async () => {
  const out = {};
  for (const mac of [false, true]) {
    const script = mac ? (await b.send('Page.addScriptToEvaluateOnNewDocument', { source: MAC })).identifier : null;
    try {
      await fresh();
      const platform = await b.evaluate("import(new URL('shortcuts.mjs', document.querySelector('script[src*=app]').src).href).then((K) => K.isMac)");
      const name = () => b.evaluate(q('#channel-name') + '.textContent');
      const general = async () => {
        await click(b, `#channels button[data-id="${h.channels.general}"]`);
        await waitFor(b, '#general', q('#channel-name') + ".textContent === 'general'");
      };
      const at = async (start, end = start) => {
        await b.evaluate(`(() => { const m = ${q('#message')}; m.focus(); m.value = 'one\\ntwo'; m.dispatchEvent(new Event('input')); m.setSelectionRange(${start}, ${end}); })()`);
      };
      const alt = async (key, shift = false) => {
        await b.evaluate("window.__taken = null; addEventListener('keydown', (e) => { if (e.key.startsWith('Arrow')) window.__taken = e.defaultPrevented; }, { once: true })");
        const vk = key === 'ArrowUp' ? 38 : 40;
        const base = { modifiers: 1 | (shift ? 8 : 0), key, code: key, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk };
        await b.send('Input.dispatchKeyEvent', { ...base, type: 'rawKeyDown' });
        await b.send('Input.dispatchKeyEvent', { ...base, type: 'keyUp' });
        await wait(250);
        return [await name(), await b.evaluate('window.__taken')];
      };
      await general();
      const r = { platform };
      await at(1); r.downOnFirst = await alt('ArrowDown');
      await at(6); r.upOnLast = await alt('ArrowUp');
      await at(5, 7); r.downSelected = await alt('ArrowDown');
      await at(5); r.shiftDownMidLast = await alt('ArrowDown', true);
      await b.evaluate(`(() => {
        const m = ${q('#message')}; m.focus(); m.value = 'wrap '.repeat(400);
        m.dispatchEvent(new Event('input')); m.setSelectionRange(100, 100);
      })()`);
      r.downInWrapped = await alt('ArrowDown');
      await b.evaluate(`${q('#message')}.setSelectionRange(1900, 1900)`);
      r.upInWrapped = await alt('ArrowUp');
      // A soft wrap's boundary: the end of one visual line and the start of
      // the next are one offset. Found with a mirror of the composer; the
      // caret there may be drawn on either line, so the composer keeps the
      // key both ways.
      const wrapsAt = await b.evaluate(`(() => {
        const m = ${q('#message')}; m.focus(); m.value = 'W'.repeat(200); m.dispatchEvent(new Event('input'));
        const st = getComputedStyle(m), d = document.createElement('div');
        d.style.cssText = 'position:fixed;visibility:hidden;box-sizing:content-box;padding:0;border:0';
        for (const p of ['font', 'letterSpacing', 'wordSpacing', 'whiteSpace', 'overflowWrap', 'wordBreak', 'tabSize']) d.style[p] = st[p];
        d.style.width = (m.clientWidth - parseFloat(st.paddingLeft) - parseFloat(st.paddingRight)) + 'px';
        const t = d.appendChild(document.createTextNode(m.value)); document.body.append(d);
        const r = document.createRange(), top = (i) => { r.setStart(t, i); r.setEnd(t, i + 1); return r.getClientRects()[0].top; };
        const starts = []; for (let i = 1; i < m.value.length; i++) if (top(i) - top(i - 1) > 1) starts.push(i);
        d.remove(); return starts;
      })()`);
      r.wraps = wrapsAt.length;
      if (wrapsAt.length) {
        await b.evaluate(`${q('#message')}.setSelectionRange(${wrapsAt[0]}, ${wrapsAt[0]})`);
        r.upAtFirstWrap = await alt('ArrowUp');
        await b.evaluate(`${q('#message')}.setSelectionRange(${wrapsAt.at(-1)}, ${wrapsAt.at(-1)})`);
        r.downAtLastWrap = await alt('ArrowDown');
      }
      // One visual line ending in a space: a marker after that space would
      // wrap onto a line the composer never draws. Alt ↓ from its start
      // still goes to the next channel.
      // The longest "A A … A " that the mirror draws on one line while a
      // marker after it would wrap (Sol: 58 at 1440 × 900).
      r.trailingN = await b.evaluate(`(() => {
        const m = ${q('#message')}; m.focus();
        const st = getComputedStyle(m), d = document.createElement('div');
        d.style.cssText = 'position:fixed;visibility:hidden;box-sizing:content-box;padding:0;border:0';
        for (const p of ['font', 'letterSpacing', 'wordSpacing', 'whiteSpace', 'overflowWrap', 'wordBreak', 'tabSize']) d.style[p] = st[p];
        d.style.width = (m.clientWidth - parseFloat(st.paddingLeft) - parseFloat(st.paddingRight)) + 'px';
        document.body.append(d);
        const lines = (text) => { d.textContent = text; const r = document.createRange(); r.selectNodeContents(d); return new Set([...r.getClientRects()].map((x) => Math.round(x.top))).size; };
        let n = 0;
        for (let k = 1; k < 400; k++) { const t = 'A '.repeat(k); if (lines(t) === 1 && lines(t + String.fromCharCode(0x200b)) > 1) { n = k; break; } if (lines(t) > 1) break; }
        d.remove();
        m.value = 'A '.repeat(n || 8); m.dispatchEvent(new Event('input')); m.setSelectionRange(0, 0);
        return n;
      })()`);
      r.downSingleTrailing = await alt('ArrowDown');
      await general();
      await at(7); r.downAtEnd = await alt('ArrowDown');
      await general();
      await at(2); r.upOnFirst = await alt('ArrowUp');
      await general();
      await b.evaluate(`(() => { const m = ${q('#message')}; m.focus(); m.value = ''; m.dispatchEvent(new Event('input')); })()`);
      r.downInEmpty = await alt('ArrowDown');
      await general();
      out[mac ? 'mac' : 'windows'] = r;
    } finally {
      if (script) await b.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: script });
    }
  }
  console.log('     ' + JSON.stringify(out));
  for (const [os, r] of Object.entries(out)) {
    assert.equal(r.platform, os === 'mac', os + ': the platform as emulated');
    assert.ok(r.wraps >= 1, os + ': 200 W wrap in the composer');
    for (const k of ['downOnFirst', 'upOnLast', 'downSelected', 'shiftDownMidLast', 'downInWrapped', 'upInWrapped', 'upAtFirstWrap', 'downAtLastWrap']) assert.deepEqual(r[k], ['general', false], os + ' ' + k + ': the key stays with the composer');
    assert.notEqual(r.downInEmpty[0], 'general', os + ': in an empty composer, Alt ↓ goes to the next channel');
    assert.ok(r.trailingN > 0, os + ': found a one-line draft whose trailing marker would wrap');
    assert.notEqual(r.downSingleTrailing[0], 'general', os + ': on a one-line draft ending in a space, Alt ↓ goes to the next channel');
    assert.notEqual(r.downAtEnd[0], 'general', os + ': on the last line, nothing selected, Alt ↓ goes to the next channel');
    assert.equal(r.downAtEnd[1], true, os + ': and takes the key');
    assert.notEqual(r.upOnFirst[0], 'general', os + ': on the first line, Alt ↑ goes to the previous channel');
  }
});

// The accessibility tree in order (depth first), ignored nodes left out.
async function axOrder() {
  const { nodes } = await b.send('Accessibility.getFullAXTree', {});
  const by = new Map(nodes.map((n) => [n.nodeId, n]));
  const order = [];
  const walk = (n, inside) => {
    if (!n) return;
    order.push({ role: n.role?.value, name: n.name?.value || '', ignored: n.ignored, inside });
    for (const id of n.childIds || []) walk(by.get(id), inside || n.role?.value === 'listbox');
  };
  walk(nodes.find((n) => !n.parentId), false);
  return order.filter((n) => !n.ignored && !['generic', 'none', 'StaticText', 'InlineTextBox', 'LineBreak'].includes(n.role));
}
check(57, 'from a focused result (normal, short, 2×): the next Tab stop and the next node after the listbox is its Actions button', async () => {
  const out = {};
  for (const layout of ['normal', 'short', '2×']) {
    await phone();
    await press(b, 'k', { ctrl: true });
    await waitFor(b, 'palette', q('#palette') + '.open');
    await type(b, 'e');
    await optionFocus('dev-builds');
    if (layout === 'short') await fakeViewport(175);
    if (layout === '2×') await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 2 });
    await wait(400);
    assert.equal(await b.evaluate("document.activeElement?.querySelector('.pal-name')?.textContent"), 'dev-builds');
    const ax = await axOrder();
    const list = ax.findIndex((n) => n.role === 'listbox');
    const after = ax.slice(list + 1).find((n) => !n.inside);
    const close = ax.findIndex((n) => n.role === 'button' && n.name === 'Close the palette');
    const drawn = await b.evaluate(`(() => { const a = document.querySelector('#palette [data-action=row-actions]').getBoundingClientRect(), row = document.querySelector('#palette .pal-in').getBoundingClientRect(), foot = document.querySelector('#palette-foot');
      return a.top >= row.top - 0.5 && a.bottom <= row.bottom + 0.5 ? 'query row' : foot.contains(document.querySelector('#palette [data-action=row-actions]')) ? 'footer' : '?'; })()`);
    await press(b, 'Tab');
    const tab = await b.evaluate("document.activeElement?.getAttribute('aria-label') || document.activeElement?.id || document.activeElement?.tagName");
    out[layout] = { after: after && after.role + ': ' + after.name, closeFirst: close >= 0 && close < list, tab, drawn };
    await fakeViewport(null);
    await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 1 });
    await wait(200);
    await press(b, 'Escape');
  }
  console.log('     ' + JSON.stringify(out));
  for (const [layout, m] of Object.entries(out)) {
    assert.equal(m.after, 'button: Actions for #dev-builds', layout + ': the node after the listbox: ' + JSON.stringify(m));
    assert.equal(m.closeFirst, true, layout + ': Close comes before the results: ' + JSON.stringify(m));
    assert.equal(m.tab, 'Actions for #dev-builds', layout + ': Tab from the focused result: ' + JSON.stringify(m));
  }
  assert.equal(out.short.drawn, 'query row', 'short: drawn in the query row');
});

// Every visible control of the palette, the sheet and Keybinds: points
// across its own visible box and across its hit area (a ::after) all find
// that control, never a neighbour (elementFromPoint).
const hitSweep = (root) => b.evaluate(`(() => {
  const vv = visualViewport;
  const view = () => ({ left: vv.offsetLeft, top: vv.offsetTop, right: vv.offsetLeft + vv.width, bottom: vv.offsetTop + vv.height });
  const meet = (a, c) => ({ left: Math.max(a.left, c.left), top: Math.max(a.top, c.top), right: Math.min(a.right, c.right), bottom: Math.min(a.bottom, c.bottom) });
  const clipOf = (el) => { let r = view(); for (let p = el.parentElement; p; p = p.parentElement) { const s = getComputedStyle(p); if (s.overflowX !== 'visible' || s.overflowY !== 'visible') r = meet(r, p.getBoundingClientRect()); } return r; };
  const nameOf = (x) => !x ? 'nothing' : x.getAttribute?.('aria-label') || x.id || x.dataset?.action || (typeof x.className === 'string' && x.className.split(' ')[0]) || x.tagName;
  const bad = [];
  let samples = 0;
  const ctls = [...document.querySelectorAll(${JSON.stringify(root)} + ' :is(button, input, select, textarea, a[href], .pal-acts, [role=option], [tabindex]:not([tabindex="-1"]))')].filter((el) => el.checkVisibility() && !el.closest('[hidden], [inert]'));
  for (const el of ctls) {
    el.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: 'instant' });
    const r = el.getBoundingClientRect(), clip = clipOf(el);
    const boxes = [['own', meet(r, clip)]];
    const a = getComputedStyle(el, '::after');
    if (a.content !== 'none' && a.position === 'absolute' && a.pointerEvents !== 'none') {
      const pl = r.left + el.clientLeft, pt = r.top + el.clientTop;
      boxes.push(['hit area', meet({ left: pl + parseFloat(a.left), top: pt + parseFloat(a.top), right: pl + el.clientWidth - parseFloat(a.right), bottom: pt + el.clientHeight - parseFloat(a.bottom) }, clip)]);
    }
    for (const [kind, x] of boxes) {
      if (x.right - x.left < 2 || x.bottom - x.top < 2) continue;
      samples++;
      let miss = null;
      for (let i = 0; i <= 4 && !miss; i++) for (let j = 0; j <= 4 && !miss; j++) {
        // A rounded corner is not part of the box: corner points move in
        // past the curve.
        const corner = (i === 0 || i === 4) && (j === 0 || j === 4) && kind === 'own' ? 0.3 * (parseFloat(getComputedStyle(el)['border' + (j ? 'Bottom' : 'Top') + (i ? 'Right' : 'Left') + 'Radius']) || 0) : 0;
        // 1 px in from each edge (hit testing rounds to whole pixels).
        const px = x.left + 1 + (x.right - x.left - 2) * i / 4 + (i ? -corner : corner), py = x.top + 1 + (x.bottom - x.top - 2) * j / 4 + (j ? -corner : corner);
        const hit = document.elementFromPoint(px, py);
        if (!hit || !(hit === el || el.contains(hit))) miss = nameOf(el) + ' ' + kind + ' at ' + Math.round(px) + ',' + Math.round(py) + ' finds ' + nameOf(hit);
      }
      if (miss) bad.push(miss);
    }
  }
  if (!samples) bad.push('no visible targets sampled');
  return bad;
})()`);
check(58, 'no hit area covers a neighbour: palette (1×, 2×, short, scoped), the sheet and Keybinds; the scope chip leaves the query its edge', async () => {
  await fresh({ keybinds: { mute: 'Mod+Shift+U' } });
  await size(b, 390, 844, true);
  await b.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await waitFor(b, 'phone layout', "document.body.dataset.layout === 'phone'");
  await b.evaluate('document.activeElement?.blur()');
  const out = {};
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  await type(b, 'e');
  const scanSurface = async (root) => {
    for (const [w, h, scale] of [[1440, 900, 1], [820, 560, 1], [390, 844, 1], [390, 175, 1], [390, 844, 2], [390, 350, 2]]) {
      await size(b, w, h, w === 390);
      await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: scale });
      await wait(150);
      out[root + ' ' + w + '×' + h + ' at ' + scale] = await hitSweep(root);
    }
    await size(b, 390, 844, true);
    await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 1 });
  };
  let repro = null;
  for (const [w, scale, h] of [[1440, 1, null], [820, 1, null], [390, 1, null], [390, 2, null], [390, 1, 175], [390, 2, 175]]) {
    await size(b, w, w === 390 ? 844 : 900, w === 390);
    await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: scale });
    await fakeViewport(h);
    await wait(400);
    const tag = w + ' at ' + scale + '×' + (h ? ' ' + h + ' px' : '');
    out['palette ' + tag] = await hitSweep('#palette');
    await b.evaluate("document.querySelector('#palette [data-action=row-actions]')?.click()");
    await wait(400);
    out['palette actions ' + tag] = await hitSweep('#palette');
    // The brief's repro: 1 px inside the query's left edge, mid-height.
    if (scale === 2 && h === 175) repro = await b.evaluate(`(() => { const i = ${q('#palette-input')}.getBoundingClientRect(); const x = document.elementFromPoint(i.left + 1, i.top + i.height / 2); return x?.id || x?.className; })()`);
    await b.evaluate("document.querySelector('#palette [data-action=back]')?.click()");
    await wait(300);
  }
  await fakeViewport(null);
  await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 1 });
  await wait(200);
  await press(b, 'Escape');
  await b.evaluate("window.dispatchEvent(new CustomEvent('noise:shortcuts', { cancelable: true }))");
  await waitFor(b, 'sheet', q('#shortcut-sheet') + '.open');
  await wait(400);
  await scanSurface('#shortcut-sheet');
  await press(b, 'Escape');
  await openKeybinds();
  await recordKey('palette');
  await press(b, 'd', { ctrl: true, shift: true });
  await waitFor(b, 'warning', "!!document.querySelector('.kb-warn [data-action=replace]')", 3000);
  await scanSurface('#keybinds-page');
  await click(b, '#settings-close');
  assert.equal(repro, 'palette-input', '2× and 175 px, in a row’s actions: 1 px inside the query’s left edge is the query');
  for (const [k, v] of Object.entries(out)) assert.deepEqual(v, [], k + ': ' + JSON.stringify(v));
});

// A burst of resizes at one size places the card the same way each time
// (fit is one pass): 195 × 238 (a 2× pinch with a keyboard up).
check(59, 'a burst of resizes at a 195 × 238 visual viewport keeps the card where the first one put it', async () => {
  await phone();
  await press(b, 'k', { ctrl: true });
  await waitFor(b, 'palette', q('#palette') + '.open');
  await type(b, 'e');
  const tops = await b.evaluate(`(() => {
    const d = ${q('#palette')}, tops = [];
    // Narrow and shorten together, so the first sample includes the transition.
    Object.defineProperties(visualViewport, {
      width: { value: 195, configurable: true }, height: { value: 238, configurable: true }, scale: { value: 2, configurable: true },
    });
    for (let k = 0; k < 8; k++) {
      (k % 2 ? window : visualViewport).dispatchEvent(new Event('resize'));
      tops.push(Math.round(d.getBoundingClientRect().top - visualViewport.offsetTop));
    }
    const vv = [visualViewport.width, visualViewport.height];
    delete visualViewport.width; delete visualViewport.scale;
    return { tops, vv, cls: d.className };
  })()`);
  await fakeViewport(null);
  await b.send('Emulation.setPageScaleFactor', { pageScaleFactor: 1 });
  await wait(200);
  await press(b, 'Escape');
  console.log('     ' + JSON.stringify(tops));
  assert.equal(tops.vv[0], 195, 'a 195 px wide visual viewport');
  assert.deepEqual(tops.tops, tops.tops.map(() => tops.tops[0]), 'the same top every time: ' + JSON.stringify(tops));
});

let failed = 0, passed = 0;
try {
  // Check 1 joins a call; the call-dependent minor check follows it.
  for (const c of checks) {
    if (only && !only.includes(c.n)) continue;
    try {
      await c.fn();
      passed++;
      console.log(`ok   ${c.n} ${c.label}`);
    } catch (e) {
      failed++;
      console.log(`FAIL ${c.n} ${c.label}\n     ${String(e.message).split('\n').join('\n     ')}`);
    }
  }
  const errors = b.pageErrors.filter((e) => !/AbortError|NotAllowedError/.test(e));
  if (errors.length) { failed++; console.log('FAIL page errors\n     ' + errors.slice(0, 5).join('\n     ')); }
  console.log(`palette edges: ${passed} passed, ${failed} failed`);
} finally {
  await b.close().catch(() => {});
  await h.close();
}
process.exitCode = failed ? 1 : 0;
