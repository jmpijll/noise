// Unit tests for the command palette's matching and ranking
// (src/browser/palette.mjs fuzzy, rank) and the shortcut registry's
// invariants (src/browser/shortcuts.mjs: refused keys, no two actions on one
// key, repair of stored bindings). Pure functions only; the palette, sheet
// and keybinds page are covered by scripts/browser/palette.mjs and
// scripts/browser/palette-edges.mjs in headless Chromium.
//
//   node --test scripts/test-palette.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';

// shortcuts.mjs reads this device's bindings when it loads: a stored set with
// a duplicate and an editing key, to be repaired.
const store = new Map([['noise.keybinds.v1', JSON.stringify({ palette: 'Mod+Shift+M', settings: 'Mod+A', golive: 'Enter', bogus: 'X', ptt: 'F99', 'channel-prev': 'Alt+g', deafen: 'Mod+Shift+NotAKey', 'unread-next': 'Mod+Alt+@' })]]);
globalThis.localStorage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, String(v)), removeItem: (k) => store.delete(k) };
// The desktop-key suite can import the same module first with empty storage
// in a shared Node process. Load a fresh registry against this fixture.
const Keys = await import('../src/browser/shortcuts.mjs?palette-fixture');
const P = await import('../src/browser/palette.mjs');
const rank = P.rank ?? ((items, q, recent) => P.Palette.prototype.rank.call({}, items, q, recent));
const shown = (text, m) => (m ? m.marks.map(([s, e]) => text.slice(s, e)).join('|') : null);

test('fuzzy: the best subsequence, not the first greedy one', () => {
  assert.ok(P.fuzzy('abc', 'xa-bc a'), 'abc in "xa-bc a" (a word-start a later on must not strand b and c)');
  assert.equal(shown('xa-bc a', P.fuzzy('abc', 'xa-bc a')), 'a|bc');
  assert.equal(P.fuzzy('abcd', 'xa-bc a'), null);
  assert.equal(shown('dev-builds', P.fuzzy('bld', 'dev-builds')), 'b|ld');
  assert.equal(shown('general', P.fuzzy('gen', 'general')), 'gen');
  assert.equal(shown('close-calls', P.fuzzy('lo', 'close-calls')), 'lo');
  // Word starts beat mid-word letters for the same query.
  assert.equal(shown('Go to the next channel', P.fuzzy('gtnc', 'Go to the next channel')), 'G|t|n|c');
});

test('fuzzy: the highlight is the path that scored (contiguous bonus inside the choice)', () => {
  assert.equal(shown('aab', P.fuzzy('ab', 'aab')), 'ab');
  assert.deepEqual(P.fuzzy('ab', 'aab').marks, [[1, 3]]);
  assert.equal(shown('xabyab', P.fuzzy('ab', 'xabyab')), 'ab');
  assert.deepEqual(P.fuzzy('ab', 'xa-ab').marks, [[3, 5]], 'a word-start occurrence beats an earlier mid-word one');
  assert.equal(shown('dev builds', P.fuzzy('dev bu', 'dev builds')), 'dev|bu', 'a query with a space matches it in place; the space is not marked');
  // The letter s is a letter, not white space: "s" in "news" marks the s.
  assert.equal(shown('news', P.fuzzy('s', 'news')), 's');
  assert.ok(P.fuzzy('s', 'news').score < P.fuzzy('n', 'news').score, 'a last letter does not get the prefix bonus');
});

// Invariant: a match marks exactly the query's non-space letters, each one
// once, in order, on letters that fold to them.
test('fuzzy: every match marks each non-space query letter exactly once', () => {
  const texts = ['news', 'general', 'close-calls lounge', 'dev builds', 'xa-bc a', 'Squad up', 'aab', 'sss', 'Café de Flore', 'İan', 's s s', 'Watch Mara’s stream', 'w'.repeat(64)];
  const queries = ['s', 'ss', 'n', 'ew', 'news', 'gen', 'lo', 'dev bu', ' s', 's ', 'a b', 'ab', 'abc', 'cafe', 'an', 'sq up', 'w', 'ww', 'mara s', 'x'];
  let checked = 0;
  for (const t of texts) {
    for (const q of queries) {
      const m = P.fuzzy(q, t);
      if (!m) continue;
      checked++;
      const want = [...q.toLowerCase().normalize('NFD').replace(/\p{M}/gu, '')].filter((c) => !/\s/u.test(c));
      const marked = m.marks.map(([s, e]) => t.slice(s, e)).join('');
      const got = [...marked.toLowerCase().normalize('NFD').replace(/\p{M}/gu, '')].filter((c) => !/\s/u.test(c));
      assert.ok(m.marks.length > 0, JSON.stringify(q) + ' in ' + JSON.stringify(t) + ' marks something');
      assert.equal(got.join(''), want.join(''), JSON.stringify(q) + ' in ' + JSON.stringify(t) + ': marked ' + JSON.stringify(marked));
      assert.ok(m.marks.every(([s, e], i) => s < e && (i === 0 || s >= m.marks[i - 1][1])), 'marks in order, not overlapping');
    }
  }
  assert.ok(checked >= 40, 'enough pairs matched: ' + checked);
});

test('fuzzy: accents and case fold; highlights land on the original text', () => {
  assert.ok(P.fuzzy('café', 'Café'));
  assert.ok(P.fuzzy('cafe', 'Café'));
  assert.ok(P.fuzzy('CAFÉ', 'cafe'));
  assert.equal(shown('İan', P.fuzzy('an', 'İan')), 'an', 'İ folds to one letter, so "an" is not shifted');
  assert.equal(shown('İan', P.fuzzy('ia', 'İan')), 'İa');
  assert.equal(shown('Ångström', P.fuzzy('angs', 'Ångström')), 'Ångs');
  // A decomposed é (e + U+0301) highlights whole.
  const decomposed = 'Café night';
  assert.equal(shown(decomposed, P.fuzzy('cafe', decomposed)), 'Café');
  assert.equal(shown('Zoë', P.fuzzy('zoe', 'Zoë')), 'Zoë');
});

test('fuzzy: contiguous and prefix matches outrank scattered ones', () => {
  const s = (q, t) => P.fuzzy(q, t).score;
  assert.ok(s('lo', 'Lounge') > s('lo', 'close-calls'), 'prefix over mid-word');
  assert.ok(s('lo', 'close-calls') > s('lo', 'lfg online'), 'contiguous over scattered');
  assert.ok(s('dev', 'dev-builds') > s('dev', 'Deafen voice'));
});

test('rank: action labels before keyword aliases', () => {
  const actions = [
    { type: 'action', id: 'notify', label: 'Notification settings for #general', keywords: 'mute notifications' },
    { type: 'action', id: 'mute', label: 'Unmute your microphone', keywords: 'mic microphone' },
    { type: 'action', id: 'deafen', label: 'Deafen', keywords: 'sound audio' },
  ];
  assert.deepEqual(rank(actions, 'mute').map((r) => r.item.id), ['mute', 'notify'], 'the label containing "mute" wins');
  assert.deepEqual(rank(actions, 'mic').map((r) => r.item.id)[0], 'mute', 'a scattered label match still beats an alias');
  assert.deepEqual(rank(actions, 'audio').map((r) => r.item.id), ['deafen'], 'an alias alone still finds it');
  // Places: a prefix beats an action prefix; the room you are in wins a tie.
  const places = [
    { type: 'text', id: 1, name: 'lounge' },
    { type: 'voice', id: 2, name: 'Lounge', room: { here: true } },
    { type: 'action', id: 'x', label: 'Leave Lounge' },
  ];
  assert.deepEqual(rank(places, 'lo').map((r) => r.item.id), [2, 1, 'x']);
});

test('registry: editing keys and browser keys are refused as bindings', () => {
  for (const [combo, title] of [
    ['Mod+A', 'Ctrl A selects all text in text fields'], ['Mod+Z', 'Ctrl Z undoes in text fields'], ['Mod+V', 'Ctrl V pastes in text fields'],
    ['Mod+Shift+ArrowLeft', 'Ctrl Shift ← selects text in text fields'], ['Home', 'Home moves to the start of the line in text fields'],
  ]) {
    const c = Keys.conflict('palette', combo);
    assert.equal(c?.kind, 'editing', combo);
    assert.equal(c.title, title);
  }
  assert.equal(Keys.conflict('palette', 'Mod+W').kind, 'reserved');
  assert.equal(Keys.conflict('ptt', 'Mod+B').kind, 'single');
  assert.equal(Keys.conflict('mark-read', 'Enter').kind, 'fixed');
  assert.equal(Keys.conflict('palette', 'Alt+J'), null);
});

test('keys: named by what the layout types, physical key as the fallback', () => {
  const ev = (init) => ({ ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, ...init });
  assert.equal(Keys.comboFromEvent(ev({ key: 'c', code: 'KeyI', ctrlKey: true })), 'Mod+C', 'Dvorak Ctrl C is Copy');
  assert.equal(Keys.conflict('palette', Keys.comboFromEvent(ev({ key: 'c', code: 'KeyI', ctrlKey: true })))?.kind, 'editing');
  assert.equal(Keys.comboFromEvent(ev({ key: 'л', code: 'KeyK', ctrlKey: true })), 'Mod+K', 'a Cyrillic layout falls back to the physical key');
  assert.equal(Keys.comboFromEvent(ev({ key: 'G', code: 'KeyG', shiftKey: true })), 'Shift+G');
  assert.equal(Keys.comboFromEvent(ev({ key: '+', code: 'Equal', shiftKey: true, ctrlKey: true })), 'Mod+Shift+Plus');
  assert.equal(Keys.keyLabel('Mod+Shift+Plus'), 'Ctrl Shift +');
  assert.equal(Keys.comboFromEvent(ev({ key: '?', code: 'Slash', shiftKey: true })), 'Shift+?');
  assert.equal(Keys.comboFromEvent(ev({ key: 'ArrowDown', code: 'ArrowDown', altKey: true })), 'Alt+ArrowDown');
  assert.equal(Keys.comboFromEvent(ev({ key: 'Dead', code: 'Quote' })), "'");
  assert.equal(Keys.comboFromEvent(ev({ key: 'Shift', code: 'ShiftLeft', shiftKey: true })), '');
  assert.equal(Keys.conflict('palette', 'Shift+?')?.kind, 'fixed', '? stays the sheet');
  // Push to talk matches its binding exactly.
  assert.equal(Keys.matches('ptt', ev({ key: 'v', code: 'KeyV' })), true);
  assert.equal(Keys.matches('ptt', ev({ key: 'V', code: 'KeyV', shiftKey: true })), false, 'Shift V is not V');
  assert.equal(Keys.matches('ptt', ev({ key: 'v', code: 'KeyV', ctrlKey: true })), false);
  // Only keys the recorder can produce are valid.
  for (const bad of ['F99', 'F0', 'Mod+g', 'Mod+', '+', 'Shift+NotAKey', 'Mod+Mod+K', 'Numpad1']) assert.equal(Keys.normalize(bad), '', bad);
  for (const good of ['F24', 'Mod+K', 'Alt+Shift+ArrowDown', 'Space', 'Mod+Plus', 'Shift+?']) assert.equal(Keys.normalize(good), good, good);
});

// One event per case: key, code, the modifiers held, and whether the
// browser reports AltGraph. Windows reports AltGr as Ctrl and Alt.
const keyEvent = ({ key, code, ctrl = false, alt = false, shift = false, meta = false, altGraph = false }) => ({
  key, code, ctrlKey: ctrl, altKey: alt, shiftKey: shift, metaKey: meta, getModifierState: (m) => altGraph && m === 'AltGraph',
});
// Base characters of the layouts in these cases (what Chromium's
// navigator.keyboard.getLayoutMap() gives).
const LAYOUTS = {
  german: new Map([['KeyQ', 'q'], ['KeyE', 'e'], ['Digit7', '7'], ['Digit8', '8'], ['Backslash', '#'], ['KeyK', 'k'], ['Comma', ','], ['Digit5', '5'], ['KeyZ', 'y']]),
  french: new Map([['Digit0', 'à'], ['Digit3', '"'], ['KeyK', 'k'], ['KeyQ', 'a'], ['KeyM', ',']]),
  polish: new Map([['KeyA', 'a'], ['KeyL', 'l'], ['KeyK', 'k']]),
  us: new Map([['KeyK', 'k'], ['Comma', ','], ['Semicolon', ';'], ['Digit5', '5'], ['Digit2', '2'], ['KeyN', 'n'], ['Equal', '=']]),
  dvorak: new Map([['KeyQ', "'"], ['KeyI', 'c'], ['KeyK', 't']]),
};
// [name, event, layout, class ('types', 'shortcut' or 'maybe'), or
// [with the layout map, without one]]. With a map the map decides alone;
// without one every ASCII symbol with Ctrl Alt or AltGr is 'maybe': taken,
// and never fired in a text field.
const T = 'types', S = 'shortcut', M = 'maybe';
const TYPING = [
  ['German AltGr Q "@"', { key: '@', code: 'KeyQ', ctrl: true, alt: true, altGraph: true }, 'german', [T, M]],
  ['German AltGr E "€"', { key: '€', code: 'KeyE', ctrl: true, alt: true, altGraph: true }, 'german', T],
  ['German AltGr 7 "{"', { key: '{', code: 'Digit7', ctrl: true, alt: true, altGraph: true }, 'german', [T, M]],
  ['French AltGr 0 "@"', { key: '@', code: 'Digit0', ctrl: true, alt: true, altGraph: true }, 'french', [T, M]],
  ['French AltGr 3 "#"', { key: '#', code: 'Digit3', ctrl: true, alt: true, altGraph: true }, 'french', [T, M]],
  ['Polish AltGr A "ą"', { key: 'ą', code: 'KeyA', ctrl: true, alt: true, altGraph: true }, 'polish', T],
  ['Polish AltGr L "ł", no AltGraph state', { key: 'ł', code: 'KeyL', ctrl: true, alt: true }, 'polish', T],
  ['macOS Option N, a dead key (ã)', { key: 'Dead', code: 'KeyN', alt: true }, 'us', T],
  ['Linux AltGr dead acute', { key: 'Dead', code: 'Equal', altGraph: true }, 'us', T],
  ['Firefox on Windows, Ctrl Alt K with AltGraph', { key: 'k', code: 'KeyK', ctrl: true, alt: true, altGraph: true }, 'us', S],
  ['Linux Dvorak Ctrl Alt \' on KeyQ', { key: "'", code: 'KeyQ', ctrl: true, alt: true }, 'dvorak', [S, M]],
  ['French Ctrl Alt , on KeyM', { key: ',', code: 'KeyM', ctrl: true, alt: true }, 'french', [S, M]],
  ['German Alt # on Backslash (Alt alone is never AltGr)', { key: '#', code: 'Backslash', alt: true }, 'german', S],
  ['German Ctrl Alt # on Backslash', { key: '#', code: 'Backslash', ctrl: true, alt: true }, 'german', [S, M]],
  ['German AltGr Q "@" as CDP and some drivers send it (Ctrl Alt, no AltGraph state)', { key: '@', code: 'KeyQ', ctrl: true, alt: true }, 'german', [T, M]],
  ['German AltGr 8 "[" (a US character, on another key)', { key: '[', code: 'Digit8', ctrl: true, alt: true, altGraph: true }, 'german', [T, M]],
  // Without a map nothing says which: every Ctrl Alt symbol is 'maybe'.
  ['Firefox on Windows, Ctrl Alt ; with AltGraph', { key: ';', code: 'Semicolon', ctrl: true, alt: true, altGraph: true }, 'us', [S, M]],
  ['Firefox on Windows, Ctrl Alt , with AltGraph', { key: ',', code: 'Comma', ctrl: true, alt: true, altGraph: true }, 'us', [S, M]],
  ['US Ctrl Alt ; on Semicolon', { key: ';', code: 'Semicolon', ctrl: true, alt: true }, 'us', [S, M]],
  ['US Ctrl Alt K', { key: 'k', code: 'KeyK', ctrl: true, alt: true }, 'us', S],
  ['US Ctrl Alt ,', { key: ',', code: 'Comma', ctrl: true, alt: true }, 'us', [S, M]],
  ['US Ctrl Alt 5', { key: '5', code: 'Digit5', ctrl: true, alt: true }, 'us', S],
  // The map has no shifted characters: a shifted symbol is 'maybe' with it too.
  ['US Ctrl Alt Shift 2 "@"', { key: '@', code: 'Digit2', ctrl: true, alt: true, shift: true }, 'us', M],
  ['German Ctrl Alt Z (the y key)', { key: 'y', code: 'KeyZ', ctrl: true, alt: true }, 'german', S],
  ['Ctrl Alt ↑', { key: 'ArrowUp', code: 'ArrowUp', ctrl: true, alt: true }, 'us', S],
];

for (const withMap of [true, false]) {
  test('keys: what types a character, ' + (withMap ? 'with' : 'without') + ' a layout map', () => {
    const field = { closest: (sel) => (sel.includes('textarea') ? {} : null) };
    const body = { closest: () => null };
    try {
      for (const [name, init, layout, expected] of TYPING) {
        const kind = Array.isArray(expected) ? expected[withMap ? 0 : 1] : expected;
        Keys.setLayoutMap?.(withMap ? LAYOUTS[layout] : null);
        const e = keyEvent(init);
        assert.equal(Keys.typesCharacter(e), kind === T, name + (kind === T ? ' types a character' : ' does not type for sure'));
        const combo = Keys.comboFromEvent(e);
        if (kind !== S) assert.equal(Keys.inAppKey({ ...e, target: field }), false, name + ' never fires in a text field');
        if (kind === T) assert.equal(Keys.inAppKey({ ...e, target: body }), false, name + ' never fires outside one either');
        else if (combo) assert.equal(Keys.inAppKey({ ...e, target: body }), true, name + ' fires outside a text field');
      }
      // The class itself, once the behaviour is checked.
      for (const [name, init, layout, expected] of TYPING) {
        const kind = Array.isArray(expected) ? expected[withMap ? 0 : 1] : expected;
        Keys.setLayoutMap?.(withMap ? LAYOUTS[layout] : null);
        assert.equal(Keys.keyClass?.(keyEvent(init)), kind, name + ': ' + kind);
      }
    } finally { Keys.setLayoutMap?.(null); }
  });
}

test('keys: macOS Option alone types; Cmd Option does not', () => {
  Keys.setMacRules?.(true);
  try {
    for (const withMap of [true, false]) {
      Keys.setLayoutMap?.(withMap ? LAYOUTS.us : null);
      assert.equal(Keys.keyClass?.(keyEvent({ key: '˚', code: 'KeyK', alt: true })), T, 'Option K "˚"');
      assert.equal(Keys.keyClass?.(keyEvent({ key: '™', code: 'Digit2', alt: true })), T, 'Option 2 "™"');
      assert.equal(Keys.keyClass?.(keyEvent({ key: 'k', code: 'KeyK', alt: true, meta: true })), S, 'Cmd Option K');
    }
  } finally { Keys.setMacRules?.(null); Keys.setLayoutMap?.(null); }
  // Off a Mac, Alt alone is a shortcut whatever it reports as a character.
  assert.equal(Keys.keyClass?.(keyEvent({ key: '#', code: 'Backslash', alt: true })), S, 'Windows Alt #');
});

test('keys: a Ctrl Alt symbol is taken, with a note where the layout is unknown', () => {
  Keys.setLayoutMap?.(null);
  assert.equal(Keys.setBinding('palette', 'Alt+#'), null, 'German Alt # is taken');
  assert.equal(Keys.mayType?.('Mod+Alt+@'), true, 'Ctrl Alt @ may be AltGr typing "@"');
  assert.equal(Keys.mayType?.("Mod+Alt+'"), true);
  for (const no of ['Mod+Alt+K', 'Alt+#', 'Mod+Shift+M', 'Alt+ArrowUp', 'Mod+Alt+5']) assert.equal(Keys.mayType?.(no), false, no);
  Keys.setLayoutMap?.(LAYOUTS.german);
  assert.equal(Keys.mayType?.('Mod+Alt+@'), false, 'with a map the recorder decided from the event');
  Keys.setLayoutMap?.(null);
  assert.equal(Keys.setBinding('palette', "Mod+Alt+'"), null, 'Dvorak Ctrl Alt \' is taken');
  assert.equal(Keys.binding('palette'), "Mod+Alt+'");
  assert.equal(Keys.setBinding('palette', 'Mod+Shift+M'), null);
});

// Keybinds and the dispatcher share mayType. For each layout and physical
// key, compare its note with the actual field and page-body behaviour.
test('keys: every chord with the "may type" note stays out of text fields and fires outside', () => {
  const field = { closest: (sel) => (sel.includes('textarea') ? {} : null) };
  const body = { closest: () => null };
  const altGrOnly = keyEvent({ key: ';', code: 'Semicolon', altGraph: true });
  assert.equal(Keys.comboFromEvent(altGrOnly), 'Mod+Alt+;', 'AltGraph-only reports name the same stored chord');
  const symbols = [...'+!"#$%&\'()*,-./:;<=>?@[\\]^_`{|}~'];
  const codes = ['Semicolon', 'KeyQ', 'KeyM', 'Comma', 'Digit2', 'Digit8', 'Backslash', 'Quote', 'BracketLeft'];
  let noted = 0, plain = 0;
  try {
    for (const layout of [null, 'us', 'german', 'french', 'dvorak']) {
      Keys.setLayoutMap(layout ? LAYOUTS[layout] : null);
      for (const ch of [...symbols, 'k', '5']) {
        for (const shift of [false, true]) {
          for (const altGraph of [false, true]) {
            for (const code of codes) {
              const e = keyEvent({ key: ch, code, ctrl: true, alt: true, shift, altGraph });
              const combo = Keys.comboFromEvent(e);
              const kind = Keys.keyClass(e);
              if (Keys.mayType(combo)) {
                noted++;
                assert.equal(kind, M, combo + ' on ' + code + ' (' + layout + '): the gate sees the same "maybe"');
                assert.equal(Keys.inAppKey({ ...e, target: field }), false, combo + ' on ' + code + ' (' + layout + ') does nothing in a text field');
                assert.equal(Keys.inAppKey({ ...e, target: body }), true, combo + ' on ' + code + ' (' + layout + ') fires outside one');
              } else {
                plain++;
                assert.notEqual(kind, M, combo + ' on ' + code + ' (' + layout + '): no note, so no "maybe" either');
              }
            }
          }
        }
      }
    }
  } finally { Keys.setLayoutMap(null); }
  assert.ok(noted > 500 && plain > 100, 'both kinds were checked: ' + noted + ' noted, ' + plain + ' not');
  // The rulings: without a map every Ctrl Alt symbol has the note; with one
  // only a shifted symbol does; German @, Dvorak ' and French , are taken.
  for (const combo of ['Mod+Alt+;', 'Mod+Alt+@', "Mod+Alt+'", 'Mod+Alt+,', 'Mod+Alt+[']) assert.equal(Keys.mayType(combo), true, combo);
  for (const combo of ['Mod+Alt+K', 'Mod+Alt+5', 'Alt+#', 'Mod+Shift+M', 'Alt+ArrowUp']) assert.equal(Keys.mayType(combo), false, combo);
  Keys.setLayoutMap(LAYOUTS.us);
  assert.equal(Keys.mayType('Mod+Alt+;'), false, 'with a US map Ctrl Alt ; is its own key');
  assert.equal(Keys.mayType('Mod+Alt+Shift+@'), true, 'a shifted symbol the map cannot check');
  Keys.setLayoutMap(LAYOUTS.german);
  assert.equal(Keys.keyClass(keyEvent({ key: '@', code: 'KeyQ', ctrl: true, alt: true })), T, 'German AltGr Q types @');
  Keys.setLayoutMap(null);
});

// Round 8: Alt (Option) or Shift with an arrow, Home, End or a page key is
// the text field's while it has somewhere to go (rule 6).
test('keys: Alt or Shift arrows in a text field fire only when the field is done with them', () => {
  const area = (value, start, end = start) => {
    const f = { value, selectionStart: start, selectionEnd: end };
    f.closest = (sel) => (sel.includes('textarea') ? f : null);
    return f;
  };
  const key = (k, target, { alt = true, shift = false } = {}) => Keys.inAppKey({ key: k, code: k, ctrlKey: false, altKey: alt, shiftKey: shift, metaKey: false, target, getModifierState: () => false });
  const draft = 'one\ntwo';
  assert.equal(key('ArrowDown', area(draft, 1)), false, 'Alt ↓ on the first of two lines moves the caret');
  assert.equal(key('ArrowUp', area(draft, 6)), false, 'Alt ↑ on the last line');
  assert.equal(key('ArrowDown', area(draft, 5, 7)), false, 'Alt ↓ with text selected');
  assert.equal(key('ArrowDown', area(draft, 6)), true, 'Alt ↓ on the last line, nothing selected: the next channel');
  assert.equal(key('ArrowUp', area(draft, 2)), true, 'Alt ↑ on the first line');
  assert.equal(key('ArrowUp', area('', 0)), true, 'an empty field');
  assert.equal(key('ArrowDown', area(draft, 5), { shift: true }), false, 'Alt Shift ↓ with text after the caret selects it');
  assert.equal(key('ArrowDown', area(draft, 7), { shift: true }), true, 'Alt Shift ↓ at the end: the next unread');
  assert.equal(Keys.inAppKey({ key: 'PageUp', code: 'PageUp', ctrlKey: false, altKey: false, shiftKey: true, metaKey: false, target: area(draft, 7), getModifierState: () => false }, { inFields: true }), false, 'Shift PageUp with text before the caret selects it');
  assert.equal(Keys.inAppKey({ key: 'PageUp', code: 'PageUp', ctrlKey: false, altKey: false, shiftKey: true, metaKey: false, target: area(draft, 0), getModifierState: () => false }, { inFields: true }), true, 'Shift PageUp at the start: the first unread');
  assert.equal(key('ArrowDown', { closest: () => null }), true, 'outside a text field Alt ↓ always fires');
});

// Round 8: actions match on their command words, never through a name.
test('rank: an action is found by its command words, not by a name in its label', () => {
  const label = P.actionLabel ?? ((before, name, after = '') => ({ label: before + name + after }));
  const items = [
    { type: 'voice', id: 2, name: 'Lounge', room: { here: true } },
    { type: 'action', id: 'leave', ...label('Leave ', 'Lounge'), keywords: 'hang up disconnect call' },
    { type: 'action', id: 'watch', ...label('Watch ', 'Mara', '’s stream'), keywords: 'live stream' },
    { type: 'action', id: 'members', label: 'Show members', keywords: 'people roster' },
    { type: 'action', id: 'mute', label: 'Mute your microphone', keywords: 'mic microphone' },
  ];
  assert.deepEqual(rank(items, 'lo').map((r) => r.item.id), [2], '"lo" finds Lounge only');
  assert.deepEqual(rank(items, 'mara').map((r) => r.item.id), [], 'nor a person named in a label');
  for (const [q, id] of [['leave', 'leave'], ['watch', 'watch'], ['members', 'members'], ['mute', 'mute'], ['roster', 'members'], ['hang', 'leave']]) {
    assert.equal(rank(items, q)[0]?.item.id, id, q);
  }
  const collision = { type: 'action', ...label('Watch ', 'Watch', '’s stream') };
  assert.deepEqual(rank([collision], 'watch')[0].marks, [[0, 5]], 'a name identical to the verb leaves the verb searchable');
  assert.equal(shown('Leave Lounge', rank(items, 'leave')[0]), 'Leave', 'the highlight lands on the label as drawn');
});

test('keys: a dead key is never a shortcut, anywhere', () => {
  const body = { closest: () => null };
  for (const init of [{ key: 'Dead', code: 'KeyN', alt: true }, { key: 'Dead', code: 'Equal', altGraph: true }, { key: 'Dead', code: 'Quote' }]) {
    assert.equal(Keys.inAppKey({ ...keyEvent(init), target: body }), false, JSON.stringify(init));
  }
  // What Keys would call AltGr chords (so a stored Ctrl Alt @ cannot take the @).
  assert.equal(Keys.comboFromEvent(keyEvent({ key: '@', code: 'KeyQ', ctrl: true, alt: true })), 'Mod+Alt+@');
  assert.equal(Keys.comboFromEvent(keyEvent({ key: 'ą', code: 'KeyA', ctrl: true, alt: true })), 'Mod+Alt+A');
});

test('keys: an input method\'s keys are never shortcuts', () => {
  const ev = (init) => ({ key: 'Escape', code: 'Escape', ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, target: { closest: () => null }, ...init });
  assert.equal(Keys.inAppKey(ev({})), true, 'a plain Esc is');
  for (const e of [ev({ isComposing: true }), ev({ keyCode: 229 }), ev({ key: 'Process', code: 'KeyG' }), ev({ key: 'Unidentified', code: 'KeyG' }), ev({ key: '?', code: 'Slash', shiftKey: true, keyCode: 229 })]) {
    assert.equal(Keys.composing(e), true);
    assert.equal(Keys.inAppKey(e), false);
  }
});

test('registry: stored bindings are repaired on load', () => {
  const b = Object.fromEntries(Keys.rebindable().map((s) => [s.id, Keys.binding(s.id)]));
  assert.equal(b.palette, 'Mod+Shift+M', 'the key set by hand keeps it');
  assert.equal(b.mute, '', 'the default that collided gives it up');
  assert.equal(b.settings, 'Mod+,', 'a stored editing key goes back to the default');
  assert.equal(b.golive, 'Mod+Shift+S', 'a stored fixed key goes back to the default');
  assert.equal(b.ptt, 'V', 'an impossible stored key (F99) is dropped');
  assert.equal(b['channel-prev'], 'Alt+ArrowUp', 'a malformed one too');
  assert.equal(b.deafen, 'Mod+Shift+D');
  assert.equal(b['unread-next'], 'Mod+Alt+@', 'a stored Ctrl Alt symbol is kept (it may type on some layouts: never in a text field)');
  assert.deepEqual(Keys.duplicates(), []);
  assert.deepEqual(JSON.parse(store.get('noise.keybinds.v1')), { palette: 'Mod+Shift+M', mute: '', 'unread-next': 'Mod+Alt+@' }, 'the repair is saved');
});

test('undo restores the complete reset including intentionally unbound keys, preserving newer edits', () => {
  const before = store.get('noise.keybinds.v1');
  const undo = Keys.resetAll();
  assert.equal(Keys.binding('mute'), 'Mod+Shift+M');
  assert.equal(undo(), true);
  assert.equal(store.get('noise.keybinds.v1'), before);
  assert.equal(Keys.binding('mute'), '');
  const stale = Keys.resetAll();
  Keys.setBinding('ptt', 'G');
  assert.equal(stale(), false);
  assert.equal(Keys.binding('ptt'), 'G');
});

test('registry: no two actions ever share a key', () => {
  Keys.resetAll();
  assert.deepEqual(Keys.duplicates(), [], 'the defaults are unique');
  assert.equal(Keys.setBinding('palette', 'Mod+Shift+M')?.kind, 'duplicate', 'setBinding refuses a taken key');
  assert.equal(Keys.binding('palette'), 'Mod+K');
  assert.equal(Keys.assign('palette', 'Mod+Shift+M'), null, 'assign takes it over');
  assert.deepEqual([Keys.binding('palette'), Keys.binding('mute')], ['Mod+Shift+M', '']);
  const c = Keys.resetBinding('mute');
  assert.equal(c?.kind, 'duplicate', 'reset asks when the default is taken');
  assert.equal(c.other, 'palette');
  assert.deepEqual([Keys.binding('palette'), Keys.binding('mute')], ['Mod+Shift+M', ''], 'and changes nothing');
  assert.equal(Keys.assign('mute', 'Mod+Shift+M'), null);
  assert.deepEqual([Keys.binding('palette'), Keys.binding('mute')], ['', 'Mod+Shift+M']);
  assert.equal(Keys.resetBinding('palette'), null, 'reset with the default free');
  assert.equal(Keys.binding('palette'), 'Mod+K');
  assert.equal(Keys.assign('palette', 'Mod+A')?.kind, 'editing', 'assign still refuses editing keys');
  assert.deepEqual(Keys.duplicates(), []);
  Keys.resetAll();
});
