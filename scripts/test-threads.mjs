// Unit tests for threads and pins (src/browser/threads.mjs, work package 6)
// and the read-state rules chat.mjs keeps for them (thread mentions stay when
// the main feed is read, past the 50 threads a state lists; a thread mention
// notifies by its thread's marker). Pure functions only; the pane, rows and lists are
// covered by scripts/browser/threads.mjs in headless Chromium.
//
//   node --test --test-isolation=none scripts/test-threads.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  MAX_PINS, isThreadReply, canHaveThread, canPinMessage, canPin, splitThreads, threadSummary,
  threadUnread, withThreadReads, firstNewReply, threadList, pinnedList, replyCount, ago, threadTitle, messageGist,
} from '../src/browser/threads.mjs';
import { withLocalRead, arrival, unreadView, mentionTotal } from '../src/browser/chat.mjs';

const msg = (seq, extra = {}) => ({ seq, message_id: 1000 + seq, author_id: 1, created_at_ms: seq * 1000, body: 'm' + seq, ...extra });
const reply = (seq, root, extra = {}) => msg(seq, { thread_root_seq: root, ...extra });

test('the pin limit matches the Host contract', () => {
  assert.equal(MAX_PINS, 50);
});

test('what can have a thread, and be pinned', () => {
  assert.equal(isThreadReply(reply(5, 1)), true);
  assert.equal(isThreadReply(msg(5)), false);
  assert.equal(isThreadReply({ thread_root_seq: 0 }), true, 'seq 0 is still a root seq');
  assert.equal(canHaveThread(msg(1)), true);
  assert.equal(canHaveThread(reply(2, 1)), false, 'one level: a reply has no thread');
  assert.equal(canHaveThread(msg(3, { kind: 'live' })), false, 'system rows have none');
  assert.equal(canHaveThread({ body: 'queued', created_at_ms: 1 }), false, 'a queued item has none');
  assert.equal(canHaveThread(null), false);
  assert.equal(canPinMessage, canHaveThread);
});

test('who may pin: moderators and the owner, either member of a DM', () => {
  assert.equal(canPin({ rank: 'owner' }, { channel_id: 1 }), true);
  assert.equal(canPin({ rank: 'moderator' }, { channel_id: 1 }), true);
  assert.equal(canPin({ rank: 'member' }, { channel_id: 1 }), false);
  assert.equal(canPin({ rank: 'member' }, { channel_id: 9, isDm: true }), true);
  assert.equal(canPin(null, { channel_id: 1 }), false);
  assert.equal(canPin({ rank: 'owner' }, null), false);
});

test('splitThreads keeps replies out of the feed, by root, in seq order', () => {
  const { feed, replies } = splitThreads([msg(1), msg(2), reply(5, 1), reply(3, 1), msg(4), reply(6, 99)]);
  assert.deepEqual(feed.map((m) => m.seq), [1, 2, 4]);
  assert.deepEqual(replies.get(1).map((m) => m.seq), [3, 5]);
  assert.deepEqual(replies.get(99).map((m) => m.seq), [6], 'a reply whose root is not held is kept');
  assert.deepEqual(splitThreads(null), { feed: [], replies: new Map() });
});

test('threadSummary: the host\'s summary, or the replies held here when newer', () => {
  const host = { reply_count: 3, last_reply_seq: 9, last_reply_at_ms: 9000, last_author_id: 7 };
  assert.deepEqual(threadSummary(msg(1, { thread: host }), []), { count: 3, lastSeq: 9, lastAt: 9000, lastAuthor: 7 });
  assert.deepEqual(threadSummary(msg(1, { thread: host }), [reply(9, 1)]), { count: 3, lastSeq: 9, lastAt: 9000, lastAuthor: 7 }, 'not older');
  // A reply synced after the root's summary: the newer last reply, the larger count.
  assert.deepEqual(threadSummary(msg(1, { thread: host }), [reply(10, 1, { author_id: 8 })]), { count: 3, lastSeq: 10, lastAt: 10000, lastAuthor: 8 });
  assert.deepEqual(threadSummary(msg(1), [reply(2, 1), reply(4, 1, { author_id: 3 })]), { count: 2, lastSeq: 4, lastAt: 4000, lastAuthor: 3 });
  assert.equal(threadSummary(msg(1), []), null);
  assert.equal(threadSummary(msg(1, { thread: { reply_count: 0 } }), []), null, 'no replies (all deleted): no row');
});

test('thread unread: per root, mentions alone count', () => {
  const s = { threads: [{ root_seq: 1, last_read_seq: 3, latest_seq: 5, unread: 2, mentions: 0 }, { root_seq: 2, last_read_seq: 4, latest_seq: 6, unread: 0, mentions: 1 }, { root_seq: 3, unread: 0, mentions: 0 }] };
  assert.equal(threadUnread(s, 1).unread, 2);
  assert.equal(threadUnread(s, 2).mentions, 1);
  assert.equal(threadUnread(s, 3), null);
  assert.equal(threadUnread(s, 4), null);
  assert.equal(threadUnread({}, 1), null, 'a host without threads');
  assert.equal(threadUnread(null, 1), null);
});

test('withThreadReads: a thread read to its newest reply is read; its unread and mentions leave the thread totals only', () => {
  const s = { channel_id: 1, mentions: 4, thread_unread_total: 3, thread_mentions_total: 3, last_thread_mention_seq: 8,
    threads: [{ root_seq: 1, last_read_seq: 3, latest_seq: 5, unread: 2, mentions: 1 }, { root_seq: 2, last_read_seq: 4, latest_seq: 8, unread: 1, mentions: 2 }] };
  assert.equal(withThreadReads(s, new Map()), s);
  assert.equal(withThreadReads(s, null), s);
  assert.equal(withThreadReads(s, new Map([[1, 4]])), s, 'not to its newest reply yet');
  const read = withThreadReads(s, new Map([[1, 5]]));
  assert.deepEqual(read.threads.map((t) => t.root_seq), [2]);
  assert.deepEqual([read.mentions, read.thread_mentions_total, read.thread_unread_total, read.last_thread_mention_seq], [4, 2, 1, 8], 'the main feed’s mentions are not the thread’s');
  const both = withThreadReads(s, new Map([[1, 9], [2, 9]]));
  assert.deepEqual([both.thread_mentions_total, both.thread_unread_total, both.last_thread_mention_seq], [0, 0, 0]);
  assert.equal(withThreadReads({ ...s, thread_mentions_total: 0 }, new Map([[2, 8]])).thread_mentions_total, 0, 'never below zero');
});

test('reading the main feed keeps the mentions in threads, also past the 50 listed (chat.mjs withLocalRead, mentionTotal)', () => {
  // 60 threads hold a mention each; the state lists 50 (threads_more).
  const threads = Array.from({ length: 50 }, (_, i) => ({ root_seq: 100 + i, last_read_seq: 0, latest_seq: 200 + i, unread: 1, mentions: 1 }));
  const s = { channel_id: 1, last_read_seq: 10, latest_seq: 260, latest_main_seq: 20, unread: 4, mentions: 3, threads, threads_more: true, thread_unread_total: 60, thread_mentions_total: 60 };
  const read = withLocalRead(s, 20);
  assert.deepEqual([read.unread, read.mentions, read.last_read_seq], [0, 0, 20], 'read to the newest main-feed message (latest_main_seq), not the newest reply');
  assert.equal(read.thread_mentions_total, 60, 'all 60 thread mentions stay, not the 50 listed');
  assert.equal(mentionTotal(read), 60);
  assert.equal(unreadView(read).mentions, 60, 'the channel row counts them');
  assert.equal(mentionTotal(s), 63);
  const old = { ...s, latest_main_seq: undefined };
  assert.equal(withLocalRead(old, 20), old, 'a host without latest_main_seq: read to latest_seq, as before');
  assert.equal(withLocalRead({ channel_id: 1, last_read_seq: 1, latest_seq: 5, unread: 2, mentions: 1 }, 5).mentions, 0, 'without threads, as before');
});

test('arrival: a thread mention is judged by its thread, never by the main feed’s marker (chat.mjs)', () => {
  const at = (x) => ({ channel_id: 1, last_read_seq: 0, latest_seq: 30, unread: 0, mentions: 0, version: 1, change_seq: 1, last_other_seq: 0, last_mention_seq: 0, level: 'all', ...x });
  // The feed was read past the reply that mentions the member (seq 15 < 20).
  const next = at({ last_read_seq: 20, last_other_seq: 20, last_thread_mention_seq: 15, thread_mentions_total: 1 });
  assert.equal(arrival(null, next, 12).kind, 'mention', 'notified though below the feed marker');
  assert.equal(arrival(null, next, 15).kind, null, 'once only');
  assert.equal(arrival(null, at({ last_read_seq: 20, last_thread_mention_seq: 0 }), 12).kind, null, 'read in its thread: nothing');
  assert.equal(arrival(null, at({ last_thread_mention_seq: 15, level: 'nothing' }), 12).kind, null, 'level: nothing');
  assert.equal(arrival(null, at({ last_thread_mention_seq: 15, muted: true }), 12).kind, null, 'muted');
  assert.equal(arrival(null, at({ last_thread_mention_seq: 15, level: 'mentions' }), 12).kind, 'mention', 'level: only @mentions');
  assert.equal(arrival(null, next, 12).notified, 20);
});

test('firstNewReply: the first reply from someone else after the marker', () => {
  const replies = [reply(3, 1, { author_id: 2 }), reply(4, 1, { author_id: 9 }), reply(5, 1, { author_id: 2 })];
  assert.equal(firstNewReply(replies, 3, 9).seq, 5, 'own replies are never new');
  assert.equal(firstNewReply(replies, 2, 9).seq, 3);
  assert.equal(firstNewReply(replies, 5, 9), null);
  assert.equal(firstNewReply(replies, null, 9), null, 'nothing unread: no mark');
});

test('threadList: roots with replies, newest activity first', () => {
  const feed = [msg(1, { thread: { reply_count: 1, last_reply_seq: 2, last_reply_at_ms: 50_000, last_author_id: 3 } }), msg(4), msg(6), msg(8, { kind: 'pin' })];
  const replies = new Map([[6, [reply(7, 6)]], [8, [reply(9, 8)]]]);
  const list = threadList(feed, replies, { threads: [{ root_seq: 6, unread: 1, mentions: 0 }] });
  assert.deepEqual(list.map((t) => [t.root.seq, t.unread]), [[1, false], [6, true]]);
  assert.deepEqual(threadList([], new Map()), []);
});

test('pinnedList: the host\'s list with the held messages over it, newest pin first', () => {
  const a = msg(1, { pinned: { by: 1, at_ms: 100 } });
  const b = msg(2, { pinned: { by: 1, at_ms: 300 } });
  const c = msg(3, { pinned: { by: 2, at_ms: 200 } });
  assert.deepEqual(pinnedList([a, b, c, msg(4)]).map((m) => m.seq), [2, 3, 1]);
  // The host holds an older pin this device does not keep.
  const old = msg(0, { pinned: { by: 1, at_ms: 50 } });
  assert.deepEqual(pinnedList([a], [old, a]).map((m) => m.seq), [1, 0]);
  // Unpinned here since the list was fetched: gone at once.
  assert.deepEqual(pinnedList([{ ...a, pinned: null }], [a, old]).map((m) => m.seq), [0]);
  // Pinned here since: shown at once.
  assert.deepEqual(pinnedList([b], [old]).map((m) => m.seq), [2, 0]);
  assert.deepEqual(pinnedList([msg(5, { kind: 'pin', pinned: { at_ms: 1 } })]), [], 'system rows are never pins');
  assert.deepEqual(pinnedList(null, [{ pinned: { at_ms: 1 } }]), [], 'a record without ids is dropped');
});

test('replyCount, ago and threadTitle read like the mockup', () => {
  assert.equal(replyCount(1), '1 reply');
  assert.equal(replyCount(3), '3 replies');
  const now = 10 * 86_400_000;
  assert.equal(ago(now - 10_000, now), 'just now');
  assert.equal(ago(now - 120_000, now), '2 min ago');
  assert.equal(ago(now - 3 * 3_600_000, now), '3 h ago');
  assert.equal(ago(now - 86_400_000, now), 'yesterday');
  assert.equal(ago(now - 3 * 86_400_000, now), '3 days ago');
  assert.equal(ago(now + 60_000, now), 'just now', 'a clock ahead of this one');
  assert.equal(threadTitle('config that fixed my stutter, for anyone on dual GPU:'), 'config that fixed my stutter');
  assert.equal(threadTitle('\n  hi, all\nmore'), 'hi, all', 'a clause shorter than 8 keeps going');
  assert.equal(threadTitle('v1.2 is out'), 'v1.2 is out', 'a dot inside a word is no clause end');
  assert.equal(threadTitle('x'.repeat(80)), 'x'.repeat(59) + '…');
  assert.equal(threadTitle(''), '');
});

test('messageGist names a message without words of its own (feedback-1: never the raw URL)', () => {
  const gist = (text, links = [], files = []) => { const g = messageGist({ text, links, files }); return [g.text, g.kind]; };
  assert.deepEqual(gist('patch notes are out'), ['patch notes are out', 'text']);
  assert.deepEqual(gist('look https://x.test/a.gif', ['https://x.test/a.gif']), ['look https://x.test/a.gif', 'text']);
  assert.deepEqual(gist('https://media.x.test/party.GIF', ['https://media.x.test/party.GIF']), ['GIF', 'gif']);
  assert.deepEqual(gist('https://x.test/shot.webp', ['https://x.test/shot.webp']), ['Image', 'image']);
  assert.deepEqual(gist('https://www.youtube.com/watch?v=x', ['https://www.youtube.com/watch?v=x']), ['YouTube video', 'video']);
  assert.deepEqual(gist('https://youtu.be/x', ['https://youtu.be/x']), ['YouTube video', 'video']);
  assert.deepEqual(gist('https://www.x.test/notes/patch-day', ['https://www.x.test/notes/patch-day']), ['Link to x.test', 'link']);
  assert.deepEqual(gist('', [], [{ filename: 'run.png', content_type: 'image/png' }]), ['Image', 'image']);
  assert.deepEqual(gist('', [], [{ filename: 'dance.gif', content_type: 'image/gif' }]), ['GIF', 'image']);
  assert.deepEqual(gist('', [], [{ filename: 'build-log.txt', content_type: 'text/plain' }]), ['build-log.txt', 'file']);
  assert.deepEqual(gist('', [], [{ content_type: 'image/png' }, { content_type: 'image/jpeg' }]), ['2 images', 'image']);
  assert.deepEqual(gist('', [], [{ content_type: 'image/png' }, { content_type: 'text/plain' }]), ['2 files', 'image']);
  assert.deepEqual(gist(''), ['', 'empty']);
  assert.equal(messageGist({ text: 'https://x.test/a.gif', links: ['https://x.test/a.gif'] }).link, 'https://x.test/a.gif');
});
