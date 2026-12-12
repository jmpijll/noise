// Threads and pins (UX work package 6, mockup `parts: thrp` and the chat
// thread row): the DOM-free part, tested by `node --test scripts/test-threads.mjs`.
//
// A thread is one level deep: replies to a root message, kept in the root's
// channel and synced with it (each reply carries `thread_root_seq`, the
// root's seq). The main feed leaves replies out; the root shows a summary
// (`thread` from the host: reply count, the latest reply's seq, time and
// author) and the thread pane shows the replies. The member's unread state
// per thread comes with the channel's read state (`threads`: one entry per
// thread with unread replies). A pinned message carries `pinned` ({ by,
// at_ms }); `list_pins` returns the channel's pins whole. See the Host
// contract in docs/ux-hillclimb/IMPLEMENTATION.md (work package 6).

/** Pins per channel, as the host enforces it. */
export const MAX_PINS = 50;

/** True for a reply in a thread (never drawn in the main feed). */
export function isThreadReply(m) {
  return m?.thread_root_seq != null;
}

/** Whether `m` can be a thread's root: an ordinary message on the host
 * (not a system row, not itself a reply in a thread, not a queued item). */
export function canHaveThread(m) {
  return !!m && !m.kind && !isThreadReply(m) && Number.isSafeInteger(m.message_id) && Number.isSafeInteger(m.seq);
}

/** Whether `m` can be pinned: an ordinary message of the main feed. */
export const canPinMessage = canHaveThread;

/** Who may pin and unpin: either member in a direct message; in a server
 * channel, whoever has manage_messages there (`manages`, from the
 * permission model) or, on a host before it, moderators and the owner. */
export function canPin(me, channel, manages = undefined) {
  if (!me || !channel) return false;
  if (channel.isDm) return true;
  return manages ?? ['owner', 'moderator'].includes(me.rank);
}

/** Splits a channel's messages (seq order) into the main feed and the
 * replies per root seq (each list in seq order). Replies whose root is not
 * held are kept under their root seq all the same. */
export function splitThreads(messages) {
  const feed = [];
  const replies = new Map();
  for (const m of messages || []) {
    if (!isThreadReply(m)) { feed.push(m); continue; }
    let list = replies.get(m.thread_root_seq);
    if (!list) replies.set(m.thread_root_seq, (list = []));
    list.push(m);
  }
  for (const list of replies.values()) list.sort((a, b) => a.seq - b.seq);
  return { feed, replies };
}

/** A root's summary: the host's (`root.thread`), or the replies held here
 * when the host's is missing or older than them. Null without replies.
 * { count, lastSeq, lastAt, lastAuthor }. */
export function threadSummary(root, replies = []) {
  const host = root?.thread;
  const last = replies.length ? replies[replies.length - 1] : null;
  const fromHost = host && Number.isSafeInteger(host.reply_count) && host.reply_count > 0
    ? { count: host.reply_count, lastSeq: host.last_reply_seq ?? 0, lastAt: host.last_reply_at_ms ?? 0, lastAuthor: host.last_author_id ?? null }
    : null;
  const local = last ? { count: replies.length, lastSeq: last.seq, lastAt: last.created_at_ms, lastAuthor: last.author_id } : null;
  if (fromHost && (!local || fromHost.lastSeq >= local.lastSeq)) return fromHost;
  if (!local) return null;
  // Replies the host's summary has not counted yet (it came with an older
  // page): the larger count, the newer last reply.
  return { ...local, count: Math.max(local.count, fromHost?.count ?? 0) };
}

/** The member's unread entry for one thread from the channel's read state,
 * or null when nothing in it is unread. */
export function threadUnread(state, rootSeq) {
  const list = Array.isArray(state?.threads) ? state.threads : [];
  const t = list.find((x) => x?.root_seq === rootSeq);
  return t && (t.unread > 0 || t.mentions > 0) ? t : null;
}

/** A read state as the reader sees it once this device has read threads up
 * to `reads` (root seq -> seq, while the mark is in flight): a thread read
 * to its newest reply has nothing unread, and its unread and mentions leave
 * the channel's thread totals (`thread_unread_total`,
 * `thread_mentions_total`). The main feed's `unread` and `mentions` never
 * hold replies. A thread `threads` leaves out (past its 50) waits for the
 * host's state. */
export function withThreadReads(state, reads) {
  if (!state || !reads?.size || !Array.isArray(state.threads)) return state;
  let mentions = state.thread_mentions_total ?? 0, unread = state.thread_unread_total ?? 0;
  const threads = state.threads.filter((t) => {
    const seq = reads.get(t.root_seq);
    if (seq == null || seq < (t.latest_seq ?? Infinity)) return true;
    mentions = Math.max(0, mentions - (t.mentions || 0));
    unread = Math.max(0, unread - (t.unread || 0));
    return false;
  });
  if (threads.length === state.threads.length) return state;
  const read = { ...state, threads };
  if (Number.isSafeInteger(state.thread_mentions_total)) read.thread_mentions_total = mentions;
  if (Number.isSafeInteger(state.thread_unread_total)) read.thread_unread_total = unread;
  // The thread's mention was the newest unread one: nothing left to notify.
  if (mentions === 0 && read.last_thread_mention_seq) read.last_thread_mention_seq = 0;
  return read;
}

/** The first reply from someone else after `lastReadSeq` (where the pane
 * draws "new"), or null. */
export function firstNewReply(replies, lastReadSeq, me) {
  if (lastReadSeq == null) return null;
  return (replies || []).find((r) => r.seq > lastReadSeq && r.author_id !== me) || null;
}

/** The channel's threads for the Threads list: roots with replies, newest
 * activity first. Each { root, summary, unread }. */
export function threadList(feed, replies, state = null) {
  const out = [];
  for (const root of feed || []) {
    if (!canHaveThread(root)) continue;
    const summary = threadSummary(root, replies?.get(root.seq) || []);
    if (!summary) continue;
    out.push({ root, summary, unread: !!threadUnread(state, root.seq) });
  }
  return out.sort((a, b) => b.summary.lastAt - a.summary.lastAt || b.root.seq - a.root.seq);
}

/** Pinned messages, newest pin first: the host's list (`list_pins`, which
 * holds pins older than this device keeps), with the messages held here
 * over it (they are as new as the last sync: a pin or unpin since the list
 * was fetched shows at once). Without the host's list, what is held here. */
export function pinnedList(local, remote = null) {
  const byId = new Map();
  if (Array.isArray(remote)) {
    for (const m of remote) if (m?.pinned && Number.isSafeInteger(m.message_id) && Number.isSafeInteger(m.seq)) byId.set(m.message_id, m);
  }
  for (const m of local || []) {
    if (!canPinMessage(m)) continue;
    if (m.pinned) byId.set(m.message_id, m);
    else byId.delete(m.message_id);
  }
  return [...byId.values()].sort((a, b) => (b.pinned.at_ms ?? 0) - (a.pinned.at_ms ?? 0) || b.seq - a.seq);
}

/** "1 reply", "3 replies". */
export function replyCount(n) {
  return n === 1 ? '1 reply' : n + ' replies';
}

/** How long ago, as the thread row says it ("2 min ago"). */
export function ago(ms, now = Date.now()) {
  const s = Math.max(0, Math.round((now - ms) / 1000));
  if (s < 45) return 'just now';
  const min = Math.round(s / 60);
  if (min < 60) return min + ' min ago';
  const h = Math.round(min / 60);
  if (h < 24) return h + ' h ago';
  const d = Math.round(h / 24);
  return d === 1 ? 'yesterday' : d + ' days ago';
}

/** A thread's title from its root's visible text (spoilers already
 * concealed by the caller): the first clause of the first line, so
 * "config that fixed my stutter, for anyone on dual GPU:" reads "config
 * that fixed my stutter". At most `max` characters. */
export function threadTitle(text, max = 60) {
  const line = String(text || '').split('\n').map((l) => l.trim()).find(Boolean) || '';
  const clause = /^(.{8,}?)[,.;:!?](?:\s|$)/u.exec(line);
  const title = (clause ? clause[1] : line).trim();
  return title.length > max ? title.slice(0, max - 1).trimEnd() + '…' : title;
}

/** What a message is called where it is named in a line (a thread's
 * title, a reply's quote) when it shows no words of its own: the whole
 * body a single GIF, image or other link, or no body and only files
 * (owner feedback 1: never the raw URL). `text` and `links` are what the
 * message shows (spoilers concealed, links outside them); `files` its
 * attachments. Returns { text, kind, link, file }: kind 'text' for a
 * message with words (text unchanged), else 'gif', 'image', 'video',
 * 'link' or 'file' with the link or (first) file it is, or 'empty'. */
export function messageGist({ text = '', links = [], files = [] } = {}) {
  const words = String(text || '').trim();
  const lone = links.length === 1 && words === links[0] ? links[0] : null;
  if (words && !lone) return { text: words, kind: 'text', link: null, file: null };
  if (lone) {
    let url = null;
    try { url = new URL(lone); } catch {}
    const path = url?.pathname ?? '';
    const host = (url?.hostname ?? '').replace(/^(www|m)\./i, '');
    if (/\.gif$/i.test(path)) return { text: 'GIF', kind: 'gif', link: lone, file: null };
    if (/\.(webp|png|jpe?g|avif)$/i.test(path)) return { text: 'Image', kind: 'image', link: lone, file: null };
    if (/^(youtube\.com|youtu\.be)$/i.test(host)) return { text: 'YouTube video', kind: 'video', link: lone, file: null };
    return { text: host ? 'Link to ' + host : 'Link', kind: 'link', link: lone, file: null };
  }
  const list = Array.isArray(files) ? files : [];
  if (!list.length) return { text: '', kind: 'empty', link: null, file: null };
  const isImage = (f) => /^image\//.test(String(f?.content_type ?? f?.type ?? ''));
  const image = list.find(isImage);
  if (list.length > 1) return { text: (image && list.every(isImage) ? list.length + ' images' : list.length + ' files'), kind: image ? 'image' : 'file', link: null, file: image ?? list[0] };
  const f = list[0];
  if (isImage(f)) return { text: String(f.content_type ?? f.type) === 'image/gif' ? 'GIF' : 'Image', kind: 'image', link: null, file: f };
  return { text: String(f.filename ?? f.name ?? 'File'), kind: 'file', link: null, file: f };
}
