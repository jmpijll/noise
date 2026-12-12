// A search result's window of older messages (UX work package 5): the
// host's messages around a result this device no longer keeps (the
// `context` op), drawn in the feed above the kept rows until the reader
// goes back to the present. One owner for it: `{ channel, around, rows,
// rev, token }` (rev: the history revision it was installed at; token: the
// request it came from).
//
// It is never stored and never read or counted as new (app.mjs
// feedReadable, unreadRows). Its rows carry the same content identity as
// cached rows (app.mjs contentId), so they follow the same signals:
// - the content signal (app.mjs messageContent, from every committed sync,
//   expiry and render) replaces an edited row and takes a gone one out (an
//   eviction from this device's cache is not a change: the host keeps it);
// - a channel's read state leaving (app.mjs dropReadState: access lost, a
//   lapsed lease, the channel gone) and a session teardown (a lock, a
//   sign-out, a removal) drop it;
// - the host's rows replace its rows whole on every committed sync of the
//   channel (update: reactions too, which the content signal leaves out);
// - its rows expire by the host's retention, on the host's clock.
// A reply is installed only for the request still wanted, and only if no
// committed change since the request touched the rows it covers;
// otherwise it is asked for again (showInFeed).

export class ContextWindow {
  // idOf(channel, msg): the content id (app.mjs contentId). changed(): the
  // page draws the feed again (batched).
  constructor({ idOf, changed }) {
    this.idOf = idOf;
    this.changed = changed;
    this.win = null;
    // The request still wanted ({ token, channel, around, rev, sentAt,
    // touched, all }): the rows committed changes touched since it was sent.
    // Only the one wanted is tracked; it goes once answered or cancelled.
    this.asked = null;
    this.token = 0;
    // The history revision: moves with every committed change (any channel).
    this.rev = 0;
    this.timer = 0;
    this.queued = false;
  }

  // ------------------------------------------------------------ revisions

  /** A committed change to channel `c`'s history (the store's 'synced'):
   *  the rows the host's word covers (`host`), or all of them (`complete`:
   *  a snapshot reset). Evictions are not changes. */
  touch(c, { host = null, complete = false } = {}) {
    if (c == null || (!complete && !host?.size)) return;
    this.rev++;
    const a = this.asked;
    if (!a || a.channel !== c || a.token !== this.token) return;
    if (complete) a.all = true;
    for (const seq of host?.keys() ?? []) a.touched.add(seq);
  }

  // ------------------------------------------------------------ requests

  /** A request for the window around `seq` in `c`, sent now: earlier ones
   *  are no longer wanted. */
  begin(c, seq, now = Date.now()) {
    this.asked = { token: ++this.token, channel: c, around: seq, rev: this.rev, sentAt: now, touched: new Set(), all: false };
    return this.asked;
  }

  /** The one way to ask: a request for the window around `seq` in `c`
   *  (`fetch()`: the host's reply, or null), installed if `accept()` still
   *  holds when it comes. Its record lives exactly as long as the request:
   *  it unregisters itself when the reply is in, installed or not ('moved',
   *  'stale', 'missing', 'dropped': refused or no longer accepted), or as
   *  soon as it is cancelled. */
  async ask(c, seq, fetch, accept = () => true) {
    const req = this.begin(c, seq);
    try {
      const reply = await fetch();
      if (!reply || !accept()) return 'dropped';
      return this.install(req, reply);
    } finally {
      if (this.asked === req) this.asked = null;
    }
  }

  /** No reply asked for so far may be installed (a reset, a new search,
   *  another result picked, Esc): the request's record goes at once, so
   *  touch() records nothing more for it. */
  cancel() {
    this.token++;
    this.asked = null;
  }

  /** The host's reply to `req` (taken at local time `now`): 'installed';
   *  'moved' when it is no longer wanted; 'stale' when a change committed
   *  since the request touched what it covers (ask again); 'missing' when
   *  the result's message is not in it. Its rows' ages count from when the
   *  request was sent (the host read its clock after that, never before),
   *  so a reply that took long brings back nothing that expired meanwhile. */
  install(req, reply, now = Date.now()) {
    if (req.token !== this.token || this.asked !== req) return 'moved';
    this.asked = null;
    const rows = (Array.isArray(reply?.messages) ? reply.messages : [])
      .filter((m) => Number.isSafeInteger(m?.seq) && Number.isSafeInteger(m?.message_id) && Number.isFinite(m?.created_at_ms))
      .sort((a, b) => a.seq - b.seq);
    if (rows.length && (req.all || [...req.touched].some((s) => s >= rows[0].seq && s <= rows[rows.length - 1].seq))) return 'stale';
    const ttl = Number.isFinite(reply?.retention_secs) ? reply.retention_secs : null;
    const offset = Number.isFinite(reply?.server_time_ms) ? req.sentAt - reply.server_time_ms : 0;
    const live = rows.filter((m) => ttl == null || m.created_at_ms + ttl * 1000 + offset > now);
    if (!live.some((m) => m.seq === req.around)) return 'missing';
    this.clearTimer();
    this.win = { channel: req.channel, around: req.around, rows: live, rev: this.rev, token: req.token, ttl, offset };
    this.schedule(now);
    return 'installed';
  }

  // ------------------------------------------------------------ reading

  /** The window's rows for channel `c` (oldest first; none for another). */
  rowsFor(c) {
    return this.win && this.win.channel === c ? this.win.rows : [];
  }

  /** Is a window shown for channel `c`? */
  open(c) {
    return !!this.win && c != null && this.win.channel === c;
  }

  /** Is a window shown at all? */
  any() {
    return !!this.win;
  }

  // ------------------------------------------------------------ signals

  /** The content signal for content id `id` (app.mjs messageContent): the
   *  message as it is now, or null when it is gone (`why` 'evicted': this
   *  device dropped its copy; the host still has it, so the row stays). */
  content(id, msg, why = null) {
    const w = this.win;
    if (!w || typeof id !== 'string' || !id.startsWith(w.channel + ':')) return;
    const at = w.rows.findIndex((m) => this.idOf(w.channel, m) === id);
    if (at < 0) return;
    if (!msg) {
      if (why === 'evicted') return;
      w.rows.splice(at, 1);
    } else if (msg.kind && !w.rows[at].kind) {
      w.rows.splice(at, 1);
    } else {
      w.rows[at] = msg;
    }
    if (!w.rows.length) { this.win = null; this.clearTimer(); }
    this.redraw();
  }

  /** The host's word on channel `c`'s rows (a 'synced': `host`, seq to
   *  its row or null; `complete`: rows it leaves out are gone): the window
   *  takes its rows whole, reactions included (the content signal leaves
   *  those out), and loses the ones that went. */
  update(c, { host = null, complete = false } = {}) {
    const w = this.win;
    if (!w || w.channel !== c || (!host?.size && !complete)) return;
    const shown = (m) => JSON.stringify([m.body ?? '', m.edited_at_ms ?? null, m.reactions ?? null, m.kind ?? null, m.event ?? null, m.reply_to_seq ?? null,
      (m.attachments || []).map((f) => [f.attachment_id, f.sha256])]);
    let changed = false;
    const rows = [];
    for (const m of w.rows) {
      if (!host?.has(m.seq)) {
        if (complete) changed = true;
        else rows.push(m);
        continue;
      }
      const h = host.get(m.seq);
      if (!h || h.message_id !== m.message_id || (h.kind && !m.kind)) { changed = true; continue; }
      if (shown(h) !== shown(m)) { changed = true; rows.push(h); } else rows.push(m);
    }
    if (!changed) return;
    w.rows = rows;
    if (!rows.length) { this.win = null; this.clearTimer(); }
    this.redraw();
  }

  /** The host's retention and clock as a sync saw them (`{secs, offset}`,
   *  offset: local minus host time, from when that request was sent): the
   *  window's rows expire by the newest estimate. */
  policy(c, retention) {
    const w = this.win;
    if (!w || w.channel !== c || !retention || !('secs' in retention)) return;
    w.ttl = Number.isFinite(retention.secs) ? retention.secs : null;
    if (Number.isFinite(retention.offset)) w.offset = retention.offset;
    this.expire();
  }

  /** The window goes (for channel `c` only, when given): true if it was
   *  there. Replies asked for before are no longer wanted. */
  drop(c = null) {
    if (c == null || this.asked?.channel === c) this.cancel();
    if (!this.win || (c != null && this.win.channel !== c)) return false;
    this.cancel();
    this.win = null;
    this.clearTimer();
    return true;
  }

  // ------------------------------------------------------------ expiry

  expire(now = Date.now()) {
    const w = this.win;
    if (!w) return;
    const before = w.rows.length;
    if (w.ttl != null) w.rows = w.rows.filter((m) => m.created_at_ms + w.ttl * 1000 + w.offset > now);
    if (!w.rows.length) { this.win = null; this.clearTimer(); }
    else this.schedule(now);
    if (w.rows.length !== before) this.redraw();
  }

  schedule(now = Date.now()) {
    this.clearTimer();
    const w = this.win;
    if (!w || w.ttl == null) return;
    const next = Math.min(...w.rows.map((m) => m.created_at_ms + w.ttl * 1000 + w.offset));
    this.timer = setTimeout(() => { this.timer = 0; this.expire(); }, Math.min(2 ** 31 - 1, Math.max(0, next - now + 1)));
  }

  clearTimer() {
    clearTimeout(this.timer);
    this.timer = 0;
  }

  redraw() {
    if (this.queued) return;
    this.queued = true;
    queueMicrotask(() => { this.queued = false; this.changed(); });
  }
}

// ------------------------------------------------------------ feed window
// The rows the feed draws (rc.3 PERF-01). A channel keeps its whole retained
// history (thousands of messages); the feed mounts one run of its rows, at
// most `max` (about 160 by default), and moves the run as the reader
// scrolls near either end of it (`edge`: one and a half screens), keeping
// the first row in view where it was (app.mjs renderFeed's anchor). A jump
// (to unread, a reply's original, a search result, a thread root or a pin)
// aims the run at its row first (`aim`); the present is the run's tail.
// What every row is (key, seq, time, who wrote it) stays known for all of
// them (`rows`), so the unread bar counts the whole channel, drawn or not.
// A channel with no more rows than `max` is drawn whole, as before.
export class FeedWindow {
  constructor({ size = 160, step = 100, max = 320, edge = 1.5 } = {}) {
    Object.assign(this, { size, step, max, edge });
    this.reset();
  }

  reset() {
    this.channel = null;
    this.start = 0;
    this.end = 0;
    this.total = 0;
    this.startKey = null;
    this.endKey = null;
    this.rows = [];
    this.index = new Map();
    this.target = null;
    this.grow = null;
  }

  // The run of `items` ({ key, ... }) to draw now, for `channel`: `fresh`
  // (the channel was just opened: at its NEW divider, `newKey`, when that is
  // far up, else its end), `atEnd` (the reader is at the present), `keep`:
  // keys that must stay drawn (an open editor, focus, a held row).
  pick(items, { channel, fresh = false, atEnd = false, newKey = null, keep = [] } = {}) {
    const n = items.length;
    const index = new Map();
    for (let i = 0; i < n; i++) index.set(items[i].key, i);
    const was = this.channel === channel && !fresh ? { start: index.get(this.startKey), end: index.get(this.endKey) } : null;
    const prevStart = this.start, prevEnd = this.end;
    this.channel = channel;
    this.rows = items;
    this.index = index;
    this.total = n;
    let start, end;
    const aimed = this.target != null ? this.find(this.target) : null;
    if (n <= this.max) { start = 0; end = n; }
    else if (aimed != null) {
      start = Math.max(0, Math.min(n - this.size, aimed - Math.floor(this.size / 2)));
      end = Math.min(n, start + this.size);
    } else if (fresh || !was) {
      const at = newKey != null ? index.get(newKey) : undefined;
      if (at != null && at < n - this.size / 2) {
        start = Math.max(0, at - 40);
        end = Math.min(n, start + this.size);
      } else { end = n; start = n - this.size; }
    } else {
      // The same run as before, by its end rows' keys (rows above or below
      // it may have come or gone). An end row that went (deleted, expired)
      // is placed off the one still there, the run as long as before, so
      // the run does not jump when rows above it went too; both gone, by
      // position.
      const span = Math.max(1, prevEnd - prevStart);
      if (was.start != null && was.end != null) { start = was.start; end = was.end + 1; }
      else if (was.end != null) { end = was.end + 1; start = Math.max(0, end - span); }
      else if (was.start != null) { start = was.start; end = Math.min(n, start + span); }
      else { start = Math.max(0, Math.min(prevStart, n - span)); end = Math.min(n, start + span); }
      if (atEnd) end = n;
      if (this.grow === 'up') start -= this.step;
      if (this.grow === 'down') end += this.step;
      start = Math.max(0, start);
      end = Math.min(n, Math.max(end, start + 1));
      if (end - start < this.size) {
        if (atEnd || this.grow === 'up') start = Math.max(0, end - this.size);
        else end = Math.min(n, start + this.size);
      }
      // Too long: the side away from where the reader is going goes; at
      // the present the present stays (growing up there would otherwise
      // drop the tail and the feed would stick back to it, over and over).
      if (end - start > this.max) {
        if (this.grow === 'up' && !atEnd) end = start + this.max;
        else start = end - this.max;
      }
    }
    // Rows that must stay (an editor, focus, a held row) stretch the run,
    // but never past `max`: one far away (focus left near the end while
    // the reader scrolls up, an editor open on an old message during a
    // jump) would draw thousands of rows. A jump stretches for none: it
    // moves where the reader is. What is left out goes (the page sets an
    // editor's text aside).
    if (aimed == null) {
      for (const key of keep) {
        const at = index.get(key);
        if (at == null) continue;
        const s = Math.min(start, at), e = Math.max(end, at + 1);
        if (e - s <= this.max) { start = s; end = e; }
      }
    }
    this.target = null;
    this.grow = null;
    Object.assign(this, { start, end, startKey: items[start]?.key ?? null, endKey: items[end - 1]?.key ?? null });
    return start === 0 && end === n ? items : items.slice(start, end);
  }

  // The index of the row `want` names: a key, or { seq } (a message's row).
  find(want) {
    if (typeof want === 'string') return this.index.get(want) ?? null;
    if (want && Number.isSafeInteger(want.seq)) {
      for (let i = 0; i < this.rows.length; i++) if (this.rows[i].seq === want.seq && !this.rows[i].window) return i;
      for (let i = 0; i < this.rows.length; i++) if (this.rows[i].seq === want.seq) return i;
    }
    return null;
  }
  // Whether a row is in the channel's rows at all, and whether it is drawn.
  has(want) { return this.find(want) != null; }
  drawn(want) {
    const at = this.find(want);
    return at != null && at >= this.start && at < this.end;
  }
  // The next pick centres the run on `want`'s row (a jump).
  aim(want) { this.target = want; }
  // The next pick takes the run to the present.
  toTail() { this.target = null; this.grow = null; this.start = Math.max(0, this.total - this.size); this.end = this.total; this.startKey = this.rows[this.start]?.key ?? null; this.endKey = this.rows[this.end - 1]?.key ?? null; }
  atTail() { return this.end >= this.total; }
  atHead() { return this.start <= 0; }

  // Scrolled near an end of the run with more rows past it: which way to
  // grow ('up', 'down'), or null. Never both ends at once: the reach is at
  // most half of what scrolls (a short run on a tall screen would grow up,
  // then down, then up again).
  wants(feed) {
    if (this.total <= this.max && this.atHead() && this.atTail()) return null;
    const scrolls = feed.scrollHeight - feed.clientHeight;
    // Nothing to scroll yet with more rows above: grow up.
    if (scrolls <= 0) return !this.atHead() ? 'up' : !this.atTail() ? 'down' : null;
    const reach = Math.min(feed.clientHeight * this.edge, scrolls / 2);
    if (!this.atHead() && feed.scrollTop < reach) return 'up';
    if (!this.atTail() && feed.scrollHeight - feed.scrollTop - feed.clientHeight < reach) return 'down';
    return null;
  }
}
