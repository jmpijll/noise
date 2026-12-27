// Message search (UX work package 5; mockup screen `search`).
//
// Ctrl F (or the header's Search) opens a search box and a results pane.
// Filters are typed as tokens with autocomplete (from:, in:, has:, during:)
// and become removable chips; dashed chips suggest the next filter. The host
// searches (`history` op `search`, src/search.rs): only channels this member
// can read now, excerpts from what messages show (never a spoiler). Up and
// Down move through results and show each in the feed, in context, marked
// with the reply jump's blue edge; the feed says it is showing a result.
// Enter closes search and stays there; Esc closes it and puts you back where
// you were, keeping the query for next time.
//
// Reading: while search is open it covers the feed (app.mjs overlayOpen), so
// viewing results never marks anything read, and closing reads nothing by
// itself (the next input does, by WP4's rules). Showing older context never
// moves the read marker: markers come from the channel's latest message.
//
// Access (decision 11): search needs the host. Locked or offline, the pane
// says so and searches nothing (not the cache); going offline clears the
// results and drops replies on their way, and coming back runs the query
// again. Results go with a lock, a sign-out, a removal (reset) and a
// channel's access (dropChannel), and a reply asked for before such a
// change drops what it no longer may show.
//
// Host truth (synced): results follow the host's word on their messages,
// cached here or not: an edit clears the excerpt at once and runs the
// search again, a delete or an expiry takes the result out, and this
// device evicting its copy changes nothing. One search is on its way at a
// time: changes meanwhile apply to its reply when it comes and ask for one
// more run after it.
import { icon } from './icons.mjs';
import { elIf as el, kbd, hintTitle } from './dom.mjs';
import { fenceLine, parseMarkdown, visibleLinks } from './chat.mjs';

const KINDS = ['from', 'in', 'has', 'during'];
// has: values, their symbol, their suggestion and their word on a card.
const HAS = [
  ['code', 'codei', 'Code', 'code block'],
  ['link', 'link', 'Link', 'link'],
  ['image', 'image', 'Image', 'image'],
  ['file', 'file', 'File', 'file'],
];
const HINTS = { from: 'a member', in: 'a channel', has: 'code, link, image or file', during: 'a date or range' };
const PAGE = 25;
// The most one request may ask for (src/search.rs MAX_LIMIT).
const MOST = 50;
// A page without results but with a cursor (the host stopped at its scan
// cap): fetch on by itself this many times, then offer to go on.
const AUTO_PAGES = 4;
const DEBOUNCE_MS = 250;

const clock = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit' });
const weekday = new Intl.DateTimeFormat(undefined, { weekday: 'short' });
const shortDate = new Intl.DateTimeFormat(undefined, { day: 'numeric', month: 'short' });
const longDate = new Intl.DateTimeFormat(undefined, { day: 'numeric', month: 'short', year: 'numeric' });

function button(className, label, text = '') {
  const b = el('button', className, text);
  b.type = 'button';
  if (label) b.setAttribute('aria-label', label);
  return b;
}
const startOfDay = (ms) => { const d = new Date(ms); d.setHours(0, 0, 0, 0); return d.getTime(); };
const addDays = (ms, n) => { const d = new Date(ms); d.setDate(d.getDate() + n); return d.getTime(); };

/** "Today 20:31", "Yesterday 23:02", "Mon 21:14", "28 Nov", "28 Nov 2025". */
export function resultTime(ms, now = Date.now()) {
  const today = startOfDay(now);
  if (ms >= today) return 'Today ' + clock.format(ms);
  if (ms >= addDays(today, -1)) return 'Yesterday ' + clock.format(ms);
  if (ms >= addDays(today, -6)) return weekday.format(ms) + ' ' + clock.format(ms);
  return new Date(ms).getFullYear() === new Date(now).getFullYear() ? shortDate.format(ms) : longDate.format(ms);
}

/**
 * A `during:` value as local-time bounds `{after, before, label}`, or null.
 * Words (today, yesterday, week, month), a day (2026-12-01), a month
 * (2026-12) or a range of days (2026-11-01..2026-11-30).
 */
export function parseDuring(text, now = Date.now()) {
  const v = String(text).trim().toLowerCase();
  const today = startOfDay(now);
  const day = (s) => {
    const m = /^(\d{4})-(\d{1,2})-(\d{1,2})$/.exec(s);
    if (!m) return null;
    const d = new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]));
    return d.getMonth() === Number(m[2]) - 1 && d.getDate() === Number(m[3]) ? d.getTime() : null;
  };
  if (v === 'today') return { after: today, before: addDays(today, 1), label: 'today' };
  if (v === 'yesterday') return { after: addDays(today, -1), before: today, label: 'yesterday' };
  if (v === 'week' || v === 'this-week') return { after: addDays(today, -6), before: addDays(today, 1), label: 'week' };
  if (v === 'month' || v === 'this-month') return { after: addDays(today, -29), before: addDays(today, 1), label: 'month' };
  let m = /^(\d{4})-(\d{1,2})$/.exec(v);
  if (m) {
    const after = new Date(Number(m[1]), Number(m[2]) - 1, 1).getTime();
    if (Number(m[2]) < 1 || Number(m[2]) > 12) return null;
    return { after, before: new Date(Number(m[1]), Number(m[2]), 1).getTime(), label: v };
  }
  m = /^(\S+?)\.\.(\S+)$/.exec(v);
  if (m) {
    const a = day(m[1]), b = day(m[2]);
    if (a == null || b == null || b < a) return null;
    return { after: a, before: addDays(b, 1), label: v };
  }
  const a = day(v);
  return a == null ? null : { after: a, before: addDays(a, 1), label: v };
}

/** The button that continues a search (null: none): whenever the host
 *  returned a cursor, with results or without. */
export function moreLabel(state, n, cursor) {
  if (state !== 'done' || cursor == null) return null;
  return n ? 'Load more results' : 'Search older messages';
}

/** A host query without its paging (`limit`, `cursor`): which search a
 *  request belongs to. */
function queryKey(q) {
  return q ? JSON.stringify({ ...q, limit: undefined, cursor: undefined }) : null;
}

/** Results grouped by channel, groups in order of their first result. */
export function grouped(list) {
  const groups = new Map();
  for (const r of list) {
    if (!groups.has(r.channel_id)) groups.set(r.channel_id, []);
    groups.get(r.channel_id).push(r);
  }
  return [...groups.values()].flat();
}

/** The host query for `text` and `chips` (null when there is nothing to search). */
export function hostQuery(text, chips, order = 'newest') {
  // The host takes 16 words (src/search.rs MAX_TERMS).
  const words = String(text).split(/\s+/).filter((w) => w && !/^(from|in|has|during):/i.test(w)).slice(0, 16);
  const q = { op: 'search', text: words.join(' ') + (/\s$/.test(text) && words.length ? ' ' : ''), order, limit: PAGE };
  const has = [];
  for (const c of chips) {
    if (c.kind === 'from') q.from_member = c.value;
    else if (c.kind === 'in') q.in_channel = c.value;
    else if (c.kind === 'has') has.push(c.value);
    else if (c.kind === 'during') { q.after_ms = c.value.after; q.before_ms = c.value.before; }
  }
  if (has.length) q.has = has;
  if (!words.some((w) => /[\p{L}\p{N}]/u.test(w)) && !chips.length) return null;
  return q;
}

// The same result (a refresh brings new objects for the same messages).
// A control that can take focus: drawn, shown, enabled, not inert.
const usable = (x) => !!x?.isConnected && !x.disabled && !x.closest('[inert]') && x.checkVisibility?.() !== false;
const sameResult = (a, b) => !!a && !!b && a.message_id === b.message_id && a.channel_id === b.channel_id;

const detailKey = (r) => r.message_id + ':' + (r.edited_at_ms ?? '');
// At least half of `row` (or half the feed, for a taller one) on screen.
// `covers`: what lies over the feed (search's sheet, a drawer), as rects:
// the part of the row they cover (across most of its width) is not seen.
function onScreen(row, feed, covers = []) {
  const a = row.getBoundingClientRect(), f = feed.getBoundingClientRect();
  const left = Math.max(a.left, f.left), right = Math.min(a.right, f.right);
  let spans = [[Math.max(a.top, f.top), Math.min(a.bottom, f.bottom)]].filter(([t, b]) => b > t);
  for (const c of covers) {
    if (Math.min(right, c.right) - Math.max(left, c.left) < (right - left) / 2) continue;
    spans = spans.flatMap(([t, b]) => [[t, Math.min(b, c.top)], [Math.max(t, c.bottom), b]]).filter(([t, b]) => b > t);
  }
  const h = spans.reduce((n, [t, b]) => n + b - t, 0);
  return a.height > 0 && h > 0 && h >= Math.min(a.height, f.height) / 2;
}

// ------------------------------------------------------------ card words
// A card says what the mockup's does: the message's words with the matched
// ones marked, and what else it holds (code, images, files, links) as one
// line of metadata ("code block · 3 lines"), never the code itself.

/** The matched words of a host excerpt (its marked parts). */
export function excerptTerms(excerpt) {
  const out = [];
  (Array.isArray(excerpt) ? excerpt : []).forEach((p, k) => {
    const t = typeof p === 'string' ? p.trim() : '';
    if (k % 2 && t && !out.some((x) => fold(x) === fold(t))) out.push(t);
  });
  return out;
}

// The host's words: what its index (src/search.rs, FTS5 `unicode61
// remove_diacritics 2`, no tokenchars or separators) takes as one token,
// mirrored so a card marks, and the feed places, the words the host
// matched. A token is a run of token characters (categories L*, N*, Co, and
// code points SQLite's Unicode 6.1 table does not know, a newer emoji say)
// in which a combining diacritic (some of U+0300–U+0331, never first) also
// stays; everything else separates tokens: the underscore, punctuation,
// symbols (the host's spoiler mask, ▒, too). FTS5_SEPARATORS lists the
// separators below U+100000 (SQLite 3.50's tables, sqlite3Fts5UnicodeCategory)
// as hex pairs: the gap from the previous range's end, then the length.
// Both tables here (this and FTS5_FOLDS) are generated from the bundled
// SQLite 3.54.1 (libsqlite3-sys 0.39.1, sqlite3.c) by porting its lookups
// over its own arrays (scripts/fts5-tables.py), and checked against
// SQLite's own unicode61 (node:sqlite) for every code point, tokens and
// folded terms; scripts/browser/search.mjs checks a sample.
const FTS5_SEPARATORS =
  '0,2f;b,6;1b,5;1b,2e;2,6;3,0;2,2;3,0;4,0;18,0;20,0;1cb,3;d,d;6,6;2,0;2,80;6,0;9,0;6,1;2,0;6f,0;' +
  '8c,7;d1,5;2a,1;5,0;2,36;2c,1;c,4;2,15;3,1;2c,14;b,3;3,0;64,0;2,e;3,6;10,1;2,d;2,0;2,0;1f,1a;5c,a;' +
  '3b,8;3,3;1d,3;2,8;2,2;2,4;3,e;1b,2;3,0;86,1a;2,3;37,2;2,11;2,6;b,3;b,0;11,2;39,0;2,6;3,1;3,2;a,0;' +
  'b,1;f,1;7,1;6,2;39,0;2,4;5,1;3,2;4,0;1f,1;4,0;c,2;39,0;2,7;2,2;2,2;15,1;d,1;10,2;39,0;2,6;3,1;' +
  '3,2;9,1;b,1;d,0;12,0;3c,4;4,2;2,3;a,0;1c,7;7,2;3b,6;2,2;2,3;8,1;c,1;1c,0;3,1;39,0;2,6;2,2;2,3;' +
  '8,1;c,1;1f,1;3b,6;2,2;2,3;a,0;b,1;16,0;9,1;47,0;5,5;2,0;2,7;13,2;3d,0;3,6;5,0;8,8;b,1;56,0;3,5;' +
  '2,1;c,5;34,1e;15,b;32,16;6,a;2,23;2,e;2,c;51,13;c,5;7,3;5,2;2,2;3,6;4,3;e,b;2,0;b,5;5c,0;262,b;' +
  '28,9;67,0;26d,1;12,0;1b,1;4f,2;25,2;1e,4;1c,1;1f,1;41,22;2,3;2,0;23,e;9b,0;77,b;5,b;5,0;4,1;' +
  '6b,10;8,1;15,21;18,4;3,1;36,9;2,1c;3,0;21,6;2,5;53,4;30,10;16,22;4,2;1f,c;39,d;9,3;25,13;4,4;' +
  '3f,1;41,7;9,18;5,0;5,2;cc,26;16,3;1be,0;2,2;c,2;e,2;e,2;e,1;2,64;6,5;b,4;c,4;12,19;17,20;10,1;' +
  '2,3;2,1;b,0;2,2;6,5;2,0;2,0;2,0;5,0;c,1;5,4;6,3;2,0;41,263;d,26;1a,a;52,4d;17,1ff;2,74;1f,3b8;' +
  '4,9;18c,5;5,2;8,3;2,1;71,0;f,0;61,4e;2,b;45,19;2,58;d,d5;1b,b;5,4;4,18;a,6;6,1;6,2;5a,3;4,0;5b,0;' +
  '95,1;5,9;21,23;1d,1e;c,1d;9,0;10,1f;b,26;10,3e;2,ff;19c1,3f;5691,36;38,1;10e,2;60,f;21,0;51,7;' +
  '9,16;a,1;68,1;78,0;4,0;5,0;18,8;b,3;3b,3;9,1;33,10;a,1;11,11;7,2;2c,9;18,c;c,0;21,3;30,1a;11,1;' +
  '4a,d;d,0;9,1;f,3;18,2;2,0;35,0;2,2;3,1;6,1;2,0;1d,1;c,6;4,1;ed,a;2c13,0;37f,1;7f,1;3ff,0;1b1f,0;' +
  'b,0;89,f;17d,1;bd,1;3,19;7,6;a,22;2,12;2,3;94,0;2,e;b,6;1b,5;1b,a;7b,6;2,6;b,4;103,2;35,8;3a,10;' +
  '7,b;35,2d;1a2,0;31,0;487,0;c8,0;20,0;c2,2;2,1;6,3;29,2;5,0;11,8;27,0;ba,6;4c1,2;36,15;33,2;2e,11;' +
  '3f,2;25,d;c,3;3d,2;31,d;5,3;4e3,c;db9,3;4ade,2d;11,3;606e,f5;b,26;3,b4;23,45;bb,56;36b,0;1a,0;' +
  '20,0;1a,0;20,0;1a,0;20,0;1a,0;20,0;1a,0;172d,1;10f,2b;5,63;d,e;3,d;3,e;2,e;31,1e;2,3b;5,2a;4c,1c;' +
  'e,2a;6,8;8,1;af,20;10,5;2,45;4,13;d,24;2,4;16,10;10,3e;2,0;2,b5;2,3;4,3d;3,3;d,17;94,45;5,a;' +
  '31,45;3b,73;c088e,0;1f,5f;81,ef';
let separators = null;
function tokenChar(c) {
  if (!separators) {
    separators = [];
    let end = 0;
    for (const pair of FTS5_SEPARATORS.split(';')) {
      const [gap, len] = pair.split(',').map((x) => parseInt(x, 16));
      separators.push(end + gap, end + gap + len);
      end += gap + len;
    }
  }
  if (c >= 0x100000) return true;
  let lo = 0, hi = separators.length / 2;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (c < separators[2 * mid]) hi = mid;
    else if (c > separators[2 * mid + 1]) lo = mid + 1;
    else return false;
  }
  return true;
}
// sqlite3Fts5UnicodeIsdiacritic.
const diacritic = (c) => c >= 768 && c <= 817 && !!((c < 800 ? 0x08029FDF >>> (c - 768) : 0x000361F8 >>> (c - 800)) & 1);

/** The host's tokens of `text`, as [start, end) offsets into it. */
export function hostTokens(text) {
  const out = [];
  let start = -1, i = 0;
  for (const ch of String(text)) {
    let c = ch.codePointAt(0);
    // As SQLite reads UTF-8 (READ_UTF8): a lone surrogate, U+FFFE and U+FFFF are U+FFFD.
    if ((c & 0xFFFFF800) === 0xD800 || (c & 0xFFFFFFFE) === 0xFFFE) c = 0xFFFD;
    if (tokenChar(c) || (start >= 0 && diacritic(c))) { if (start < 0) start = i; }
    else if (start >= 0) { out.push([start, i]); start = -1; }
    i += ch.length;
  }
  if (start >= 0) out.push([start, i]);
  return out;
}

// A token as the host compares it (sqlite3Fts5UnicodeFold, remove_diacritics
// 2): each code point lower-cased and its accents removed by SQLite's own
// tables only (a Greek tonos stays: ή is not η), a combining diacritic
// dropped. FTS5_FOLDS lists the non-ASCII code points that change, as runs
// "gap,count,step,to" (hex; the gap from the previous run's start; `to`: the
// change as a delta, -<hex> below, or =<hex> when every one becomes that
// code point, =0 dropped).
const FTS5_FOLDS =
  'b5,1,1,307;b,6,1,=61;6,1,1,20;1,1,1,-64;1,4,1,=65;4,4,1,=69;4,1,1,20;1,2,1,-63;2,4,1,=6f;' +
  '5,1,1,20;1,4,1,=75;4,1,1,-64;1,1,1,20;2,5,1,=61;5,2,2,-84;3,4,1,=65;4,4,1,=69;5,2,1,-83;' +
  '2,4,1,=6f;6,4,1,=75;4,1,1,-84;2,1,1,-86;1,6,1,=61;6,7,1,=63;7,2,1,-aa;2,1,1,-ab;1,1,1,1;' +
  '2,a,1,=65;a,7,1,=67;7,2,1,-bc;2,1,1,-bd;1,1,1,1;2,9,1,=69;a,1,1,1;2,1,1,-ca;1,2,1,-cb;2,1,1,-cc;' +
  '2,6,1,=6c;6,2,2,1;4,6,1,=6e;7,1,1,1;2,6,1,=6f;6,1,1,1;2,5,1,=72;5,2,1,-e7;2,6,1,=73;6,2,1,-ee;' +
  '2,3,1,=74;3,1,1,1;2,c,1,=75;c,2,1,=77;2,2,1,=79;2,2,1,-ff;2,5,1,=7a;5,1,1,-10c;2,1,1,d2;1,2,2,1;' +
  '4,1,1,ce;1,1,1,1;2,2,1,cd;2,1,1,1;3,1,1,4f;1,1,1,ca;1,1,1,cb;1,1,1,1;2,1,1,cd;1,1,1,cf;2,1,1,d3;' +
  '1,1,1,d1;1,1,1,1;4,1,1,d3;1,1,1,d5;2,1,1,d6;1,2,1,=6f;2,2,2,1;4,1,1,da;1,1,1,1;2,1,1,da;3,1,1,1;' +
  '2,1,1,da;1,2,1,=75;2,2,1,d9;2,2,2,1;4,1,1,db;1,1,1,1;4,1,1,1;8,2,1,=1c6;3,2,1,=1c9;3,2,1,=1cc;' +
  '3,2,1,=61;2,2,1,=69;2,2,1,=6f;2,a,1,=75;b,2,1,=61;2,3,2,1;6,2,1,=67;2,2,1,=6b;2,4,1,=6f;4,1,1,1;' +
  '2,1,1,-186;1,2,1,=1f3;3,2,1,=67;2,1,1,-61;1,1,1,-38;1,2,1,=6e;2,2,1,=61;2,2,2,1;4,4,1,=61;' +
  '4,4,1,=65;4,4,1,=69;4,4,1,=6f;4,4,1,=72;4,4,1,=75;4,1,1,-1a5;1,2,1,-1a6;2,1,1,-1a7;1,1,1,1;' +
  '2,2,1,=68;2,1,1,-82;2,2,2,1;4,2,1,=61;2,2,1,=65;2,8,1,=6f;8,2,1,=79;8,1,1,2a2b;1,1,1,1;2,1,1,-a3;' +
  '1,1,1,2a28;3,1,1,1;2,1,1,-c3;1,1,1,45;1,1,1,47;1,5,2,1;ba,5,1,=0;6,7,1,=0;9,2,2,=0;c,1,1,=0;' +
  '8,6,1,=0;a,2,1,=0;3,2,1,=0;15,1,1,74;2b,2,2,1;6,1,1,1;10,1,1,26;2,3,1,25;4,1,1,40;2,2,1,3f;' +
  '3,11,1,20;12,9,1,20;1f,1,1,1;d,1,1,8;1,1,1,-1e;1,1,1,-19;4,1,1,-f;1,1,1,-16;2,c,2,1;18,1,1,-36;' +
  '1,1,1,-30;3,1,1,-3c;1,1,1,-40;2,1,1,1;2,1,1,-7;1,1,1,1;3,3,1,-82;3,10,1,50;10,20,1,20;50,11,2,1;' +
  '2a,1b,2,1;36,1,1,f;1,7,2,1;f,2c,2,1;61,26,1,30;b6f,26,1,1c60;27,1,1,1c60;6,1,1,1c60;' +
  'd33,1,1,-1d9f;1,2,1,-1da0;2,4,1,=62;4,2,1,-1da5;2,2,1,-1da6;2,8,1,=64;8,2,1,-1daf;2,8,1,=65;' +
  '8,2,1,-1db8;2,2,1,-1db9;2,2,1,-1dba;2,8,1,=68;8,2,1,-1dc3;2,3,1,=69;3,5,1,=6b;5,2,1,-1dca;' +
  '2,6,1,=6c;6,2,1,-1dd1;2,4,1,=6d;4,2,1,-1dd6;2,6,1,=6e;6,2,1,-1ddd;2,6,1,=6f;6,2,1,-1de4;' +
  '2,3,1,=70;3,7,1,=72;7,2,1,-1ded;2,8,1,=73;8,2,1,-1df6;2,6,1,=74;6,2,1,-1dfd;2,8,1,=75;' +
  '8,2,1,-1e06;2,2,1,=76;2,2,1,-1e09;2,8,1,=77;8,2,1,-1e12;2,2,1,=78;2,2,1,-1e15;2,2,1,-1e16;' +
  '2,5,1,=7a;5,1,1,-1e2e;1,1,1,-1e23;1,1,1,-1e21;1,1,1,-1e20;2,1,1,-1e28;3,1,1,-1dbf;2,18,1,=61;' +
  '18,10,1,=65;10,4,1,=69;4,18,1,=6f;18,e,1,=75;e,8,1,=79;8,3,2,1;e,8,1,-8;10,6,1,-8;10,8,1,-8;' +
  '10,8,1,-8;10,6,1,-8;11,4,2,-8;f,8,1,-8;20,8,1,-8;10,8,1,-8;10,8,1,-8;10,2,1,-8;2,2,1,-4a;' +
  '2,1,1,-9;2,1,1,-1c05;a,4,1,-56;4,1,1,-9;c,2,1,-8;2,2,1,-64;e,2,1,-8;2,2,1,-70;2,1,1,-7;c,2,1,-80;' +
  '2,2,1,-7e;2,1,1,-9;12a,1,1,-1d5d;4,1,1,-20bf;1,1,1,-20ca;7,1,1,1c;2e,10,1,10;23,1,1,1;' +
  '333,1a,1,1a;74a,2f,1,30;60,1,1,1;2,1,1,-29f7;1,1,1,-ee6;1,1,1,-29e7;3,3,2,1;6,1,1,-2a1c;' +
  '1,1,1,-29fd;1,1,1,-2a1f;1,1,1,-2a1e;2,1,1,1;3,1,1,1;9,2,1,-2a3f;2,32,2,1;6b,2,2,1;7,1,1,1;' +
  '794e,17,2,1;40,c,2,1;a2,7,2,1;10,1f,2,1;47,2,2,1;4,1,1,-8a04;1,5,2,1;d,1,1,1;2,1,1,-a528;3,2,2,1;' +
  '10,5,2,1;a,1,1,-a544;5777,1a,1,20;4df,28,1,28';
let folds = null;
function foldCode(c) {
  if (c < 128) return c >= 65 && c <= 90 ? c + 32 : c;
  if (!folds) {
    folds = [];
    let start = 0;
    for (const run of FTS5_FOLDS.split(';')) {
      const [gap, n, step, to] = run.split(',');
      start += parseInt(gap, 16);
      const v = to[0] === '=' || to[0] === '-' ? parseInt(to.slice(1), 16) : parseInt(to, 16);
      folds.push({ start, last: start + (parseInt(n, 16) - 1) * Number(step), step: Number(step), fixed: to[0] === '=', v: to[0] === '-' ? -v : v });
    }
  }
  let lo = 0, hi = folds.length - 1, r = null;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (folds[mid].start <= c) { r = folds[mid]; lo = mid + 1; } else hi = mid - 1;
  }
  return r && c <= r.last && (c - r.start) % r.step === 0 ? (r.fixed ? r.v : c + r.v) : c;
}
/** `t` (a token) as the host's index holds it. */
export function hostFold(t) {
  let out = '';
  for (const ch of String(t)) {
    let c = ch.codePointAt(0);
    if ((c & 0xFFFFF800) === 0xD800 || (c & 0xFFFFFFFE) === 0xFFFE) c = 0xFFFD;
    const f = foldCode(c);
    if (f) out += String.fromCodePoint(f);
  }
  return out;
}
const fold = hostFold;

// The host's tokens of `text` (`toks`) and `hits`: [k, n], where each of
// `terms` (a host mark: one token or several in a row) is n tokens from k,
// in order, none overlapping (the longest term first where two start
// together). Only the host's own separators divide tokens; nothing else
// breaks a phrase.
function tokenHits(text, terms) {
  const want = (terms || []).map((t) => hostTokens(t).map(([a, b]) => fold(String(t).slice(a, b)))).filter((w) => w.length)
    .sort((a, b) => b.length - a.length);
  const toks = text && want.length ? hostTokens(text) : [];
  const words = toks.map(([a, b]) => fold(text.slice(a, b)));
  const hits = [];
  for (let k = 0; k < toks.length; k++) {
    const w = want.find((w) => w.every((x, j) => words[k + j] === x));
    if (!w) continue;
    hits.push([k, w.length]);
    k += w.length - 1;
  }
  return { toks, hits };
}

/** Where in `text` each of `terms` (a host mark: one token or several in a
 *  row) stands as the host's tokens, as [start, end) spans in order, none
 *  overlapping; the longest term wins where two start together. Offsets are
 *  into `text` as it is, whatever case mapping its letters have. Feed
 *  placement uses it on a row's words as drawn; a card never does (its
 *  marks are the host's, markLine). */
export function termSpans(text, terms) {
  const { toks, hits } = tokenHits(text, terms);
  return hits.map(([k, n]) => [toks[k][0], toks[k + n - 1][1]]);
}

// Runs [text, marked] with each run of white space one space, none at the
// start or the end: the host's text and marks otherwise as they are.
function spaced(runs) {
  const out = [];
  for (const [s, on] of runs) {
    let t = s.replace(/\s+/g, ' ');
    if (!out.length || out.at(-1)[0].endsWith(' ')) t = t.replace(/^ /, '');
    if (t) out.push([t, on]);
  }
  while (out.length && out.at(-1)[0].endsWith(' ')) {
    const t = out.at(-1)[0].replace(/ $/, '');
    if (t) out.at(-1)[0] = t; else out.pop();
  }
  return out;
}

/** The card's words from a host excerpt (rulings R1b, R1c): the line that
 *  holds the host's first mark, as runs `[text, marked]` (each run of white
 *  space one space); the lines a mark across a line break spans, joined by
 *  one space, the mark still one. The marks are the host's; nothing is
 *  matched here. The excerpt's lines are read as the message parser reads
 *  them (chat.mjs `fenceLine`): a fence line is not shown, unless it holds
 *  the first mark (a card the host marked is never empty). `code`: the
 *  host's word (`inCode`, its summary's `first_mark_in_code`) when it gives
 *  one, else whether the excerpt itself shows the line inside a fence.
 *  Nothing this device keeps counts. With no mark, the first line with
 *  words. */
export function markLine(excerpt, inCode) {
  // The excerpt's lines; a line break inside a mark does not end one.
  const lines = [[]];
  (Array.isArray(excerpt) ? excerpt : []).forEach((p, k) => {
    if (typeof p !== 'string' || !p) return;
    const on = k % 2 === 1;
    (on ? [p] : p.split('\n')).forEach((s, j) => {
      if (j) lines.push([]);
      if (s) lines.at(-1).push([s, on]);
    });
  });
  // Current hosts send plain visible text. Do not reinterpret a literal
  // fence in it. Only legacy excerpts without the host's verdict need
  // fence detection (including a leading >>> quote).
  let fenced = false;
  const kinds = lines.map((l) => {
    if (typeof inCode === 'boolean') return false;
    const text = l.map(([s]) => s).join('');
    if (!fenceLine(fenced ? text : text.replace(/^ {0,3}>>> /, ''), fenced)) return fenced;
    fenced = !fenced;
    return null;
  });
  let i = lines.findIndex((l) => l.some(([, on]) => on));
  const marked = i >= 0;
  if (!marked) i = lines.findIndex((l, k) => kinds[k] !== null && spaced(l).length > 0);
  if (i < 0) return { runs: [], code: false };
  return { runs: spaced(lines[i]), code: marked && typeof inCode === 'boolean' ? inCode : kinds[i] === true };
}

/** About `max` characters of a card's line (runs) around the host's first
 *  mark, cut with an ellipsis at a space outside the marks. The first mark
 *  is always whole: only the words around it are clipped, and a mark
 *  longer than `max` stands alone (the card's line clamp ellipsizes it on
 *  screen; its text, and so the option's accessible name, keeps it all). */
export function clipRuns(runs, max = 160) {
  const text = runs.map(([t]) => t).join('');
  if (text.length <= max) return runs;
  // Where the first mark is, and which characters are inside a mark.
  const inMark = [];
  let first = -1, firstEnd = 0, pos = 0;
  for (const [t, on] of runs) {
    if (on && first < 0) { first = pos; firstEnd = pos + t.length; }
    for (let k = 0; k < t.length; k++) inMark.push(on);
    pos += t.length;
  }
  if (first < 0) first = 0;
  const cut = (k) => text[k] === ' ' && !inMark[k];
  const room = Math.max(0, max - (firstEnd - first));
  let start = first, end = firstEnd;
  if (room > 0) {
    // Up to 40 characters before a mark far in (all of them when it is
    // near the start), from a space; the rest of the room after it.
    start = first - Math.min(first > 50 ? 40 : first, room);
    if (start > 0) {
      let k = start;
      while (k < first && !cut(k)) k++;
      start = k < first ? k + 1 : first;
    }
    end = Math.min(text.length, firstEnd + room - (first - start));
    if (end < text.length) {
      let k = end;
      while (k >= firstEnd && !cut(k)) k--;
      end = k >= firstEnd ? k : firstEnd;
    }
  }
  const out = [];
  pos = 0;
  for (const [t, on] of runs) {
    const a = Math.max(start, pos), b = Math.min(end, pos + t.length);
    if (b > a) out.push([t.slice(a - pos, b - pos), on]);
    pos += t.length;
  }
  if (start > 0) out.unshift(['…', false]);
  if (end < text.length) out.push(['…', false]);
  return out;
}

const lineCount = (code) => String(code).replace(/\n+$/, '').split('\n').length;
const fileName = (f) => String(f?.filename ?? f?.name ?? 'attachment');
const linkHost = (u) => { try { return new URL(u).host || u; } catch { return u; } };
// The code blocks (also inside quotes); a spoiler is never looked into.
const codeBlocks = (blocks) => blocks.flatMap((b) => (b.type === 'code' ? [b] : b.type === 'quote' || b.type === 'details' ? codeBlocks(b.children) : []));

// The card's metadata from the host's summary of the message (WP5 host
// contract: `summary` on each result), the same words summarize() gives;
// null when the reply has none (an older host), or it is not valid.
const tally = (n) => Number.isSafeInteger(n) && n >= 0;
const named = (s) => (typeof s === 'string' && s.length && s.length <= 255 ? s : null);
export function hostMeta(s) {
  if (!s || typeof s !== 'object' || ![s.code_blocks, s.code_lines, s.images, s.files, s.links].every(tally)) return null;
  const meta = [];
  if (s.code_blocks) meta.push(['codei', (s.code_blocks === 1 ? 'code block' : s.code_blocks + ' code blocks') + ' · ' + s.code_lines + (s.code_lines === 1 ? ' line' : ' lines')]);
  if (s.images) meta.push(['image', s.images === 1 ? 'image · ' + (named(s.image_name) ?? 'attachment') : s.images + ' images']);
  if (s.files) meta.push(['file', s.files === 1 ? 'file · ' + (named(s.file_name) ?? 'attachment') : s.files + ' files']);
  if (s.links) meta.push(['link', s.links === 1 ? 'link · ' + (named(s.link_host) ?? 'link') : s.links + ' links']);
  return meta;
}

/** What a card says of a stored message besides the host's excerpt: `meta`
 *  (`[symbol, words]` for its code, images, files and links). */
export function summarize(m) {
  const blocks = parseMarkdown(String(m?.body ?? ''));
  const meta = [];
  const code = codeBlocks(blocks);
  if (code.length) {
    const lines = code.reduce((n, b) => n + lineCount(b.text ?? ''), 0);
    meta.push(['codei', (code.length === 1 ? 'code block' : code.length + ' code blocks') + ' · ' + lines + (lines === 1 ? ' line' : ' lines')]);
  }
  const files = Array.isArray(m?.attachments) ? m.attachments : [];
  const images = files.filter((x) => x?.inline || String(x?.content_type ?? x?.type ?? '').startsWith('image/'));
  const others = files.filter((x) => !images.includes(x));
  if (images.length) meta.push(['image', images.length === 1 ? 'image · ' + fileName(images[0]) : images.length + ' images']);
  if (others.length) meta.push(['file', others.length === 1 ? 'file · ' + fileName(others[0]) : others.length + ' files']);
  const links = visibleLinks(blocks);
  if (links.length) meta.push(['link', links.length === 1 ? 'link · ' + linkHost(links[0]) : links.length + ' links']);
  return { meta };
}

export class MessageSearch {
  // ctx: store(), locked(), profile(), serverName(), channels() → [{id, name,
  // kind: 'text'|'voice'|'dm', private}], members() → [{id, name}],
  // memberName(id), avatar(id, name), readable(id), current() → the open
  // channel's id, show(c, seq, live, terms, root) → 'shown'|'missing'|'gone'|'moved'
  // (live(): still the result wanted; root: a reply's thread root, work
  // package 6), openThread(c, root, seq) → whether the thread pane opened
  // on that reply, place(), restore(place), signIn().
  // The page calls synced(c, detail) for every committed history change
  // (the store's 'synced').
  constructor(ctx) {
    this.ctx = ctx;
    this.open = false;
    this.chips = [];
    this.text = '';
    this.order = 'newest';
    this.owner = null;
    this.results = [];
    this.cursor = null;
    this.indexing = false;
    this.state = 'idle';
    this.active = -1;
    this.shown = null;
    this.place = null;
    this.returnFocus = null;
    this.epoch = 0;
    this.request = 0;
    this.dropped = new Map();
    this.dropGen = 0;
    this.autoPages = 0;
    // A run again (refresh) fills in to `refill` results, in pages kept in
    // `refilled` until it has them; `paging`: a next page on its way (Load
    // more, or scrolling to the end); `ranQ`: the query the results are for
    // (words, filters, order: taken when it ran, never from the field
    // since), which every next page and run again asks with; `ranQuery`:
    // its key.
    this.refill = 0;
    this.refilled = null;
    this.paging = false;
    this.ranQ = null;
    this.ranQuery = null;
    this.suggest = [];
    this.suggestAt = -1;
    this.timer = 0;
    // The search's phase, one at a time:
    // - 'closed': not open (also while Esc puts the place back);
    // - 'idle': open, no result on its way into the feed;
    // - 'picking': a result on its way into the feed (`showing`, the
    //   ticket of the one picked last; earlier picks no longer move it);
    // - 'landing': Enter while picking: search closes when that pick lands,
    //   at the result; if it could not be loaded, search stays open and
    //   says so. Esc cancels it and closes at once; the selection going
    //   (deselect) cancels it and search stays open.
    // idle → picking (pick) → idle (it lands); picking → landing (Enter) →
    // closed (it lands) or idle (it could not be loaded); idle with a result
    // not loaded → landing (Enter: asked for again); idle, picking, landing → closed (Esc, a lock);
    // picking, landing → idle (deselect); idle → closed (Enter on a shown
    // result).
    this.phase = 'closed';
    this.showing = 0;
    this.missing = false;
    // The search on its way ({ id, truths }: the host's word on rows since
    // it was asked for, applied to its reply), and whether to run once more
    // after it (followUp: changes meanwhile). One request is on the wire at
    // a time, whatever asked for it (a new query, a refresh, a page): the
    // next waits in `queued` (the latest wins) until it is answered.
    this.pending = null;
    this.followUp = false;
    this.queued = null;
    this.flying = false;
    // The host's retention ({ ttl, offset }) and the timer that takes
    // expired results out.
    this.expiry = null;
    this.expiryTimer = 0;
    // Results' messages as this device keeps them (message id and version →
    // summarize(), see card()); they go with the results.
    this.detail = new Map();
    this.looking = false;
    this.lookAgain = false;
    // The row of the result shown, watched in the feed: "In view" while
    // it is on screen there.
    this.watched = null;
    this.seen = false;
    this.viewWatch = null;
    this.build();
    window.addEventListener('noise:search', (e) => { e.preventDefault(); this.show(); });
    window.addEventListener('noise:layout', () => this.layout());
    // A drawer or the sheet opened or closed over the feed: In view again.
    window.addEventListener('noise:covered', () => this.measure());
    // Offline: what was found goes, and any reply on its way; the query
    // stays and runs again once back online.
    window.addEventListener('online', () => { if (this.open) this.run(); });
    window.addEventListener('offline', () => this.offline());
    // "In view" follows the feed: a row that leaves it (evicted, deleted,
    // another channel drawn) takes the tag with it.
    this.feedWatch = new MutationObserver(() => this.markResult());
    document.addEventListener('keydown', (e) => {
      if (!this.open || e.key !== 'Escape' || e.defaultPrevented || e.isComposing) return;
      // A dialog or menu over everything takes its own Esc.
      if (document.body.dataset.cover === 'nav' || document.querySelector('dialog[open], :popover-open')) return;
      e.preventDefault();
      this.close(false);
    });
  }

  /** True while search is open: the feed is covered (app.mjs overlayOpen). */
  covers() {
    return this.open;
  }

  /** Does search follow channel `c`'s history (a result there, or a search
   *  on its way)? The page syncs it on each of its chat events, so results
   *  follow the host there as an open channel does. */
  follows(c) {
    return this.open && (!!this.pending || !!this.queued || this.results.some((r) => r.channel_id === c));
  }

  build() {
    // Keep the same field in the pane at every width, including the phone sheet.
    this.box = el('div', 'search-box');
    this.box.setAttribute('role', 'search');
    this.input = el('input', 'search-input');
    Object.assign(this.input, { type: 'search', id: 'search-input', autocomplete: 'off', spellcheck: false, placeholder: 'Search messages' });
    this.input.setAttribute('role', 'combobox');
    this.input.setAttribute('aria-label', 'Search messages');
    this.input.setAttribute('aria-autocomplete', 'list');
    this.input.setAttribute('aria-expanded', 'false');
    this.input.setAttribute('aria-controls', 'search-suggest search-results');
    this.input.setAttribute('aria-describedby', 'search-hint');
    this.input.dataset.ctl = 'search:input';
    this.input.maxLength = 200;
    this.list = el('div', 'search-suggest');
    this.list.id = 'search-suggest';
    this.list.setAttribute('role', 'listbox');
    this.list.setAttribute('aria-label', 'Filters');
    this.list.hidden = true;
    this.box.append(icon('search', 0, 'xs'), this.input, this.list);
    this.input.addEventListener('input', () => this.typed());
    this.input.addEventListener('keydown', (e) => this.keys(e));
    this.input.addEventListener('blur', () => setTimeout(() => {
      if (!this.box.contains(document.activeElement)) this.closeSuggest();
    }, 0));
    this.box.addEventListener('pointerdown', (e) => { if (e.target === this.box) { e.preventDefault(); this.input.focus(); } });

    // The results pane, where the members pane is.
    this.pane = el('aside', 'searchpane');
    this.pane.id = 'search-pane';
    this.pane.setAttribute('aria-label', 'Search results');
    this.pane.hidden = true;
    const head = el('header', 'res-h');
    this.count = el('h2', 'res-count');
    this.count.id = 'search-count';
    this.orderBtn = button('chip res-order', 'Sort order');
    this.orderBtn.dataset.ctl = 'search:order';
    this.orderBtn.onclick = () => { this.order = this.order === 'newest' ? 'oldest' : 'newest'; this.run(); };
    const closeBtn = button('icon-button res-close', 'Close search');
    closeBtn.dataset.ctl = 'search:close';
    hintTitle(closeBtn, 'Close search', 'Esc');
    closeBtn.append(icon('x', 0, 's'));
    closeBtn.onclick = () => this.close(false);
    head.append(this.count, this.orderBtn, closeBtn);
    this.boxSlot = el('div', 'res-box');
    this.boxSlot.append(this.box);
    this.filters = el('div', 'fchips');
    this.filters.setAttribute('role', 'group');
    this.filters.setAttribute('aria-label', 'Filters');
    this.body = el('div', 'res-list');
    this.body.id = 'search-results';
    this.body.setAttribute('role', 'listbox');
    this.body.setAttribute('aria-label', 'Results');
    this.body.dataset.ctl = 'search:results';
    this.body.tabIndex = 0;
    // The list's keys are the results' (↑ ↓ Home End Enter); a control
    // inside it (Load more, Retry, Sign in again) keeps its own (Enter and
    // Space activate it).
    this.body.addEventListener('keydown', (e) => {
      if (e.target !== this.body && e.target.closest?.('button, a[href], input, textarea, select, [contenteditable]')) return;
      this.keys(e);
    });
    this.body.addEventListener('scroll', () => {
      if (this.body.scrollTop + this.body.clientHeight > this.body.scrollHeight - 80) this.more();
    }, { passive: true });
    this.note = el('p', 'res-note');
    this.note.id = 'search-hint';
    this.note.setAttribute('role', 'status');
    const foot = this.foot = el('footer', 'rfoot');
    const hint = (keys, text) => { const s = el('span'); s.append(...keys.map(kbd), document.createTextNode(text)); return s; };
    foot.append(hint(['↑', '↓'], 'next result'), hint(['Enter'], 'stay here'), hint(['Esc'], 'back'));
    this.pane.append(head, this.boxSlot, this.filters, this.note, this.body, foot);
    // The phone's sheet is modal: what it covers is inert (the page's
    // ctx.covered), and Tab goes round inside it.
    this.pane.addEventListener('keydown', (e) => {
      if (e.key !== 'Tab' || e.defaultPrevented || !this.sheet()) return;
      const list = [...this.pane.querySelectorAll('button, input, [tabindex]')].filter((x) => x.tabIndex >= 0 && !x.disabled && x.checkVisibility?.());
      if (!list.length) return;
      const first = list[0], last = list[list.length - 1];
      const at = document.activeElement;
      if (e.shiftKey ? at === first || !this.pane.contains(at) : at === last) {
        e.preventDefault();
        (e.shiftKey ? last : first).focus();
      }
    });

    // The feed's bar while it shows a result. On a phone the sheet steps
    // aside for it and focus comes here: its keys are the results' (↑ ↓
    // the next result, Enter stays there, Esc goes back).
    this.bar = el('div', 'ctxbar');
    this.bar.id = 'search-ctxbar';
    this.bar.setAttribute('role', 'group');
    this.bar.setAttribute('aria-label', 'Search result');
    this.bar.tabIndex = -1;
    this.bar.dataset.ctl = 'search:bar';
    this.bar.hidden = true;
    this.barText = el('span', 'cx-t');
    this.barText.setAttribute('role', 'status');
    // Its parts, built once and patched in place (a redraw never replaces
    // the control focus is on): the phone's paging controls, or the keys.
    this.barIcon = icon('search', 0, 'xs');
    this.barSp = el('span', 'sp');
    this.barResults = button('ub-btn', 'Results');
    this.barResults.append(icon('search', 0, 's'), el('span', '', 'Results'));
    this.barResults.dataset.ctl = 'search:bar-results';
    this.barResults.onclick = () => { this.setView(false); this.input.focus({ preventScroll: true }); };
    this.barBack = button('ub-btn is-ghost', 'Close search');
    this.barBack.append(icon('x', 0, 's'));
    this.barBack.dataset.ctl = 'search:bar-back';
    this.barBack.onclick = () => this.close(false);
    const stepper = (name, glyph, delta) => {
      const b = button('ub-btn is-ghost', name + ' result');
      b.append(icon(glyph, 0, 's'));
      b.dataset.ctl = 'search:bar-' + name.toLowerCase();
      b.onclick = () => { if (b.getAttribute('aria-disabled') !== 'true') this.step(delta); };
      return b;
    };
    this.prevResult = stepper('Previous', 'left', -1);
    this.nextResult = stepper('Next', 'right', 1);
    this.barNext = el('span', 'cx-k');
    this.barNext.append(kbd('↓'), el('span', 'cx-label', ' next result'));
    this.barDv = el('span', 'dv');
    this.barEsc = el('span', 'cx-k');
    this.barEscText = el('span', 'cx-label');
    this.barEsc.append(kbd('Esc'), this.barEscText);
    this.bar.addEventListener('keydown', (e) => {
      if (e.target !== this.bar && !['ArrowDown', 'ArrowUp', 'Escape'].includes(e.key)) return;
      this.keys(e);
    });
  }

  /** True while the phone's sheet covers the conversation (narrow, phone:
   *  the results shown, not stepped aside for a result). */
  sheet() {
    return this.open && !this.pane.hidden && ['narrow', 'phone'].includes(document.body.dataset.layout) && document.body.dataset.searchView !== 'feed';
  }

  // The sheet steps aside for a result (`feed`) or comes back; the page
  // makes what it covers inert, or not.
  setView(feed) {
    if (feed) document.body.dataset.searchView = 'feed';
    else delete document.body.dataset.searchView;
    this.ctx.covered?.();
    this.measure();
  }

  mount() {
    if (this.pane.isConnected) return;
    const people = document.getElementById('people');
    people?.after(this.pane);
    const wrap = document.getElementById('feed-wrap');
    wrap?.before(this.bar);
    const feed = document.getElementById('feed');
    if (feed) this.feedWatch.observe(feed, { childList: true });
    this.layout();
  }

  // Only the context bar changes controls on a layout change.
  // Into a phone's sheet: a result shown in context stays shown (the sheet
  // stepped aside, the bar's paging controls); otherwise the sheet opens.
  // Focus that the change covered or moved goes to the bar's Results, or
  // the sheet's field.
  layout() {
    if (!this.pane.isConnected) return;
    const phone = ['narrow', 'phone'].includes(document.body.dataset.layout);
    const was = this.lastLayout;
    this.lastLayout = document.body.dataset.layout;
    if (this.open && phone && !['narrow', 'phone'].includes(was)) {
      if (this.shown && this.active >= 0) document.body.dataset.searchView = 'feed';
      else delete document.body.dataset.searchView;
    }
    if (this.open) this.ctx.covered?.();
    const inBar = this.bar.contains(document.activeElement);
    if (this.open) this.drawBar();
    if (this.open && !phone && inBar) this.input.focus({ preventScroll: true });
    if (this.open && phone) {
      const at = document.activeElement;
      if (!usable(at) || at === document.body) {
        (document.body.dataset.searchView === 'feed' ? [this.barResults, this.bar, this.input] : [this.input]).find(usable)?.focus({ preventScroll: true });
      }
    }
    this.measure();
  }

  // ------------------------------------------------------------ open/close

  show() {
    this.mount();
    // The query belongs to the profile that typed it.
    const owner = this.ctx.profile();
    if (owner !== this.owner) {
      this.owner = owner;
      this.chips = [];
      this.text = this.input.value = '';
    }
    // An in: chip for a channel this page may no longer read goes.
    this.chips = this.chips.filter((c) => c.kind !== 'in' || this.ctx.readable(c.value));
    // One active surface: a popover, a picker or a drawer open closes first,
    // also when search is open already under it (Ctrl F reaches the field).
    this.ctx.opening?.();
    if (!this.open) {
      this.open = true;
      this.phase = 'idle';
      this.returnFocus = document.activeElement;
      document.body.dataset.search = 'open';
      this.pane.hidden = false;
      this.box.classList.add('is-active');
      this.run();
    }
    this.setView(false);
    this.drawTokens();
    this.input.focus();
    this.input.select();
  }

  // Enter (`stay`): close and stay at the result, focused. Esc: close and go
  // back to where you were. The query stays for next time; results do not.
  // Enter on a result still on its way does not close here: it waits for
  // it ('landing', see the constructor), and the pick closes once landed.
  async close(stay) {
    if (!this.open || this.phase === 'closed') return;
    // A result still on its way is cancelled with its context request (Esc,
    // also while landing); Enter comes here only once nothing is on its way.
    this.cancelPick();
    this.phase = 'closed';
    clearTimeout(this.timer);
    const place = this.place, shown = this.shown, back = this.returnFocus, missing = this.missing;
    // Going back happens while search still covers the feed, so returning
    // to a channel reads nothing (WP4: closing reads nothing by itself).
    // The place is put back once more when the pane has gone (`settle`):
    // the feed's width, and so its rows' heights, change with it.
    const settle = !stay && place ? await this.ctx.restore(place) : null;
    // A lock or sign-out meanwhile (reset) already closed it.
    if (!this.open) return;
    this.open = false;
    this.epoch++;
    this.request++;
    this.pending = null;
    this.followUp = false;
    this.queued = null;
    delete document.body.dataset.search;
    this.pane.hidden = true;
    this.setView(false);
    this.box.classList.remove('is-active');
    this.closeSuggest();
    this.clearResults();
    this.place = null;
    this.drawTokens();
    if (typeof settle === 'function') settle();
    // A result in a thread: its pane opens on the reply (focus goes there).
    if (stay && shown?.root != null && !missing && this.ctx.openThread?.(shown.channel, shown.root, shown.seq)) return;
    if (stay && shown) {
      const row = document.querySelector('#feed [data-seq="' + (shown.root ?? shown.seq) + '"]');
      if (row) { row.focus({ preventScroll: true }); return; }
    }
    // Where it was opened from, if it can still take focus (drawn, shown,
    // not inert: a More hidden at this width counts as gone), else the
    // header's Search, else the page's order's end (the composer, ...).
    const tries = [back !== this.input ? back : null, document.getElementById('head-search'), document.getElementById('head-more')];
    if (this.ctx.focusBack) this.ctx.focusBack(tries);
    else tries.concat(document.getElementById('message')).find((t) => usable(t))?.focus({ preventScroll: true });
  }

  /** A lock, a sign-out or a removal: results, excerpts and the place go. */
  reset() {
    clearTimeout(this.timer);
    this.epoch++;
    this.request++;
    this.cancelPick();
    this.phase = 'closed';
    this.pending = null;
    this.followUp = false;
    this.queued = null;
    this.place = null;
    this.clearResults();
    if (this.open) {
      this.open = false;
      delete document.body.dataset.search;
      this.pane.hidden = true;
      this.setView(false);
      this.box.classList.remove('is-active');
      this.closeSuggest();
      this.drawTokens();
    }
  }

  /** Channel `c` can no longer be read here: its results, its in: chip and
   *  its suggestion leave at once. */
  dropChannel(c) {
    this.dropped.set(c, ++this.dropGen);
    for (const [k, d] of this.detail) if (d.channel === c) this.detail.delete(k);
    const before = this.results.length;
    const active = this.results[this.active];
    this.results = this.results.filter((r) => r.channel_id !== c);
    if (this.refilled) this.refilled = this.refilled.filter((r) => r.channel_id !== c);
    this.active = active ? this.results.indexOf(active) : -1;
    if (this.active < 0) this.deselect();
    else if (this.shown?.channel === c) this.shown = null;
    if (this.place?.channel === c) this.place = null;
    const chips = this.chips.length;
    this.chips = this.chips.filter((x) => x.kind !== 'in' || x.value !== c);
    if (chips !== this.chips.length) {
      this.drawTokens();
      if (this.open) this.run();
    }
    if (!this.list.hidden) this.suggestFor();
    if (before !== this.results.length || this.open) this.draw();
  }

  /** The host's word on channel `c`'s rows (the store's 'synced':
   *  `host` seq → the row as the host has it now, or null when deleted or
   *  expired; `complete`: rows it leaves out are gone; `evicted`: this
   *  device dropped its copies, not a change). A result whose message was
   *  edited shows nothing of its old text from now on and the search runs
   *  again (keeping the result shown); a deleted or expired one goes. A
   *  search on its way gets the same applied to its reply. */
  synced(c, { host = null, complete = false, retention = null } = {}) {
    if (retention && 'secs' in retention) this.policy(retention);
    if (!this.open || (!host?.size && !complete)) return;
    const truth = { c, host: host ?? new Map(), complete };
    const before = this.results.length;
    const active = this.results[this.active];
    const stale = this.apply(this.results, truth);
    this.results = this.results.filter((r) => !r.gone);
    // The pages of a run again filling in take it too.
    if (this.refilled) { this.apply(this.refilled, truth); this.refilled = this.refilled.filter((r) => !r.gone); }
    this.active = active && !active.gone ? this.results.indexOf(active) : -1;
    if (this.active < 0) this.deselect();
    // A search on its way may carry the old words of a message edited
    // meanwhile, or one deleted since: its reply gets this too, and one
    // more run follows it.
    let again = stale;
    if (this.pending) {
      this.pending.truths.push(truth);
      if ([...truth.host.values()].some((m) => !m || m.edited_at_ms != null) || complete) again = true;
    }
    if (stale || before !== this.results.length) this.draw();
    if (again) this.refresh();
  }

  // One truth (synced) on a list of results: a result gone from the host is
  // marked `gone`, an edited one loses its excerpt (`stale`). True if one
  // went stale.
  apply(list, { c, host, complete }) {
    let stale = false;
    for (const r of list) {
      if (r.channel_id !== c) continue;
      if (!host.has(r.seq)) { if (complete) r.gone = true; continue; }
      const m = host.get(r.seq);
      if (!m || m.message_id !== r.message_id || m.kind) { r.gone = true; continue; }
      if ((m.edited_at_ms ?? null) !== (r.edited_at_ms ?? null)) {
        r.edited_at_ms = m.edited_at_ms ?? null;
        r.excerpt = [];
        r.stale = stale = true;
      }
    }
    return stale;
  }

  // The host's retention (from a search reply or a sync): results whose
  // message has expired go, on the host's clock.
  policy({ secs, offset = null }, now = Date.now()) {
    const ttl = Number.isFinite(secs) ? secs : null;
    this.expiry = ttl == null ? null : { ttl, offset: Number.isFinite(offset) ? offset : this.expiry?.offset ?? 0 };
    this.expire(now);
  }

  expire(now = Date.now()) {
    clearTimeout(this.expiryTimer);
    this.expiryTimer = 0;
    const e = this.expiry;
    if (!e || !this.results.length) return;
    const ends = (r) => r.created_at_ms + e.ttl * 1000 + e.offset;
    const active = this.results[this.active];
    const kept = this.results.filter((r) => ends(r) > now);
    if (kept.length !== this.results.length) {
      this.results = kept;
      this.active = active ? kept.indexOf(active) : -1;
      if (this.active < 0) this.deselect();
      this.draw();
    }
    if (!kept.length) return;
    const next = Math.min(...kept.map(ends));
    this.expiryTimer = setTimeout(() => this.expire(), Math.min(2 ** 31 - 1, Math.max(0, next - now + 1)));
  }

  // The connection went: results and replies on their way go, the query
  // stays (online runs it again).
  offline() {
    if (!this.open) return;
    clearTimeout(this.timer);
    this.request++;
    this.pending = null;
    this.followUp = false;
    this.queued = null;
    this.clearResults();
    this.state = 'offline';
    this.draw();
  }

  clearResults() {
    clearTimeout(this.expiryTimer);
    this.expiryTimer = 0;
    this.results = [];
    this.cursor = null;
    this.refill = 0;
    this.refilled = null;
    this.paging = false;
    this.ranQ = null;
    this.ranQuery = null;
    this.indexing = false;
    this.state = 'idle';
    this.deselect();
    this.body.replaceChildren();
    this.note.textContent = '';
    this.count.textContent = '';
    this.bar.hidden = true;
    if (this.bar.firstChild) this.bar.replaceChildren();
    this.detail.clear();
    this.watchRow(null);
    this.input.removeAttribute('aria-activedescendant');
    this.body.removeAttribute('aria-activedescendant');
  }

  // ------------------------------------------------------------ typing

  typed() {
    this.text = this.input.value;
    // A finished token (followed by a space) becomes a chip when it names
    // exactly one thing.
    const m = /(^|\s)(from|in|has|during):(\S+)\s$/i.exec(this.input.value);
    if (m) {
      const chip = this.resolve(m[2].toLowerCase(), m[3]);
      if (chip) {
        this.input.value = this.input.value.slice(0, m.index + m[1].length);
        this.addChip(chip);
        return;
      }
    }
    this.suggestFor();
    this.schedule();
  }

  // The word at the caret, and the filter it is typing (if any).
  word() {
    const v = this.input.value, at = this.input.selectionStart ?? v.length;
    const start = v.lastIndexOf(' ', at - 1) + 1;
    const w = v.slice(start, at);
    const m = /^(from|in|has|during):(.*)$/i.exec(w);
    return { start, end: at, word: w, kind: m ? m[1].toLowerCase() : null, rest: m ? m[2] : '' };
  }

  options(kind, rest) {
    const q = rest.toLowerCase();
    if (kind === 'from') {
      return this.ctx.members().filter((m) => m.name.toLowerCase().includes(q)).slice(0, 8)
        .map((m) => ({ chip: { kind, value: m.id, label: m.name }, text: m.name, sub: 'member' }));
    }
    if (kind === 'in') {
      return this.ctx.channels().filter((c) => this.ctx.readable(c.id) && c.name.toLowerCase().includes(q)).slice(0, 8)
        .map((c) => ({ chip: { kind, value: c.id, label: (c.kind === 'dm' ? '@' : '#') + c.name }, text: (c.kind === 'dm' ? '@' : '#') + c.name, sub: c.kind === 'dm' ? 'direct message' : c.kind === 'voice' ? 'voice room chat' : c.private ? 'private channel' : 'channel' }));
    }
    if (kind === 'has') {
      return HAS.filter(([v]) => v.startsWith(q) && !this.chips.some((c) => c.kind === 'has' && c.value === v))
        .map(([v, sym, label]) => ({ chip: { kind, value: v, label: v }, text: label, sub: 'has:' + v, icon: sym }));
    }
    const words = ['today', 'yesterday', 'week', 'month'].filter((w) => w.startsWith(q))
      .map((w) => ({ chip: { kind, value: parseDuring(w), label: w }, text: w, sub: w === 'week' ? 'last 7 days' : w === 'month' ? 'last 30 days' : '' }));
    const typed = q && !words.length ? parseDuring(q) : null;
    if (typed) words.push({ chip: { kind, value: typed, label: typed.label }, text: typed.label, sub: 'date' });
    if (!q) words.push({ hint: true, text: '2026-12-01, 2026-12 or 2026-11-01..2026-11-30', sub: 'or type a date' });
    return words;
  }

  resolve(kind, rest) {
    const list = this.options(kind, rest).filter((o) => o.chip);
    const exact = list.filter((o) => String(o.chip.label).replace(/^[#@]/, '').toLowerCase() === rest.toLowerCase().replace(/^[#@]/, ''));
    if (exact.length === 1) return exact[0].chip;
    return list.length === 1 && kind !== 'from' && kind !== 'in' ? list[0].chip : null;
  }

  suggestFor() {
    const w = this.word();
    if (w.kind) this.openSuggest(this.options(w.kind, w.rest));
    else if (!this.input.value.trim()) {
      // An empty field lists the filters, like the dashed chips.
      this.openSuggest(KINDS.filter((k) => this.canAdd(k, true)).map((k) => ({ keyword: k, text: k + ':', sub: HINTS[k] })));
    } else this.closeSuggest();
  }

  openSuggest(items) {
    this.suggest = items;
    this.suggestAt = items.findIndex((i) => !i.hint);
    if (!items.length) return this.closeSuggest();
    this.list.replaceChildren(...items.map((item, i) => {
      const o = el('div', 'sg' + (item.hint ? ' is-hint' : ''));
      o.id = 'search-sg-' + i;
      o.setAttribute('role', 'option');
      if (item.hint) o.setAttribute('aria-disabled', 'true');
      if (item.icon) o.append(icon(item.icon, 0, 'xs'));
      o.append(el('span', 'sg-t', item.text));
      if (item.sub) o.append(el('small', 'sg-s', item.sub));
      o.addEventListener('pointerdown', (e) => e.preventDefault());
      o.onclick = () => { if (!item.hint) this.accept(i); };
      return o;
    }));
    this.list.hidden = false;
    this.input.setAttribute('aria-expanded', 'true');
    this.markSuggest();
  }

  markSuggest() {
    [...this.list.children].forEach((o, i) => o.setAttribute('aria-selected', String(i === this.suggestAt)));
    if (this.suggestAt >= 0) this.input.setAttribute('aria-activedescendant', 'search-sg-' + this.suggestAt);
    else this.input.removeAttribute('aria-activedescendant');
  }

  closeSuggest() {
    this.suggest = [];
    this.suggestAt = -1;
    this.list.hidden = true;
    this.list.replaceChildren();
    this.input.setAttribute('aria-expanded', 'false');
    this.markResult();
  }

  accept(i) {
    const item = this.suggest[i];
    if (!item || item.hint) return;
    const w = this.word();
    const v = this.input.value;
    if (item.keyword) {
      this.input.value = v.slice(0, w.start) + item.keyword + ':' + v.slice(w.end);
      const at = w.start + item.keyword.length + 1;
      this.input.setSelectionRange(at, at);
      this.text = this.input.value;
      this.suggestFor();
      return;
    }
    this.input.value = (v.slice(0, w.start) + v.slice(w.end)).replace(/\s{2,}/g, ' ');
    this.input.setSelectionRange(w.start, w.start);
    this.addChip(item.chip);
  }

  // has: takes several kinds when typed; its dashed chip shows until one is set.
  canAdd(kind, typed = false) {
    const has = this.chips.filter((c) => c.kind === 'has').length;
    return kind === 'has' ? has < (typed ? HAS.length : 1) : !this.chips.some((c) => c.kind === kind);
  }

  addChip(chip) {
    // One from:, in: and during:; has: once per kind.
    this.chips = this.chips.filter((c) => c.kind !== chip.kind || (chip.kind === 'has' && c.value !== chip.value));
    this.chips.push(chip);
    this.text = this.input.value;
    this.closeSuggest();
    this.drawTokens();
    this.run();
    this.input.focus();
  }

  removeChip(chip) {
    this.chips = this.chips.filter((c) => c !== chip);
    this.drawTokens();
    this.run();
  }

  // Removable filter chips and dashed suggestions below the field.
  // Every redraw of search's controls keeps focus where it was: on the same
  // control, else found again by its key (`data-ctl`), else on the bar or
  // the results (where it was in them), else the field. Never the page body.
  keepFocus(redraw) {
    const at = document.activeElement;
    const roots = [this.box, this.pane, this.bar];
    const mine = !!at && at !== document.body && roots.some((r) => r.contains(at));
    const key = mine ? at.dataset?.ctl ?? null : null;
    redraw();
    const now = document.activeElement;
    if (!mine || (now && now !== document.body && now.isConnected)) return;
    const again = key ? roots.map((r) => (r.matches(`[data-ctl="${CSS.escape(key)}"]`) ? r : r.querySelector(`[data-ctl="${CSS.escape(key)}"]`))).find(usable) : null;
    const near = this.bar.contains(at) || at === this.bar ? this.bar : this.body;
    [again, near, this.input].find(usable)?.focus({ preventScroll: true });
  }

  drawTokens() {
    this.keepFocus(() => this.drawTokensNow());
  }

  drawTokensNow() {
    const chips = this.chips.map((c) => {
      const b = button('fchip', 'Remove filter ' + c.kind + ': ' + c.label);
      b.dataset.ctl = 'search:chip:' + c.kind + ':' + c.label;
      b.append(el('span', '', c.kind + ': ' + c.label), icon('x', 0, 'xs'));
      b.onclick = () => { this.removeChip(c); this.input.focus(); };
      return b;
    });
    const adds = KINDS.filter((k) => this.canAdd(k)).map((k) => {
      const b = button('fchip add', 'Add a ' + k + ': filter', '+ ' + k + ':');
      b.dataset.ctl = 'search:add:' + k;
      b.onclick = () => {
        const v = this.input.value;
        this.input.value = v + (v && !/\s$/.test(v) ? ' ' : '') + k + ':';
        this.input.focus();
        this.input.setSelectionRange(this.input.value.length, this.input.value.length);
        this.text = this.input.value;
        this.suggestFor();
      };
      return b;
    });
    this.filters.replaceChildren(...chips, ...adds);
  }

  keys(e) {
    if (e.isComposing) return;
    const suggesting = !this.list.hidden && this.suggest.length && e.currentTarget === this.input;
    if (suggesting && ['ArrowDown', 'ArrowUp'].includes(e.key)) {
      e.preventDefault();
      const n = this.suggest.length;
      let at = this.suggestAt;
      do at = (at + (e.key === 'ArrowDown' ? 1 : -1) + n) % n; while (this.suggest[at]?.hint && at !== this.suggestAt);
      this.suggestAt = at;
      this.markSuggest();
      return;
    }
    if (suggesting && (e.key === 'Enter' || (e.key === 'Tab' && !e.shiftKey)) && this.suggestAt >= 0) {
      e.preventDefault();
      this.accept(this.suggestAt);
      return;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      if (suggesting) this.closeSuggest();
      else this.close(false);
      return;
    }
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      this.step(e.key === 'ArrowDown' ? 1 : -1);
      return;
    }
    if ((e.key === 'Home' || e.key === 'End') && e.currentTarget === this.body) {
      e.preventDefault();
      this.pick(e.key === 'Home' ? 0 : this.results.length - 1);
      return;
    }
    if (e.key === 'Enter') {
      e.preventDefault();
      if (this.active >= 0 && (this.phase !== 'idle' || this.shown)) this.land(this.active);
      // In the field: run now. In the list with nothing selected: nothing
      // (never page one again over pages loaded).
      else if (e.currentTarget !== this.body) { clearTimeout(this.timer); this.run(); }
      return;
    }
    if (e.key === 'Backspace' && e.currentTarget === this.input && this.input.selectionStart === 0 && this.input.selectionEnd === 0 && this.chips.length) {
      e.preventDefault();
      this.removeChip(this.chips[this.chips.length - 1]);
    }
  }

  // ------------------------------------------------------------ searching

  schedule() {
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.run(), DEBOUNCE_MS);
  }

  // A fresh search: results so far go (a channel switch they caused stays
  // until Esc), and so does a reply on its way for what was typed before;
  // this one is sent once that is answered (send: one at a time).
  run() {
    clearTimeout(this.timer);
    if (!this.open) return;
    // The query the results are for, asked for again (typed the same, Enter
    // in the field, the debounce after a pick): a run again, which keeps the
    // result selected (by identity) and the pages loaded.
    const again = hostQuery(this.input.value, this.chips, this.order);
    if (again && this.results.length && this.ranQuery === queryKey(again) && ['done', 'loading'].includes(this.state)
      && !this.ctx.locked() && navigator.onLine) return this.refresh();
    this.request++;
    this.pending = null;
    this.followUp = false;
    this.queued = null;
    this.body.scrollTop = 0;
    this.results = [];
    this.cursor = null;
    this.deselect();
    this.autoPages = 0;
    this.refill = 0;
    this.refilled = null;
    this.paging = false;
    this.bar.hidden = true;
    const q = again;
    this.ranQ = q ? { ...q } : null;
    this.ranQuery = queryKey(q);
    if (this.ctx.locked()) this.state = 'locked';
    else if (!q) this.state = 'idle';
    else if (!navigator.onLine) this.state = 'offline';
    else {
      this.state = 'loading';
      this.send(q);
    }
    this.draw();
  }

  // The same search again (a result changed): the result shown stays shown
  // if it is still found, and as many results as were loaded load again
  // (pages that Load more brought, one landing meanwhile too). With a
  // search on its way, one more run follows it instead (however many
  // changes come meanwhile).
  refresh() {
    // A debounce on its way for the words the results are for would only
    // ask this again; one for words typed since stays, and runs them as a
    // fresh search when it is over (which drops this).
    if (queryKey(hostQuery(this.input.value, this.chips, this.order)) === this.ranQuery) clearTimeout(this.timer);
    if (!this.open) return;
    if (this.pending) { this.followUp = true; return; }
    if (!this.results.length) return this.run();
    // The search the results are for, whatever the field says meanwhile (a
    // change of words runs as a fresh search once its debounce is over).
    const q = this.ranQ;
    if (!q || this.ctx.locked() || !navigator.onLine) return this.run();
    this.autoPages = 0;
    this.refill = this.results.length;
    this.refilled = null;
    this.paging = false;
    this.state = 'loading';
    this.draw();
    // Past the first page, one more than was loaded: whether there are more
    // is known as it was (the host gives a cursor whenever a page is full).
    this.send({ ...q, limit: this.refill > PAGE ? Math.min(MOST, this.refill + 1) : PAGE });
  }

  more() {
    if (!this.open || this.state !== 'done' || this.cursor == null) return;
    // The next page of the search the results are for: its cursor belongs
    // to that query, not to whatever the field says now.
    const q = this.ranQ;
    if (!q) return;
    this.state = 'loading';
    this.paging = true;
    this.draw();
    this.send({ ...q, cursor: this.cursor }, true);
  }

  // The one way a search goes to the host: with one on the wire, this one
  // waits (replacing any that waited) and goes when that is answered.
  send(q, append = false) {
    this.queued = { q, append, epoch: this.epoch };
    if (!this.flying) this.next();
  }

  async next() {
    const job = this.queued;
    this.queued = null;
    if (!job || !this.open || job.epoch !== this.epoch) return;
    this.flying = true;
    try {
      await this.fetch(job.q, job.append);
    } finally {
      this.flying = false;
      if (this.queued) this.next();
    }
  }

  async fetch(q, append = false) {
    const store = this.ctx.store();
    const id = ++this.request, epoch = this.epoch, gen = this.dropGen;
    if (!store || this.ctx.locked()) { this.pending = null; this.state = 'locked'; this.draw(); return; }
    const pending = this.pending = { id, truths: [] };
    const at = Date.now();
    let reply;
    try {
      // Through the store's gate (offline.mjs transport): refused while the
      // session is locked or being classified.
      reply = await store.host('history', q);
    } catch (err) {
      if (id !== this.request || epoch !== this.epoch || store !== this.ctx.store()) return;
      this.pending = null;
      this.followUp = false;
      this.refill = 0;
      this.refilled = null;
      this.paging = false;
      this.state = this.ctx.locked() || err?.message === 'unauthenticated' ? 'locked' : !navigator.onLine ? 'offline' : 'error';
      this.error = err?.message === 'server_busy' ? 'The server is busy.' : 'The server didn’t answer the search.';
      this.draw();
      return;
    }
    // A newer search, a close, a lock or another session: this one is stale.
    if (id !== this.request || epoch !== this.epoch || store !== this.ctx.store() || this.ctx.locked() || this.pending !== pending) return;
    this.pending = null;
    // A reply for another search than the one the results are for never
    // joins them (each request carries the query it was made for).
    if (queryKey(q) !== this.ranQuery) {
      this.refill = 0;
      this.refilled = null;
      this.paging = false;
      this.followUp = false;
      this.state = 'done';
      this.draw();
      return;
    }
    const list = Array.isArray(reply?.results) ? reply.results : [];
    // Channels dropped since this request went out, and any this page may
    // not show now, leave the reply; so do messages deleted since, and
    // messages edited since show no excerpt until the run that follows.
    const fresh = list.filter((r) => Number.isSafeInteger(r?.channel_id) && Number.isSafeInteger(r?.seq)
      && !((this.dropped.get(r.channel_id) ?? 0) > gen) && this.ctx.readable(r.channel_id));
    for (const truth of pending.truths) this.apply(fresh, truth);
    for (let i = fresh.length - 1; i >= 0; i--) if (fresh[i].gone) fresh.splice(i, 1);
    const cursor = Number.isSafeInteger(reply?.cursor) ? reply.cursor : null;
    let next = append ? [...this.results, ...fresh] : fresh;
    // A run again fills in to as many results as were loaded before it, page
    // by page, and replaces the results only once it has them: meanwhile
    // the results, the one selected and its bar stay as they were. Changes
    // that came meanwhile start it again from those.
    if (this.refill) {
      const got = append ? [...(this.refilled ?? []), ...fresh] : fresh;
      // Short of them while the host has more (an empty page with a cursor
      // too: it stopped at its scan cap): the next page. Never a part swapped in.
      if (got.length < this.refill && cursor != null) {
        if (this.followUp) {
          this.followUp = false;
          this.refill = 0;
          this.refilled = null;
          this.state = 'done';
          this.refresh();
        } else {
          this.refilled = got;
          this.send({ ...q, cursor }, true);
        }
        return;
      }
      this.refill = 0;
      this.refilled = null;
      next = got;
    }
    this.paging = false;
    // Grouped by channel (mockup), each group in the order asked for; a later
    // page's results join their channel's group. The result selected now
    // (what the feed shows, not what was selected when this was asked for)
    // stays on, by identity: a refresh brings new objects.
    const current = this.results[this.active];
    this.results = grouped(next);
    this.active = current ? this.results.findIndex((r) => sameResult(r, current)) : -1;
    if (this.active < 0) this.deselect();
    // The result shown, brought again (an edit): the feed places its words
    // as the host marks them now, not as they were when it was picked.
    const now = this.results[this.active];
    if (now && now !== current && this.shown?.channel === now.channel_id && this.shown.seq === now.seq) this.ctx.retarget?.(now.channel_id, now.seq, excerptTerms(now.excerpt));
    this.cursor = cursor;
    this.indexing = !!reply?.indexing;
    this.state = 'done';
    if (Number.isFinite(reply?.server_time_ms)) this.policy({ secs: reply.retention_secs, offset: at - reply.server_time_ms });
    this.draw();
    // Changes came while it was on its way: once more, with what is shown.
    if (this.followUp) {
      this.followUp = false;
      this.refresh();
      return;
    }
    // The host stopped at its scan cap with nothing here: go on a little.
    if (!fresh.length && this.cursor != null && this.autoPages < AUTO_PAGES) {
      this.autoPages++;
      this.more();
    }
  }

  // ------------------------------------------------------------ drawing

  channelOf(id) {
    return this.ctx.channels().find((c) => c.id === id) || null;
  }

  draw() {
    this.keepFocus(() => this.drawNow());
  }

  drawNow() {
    if (!this.pane.isConnected) return;
    // Only channels this page may read now (a channel can leave the list
    // without a read state to drop).
    this.results = this.results.filter((r) => this.ctx.readable(r.channel_id));
    if (this.shown && !this.ctx.readable(this.shown.channel)) this.shown = null;
    this.active = Math.min(this.active, this.results.length - 1);
    const n = this.results.length;
    const server = this.ctx.serverName();
    this.foot.hidden = !n;
    this.count.replaceChildren();
    if (this.state === 'done' || (this.state === 'loading' && n)) {
      this.count.append(el('span', '', n + (this.cursor != null ? '+' : '') + ' result' + (n === 1 && this.cursor == null ? '' : 's') + ' '), el('small', '', 'in ' + server));
    } else this.count.textContent = 'Search';
    this.orderBtn.replaceChildren(el('span', '', this.order === 'newest' ? 'Newest' : 'Oldest'), icon(this.order === 'newest' ? 'down' : 'up', 0, 'xs'));
    this.orderBtn.title = 'Showing ' + this.order + ' first; switch order';
    this.orderBtn.setAttribute('aria-label', this.orderBtn.title);
    this.orderBtn.hidden = this.state === 'locked' || this.state === 'offline';
    const notes = {
      idle: 'Type words to find, or add a filter.',
      loading: n ? '' : 'Searching…',
      locked: 'Search needs the server, and this session is locked. Sign in again to search; channels you can read stay readable meanwhile.',
      offline: 'You’re offline. Search runs on the server, so it works again once you’re back online.',
      error: (this.error || '') + ' Try again.',
      done: !n ? (this.cursor != null ? 'Nothing in the newest messages searched so far.' : 'No messages match.') : '',
    };
    this.note.textContent = notes[this.state] || '';
    if (this.state === 'done' && this.indexing) this.note.textContent += (this.note.textContent ? ' ' : '') + 'Older messages are still being indexed.';
    this.note.hidden = !this.note.textContent;
    const rows = [];
    if (this.state === 'locked') {
      const b = button('ub-btn res-signin', '', 'Sign in again');
      b.dataset.ctl = 'search:sign-in';
      b.onclick = () => this.ctx.signIn();
      rows.push(b);
    } else if (this.state === 'error') {
      const b = button('ub-btn', '', 'Retry');
      b.dataset.ctl = 'search:retry';
      b.onclick = () => this.run();
      rows.push(b);
    }
    let group = null;
    this.results.forEach((r, i) => {
      if (r.channel_id !== group) {
        group = r.channel_id;
        rows.push(this.groupHead(r.channel_id));
      }
      rows.push(this.card(r, i));
    });
    // Whenever the host has more, a button reaches it (scrolling to the end
    // loads more too), also once the automatic pages are used up.
    const more = moreLabel(this.state, n, this.cursor);
    if (more) {
      const b = button('ub-btn res-more', '', more);
      b.dataset.ctl = 'search:more';
      b.onclick = () => { this.autoPages = 0; this.more(); };
      rows.push(b);
    } else if (this.paging && this.state === 'loading' && n) {
      // The next page on its way: the button stays (focus with it), saying so.
      const b = button('ub-btn res-more', '', 'Loading more results…');
      b.dataset.ctl = 'search:more';
      b.setAttribute('aria-disabled', 'true');
      rows.push(b);
    }
    this.body.replaceChildren(...rows);
    this.markResult();
    this.drawBar();
    this.lookUp();
  }

  // The results' messages as this device keeps them (one read for those not
  // looked up yet): their cards are drawn again from them. Only the version
  // the host found (same message, same edit); a result whose words are
  // being updated (an edit meanwhile) waits for the run that follows.
  async lookUp() {
    const store = this.ctx.store();
    if (this.looking) { this.lookAgain = true; return; }
    if (!store?.lookup || !this.open) return;
    const want = this.results.filter((r) => !r.stale && !this.detail.has(detailKey(r)));
    if (!want.length) return;
    this.looking = true;
    this.lookAgain = false;
    const epoch = this.epoch;
    let found = [];
    try { found = await store.lookup(want.map((r) => [r.channel_id, r.seq])); } catch { found = []; }
    finally { this.looking = false; }
    if (epoch !== this.epoch || store !== this.ctx.store() || !this.open || this.ctx.locked()) return;
    let drawn = false;
    want.forEach((r, i) => {
      const m = found[i];
      if (!m || m.kind || m.message_id !== r.message_id || (m.edited_at_ms ?? null) !== (r.edited_at_ms ?? null)) return;
      if (!this.ctx.readable(r.channel_id)) return;
      this.detail.set(detailKey(r), { ...summarize(m), channel: r.channel_id });
      drawn = true;
    });
    // Drawn again (which looks up what came meanwhile), or asked for again
    // while this read was on its way.
    if (drawn) this.draw();
    else if (this.lookAgain) this.lookUp();
  }

  groupHead(channelId) {
    const c = this.channelOf(channelId);
    const h = el('div', 'rgrp');
    h.setAttribute('role', 'presentation');
    h.append(icon(c?.kind === 'dm' ? 'at' : c?.kind === 'voice' ? 'vol' : c?.private ? 'lock' : 'hash', 0, 'xs'), el('span', '', c?.name || 'a channel'));
    return h;
  }

  card(r, i) {
    const name = r.author_id == null ? 'Former member' : this.ctx.memberName(r.author_id);
    const c = el('div', 'rcard');
    c.id = 'search-r-' + i;
    c.setAttribute('role', 'option');
    c.dataset.channel = String(r.channel_id);
    c.dataset.seq = String(r.seq);
    const av = this.ctx.avatar(r.author_id, name);
    const main = el('div', 'rmain');
    const head = el('div', 'mhd');
    const when = el('time', '', resultTime(r.created_at_ms));
    when.dateTime = new Date(r.created_at_ms).toISOString();
    head.append(el('b', '', name), when);
    const txt = el('div', 'txt');
    // The host's excerpt, verbatim: its words and its marks, never ones
    // worked out here (the host's reply is what was found). An edited
    // message's old words are gone until the search runs again.
    const kept = r.stale ? null : this.detail.get(detailKey(r)) ?? null;
    // The line that holds the host's first mark (R1b), in the code type
    // when the host says that mark is in code, else when the excerpt shows
    // the line inside a fence (R1c): never from what this device keeps.
    const line = r.stale ? { runs: [], code: false } : markLine(r.excerpt, r.summary?.first_mark_in_code);
    for (const [t, on] of clipRuns(line.runs)) txt.append(on ? el('mark', '', t) : document.createTextNode(t));
    txt.classList.toggle('is-code', line.code);
    if (!txt.textContent.trim()) txt.replaceChildren(el('span', 'txt-empty', r.stale ? 'Edited, updating…' : 'No text'));
    main.append(head, txt);
    // What else it holds: the host's summary (the same whatever this device
    // keeps), else the message as kept here, else the kinds the host found.
    const meta = r.stale ? [] : hostMeta(r.summary) ?? kept?.meta
      ?? HAS.filter(([v]) => Array.isArray(r.has) && r.has.includes(v)).map(([, sym, , word]) => [sym, word]);
    if (meta.length) {
      const sub = el('div', 'sst');
      for (const [sym, words] of meta) {
        const s = el('span');
        s.append(icon(sym, 0, 'xs'), document.createTextNode(words));
        sub.append(s);
      }
      main.append(sub);
    }
    c.append(av, main);
    const where = this.channelOf(r.channel_id);
    c.setAttribute('aria-label', name + ', ' + resultTime(r.created_at_ms) + ', in ' + (where?.name || 'a channel') + ': ' + txt.textContent + (meta.length ? '; ' + meta.map(([, w]) => w).join(', ') : ''));
    c.addEventListener('pointerdown', (e) => e.preventDefault());
    c.onclick = () => this.pick(i);
    c.ondblclick = () => this.land(i);
    return c;
  }

  // The result shown's row as drawn in the feed now (in its channel), or null.
  // A result in a thread shows at its root's row (the reply is in the pane).
  shownRow() {
    const s = this.shown;
    if (!s || this.active < 0 || this.ctx.current() !== s.channel) return null;
    return document.querySelector('#feed > [data-seq="' + Number(s.root ?? s.seq) + '"]');
  }

  // "In view" follows the row on screen: its visible height in the feed
  // against half of it (or half the feed, for a taller row; onScreen),
  // measured once a frame while the feed scrolls or either changes size,
  // and when the row enters or leaves the feed (an IntersectionObserver
  // rooted at it); again whenever the row is drawn anew. A tall row crosses
  // no fraction of its own height that a threshold could see, so the
  // pixels are measured.
  watchRow(row) {
    if (row === this.watched) return;
    this.viewWatch?.();
    this.viewWatch = null;
    this.watched = row;
    const feed = document.getElementById('feed');
    this.seen = !!row && !!feed && onScreen(row, feed, this.overFeed());
    if (!row || !feed) return;
    let frame = 0;
    const measure = () => {
      frame = 0;
      if (row !== this.watched) return;
      const seen = row.isConnected && onScreen(row, feed, this.overFeed());
      if (seen !== this.seen) { this.seen = seen; this.markResult(); }
    };
    const soon = () => { if (!frame) frame = requestAnimationFrame(measure); };
    feed.addEventListener('scroll', soon, { passive: true });
    const sizes = new ResizeObserver(soon);
    sizes.observe(row);
    sizes.observe(feed);
    const io = new IntersectionObserver(soon, { root: feed, threshold: [0, 0.5, 1] });
    io.observe(row);
    this.viewWatch = () => { feed.removeEventListener('scroll', soon); sizes.disconnect(); io.disconnect(); cancelAnimationFrame(frame); };
  }

  // What lies over the feed now: the sheet (shown over it), a drawer.
  overFeed() {
    return [...(this.sheet() ? [this.pane.getBoundingClientRect()] : []), ...(this.ctx.coverRects?.() ?? [])];
  }

  // In view measured again now (what covers the feed changed).
  measure() {
    const row = this.watched, feed = document.getElementById('feed');
    if (!row || !feed) return;
    const seen = row.isConnected && onScreen(row, feed, this.overFeed());
    if (seen !== this.seen) { this.seen = seen; this.markResult(); }
  }

  markResult() {
    const row = this.shownRow();
    this.watchRow(row);
    this.body.querySelectorAll('.rcard').forEach((c) => {
      const i = Number(c.id.slice('search-r-'.length));
      const on = i === this.active;
      c.classList.toggle('on', on);
      c.setAttribute('aria-selected', String(on));
      // Only while the row is drawn in the feed, in its channel, and on
      // screen there.
      const inView = on && !!row && this.seen && String(this.shown.seq) === c.dataset.seq && String(this.shown.channel) === c.dataset.channel;
      // Said as the option's description while it shows (the active
      // option's, read with it).
      const tag = c.querySelector('.inview');
      if (inView && !tag) { const t = el('span', 'inview'); t.id = 'search-inview'; t.append(icon('eye', 0, 'xs'), document.createTextNode('In view')); c.append(t); }
      else if (!inView && tag) tag.remove();
      if (inView) c.setAttribute('aria-describedby', 'search-inview');
      else c.removeAttribute('aria-describedby');
    });
    if (this.active >= 0 && this.list.hidden) {
      this.input.setAttribute('aria-activedescendant', 'search-r-' + this.active);
      this.body.setAttribute('aria-activedescendant', 'search-r-' + this.active);
    } else if (this.list.hidden) {
      this.input.removeAttribute('aria-activedescendant');
      this.body.removeAttribute('aria-activedescendant');
    }
  }

  drawBar() {
    this.keepFocus(() => this.drawBarNow());
  }

  drawBarNow() {
    const shown = this.shown && this.active >= 0;
    this.bar.hidden = !shown;
    if (!shown) {
      if (this.bar.firstChild) this.bar.replaceChildren();
      // On a phone the sheet stepped aside for the result: with the result
      // gone (access lost, a new search), the sheet and its field come back.
      if (document.body.dataset.searchView === 'feed') {
        const had = this.bar.contains(document.activeElement) || document.activeElement === document.body;
        this.setView(false);
        if (this.open && had) this.input.focus({ preventScroll: true });
      }
      return;
    }
    const back = this.place ? this.channelOf(this.place.channel) : null;
    const n = this.results.length;
    const phone = ['narrow', 'phone'].includes(document.body.dataset.layout);
    const of = (this.active + 1) + ' of ' + n + (this.cursor != null ? '+' : '');
    const text = this.missing
      ? 'Result ' + (this.active + 1) + ' couldn’t be loaded here; its channel is shown.'
      : phone ? of : 'Showing result ' + of + ' in context';
    if (this.barText.textContent !== text) this.barText.textContent = text;
    const esc = ' back to your place' + (back ? ' in ' + (back.kind === 'dm' ? '@' : '#') + back.name : '');
    if (this.barEscText.textContent !== esc) this.barEscText.textContent = esc;
    this.prevResult.setAttribute('aria-disabled', String(this.active === 0));
    this.nextResult.setAttribute('aria-disabled', String(this.active >= n - 1 && this.cursor == null));
    const parts = phone
      ? [this.barResults, this.barSp, this.prevResult, this.barText, this.nextResult, this.barBack]
      : [this.barIcon, this.barText, this.barSp, this.barNext, this.barDv, this.barEsc];
    // Only a change of mode changes its parts.
    const now = [...this.bar.childNodes];
    if (now.length !== parts.length || parts.some((p, i) => now[i] !== p)) this.bar.replaceChildren(...parts);
  }

  // ------------------------------------------------------------ results

  step(d) {
    if (!this.results.length) return;
    const at = this.active < 0 ? (d > 0 ? 0 : this.results.length - 1) : Math.max(0, Math.min(this.results.length - 1, this.active + d));
    this.pick(at);
    if (at >= this.results.length - 3) this.more();
  }

  // Enter on result `i` (or a double-click): search closes at it once it
  // has landed. Shown: at once. On its way: once it lands ('landing').
  // Not loaded (`missing`: its context request failed, or the host no
  // longer has it): it is asked for again, and lands as above.
  land(i) {
    if (!this.open || this.phase === 'closed' || this.phase === 'landing') return;
    if (this.phase === 'idle' && this.active === i && this.shown && !this.missing) { this.close(true); return; }
    if (this.phase !== 'picking' || this.active !== i) this.pick(i);
    if (this.phase === 'picking') this.phase = 'landing';
  }

  // The selection goes (the result selected, the one shown and its bar):
  // one teardown for every path that clears it (a new search, a refresh or
  // the host's word without it, expiry, access, offline, close, a lock).
  // A pick on its way and its context request go with it.
  deselect() {
    this.active = -1;
    this.shown = null;
    this.missing = false;
    this.cancelPick();
  }

  // The pick on its way, if any, is cancelled: it may no longer move the
  // feed (`live()` false), its context request is abandoned (its record
  // goes now), and 'picking' or 'landing' falls back to 'idle'.
  cancelPick() {
    this.showing++;
    this.ctx.abandon?.();
    if (this.phase === 'picking' || this.phase === 'landing') this.phase = 'idle';
  }

  // Show result `i` in the feed, in context. The first one shown remembers
  // where you were, for Esc. Landed while 'landing' (Enter): search closes
  // at it.
  async pick(i) {
    const r = this.results[i];
    if (!r || !this.open || this.phase === 'closed' || this.phase === 'landing') return;
    this.active = i;
    this.closeSuggest();
    this.markResult();
    this.body.querySelector('#search-r-' + i)?.scrollIntoView({ block: 'nearest' });
    if (!this.place) this.place = this.ctx.place();
    const ticket = ++this.showing;
    const epoch = this.epoch;
    this.phase = 'picking';
    // Only the result picked last may move the feed, and only while it is
    // still the one selected, by identity (a refresh landing meanwhile
    // replaces the objects, not the selection).
    const live = () => ticket === this.showing && epoch === this.epoch && this.open && sameResult(this.results[this.active], r);
    // A reply in a thread (work package 6) opens in its thread, never in
    // the feed: the feed shows its root meanwhile, and landing on it (Enter)
    // opens the thread pane on the reply (close).
    const root = Number.isSafeInteger(r.thread_root_seq) ? r.thread_root_seq : null;
    const outcome = await this.ctx.show(r.channel_id, r.seq, live, excerptTerms(r.excerpt), root).catch(() => 'gone');
    // Cancelled or picked over: whoever did that has set the phase.
    if (ticket !== this.showing) return;
    const landing = this.phase === 'landing';
    this.phase = 'idle';
    if (!live()) return;
    this.missing = outcome === 'missing';
    this.shown = outcome === 'shown' || outcome === 'missing' ? { channel: r.channel_id, seq: r.seq, root } : null;
    // Enter waited for it: search closes at it only if it landed. A result
    // that could not be loaded (its context request failed or the host no
    // longer has it) leaves search open, saying so in the bar.
    if (landing && outcome === 'shown') { this.close(true); return; }
    this.markResult();
    this.drawBar();
    // On a phone the sheet steps aside for the result, and focus goes with
    // it to the bar (from the sheet, or wherever it fell), so ↓ and Enter go
    // on from there.
    if (['narrow', 'phone'].includes(document.body.dataset.layout) && this.shown) {
      const at = document.activeElement;
      const follow = !at || at === document.body || this.pane.contains(at);
      this.setView(true);
      if (follow && !this.bar.hidden) this.bar.focus({ preventScroll: true });
    }
  }
}
