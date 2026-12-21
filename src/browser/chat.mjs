// Text chat building blocks (UX work package 3): a safe markdown parser and
// renderer, light code colouring, message grouping, slash commands and the
// per-channel read marker. Parsing, grouping and slash matching are pure (no
// DOM) so scripts/test-chat.mjs runs them in Node; rendering builds DOM nodes
// with textContent only. No user text ever reaches innerHTML.


import { el } from './dom.mjs';

// ------------------------------------------------------------------ markdown
//
// Blocks: ``` fenced code (optional language), > quotes, - * • and 1. lists,
// and paragraphs (newlines kept). Inline: **bold**, *italic* / _italic_,
// __underline__, ~~strike~~, ||spoiler||, `code`, autolinked http(s) URLs
// (bare or in <…>), @mentions of known names, :shortcodes: and \ escapes.
// There are no masked links ([text](url)): a link always shows where it goes.

const MAX_PARSE = 40000;     // characters; bodies are capped at 32 KiB by the host
const MAX_DEPTH = 6;         // nested emphasis / quotes
// Lines are split on \n only (lex); every other character, U+2028, U+2029,
// U+0085, \r, \v and \f included, is ordinary text everywhere. Structural
// patterns therefore allow only spaces and tabs, and . matches anything.
const FENCE = /^ {0,3}```([A-Za-z0-9_+#.-]{0,24})[ \t]*$/;
const FENCE_CLOSE = /^ {0,3}```[ \t]*$/;
const ONE_LINE_FENCE = /^ {0,3}```([^`]+)```[ \t]*$/;
/** Whether `line` is a code fence as the parser reads it: outside a fenced
 *  block, one that opens it (three backticks and an optional language);
 *  inside one (`inFence`), the bare three backticks that close it. Search's
 *  cards read a host excerpt's lines with it. */
export function fenceLine(line, inFence) {
  return (inFence ? FENCE_CLOSE : FENCE).test(String(line));
}
const LIST = /^ {0,6}(?:([-*•])|(\d{1,9})[.)])[ \t]+(.*)$/s;
const QUOTE = /^ {0,3}> ?(.*)$/s;
const BAR_LINE = /^[ \t]*\|\|[ \t]*$/;
const FILLED = /[^ \t]/;     // a line that is not blank
const BLANK = /[ \t\n]/;     // space beside a bar run (anything else lets it open or close)
const ESCAPABLE = new Set('\\`*_~|>#-+.!()[]{}<@:'.split(''));
const URL_START = /https?:\/\//y;
// Bounded: a longer run is no valid URL (safeHref caps at 2048), so the scan
// stops early and the rest of the run is skipped once.
const URL_BODY = /https?:\/\/[^\s<>"'`]{1,2100}/y;
const SHORTCODE = /:([a-zA-Z0-9_+-]{2,32}):/y;
const WORD = /[\p{L}\p{N}_]/u;
const MAX_URL = 2048;        // safeHref's limit
const SPACE = /\s/g;

/** Parse a message body into blocks. `names` lists display names that @ can mention. */
export function parseMarkdown(text, { names = [] } = {}) {
  const src = String(text ?? '').replace(/\r\n/g, '\n').slice(0, MAX_PARSE);
  const mentionNames = [...new Set(names.filter((n) => typeof n === 'string' && n.trim()))]
    .sort((a, b) => b.length - a.length);
  const doc = lex(src);
  pairSpoilers(doc);
  return buildTree(doc.blocks, { names: mentionNames });
}

// Parsing is three passes, and only the first reads characters:
//
//  1. lex() splits the text into lines (on \n only, here and nowhere else),
//     the lines into blocks (fences, quotes, lists, paragraphs, and lines
//     that are only "||"), and each paragraph or list item into tokens: code
//     spans, <https://…> autolinks, \ escapes, bar runs and text. What is
//     code is decided here, once, for everything after it.
//  2. pairSpoilers() applies the spoiler grammar, which is deliberately small:
//     - Block spoiler: a line that is exactly "||" (spaces and tabs aside),
//       outside any quote, list or fence, opens one; the next such line is
//       its only closer. Every other bar inside it is content.
//     - Inline spoiler: ||…|| pairs only within one line, outside code,
//       uncapped and apart from emphasis.
//     - Fail closed: an opener without a closer hides everything after it.
//  3. buildTree() makes the final tree with every spoiler an explicit node:
//     blocks wholly inside one are wrapped in a spoiler block, the part of a
//     paragraph inside one becomes an inline spoiler, and the pieces of one
//     spoiler share its `g` and reveal together. Emphasis, links, mentions
//     and emoji are parsed last, inside each piece on its own, so they cannot
//     move a spoiler's edges.
//
// Everything that shows message text outside the message itself (previews,
// reply quotes, notifications, search snippets, the GIF index) reads the
// final tree through visibleText() and visibleLinks(), which skip spoilers.

function lex(src) {
  const st = { pos: 0, bars: [], lastSolid: -1 };
  const lines = [];
  for (let at = 0; ;) {
    const end = src.indexOf('\n', at);
    lines.push({ s: src.slice(at, end < 0 ? src.length : end), at });
    if (end < 0) break;
    at = end + 1;
  }
  return { blocks: lexBlocks(lines, 0, st), bars: st.bars, lastSolid: st.lastSolid };
}

// Every token and code block gets a position in reading order (`pos`); each
// block knows its first and last. lastSolid is the last position that is
// more than white space.
function solid(st, node) {
  node.pos = node.first = node.last = st.pos++;
  st.lastSolid = node.pos;
  return node;
}

// lines: [{ s: text, at: offset of s in the message }], quote markers removed.
function lexBlocks(lines, depth, st) {
  const blocks = [];
  let para = [];
  const flushPara = () => {
    // Blank lines at the edges of a paragraph only separate it from blocks.
    // (Indices, not shift(): thousands of blank lines must stay linear.)
    let a = 0, z = para.length;
    while (a < z && !FILLED.test(para[a].s)) a++;
    while (z > a && !FILLED.test(para[z - 1].s)) z--;
    if (a < z) {
      const toks = lexInline(para.slice(a, z), st);
      blocks.push({ type: 'para', toks, first: toks[0].pos, last: toks[toks.length - 1].pos });
    }
    para = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i].s;
    const fence = FENCE.exec(line);
    if (fence) {
      flushPara();
      const body = [];
      let j = i + 1;
      while (j < lines.length && !fenceLine(lines[j].s, true)) body.push(lines[j++].s);
      blocks.push(solid(st, { type: 'code', lang: fence[1].toLowerCase(), text: body.join('\n'), open: j >= lines.length }));
      i = j; // past the closing fence (or the end for an unclosed one)
      continue;
    }
    // Inline-only fence on one line: ```code``` reads as a code block too.
    const oneLine = ONE_LINE_FENCE.exec(line);
    if (oneLine) {
      flushPara();
      blocks.push(solid(st, { type: 'code', lang: '', text: oneLine[1] }));
      continue;
    }
    // A block spoiler's edge: only at the top level, never in a quote or list.
    if (depth === 0 && BAR_LINE.test(line)) {
      flushPara();
      const bar = solid(st, { type: 'bar', k: 'bar', v: '||', at: lines[i].at + line.indexOf('|'), block: true });
      st.bars.push(bar);
      blocks.push(bar);
      continue;
    }
    if (depth < MAX_DEPTH && QUOTE.test(line)) {
      flushPara();
      const inner = [];
      for (; i < lines.length && QUOTE.test(lines[i].s) && !FENCE.test(lines[i].s); i++) {
        const { s, at } = lines[i];
        const rest = QUOTE.exec(s)[1];
        inner.push({ s: rest, at: at + s.length - rest.length });
      }
      i--;
      const children = lexBlocks(inner, depth + 1, st);
      if (children.length) blocks.push({ type: 'quote', children, first: children[0].first, last: children[children.length - 1].last });
      continue;
    }
    const item = LIST.exec(line);
    if (item && FILLED.test(item[3])) {
      flushPara();
      const ordered = !!item[2];
      const list = { type: 'list', ordered, start: ordered ? Math.min(Number(item[2]), 1e9) : 1, items: [] };
      while (i < lines.length) {
        const { s, at } = lines[i];
        const m = LIST.exec(s);
        if (!m || !!m[2] !== ordered || !FILLED.test(m[3])) break;
        list.items.push(lexInline([{ s: m[3], at: at + s.length - m[3].length }], st));
        i++;
      }
      i--;
      list.first = list.items[0][0].pos;
      const lastItem = list.items[list.items.length - 1];
      list.last = lastItem[lastItem.length - 1].pos;
      blocks.push(list);
      continue;
    }
    para.push(lines[i]);
  }
  flushPara();
  return blocks;
}

// A paragraph (its lines joined with \n, so code spans may cross lines) or a
// list item as tokens: { k: 'text' | 'esc' | 'code' | 'link' | 'bar', v }.
// A bar run also records where it is in the message (`at`), its line
// (`line`, the line's offset), and whether it may open (a non-space follows)
// or close (a non-space precedes).
function lexInline(lines, st) {
  const src = lines.length === 1 ? lines[0].s : lines.map((l) => l.s).join('\n');
  const toks = [];
  let buf = '';
  const push = (t) => {
    t.pos = st.pos++;
    if (t.k !== 'text' || /\S/.test(t.v)) st.lastSolid = t.pos;
    toks.push(t);
  };
  const flush = () => { if (buf) { push({ k: 'text', v: buf }); buf = ''; } };
  const closingTicks = codeRuns(src);
  let line = 0, lineStart = 0; // the line holding i, for bar offsets
  // The next '>', '<' and whitespace, found once and reused until passed, so
  // repeated "<http" openers without a '>' never rescan the rest.
  let gt = 0, lt = 0, sp = 0;
  for (let i = 0; i < src.length;) {
    const c = src[i];
    if (c === '\\' && i + 1 < src.length && ESCAPABLE.has(src[i + 1])) {
      flush();
      push({ k: 'esc', v: src[i + 1] });
      i += 2;
      continue;
    }
    if (c === '`') {
      let n = 1;
      while (src[i + n] === '`') n++;
      // The closing run must be exactly n long.
      const end = closingTicks(n, i + n);
      if (end >= 0) {
        flush();
        let code = src.slice(i + n, end);
        if (/^ .*[^ ] $/s.test(code)) code = code.slice(1, -1);
        push({ k: 'code', v: code });
        i = end + n;
        continue;
      }
      buf += src.slice(i, i + n);
      i += n;
      continue;
    }
    // <https://…> is one token, bars and all: it links to exactly what is
    // between the brackets and never takes part in spoiler pairing.
    if (c === '<') {
      URL_START.lastIndex = i + 1;
      if (URL_START.test(src)) {
        if (gt >= 0 && gt <= i) gt = src.indexOf('>', i + 1);
        if (lt >= 0 && lt <= i) lt = src.indexOf('<', i + 1);
        if (sp >= 0 && sp <= i) { SPACE.lastIndex = i + 1; sp = SPACE.exec(src)?.index ?? -1; }
        // No whitespace or '<' inside, so each candidate is parsed at most once.
        const ok = gt > i && (lt < 0 || lt > gt) && (sp < 0 || sp > gt) && gt - i - 1 <= MAX_URL;
        const href = ok ? safeHref(src.slice(i + 1, gt)) : null;
        if (href) {
          flush();
          push({ k: 'link', href, v: src.slice(i + 1, gt) });
          i = gt + 1;
          continue;
        }
      }
    }
    if (c === '|' && src[i + 1] === '|') {
      let n = 2;
      while (src[i + n] === '|') n++;
      flush();
      while (line + 1 < lines.length && lineStart + lines[line].s.length < i) lineStart += lines[line++].s.length + 1;
      const bar = {
        k: 'bar', v: src.slice(i, i + n), at: lines[line].at + i - lineStart, line: lines[line].at,
        open: i + n < src.length && !BLANK.test(src[i + n]), close: i > 0 && !BLANK.test(src[i - 1]),
      };
      push(bar);
      st.bars.push(bar);
      i += n;
      continue;
    }
    buf += c;
    i++;
  }
  flush();
  return toks;
}

// Pairs the bar runs and gives each its `ops`, in order: { close: spoiler },
// { text } (bars that stay literal) and { open: spoiler }. A spoiler is
// { g, o, c }: its id and the positions of its opener and closer (c is
// Infinity when it runs to the end of the message).
function pairSpoilers(doc) {
  let next = 0;
  let block = null;     // the open block spoiler
  let line = null;      // the line of the inline openers on `stack`
  let stack = [];
  const unclosed = [];
  const spoiler = (bar) => ({ g: next++, o: bar.pos, c: Infinity, bar });
  for (const bar of doc.bars) {
    const ops = bar.ops = [];
    if (bar.block) {
      if (block) { block.c = bar.pos; ops.push({ close: block }); block = null; }
      else { block = spoiler(bar); ops.push({ open: block }); }
      continue;
    }
    // Inside a block spoiler every other bar is content.
    if (block) { ops.push({ text: bar.v }); continue; }
    // Inline pairs never cross a line; openers left on one stay open.
    if (bar.line !== line) { unclosed.push(...stack); stack = []; line = bar.line; }
    // A run closes the newest openers it can (two bars each); what is left
    // may open one, its extra bars before it staying text.
    let left = bar.v.length;
    if (bar.close) while (left >= 2 && stack.length) { const s = stack.pop(); s.c = bar.pos; ops.push({ close: s }); left -= 2; }
    if (bar.open && left >= 2) {
      if (left > 2) ops.push({ text: '|'.repeat(left - 2) });
      const s = spoiler(bar);
      stack.push(s);
      ops.push({ open: s });
      left = 0;
    }
    if (left) ops.push({ text: '|'.repeat(left) });
  }
  // Fail closed: an opener never closed hides the rest of the message (its c
  // stays Infinity). Only one with nothing but white space after it, so
  // nothing to hide, stays text.
  for (const s of [block, ...unclosed, ...stack]) {
    if (!s || s.o < doc.lastSolid) continue;
    const ops = s.bar.ops;
    ops[ops.findIndex((op) => op.open === s)] = { text: '||' };
  }
}

// The final tree. `active` holds the spoilers open at the current point,
// outermost first; the walk follows reading order, so it is current at every
// block and token. k counts the active spoilers already applied by an
// enclosing spoiler node; sd is the spoiler nesting so far, capped at
// MAX_DEPTH (inside that many, the outer spoiler already hides it all, so
// deeper ones stay text inside it).
function buildTree(blocks, ctx) {
  const active = [];
  const seq = (list, k, sd, depth) => {
    const out = [];
    // Neighbouring pieces of one spoiler become one block.
    const add = (nodes) => {
      for (const b of nodes) {
        const prev = out[out.length - 1];
        if (b.type === 'spoiler' && prev?.type === 'spoiler' && prev.g === b.g) prev.children.push(...b.children);
        else out.push(b);
      }
    };
    for (let i = 0; i < list.length;) {
      const s = active[k];
      if (s && s.c > list[i].last) {
        // The next spoiler covers this block whole: wrap it and the following
        // blocks it covers.
        if (sd >= MAX_DEPTH) { add(block(list[i++], active.length, sd, depth)); continue; }
        const run = [];
        while (i < list.length && list[i].last < s.c) run.push(list[i++]);
        const children = seq(run, k + 1, sd + 1, depth);
        if (children.length) add([{ type: 'spoiler', g: s.g, children }]);
        continue;
      }
      add(block(list[i++], k, sd, depth));
    }
    return out;
  };
  const block = (b, k, sd, depth) => {
    if (b.type === 'code') return [{ type: 'code', lang: b.lang, text: b.text }];
    if (b.type === 'bar') {
      const [op] = b.ops;
      if (op.open) active.push(op.open);
      else if (op.close) active.pop();
      // A block opener with nothing after it.
      else return [{ type: 'para', children: [{ t: 'text', v: op.text }] }];
      return [];
    }
    if (b.type === 'quote') {
      const children = seq(b.children, k, sd, depth + 1);
      return children.length ? [{ type: 'quote', children }] : [];
    }
    if (b.type === 'list') {
      const items = b.items.map((toks) => inline(toks, k, sd, depth)).filter((c) => c.length);
      return items.length ? [{ type: 'list', ordered: b.ordered, start: b.start, items }] : [];
    }
    const children = inline(b.toks, k, sd, depth);
    return children.length ? [{ type: 'para', children }] : [];
  };
  // A paragraph or list item. Spoilers active at its start and not applied
  // yet close inside it, so they wrap its start; ones opening inside it and
  // closing later wrap its end.
  const inline = (toks, k, sd, depth) => {
    const frames = [{ kids: [], real: true }];
    let real = sd;
    const topKids = () => frames[frames.length - 1].kids;
    // Text runs are kept as parts and joined once, when their frame is
    // parsed: a run grown by appending would be copied whole each time
    // unlinkTail reads its end (quadratic over a paragraph of unclosed
    // openers too deep to nest).
    const pushKid = (t) => {
      const kids = topKids(), last = kids[kids.length - 1];
      if (t.k !== 'text') kids.push(t);
      else if (last?.k === 'text') last.parts.push(t.v);
      else kids.push({ k: 'text', parts: [t.v] });
    };
    const joined = (kids) => kids.map((t) => (t.k === 'text' ? { k: 'text', v: t.parts.join('') } : t));
    const open = (s) => {
      if (real < MAX_DEPTH) { frames.push({ s, kids: [], real: true }); real++; }
      else frames.push({ s, kids: topKids(), real: false });
    };
    const close = () => {
      const f = frames.pop();
      if (!f.real) return;
      real--;
      const c = parseSegment(joined(f.kids), ctx, depth);
      if (shows(c)) topKids().push({ t: 'spoiler', g: f.s.g, c });
    };
    // A bare URL running straight into an opener (https://x/a||b) would link
    // to a cut-down address: it stays plain text.
    // Only the run's end is read: urlTail looks back to a separator or over
    // one URL's length at most. The run is joined only when it is cut.
    const unlinkTail = () => {
      const kids = topKids(), last = kids[kids.length - 1];
      if (last?.k !== 'text') return;
      let end = '', i = last.parts.length;
      while (i > 0 && end.length <= MAX_URL + 16) {
        const room = MAX_URL + 17 - end.length, part = last.parts[--i];
        const p = part.length > room ? part.slice(-room) : part;
        end = p + end;
        if (URL_STOP.test(p)) break;
      }
      const tail = urlTail(end);
      if (tail < 0) return;
      const v = last.parts.join(''), at = v.length - end.length + tail;
      kids.splice(kids.length - 1, 1, ...(at ? [{ k: 'text', parts: [v.slice(0, at)] }] : []), { k: 'plain', v: v.slice(at) });
    };
    // Spoilers carried in from earlier blocks: only those that can still
    // render get a frame. Deeper ones are already inside a rendered
    // spoiler, which conceals everything here, so none is rebuilt per item
    // (a list of unclosed openers stays linear).
    for (let j = k; j < active.length && real < MAX_DEPTH; j++) open(active[j]);
    for (const t of toks) {
      if (t.k !== 'bar') { pushKid(t); continue; }
      for (const op of t.ops) {
        if (op.text) pushKid({ k: 'text', v: op.text });
        else if (op.open) {
          unlinkTail();
          active.push(op.open);
          open(op.open);
          if (!frames[frames.length - 1].real) pushKid({ k: 'text', v: '||' });
        } else {
          active.pop();
          const f = frames[frames.length - 1];
          if (f.s === op.close) close();
          // Too deep for a node of its own: its bars stay text inside the outer spoiler.
          if (f.s !== op.close || !f.real) pushKid({ k: 'text', v: '||' });
        }
      }
    }
    while (frames.length > 1) close();
    const out = parseSegment(joined(frames[0].kids), ctx, depth);
    return shows(out) ? out : [];
  };
  return seq(blocks, 0, 0, 0);
}

// Whether inline nodes show anything (not just white space).
const shows = (nodes) => nodes.some((n) => n.t !== 'text' || /\S/.test(n.v));

// Where a bare http(s) URL starts if text ends inside one, or -1. Looks back
// over at most one URL's length, so it is linear over a paragraph.
const URL_STOP = /[\s<>"'`]/;
function urlTail(v) {
  const stop = Math.max(0, v.length - MAX_URL - 16);
  let a = v.length;
  while (a > stop && !URL_STOP.test(v[a - 1])) a--;
  const m = /https?:\/\//i.exec(v.slice(a));
  if (!m) return -1;
  const at = a + m.index;
  return at > 0 && WORD.test(v[at - 1]) ? -1 : at;
}

// Emphasis uses a delimiter stack (CommonMark's algorithm without the rule of
// three): one left-to-right pass tokenizes the text, and each delimiter run
// that can close looks back for the nearest opener of its character and wraps
// everything in between. Nothing is rescanned, so hostile input stays linear.
// Bars are not emphasis: spoilers are already nodes here.
const DELIM_TYPE = { '*': [, 'em', 'strong'], '_': [, 'em', 'u'], '~': [, , 'del'] };
const MAX_STACK = 128;       // unmatched openers kept; older ones stay literal
const URL_REST = /[^\s<>"'`]*/y;

// One spoiler piece (or the visible part of a paragraph): lexer tokens and
// finished spoiler nodes in, inline nodes out. Text runs are scanned for
// links, mentions, emoji and emphasis; code, autolinks, escapes, plain text
// and spoilers are atoms.
function parseSegment(kids, ctx, depth) {
  const out = [];
  const emphasis = delimiterStack(out, MAX_DEPTH - depth);
  const pieces = [];
  let s = '';
  for (const t of kids) {
    if (t.k === 'text') s += t.v;
    else {
      if (s) pieces.push(s);
      s = '';
      pieces.push(t);
    }
  }
  if (s) pieces.push(s);
  // The character beside a piece, for delimiter and word-edge rules: code,
  // links and spoilers count as punctuation, an escape or plain text as its
  // own characters.
  const edge = (p, last) => p === undefined ? ' '
    : typeof p === 'string' ? p[last ? p.length - 1 : 0]
    : p.k === 'esc' || p.k === 'plain' ? p.v[last ? p.v.length - 1 : 0]
    : p.k === 'code' ? '`' : p.k === 'link' ? (last ? '>' : '<') : '|';
  // A rejected bare-URL candidate that runs into an escape goes on past it
  // up to its boundary (white space or <>"'`), across every escape on the
  // way: all of it is plain text, so https://x/a\|https://y/b links nothing.
  let carry = false;
  for (let p = 0; p < pieces.length; p++) {
    const piece = pieces[p];
    const escNext = pieces[p + 1]?.k === 'esc';
    if (typeof piece === 'string') {
      let rest = piece, before = edge(pieces[p - 1], true);
      if (carry) {
        URL_REST.lastIndex = 0;
        const run = URL_REST.exec(piece)[0].length;
        if (run) out.push({ t: 'text', v: piece.slice(0, run) });
        carry = run === piece.length && escNext;
        if (run === piece.length) continue;
        rest = piece.slice(run);
        before = piece[run - 1] ?? before;
      }
      carry = scanText(rest, out, emphasis, ctx, before, edge(pieces[p + 1], false), escNext);
      continue;
    }
    if (piece.k === 'esc') { out.push({ t: 'text', v: piece.v }); continue; }
    carry = false;
    if (piece.k === 'plain') out.push({ t: 'text', v: piece.v });
    else if (piece.k === 'code') out.push({ t: 'code', v: piece.v });
    else if (piece.k === 'link') out.push({ t: 'link', href: piece.href, v: piece.v });
    else out.push(piece);
  }
  return mergeText(out);
}

// `escNext`: an escape follows src directly, so a URL running to its end
// goes on past what src holds. Returns true when such a URL was rejected
// there, so the caller carries it on past the escape.
function scanText(src, out, emphasis, ctx, beforeEdge, afterEdge, escNext) {
  let carry = false;
  let buf = '';
  const flush = () => { if (buf) { out.push({ t: 'text', v: buf }); buf = ''; } };
  const prev = (i) => i > 0 ? src[i - 1] : beforeEdge;
  // End of a bare URL that failed; its suffixes are not retried.
  let deadUrl = 0;
  // The next '|', found once and reused until passed.
  let bar = src.indexOf('|');
  let i = 0;
  while (i < src.length) {
    const c = src[i];
    if ((c === 'h' || c === 'H') && i >= deadUrl && !WORD.test(prev(i))) {
      URL_BODY.lastIndex = i;
      const m = URL_BODY.exec(src);
      if (m) {
        // A URL ends where an open ~~strike~~ or *emphasis* closes, so
        // *https://…*text keeps the link inside the emphasis.
        const cut = closerIn(m[0], emphasis.active);
        const body = cut < 0 ? m[0] : m[0].slice(0, cut);
        URL_REST.lastIndex = i + m[0].length;
        const tail = cut < 0 ? URL_REST.exec(src)[0].length : 0;
        // A candidate with a bar in it, or one that runs into an escape
        // (https://x/a\||b), would link to a cut-down address: all of it
        // stays plain text. <https://…> links such an address.
        const end = i + body.length + tail;
        if (bar >= 0 && bar < i) bar = src.indexOf('|', i);
        if ((bar >= 0 && bar < end) || (escNext && end === src.length)) {
          flush();
          out.push({ t: 'text', v: src.slice(i, end) });
          i = end;
          carry = escNext && end === src.length;
          continue;
        }
        const raw = tail ? '' : trimUrl(body);
        const href = raw && safeHref(raw);
        if (href) {
          flush();
          out.push({ t: 'link', href, v: raw });
          i += raw.length;
          continue;
        }
        deadUrl = i + body.length + tail;
      }
    }
    if (c === '@' && ctx.names.length && !WORD.test(prev(i))) {
      const rest = src.slice(i + 1, i + 1 + 64).toLowerCase();
      const name = ctx.names.find((n) => rest.startsWith(n.toLowerCase()) && !/[\p{L}\p{N}_-]/u.test(src[i + 1 + n.length] || ''));
      if (name) {
        flush();
        out.push({ t: 'mention', name, v: src.slice(i, i + 1 + name.length) });
        i += 1 + name.length;
        continue;
      }
    }
    if (c === ':') {
      SHORTCODE.lastIndex = i;
      const m = SHORTCODE.exec(src);
      if (m) {
        flush();
        out.push({ t: 'emoji', code: m[1].toLowerCase(), v: m[0] });
        i += m[0].length;
        continue;
      }
    }
    if (c === '*' || c === '_' || c === '~') {
      let n = 1;
      while (src[i + n] === c) n++;
      const before = prev(i), after = i + n < src.length ? src[i + n] : afterEdge;
      // ~ only counts in pairs; a lone one is text.
      const min = c === '~' ? 2 : 1;
      let open = n >= min && !/\s/.test(after);
      let close = n >= min && !/\s/.test(before);
      // _ needs word edges, so snake_case stays literal.
      if (c === '_') { open &&= !WORD.test(before); close &&= !WORD.test(after); }
      flush();
      emphasis(c, src.slice(i, i + n), open, close);
      i += n;
      continue;
    }
    buf += c;
    i++;
  }
  flush();
  return carry;
}

// Where in a URL candidate a delimiter that closes an open run starts (after
// the scheme), or -1. `active(ch)` says whether an opener of ch is waiting.
function closerIn(url, active) {
  let cut = -1;
  const first = (needle) => {
    const at = url.indexOf(needle, url.indexOf('//') + 2);
    if (at >= 0 && (cut < 0 || at < cut)) cut = at;
  };
  if (active('~')) first('~~');
  if (active('*')) first('*');
  return cut;
}

// Feeds delimiter runs into `out`. A closing run matches the nearest opener of
// its character, wraps the nodes after it, and keeps closing while it has
// characters left (so ***x*** and **a *b*** nest). bottom[ch] marks the stack
// floor below which no opener for ch can match, so failed searches are not
// repeated; the stack itself is capped at MAX_STACK.
function delimiterStack(out, limit) {
  const stack = [];
  const bottom = { '*': 0, '_': 0, '~': 0 };
  const depthOf = new WeakMap();
  const feed = (ch, run, open, close) => {
    const min = ch === '~' ? 2 : 1;
    let left = run.length;
    if (close && limit > 0) {
      let blocked = false;
      for (let k = stack.length - 1; k >= bottom[ch] && left >= min; k--) {
        const o = stack[k];
        if (o.ch !== ch) continue;
        const use = min === 2 || (left >= 2 && o.left >= 2) ? 2 : 1;
        let d = 1;
        for (let j = o.idx + 1; j < out.length; j++) d = Math.max(d, 1 + (depthOf.get(out[j]) ?? 0));
        // Too deep: this opener (and any below it) can only get deeper.
        if (d > limit) { bottom[ch] = k + 1; blocked = true; break; }
        const node = { t: DELIM_TYPE[ch][use], c: mergeText(out.splice(o.idx + 1)) };
        depthOf.set(node, d);
        o.left -= use;
        left -= use;
        o.node.v = o.node.v.slice(use);
        // Delimiters between the pair are text now; a spent opener leaves.
        if (o.left >= min) stack.length = k + 1;
        else {
          stack.length = k;
          if (!o.node.v) out.pop();
        }
        out.push(node);
        for (const key in bottom) bottom[key] = Math.min(bottom[key], stack.length);
        k = stack.length; // resume at the top; the loop's k-- lands on it
      }
      if (left >= min && !blocked) bottom[ch] = stack.length;
    }
    if (!left) return;
    const node = { t: 'text', v: run.slice(0, left) };
    out.push(node);
    if (open && left >= min && limit > 0) {
      if (stack.length >= MAX_STACK) {
        const drop = MAX_STACK / 2;
        stack.splice(0, drop);
        for (const key in bottom) bottom[key] = Math.max(0, bottom[key] - drop);
      }
      stack.push({ ch, node, idx: out.length - 1, left });
    }
  };
  // Whether an opener of ch could still close (bounded by MAX_STACK).
  feed.active = (ch) => {
    for (let k = stack.length - 1; k >= bottom[ch]; k--) if (stack[k].ch === ch) return true;
    return false;
  };
  return feed;
}

// Adjacent text nodes as one (copies, so stack entries are never mutated).
function mergeText(nodes) {
  const res = [];
  for (const n of nodes) {
    if (n.t !== 'text') res.push(n);
    else if (!n.v) continue;
    else if (res.length && res[res.length - 1].t === 'text') res[res.length - 1].v += n.v;
    else res.push({ t: 'text', v: n.v });
  }
  return res;
}

// Start positions of every backtick run, by run length. Returns a lookup for
// the first run of exactly n at or after `from`; callers ask with rising
// `from`, so a cursor per length keeps the whole paragraph linear.
function codeRuns(src) {
  const runs = new Map(), cursor = new Map();
  for (let i = src.indexOf('`'); i >= 0;) {
    let n = 1;
    while (src[i + n] === '`') n++;
    if (!runs.has(n)) runs.set(n, []);
    runs.get(n).push(i);
    i = src.indexOf('`', i + n);
  }
  return (n, from) => {
    const list = runs.get(n);
    if (!list) return -1;
    let p = cursor.get(n) ?? 0;
    while (p < list.length && list[p] < from) p++;
    cursor.set(n, p);
    return p < list.length ? list[p] : -1;
  };
}

// Trailing punctuation is not part of a URL, nor is a ')' without a '('.
// Counts the parentheses once and trims from the end: linear.
function trimUrl(raw) {
  let open = 0, close = 0;
  for (let i = 0; i < raw.length; i++) {
    if (raw[i] === '(') open++;
    else if (raw[i] === ')') close++;
  }
  let end = raw.length;
  while (end > 0) {
    const last = raw[end - 1];
    if ('.,!?;:*_~|'.includes(last)) end--;
    else if (last === ')' && open < close) { end--; close--; }
    else break;
  }
  return raw.slice(0, end);
}

/** An http(s) URL as a string safe for href, or null. */
export function safeHref(raw) {
  if (typeof raw !== 'string' || raw.length > MAX_URL || /[\u0000- \u007f]/.test(raw)) return null;
  let url;
  try { url = new URL(raw); } catch { return null; }
  if (url.protocol !== 'https:' && url.protocol !== 'http:') return null;
  if (url.username || url.password) return null;
  // Some URL parsers accept an empty or single-digit Punycode payload.
  // One digit can only encode a C1 control or an incomplete sequence.
  // Keep the text (and any following mention) visible as the host does.
  if (/(?:^|\.)xn--[^.]{0,1}(?:\.|$)/i.test(url.hostname)) return null;
  return url.href;
}

// ------------------------------------------------------------- visible view
//
// What may leave the message: link previews, reply quotes, the GIF picker's
// Seen in Server, notifications (work package 4) and search snippets (work
// package 5) all read the final tree through these two, never the raw body.
// Both skip every spoiler subtree; text shows a fixed placeholder for it, so
// not even the hidden text's length shows.

const CONCEALED = '▒'.repeat(5);

function inlineText(nodes) {
  return nodes.map((n) => n.t === 'spoiler' ? CONCEALED : n.c ? inlineText(n.c) : n.v ?? '').join('');
}

/** Flat text of parsed blocks with every spoiler replaced by a placeholder. */
export function visibleText(blocks) {
  return blocks.map((b) => b.type === 'para' ? inlineText(b.children)
    : b.type === 'spoiler' ? CONCEALED
    : b.type === 'code' ? b.text
    : b.type === 'quote' ? visibleText(b.children)
    : b.items.map(inlineText).join('\n')).join('\n');
}

/** True when the parsed blocks hold a spoiler anywhere. */
export function hasSpoiler(blocks) {
  const inline = (nodes) => nodes.some((n) => n.t === 'spoiler' || (n.c && inline(n.c)));
  return blocks.some((b) => b.type === 'spoiler'
    || (b.type === 'para' && inline(b.children))
    || (b.type === 'quote' && hasSpoiler(b.children))
    || (b.type === 'list' && b.items.some(inline)));
}

/** Every link href outside spoilers, in reading order. */
export function visibleLinks(blocks) {
  const found = [];
  const inline = (nodes) => {
    for (const n of nodes) {
      if (n.t === 'link') found.push(n.href);
      else if (n.c && n.t !== 'spoiler') inline(n.c);
    }
  };
  for (const b of blocks) {
    if (b.type === 'para') inline(b.children);
    else if (b.type === 'quote') found.push(...visibleLinks(b.children));
    else if (b.type === 'list') b.items.forEach(inline);
  }
  return found;
}

/**
 * One line of at most `max` characters for reply quotes and snippets: the
 * visible text, whitespace collapsed, cut at a word boundary with an ellipsis
 * when too long.
 */
export function excerpt(blocks, max = 80) {
  const text = visibleText(blocks).replace(/\s+/g, ' ').trim();
  const limit = Math.max(1, Math.floor(max) || 80);
  if (text.length <= limit) return text;
  const room = limit - 1; // for the ellipsis
  const space = text.lastIndexOf(' ', room);
  let cut = space > 0 ? text.slice(0, space) : text.slice(0, room);
  if (/[\uD800-\uDBFF]$/.test(cut)) cut = cut.slice(0, -1); // half an emoji
  return cut.trimEnd() + '…';
}

/** True when an @mention of `name` appears outside code and outside any
 * spoiler that is still concealed (`revealed.has(g)` says which are not). */
export function mentions(blocks, name, revealed = null) {
  if (!name) return false;
  const want = name.toLowerCase();
  const open = (g) => !!revealed?.has(g);
  const inline = (nodes) => nodes.some((n) => (n.t === 'mention' && n.name.toLowerCase() === want)
    || (n.c && (n.t !== 'spoiler' || open(n.g)) && inline(n.c)));
  return blocks.some((b) => b.type === 'para' ? inline(b.children)
    : b.type === 'quote' ? mentions(b.children, name, revealed)
    : b.type === 'spoiler' ? open(b.g) && mentions(b.children, name, revealed)
    : b.type === 'list' ? b.items.some(inline) : false);
}

// --------------------------------------------------------- code colouring
// A small tokenizer: comments, strings, numbers and a few keywords. Every
// token is a text node inside a span; the colours are theme tokens.

const KEYWORDS = new Set(('as async await break case catch class const continue def default do elif else enum export ' +
  'extends false fn for from func function go if impl import in interface let loop match mod mut new nil none null ' +
  'pub return self static struct switch this throw true try type use var while yield').split(' '));
const HASH_COMMENT = new Set(['', 'toml', 'ini', 'py', 'python', 'sh', 'bash', 'shell', 'zsh', 'yaml', 'yml', 'rb', 'ruby', 'ps1', 'powershell', 'conf', 'dockerfile', 'make', 'r']);
const SLASH_COMMENT = new Set(['', 'js', 'javascript', 'ts', 'typescript', 'mjs', 'json', 'jsonc', 'rust', 'rs', 'c', 'cpp', 'c++', 'h', 'cs', 'csharp', 'java', 'kotlin', 'go', 'swift', 'css', 'scss', 'zig']);

/** Split code into [kind, text] tokens; kind is '', 'k', 's', 'n' or 'cm'. */
export function highlight(code, lang = '') {
  const tokens = [];
  if (code.length > 20000) return [['', code]];
  const hash = HASH_COMMENT.has(lang), slash = SLASH_COMMENT.has(lang);
  const push = (kind, text) => {
    const last = tokens[tokens.length - 1];
    if (last && last[0] === kind) last[1] += text;
    else tokens.push([kind, text]);
  };
  let i = 0;
  while (i < code.length) {
    const c = code[i];
    if ((hash && c === '#') || (slash && c === '/' && code[i + 1] === '/')) {
      const end = code.indexOf('\n', i);
      const stop = end < 0 ? code.length : end;
      push('cm', code.slice(i, stop));
      i = stop;
      continue;
    }
    if (slash && c === '/' && code[i + 1] === '*') {
      const end = code.indexOf('*/', i + 2);
      const stop = end < 0 ? code.length : end + 2;
      push('cm', code.slice(i, stop));
      i = stop;
      continue;
    }
    if (c === '"' || c === "'" || c === '`') {
      let j = i + 1;
      while (j < code.length && code[j] !== c && code[j] !== '\n') j += code[j] === '\\' ? 2 : 1;
      const stop = Math.min(code.length, j + 1);
      push('s', code.slice(i, stop));
      i = stop;
      continue;
    }
    if (/[0-9]/.test(c) && (i === 0 || !/[\w.]/.test(code[i - 1]))) {
      const m = /^(?:0x[0-9a-fA-F_]+|\d[\d_]*(?:\.\d+)?(?:e[+-]?\d+)?)/.exec(code.slice(i, i + 40));
      push('n', m[0]);
      i += m[0].length;
      continue;
    }
    if (/[A-Za-z_]/.test(c)) {
      const m = /^[A-Za-z_][A-Za-z0-9_]*/.exec(code.slice(i, i + 64));
      push(KEYWORDS.has(m[0]) ? 'k' : '', m[0]);
      i += m[0].length;
      continue;
    }
    push('', c);
    i++;
  }
  return tokens;
}

// ---------------------------------------------------------------- render

/**
 * Render parsed blocks into a DocumentFragment.
 * ctx: { emoji(code) → Node|null, isMe(name) → bool, onCopy(text, button) }
 */
export function renderBlocks(blocks, ctx = {}) {
  // The pieces of one spoiler, by its g, so revealing one reveals them all.
  if (!ctx.spoilers) ctx = { ...ctx, spoilers: new Map() };
  const frag = document.createDocumentFragment();
  for (const b of blocks) frag.append(renderBlock(b, ctx));
  return frag;
}

function renderBlock(b, ctx) {
  if (b.type === 'para') {
    const p = el('p', 'post-text');
    renderInline(p, b.children, ctx);
    return p;
  }
  if (b.type === 'spoiler') {
    const s = el('div', 'spoiler spoiler-block');
    concealable(s, b.g, ctx, blockMask(b.children), () => s.append(renderBlocks(b.children, ctx)));
    return s;
  }
  if (b.type === 'quote') {
    const q = el('blockquote', 'md-quote');
    q.append(renderBlocks(b.children, ctx));
    return q;
  }
  if (b.type === 'list') {
    const list = el(b.ordered ? 'ol' : 'ul', 'md-list');
    if (b.ordered && b.start !== 1) list.start = b.start;
    for (const item of b.items) {
      const li = el('li');
      renderInline(li, item, ctx);
      list.append(li);
    }
    return list;
  }
  return codeBlock(b, ctx);
}

function codeBlock(b, ctx) {
  const wrap = el('div', 'codew');
  const pre = el('pre', 'code');
  // Focusable so a keyboard can scroll long lines sideways.
  pre.tabIndex = 0;
  pre.setAttribute('aria-label', (b.lang ? b.lang + ' code' : 'Code') + ', ' + (b.text.split('\n').length) + ' lines');
  const code = el('code');
  for (const [kind, text] of highlight(b.text, b.lang)) {
    if (!kind) code.append(document.createTextNode(text));
    else code.append(el('span', kind, text));
  }
  pre.append(code);
  const bar = el('div', 'code-bar');
  if (b.lang) bar.append(el('span', 'code-lang', b.lang));
  const copy = el('button', 'cpy');
  copy.type = 'button';
  copy.title = 'Copy code';
  copy.setAttribute('aria-label', 'Copy code');
  copy.append(ctx.icon ? ctx.icon('copy', 'xs') : '', el('span', '', 'Copy'));
  copy.onclick = () => ctx.onCopy?.(b.text, copy);
  bar.append(copy);
  wrap.append(pre, el('span', 'fade'), bar);
  return wrap;
}

// An unrevealed spoiler holds only a placeholder: ▒ characters roughly the
// size of what it hides (transparent, so the box looks as before), in a
// button labelled "Spoiler, activate to reveal". Its payload is not in the
// document at all (not in the text, the accessibility tree, a selection or
// a copy): the nodes stay in the parse tree, kept by `mount`, and are drawn
// only on reveal. A spoiler that spans blocks is several pieces with one g;
// revealing any of them mounts them all, and the scroll position keeps the
// activated piece where it was. `ctx.revealed` ({ has(g), add(g) }, from the
// caller) remembers reveals, so a row drawn again for an unchanged body (a
// reaction, say) draws those spoilers revealed.
const MASK = '▒';
const mask = (n) => MASK.repeat(Math.max(3, Math.min(60, n)));
function inlineLength(nodes) {
  let n = 0;
  for (const x of nodes) n += x.c ? inlineLength(x.c) : (x.v ?? '').length;
  return n;
}
// One placeholder line per line of text hidden, at most eight.
function blockMask(blocks) {
  const lines = [];
  const walk = (list) => {
    for (const b of list) {
      if (b.type === 'para') lines.push(inlineLength(b.children));
      else if (b.type === 'list') for (const item of b.items) lines.push(inlineLength(item));
      else if (b.type === 'code') for (const l of b.text.split('\n')) lines.push(l.length);
      else walk(b.children);
    }
  };
  walk(blocks);
  return lines.slice(0, 8).map(mask).join('\n');
}
const mounts = new WeakMap();
function concealable(s, g, ctx, placeholder, mount) {
  if (ctx.revealed?.has(g)) {
    s.classList.add('is-revealed');
    s.setAttribute('aria-expanded', 'true');
    mount();
    return;
  }
  s.tabIndex = 0;
  s.setAttribute('role', 'button');
  s.setAttribute('aria-label', 'Spoiler, activate to reveal');
  s.setAttribute('aria-expanded', 'false');
  s.append(el('span', 'spoiler-mask', placeholder));
  mounts.set(s, mount);
  let pieces = [s];
  if (g != null && ctx.spoilers) {
    pieces = ctx.spoilers.get(g) ?? [];
    ctx.spoilers.set(g, pieces);
    pieces.push(s);
  }
  const reveal = (e) => {
    if (s.classList.contains('is-revealed')) return;
    e?.stopPropagation();
    ctx.revealed?.add(g);
    const scroller = scrollParent(s);
    const top = s.getBoundingClientRect().top;
    const hadFocus = s.contains(document.activeElement);
    for (const p of pieces) {
      p.classList.add('is-revealed');
      p.setAttribute('aria-expanded', 'true');
      p.removeAttribute('role');
      p.removeAttribute('aria-label');
      p.removeAttribute('tabindex');
      p.replaceChildren();
      mounts.get(p)?.();
      mounts.delete(p);
    }
    // Pieces above it grew: keep the one activated in place.
    const moved = s.getBoundingClientRect().top - top;
    if (scroller && moved) scroller.scrollTop += moved;
    // It may now run past the view: the page decides whether its scroller
    // still keeps to the end (the reader is reading this, not the end).
    s.dispatchEvent(new Event('noise:revealed', { bubbles: true }));
    // Keyboard reveal: focus stays in the message (the spoiler is no longer
    // a control), on its first focusable content or the row.
    if (hadFocus) (s.querySelector('a, button, [tabindex]') || s.closest('[tabindex]'))?.focus({ preventScroll: true });
  };
  s.onclick = reveal;
  s.onkeydown = (e) => { if (!s.classList.contains('is-revealed') && (e.key === 'Enter' || e.key === ' ')) { e.preventDefault(); reveal(e); } };
}
function scrollParent(node) {
  for (let n = node.parentElement; n; n = n.parentElement) {
    const y = getComputedStyle(n).overflowY;
    if ((y === 'auto' || y === 'scroll') && n.scrollHeight > n.clientHeight) return n;
  }
  return null;
}

function renderInline(parent, nodes, ctx) {
  for (const n of nodes) {
    switch (n.t) {
      case 'text': parent.append(document.createTextNode(n.v)); break;
      case 'code': parent.append(el('code', 'md-code', n.v)); break;
      case 'strong': case 'em': case 'del': case 'u': {
        const tag = { strong: 'strong', em: 'em', del: 's', u: 'u' }[n.t];
        const span = el(tag);
        renderInline(span, n.c, ctx);
        parent.append(span);
        break;
      }
      case 'spoiler': {
        const s = el('span', 'spoiler');
        concealable(s, n.g, ctx, mask(inlineLength(n.c)), () => renderInline(s, n.c, ctx));
        parent.append(s);
        break;
      }
      case 'link': {
        const href = safeHref(n.href);
        if (!href) { parent.append(document.createTextNode(n.v)); break; }
        const a = el('a', 'chat-link', n.v);
        a.href = href;
        a.target = '_blank';
        a.rel = 'noopener noreferrer nofollow';
        parent.append(a);
        break;
      }
      case 'mention': {
        const chip = el('span', 'men', n.v);
        if (ctx.isMe?.(n.name)) chip.classList.add('is-me');
        parent.append(chip);
        break;
      }
      case 'emoji': {
        const node = ctx.emoji?.(n.code);
        parent.append(node || document.createTextNode(n.v));
        break;
      }
      default: break;
    }
  }
}

// ---------------------------------------------------------------- grouping

/** Bursts from one author within this gap share one avatar and name line. */
export const GROUP_GAP_MS = 7 * 60 * 1000;

/**
 * Whether `cur` continues `prev`'s group (Discord's rules): same author, both
 * ordinary messages, within GROUP_GAP_MS on the same day, and `cur` is not a
 * reply. Event rows and the NEW divider (the caller passes breakBefore)
 * always start a new group.
 */
export function continuesGroup(prev, cur, { breakBefore = false } = {}) {
  if (!prev || !cur || breakBefore) return false;
  if (prev.kind || cur.kind || cur.reply_to_seq != null) return false;
  if (prev.author_id == null || prev.author_id !== cur.author_id) return false;
  const gap = cur.created_at_ms - prev.created_at_ms;
  if (!(gap >= 0 && gap < GROUP_GAP_MS)) return false;
  const a = new Date(prev.created_at_ms), b = new Date(cur.created_at_ms);
  return a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
}

// ----------------------------------------------------------- slash commands
//
// The mockup's list (/stream, /stats, /sound, /nick, /shrug) plus the ones
// that map to features the client already has. `needs` names a later work
// package; such commands are listed disabled with the reason.

export const SLASH_COMMANDS = [
  { name: 'stream', args: '', desc: 'Go live in your voice channel', action: 'golive', aliases: ['golive'] },
  { name: 'watch', args: '[name]', desc: 'Watch a live stream without joining voice', action: 'watch' },
  { name: 'join', args: '[room]', desc: 'Join a voice room', action: 'join' },
  { name: 'leave', args: '', desc: 'Leave the call', action: 'leave' },
  { name: 'mute', args: '', desc: 'Mute or unmute your microphone', action: 'mute' },
  { name: 'deafen', args: '', desc: 'Deafen or undeafen', action: 'deafen' },
  { name: 'sound', args: '', desc: 'Play a soundboard clip', action: 'sound' },
  { name: 'nick', args: '<name>', desc: 'Change your name here', action: 'nick' },
  { name: 'stats', args: '', desc: 'Show call and stream stats', action: 'stats' },
  { name: 'shrug', args: '[text]', desc: '¯\\_(ツ)_/¯', text: (a) => (a ? a + ' ' : '') + '¯\\\\\\_(ツ)\\_/¯' },
  { name: 'me', args: '<action>', desc: 'Say something as an action', text: (a) => a ? '_' + a.replace(/[\\_]/g, '\\$&') + '_' : '' },
  { name: 'spoiler', args: '<text>', desc: 'Hide text until clicked', text: spoilerText },
];

// /spoiler text. The lexer finds the bar runs that could pair, the same way
// a message is read, and only those get a backslash per bar: code spans and
// fences are never touched, so they read back exactly as typed. One line
// without code becomes an inline ||spoiler||. Anything with code, several
// lines, or an edge an inline pair would trip on goes between lines holding
// only "||" as one block (a fence left open is closed first, which leaves
// its code as it was).
function spoilerText(a) {
  const src = String(a ?? '').replace(/\r\n/g, '\n');
  if (!src.trim()) return '';
  const doc = lex(src);
  let body = '', at = 0;
  for (const bar of doc.bars) {
    body += src.slice(at, bar.at) + bar.v.replace(/\|/g, '\\|');
    at = bar.at + bar.v.length;
  }
  body += src.slice(at);
  if (!/[\n`]/.test(src) && !/^[\s|]|[\s|\\]$/.test(body)) return '||' + body + '||';
  const last = doc.blocks[doc.blocks.length - 1];
  return '||\n' + body + (last?.type === 'code' && last.open ? '\n```' : '') + '\n||';
}

/** Commands matching what is typed after "/" (before any space), best first. */
export function slashMatches(input) {
  const m = /^\/([a-z]*)$/i.exec(input);
  if (!m) return [];
  const q = m[1].toLowerCase();
  const starts = SLASH_COMMANDS.filter((c) => c.name.startsWith(q) || c.aliases?.some((a) => a.startsWith(q)));
  return starts.sort((a, b) => Number(!a.name.startsWith(q)) - Number(!b.name.startsWith(q)));
}

/** A typed command line as { command, args }, or null for ordinary text. */
export function parseSlash(input) {
  const m = /^\/([a-z]+)(?:\s+([\s\S]*))?$/i.exec(input.trim());
  if (!m) return null;
  const name = m[1].toLowerCase();
  const command = SLASH_COMMANDS.find((c) => c.name === name || c.aliases?.includes(name));
  return command ? { command, args: (m[2] || '').trim() } : null;
}

// ------------------------------------------------------------ @mentions
//
// The composer's member list (W2): typing "@" after a space (or at the
// start) lists members whose name matches what follows, up to the caret.
// A name may hold spaces, so the query may too, as long as some name still
// starts with it. Picking one writes "@Name " (the host's mention rule,
// src/mentions.rs: "@" then a member name, compared case-insensitively).

const WORD_CHAR = /[\p{L}\p{N}_]/u;
/**
 * The mention being typed before `caret` in `text`: { start, query } (start:
 * the index of "@"), or null when the caret is not in one.
 */
export function mentionQuery(text, caret, names = []) {
  const before = text.slice(0, caret);
  const at = before.lastIndexOf('@');
  if (at < 0 || caret - at > 33) return null;
  if (at > 0 && (WORD_CHAR.test(before[at - 1]) || before[at - 1] === '`')) return null;
  const query = before.slice(at + 1);
  if (/[\n@`]/.test(query) || /^\s/.test(query)) return null;
  if (/\s/.test(query)) {
    const q = query.toLowerCase();
    if (!names.some((n) => n.toLowerCase().startsWith(q))) return null;
  }
  return { start: at, query };
}
/**
 * Members matching `query`, best first: the name starts with it, then a word
 * of the name does, then it appears anywhere; alphabetical within each.
 * `people`: [{ id, name }]. At most `limit`.
 */
export function mentionMatches(people, query, limit = 8) {
  const q = query.toLowerCase();
  const rank = (name) => {
    const n = name.toLowerCase();
    if (!q || n.startsWith(q)) return 0;
    if (n.split(/[\s._-]+/).some((w) => w.startsWith(q))) return 1;
    return n.includes(q) ? 2 : -1;
  };
  return people
    .map((p) => ({ p, r: rank(p.name) }))
    .filter((x) => x.r >= 0 && x.p.name.trim())
    .sort((a, b) => a.r - b.r || a.p.name.localeCompare(b.p.name, undefined, { sensitivity: 'base' }))
    .slice(0, limit)
    .map((x) => x.p);
}

// ------------------------------------------------------------ emoji search
//
// Chat words the Unicode names and gemoji tags leave out.
export const EMOJI_ALIASES = {
  lol: ['😂', '🤣', '😆'], lmao: ['🤣', '😂'], rofl: ['🤣'], haha: ['😆', '😂', '😄'], omg: ['😱', '😮'],
  wow: ['😮', '🤩'], ty: ['🙏'], thx: ['🙏'], thanks: ['🙏'], gg: ['🤝', '👏'], ok: ['👌', '👍'],
  yes: ['✅', '👍'], no: ['❌', '👎'], lit: ['🔥'], sad: ['😢', '😞'], cry: ['😭', '😢'], love: ['❤️', '😍'],
  heart: ['❤️'], hi: ['👋'], bye: ['👋'], shrug: ['🤷'], facepalm: ['🤦'], party: ['🥳', '🎉'],
};
/**
 * How well an emoji row ([emoji, name, keywords, …]) matches the typed
 * `terms` (lower case), lower is better, -1 for no match: the whole name,
 * the emoji itself, its short name or a chat alias first; then a whole word of the name, a whole
 * keyword, a name word's start, a keyword's start; then anywhere in the
 * name or keywords. A row with several terms ranks by its weakest term.
 */
export function emojiRank(row, terms) {
  if (!terms.length) return 0;
  const name = row[1].toLowerCase();
  const query = terms.join(' ');
  if (name === query || row[0] === query) return 0;
  // Its short name (the first gemoji alias, as in :smile:), then a chat alias.
  if ((row[2] || '').toLowerCase().split(' ')[0] === query.replace(/ /g, '_')) return 1;
  const alias = terms.length === 1 ? (EMOJI_ALIASES[query] || []).indexOf(row[0]) : -1;
  if (alias >= 0) return 1 + (alias + 1) / 10;
  const nameWords = name.split(/[\s:,_-]+/).filter(Boolean);
  const keyWords = (row[2] || '').toLowerCase().split(/[\s:,_-]+/).filter(Boolean);
  const hay = name + ' ' + (row[2] || '').toLowerCase();
  let worst = 0;
  for (const t of terms) {
    let r;
    if (row[0] === t || nameWords.includes(t)) r = 2;
    else if (keyWords.includes(t)) r = 3;
    else if (nameWords.some((w) => w.startsWith(t))) r = 4;
    else if (keyWords.some((w) => w.startsWith(t))) r = 5;
    else if (t.length >= 2 && hay.includes(t)) r = 6;
    else return -1;
    worst = Math.max(worst, r);
  }
  return worst;
}
/** The rows matching `terms`, best first (stable: Unicode order within a rank). */
export function emojiSearch(rows, terms) {
  const out = [];
  rows.forEach((row, i) => {
    const r = emojiRank(row, terms);
    if (r >= 0) out.push([r, i, row]);
  });
  out.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  return out.map((x) => x[2]);
}

// ------------------------------------------------------------ read state
//
// Read markers live on the host (work package 4): a read state per channel,
// { channel_id, last_read_seq, latest_seq, unread, mentions, level, muted,
// mute_left_ms, version, change_seq, last_other_seq, last_mention_seq,
// sampled_ms, muted_until_ms }. Every reply and event carries whole states;
// these helpers order them and say what the sidebar and rail show.

export const READ_COUNTERS = ['version', 'latest_seq', 'change_seq'];
const READ_COUNT_CAP = 100;

/** Event kinds excluded from unread counts, read markers, and NEW dividers
 *  (matching the host's `counted_kind!` in src/history/read_state.rs):
 *  member arrivals, legacy voice join/leave rows, and stream activity rows
 *  (`live` / `stream_end`) even when stream activity is shown in chat. */
export const ACTIVITY_ROW_KINDS = new Set(['join', 'voice_join', 'voice_leave', 'live', 'stream_end']);

/** True when `m` is an activity/system row that never carries unread counts
 *  or the NEW divider. */
export function isActivityRow(m) {
  return !!m?.kind && ACTIVITY_ROW_KINDS.has(m.kind);
}

/** True when `m` is a row from someone else that can count as unread and
 *  carry the NEW divider. */
export function isUnreadRow(m, me) {
  return !!m && m.author_id !== me && !isActivityRow(m);
}

/** A well-formed read state from the host, or null. */
export function readState(s) {
  if (!s || typeof s !== 'object' || !Number.isSafeInteger(s.channel_id)) return null;
  for (const k of ['last_read_seq', 'unread', 'mentions', ...READ_COUNTERS]) if (!Number.isSafeInteger(s[k]) || s[k] < 0) return null;
  if (s.level != null && !['all', 'mentions', 'nothing'].includes(s.level)) return null;
  return s;
}

/** True when `next` may replace `held`: none of its counters is lower (the
 * host only ever raises them). With every counter equal, the later sample
 * wins (`sampled_ms`, the host's clock): a reply that was slow to arrive
 * cannot bring back a timed mute a later state saw end. */
export function newerReadState(held, next) {
  if (!readState(next)) return false;
  if (!held) return true;
  if (!READ_COUNTERS.every((k) => next[k] >= held[k])) return false;
  const tied = READ_COUNTERS.every((k) => next[k] === held[k]);
  return !(tied && Number.isSafeInteger(next.sampled_ms) && Number.isSafeInteger(held.sampled_ms) && next.sampled_ms < held.sampled_ms);
}

/** What a newer state says arrived, for notifications: the counts stop at
 * the host's cap, arrivals do not. Everything the held state names was seen
 * (its arrivals, or its newest message if it names none), and so was
 * `notified`, the newest seq already considered here. A message from
 * someone else (`last_other_seq`) or a mention (`last_mention_seq`) past
 * that and past the marker is one; a muted
 * channel or one whose level leaves it out says none, but still moves the
 * mark (unmuting later does not announce old messages).
 * Returns { kind: 'mention' | 'message' | null, notified }. */
export function arrival(held, next, notified = null) {
  const seqOf = (s, k) => (Number.isSafeInteger(s?.[k]) ? s[k] : 0);
  // A held state without them (saved by an older page): nothing up to its
  // newest message is an arrival.
  const seen = Math.max(notified ?? 0, Number.isSafeInteger(held?.last_other_seq)
    ? Math.max(held.last_other_seq, seqOf(held, 'last_mention_seq'))
    : seqOf(held, 'latest_seq'));
  const other = seqOf(next, 'last_other_seq'), mention = seqOf(next, 'last_mention_seq');
  // Work package 6: the newest mention in a thread reply still unread in
  // its thread. Its thread's marker already decided that (the host's), so
  // it is judged against what was notified, never the feed's marker: a
  // reply's seq can sit below a feed read past it.
  const threadMention = seqOf(next, 'last_thread_mention_seq');
  const mark = Math.max(seen, other, mention, threadMention);
  const readSeq = seqOf(next, 'last_read_seq');
  const past = Math.max(seen, readSeq);
  const view = unreadView(next);
  if (view.muted) return { kind: null, notified: mark };
  if (view.level !== 'nothing' && (mention > past || threadMention > seen)) return { kind: 'mention', notified: mark };
  if (view.level === 'all' && other > past) {
    // The invite itself rings via voice_invite. Stay quiet only when this
    // arrival is solely that invite row — if another unread message arrived
    // alongside it before the invite, notify instead of advancing silently
    // past both.
    if (next?.last_other_is_voice_invite === true) {
      const nextUnread = Number.isSafeInteger(next.unread) ? next.unread : null;
      const heldUnread = Number.isSafeInteger(held?.unread) ? held.unread : null;
      let inviteOnly = other - past === 1;
      if (!inviteOnly && nextUnread != null) {
        if (nextUnread <= 1) {
          inviteOnly = true;
        } else if (seen <= readSeq) {
          inviteOnly = false;
        } else if (
          heldUnread != null &&
          seqOf(held, 'last_read_seq') === readSeq &&
          heldUnread < READ_COUNT_CAP &&
          nextUnread < READ_COUNT_CAP &&
          seen >= seqOf(held, 'last_other_seq')
        ) {
          inviteOnly = nextUnread - heldUnread <= 1;
        }
      }
      if (inviteOnly) return { kind: null, notified: mark };
    }
    return { kind: 'message', notified: mark };
  }
  return { kind: null, notified: mark };
}

/** A state as the reader sees it once this device has read up to `seq`
 * (a mark the host has not confirmed yet): nothing at or before it counts.
 * Work package 6: `unread` and `mentions` count the main feed only, read to
 * its newest message at `latest_main_seq` (replies share the seq space, so
 * `latest_seq` can be a reply's); replies' counts (`threads`,
 * `thread_unread_total`, `thread_mentions_total`) are read in their
 * threads and stay. */
export function withLocalRead(s, seq) {
  if (!s || seq == null || seq <= s.last_read_seq) return s;
  // A later join row (work package 11) or a thread reply (work package 6)
  // can advance latest_seq while every countable message is already covered
  // by this device's read: the host's main-feed marks say what counts. Older
  // hosts expose only latest_main_seq, or only latest_seq.
  const newest = s.last_other_seq != null ? Math.max(s.last_other_seq, s.last_mention_seq ?? 0)
    : Number.isSafeInteger(s.latest_main_seq) ? s.latest_main_seq : s.latest_seq;
  return seq >= newest ? { ...s, last_read_seq: seq, unread: 0, mentions: 0 } : s;
}

/** Mentions a channel row shows: the main feed's and, with work package 6,
 * those in thread replies still unread in their threads (exact however
 * many threads `threads` leaves out). */
export function mentionTotal(s) {
  const n = (k) => (Number.isSafeInteger(s?.[k]) && s[k] > 0 ? s[k] : 0);
  return n('mentions') + n('thread_mentions_total');
}

/** What a channel row shows. `open`: the channel is on screen, so it shows
 * nothing new. Levels: all (the default) shows every unread message bold,
 * mentions only mentions, nothing neither. A muted channel is dimmed and
 * labelled, and bold only for mentions its level still allows. */
export function unreadView(s, { open = false } = {}) {
  const level = s?.level || 'all';
  const muted = !!s?.muted;
  const mentions = !s || open || level === 'nothing' ? 0 : mentionTotal(s);
  const unread = !!s && !open && !muted && level === 'all' && s.unread > 0;
  return { level, muted, mentions, bold: unread || mentions > 0 };
}

/** Counts a number badge shows ("99+" past 99; the host stops at 100). */
export function badgeCount(n) {
  return n > 99 ? '99+' : String(n);
}

/** The rail's numbers: DMs with something new, and mentions in the
 * server's other channels. `states`: id -> state; `open`: the channel on
 * screen (counts nothing). */
export function railCounts(states, dmIds, open = null) {
  let dms = 0, mentions = 0;
  const isDm = new Set(dmIds);
  for (const [id, s] of states) {
    const view = unreadView(s, { open: id === open });
    if (isDm.has(id)) dms += view.bold ? 1 : 0;
    else mentions += view.mentions;
  }
  return { dms, mentions };
}

// ------------------------------------------------- direct messages inbox
//
// The rail's Noise mark swaps the channel list for the inbox (inbox option A).
// These helpers order and filter its rows; app.mjs draws them.

/** A name folded for matching: case and accents ignored. */
const fold = (text) => String(text || '').normalize('NFKD').replace(/\p{M}/gu, '').toLocaleLowerCase();

/** The conversations in inbox order: the most recent activity first where
 * the host reports it (`last_activity_ms`), otherwise the host's order,
 * which lists the newest conversation first. Rows never move because they
 * were read. `query`: only names containing it (case and accents ignored). */
export function inboxEntries(dms, query = '') {
  const want = fold(query).trim();
  const listed = (Array.isArray(dms) ? dms : []).map((d, at) => ({ d, at }))
    .filter(({ d }) => !want || fold(d?.name).includes(want));
  const when = (d) => (Number.isSafeInteger(d?.last_activity_ms) ? d.last_activity_ms : null);
  listed.sort((a, b) => {
    const x = when(a.d), y = when(b.d);
    if (x != null && y != null && x !== y) return y - x;
    if ((x == null) !== (y == null)) return x == null ? 1 : -1;
    return a.at - b.at;
  });
  return listed.map(({ d }) => d);
}

/** How long ago, as an inbox row shows it: "now", "8m", "2h", "1d", "3w";
 * '' without a time. */
export function inboxAgo(ms, now = Date.now()) {
  if (!Number.isSafeInteger(ms)) return '';
  const min = Math.floor(Math.max(0, now - ms) / 60_000);
  if (min < 1) return 'now';
  if (min < 60) return min + 'm';
  const h = Math.floor(min / 60);
  if (h < 24) return h + 'h';
  const d = Math.floor(h / 24);
  return d < 7 ? d + 'd' : Math.floor(d / 7) + 'w';
}
