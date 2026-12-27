// Keyboard shortcuts (UX work package 9): one registry for every shortcut the
// client has, the device's own bindings, conflict checks and the one keydown
// dispatcher. The shortcut sheet (palette.mjs), the command palette's
// shortcut labels, the static hints in index.html (`data-shortcut`) and the
// Keybinds page (keybinds.mjs) all read from here, so they cannot drift.
//
// A binding is a combo string: modifiers in a fixed order, then one key, all
// joined by "+": `Mod` (Ctrl, or Cmd on a Mac), `Ctrl` (a Mac's Control),
// `Alt`, `Shift`, `Meta` (the Windows key), then the key (keyName): what
// the layout types for a character key (`K`, `,`, `?`, `Plus` for "+"),
// so Ctrl C is Copy on every layout, or the key's name (`ArrowUp`,
// `Escape`, `F5`…). Recording, labels, matching and the reserved lists all
// use this one model. Bindings are kept per
// device (localStorage), apply at once, and follow other tabs (storage
// event). Nothing here needs the host.

export const isMac = (() => {
  const p = globalThis.navigator?.userAgentData?.platform || globalThis.navigator?.platform || '';
  return /mac|iphone|ipad/i.test(p);
})();

const STORE_KEY = 'noise.keybinds.v1';

// The sheet's groups, in order.
export const GROUPS = ['Navigate', 'Panels and reading', 'Messages', 'Voice'];

// Contextual edits, not global bindings. In particular Mod+B is still
// available for folding the sidebar when there is no composer selection.
export const FORMATTING = [
  { keys: 'Mod+B', label: 'Bold selection', mark: '**' },
  { keys: 'Mod+I', label: 'Italic selection', mark: '*' },
  { keys: 'Mod+U', label: 'Underline selection', mark: '__' },
  { keys: 'Shift+Enter', label: 'Continue or end a list or quote' },
];

// Every shortcut the client has. `keys`: the default combo. `fixed`: not
// rebindable (the composer, Esc and the feed own them). `hold`: acts while
// held (push to talk). `single`: one key without modifiers only. `global`:
// the Windows app can register it system-wide (`desktop` says how).
// `sheet`: shown on the sheet (default true; the sheet has the mockup's
// rows only, parts › keys); `pairWith`: drawn on one row with that
// shortcut (or those shortcuts); `rowLabel`: the sheet's words. `where`: a fixed scope that is
// not "in the app"; `sheetWhere`: the sheet's words for it; `sheetAfter`: the
// row the sheet draws this one after (the mockup's order).
export const SHORTCUTS = [
  { id: 'palette', group: 'Navigate', label: 'Jump to anything', keys: 'Mod+K' },
  { id: 'channel-prev', group: 'Navigate', label: 'Previous channel', keys: 'Alt+ArrowUp', pairWith: 'channel-next', rowLabel: 'Previous / next channel' },
  { id: 'channel-next', group: 'Navigate', label: 'Next channel', keys: 'Alt+ArrowDown', sheet: false },
  { id: 'unread-next', group: 'Navigate', label: 'Next unread channel', keys: 'Alt+Shift+ArrowDown' },
  { id: 'settings', group: 'Navigate', label: 'Open settings', keys: 'Mod+,', sheet: false },
  { id: 'shortcuts', group: 'Navigate', label: 'Keyboard shortcuts', keys: '?', fixed: true, where: 'outside text fields', sheet: false },
  { id: 'close', group: 'Panels and reading', label: 'Close the open panel or popup, or mark read', rowLabel: 'Close the open panel or popup', keys: 'Escape', fixed: true },
  { id: 'mark-read', group: 'Panels and reading', label: 'Mark channel read', keys: 'Shift+Escape' },
  { id: 'jump-unread', group: 'Panels and reading', label: 'Jump to the first unread message', keys: 'Shift+PageUp', fixed: true, sheet: false },
  { id: 'send', group: 'Messages', label: 'Send', keys: 'Enter', fixed: true, where: 'in the composer', sheet: false },
  { id: 'newline', group: 'Messages', label: 'New line', keys: 'Shift+Enter', fixed: true, where: 'in the composer', sheet: false },
  { id: 'complete', group: 'Messages', label: 'Complete a slash command', keys: 'Tab', fixed: true, where: 'in the composer', sheet: false },
  { id: 'message-move', group: 'Messages', label: 'Previous / next message', keys: 'ArrowUp', also: 'ArrowDown', fixed: true, where: 'with a message focused', sheet: false },
  { id: 'mute', group: 'Voice', label: 'Mute', keys: 'Mod+Shift+M', global: true },
  { id: 'deafen', group: 'Voice', label: 'Deafen', keys: 'Mod+Shift+D', global: true },
  { id: 'ptt', group: 'Voice', label: 'Push-to-talk (hold)', keys: 'V', hold: true, single: true, global: true },
  { id: 'golive', group: 'Voice', label: 'Go live in your voice room', keys: 'Mod+Shift+S', sheet: false },
  // The mockup's palette and Keybinds list it; no key by default. Until
  // WP7's connection popover it is listed and bindable but unavailable.
  { id:'return-call', group:'Voice', label:'Return to call', keys:'Mod+Shift+V', sheet:false },
  { id:'leave-call', group:'Voice', label:'Leave call', keys:'Mod+Shift+H', sheet:false },
  { id:'stream-stats', group:'Voice', label:'Stream stats', keys:'S', where:'on a stream', pairWith:'stream-stop', rowLabel:'Stream stats / stop watching', sheetWhere:'stream focused', sheetAfter:'mark-read' },
  { id:'stream-stop', group:'Voice', label:'Watch or stop watching', keys:'W', where:'on a stream or room preview', sheet:false },
  { id:'stream-pop', group:'Voice', label:'Pop out stream', keys:'P', where:'on a stream', pairWith:['stream-theater', 'stream-full'], rowLabel:'Pop out / Theater / Fullscreen' },
  { id:'stream-theater', group:'Voice', label:'Theater', keys:'T', where:'on a stream', sheet:false },
  { id:'stream-full', group:'Voice', label:'Fullscreen', keys:'F', where:'on a stream', sheet:false },
  { id: 'connection', group: 'Voice', label: 'Show connection details', keys: '', sheet: false },
];
const BY_ID = new Map(SHORTCUTS.map((s) => [s.id, s]));
export const shortcut = (id) => BY_ID.get(id) || null;
export const rebindable = () => SHORTCUTS.filter((s) => !s.fixed);

// The Windows app registers mute and deafen system-wide (src/desktop/hotkeys.rs)
// when its "Global hotkeys" setting is on, and push to talk on its own key
// (any key or Mouse 4 / 5, recorded natively) when "Global Push-to-Talk" is
// on. The defaults below are Ctrl Shift M and Ctrl Shift D; the Keybinds page
// rebinds all three through the bridge (captureHotkey for mute and deafen,
// the push-to-talk capture for push to talk), and the bridge reports the
// current keys as muteLabel / deafenLabel (see IMPLEMENTATION.md, WP9 desktop
// contract and WP14 item 34).
export const DESKTOP_GLOBAL = { mute: 'Mod+Shift+M', deafen: 'Mod+Shift+D' };
// The Windows app's default push-to-talk key (src/desktop/config.rs,
// default_ptt_label). The web client cannot read the app's own binding.
export const DESKTOP_PTT_LABEL = 'Right Alt';

// Keys a page cannot have, or should not take from the browser. `reach:
// false`: the browser never passes it to the page.
const RESERVED = new Map([
  ['Mod+W', ['closes the browser tab', false]],
  ['Mod+Shift+W', ['closes the browser window', false]],
  ['Mod+T', ['opens a new browser tab', false]],
  ['Mod+Shift+T', ['reopens the last closed tab', false]],
  ['Mod+N', ['opens a new browser window', false]],
  ['Mod+Shift+N', ['opens a private browser window', false]],
  ['Mod+Tab', ['switches browser tabs', false]],
  ['Mod+Shift+Tab', ['switches browser tabs', false]],
  ['Mod+PageUp', ['switches browser tabs', false]],
  ['Mod+PageDown', ['switches browser tabs', false]],
  ['Mod+Q', ['quits the browser', false]],
  ['Alt+F4', ['closes the window', false]],
  ['F11', ['switches the browser to full screen', false]],
  ['Mod+Shift+I', ['opens the browser’s developer tools', false]],
  ['Mod+Shift+J', ['opens the browser’s console', false]],
  ['Mod+Shift+C', ['opens the browser’s element picker', false]],
  ['F12', ['opens the browser’s developer tools', false]],
  ['Mod+Shift+Delete', ['clears browsing data', false]],
  ['F5', ['reloads the page', true]],
  ['Mod+R', ['reloads the page', true]],
  ['Mod+Shift+R', ['reloads the page', true]],
  ['Mod+L', ['moves to the address bar', true]],
  ['Alt+D', ['moves to the address bar', true]],
  ['F6', ['moves to the address bar', true]],
  ['Mod+F', ['finds in the page', true]],
  ['F3', ['finds the next match', true]],
  ['Mod+P', ['prints the page', true]],
  ['Mod+S', ['saves the page', true]],
  ['Mod+O', ['opens a file', true]],
  ['Mod+U', ['shows the page source', true]],
  ['Mod+H', ['opens the browser history', true]],
  ['Mod+J', ['opens the browser downloads', true]],
  ['Mod+D', ['bookmarks the page', true]],
  ['Mod+E', ['searches from the address bar', true]],
  ['Mod+=', ['zooms in', true]],
  ['Mod+-', ['zooms out', true]],
  ['Mod+0', ['resets the zoom', true]],
  ['Alt+ArrowLeft', ['goes back a page', true]],
  ['Alt+ArrowRight', ['goes forward a page', true]],
  ['Alt+Home', ['opens the home page', true]],
  ['F1', ['opens the browser’s help', true]],
  ['F7', ['turns on caret browsing', true]],
  ['Tab', ['moves the keyboard focus', true]],
  ['Shift+Tab', ['moves the keyboard focus back', true]],
  ...Array.from({ length: 9 }, (_, i) => ['Mod+' + (i + 1), ['switches to browser tab ' + (i + 1), false]]),
]);

// Editing keys: text fields need them, so no shortcut may take them (a
// binding would steal Select all or Undo from the composer). Refused like
// the browser's keys, with what the key does.
const EDITING = new Map([
  ['Mod+A', 'selects all text'], ['Mod+C', 'copies'], ['Mod+X', 'cuts'], ['Mod+V', 'pastes'],
  ['Mod+Shift+V', 'pastes as plain text'], ['Mod+Z', 'undoes'], ['Mod+Y', 'redoes'], ['Mod+Shift+Z', 'redoes'],
  ['Mod+Insert', 'copies'], ['Shift+Insert', 'pastes'], ['Shift+Delete', 'cuts'],
  ['Mod+Backspace', 'deletes a word'], ['Mod+Delete', 'deletes a word'], ['Alt+Backspace', 'deletes a word'],
  ['Backspace', 'deletes text'], ['Delete', 'deletes text'],
  ['ArrowLeft', 'moves the text cursor'], ['ArrowRight', 'moves the text cursor'],
  ['Home', 'moves to the start of the line'], ['End', 'moves to the end of the line'],
  ['PageUp', 'scrolls a page up'], ['PageDown', 'scrolls a page down'],
  ['Mod+ArrowLeft', 'moves the text cursor by a word'], ['Mod+ArrowRight', 'moves the text cursor by a word'],
  ['Mod+ArrowUp', 'moves the text cursor'], ['Mod+ArrowDown', 'moves the text cursor'],
  ['Mod+Home', 'moves to the start of the text'], ['Mod+End', 'moves to the end of the text'],
  ...['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End', 'PageDown'].map((k) => ['Shift+' + k, 'selects text']),
  ...['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End'].map((k) => ['Mod+Shift+' + k, 'selects text']),
]);

// ------------------------------------------------------------ combos
const CODE_KEYS = {
  Comma: ',', Period: '.', Slash: '/', Backslash: '\\', Semicolon: ';', Quote: '\'', BracketLeft: '[',
  BracketRight: ']', Minus: '-', Equal: '=', Backquote: '`', Space: 'Space', IntlBackslash: '\\',
};
const NAMED = /^(F([1-9]|1\d|2[0-4])|Arrow(Up|Down|Left|Right)|Escape|Enter|Tab|Backspace|Delete|Insert|Home|End|PageUp|PageDown|ContextMenu|Pause|ScrollLock|PrintScreen)$/;
// One printable ASCII character other than "+" (written "Plus"), upper case.
const CHARACTER = /^[!-*,-~]$/;
// A key part the recorder can produce (stored bindings are checked with it).
export const validKey = (key) => key === 'Space' || key === 'Plus' || (CHARACTER.test(key) && key === key.toUpperCase()) || NAMED.test(key);
const MODIFIER_KEYS = new Set(['Control', 'Shift', 'Alt', 'Meta', 'AltGraph', 'CapsLock', 'OS', 'Fn', 'FnLock', 'Hyper', 'Super', 'NumLock']);

// The key part of a combo. A character key is named by what the layout
// types (`key`): Dvorak's Ctrl C is Copy even though it sits where QWERTY
// has I, and the label shows the letter on the key cap. When the layout
// types no ASCII character there (Cyrillic, Greek, a dead key, a Mac's
// Option compositions), the physical key (`code`) names it instead, so
// Ctrl K still opens the palette. Other keys (arrows, F keys, Esc…) are
// named by `key`, with `code` as the fallback.
export function keyName(e) {
  const k = e.key || '';
  if (MODIFIER_KEYS.has(k)) return '';
  if (k === ' ') return 'Space';
  if (k === 'Esc') return 'Escape';
  if ([...k].length === 1) {
    if (k === '+') return 'Plus';
    if (/^[!-~]$/.test(k) && !(isMac && e.altKey && !e.ctrlKey && !e.getModifierState?.('AltGraph'))) return k.toUpperCase();
    return codeName(e.code);
  }
  if (NAMED.test(k)) return k;
  return codeName(e.code);
}
function codeName(c = '') {
  if (/^Key[A-Z]$/.test(c)) return c.slice(3);
  if (/^Digit\d$/.test(c)) return c.slice(5);
  if (c in CODE_KEYS) return CODE_KEYS[c];
  return NAMED.test(c) ? c : '';
}
const ORDER = ['Mod', 'Ctrl', 'Alt', 'Shift', 'Meta'];
// The combo a keydown makes, or '' for a lone modifier or an unknown key.
export function comboFromEvent(e) {
  if (MODIFIER_KEYS.has(e.key)) return '';
  const key = keyName(e);
  if (!key) return '';
  const parts = [];
  const altGraph = !!e.getModifierState?.('AltGraph');
  if (isMac ? e.metaKey : e.ctrlKey || altGraph) parts.push('Mod');
  if (isMac && (e.ctrlKey || altGraph)) parts.push('Ctrl');
  if (e.altKey || altGraph) parts.push('Alt');
  if (e.shiftKey) parts.push('Shift');
  if (!isMac && e.metaKey) parts.push('Meta');
  parts.push(key);
  return parts.join('+');
}
const split = (combo) => {
  const parts = String(combo || '').split('+');
  // "Mod++" never occurs (Equal is "="), but keep a trailing "+" key whole.
  return parts;
};
export const modifiersOf = (combo) => split(combo).slice(0, -1);
export const keyOf = (combo) => split(combo).at(-1) || '';
export const hasModifier = (combo) => modifiersOf(combo).some((m) => m !== 'Shift');
// A combo that would type a character in a text field (a plain or shifted
// letter, digit, symbol or Space): it never fires while typing.
export const typesText = (combo) => !hasModifier(combo) && (keyOf(combo).length === 1 || keyOf(combo) === 'Space' || keyOf(combo) === 'Plus');
// A combo in the canonical order (bindings loaded from storage).
export function normalize(combo) {
  if (typeof combo !== 'string' || !combo || combo.length > 40) return '';
  const parts = combo.split('+');
  const key = parts.pop();
  if (!key || ORDER.includes(key)) return '';
  const mods = ORDER.filter((m) => parts.includes(m));
  if (parts.some((p) => !ORDER.includes(p)) || new Set(parts).size !== parts.length || !validKey(key)) return '';
  return [...mods, key].join('+');
}

const LABELS = {
  Mod: isMac ? 'Cmd' : 'Ctrl', Ctrl: 'Ctrl', Alt: isMac ? 'Option' : 'Alt', Meta: 'Win', ArrowUp: '↑', ArrowDown: '↓', ArrowLeft: '←', ArrowRight: '→',
  Escape: 'Esc', PageUp: 'PgUp', PageDown: 'PgDn', Delete: 'Del', Insert: 'Ins', ContextMenu: 'Menu', Plus: '+',
};
// "Mod+Shift+M" → "Ctrl Shift M" (as the mockup writes keys: one .kbd each).
export const keyLabel = (combo) => combo ? split(combo).map((t) => LABELS[t] ?? t).join(' ') : '';
// For aria-keyshortcuts.
const ARIA = { Mod: isMac ? 'Meta' : 'Control', Ctrl: 'Control', Meta: 'Meta', Space: 'Space', Plus: 'Plus', ',': 'Comma', '.': 'Period', '/': 'Slash' };
export const ariaKeys = (combo) => combo ? split(combo).map((t) => ARIA[t] ?? t).join('+') : '';

// ------------------------------------------------------------ bindings
// The invariant: no two actions share a key. All in-app bindings are one
// scope (the Windows app's global keys are checked apart, in conflict).
// The defaults keep it; setBinding and resetBinding refuse a key another
// action has (they return the conflict), assign takes a key over in one
// step, and load() repairs a stored set that breaks it (an older version,
// another tab, a hand edit): a stored key that is refused now goes back to
// the default, and of two actions with one key, the one set by hand keeps
// it (registry order between two set by hand) and the other has none.
// The Mac registers the exact physical combination across its server
// windows. Keep that view of the key separate from localStorage. Reading
// changes from another page must never write or enable a shortcut.
export const macVoiceActions = ['mute', 'deafen', 'ptt'];
const macKeys = new Map();
export const macKey = action => macKeys.get(action);
export const hasVoiceHotkeys = () => !!globalThis.window?.noiseMac?.features?.includes('voiceHotkeys');
export function watchMacKeys(signal) {
  if (!hasVoiceHotkeys()) return;
  const revision = new Map();
  async function read(action) {
    if (!macVoiceActions.includes(action)) return;
    const generation = (revision.get(action) || 0) + 1;
    revision.set(action, generation);
    let value;
    try { value = await window.noiseMac.request('getHotkey', { action }); }
    catch { value = { error:true }; }
    if (signal.aborted || revision.get(action) !== generation) return;
    showMacKey(action, value);
  }
  window.addEventListener('noise-mac', ({detail}) => {
    if (detail?.type === 'hotkey') void read(detail.action);
  }, { signal });
  signal.addEventListener('abort', () => macKeys.clear(), {once:true});
  for (const action of macVoiceActions) void read(action);
}
export function showMacKey(action, value) {
  const {key, modifiers = [], global} = value || {};
  const mods = { command:'Mod', control:'Ctrl', option:'Alt', shift:'Shift' };
  const combo = key && normalize([...modifiers.map(m => mods[m]), codeName(key)].join('+'));
  const projected = global && combo && !conflict(action, combo) ? combo : '';
  macKeys.set(action, {key, modifiers, global:global === true, projected, error:value?.error});
  globalThis.dispatchEvent?.(new CustomEvent('noise:keybinds', {detail:{mac:action}}));
}
export function macOwnsKey(e, talk = false) {
  if (!e?.code || !macKeys.size) return false;
  const elsewhere = document.body.dataset.voiceElsewhere === 'true';
  for (const [action, { key, modifiers, global }] of macKeys) {
    if (key !== e.code || (action === 'ptt' ? !global || !(talk || elsewhere) : !elsewhere)) continue;
    if (!!e.metaKey === modifiers.includes('command') && !!e.ctrlKey === modifiers.includes('control') &&
        !!e.altKey === modifiers.includes('option') && !!e.shiftKey === modifiers.includes('shift')) return true;
  }
  return false;
}

let overrides = {};
function load() {
  let saved;
  try { saved = JSON.parse(globalThis.localStorage?.getItem(STORE_KEY) || '{}'); } catch {}
  const out = {};
  let repaired = false;
  if (saved && typeof saved === 'object' && !Array.isArray(saved)) {
    for (const [id, combo] of Object.entries(saved)) {
      const s = BY_ID.get(id);
      const next = combo === '' ? '' : normalize(combo);
      if (!s || s.fixed || (combo !== '' && !next) || (next && refusal(s, next))) { repaired = true; continue; }
      if (next !== combo) repaired = true;
      out[id] = next;
    }
  }
  const holder = new Map();
  for (const pass of [(s) => s.id in out, (s) => !(s.id in out)]) {
    for (const s of SHORTCUTS) {
      if (s.fixed || !pass(s)) continue;
      const combo = s.id in out ? out[s.id] : s.keys;
      if (!combo) continue;
      if (holder.has(combo)) { out[s.id] = ''; repaired = true; } else holder.set(combo, s.id);
    }
  }
  if (repaired) {
    try { globalThis.localStorage?.setItem(STORE_KEY, JSON.stringify(out)); } catch {}
  }
  return out;
}
overrides = load();
// Actions sharing a key, as [[combo, [ids]]] (empty while the invariant
// holds; the checks assert it).
export function duplicates() {
  const by = new Map();
  for (const s of SHORTCUTS) {
    if (s.fixed || !binding(s.id)) continue;
    by.set(binding(s.id), [...(by.get(binding(s.id)) || []), s.id]);
  }
  return [...by].filter(([, ids]) => ids.length > 1);
}
function save() {
  try { globalThis.localStorage?.setItem(STORE_KEY, JSON.stringify(overrides)); } catch {}
  changed();
}
function changed() {
  globalThis.dispatchEvent?.(new CustomEvent('noise:keybinds'));
}
globalThis.addEventListener?.('storage', (e) => {
  if (e.key !== STORE_KEY) return;
  overrides = load();
  changed();
});
// Read this device's bindings again now (another tab may have changed them
// and its storage event may not have arrived yet).
export function reload() { overrides = load(); }

// The combo bound to `id` on this device ('' when unbound).
export function binding(id) {
  const s = BY_ID.get(id);
  if (!s) return '';
  return macKeys.get(id)?.projected || (!s.fixed && id in overrides ? overrides[id] : s.keys);
}
export const isDefault = id => binding(id) === BY_ID.get(id)?.keys;
// Bind `combo` to `id` ('' for no key). Returns null when done, or the
// conflict that stopped it (nothing changes): a refused key, or a key
// another action has (see assign). `desktop` as for conflict.
export function setBinding(id, combo, { desktop = null } = {}) {
  const s = BY_ID.get(id);
  if (!s || s.fixed) return { kind: 'fixed', title: 'That action can’t be rebound', text: '' };
  const next = combo === '' ? '' : normalize(combo);
  if (combo !== '' && !next) return { kind: 'reserved', title: 'That isn’t a key', text: '' };
  const problem = next ? conflict(id, next, { desktop }) : null;
  if (problem) return problem;
  put(id, next);
  save();
  return null;
}
// Take `combo` for `id` even when another action has it: that action is
// left with no key, in the same step. Refused keys are still refused.
export function assign(id, combo, { desktop = null } = {}) {
  const s = BY_ID.get(id);
  const next = normalize(combo);
  if (!s || s.fixed || !next) return { kind: 'reserved', title: 'That isn’t a key', text: '' };
  const problem = conflict(id, next, { desktop });
  if (problem && problem.kind !== 'duplicate') return problem;
  for (const other of SHORTCUTS) if (!other.fixed && other.id !== id && binding(other.id) === next) put(other.id, '');
  put(id, next);
  save();
  return null;
}
const put = (id, combo) => {
  if (macKeys.has(id)) macKeys.get(id).projected = '';
  if (combo === BY_ID.get(id).keys) delete overrides[id];
  else overrides[id] = combo;
};
// Back to the default key, unless another action has it now: then the
// duplicate conflict comes back (offer assign, or leave it).
export function resetBinding(id, { desktop = null } = {}) {
  const s = BY_ID.get(id);
  if (!s || isDefault(id)) return null;
  return setBinding(id, s.keys, { desktop });
}
export function resetAll() {
  const previous = { ...overrides };
  for (const [id, key] of macKeys) {
    if (key.projected) previous[id] = key.projected;
    key.projected = '';
  }
  overrides = {};
  save();
  // Restore the complete set atomically, including intentionally unbound
  // actions. Never overwrite a subsequent edit (including another tab's).
  return () => {
    if (Object.keys(overrides).length) return false;
    overrides = previous;
    save();
    return true;
  };
}
// The label shown for a shortcut: its binding, or '' when unbound.
export const label = (id) => {
  if (id === 'shortcuts') return '?';
  const s = BY_ID.get(id);
  if (s?.also) return keyLabel(binding(id)) + ' ' + keyLabel(s.also);
  return keyLabel(binding(id));
};

// ------------------------------------------------------------ conflicts
// What is wrong with binding `combo` to `id`, or null:
//   { kind: 'single', title, text }    push to talk takes one plain key
//   { kind: 'reserved', title, text }  the browser keeps it
//   { kind: 'editing', title, text }   text fields need it (EDITING)
//   { kind: 'fixed', title, text }     Noise already uses it, not movable
//   { kind: 'duplicate', other, title, text }  another action has it
// `desktop`: the Windows app's state (global mute and deafen keys taken).
// The first four never depend on other bindings (refusal).
function refusal(s, combo) {
  const name = keyLabel(combo);
  if (s.single && modifiersOf(combo).length && !(s.id === 'ptt' && hasVoiceHotkeys())) {
    return { kind: 'single', title: s.label.replace(/ \(hold\)$/, '') + ' takes one key', text: 'Pick a single key without ' + LABELS.Mod + ', ' + LABELS.Alt + ' or Shift.' };
  }
  const reserved = RESERVED.get(combo);
  if (reserved) {
    const [does, reaches] = reserved;
    return {
      kind: 'reserved', title: name + ' ' + does,
      text: (reaches ? 'Noise would take it from the browser.' : 'It won’t reach Noise in the browser.') + ' Pick another combination.',
    };
  }
  const editing = EDITING.get(combo);
  if (editing) return { kind: 'editing', title: name + ' ' + editing + ' in text fields', text: 'Text fields need it. Pick another combination.' };
  for (const f of SHORTCUTS) {
    if (!f.fixed) continue;
    const taken = f.id === 'shortcuts' ? ['?', 'Shift+?', 'Shift+/'].includes(combo) : combo === f.keys || combo === f.also;
    if (taken) return { kind: 'fixed', title: name + ' is already ' + lower(f.label), text: 'That key stays with it. Pick another combination.' };
  }
  return null;
}
export function conflict(id, combo, { desktop = null } = {}) {
  const s = BY_ID.get(id);
  if (!s || !combo) return null;
  const name = keyLabel(combo);
  const refused = refusal(s, combo);
  if (refused) return refused;
  if (desktop?.globalHotkeys) {
    for (const [other, fallback] of Object.entries(DESKTOP_GLOBAL)) {
      const label = desktop[other + 'Label'];
      const keys = label ? label.replace(/^Ctrl /, 'Mod ').replace(/ /g, '+') : fallback;
      if (other !== id && keys === combo) return { kind: 'fixed', title: name + ' is the Windows app’s global ' + lower(BY_ID.get(other).label) + ' key', text: 'Pick another combination, or turn global hotkeys off in Settings › Keybinds.' };
    }
  }
  for (const other of SHORTCUTS) {
    if (other.fixed || other.id === id) continue;
    if (binding(other.id) === combo) {
      return { kind: 'duplicate', other: other.id, title: name + ' is already ' + lower(other.label), text: 'Use it here instead, and ' + lower(other.label) + ' has no key until you set one.' };
    }
  }
  return null;
}
// A stored Ctrl+Alt symbol may type when its layout is unknown, or when
// Shift selects a level the layout map does not describe. The recorder,
// the Keybinds note and the keydown gate all use this predicate.
export function mayType(combo) {
  const mods = modifiersOf(combo);
  const key = keyOf(combo);
  const ctrl = isMac ? 'Ctrl' : 'Mod';
  const meta = isMac ? 'Mod' : 'Meta';
  const symbol = key === 'Plus' || (CHARACTER.test(key) && !/^[A-Z0-9]$/i.test(key));
  return symbol && mods.includes(ctrl) && mods.includes('Alt') && !mods.includes(meta)
    && (!layoutMap || mods.includes('Shift'));
}
export const MAY_TYPE_NOTE = 'On some keyboard layouts this key combination types a character; it won’t fire while you’re typing in a text field.';
function lower(text) { return text.charAt(0).toLowerCase() + text.slice(1); }

// Is this keydown exactly the binding of `id`, modifiers included? (Push
// to talk: Shift G is not G.)
export function matches(id, e) {
  const combo = binding(id);
  return !!combo && comboFromEvent(e) === combo;
}

// Is this keydown part of an input method's work? Its Esc cancels the
// composition; `Process`, keyCode 229 and `Unidentified` are keys the IME
// takes. Every key handler asks this one test (the guard below runs it in
// front of all of them).
export const composing = (e) => !!e.isComposing || e.keyCode === 229 || e.key === 'Process' || e.key === 'Unidentified';

// The current layout's base character for each physical key, where the
// browser can say (Chromium's navigator.keyboard.getLayoutMap()): KeyQ is
// "q" on QWERTZ, "'" on Linux Dvorak. Read again when the layout changes
// and when the window gets focus (a layout switch elsewhere). Tests set it.
let layoutMap = null;
export function setLayoutMap(map) {
  const availabilityChanged = !!map !== !!layoutMap;
  layoutMap = map || null;
  if (availabilityChanged) globalThis.dispatchEvent?.(new Event('noise:keyboard-layout'));
}
const readLayout = () => {
  globalThis.navigator?.keyboard?.getLayoutMap?.().then(setLayoutMap, () => setLayoutMap(null));
};
readLayout();
globalThis.navigator?.keyboard?.addEventListener?.('layoutchange', readLayout);
globalThis.addEventListener?.('focus', readLayout);

// The unit tests run the Mac rule (Option alone types) on any platform.
let macRules = isMac;
export function setMacRules(on) { macRules = on == null ? isMac : !!on; }
// Does this keydown type text, make a shortcut, or might it do either?
//   'types': a dead key (Mac Option N for ã, a Linux AltGr dead acute) and
//     an input method's keys always; a chord whose character is not its
//     key's own (below). Refused by the recorder; never fires, anywhere.
//   'shortcut': everything else that cannot type: a plain or Shift key
//     (handled by the gate's own rules), Alt alone off a Mac (Alt without
//     Ctrl and without AltGraph never makes an AltGr character), Ctrl Alt
//     with a letter or digit, a named key.
//   'maybe': without a layout map, Ctrl Alt or AltGraph with any ASCII
//     symbol (German AltGr Q "@", but also Linux Dvorak's Ctrl Alt ' on
//     KeyQ, French Ctrl Alt , on KeyM and a US Ctrl Alt ;: nothing says
//     which). The recorder accepts it with a note; the gate fires it outside
//     text fields only.
// Only AltGr (Windows reports it as Ctrl and Alt; Firefox and Linux report
// AltGraph) or a Mac's Option can type. Then:
//   - with a layout map (Chromium) the map decides alone: the chord types
//     when its key differs from the character this physical key types on its
//     own (German AltGr Q "@" is not "q"; German Alt # on Backslash is "#",
//     a shortcut; Dvorak Ctrl Alt ' on KeyQ is "'", a shortcut; a key the
//     map does not list types, unless it is a letter, a digit or a keypad
//     key). With Shift the map knows no character for a symbol: a letter
//     is compared, a non-ASCII character types and an ASCII symbol is
//     'maybe';
//   - without one, an ASCII letter or digit is a shortcut, even with
//     AltGraph reported (Firefox on Windows reports it for Ctrl Alt K); a
//     non-ASCII character types; every ASCII symbol is 'maybe'.
export function keyClass(e) {
  const k = e.key || '';
  if (k === 'Dead' || composing(e)) return 'types';
  if ([...k].length !== 1 || k === ' ' || /\p{C}/u.test(k)) return 'shortcut';
  const altGraph = !!e.getModifierState?.('AltGraph');
  const option = macRules && e.altKey && !e.metaKey && !e.ctrlKey;
  const ctrlAlt = e.ctrlKey && e.altKey && !e.metaKey;
  if (!altGraph && !option && !ctrlAlt) return 'shortcut';
  const ascii = /^[!-~]$/.test(k);
  if (ascii && mayType(comboFromEvent(e))) return 'maybe';
  const alphanumeric = /^[A-Z0-9]$/i.test(k);
  if (!layoutMap) return alphanumeric ? 'shortcut' : 'types';

  // The map describes only the unshifted level. Ctrl+Alt shifted symbols
  // were handled above. Preserve Option input when that level is unknown.
  if (e.shiftKey && !/^\p{L}$/u.test(k)) return alphanumeric ? 'shortcut' : 'types';
  const base = /^Numpad/.test(e.code || '') ? k : layoutMap.get(e.code);
  if (base == null) return alphanumeric ? 'shortcut' : 'types';
  return k.toLowerCase() === base.toLowerCase() ? 'shortcut' : 'types';
}
export const typesCharacter = (e) => keyClass(e) === 'types';

// Did the keydown being handled right now end an input method's
// composition with Esc? That Esc arrives as a composing keydown (isComposing,
// or keyCode 229 with the Escape code); Chromium then ends the composition
// and fires the dialog's native `cancel` for that same key. A dialog asks
// this before closing (the palette): the mark is set by that keydown only
// (no other composing key, which never sends a cancel), the first cancel
// takes it, and it is gone when that task ends, so any other close request
// and a fresh Esc (isComposing false) always close.
let imeEsc = false;
const markImeEsc = () => {
  if (imeEsc) return;
  imeEsc = true;
  setTimeout(() => { imeEsc = false; }, 0);
};
export const takeImeCancel = () => {
  const was = imeEsc;
  imeEsc = false;
  return was;
};

// The guard in front of every key handler: an input method's keydown
// goes to the IME and its text field, and no handler of the app sees it
// (window, capture phase, installed before any other listener). Its
// default action (the composition) is untouched.
globalThis.addEventListener?.('keydown', (e) => {
  if (!composing(e)) return;
  if (e.key === 'Escape' || (e.keyCode === 229 && e.code === 'Escape')) markImeEsc();
  e.stopImmediatePropagation();
}, true);

// ------------------------------------------------------------ the gate
// One rule decides whether a key event is an in-app shortcut. Every binding
// goes through it (installShortcuts), push to talk included (room-media.mjs):
//   1. Never during IME composition.
//   2. Never while a modal dialog is open (Settings, the palette, the sheet,
//      the join prompt, a confirmation…) unless that dialog is the call
//      surface (`data-call-surface`): the dialog owns its keys.
//   3. Arrows (with or without modifiers, Alt ↓ included) belong to a
//      focused select, listbox, combobox, slider or spin button; a
//      character typed through AltGr (keyClass 'types') is never a
//      shortcut, and one that may be ('maybe') never in a text field.
//   4. Otherwise a combo with Ctrl, Cmd, Alt or the Windows key fires
//      wherever focus is. None of them is an editing key (EDITING: Ctrl A,
//      C, V, X, Z, Y, word moves…), because those cannot be bound.
//   5. A key without those modifiers (a plain key, or Shift and a key) does
//      not fire when it would type or edit there: a key that types (a
//      letter, digit, symbol or Space, with or without Shift) or a plain key
//      (V, F2, Esc…) never fires in an editable field (text inputs,
//      textarea, select, contenteditable, role=textbox). And no such key
//      fires on a control that uses it itself: Space or Enter on a button,
//      link, checkbox, radio, switch, summary, tab, option or menu item;
//      arrows, Home, End, PageUp or PageDown in a slider, spin button, menu,
//      listbox, tab list, radio group, tree, grid or toolbar.
//   6. In a text field an Alt (Option) or Shift arrow, Home, End, PageUp or
//      PageDown (Alt ↑ ↓ for channels, Alt Shift ↓ for the next unread,
//      Shift PageUp for the first unread) fires only when the field has
//      nothing to do with it (fieldUsesKey): it is empty, or no text is
//      selected and the caret is on the first line (↑) or last line (↓),
//      or at the start or end for the keys that move by word or select.
//      On every platform alike.
const EDITABLE = 'textarea, select, [contenteditable]:not([contenteditable="false"]), [role="textbox"], [role="searchbox"], [role="combobox"], '
  + 'input:not([type=checkbox], [type=radio], [type=button], [type=submit], [type=reset], [type=range], [type=color], [type=file], [type=image])';
const ACTIVATES = 'button, a[href], summary, input, [role=button], [role=link], [role=checkbox], [role=radio], [role=switch], [role=tab], '
  + '[role=option], [role=menuitem], [role=menuitemcheckbox], [role=menuitemradio], [role=treeitem], [role=gridcell]';
const NAVIGATES = 'input[type=range], [role=slider], [role=spinbutton], [role=scrollbar], [role=menu], [role=menubar], [role=listbox], '
  + '[role=tablist], [role=radiogroup], [role=tree], [role=treegrid], [role=grid], [role=toolbar]';
const NAV_KEY = /^(Arrow(Up|Down|Left|Right)|Home|End|PageUp|PageDown)$/;
const OWNS_ARROWS = 'select, [role=listbox], [role=combobox], [role=slider], [role=spinbutton], input[type=range], input[type=number]';
export const typing = (el) => !!el?.closest?.(EDITABLE);
// Textareas expose a caret offset but no line boxes. Measure the same text
// at the field's content width without changing its selection or scroll.
function anotherWrappedLine(field, offset, backward) {
  if (field.tagName !== 'TEXTAREA' || field.wrap === 'off') return false;
  const style = getComputedStyle(field);
  const mirror = document.createElement('div');
  mirror.style.cssText = 'position:fixed;visibility:hidden;pointer-events:none;box-sizing:content-box;padding:0;border:0;margin:0';
  for (const prop of ['font', 'letterSpacing', 'wordSpacing', 'whiteSpace', 'overflowWrap', 'wordBreak', 'tabSize', 'textIndent', 'textTransform', 'direction']) {
    mirror.style[prop] = style[prop];
  }
  mirror.style.width = (field.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight)) + 'px';
  const text = mirror.appendChild(document.createTextNode(field.value));
  field.parentNode.append(mirror);
  try {
    const range = document.createRange();
    const value = field.value;
    // The line a character [a, b) is drawn on. A caret offset alone is
    // ambiguous at a soft wrap: the end of one visual line and the start of
    // the next are the same offset, and a textarea does not say which side
    // the caret is drawn on. So the characters on both sides of the caret
    // are measured; if either is on another line than the field's first
    // (↑) or last (↓) line, the field may still move the caret that way and
    // keeps the key.
    const lineTop = (a, b) => {
      range.setStart(text, a);
      range.setEnd(text, b);
      const rects = range.getClientRects();
      return (rects.length ? rects[0] : range.getBoundingClientRect()).top;
    };
    const low = (i) => { const c = value.charCodeAt(i); return c >= 0xdc00 && c <= 0xdfff; };
    const high = (i) => { const c = value.charCodeAt(i); return c >= 0xd800 && c <= 0xdbff; };
    // The reference line: that of the first (↑) or last (↓) character.
    // Not a marker after the text: after a trailing space a marker can wrap
    // onto a line the field never draws.
    const end = value.length;
    const ref = backward ? lineTop(0, high(0) ? 2 : 1) : lineTop(low(end - 1) && end > 1 ? end - 2 : end - 1, end);
    const sides = [];
    const NL = String.fromCharCode(10);
    if (offset > 0 && value[offset - 1] !== NL) sides.push([low(offset - 1) && offset > 1 ? offset - 2 : offset - 1, offset]);
    if (offset < end && value[offset] !== NL) sides.push([offset, high(offset) ? offset + 2 : offset + 1]);
    return sides.some(([a, b]) => Math.abs(lineTop(a, b) - ref) > 1);
  } finally { mirror.remove(); }
}
// Would a text field use this Alt (Option) or Shift arrow, Home, End,
// PageUp or PageDown itself (rule 6)? Option ↑ ↓ move the caret by
// paragraph on a Mac, Shift selects, Option ← → move by word: the field
// keeps the key while there is text selected, or text that way. ↑ and ↓
// without Shift: while there is another line that way. An empty field, or
// a caret already on its first line (↑) or last line (↓), lets it go.
export function fieldUsesKey(el, key, shift) {
  const field = el?.closest?.(EDITABLE);
  if (!field) return false;
  let text, start, end;
  if ('value' in field && typeof field.selectionStart === 'number') {
    text = field.value;
    start = field.selectionStart;
    end = field.selectionEnd;
  } else if ('value' in field && !('isContentEditable' in field && field.isContentEditable)) {
    // A field without a text caret (a select, a number input).
    return String(field.value ?? '') !== '';
  } else {
    text = field.textContent || '';
    const sel = globalThis.getSelection?.();
    if (!sel?.rangeCount) return text !== '';
    const range = sel.getRangeAt(0);
    if (!field.contains(range.startContainer)) return text !== '';
    const before = globalThis.document.createRange();
    before.selectNodeContents(field);
    before.setEnd(range.startContainer, range.startOffset);
    start = before.toString().length;
    end = start + range.toString().length;
  }
  if (!text) return false;
  if (start !== end) return true;
  const back = text.slice(0, start), ahead = text.slice(end);
  const backward = /^(ArrowUp|ArrowLeft|Home|PageUp)$/.test(key);
  if (!shift && (key === 'ArrowUp' || key === 'ArrowDown')) {
    const remaining = backward ? back : ahead;
    return remaining.includes('\n') || (!!remaining && anotherWrappedLine(field, start, backward));
  }
  return (backward ? back : ahead) !== '';
}
// Does the focused control use this key itself?
export function usesKey(el, key) {
  if (!el?.closest) return false;
  if ((key === 'Space' || key === 'Enter') && el.closest(ACTIVATES)) return true;
  return NAV_KEY.test(key) && !!el.closest(NAVIGATES);
}
function modalOpen() {
  const doc = globalThis.document;
  if (!doc) return null;
  try { return doc.querySelector('dialog:modal'); } catch { return doc.querySelector('dialog[open]'); }
}
// `inFields`: a fixed key that is meant to work in text fields too (Esc,
// Shift PageUp): rule 5's editable-field part does not apply to it.
// `within`: a handler of a modal dialog's own keys (the palette's query,
// the sheet) passes its dialog; rule 2 then lets that dialog's keys
// through, and every other rule applies as anywhere.
export function inAppKey(e, { inFields = false, within = null } = {}) {
  // A dead key starts an accent: never a shortcut, wherever focus is.
  if (composing(e) || e.key === 'Dead') return false;
  const dialog = modalOpen();
  if (dialog && dialog !== within && !dialog.hasAttribute('data-call-surface')) return false;
  const combo = comboFromEvent(e);
  if (!combo) return false;
  const key = keyOf(combo);
  if (NAV_KEY.test(key) && e.target?.closest?.(OWNS_ARROWS)) return false;
  // A key that types a character (AltGr, a dead key) is never a
  // shortcut, in a text field or anywhere else; one that may type on this
  // layout (keyClass 'maybe': no layout map) never in a text field.
  const kind = keyClass(e);
  if (kind === 'types' || (kind === 'maybe' && typing(e.target))) return false;
  // In a text field an Alt (Option) or Shift arrow, Home, End, PageUp or
  // PageDown is the field's while it still has somewhere to go (rule 6).
  if (NAV_KEY.test(key) && (e.altKey || e.shiftKey) && !e.ctrlKey && !e.metaKey && typing(e.target) && fieldUsesKey(e.target, key, e.shiftKey)) return false;
  if (hasModifier(combo)) return true;
  if (!inFields && (typesText(combo) || !modifiersOf(combo).length) && typing(e.target)) return false;
  return !usesKey(e.target, key);
}
// shell.js is a classic script; its one key hook (Ctrl F) asks the gate here.
if (globalThis.window) globalThis.window.noiseInAppKey = inAppKey;

// ------------------------------------------------------------ dispatch

// One keydown listener for every rebindable shortcut, in the capture phase
// so it decides before the page's own key handlers (which leave a key whose
// default was prevented alone). `handlers[id](e)` runs the action and
// returns false when it did nothing (the key then goes on as if unbound).
// `ready()` says whether shortcuts apply now (signed in). `skip(id)`: a
// shortcut the Windows app already handles system-wide. Whether a key
// counts at all is the gate's (inAppKey).
export function installShortcuts(handlers, { ready = () => true, skip = () => false, signal } = {}) {
  const onKey = (e) => {
    if (e.defaultPrevented || !ready(e) || !inAppKey(e)) return;
    if (e.key === '?' && !e.ctrlKey && !e.metaKey && !e.altKey && handlers.shortcuts) {
      if (handlers.shortcuts(e) !== false) e.preventDefault();
      return;
    }
    const combo = comboFromEvent(e);
    if (skip(null, e)) return;
    for (const s of SHORTCUTS) {
      if (s.fixed || s.hold || !handlers[s.id] || binding(s.id) !== combo) continue;
      if (skip(s.id)) return;
      if (e.repeat && !['channel-prev', 'channel-next', 'unread-next'].includes(s.id)) { e.preventDefault(); return; }
      if (handlers[s.id](e) !== false) e.preventDefault();
      return;
    }
  };
  window.addEventListener('keydown', onKey, { capture: true, signal });
  return onKey;
}

// Static hints in the page: an element with data-shortcut="<id>" shows the
// key (a .kbd shows the label, hidden when unbound); a control with
// data-shortcut-for="<id>" and data-title gets "title (keys)" and
// aria-keyshortcuts. A key that cannot be rebound is written once, as a combo:
// data-keys="Mod+F" on the control, its key cap, or both.
export function paintHints(root = document) {
  for (const el of root.querySelectorAll('[data-keys]')) {
    const text = keyLabel(el.dataset.keys);
    if (!text) continue;
    if (el.matches('kbd, .kbd')) { el.textContent = text; continue; }
    el.setAttribute('aria-keyshortcuts', ariaKeys(el.dataset.keys));
    if (!el.title) continue;
    el.dataset.hintTitle ??= el.title;
    el.dataset.hintKey = text;
    el.title = el.dataset.hintTitle + (globalThis.document?.body?.dataset.shortcutHints === 'on' ? ' (' + text + ')' : '');
  }
  for (const el of root.querySelectorAll('[data-shortcut]')) {
    const text = label(el.dataset.shortcut);
    el.textContent = text;
    el.hidden = !text;
  }
  for (const el of root.querySelectorAll('[data-shortcut-for]')) {
    const id = el.dataset.shortcutFor;
    const text = label(id);
    const title = el.dataset.title || el.title.replace(/ \([^)]*\)$/, '');
    el.title = text && globalThis.document?.body?.dataset.shortcutHints === 'on' ? title + ' (' + text + ')' : title;
    const aria = id === 'shortcuts' ? '?' : ariaKeys(binding(id));
    if (aria) el.setAttribute('aria-keyshortcuts', aria);
    else el.removeAttribute('aria-keyshortcuts');
  }
}

// ------------------------------------------------------------ Noise for Windows

// The app's global mute, deafen and push to talk keys while Noise itself has
// focus. Its low-level hook does not see keys the WebView2 takes while Noise
// is in front (rc.3 F-02), so the page acts on those keys itself. When both
// see one press, only the first of the two acts: a toggle from the other
// side within DESKTOP_DEDUPE_MS is the same press and is dropped. Push to
// talk is a held state, so both may report it.
export const DESKTOP_DEDUPE_MS = 600;
const DESKTOP_ACTIONS = { 'toggle-mute': 'mute', 'toggle-deafen': 'deafen', mute: 'mute', deafen: 'deafen' };

// `take(action, source)`: whether a toggle from `source` ('page' or
// 'desktop') acts. `now` is injectable for tests.
export function createDesktopDedupe(now = () => performance.now()) {
  const last = new Map();
  return {
    take(action, source) {
      const id = DESKTOP_ACTIONS[action];
      if (!id) return true;
      const t = now();
      const prev = last.get(id);
      if (prev && prev.source !== source && t - prev.at < DESKTOP_DEDUPE_MS) {
        last.delete(id);
        return false;
      }
      last.set(id, { at: t, source });
      return true;
    },
  };
}
export const desktopDedupe = createDesktopDedupe();

// Which of the app's global toggles ('mute' or 'deafen') the keydown `e`
// is, given the app's keys `d` ({ globalHotkeys, muteVk, muteMods,
// deafenVk, deafenMods }; mods: Ctrl 1, Shift 2, Alt 4, Win 8), or null.
export function desktopToggleFor(d, e) {
  if (!e || !d?.globalHotkeys) return null;
  const mods = (e.ctrlKey ? 1 : 0) | (e.shiftKey ? 2 : 0) | (e.altKey ? 4 : 0) | (e.metaKey ? 8 : 0);
  return ['mute', 'deafen'].find(id => d[id + 'Vk'] === e.keyCode && d[id + 'Mods'] === mods) || null;
}

// Whether `e` is the app's push to talk key `vk` (a Windows virtual key).
// A left or right modifier is told apart by `code`; mouse buttons are the
// hook's own (it sees them while Noise is in front).
const SIDED = { 0xA0: 'ShiftLeft', 0xA1: 'ShiftRight', 0xA2: 'ControlLeft', 0xA3: 'ControlRight', 0xA4: 'AltLeft', 0xA5: 'AltRight' };
export function isDesktopPttKey(vk, e) {
  if (!vk || !e || vk < 0x08) return false;
  if (SIDED[vk]) return e.code === SIDED[vk];
  return e.keyCode === vk;
}
