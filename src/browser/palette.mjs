// Command palette (Ctrl K) and the shortcut sheet (?), UX work package 9.
//
// The palette is one box for every place and action: channels, voice rooms,
// direct messages, people and actions, matched fuzzily. Matches and
// suggestions are kept apart and every group says why it is there; every
// row shows its server, every action its shortcut (from shortcuts.mjs), and
// the footer names what Enter does for the selected row.
//
// Data comes from a host object (app.mjs), so this file holds no client
// state of its own besides recent channels (per profile, localStorage):
//   host.sources()        [{ id, server, here, places: [...], people: [...] }]
//                         one per server; the first release has one, this
//                         server. A later cross-server source adds its own
//                         places and people with its server name and opens
//                         them through its own `activate`.
//   host.actions()        actions available now (see Actions below)
//   host.itemActions(it)  actions for one place or person (→)
//   host.context()        { call: {id, name} | null, channelId, joinMode }
//   host.activate(it)     open a place or person (Enter)
//   host.profile()        the profile id recents are kept under, or null
//   host.desktop()        the Windows app's hotkey state, or null
//   host.openKeybinds()   Settings › Keybinds
//
// Place: { type: 'text' | 'voice' | 'dm', id, name, section, private,
//          unread: { bold, mentions, muted }, room: { here, count, live: [names] } }
// Person: { type: 'person', id, name, online, avatar: () => Element }
// Action: { type: 'action', id, label, icon, keys?: shortcut id, slash?: '/x',
//           meta?: where to find it, enter?: 'what Enter does',
//           disabled?: 'why not now' (shown, Enter does nothing),
//           keywords?: '', suggest?: true, run() }
import { icon } from './icons.mjs';
import * as Keys from './shortcuts.mjs';
import { isMacApp, isMacBrowser } from './mac-settings.mjs';
import { el, kbd, hintTitle } from './dom.mjs';

// ------------------------------------------------------------ matching
const WORD_EDGE = /[\s\-_./#@:·,()'’]/;
const MARK = /\p{M}/gu;
// Text folded for matching: lower case with accents dropped (each character
// lower-cased, NFD, combining marks removed), and for every folded
// character the original range it came from, so a highlight lands on the
// original text even when folding changes lengths (İ, é written as e + ◌́).
export function fold(text) {
  const chars = [], spans = [];
  let at = 0;
  for (const ch of String(text ?? '')) {
    const folded = ch.toLowerCase().normalize('NFD').replace(MARK, '');
    // A combining mark of its own (e + U+0301) belongs to the letter before.
    if (!folded && spans.length) spans.at(-1)[1] = at + ch.length;
    for (const c of folded) { chars.push(c); spans.push([at, at + ch.length]); }
    at += ch.length;
  }
  return { chars, spans };
}
const MATCH = 16, EDGE = 10, START = 12, RUN = 8, GAP_OPEN = 3, GAP_STEP = 1;
// Fuzzy match of `query` in `text`: { score, marks: [[start, end]…] } over
// the original text, or null. The query's letters (spaces ignored) must
// appear in order; of all the ways they can, the best scoring one is
// found (dynamic programming over query × text positions, as fzf does):
// every letter scores, more at the start of the text or of a word, more
// again when it follows the previous one; gaps cost. A contiguous
// occurrence of the whole query scores a further 500, at the start 300
// more, at a word start 150; shorter texts win ties. That bonus is part of
// choosing the path: every contiguous occurrence is a candidate path next
// to the best scattered one, each scored by the same function, and the
// highlight is the path that won (so "ab" in "aab" marks the final "ab").
export function fuzzy(query, text) {
  const q = fold(query).chars.filter((c) => !/\s/u.test(c));
  if (!q.length) return { score: 0, marks: [] };
  const { chars: t, spans } = fold(text);
  const n = q.length, m = t.length;
  if (!m || n > m) return null;
  const bonus = t.map((c, j) => (j === 0 ? START : WORD_EDGE.test(t[j - 1]) ? EDGE : 0));
  let prev = null;
  const back = [];
  for (let i = 0; i < n; i++) {
    const cur = new Array(m).fill(-Infinity), from = new Array(m).fill(-1);
    // Best earlier end for a gapped step: max over k <= j - 2 of prev[k] + k·GAP_STEP.
    let gap = -Infinity, gapAt = -1;
    for (let j = 0; j < m; j++) {
      if (i > 0 && j >= 2 && prev[j - 2] + (j - 2) * GAP_STEP > gap) { gap = prev[j - 2] + (j - 2) * GAP_STEP; gapAt = j - 2; }
      if (t[j] !== q[i]) continue;
      if (i === 0) { cur[j] = MATCH + bonus[j] * 2 - Math.min(j, 20) * 0.25; continue; }
      let best = -Infinity, at = -1;
      if (j > 0 && prev[j - 1] > -Infinity) { best = prev[j - 1] + RUN; at = j - 1; }
      const gapped = gap - GAP_OPEN - (j - 2) * GAP_STEP;
      if (gapAt >= 0 && gapped > best) { best = gapped; at = gapAt; }
      if (at < 0) continue;
      cur[j] = best + MATCH + bonus[j];
      from[j] = at;
    }
    back.push(from);
    prev = cur;
  }
  let end = -1;
  for (let j = 0; j < m; j++) if (prev[j] > -Infinity && (end < 0 || prev[j] > prev[end])) end = j;
  if (end < 0) return null;
  const scattered = [];
  for (let i = n - 1, j = end; i >= 0; j = back[i][j], i--) scattered.unshift(j);
  // The same score the DP gives a path, plus the occurrence bonus when the
  // path is a contiguous occurrence starting at `at`.
  const pathScore = (hits) => hits.reduce((sum, j, i) => {
    if (i === 0) return MATCH + bonus[j] * 2 - Math.min(j, 20) * 0.25;
    const gap = j - hits[i - 1] - 1;
    return sum + (gap ? -GAP_OPEN - (gap - 1) * GAP_STEP : RUN) + MATCH + bonus[j];
  }, 0);
  const occurrence = (at) => 500 + (at === 0 ? 300 : bonus[at] ? 150 : 0);
  const whole = fold(query).chars;
  while (whole.length && /\s/u.test(whole[0])) whole.shift();
  while (whole.length && /\s/u.test(whole.at(-1))) whole.pop();
  let best = { hits: scattered, score: pathScore(scattered) };
  if (!whole.some((c) => /\s/u.test(c)) && scattered.every((j, i) => i === 0 || j === scattered[i - 1] + 1)) best.score += occurrence(scattered[0]);
  for (let at = 0; at + whole.length <= m; at++) {
    if (!whole.every((c, k) => t[at + k] === c)) continue;
    const hits = whole.map((c, k) => (/\s/u.test(c) ? -1 : at + k)).filter((j) => j >= 0);
    const score = pathScore(hits) + occurrence(at);
    if (score > best.score) best = { hits, score };
  }
  const score = best.score - m * 0.5;
  const marks = [];
  for (const j of best.hits) {
    const [a, b] = spans[j];
    const last = marks.at(-1);
    if (last && a <= last[1]) last[1] = Math.max(last[1], b);
    else marks.push([a, b]);
  }
  return { score, marks };
}

// Keep the display name and its exact span together. A room named "Leave"
// can still be found by the verb in "Leave Leave". Preserve label offsets
// so the scorer's highlights also fit the displayed text.
export function actionLabel(before, name, after = '') {
  return { label: before + name + after, commandText: before + ' '.repeat(name.length) + after };
}
const words = (text) => fold(text).chars.join('').split(/\s+/u).filter(Boolean);
// Rank items for a query: [{ item, marks, score, order }], best first.
// Names and labels are matched first (an action by its command words,
// commandText); an action whose label does not match can still match its
// keywords (aliases such as "mic" for mute: every word of the query starts
// one of them), but always below every label match. Ties: the room you are
// in, recent places, unread and mentioned ones, places before people
// before actions.
export function rank(items, q, recent = []) {
  const out = [];
  const whole = fold(q).chars.join('').trim();
  const asked = words(q);
  items.forEach((item, order) => {
    const text = item.type === 'action' ? (item.commandText ?? item.label) : item.name;
    let match = fuzzy(q, text);
    if (!match && item.keywords && asked.length) {
      const aliases = words(item.keywords);
      if (asked.every((w) => aliases.some((a) => a.startsWith(w)))) match = { score: (fuzzy(q, item.keywords)?.score ?? 0) - 2000, marks: [] };
    }
    // A command's slash hint ("/stats", "/watch") finds it too, typed with
    // its slash, below every label match.
    if (!match && item.slash && whole.startsWith('/')) {
      const bySlash = fuzzy(q, item.slash);
      if (bySlash) match = { score: bySlash.score - 1000, marks: [] };
    }
    if (!match) return;
    let score = match.score;
    if (whole && fold(text).chars.join('') === whole) score += 300;
    if (item.room?.here) score += 40;
    const r = recent.indexOf(item.id);
    if (r >= 0 && item.type !== 'action' && item.type !== 'person') score += 30 - r * 3;
    if (item.unread?.mentions) score += 10;
    else if (item.unread?.bold) score += 5;
    if (item.type === 'action') score -= 20;
    if (item.type === 'person') score -= 5;
    if (item.disabled) score -= 1;
    out.push({ item, marks: match.marks, score, order });
  });
  return out.sort((a, b) => b.score - a.score || a.order - b.order);
}

// One identity per row across refreshes (type, id and source).
const itemKey = (item) => item ? item.type + ':' + item.id + ':' + (item.source ?? '') : '';

// Where focus goes back when a palette or sheet closes. Taken first, before
// opening the dialog closes anything: a modal dialog closes open popovers,
// so focus inside a popover menu goes back to the control that opened it
// (the app keeps it as the popover's `anchor`; otherwise a popovertarget
// or aria-controls control). A small rule on purpose: a general focus
// manager (work package 5) can take this over.
export function returnTarget() {
  let target = document.activeElement;
  if (!target || target === document.body) return null;
  // A popover inside a popover: walk out to the first opener outside them.
  for (let depth = 0; depth < 4; depth++) {
    const pop = target.closest?.('[popover]');
    if (!pop) return target;
    // The page's surface manager (app.mjs, work package 5) knows the
    // control each popover was opened from, as drawn now: it wins.
    const managed = globalThis.window?.NoiseShell?.surfaceOpener?.(pop);
    const opener = (managed instanceof Element && managed) || (pop.anchor instanceof Element && pop.anchor) || openers.get(pop)
      || (pop.id ? document.querySelector('[popovertarget="' + CSS.escape(pop.id) + '"], [aria-controls="' + CSS.escape(pop.id) + '"]') : null);
    if (!opener || opener === target || pop.contains(opener)) return target;
    target = opener;
  }
  return target;
}
// Any popover's opener: whatever had focus when it opened (the button that
// was clicked or pressed). `beforetoggle` does not bubble, so it is caught
// on the way down.
const openers = new WeakMap();
globalThis.document?.addEventListener('beforetoggle', (e) => {
  const pop = e.target;
  if (e.newState !== 'open' || !(pop instanceof Element) || !pop.hasAttribute('popover')) return;
  const active = document.activeElement;
  if (active && active !== document.body && !pop.contains(active)) openers.set(pop, active);
}, true);
// Focus `back` if it can take it; failing that (a hover toolbar's button
// that is not shown), the nearest focusable thing around it (the message
// row).
export function focusBack(back) {
  if (!back?.isConnected || back.closest('[inert], [hidden]')) return;
  back.focus({ preventScroll: true });
  if (document.activeElement !== back) back.parentElement?.closest('[tabindex]')?.focus({ preventScroll: true });
}

// Text with matched ranges in <mark>, as nodes.
function highlighted(text, marks = []) {
  const out = [];
  let at = 0;
  for (const [s, e] of marks) {
    if (s > at) out.push(document.createTextNode(text.slice(at, s)));
    const m = document.createElement('mark');
    m.textContent = text.slice(s, e);
    out.push(m);
    at = e;
  }
  if (at < text.length) out.push(document.createTextNode(text.slice(at)));
  return out;
}

const lowerFirst = (s) => s.charAt(0).toLowerCase() + s.slice(1);

// ------------------------------------------------------------ recents
const RECENT_PREFIX = 'noise.palette.recent.v1:';
const RECENT_MAX = 8;
function readRecent(profile) {
  if (!profile) return [];
  try {
    const list = JSON.parse(localStorage.getItem(RECENT_PREFIX + profile) || '[]');
    return Array.isArray(list) ? list.filter(Number.isSafeInteger).slice(0, RECENT_MAX) : [];
  } catch { return []; }
}
function writeRecent(profile, list) {
  if (!profile) return;
  try { localStorage.setItem(RECENT_PREFIX + profile, JSON.stringify(list.slice(0, RECENT_MAX))); } catch {}
}

// ------------------------------------------------------------ the palette
const LIMIT = { channels: 8, people: 5, actions: 6, recent: 5, unread: 5 };

export class Palette {
  constructor(host) {
    this.host = host;
    this.scope = null;
    this.options = [];
    this.at = -1;
    this.returnTo = null;
    const d = this.dialog = el('dialog', 'palette');
    d.id = 'palette';
    d.setAttribute('aria-label', 'Command palette');
    const top = el('div', 'pal-in');
    // In a row's actions the chip names the row and is the Back control
    // (touch has no ←): it returns to the same results, query, selection
    // and scroll. Keyboards use ← or Backspace, so it is not a Tab stop.
    const scope = this.scopeChip = el('button', 'pal-scope');
    scope.type = 'button';
    scope.id = 'palette-scope';
    scope.tabIndex = -1;
    scope.hidden = true;
    scope.onclick = () => { if (this.scope) { this.leaveScope(); this.input.focus({ preventScroll: true }); } };
    const input = this.input = el('input');
    Object.assign(input, { id: 'palette-input', type: 'text', autocomplete: 'off', spellcheck: false, placeholder: 'Search channels, people and actions' });
    input.setAttribute('role', 'combobox');
    // Expanded only while the palette is open (render sets it): a closed
    // palette's box is no expanded trigger (one trigger expanded at most).
    input.setAttribute('aria-expanded', 'false');
    input.setAttribute('aria-controls', 'palette-list');
    input.setAttribute('aria-autocomplete', 'list');
    input.setAttribute('aria-haspopup', 'listbox');
    input.setAttribute('aria-label', 'Search or jump to');
    input.setAttribute('aria-describedby', 'palette-enter');
    // The palette's Tab cycle is the box and Close: Shift Tab from the box,
    // or Tab when there is nothing to complete (always on a phone), goes to
    // Close, and Tab or Shift Tab there comes back.
    const close = this.closeButton = el('button', 'pal-close icon-button');
    close.append(kbd('Esc'), icon('x', 0, 'xs'));
    close.setAttribute('aria-keyshortcuts', 'Escape');
    close.type = 'button';
    close.setAttribute('aria-label', 'Close the palette');
    close.onclick = () => this.close();
    close.addEventListener('keydown', (e) => {
      if (e.key !== 'Tab') return;
      e.preventDefault();
      this.input.focus();
    });
    top.append(icon('search', 0, 'l'), scope, input, close);
    const list = this.list = el('div', 'pal-list');
    list.id = 'palette-list';
    list.setAttribute('role', 'listbox');
    list.setAttribute('aria-label', 'Results');
    const empty = this.empty = el('p', 'pal-empty');
    empty.id = 'palette-empty';
    empty.hidden = true;
    const foot = this.foot = el('div', 'pal-f');
    foot.id = 'palette-foot';
    // What changed, said politely and once things settle: the number of
    // results or that nothing matches, and what Enter will do.
    const live = this.live = el('p', 'sr-only');
    live.id = 'palette-status';
    live.setAttribute('role', 'status');
    live.setAttribute('aria-live', 'polite');
    d.append(top, list, empty, foot, live);
    document.body.append(d);

    input.addEventListener('input', () => { this.at = 0; this.render(); });
    // Ctrl K (the palette's own key) inside the palette selects the query,
    // ready to type over. It asks the one in-app key rule (within this
    // dialog): never for an input method's keys, AltGr typing a character,
    // or arrows (the box is a combobox and owns them; Alt ↓ bound to the
    // palette stays the box's). Only a binding with Ctrl, Cmd or Alt: a key
    // that types (a binding of plain G) types here.
    input.addEventListener('keydown', (e) => {
      const combo = Keys.comboFromEvent(e);
      if (!Keys.inAppKey(e, { within: d }) || !Keys.hasModifier(combo) || combo !== Keys.binding('palette')) return;
      e.preventDefault();
      e.stopPropagation();
      input.select();
    }, true);
    input.addEventListener('keydown', (e) => this.key(e));
    // Esc during an input method's composition ends the composition, and
    // Chromium then fires the dialog's cancel: that one cancel belonged to
    // the IME (the composing Esc keydown marks it; nothing else does).
    d.addEventListener('cancel', (e) => { e.preventDefault(); if (!Keys.takeImeCancel()) this.close(); });
    d.addEventListener('close', () => { if (!d.open) { this.input.setAttribute('aria-expanded', 'false'); this.restore(); } });
    // A click on the backdrop (outside the box) closes it.
    d.addEventListener('mousedown', (e) => { if (e.target === d) this.close(); });
    // A screen reader's cursor on an option (VoiceOver and TalkBack move
    // focus there; options are focusable, tabindex -1) makes it the active
    // result: the footer's Enter and Actions follow it. One active result:
    // while an option has focus, hovering another only shows the hover
    // style; the focused option stays the one Enter, → and Actions act on.
    // A pointer press keeps focus where it is.
    list.addEventListener('focusin', (e) => {
      const row = e.target.closest?.('[role=option]');
      if (row && Number(row.dataset.at) !== this.at) this.select(Number(row.dataset.at), false);
    });
    list.addEventListener('mousedown', (e) => { if (e.target.closest?.('[role=option]')) e.preventDefault(); });
    // A focused option takes the query's keys: ↑ ↓ PageUp PageDown Home End
    // move (focus follows), → opens a row's actions and ← or Backspace goes
    // back (focus to the query), Enter or Space opens, Esc closes, and Tab
    // goes on in the palette's cycle (Tab to Actions when available, Shift Tab to the query).
    list.addEventListener('keydown', (e) => {
      const row = e.target.closest?.('[role=option]');
      if (!row || Keys.composing(e) || e.ctrlKey || e.altKey || e.metaKey) return;
      const item = this.options[this.at]?.item;
      const move = (to) => { e.preventDefault(); this.select(to); this.options[this.at]?.row.focus(); };
      switch (e.key) {
        case 'Enter': case ' ': e.preventDefault(); this.activate(item); return;
        case 'ArrowDown': case 'ArrowUp': move(this.at + (e.key === 'ArrowDown' ? 1 : -1)); return;
        case 'PageDown': case 'PageUp': move(Math.max(0, Math.min(this.options.length - 1, this.at + (e.key === 'PageDown' ? 5 : -5)))); return;
        case 'Home': move(0); return;
        case 'End': move(this.options.length - 1); return;
        case 'ArrowRight':
          if (this.scope || !item || item.type === 'action' || !this.host.itemActions(item).length) return;
          e.preventDefault();
          this.enterScope(item);
          this.input.focus({ preventScroll: true });
          return;
        case 'ArrowLeft': case 'Backspace':
          if (!this.scope) return;
          e.preventDefault();
          this.leaveScope();
          this.input.focus({ preventScroll: true });
          return;
        case 'Escape': e.preventDefault(); e.stopPropagation(); this.close(); return;
        case 'Tab': e.preventDefault(); (e.shiftKey ? this.input : this.footButton() || this.closeButton).focus(); return;
        default:
      }
    });
    // The footer's Actions and Back buttons come after the results (DOM and
    // screen reader order, in every layout): Tab from a focused option
    // reaches them; from them Tab goes on to the query (the cycle's start)
    // and Shift Tab back to Close, the Tab stop before the results.
    foot.addEventListener('keydown', (e) => {
      if (e.key !== 'Tab' || !e.target.closest?.('button')) return;
      e.preventDefault();
      (e.shiftKey ? this.closeButton : this.input).focus();
    });
    list.addEventListener('mousemove', (e) => {
      const row = e.target.closest?.('[role=option]');
      if (document.activeElement?.matches?.('#palette [role=option]')) return;
      if (row && Number(row.dataset.at) !== this.at) this.select(Number(row.dataset.at), false);
    });
    list.addEventListener('click', (e) => {
      const row = e.target.closest?.('[role=option]');
      if (!row) return;
      const item = this.options[Number(row.dataset.at)]?.item;
      // A row's chevron (pointer only): its actions, like →.
      if (e.target.closest('.pal-acts')) { if (item) { this.enterScope(item); this.input.focus({ preventScroll: true }); } return; }
      this.activate(item);
    });
    window.addEventListener('noise:keybinds', () => this.refresh());
  }

  get isOpen() { return this.dialog.open; }

  open() {
    if (this.dialog.open) { this.input.select(); return; }
    this.returnTo = returnTarget();
    this.spoken = '';
    this.scope = null;
    this.short = false;
    this.input.value = '';
    this.at = 0;
    this.render();
    this.dialog.showModal();
    this.input.focus();
    this.fit();
    globalThis.visualViewport?.addEventListener('resize', this.fit);
    globalThis.visualViewport?.addEventListener('scroll', this.fit);
    window.addEventListener('resize', this.fit);
  }

  // The card fits the visual viewport (a phone's on-screen keyboard, a
  // pinch zoom): it is placed in that rectangle, as wide as fits (the
  // whole width on a phone, as drawn), 110 px down when there is room.
  // Short: the card moves up (never above 8 px), the query row and Esc
  // stay, the results keep about two rows and scroll. The footer gives way
  // in two steps: its hint labels go (`is-compact`; the Actions and Back
  // buttons stay as their keys), then the footer itself (`is-short`): its
  // Actions or Back button is then drawn in the query row, by CSS only, so
  // it stays where it is in the DOM and for screen readers (after the
  // results) and keeps focus. Narrow (a pinch zoom, a long footer):
  // `crowd()` drops labels before anything overlaps or overflows. Each call
  // starts again from the same state, so one pass is final: a burst of
  // resizes places the card the same way every time.
  fit = () => {
    const d = this.dialog;
    if (!d.open) return;
    const vv = globalThis.visualViewport;
    const W = vv?.width ?? innerWidth, H = vv?.height ?? innerHeight, X = vv?.offsetLeft ?? 0, Y = vv?.offsetTop ?? 0;
    const css = getComputedStyle(document.documentElement);
    const px = (name, fallback) => parseFloat(css.getPropertyValue(name)) || fallback;
    const phone = document.body.dataset.layout === 'phone';
    const width = Math.min(px('--palette-w', 660), W - (phone ? 0 : px('--sp-8', 16)));
    d.style.width = width + 'px';
    // The footer's heights, full and compact, as crowd() leaves it at this
    // width.
    d.classList.remove('is-short', 'is-compact');
    this.short = false;
    this.crowd();
    const full = this.foot.offsetHeight;
    d.classList.add('is-compact');
    const compact = this.foot.offsetHeight;
    d.classList.remove('is-compact');
    const head = d.querySelector('.pal-in')?.offsetHeight || 54;
    const rows = 2 * (phone ? px('--tap', 44) : px('--palette-row-h', 38)) + px('--sp-6', 12);
    const top0 = px('--palette-top', 110), gap = px('--sp-10', 40), edge = 8;
    const place = (foot) => {
      const need = head + rows + foot + 2;
      const top = H - top0 - gap >= need ? top0 : Math.max(edge, Math.min(top0, H - need - edge));
      const maxH = H - top - (top === top0 ? gap : edge);
      return { top, maxH, ok: maxH >= need };
    };
    let level = 0, at = place(full);
    if (!at.ok) { level = 1; at = place(compact); }
    if (!at.ok) { level = 2; at = place(0); }
    this.short = level === 2;
    if (level) {
      d.classList.add(level === 1 ? 'is-compact' : 'is-short');
      this.crowd();
    }
    Object.assign(d.style, { margin: '0', inset: 'auto', top: Y + at.top + 'px', left: X + (W - width) / 2 + 'px', maxHeight: at.maxH + 'px' });
    this.fitLive();
  };

  // Narrow (a 2x pinch on a phone, or a long footer at 390): labels go
  // before controls or hints overlap, spill or leave the card.
  crowd() {
    const d = this.dialog;
    const card = d.getBoundingClientRect();
    const inside = (box) => {
      const r = box.getBoundingClientRect(), s = getComputedStyle(box);
      const lo = r.left + parseFloat(s.paddingLeft) - 0.5, hi = r.right - parseFloat(s.paddingRight) + 0.5;
      // In the order they are drawn (the footer draws its buttons after the
      // Enter hint, though they come first for screen readers).
      const kids = [...box.children].filter((k) => k.getClientRects().length && !k.matches('.sr-only'))
        .map((k) => [k, k.getBoundingClientRect()]).sort(([, a], [, b]) => (a.top < b.bottom - 1 && b.top < a.bottom - 1 ? a.left - b.left : a.top - b.top));
      let prev = null;
      for (const [k, b] of kids) {
        if (b.left < lo || b.right > hi || b.right > card.right) return false;
        // Overlapping the one before it on the same line (a wrapped footer
        // starts a new line).
        if (prev && b.top < prev.bottom - 1 && b.bottom > prev.top + 1 && b.left + 0.5 < prev.right) return false;
        // Text running out of its box (an ellipsis is a cut, not a spill;
        // a button's own box counts its hit area, so only its text counts).
        const parts = [...(k.matches('button, input') ? [] : [k]), ...k.querySelectorAll('span')];
        if (parts.some((x) => x.scrollWidth > x.clientWidth + 1 && getComputedStyle(x).overflowX === 'visible')) return false;
        prev = b;
      }
      return true;
    };
    // The query row and the footer step down apart, each only as far as it
    // must: the query row loses its search icon and narrows the query and
    // the scope chip, then the chip keeps only its arrow; the footer drops
    // the ↑ ↓ label, then the > label, then every label (its buttons keep
    // their names), then the ↑ ↓ and > hints.
    const steps = (box, levels) => {
      for (const level of ['', ...levels]) {
        if (level) d.classList.add(level);
        if (inside(box)) return;
      }
    };
    d.classList.remove('top-narrow', 'top-tight', 'foot-1', 'foot-2', 'foot-3', 'foot-4');
    steps(d.querySelector('.pal-in'), ['top-narrow', 'top-tight']);
    if (!this.short) steps(this.foot, ['foot-1', 'foot-2', 'foot-3', 'foot-4']);
  }

  // A voice row with several streamers: when their names would be cut,
  // the row shows the first name and "+N live" instead (the room's name
  // keeps its minimum width; the badges and the chevron stay inside).
  fitLive() {
    for (const row of this.list.querySelectorAll('.pr[data-live-count]')) {
      row.classList.remove('is-collapsed');
      const names = [...row.querySelectorAll('.pal-who-name')];
      const cut = names.some((n) => n.scrollWidth > n.clientWidth + 1) || row.scrollWidth > row.clientWidth + 1;
      if (cut) row.classList.add('is-collapsed');
    }
  }

  close(restore = true) {
    if (!this.dialog.open) return;
    this.keepFocus = !restore;
    globalThis.visualViewport?.removeEventListener('resize', this.fit);
    globalThis.visualViewport?.removeEventListener('scroll', this.fit);
    window.removeEventListener('resize', this.fit);
    this.dialog.close();
    this.input.setAttribute('aria-expanded', 'false');
    // The close event is queued; restore now so a destination that moves
    // focus on (the composer, the join prompt) is not overruled afterwards.
    this.restore();
  }

  // Focus goes back where it was (Esc, a click outside), unless the chosen
  // row moved it on. Runs once per opening.
  restore() {
    if (!this.returnTo && !this.keepFocus) { this.scope = null; return; }
    const back = this.returnTo;
    this.returnTo = null;
    this.scope = null;
    if (this.keepFocus) { this.keepFocus = false; return; }
    focusBack(back);
  }

  // Live data changed (unread counts, a call, a rebound key): the same row
  // stays selected, so what Enter does does not change under you.
  refresh() { if (this.dialog.open) this.render({ keep: true }); }

  // A channel was opened: it goes to the front of this profile's recents.
  visit(id) {
    const profile = this.host.profile();
    if (!profile || id == null) return;
    writeRecent(profile, [id, ...readRecent(profile).filter((x) => x !== id)]);
  }

  // ---------------------------------------------------------- results
  // Groups of rows: [{ label, kind, items: [{ item, marks }] }].
  compose(raw) {
    const host = this.host;
    const ctx = host.context();
    const sources = host.sources();
    const places = [], people = [];
    for (const s of sources) {
      for (const p of s.places) places.push({ ...p, server: s.server, source: s.id });
      for (const p of s.people) people.push({ ...p, server: s.server, source: s.id });
    }
    // Names that occur more than once (across kinds and servers) carry
    // their section too, so two "lounge" rows never look the same.
    const seen = new Map();
    for (const p of places) seen.set(p.name.toLowerCase(), (seen.get(p.name.toLowerCase()) || 0) + 1);
    for (const p of places) p.duplicate = seen.get(p.name.toLowerCase()) > 1;
    const actions = host.actions();
    const q = raw.trim();
    if (this.scope) {
      const actions = host.itemActions(this.scope);
      const items = q ? rank(actions, q) : actions.map((item) => ({ item, marks: [] }));
      return [{ label: 'Actions for ' + this.scopeName(this.scope), kind: 'scoped', items: items.map(({ item, marks }) => ({ item, marks })) }];
    }
    if (q.startsWith('>')) {
      const aq = q.slice(1).trim();
      return [{ label: aq ? 'Actions' : 'All actions', kind: 'actions', items: this.rank(actions, aq).map(({ item, marks }) => ({ item, marks })) }];
    }
    const recent = readRecent(host.profile());
    const callName = ctx.call?.name;
    const suggested = actions.filter((a) => a.suggest);
    const suggestLabel = callName ? 'Suggested · you are in ' + callName : 'Suggested';
    if (!q) {
      const groups = [];
      const unread = places.filter((p) => p.id !== ctx.channelId && (p.unread?.mentions || (p.unread?.bold && !p.unread?.muted)))
        .sort((a, b) => (b.unread.mentions || 0) - (a.unread.mentions || 0)).slice(0, LIMIT.unread);
      if (unread.length) groups.push({ label: 'Unread', kind: 'unread', items: unread.map((item) => ({ item })) });
      const shown = new Set(unread.map((p) => p.type + p.id));
      const byId = new Map(places.map((p) => [p.id, p]));
      const recents = recent.map((id) => byId.get(id)).filter((p) => p && p.id !== ctx.channelId && !shown.has(p.type + p.id)).slice(0, LIMIT.recent);
      if (recents.length) groups.push({ label: 'Recent channels', kind: 'recent', items: recents.map((item) => ({ item })) });
      if (suggested.length) groups.push({ label: suggestLabel, kind: 'suggested', items: suggested.map((item) => ({ item })) });
      if (!groups.length) {
        const first = places.filter((p) => p.id !== ctx.channelId).slice(0, LIMIT.recent);
        if (first.length) groups.push({ label: 'Channels on ' + (sources[0]?.server || 'this server'), kind: 'channels', items: first.map((item) => ({ item })) });
      }
      return groups;
    }
    const ranked = this.rank([...places, ...people, ...actions], q, recent);
    if (!ranked.length) return [];
    const [best, ...rest] = ranked;
    const groups = [{ label: 'Best match', kind: 'best', items: [best] }];
    const channels = rest.filter((r) => r.item.type !== 'person' && r.item.type !== 'action').slice(0, LIMIT.channels);
    const persons = rest.filter((r) => r.item.type === 'person').slice(0, LIMIT.people);
    if (channels.length) groups.push({ label: 'Channels', kind: 'channels', items: channels });
    if (persons.length) groups.push({ label: 'People', kind: 'people', items: persons });
    // Suggestions for the room you are in when it is the best match; they
    // are labelled, and the matching actions below never repeat them.
    // An action that opens the best match (Open the Lounge call when Lounge
    // is the best match) repeats Enter: it is left out (as the mockup).
    const repeats = (a) => a.opens != null && String(a.opens) === String(best.item.id) && best.item.type === 'voice';
    const suggest = best.item.type === 'voice' && best.item.room?.here ? suggested.filter((a) => !repeats(a)) : [];
    const taken = new Set(suggest.map((a) => a.id));
    const acts = rest.filter((r) => r.item.type === 'action' && !taken.has(r.item.id) && !repeats(r.item)).slice(0, LIMIT.actions);
    if (best.item.type === 'action') taken.add(best.item.id);
    if (acts.length) groups.push({ label: 'Actions', kind: 'actions', items: acts });
    const sugg = suggest.filter((a) => a.id !== best.item.id).map((item) => ({ item }));
    if (sugg.length) groups.push({ label: suggestLabel, kind: 'suggested', items: sugg });
    return groups;
  }

  rank(items, q, recent = []) { return rank(items, q, recent); }

  scopeName(item) {
    return item.type === 'text' ? '#' + item.name : item.name;
  }

  // What Enter does for a row, in words.
  enterText(item) {
    if (!item) return 'nothing to open';
    if (item.disabled) return 'nothing now · ' + item.disabled;
    const ctx = this.host.context();
    switch (item.type) {
      case 'text': return 'open #' + item.name;
      case 'dm': return 'open your messages with ' + item.name;
      case 'person': return 'message ' + item.name;
      case 'voice': {
        if (item.room?.here) return 'open ' + item.name + ' call';
        if (ctx.call) return 'switch to ' + item.name;
        const saved = ctx.savedJoinChoice ? ctx.savedJoinChoice(item.id) : (ctx.joinChoice?.(item.id) ?? ctx.joinMode);
        if (!saved) return 'choose how to join ' + item.name;
        return saved === 'listen' ? 'join ' + item.name + ' listening only' : 'join ' + item.name + ' with mic';
      }
      case 'action': return item.enter || lowerFirst(item.label);
      default: return 'open';
    }
  }

  // ---------------------------------------------------------- drawing
  // `keep`: an item, or true for the selected one, to keep selected when
  // it is still listed; otherwise the selection goes to the best match.
  render({ keep = null } = {}) {
    const kept = keep === true ? this.options[this.at]?.item : keep;
    // A focused option (a screen reader's cursor) is found again by
    // identity after the redraw, or focus goes to the query.
    const focusedRow = this.list.contains(document.activeElement) ? document.activeElement.closest('[role=option]') : null;
    const focusedItem = focusedRow ? this.options[Number(focusedRow.dataset.at)]?.item : null;
    const q = this.input.value;
    const groups = this.compose(q);
    const list = this.list;
    const rows = [];
    this.options = [];
    let n = 0;
    groups.forEach((g, gi) => {
      if (!g.items.length) return;
      const group = el('div', 'pal-g');
      group.setAttribute('role', 'group');
      group.setAttribute('aria-label', g.label);
      group.dataset.kind = g.kind;
      const head = el('h5', '', g.label);
      head.setAttribute('aria-hidden', 'true');
      head.id = 'palette-g' + gi;
      group.append(head);
      for (const { item, marks } of g.items) {
        const at = n++;
        const row = this.row(item, marks, at);
        this.options.push({ item, row, kind: g.kind });
        group.append(row);
      }
      rows.push(group);
    });
    list.replaceChildren(...rows);
    this.empty.hidden = this.options.length > 0;
    this.empty.textContent = this.options.length ? '' : this.scope ? 'No actions match.' : q.trim().startsWith('>') ? 'No actions match.' : q.trim() ? 'Nothing matches “' + q.trim() + '” on this server.' : 'Nothing here yet.';
    list.hidden = !this.options.length;
    this.input.setAttribute('aria-expanded', String(!list.hidden));
    this.scopeChip.hidden = !this.scope;
    // A long name is cut short with an ellipsis (CSS); the whole name is in
    // the chip's title and the box's accessible name.
    if (this.scope) {
      const name = el('span', 'pal-scope-name', this.scopeName(this.scope));
      this.scopeChip.replaceChildren(icon('left', 0, 'xs'), name);
      this.scopeChip.title = 'Back to results (' + this.scopeName(this.scope) + ')';
      this.scopeChip.setAttribute('aria-label', 'Back to results from the actions for ' + this.scopeName(this.scope));
    }
    this.input.placeholder = this.scope ? 'Actions for ' + this.scopeName(this.scope) : 'Search channels, people and actions';
    this.input.setAttribute('aria-label', this.scope ? 'Search actions for ' + this.scopeName(this.scope) : 'Search or jump to');
    let at = Math.min(Math.max(this.at, 0), this.options.length - 1);
    if (kept) {
      const again = this.options.findIndex((o) => itemKey(o.item) === itemKey(kept));
      at = again >= 0 ? again : 0;
    }
    this.at = -1;
    this.select(at, !kept);
    if (focusedRow) {
      const again = focusedItem && this.options.find((o) => itemKey(o.item) === itemKey(focusedItem));
      (again?.row || this.input).focus({ preventScroll: true });
    }
    this.fit();
  }

  // Said in the live region, debounced: results, or why there are none,
  // and what Enter does.
  announce() {
    clearTimeout(this.speaking);
    this.speaking = setTimeout(() => {
      if (!this.dialog.open) return;
      const n = this.options.length;
      const item = this.options[this.at]?.item;
      const text = n
        ? (n === 1 ? '1 result. ' : n + ' results. ') + 'Enter: ' + this.enterText(item) + '.'
        : this.empty.textContent;
      if (text === this.spoken) return;
      this.spoken = text;
      this.live.textContent = text;
    }, 450);
  }

  row(item, marks, at) {
    const row = el('div', 'pr');
    row.id = 'palette-opt-' + at;
    row.dataset.at = String(at);
    row.dataset.type = item.type;
    row.dataset.id = String(item.id);
    row.setAttribute('role', 'option');
    row.setAttribute('aria-selected', 'false');
    row.tabIndex = -1;
    if (item.disabled) {
      row.setAttribute('aria-disabled', 'true');
      row.classList.add('is-disabled');
    }
    if (item.type === 'person') {
      const av = el('span', 'pal-av');
      const pic = item.avatar?.();
      if (pic) av.append(pic);
      row.append(av);
    } else {
      const name = item.type === 'action' ? item.icon || 'zap'
        : item.type === 'voice' ? 'vol' : item.type === 'dm' ? 'at' : item.private ? 'lock' : 'hash';
      row.append(icon(name, 0, 's'));
    }
    const text = item.type === 'action' ? item.label : item.name;
    const name = el('span', 'pal-name');
    name.append(...highlighted(text, marks));
    if (item.unread?.bold || item.unread?.mentions) row.classList.add('is-unread');
    row.append(name);
    const meta = el('span', 'r');
    // An unavailable action keeps the mockup's hint (its key or /command);
    // why it is unavailable is read with the row and shown in the footer
    // when it is selected ("nothing now · why").
    if (item.type === 'action' && item.disabled) row.append(el('span', 'pal-why sr-only', item.disabled));
    if (item.type === 'action') {
      const keys = item.keys ? Keys.label(item.keys) : '';
      if (keys) {
        const k = kbd(keys);
        k.dataset.shortcutId = item.keys;
        meta.append(k);
      } else if (item.slash) meta.append(el('span', 'mono', item.slash));
      else if (item.meta) meta.append(el('span', 'pal-meta', item.meta));
    } else {
      const bits = [item.server];
      if (item.duplicate && item.section) bits.push(item.section);
      if (item.type === 'voice') {
        bits.push(item.room?.here ? 'you’re here' : item.room?.count ? item.room.count + ' in voice' : 'empty');
      } else if (item.type === 'person') {
        bits.push(item.online ? 'online' : 'offline');
      } else {
        if (item.type === 'dm') bits.push('direct message');
        if (item.unread?.mentions) bits.push(item.unread.mentions === 1 ? '1 mention' : item.unread.mentions + ' mentions');
        else if (item.unread?.bold) bits.push('unread');
        if (item.unread?.muted) bits.push('muted');
      }
      // The details are cut first (an ellipsis), then the streamers' names;
      // the room's name keeps its minimum width and a LIVE badge is never
      // cut. Several streamers collapse to the first and "+N live" when
      // their names would be cut (fitLive).
      meta.append(el('span', 'pal-meta', bits.filter(Boolean).join(' · ')));
      const live = item.room?.live || [];
      for (const who of live) {
        const w = el('span', 'pal-who');
        const name = el('span', 'pal-who-name', ' · ' + who + ' ');
        name.title = who;
        w.append(name, el('span', 'pal-live', 'LIVE'));
        meta.append(w);
      }
      if (live.length > 1) {
        row.dataset.liveCount = String(live.length);
        meta.append(el('span', 'pal-plus', ' +' + (live.length - 1) + ' live'));
      }
    }
    row.append(meta);
    // Touch has no →: rows with actions show a 44 px chevron (touch screens
    // and phones) for the pointer. It is hidden from screen readers and is
    // not a control of its own, so the listbox holds only groups and
    // options: the accessible way to a row's actions is the footer's
    // "Actions for <selected row>" button (drawFoot), outside the listbox.
    if (!this.scope && item.type !== 'action' && this.host.itemActions(item).length) {
      const acts = el('span', 'pal-acts');
      acts.setAttribute('aria-hidden', 'true');
      acts.append(icon('right', 0, 's'));
      row.append(acts);
    }
    return row;
  }

  select(at, scroll = true) {
    const before = this.options[this.at]?.row;
    before?.setAttribute('aria-selected', 'false');
    before?.classList.remove('on');
    this.at = this.options.length ? (at + this.options.length) % this.options.length : -1;
    const now = this.options[this.at];
    if (now) {
      now.row.setAttribute('aria-selected', 'true');
      now.row.classList.add('on');
      this.input.setAttribute('aria-activedescendant', now.row.id);
      if (scroll) now.row.scrollIntoView({ block: 'nearest' });
    } else this.input.removeAttribute('aria-activedescendant');
    this.drawFoot(now?.item);
    this.announce();
  }

  drawFoot(item) {
    const enter = el('span', 'pal-enter');
    enter.id = 'palette-enter';
    // Spaces between the parts read well aloud (the input's description);
    // the flex gap spaces them on screen.
    // A long destination is cut short on screen (CSS); the text and title
    // keep it whole.
    const does = el('span', 'pal-does', this.enterText(item));
    does.title = does.textContent;
    enter.append(kbd('Enter'), ' ', does);
    enter.classList.toggle('is-disabled', !!item?.disabled);
    const buttons = [];
    // The selected row's actions (→), and Back in them (←), are also
    // buttons here, outside the listbox: the way a pointer or a screen
    // reader (VoiceOver, TalkBack: swipe to it, double tap) reaches them.
    // Not Tab stops: keyboards have → and ←; Tab from a focused option
    // reaches them. They come first in the footer, right after the results
    // in the DOM and for screen readers, and are drawn after the Enter hint
    // (CSS order). In a short viewport CSS draws them in the query row, as
    // their keys; the DOM does not change.
    if (item && !this.scope && item.type !== 'action' && this.host.itemActions(item).length) {
      const right = el('button', 'pal-more');
      right.type = 'button';
      right.tabIndex = -1;
      right.dataset.action = 'row-actions';
      right.setAttribute('aria-controls', 'palette-list');
      right.setAttribute('aria-label', 'Actions for ' + this.scopeName(item));
      right.title = 'Actions for ' + this.scopeName(item);
      const what = el('span', 'pal-does', 'actions for ' + this.scopeName(item));
      right.append(kbd('→'), icon('more', 0, 'xs'), ' ', what);
      right.onclick = () => { this.enterScope(item); this.input.focus({ preventScroll: true }); };
      buttons.push(right);
    }
    if (this.scope) {
      const back = el('button', 'pal-more');
      back.type = 'button';
      back.tabIndex = -1;
      back.dataset.action = 'back';
      back.setAttribute('aria-controls', 'palette-list');
      back.setAttribute('aria-label', 'Back to results');
      back.title = 'Back to results';
      back.append(kbd('←'), icon('left', 0, 'xs'), ' ', el('span', 'pal-lbl', 'back'));
      back.onclick = () => { this.leaveScope(); this.input.focus({ preventScroll: true }); };
      buttons.push(back);
    }
    const parts = [...buttons];
    const move = el('span', 'pal-move');
    move.append(kbd('↑'), kbd('↓'), ' ', el('span', 'pal-lbl', 'move'));
    if (item) parts.push(enter, move);
    if (item && !this.scope && !this.input.value.trim().startsWith('>')) {
      const only = el('span', 'pal-only');
      only.append(kbd('>'), ' ', el('span', 'pal-lbl', 'actions only'));
      parts.push(only);
    }
    // A footer button with focus keeps it across the redraw (a live
    // update redraws the footer): found again by its data-action, or the
    // query takes focus.
    const active = document.activeElement;
    const had = this.foot.contains(active) ? active.dataset.action || 'other' : null;
    this.foot.hidden = !parts.length;
    this.foot.replaceChildren(...parts);
    if (had) (this.foot.querySelector('[data-action="' + had + '"]') || this.input).focus({ preventScroll: true });
    // Refit when the selected result changes the footer.
    this.fit();
  }

  // The footer's Actions or Back button, when there is one.
  footButton() { return this.foot.querySelector('button[data-action]'); }

  // ---------------------------------------------------------- keys
  key(e) {
    if (Keys.composing(e)) return;
    const input = this.input;
    // A modified arrow, Home, End, PageUp, PageDown or Backspace (Ctrl
    // Shift → selects a word, Ctrl Backspace deletes one) belongs to the
    // text box; only the plain keys move the list or the scope.
    const modified = e.ctrlKey || e.altKey || e.metaKey || e.shiftKey;
    if (modified && /^(Arrow(Up|Down|Left|Right)|Home|End|PageUp|PageDown|Backspace)$/.test(e.key)) return;
    switch (e.key) {
      case 'ArrowDown':
      case 'ArrowUp':
        e.preventDefault();
        this.select(this.at + (e.key === 'ArrowDown' ? 1 : -1));
        return;
      case 'PageDown':
      case 'PageUp':
        e.preventDefault();
        this.select(Math.max(0, Math.min(this.options.length - 1, this.at + (e.key === 'PageDown' ? 5 : -5))));
        return;
      case 'Enter':
        e.preventDefault();
        this.activate(this.options[this.at]?.item);
        return;
      case 'Escape':
        // Esc only closes the palette (and goes back to where you were);
        // nothing behind it sees the key.
        e.preventDefault();
        e.stopPropagation();
        this.close();
        return;
      case 'ArrowRight': {
        const item = this.options[this.at]?.item;
        if (this.scope || !item || item.type === 'action' || input.selectionStart !== input.value.length || input.selectionEnd !== input.value.length) return;
        if (!this.host.itemActions(item).length) return;
        e.preventDefault();
        this.enterScope(item);
        return;
      }
      case 'ArrowLeft':
        if (this.scope && input.selectionStart === 0 && input.selectionEnd === 0) { e.preventDefault(); this.leaveScope(); }
        return;
      case 'Backspace':
        if (this.scope && !input.value) { e.preventDefault(); this.leaveScope(); }
        return;
      case 'Tab': {
        // Tab completes the selected row's name (as Tab completes a slash
        // command); focus stays in the box. With nothing to complete, or
        // Shift Tab, or on a phone, it moves to Close.
        e.preventDefault();
        const item = this.options[this.at]?.item;
        if (e.shiftKey || !item || document.body.dataset.layout === 'phone') { this.closeButton.focus(); return; }
        // Complete with the searchable words. A room or person's name in
        // an action label would immediately filter out the selected action.
        let text = item.name;
        if (item.type === 'action') {
          const command = (item.commandText ?? item.label).trim().replace(/\s+/gu, ' ');
          text = this.scope ? command : '>' + command;
        }
        if (input.value === text) { this.closeButton.focus(); return; }
        const before = input.value;
        input.value = text;
        this.render({ keep: item });
        // Completion never loses the row: if the text would not list it,
        // nothing is completed.
        if (itemKey(this.options[this.at]?.item) !== itemKey(item)) {
          input.value = before;
          this.render({ keep: item });
        }
        return;
      }
      default:
    }
  }

  // The host's action as it is now (same id), or null when it is gone.
  current(item) {
    if (item.type !== 'action') return item;
    const now = this.scope ? this.host.itemActions(this.scope) : this.host.actions();
    return now.find((a) => a.id === item.id) || null;
  }

  enterScope(item) {
    this.scope = item;
    this.saved = { query: this.input.value, scroll: this.list.scrollTop };
    this.input.value = '';
    this.at = 0;
    this.render();
  }

  leaveScope() {
    const was = this.scope;
    this.scope = null;
    this.input.value = this.saved?.query || '';
    this.at = 0;
    this.render();
    const back = this.options.findIndex((o) => o.item.type === was.type && o.item.id === was.id);
    if (back >= 0) this.select(back, false);
    // The same results, scrolled as they were.
    this.list.scrollTop = this.saved?.scroll || 0;
    if (back >= 0) this.options[back].row.scrollIntoView({ block: 'nearest' });
  }

  activate(picked) {
    if (!picked) return;
    // An action is asked for again now, so Enter never acts on what the row
    // said when it was drawn (the microphone may have become available, or
    // not, since).
    const item = this.current(picked);
    if (!item || item.disabled) {
      this.render({ keep: item || true });
      const why = item ? item.label + ': ' + item.disabled + '.' : picked.label + ' isn’t available now.';
      this.spoken = '';
      this.live.textContent = '';
      requestAnimationFrame(() => { this.live.textContent = why; this.spoken = why; });
      return;
    }
    // Close first: focus goes back where it was, then the destination may
    // move it on (the composer, the join prompt, a dialog).
    this.close();
    if (item.type === 'action') item.run();
    else this.host.activate(item);
  }
}

// ------------------------------------------------------------ the sheet
// Every shortcut in the registry, in the mockup's compact card (parts ›
// keys): one tight grid of keys and what they do, small muted group labels
// inside it, and where a key works in muted words after its description.
// Built from shortcuts.mjs each time it opens, so it always shows this
// device's keys.
export class ShortcutSheet {
  constructor(host) {
    this.host = host;
    const d = this.dialog = el('dialog', 'key-sheet');
    d.id = 'shortcut-sheet';
    d.setAttribute('aria-labelledby', 'shortcut-sheet-title');
    const head = el('header', 'sheet-h');
    const title = el('h2', '', 'Keyboard shortcuts');
    title.id = 'shortcut-sheet-title';
    const close = el('button', 'icon-button sheet-close');
    close.type = 'button';
    close.setAttribute('aria-label', 'Close shortcuts');
    hintTitle(close, 'Close', 'Esc');
    close.append(icon('x', 0, 'xs'));
    close.onclick = () => d.close();
    head.append(title, close);
    const body = this.body = el('div', 'keys');
    const edit = el('button', 'sheet-edit', 'All keybinds');
    edit.type = 'button';
    edit.id = 'shortcut-sheet-edit';
    edit.onclick = () => { d.close(); host.openKeybinds(); };
    d.append(head, body, edit);
    document.body.append(d);
    // ? closes it again, through the one in-app key rule (within this
    // dialog): never an input method's key.
    d.addEventListener('keydown', (e) => {
      if (!Keys.inAppKey(e, { within: d })) return;
      if (e.key === '?' && !e.ctrlKey && !e.metaKey && !e.altKey) { e.preventDefault(); d.close(); }
      if (e.key === 'Escape') e.stopPropagation();
    });
    d.addEventListener('close', () => {
      const back = this.returnTo;
      this.returnTo = null;
      focusBack(back);
    });
    d.addEventListener('mousedown', (e) => { if (e.target === d) d.close(); });
    window.addEventListener('noise:keybinds', () => { if (d.open) this.draw(); });
    window.addEventListener('noise-desktop-prefs', () => { if (d.open) this.draw(); });
  }

  get isOpen() { return this.dialog.open; }

  open() {
    if (this.dialog.open) return;
    this.returnTo = returnTarget();
    this.draw();
    this.dialog.showModal();
    this.dialog.querySelector('.sheet-close')?.focus();
  }

  close() { if (this.dialog.open) this.dialog.close(); }

  // The mockup's card (parts › keys): one grid of the keys it draws, in
  // its order, keys right-aligned, with no group labels.
  draw() {
    const desktop = this.host.desktop();
    const list = el('dl');
    list.setAttribute('aria-labelledby', 'shortcut-sheet-title');
    // The registry's order, except a row the mockup draws elsewhere (sheetAfter).
    const rows = Keys.SHORTCUTS.filter((x) => x.sheet !== false && !x.sheetAfter);
    for (const s of Keys.SHORTCUTS.filter((x) => x.sheet !== false && x.sheetAfter)) rows.splice(rows.findIndex((x) => x.id === s.sheetAfter) + 1, 0, s);
    for (const s of rows) {
      const ids = [s.id, ...[].concat(s.pairWith || [])];
      const dt = el('dt');
      let any = false;
      for (const id of ids) {
        const shown = sheetKeys(id, desktop);
        if (!shown) continue;
        any = true;
        const k = kbd(shown);
        k.dataset.shortcutId = id;
        dt.append(k);
      }
      if (s.also) dt.append(kbd(Keys.keyLabel(s.also)));
      if (!any) dt.append(el('span', 'keys-none', 'no key'));
      const dd = el('dd');
      dd.append(el('span', 'keys-label', s.rowLabel || s.label.replace(/ \(hold\)$/, '')));
      const where = sheetWhere(s, desktop);
      if (where) dd.append(' ', el('span', 'keys-where', '(' + where + ')'));
      dt.dataset.id = dd.dataset.id = s.id;
      list.append(dt, dd);
    }
    const formatting = el('h2', 'format-title', 'Formatting');
    this.body.replaceChildren(list, formatting);
    for (const { keys, label } of Keys.FORMATTING) {
      this.body.append(kbd(Keys.keyLabel(keys)), el('span', 'keys-label', label));
    }
  }
}

// Where a key works, in the sheet's few words (the mockup's "(global in the
// Windows app)"), or '' for plain "in the app".
export function sheetWhere(s, desktop) {
  if (s.sheetWhere) return s.sheetWhere;
  if (s.where) return s.where;
  if (isMacApp() && s.global) return Keys.macKey(s.id)?.global ? 'global during calls' : s.id === 'mute' || Keys.hasVoiceHotkeys() ? 'scope in Keybinds' : 'in Noise';
  if (isMacBrowser()) return s.id === 'mute' ? 'global in the Mac app' : Keys.typesText(Keys.binding(s.id)) ? 'outside text fields' : '';
  // The mockup's words: "(web; Right Alt in the app)".
  if (s.id === 'ptt') {
    if (desktop?.pttEnabled) return 'web; ' + (desktop.pttLabel || 'no key yet') + ' in the app';
    // The web client cannot read the Windows app's binding: it names the
    // app's default key, as the mockup does.
    return desktop ? 'web' : 'web; ' + Keys.DESKTOP_PTT_LABEL + ' in the app';
  }
  if (Keys.DESKTOP_GLOBAL[s.id]) return desktop ? (desktop.globalHotkeys ? 'global' : '') : 'global in the Windows app';
  return Keys.typesText(Keys.binding(s.id)) ? 'outside text fields' : '';
}

// The keys the sheet shows for a shortcut on this device.
function sheetKeys(id, desktop) {
  if (desktop?.globalHotkeys && Keys.DESKTOP_GLOBAL[id]) return desktop[id + 'Label'] || Keys.keyLabel(Keys.DESKTOP_GLOBAL[id]);
  if (id === 'message-move') return Keys.keyLabel(Keys.binding(id));
  return Keys.label(id);
}

// Where a shortcut works, for the sheet and the Keybinds page:
// { text, global } or null for plain "in the app".
export function whereText(s, desktop) {
  if (s.where) return { text: s.where, global: false };
  const mac = isMacApp();
  if (mac && s.global && s.id !== 'ptt') return null;
  if (s.id === 'ptt' && !mac && !isMacBrowser()) {
    if (desktop) return desktop.pttEnabled
      ? { text: 'in the app; global: ' + (desktop.pttLabel || 'set a key'), global: true }
      : { text: 'in the app, outside text fields; global push-to-talk is off', global: false };
    return { text: 'in the app, outside text fields; Noise for Windows has its own global key', global: false };
  }
  if (isMacBrowser() && Keys.DESKTOP_GLOBAL[s.id]) return s.id === 'mute' ? { text: 'in the app; global in Noise for Mac', global: false } : null;
  if (!mac && Keys.DESKTOP_GLOBAL[s.id]) {
    if (desktop) return desktop.globalHotkeys ? { text: 'global', global: true } : { text: 'in the app; global hotkeys are off', global: false };
    return { text: 'in the app; global in Noise for Windows', global: false };
  }
  if (Keys.typesText(Keys.binding(s.id))) return { text: 'outside text fields', global: false };
  return null;
}
